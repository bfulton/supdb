use super::*;

/// The writes in the live log the writer has not filed into its forms.
fn writer_unfiled(db: &Db) -> usize {
    let _op = db.op();
    db.r.log_end().saturating_sub(db.r.fs().log_seen.get())
}

/// The forms' word for "nobody has asked for them to be given up" is
/// the cipher's own in a store under one, and the looks of the
/// writer's fills are rests there: at the store's making, and again
/// once the forms were given up on an ask, which writes the word
/// afresh. A plain store's word and its writer's looks are what they
/// were, which is what makes its every look the two tests it was.
#[test]
fn the_forms_word_under_a_cipher_is_a_rest_and_stays_one() {
    for paged in [false, true] {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-cipher-looks-{paged}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            encryption: if paged {
                Encryption::Cipher(vault::tests::cipher(3))
            } else {
                Encryption::None
            },
            ..Options::default()
        };
        let db = Db::create(&dir, opts).unwrap();
        let (word, looks) = if paged {
            (REST_HERE, LOOKS_WRITER_RESTS)
        } else {
            (u64::MAX, LOOKS_NONE)
        };
        let _op = db.op();
        assert_eq!(db.r.looks, looks, "paged {paged}");
        assert_eq!(db.r.fs().abandoned.get(), word, "paged {paged}");
        assert!(!db.r.abandon_pending());
        assert!(!db.r.abandon_forms(), "nothing was asked");
        assert_eq!(db.r.fs().abandoned.get(), word);
        // An ask noted, at a scan count: pending until the forms go.
        db.r.fs().abandoned.set(7);
        assert!(db.r.abandon_pending());
        assert!(db.r.abandon_forms());
        assert_eq!(db.r.fs().abandoned.get(), word, "after the forms went");
        assert!(!db.r.abandon_pending());
    }
}

/// A handle's census window opens under the census gate and is given up
/// at the first read after the gate returns to raw, in a store under a
/// cipher as in one in the clear. Under a cipher every read starts out
/// of line for the cipher's looks, and the census is asked there what
/// the inline test asks it in the clear (`Reader::begin_slow`): a read
/// under the raw gate with no window open asks it nothing, one with a
/// window open gives the window up.
#[test]
fn a_census_window_is_given_up_when_the_gate_returns_raw_under_a_cipher() {
    for paged in [false, true] {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-cipher-census-{paged}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            encryption: if paged {
                Encryption::Cipher(vault::tests::cipher(12))
            } else {
                Encryption::None
            },
            zpages: ZPages::Auto,
            zpages_under_cipher: true,
            // Room enough that the gate moves by the test alone.
            memory_budget: Some(table_ends::ROOM),
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        for i in 0..2_000u32 {
            db.put(format!("k{i:08}").as_bytes(), b"v");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let h = db.reader().unwrap();
        assert_ne!(
            h.attn.get() & ATTN_CENSUS,
            0,
            "paged {paged}: the handle is counted"
        );
        let read = |k: u32| {
            let mut n = 0;
            h.read_all(format!("k{k:08}").as_bytes(), |_| n += 1)
                .unwrap();
            assert_eq!(n, 1);
        };
        let open = |h: &Reader| h.attn_open.get() & ATTN_OPEN != 0;
        read(1);
        assert!(!open(&h), "paged {paged}: no window under the raw gate");
        db.shared.zgate.store(zselect::GATE_CENSUS);
        read(2);
        assert!(open(&h), "paged {paged}: a window under the census gate");
        db.shared.zgate.store(zselect::GATE_RAW);
        read(3);
        assert!(
            !open(&h),
            "paged {paged}: the window given up under the raw gate"
        );
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The walks that rest between their pages, as the outermost read of a
/// store under a cipher does, answer an error at a page of counted keys
/// that hands over nothing, as the walks of a store in the clear do
/// (`tests/db.rs`,
/// `a_page_of_counted_keys_with_no_value_is_an_error_and_not_a_loop`): a
/// range of them and a scan. The partition of deletes is one an older
/// release promoted, and the state says there is none, which no slot of a
/// whole store says of one.
#[test]
fn a_page_that_hands_nothing_ends_every_walk_under_a_cipher() {
    let dir = std::env::temp_dir().join(format!("supdb-next-cipher-bare-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(14)),
        zpages: ZPages::Off,
        direct_ingest: false,
        // On its thread the segment work merges the partition of deletes
        // away beside the walks.
        publish_in_background: false,
        ..Options::default()
    };
    let key = |k: usize| format!("key-{k:05}").into_bytes();
    let keys = SCAN_REST + 100;
    let mut db = Db::create(&dir, opts).unwrap();
    db.write_as_older_release(true);
    db.put(&key(0), b"v");
    db.commit().unwrap();
    db.flush().unwrap();
    for k in 1..keys {
        db.delete(&key(k));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels(), (2, 0), "premise: the deletes promoted");
    {
        let _op = db.op();
        assert!(db.r.state().segs_bare, "premise: and known to be");
    }
    let op = db.op();
    let old = db.publish_writer(|cur| State {
        forms: Reader::forms_for(&cur.segs),
        snap: AtomicPtr::new(std::ptr::null_mut()),
        reader_scans: AtomicU64::new(0),
        forms_at: AtomicUsize::new(FORMS_AT_NONE),
        forms_complete: std::sync::atomic::AtomicBool::new(false),
        scans: AtomicU64::new(0),
        forms_bytes: AtomicUsize::new(0),
        segs: cur.segs.clone(),
        mem: cur.mem.clone(),
        frozen: cur.frozen.clone(),
        gen: cur.gen + 1,
        forms_gen: cur.gen + 1,
        lives: cur.lives,
        born: 0,
        replaced: std::sync::Mutex::new(Vec::new()),
        mean_key_bytes: cur.mean_key_bytes,
        store_bytes: cur.store_bytes,
        data_bytes: cur.data_bytes,
        l0_aligned: cur.l0_aligned,
        parts: cur.parts,
        part_totals: cur.part_totals,
        piece_runs: cur.piece_runs.clone(),
        fence_words: cur.fence_words.clone(),
        segs_tombs: cur.segs_tombs,
        segs_bare: false,
        parts_scan: true,
        layout: cur.layout.clone(),
    });
    db.published(old);
    drop(op);
    let mut handed = 0;
    assert_eq!(db.scan(&key(1), 3, |_, _| handed += 1).unwrap(), 3);
    assert_eq!(handed, 0, "premise: counted, and nothing handed over");
    let r = db.reader().unwrap();
    // On a thread of its own, since a walk that meets no end has none.
    let (tx, rx) = std::sync::mpsc::channel();
    let walk = std::thread::spawn(move || {
        let range = r.scan_range(&key(1), b"key.", usize::MAX, |_, _| {});
        let _ = tx.send((range, r.scan(&key(1), usize::MAX, |_, _| {})));
    });
    let (range, scan) = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the walks end");
    for (what, answer) in [("a range", range), ("a scan", scan)] {
        let e = answer.expect_err(what).to_string();
        assert!(e.contains("keys with no value"), "{what}: {e}");
    }
    walk.join().unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A landing reads the top levels of the ordered indexes it publishes
/// in a store under a cipher (`Maint::tops_before_publish`), where an
/// index's level is read at its first seek and not at its open: every
/// live segment's is in memory once the store has settled, after an
/// ordered load, whose runs' pieces are promoted, and after rewrites
/// that seal pieces and merge them, with nothing having sought yet.
/// Left to the first seek, the level was read on a reader after the
/// cache had given the heads back. With the segment work on its
/// thread and inline. A store reopened reads none at its open, which
/// is why the read is late there at all, and a seek reads the one it
/// needs.
#[test]
fn a_landing_reads_its_indexes_top_levels_under_a_cipher() {
    for away in [true, false] {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-cipher-tops-{away}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = || Options {
            encryption: Encryption::Cipher(vault::tests::cipher(11).cache_bytes(1 << 20)),
            seal_bytes: 256 << 10,
            partition_bytes: Some(256 << 10),
            l0_trigger: 2,
            publish_in_background: away,
            ..Options::default()
        };
        let n = 60_000u32;
        let key = |i: u32| format!("k{i:08}").into_bytes();
        let val = |i: u32, round: u8| {
            let mut v = format!("value {i:08} of round {round} ").into_bytes();
            v.resize(100, b'x');
            v
        };
        // The live segments, and those whose level is not read.
        fn tops(db: &Db) -> (usize, Vec<String>) {
            let _op = db.op();
            let segs = db.r.segs();
            let unread = segs
                .iter()
                .filter(|s| !s.ord.top_is_read())
                .map(|s| s.name.clone())
                .collect();
            (segs.len(), unread)
        }
        let mut db = Db::create(&dir, opts()).unwrap();
        for i in 0..n {
            db.append(&key(i), &val(i, 0));
            if i % 500 == 499 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let (live, unread) = tops(&db);
        assert!(live > 4, "away {away}: several partitions: {live}");
        assert!(
            unread.is_empty(),
            "away {away}: after an ordered load, unread: {unread:?}"
        );
        for round in 1..=3u8 {
            for j in 0..n / 5 {
                let i = (j * 7_919 + u32::from(round) * 13) % n;
                db.put(&key(i), &val(i, round));
                if j % 500 == 499 {
                    db.commit().unwrap();
                }
            }
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            let (_, unread) = tops(&db);
            assert!(
                unread.is_empty(),
                "away {away}: after round {round} of rewrites, unread: {unread:?}"
            );
        }
        let merges = db.seal_waits().merges;
        assert!(merges > 0, "away {away}: merges landed: {merges}");
        drop(db);
        let db = Db::open(&dir, opts()).unwrap();
        let (live, unread) = tops(&db);
        assert_eq!(unread.len(), live, "away {away}: an open reads no level");
        let mut got = 0usize;
        db.scan(&key(n / 2), 3, |_, _| got += 1).unwrap();
        assert_eq!(got, 3);
        let (_, unread) = tops(&db);
        assert_eq!(
            unread.len(),
            live - 1,
            "away {away}: a seek reads the level of the index it seeks"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A store dropped with a merge in flight joins the merge, which runs
/// to its end inside the drop, and the drop is an operation of the
/// writer's, pinned for its length: the join is a wait that holds
/// nothing of the store's files (`Reader::unlent`), so the cache goes
/// on giving back under the merge. Read as a reader's pin, the drop
/// kept every page the merge read in the cache until the merge ended:
/// a store many times its cache was held whole through its own close.
///
/// The merge is held before it reads anything and the drop lifts the
/// hold, so the whole of its reading falls inside the drop; the test
/// keeps the cache's handle past the store to read what it peaked at.
/// With the segment work on its thread, where the drop joins that
/// thread, and inline, where the drop's own thread joins the merge.
#[test]
fn a_close_that_joins_a_merge_holds_nothing_of_the_cache() {
    for away in [true, false] {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-cipher-close-{away}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cache: u64 = 2 << 20;
        let opts = Options {
            encryption: Encryption::Cipher(vault::tests::cipher(4).cache_bytes(cache)),
            seal_bytes: 256 << 10,
            partition_bytes: Some(256 << 10),
            l0_trigger: 2,
            publish_in_background: away,
            ..Options::default()
        };
        let n = 200_000u32;
        let key = |i: u32| format!("k{i:08}").into_bytes();
        let val = |i: u32, round: u8| {
            let mut v = format!("value {i:08} of round {round} ").into_bytes();
            v.resize(100, b'x');
            v
        };
        let mut db = Db::create(&dir, opts).unwrap();
        for i in 0..n {
            db.append(&key(i), &val(i, 0));
            if i % 500 == 499 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        // Pieces over every partition, twice, with the merge they make
        // due held before it reads.
        db.hold_merge_start(true);
        for round in 1..=3u8 {
            for i in (0..n).step_by(41) {
                db.put(&key(i), &val(i, round));
                if i % 500 < 41 {
                    db.commit().unwrap();
                }
            }
            db.commit().unwrap();
            db.seal().unwrap();
        }
        crate::bytes::wait_for_with(
            || {
                if db.stats().merges_in_flight > 0 {
                    return true;
                }
                // The segment work inline lands and plans at a commit.
                db.commit().unwrap();
                false
            },
            || format!("away {away}: a merge started over the pieces"),
        );
        let pager = db.shared.pager.clone().expect("a store under a cipher");
        // The cache back under its budget with nothing reading, and
        // its peak started again there: what follows is the drop's.
        crate::bytes::wait_for_with(
            || pager.held() <= pager.budget(),
            || {
                format!(
                    "away {away}: the cache back under its budget before the drop: {:?}",
                    pager.counts()
                )
            },
        );
        pager.restart_peak();
        let before = pager.counts();
        drop(db);
        let c = pager.counts();
        // The merge read its inputs inside the drop: most of the
        // store's chunks, several times what the cache may hold.
        let read = (c.fills - before.fills) * pager::CHUNK as u64;
        assert!(
            read > 6 * cache,
            "away {away}: the merge read {read} bytes inside the drop, which is no test of \
                 it: {c:?}"
        );
        // What a merge may hold past the budget between two rests, and
        // the megabyte the cache gives back at a time.
        let slack: u64 = 8 << 20;
        assert!(
            c.peak < cache + slack,
            "away {away}: the cache held {} bytes through the store's close, over a budget \
                 of {cache}: {c:?}",
            c.peak
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The keys a scan under a cipher walks between two rests are as many as a
/// rest's bytes hold of the records from its place on, whatever lies before
/// them or elsewhere in their segment: `SCAN_REST` at the most, one at the
/// least, and no count at all where deleted keys lie in the walk's way.
#[test]
fn a_scan_rests_by_the_width_of_the_records_it_is_among() {
    let dir = std::env::temp_dir().join(format!("supdb-next-cipher-width-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(
        &dir,
        Options {
            encryption: Encryption::Cipher(vault::tests::cipher(22)),
            seal_bytes: 64 << 20,
            partition_bytes: Some(2 << 20),
            ..Options::default()
        },
    )
    .unwrap();
    let h = db.reader().unwrap();
    let at = |k: &[u8], most| {
        let _in = h.entered();
        h.rest_keys(k, most)
    };
    let all = usize::MAX;
    assert_eq!(at(b"", all), Some(SCAN_REST), "a store of nothing");
    for i in 0..4_000u32 {
        db.put(format!("a{i:05}").as_bytes(), &[b'n'; 1000]);
    }
    // More than two partitions of them, so that one holds no other.
    for i in 0..1_400u32 {
        db.put(format!("b{i:05}").as_bytes(), &[b'w'; 16 << 10]);
    }
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(
        db.partition_ranges().len() > 2,
        "the premise: apart by partition"
    );
    assert_eq!(at(b"a00000", all), Some(SCAN_REST));
    assert_eq!(at(b"a00000", 7), Some(7));
    // Halved from `SCAN_REST` until it fits.
    let of = SCAN_REST_BYTES as usize / (16 << 10);
    let wide = at(b"b00700", all).unwrap();
    assert!((of / 2..of).contains(&wide), "{wide} keys");
    // From the narrow ones into the wide.
    let into = at(b"a03900", all).unwrap();
    assert!((100..100 + of).contains(&into), "{into} keys");
    // A delete the walk may pass, of a table and then of a piece.
    db.delete(b"b00701");
    db.commit().unwrap();
    assert_eq!(at(b"b00700", all).unwrap(), wide, "one more record");
    for i in 0..2_000u32 {
        db.delete(format!("b{i:05}").as_bytes());
    }
    db.commit().unwrap();
    assert_eq!(at(b"b00700", all), None);
    assert_eq!(at(b"b00700", 1), None);
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a scan reads to size its walk goes by the keys it is to hand over,
/// and not by the deletes the store holds, in a table or in a piece, nor by
/// the records of a piece that holds one: two records of each source the
/// walk is over, where every value lies out of line, and as many as it is to
/// hand over among records that hold theirs in line.
#[test]
fn a_scan_is_sized_by_two_records_whatever_the_store_holds_deleted() {
    let dir = std::env::temp_dir().join(format!("supdb-next-cipher-sized-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(
        &dir,
        Options {
            encryption: Encryption::Cipher(vault::tests::cipher(22)),
            seal_bytes: 256 << 20,
            ..Options::default()
        },
    )
    .unwrap();
    const N: u32 = 20_000;
    let key = |i: u32| format!("k{i:05}").into_bytes();
    for i in 0..N {
        db.put(&key(i), &[b'v'; 1000][..if i < 5_000 { 5 } else { 1000 }]);
    }
    db.flush().unwrap();
    db.settle().unwrap();
    let looks = |db: &Db, what: &str, sources: usize| {
        let h = db.reader().unwrap();
        for (limit, from) in [
            (10, 40),
            (100, 1_000),
            (10, 5_040),
            (100, 6_000),
            (1_000, 7_000),
        ] {
            crate::blob::APART_LOOKS.with(|n| n.set(0));
            let mut n = 0;
            h.scan(&key(from), limit, |_, _| n += 1).unwrap();
            assert_eq!(n, limit, "{what}");
            let read = crate::blob::APART_LOOKS.with(|n| n.get());
            // Once a scan: each fits whole, or is counted as it is walked.
            let most = if from < 5_000 { limit } else { 2 };
            assert!(
                read > 0 && read <= most * sources,
                "{what}: {read} records read to size a scan of {limit}"
            );
        }
    };
    looks(&db, "none", 1);
    {
        // A run of far more than a rest's bytes is told by its ends, and not
        // block by block up to them.
        let h = db.reader().unwrap();
        let _in = h.entered();
        let raw = h.state().segs[0].raw();
        let whole = raw.apart_bytes(5_000, raw.keys(), 1, SCAN_REST_BYTES);
        assert!(whole > Some(2 * SCAN_REST_BYTES), "{whole:?}");
    }
    // As many deleted, above every scan, as a rest's bytes hold and more.
    for i in N - 6_000..N {
        db.delete(&key(i));
        if i == N - 4_000 {
            db.commit().unwrap();
            looks(&db, "a table's few", 1);
        }
    }
    db.commit().unwrap();
    looks(&db, "a table's many", 1);
    for i in 0..1_500 {
        db.put(&key(i * 9), &[b'w'; 1000]);
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(
        db.levels().1 > 0 && db.reader().unwrap().state().segs.iter().any(|g| g.bare),
        "the premise: a piece that holds deleted keys"
    );
    looks(&db, "a piece's", 2);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A merge's walk rests at the step after its hold is asked to, between two
/// of the rests it counts keys to.
#[test]
fn a_merge_rests_where_the_cache_waits_on_it() {
    let pager = pager::Pager::new(1 << 30);
    let hold = &pager.hold();
    assert!(!hold.step(1));
    assert!(hold.step(MERGE_REST));
    assert!(!hold.step(MERGE_REST + 1));
    pager.pass_marks();
    assert!(hold.step(MERGE_REST + 2), "a pass waits on it");
    assert!(!hold.wanted() && !hold.step(MERGE_REST + 3));
}

/// A handle that outlives its store reads within the cache's budget as it
/// did while the store was open: the evictor runs until the last handle
/// goes, and is joined there; and at the store's own drop where there is
/// no handle. The store is ten times its cache and more, read whole through
/// each handle in turn behind the drop.
#[test]
fn a_handle_past_its_store_reads_within_the_caches_budget() {
    let dir = std::env::temp_dir().join(format!("supdb-next-cipher-past-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cache: u64 = 2 << 20;
    let opts = || Options {
        encryption: Encryption::Cipher(vault::tests::cipher(21).cache_bytes(cache)),
        seal_bytes: 256 << 10,
        partition_bytes: Some(1 << 20),
        ..Options::default()
    };
    let n = 30_000u32;
    let key = |i: u32| format!("k{i:08}").into_bytes();
    let val = |i: u32| {
        let mut v = format!("value {i:08} ").into_bytes();
        v.resize(1024, b'v');
        v
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    for i in 0..n {
        db.append(&key(i), &val(i));
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let handles = [db.reader().unwrap(), db.reader().unwrap()];
    let p = db.shared.pager.clone().expect("a store under a cipher");
    drop(db);
    for (h, r) in handles.into_iter().enumerate() {
        assert!(!p.ended(), "handle {h}: the evictor ended before it");
        crate::bytes::wait_for("the cache under its budget", || p.held() <= p.budget());
        p.restart_peak();
        let before = p.counts();
        for i in 0..n {
            let mut got = Vec::new();
            r.read_all(&key(i), |v| got.push(v.to_vec())).unwrap();
            assert_eq!(got, [val(i)], "handle {h}: key {i}");
        }
        let c = p.counts();
        let read = (c.fills - before.fills) * pager::CHUNK as u64;
        assert!(read > 10 * cache, "handle {h}: the premise: {c:?}");
        // The line a read waits at, and what one reader reads between two
        // waits.
        assert!(
            c.peak < cache + (8 << 20),
            "handle {h}: the cache held {} over a budget of {cache}: {c:?}",
            c.peak
        );
        drop(r);
    }
    assert!(p.ended(), "the last handle left the evictor running");
    drop(p);

    let db = Db::open(&dir, opts()).unwrap();
    drop(db.reader().unwrap());
    let p = db.shared.pager.clone().expect("a store under a cipher");
    assert!(!p.ended(), "a handle's end is not the store's");
    drop(db);
    assert!(p.ended(), "the store's drop left the evictor running");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store whose cache the system gives no thread to give back with is
/// refused with the system's answer and nothing written, made or opened: it
/// would hold in memory all it read.
#[test]
fn a_store_whose_evictor_is_refused_is_refused() {
    let dir =
        std::env::temp_dir().join(format!("supdb-next-cipher-refused-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let opts = || Options {
        encryption: Encryption::Cipher(vault::tests::cipher(22)),
        ..Options::default()
    };
    let names = || {
        let mut v: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n != "LOCK")
            .collect();
        v.sort();
        v
    };
    pager::REFUSE_EVICTOR.set(true);
    let e = Db::create(&dir, opts())
        .err()
        .expect("made with no evictor");
    assert!(!pager::REFUSE_EVICTOR.get(), "the premise: the seam fired");
    assert_eq!(e.kind(), crate::ErrorKind::Io, "{e}");
    assert!(names().is_empty(), "{:?}", names());
    let mut db = Db::create(&dir, opts()).unwrap();
    db.put(b"k", b"v");
    db.close().unwrap();
    let before = names();
    pager::REFUSE_EVICTOR.set(true);
    let e = Db::open(&dir, opts())
        .err()
        .expect("opened with no evictor");
    assert_eq!(e.kind(), crate::ErrorKind::Io, "{e}");
    assert_eq!(names(), before);
    let db = Db::open(&dir, opts()).unwrap();
    let mut got = 0;
    db.read_all(b"k", |_| got += 1).unwrap();
    assert_eq!(got, 1);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under a cipher a seal or a run's landing publishes its segment
/// before it writes the segment's envelope, and a flush can be answered
/// in between, so a form file built at the landing can come to write
/// its own envelope, beside the segment's, before the segment has one.
/// The form is owed to the segment's persist, which writes it after
/// its own (`Vault::persist_form`): dropped, it stayed a memory file,
/// the close lost it, and the open after found no form file to attach.
///
/// The window is held open: the segment's envelope waits at the gate
/// (`vault::tests::gate_persists`) until a form is owed, on both paths
/// that publish first and answer a flush there: an ordered run's close,
/// and a hashed table's seal named the store's first partition.
#[test]
fn a_form_built_before_its_segments_envelope_is_written_after_it() {
    for ordered in [true, false] {
        let what = if ordered { "ordered" } else { "sealed" };
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-cipher-form-owed-{what}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = || Options {
            encryption: Encryption::Cipher(vault::tests::cipher(7)),
            partition_bytes: Some(64 << 20),
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            zpages_eager: true,
            scan_block_cache: false,
            memory_budget: Some(table_ends::ROOM),
            ..Options::default()
        };
        let n = 20_000u32;
        let key = |i: u32| format!("k{i:08}").into_bytes();
        let val = |i: u32| {
            let mut v = format!("value {i:08} ").into_bytes();
            v.resize(100, b'v');
            v
        };
        let mut db = Db::create(&dir, opts()).unwrap();
        let decoy = db.dir.clone();
        let owed = |d: &Path| {
            vault::under(d).map_or(0, |v| v.counts.forms_owed.load(AtomicOrdering::Relaxed))
        };
        // The segment's envelope held at the gate until a form is owed
        // to it, or for a bound: a store whose flush waited for the
        // envelope owes nothing, and the premise below says so.
        let gate = vault::tests::gate_persists(&dir);
        let opener = {
            let decoy = decoy.clone();
            std::thread::spawn(move || {
                let t = std::time::Instant::now();
                crate::bytes::wait_for("a form owed to what the gate holds, or the bound", || {
                    owed(&decoy) > 0 || t.elapsed() >= std::time::Duration::from_secs(20)
                });
                drop(gate);
            })
        };
        if ordered {
            for i in 0..n {
                db.append(&key(i), &val(i));
                if i % 500 == 499 {
                    db.commit().unwrap();
                }
            }
        } else {
            // A stride coprime to `n`: every key once, out of order, and
            // appended, so that the drain's seal holds no delete and is
            // named the store's first partition (`seals_first_partition`).
            for j in 0..n {
                let i = (j * 7919) % n;
                db.append(&key(i), &val(i));
                if j % 500 == 499 {
                    db.commit().unwrap();
                }
            }
        }
        db.commit().unwrap();
        // Each drain is answered at its seal's readable landing
        // (`Maint::drain_readable`), while the seal's thread waits at
        // the gate with the segment's envelope, and the segment work
        // goes on to the partition's form.
        db.flush().unwrap();
        opener.join().unwrap();
        let v = vault::under(&decoy).expect("a store under a cipher");
        let (owed, paid) = (
            v.counts.forms_owed.load(AtomicOrdering::Relaxed),
            v.counts.forms_paid.load(AtomicOrdering::Relaxed),
        );
        drop(v);
        assert!(
            owed >= 1,
            "{what}: premise: a form came to its envelope before its segment had one"
        );
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert_eq!((c.partitions, c.form_files), (1, 1), "{what}: {c:?}");
        let paid = vault::under(&decoy)
            .map_or(paid, |v| v.counts.forms_paid.load(AtomicOrdering::Relaxed));
        db.close().unwrap();
        let db = Db::open(
            &dir,
            Options {
                zpages_eager: false,
                ..opts()
            },
        )
        .unwrap();
        let c = db.zpage_counts();
        assert_eq!(
            (c.attached, c.rejected_damage, c.rejected_identity),
            (1, 0, 0),
            "{what}: the form file the close left attached at the open: {c:?}"
        );
        assert_eq!(
            paid, owed,
            "{what}: every owed form written by its segment's persist"
        );
        let r = db.reader().unwrap();
        for i in (0..n).step_by(997) {
            let mut got = Vec::new();
            r.read_all(&key(i), &mut |v: &[u8]| got.push(v.to_vec()))
                .unwrap();
            assert_eq!(got, vec![val(i)], "{what}: key {i}");
        }
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A form file owed to its segment's persist whose envelope fails there:
/// a failed sync is the store's to keep, as it is where a build's own
/// thread meets one, and any other failure leaves the form unwritten and
/// the store as it was. Neither leaves the envelope's temp name.
#[test]
fn an_owed_forms_failed_sync_is_kept_and_a_failed_write_is_not() {
    for (fails, kept) in [(1, true), (2, false)] {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-cipher-owed-fails-{fails}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            encryption: Encryption::Cipher(vault::tests::cipher(7)),
            partition_bytes: Some(64 << 20),
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            zpages_eager: true,
            scan_block_cache: false,
            one_file: false,
            memory_budget: Some(table_ends::ROOM),
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        let gate = vault::tests::gate_persists(&dir);
        for j in 0..20_000u32 {
            let i = (j * 7919) % 20_000;
            db.append(format!("k{i:08}").as_bytes(), &[b'v'; 100]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        let v = vault::under(&db.dir).expect("a store under a cipher");
        crate::bytes::wait_for("a form owed to what the gate holds", || {
            v.counts.forms_owed.load(AtomicOrdering::Relaxed) > 0
        });
        v.fail_form.store(fails, AtomicOrdering::SeqCst);
        drop(gate);
        let answers = [db.settle(), db.sync(), db.commit(), db.flush()];
        assert_eq!(
            v.fail_form.load(AtomicOrdering::SeqCst),
            0,
            "the premise: the envelope failed"
        );
        assert_eq!(v.counts.forms_paid.load(AtomicOrdering::Relaxed), 0);
        for a in answers {
            assert_eq!(a.is_err(), kept, "fails {fails}: {a:?}");
        }
        drop(v);
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "fails {fails}: {left:?}");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A merge gives each output its envelope where the output is
/// finished, on the merge's own thread, and the write is a wait that
/// holds nothing of the merge's inputs (`MergeRest::unheld`): the cache
/// goes on giving back under it. Left under the merge's hold the
/// evictor waited every such write out, fifty megabytes sealed and
/// synced at a time, and the readers beside the merge filled the
/// cache past its budget meanwhile.
///
/// The merge is parked just before its first output's envelope is
/// written, with every seal landed so that the envelope at the gate
/// is the merge's; a handle then reads several times the cache, and
/// the cache has to have given most of that back while the merge
/// stands there. Its hold left standing, it gives back nothing.
#[test]
fn a_merge_writing_an_envelope_holds_nothing_of_the_cache() {
    let dir = std::env::temp_dir().join(format!(
        "supdb-next-cipher-merge-envelope-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let cache: u64 = 2 << 20;
    // The compact form off: its builds read through the cache beside
    // the merge and announce their files' sizes in the count this
    // reads for the merge's output (`vault::expect`), which with the
    // controller on as shipped they did, six megabytes of them.
    let opts = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(6).cache_bytes(cache)),
        seal_bytes: 256 << 10,
        partition_bytes: Some(256 << 10),
        l0_trigger: 2,
        zpages: ZPages::Off,
        ..Options::default()
    };
    let n = 200_000u32;
    let key = |i: u32| format!("k{i:08}").into_bytes();
    let val = |i: u32, round: u8| {
        let mut v = format!("value {i:08} of round {round} ").into_bytes();
        v.resize(100, b'x');
        v
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..n {
        db.append(&key(i), &val(i, 0));
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.hold_merge_start(true);
    for round in 1..=3u8 {
        for i in (0..n).step_by(41) {
            db.put(&key(i), &val(i, round));
            if i % 500 < 41 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.seal().unwrap();
    }
    // A merge held before it reads, and no seal left to write an
    // envelope of its own.
    crate::bytes::wait_for("a merge over the pieces and the seals' landings", || {
        db.in_flight() == (false, true)
    });
    let gate = vault::tests::gate_persists(&dir);
    db.hold_merge_start(false);
    crate::bytes::wait_for("the merge's first output at its envelope", || {
        vault::tests::persist_gate_reached(&dir)
    });
    let pager = db.shared.pager.clone().expect("a store under a cipher");
    let before = pager.counts();
    // A handle reads the store's first third, several times the cache.
    let r = db.reader().unwrap();
    let mut from = key(0);
    let mut seen = 0usize;
    while seen < n as usize / 3 {
        let mut last = Vec::new();
        let got = r
            .scan(&from, 500, |k, _| {
                last.clear();
                last.extend_from_slice(k);
            })
            .unwrap();
        assert!(got > 0, "the scan ran out at {seen}");
        seen += got;
        last.push(0);
        from = last;
    }
    let read = (pager.counts().fills - before.fills) * pager::CHUNK as u64;
    assert!(
        read > 3 * cache,
        "the handle read {read} bytes through the cache, which is no test of it"
    );
    // The merge still stands at its gate, and the cache has given back
    // what the handle read past the budget, or does so now.
    let gave = || pager.counts().evicted_bytes - before.evicted_bytes;
    crate::bytes::wait_for_with(
        || gave() >= read - 2 * cache,
        || {
            format!(
                "the cache to give back the {read} bytes a handle read while a merge wrote \
                     an envelope, all but twice its budget: it gave back {}: {:?}",
                gave(),
                pager.counts()
            )
        },
    );
    // The output at the gate was announced where it was opened
    // (`vault::expect`): its share of the inputs' bytes, a partition's
    // worth, which the file holds by now.
    let said = db.cipher_counts().unwrap().expected;
    let parked = vault::tests::persist_gate_reached(&dir);
    drop(gate);
    assert!(parked, "the merge left its gate");
    assert!(
        (128 << 10..=1 << 20).contains(&said),
        "a merge's first output announced as {said} bytes"
    );
    // The merge goes on from where it stood, over inputs whose pages
    // the cache gave back under it meanwhile: every key it was lent
    // before the write is asked for again, and the store reads as it
    // was written.
    db.settle().unwrap();
    // Every output of the merges was announced, at about what the
    // store holds: twenty megabytes of records and their index.
    let said = db.cipher_counts().unwrap().expected;
    assert!(
        (16 << 20..=64 << 20).contains(&said),
        "the merges' outputs announced as {said} bytes"
    );
    let mut at = 0u32;
    let mut from = key(0);
    while at < n {
        let mut last = Vec::new();
        let got = r
            .scan(&from, 1000, |k, v| {
                let round = if at.is_multiple_of(41) { 3 } else { 0 };
                assert_eq!(k, key(at).as_slice(), "the key at rank {at}");
                assert_eq!(v, val(at, round).as_slice(), "the value of key {at}");
                at += 1;
                last.clear();
                last.extend_from_slice(k);
            })
            .unwrap();
        assert!(got > 0, "the scan ran out at {at}");
        last.push(0);
        from = last;
    }
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The fsyncs of the directory that name what a merge and a seal wrote
/// under a cipher -- the merge's own at its end, the seal's in its
/// envelope's write (`Vault::persist`) -- are made through descriptions
/// held from before those names were made (`vault::HeldDir`), so a
/// failed fsync of the directory another party's description reported
/// while they wrote is reported to them. Each is parked at an envelope
/// (`vault::tests::gate_persists`) while the directory is marked failed
/// as a real failure leaves it (`vault::mark_failed_dir`): the merge
/// fails, and its failure is the next settle's answer; the seal, whose
/// readable landing's fsync was made before the mark, fails at its
/// envelope's and stops the queue.
#[cfg(target_os = "linux")]
#[test]
fn a_merge_and_a_seal_under_a_cipher_hear_of_a_directory_fsync_failed_while_they_wrote() {
    let heard = "a sync of this directory failed through another description";
    let key = |i: u32| format!("k{i:08}").into_bytes();
    let opts = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(6)),
        seal_bytes: 256 << 10,
        partition_bytes: Some(256 << 10),
        l0_trigger: 2,
        zpages: ZPages::Off,
        ..Options::default()
    };
    // The merge.
    let dir = std::env::temp_dir().join(format!(
        "supdb-next-cipher-merge-heard-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let n = 40_000u32;
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    for i in 0..n {
        db.append(&key(i), &[b'v'; 100]);
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.hold_merge_start(true);
    for round in 1..=2u8 {
        for i in (0..n).step_by(41) {
            db.put(&key(i), &[round; 100]);
        }
        db.commit().unwrap();
        db.seal().unwrap();
    }
    crate::bytes::wait_for("a merge held before it reads, every seal landed", || {
        db.in_flight() == (false, true)
    });
    let gate = vault::tests::gate_persists(&dir);
    db.hold_merge_start(false);
    crate::bytes::wait_for("the merge's first output at its envelope", || {
        vault::tests::persist_gate_reached(&dir)
    });
    vault::mark_failed_dir(&dir);
    drop(gate);
    match db.settle() {
        Ok(()) => panic!("the merge named its outputs over a failed fsync it never heard of"),
        Err(e) => assert!(e.to_string().contains(heard), "the merge's failure: {e}"),
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    // The seal.
    let dir = std::env::temp_dir().join(format!(
        "supdb-next-cipher-seal-heard-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..2000u32 {
        db.append(&key(i), &[b'v'; 100]);
    }
    db.commit().unwrap();
    let gate = vault::tests::gate_persists(&dir);
    db.seal().unwrap();
    crate::bytes::wait_for(
        "the seal's readable landing and its envelope at the gate",
        || db.levels() != (0, 0) && vault::tests::persist_gate_reached(&dir),
    );
    vault::mark_failed_dir(&dir);
    drop(gate);
    crate::bytes::wait_for("the seal's end", || !db.in_flight().0);
    assert!(
        db.seals_wedged(),
        "the seal named its envelope over a failed fsync it never heard of"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A read settles what was written since its handle last looked before
/// it walks, and in a store under a cipher that settle rests as it
/// goes (`Reader::rest_ahead`): the cache gives back what the keys
/// before were resolved through. One pin long, a scan after a backlog
/// of scattered writes read an index's stride and a record a key into
/// a cache that could give none of it back.
///
/// Keys whose heads are not the whole of them, so that a resolve
/// reads its record, in a store many times its cache; a backlog the
/// commits leave unfiled; then one scan, through the writer and through
/// a handle of its own, with the cache's peak over the scan held to its
/// budget and a read's slack. The writer's backlog is a write every
/// sixtieth key, and the handle's one at the first record of each block:
/// the writes whose block the index's samples do not say, which are those a
/// handle's settle still reads a record for (`Reader::lazy_block`).
#[test]
fn a_reads_settle_ahead_of_its_walk_gives_the_cache_back() {
    for through_handle in [false, true] {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-cipher-settle-rests-{through_handle}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cache: u64 = 2 << 20;
        let opts = Options {
            encryption: Encryption::Cipher(vault::tests::cipher(8).cache_bytes(cache)),
            seal_bytes: 256 << 10,
            partition_bytes: Some(256 << 10),
            l0_trigger: 2,
            // The backlog is the read's to settle: no commit files it.
            upkeep: Upkeep::Inline,
            forms_settle_every: false,
            forms_settle_backlog_pct: 100,
            ..Options::default()
        };
        let n = 300_000u32;
        let key = |i: u32| format!("k{i:08}-of-a-key-longer-than-its-head").into_bytes();
        let val = |i: u32, round: u8| {
            let mut v = format!("value {i:08} of round {round} ").into_bytes();
            v.resize(100, b'x');
            v
        };
        let mut db = Db::create(&dir, opts).unwrap();
        for i in 0..n {
            db.append(&key(i), &val(i, 0));
            if i % 500 == 499 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let h = db.reader().unwrap();
        // Through the writer or through the handle, as the turn says.
        fn scan10(db: &Db, h: &Reader, handle: bool, from: &[u8]) -> usize {
            let mut got = 0usize;
            let f = |_: &[u8], _: &[u8]| got += 1;
            if handle {
                h.scan(from, 10, f).unwrap();
            } else {
                db.scan(from, 10, f).unwrap();
            }
            got
        }
        fn values(db: &Db, h: &Reader, handle: bool, k: &[u8]) -> Vec<Vec<u8>> {
            let mut got = Vec::new();
            let f = |v: &[u8]| got.push(v.to_vec());
            if handle {
                h.read_all(k, f).unwrap();
            } else {
                db.read_all(k, f).unwrap();
            }
            got
        }
        // A scan first: the block cache is in use and scans are near.
        assert_eq!(scan10(&db, &h, through_handle, &key(0)), 10);
        let backlog: Vec<u32> = if through_handle {
            let _op = db.op();
            let mut firsts = Vec::new();
            let mut lo = 0u32;
            for s in db.segs().iter().filter(|s| s.level > 0) {
                let end = lo + s.blob.keys() as u32;
                firsts.extend((lo..end).step_by(CACHE_BLOCK));
                lo = end;
            }
            assert_eq!(lo, n, "premise: the partitions hold every key");
            firsts
        } else {
            (0..n).step_by(60).collect()
        };
        for (c, &i) in backlog.iter().enumerate() {
            db.append(&key(i), &val(i, 1));
            if c % 100 == 99 {
                db.commit().unwrap();
                // The builder the first commit starts, joined: as in
                // `a_reads_rest_waits_for_a_cache_another_reader_holds`.
                if c == 99 {
                    db.settle().unwrap();
                }
            }
        }
        db.commit().unwrap();
        // The premise: the backlog is the scan's to settle, every write
        // of it but the two commits' that file theirs, where the scan is
        // the writer's; a handle's forms are filed by its own reads.
        if !through_handle {
            let written = backlog.len();
            let unfiled = writer_unfiled(&db);
            assert!(
                unfiled + 200 >= written,
                "{unfiled} of the backlog's {written} writes left for the scan to settle"
            );
        }
        let pager = db.shared.pager.clone().expect("a store under a cipher");
        crate::bytes::wait_for_with(
            || pager.held() <= pager.budget(),
            || {
                format!(
                    "handle {through_handle}: the cache back under its budget before the \
                         scan: {:?}",
                    pager.counts()
                )
            },
        );
        // The evictor's time off its core so far, by the kernel's count
        // of the thread's wait to run, beside the pager's own waits for
        // the readers' pins.
        let off_ns = |tid: i64, waited_us: u64| -> u64 {
            let delay = std::fs::read_to_string(format!("/proc/self/task/{tid}/schedstat"))
                .ok()
                .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
                .unwrap_or(0);
            delay.saturating_add(waited_us.saturating_mul(1000))
        };
        pager.restart_peak();
        let before = pager.counts();
        let (off0, t0) = (
            off_ns(before.evictor_tid, before.waited_us),
            std::time::Instant::now(),
        );
        assert_eq!(scan10(&db, &h, through_handle, &key(1)), 10);
        let c = pager.counts();
        let (off, wall) = (
            off_ns(c.evictor_tid, c.waited_us).saturating_sub(off0),
            (t0.elapsed().as_nanos() as u64).max(1),
        );
        let read = (c.fills - before.fills) * pager::CHUNK as u64;
        let adopted = c.adopted_bytes - before.adopted_bytes;
        assert!(
            read > 6 * cache,
            "handle {through_handle}: the scan's settle read {read} bytes through the \
                 cache, which is no test of it: {c:?}"
        );
        // Past the budget by what a caller's read may be before it
        // waits (`pager::Pager::swamped`) and the megabyte the cache
        // gives back at a time, and by what the scan read into it while
        // the evictor could not give back -- off its core or waiting out
        // pins -- at the scan's own rate. The bound is soft by design: a
        // reader past the swamp line breathes and reads on
        // (`Pager::breathe_swamped`), so a fixed slack read a busy
        // machine's scheduling, as the room-following test's did.
        let slack: u64 = 10 << 20;
        let allowed = (u128::from(read) * u128::from(off.min(wall)) / u128::from(wall)) as u64;
        assert!(
            c.peak < cache + slack + allowed,
            "handle {through_handle}: the cache held {} bytes through one scan's settle, \
                 over a budget of {cache}, a slack of {slack} and {allowed} of the {read} read \
                 while the evictor was off for {off} ns of {wall} ({adopted} adopted): {c:?}",
            c.peak
        );
        // And what was written reads back, a key written twice and
        // its neighbour written once.
        let twice = backlog[7];
        assert_eq!(
            values(&db, &h, through_handle, &key(twice)),
            [val(twice, 0), val(twice, 1)]
        );
        assert_eq!(
            values(&db, &h, through_handle, &key(twice + 1)),
            [val(twice + 1, 0)]
        );
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A read's rest waits where the cache is far past its budget
/// (`Reader::read_rest`, `pager::Pager::breathe_swamped`): a wait with
/// an end, holding nothing, counted as a breath. Another handle stands
/// inside a scan's callback here, so nothing the cache holds can be
/// given back, and a scan through the writer settles a backlog several
/// times the cache beside it: every look of that settle finds the
/// cache past its second line and waits a breath before it reads on,
/// which is what bounds a cache nobody can empty to what its readers
/// read between two waits.
#[test]
fn a_reads_rest_waits_for_a_cache_another_reader_holds() {
    let dir = std::env::temp_dir().join(format!(
        "supdb-next-cipher-rest-waits-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let cache: u64 = 2 << 20;
    let opts = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(10).cache_bytes(cache)),
        seal_bytes: 256 << 10,
        partition_bytes: Some(256 << 10),
        l0_trigger: 2,
        upkeep: Upkeep::Inline,
        forms_settle_every: false,
        forms_settle_backlog_pct: 100,
        ..Options::default()
    };
    let n = 300_000u32;
    let key = |i: u32| format!("k{i:08}-of-a-key-longer-than-its-head").into_bytes();
    let val = |i: u32, round: u8| {
        let mut v = format!("value {i:08} of round {round} ").into_bytes();
        v.resize(100, b'x');
        v
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..n {
        db.append(&key(i), &val(i, 0));
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(db.scan(&key(0), 10, |_, _| {}).unwrap(), 10);
    // The other handle first: a handle made over a backlog settles it
    // where it is made.
    let g = db.reader().unwrap();
    for (c, i) in (0..n).step_by(60).enumerate() {
        db.append(&key(i), &val(i, 1));
        if c % 100 == 99 {
            db.commit().unwrap();
            // The first commit after a scan files its batch and starts
            // the writer's builder ahead over the state it leaves
            // (`Reader::fill_forms`), and the commit after the builder
            // posts files every write before it. Joined here, its post
            // falls at the next commit, and the rest of the backlog is
            // the scan's.
            if c == 99 {
                db.settle().unwrap();
            }
        }
    }
    db.commit().unwrap();
    // The premise: the backlog is the scan's to settle, every write of
    // it but the two commits' that file theirs.
    let written = (0..n).step_by(60).count();
    let unfiled = writer_unfiled(&db);
    assert!(
        unfiled + 200 >= written,
        "{unfiled} of the backlog's {written} writes left for the scan to settle"
    );
    let pager = db.shared.pager.clone().expect("a store under a cipher");
    let first = key(n - 1);
    std::thread::scope(|s| {
        // The other reader, inside its callback until the channel's
        // sender goes, which it does when this closure ends, a failed
        // assertion's unwinding included.
        let (parked, here) = std::sync::mpsc::channel::<()>();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        s.spawn(move || {
            g.scan(&first, 1, |_, _| {
                let _ = parked.send(());
                let _ = wait.recv();
            })
            .unwrap();
        });
        here.recv().unwrap();
        // A pass the evictor began before the reader's last pin may
        // still give back what the reader never took, a nap after the
        // reader parks; every pass begun from here stands in a later
        // era and has the reader pinned before it.
        let era = pager.era_now();
        let before = pager.counts();
        assert_eq!(db.scan(&key(1), 10, |_, _| {}).unwrap(), 10);
        let c = pager.counts();
        let read = (c.fills - before.fills) * pager::CHUNK as u64;
        assert!(
            read > 6 * cache,
            "the scan's settle read {read} bytes through the cache, which is no test of \
                 it: {c:?}"
        );
        assert!(
            pager.freed_era() <= era,
            "the cache gave back under a reader that held it, in the evictor's era {}, \
                 past the era {era} the reader had parked in: {c:?}",
            pager.freed_era()
        );
        assert!(
            c.breaths > before.breaths,
            "a read's rest never waited for a cache it had taken to {} bytes over a \
                 budget of {cache}: {c:?}",
            c.held
        );
        drop(go);
    });
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A look inside a read rests where the read is its handle's
/// outermost, and nowhere else: a read inside another read's callback
/// is lent what the outer read is, whose callback reads the key and
/// value it was handed after the inner read returns, and a rest there
/// would let the cache give their page back. A rest is the slot's
/// `page` moved to the epoch as it stands (`Readers::page_pin`), which
/// is what the cache's evictor reads; the epoch is moved between the
/// pin and each look so that a rest shows. A bounds walk's rest is held
/// to the same. A handle that holds a snapshot and one beside whose read a
/// cursor stands rest as any other: the read is as much the only one that
/// was lent anything.
#[test]
fn a_look_rests_in_a_handles_outermost_read_and_in_no_read_inside_it() {
    let dir = std::env::temp_dir().join(format!(
        "supdb-next-cipher-look-depth-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(9)),
        ..Options::default()
    };
    let db = Db::create(&dir, opts).unwrap();
    let h = db.reader().unwrap();
    assert_eq!(h.looks, LOOKS_READER_RESTS);
    assert_eq!(h.fs().abandoned.get(), REST_HERE);
    let readers = &db.shared.readers;
    let look = |r: &Reader| assert!(!r.abandon_asked(), "a look gives nothing up");
    let bound = |r: &Reader| r.bounds_rest();
    let held = db.reader().unwrap();
    held.snapshot();
    let beside = db.reader().unwrap();
    let stands = beside.cursor(b"", 10);
    let (own, theirs) = (db.r.pin_slot.unwrap(), h.slot.unwrap());
    let (snap, by) = (held.slot.unwrap(), beside.slot.unwrap());
    for (r, slot, who, rest) in [
        (&h, theirs, "a handle", &look as &dyn Fn(&Reader)),
        (&db.r, own, "the writer in a read", &look),
        (&held, snap, "a snapshot's handle", &look),
        (&beside, by, "a handle with a cursor", &look),
        (&h, theirs, "a handle's bounds", &bound),
        (&db.r, own, "the writer's bounds in a read", &bound),
        (&held, snap, "a snapshot's bounds", &bound),
        (&beside, by, "the bounds of a handle with a cursor", &bound),
    ] {
        let page = || readers.slots[slot].page.load(AtomicOrdering::SeqCst);
        let outer = r.entered();
        r.zcensus_begin(false);
        let epoch = readers.bump();
        assert!(page() < epoch, "{who}: nothing has rested yet");
        {
            let inner = r.entered();
            rest(r);
            assert!(page() < epoch, "{who}: a look inside a nested read rested");
            drop(inner);
        }
        rest(r);
        assert_eq!(page(), epoch, "{who}: a look in the outermost read rests");
        drop(outer);
    }
    // The upkeep thread's pass has no caller to be lent anything, and rests
    // at whatever depth its bounds are walked, as its looks do.
    let u = db.r.understudy();
    let page = || {
        readers.slots[u.pin_slot.unwrap()]
            .page
            .load(AtomicOrdering::SeqCst)
    };
    let (outer, inner) = (u.entered(), u.entered());
    let epoch = readers.bump();
    assert!(page() < epoch, "a pass: nothing has rested yet");
    u.bounds_rest();
    assert_eq!(page(), epoch, "a pass's bounds rest");
    drop((inner, outer));
    drop(u);
    // A cursor's walk of a page is a call as a read is: alone it rests, and
    // the slot holds nothing once it ends; in a read's callback it leaves
    // what the read is lent.
    let page = || readers.slots[by].page.load(AtomicOrdering::SeqCst);
    for rest in [&look as &dyn Fn(&Reader), &bound] {
        assert_eq!(page(), u64::MAX, "premise: a cursor alone holds nothing");
        let walk = PageHold::of(&beside);
        assert_ne!(page(), u64::MAX, "a walk holds what it reads");
        let epoch = readers.bump();
        rest(&beside);
        assert_eq!(page(), epoch, "a look in a cursor's walk rests");
        drop(walk);
        assert_eq!(page(), u64::MAX, "the walk's end leaves the cursor");
        let read = beside.entered();
        let walk = PageHold::of(&beside);
        let epoch = readers.bump();
        rest(&beside);
        assert!(page() < epoch, "a walk inside a read rested");
        drop(walk);
        assert!(page() < epoch, "and its end is not the read's");
        drop(read);
    }
    drop(stands);
    drop((h, held, beside));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The walk of a table's bounds holds a rest's worth of the store and no
/// more, whatever it passes, under the pin of the writer's operation as a
/// landing makes it: the keys of the partition at its blocks' starts, the
/// keys of a piece that tie with one, and of the heads between two starts a
/// stride. What it answers is where each block's first key falls in the piece.
#[test]
fn a_bounds_walk_holds_a_rests_worth_whatever_it_passes() {
    const KEYS: u32 = 400_000;
    // A piece whose keys are their heads and tie the partition's, so that
    // the walk reads the partition's alone; and one head for them all, with
    // keys of two lengths, so that a step reads each of the piece's it
    // passes.
    type KeyOf = fn(u32) -> Vec<u8>;
    let shapes: [(&str, KeyOf); 2] = [
        ("heads", |i| {
            let pad = (i as usize + 1) % 2 * 100;
            format!("{:08}{:.>pad$}", i.div_ceil(2) * 200, "").into_bytes()
        }),
        ("tied", |i| {
            let pad = 90 + i as usize % 2;
            let run = i / (2 * KEYS - 2);
            format!("{run}{:->10}{i:07}{:.>pad$}", "", "").into_bytes()
        }),
    ];
    for (what, key) in shapes {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-cipher-bounds-{what}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let o = Options {
            encryption: Encryption::Cipher(vault::tests::cipher(7).cache_bytes(4 << 20)),
            seal_bytes: 256 << 20,
            partition_bytes: Some(256 << 20),
            l0_trigger: 100,
            ..Options::default()
        };
        let mut db = Db::create(&dir, o.clone()).unwrap();
        for i in 0..KEYS {
            db.put(&key(2 * i), &[7; 100]);
        }
        db.flush().unwrap();
        db.settle().unwrap();
        for i in 0..KEYS {
            db.put(&key(2 * i + 1), b"between");
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        drop(db);
        let db = Db::open(&dir, o).unwrap();
        // The indexes' top levels read, which their first seek reads the
        // heads whole for, and the heads given back.
        let segs = {
            let _op = db.op();
            db.segs().iter().for_each(|s| s.ord.top_now());
            db.segs().to_vec()
        };
        let pager = db.shared.pager.as_ref().unwrap();
        crate::bytes::wait_for("the cache emptied", || {
            for s in &segs {
                s.ord.advise_dontneed();
                s.raw().advise_dontneed();
            }
            pager.held() == 0
        });
        let _op = db.op();
        assert_eq!(
            segs.iter().map(|s| s.level > 0).collect::<Vec<_>>(),
            [true, false],
            "{what}: premise: a piece over a partition"
        );
        let (seg, p) = (&segs[0], &segs[1]);
        let held = |of: &str| {
            let peak = pager.counts().peak;
            assert!(peak < 10 << 20, "{what}: {of} held {peak} bytes");
            let _ = db.r.build_rest();
            pager.restart_peak();
        };
        let _ = db.r.build_rest();
        pager.restart_peak();
        let before = pager.counts().fills;
        let last = key(2 * KEYS - 4);
        assert_eq!(
            advance_piece(
                p,
                0,
                p.blob.keys(),
                &last,
                &db.r,
                &std::cell::Cell::new(None)
            ),
            p.blob.keys() - 2,
            "{what}"
        );
        if what == "heads" {
            let read = pager.counts().fills - before;
            assert!(read > 0, "premise: a step reads heads that were not here");
            assert!(read < 100, "a step over every key read {read} chunks");
        }
        held("a step");
        let walks = AtomicU64::new(0);
        bound_pieces_of(&segs, None, db.r.bounds_by_heads(), &walks, &db.r).unwrap();
        assert_eq!(walks.load(AtomicOrdering::Relaxed), 1, "{what}");
        let at = p.bounds.get(seg.blob.id()).unwrap();
        for (b, &i) in at.iter().enumerate().skip(1).take(seg.blocks() - 1) {
            assert_eq!(i as usize, b * CACHE_BLOCK, "{what}: block {b}");
        }
        held("the walk");
        drop(_op);
        drop(segs);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The bounds of a piece and of the snapshot against a partition whose keys
/// are in two groups of one head each, under a cipher: a walk reads each of
/// the source's keys once and a few a block, and finds what every boundary's
/// record gives.
#[test]
fn a_bounds_walk_under_a_cipher_reads_a_group_of_one_head_once() {
    const GROUP: usize = 16_000;
    let dir = std::env::temp_dir().join(format!("supdb-next-cipher-group-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(7)),
        l0_trigger: 100,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let fill = |db: &mut Db, step: usize, tail: &str| {
        for g in ["a", "b"] {
            for i in (0..GROUP).step_by(step) {
                db.put(format!("{g}/orders/{i:012}{tail}").as_bytes(), b"v");
            }
        }
        db.commit().unwrap();
    };
    fill(&mut db, 1, "");
    db.flush().unwrap();
    db.settle().unwrap();
    // Keys of two lengths, so that each that ties is read, past a stride of
    // the piece's heads between two boundaries' groups.
    fill(&mut db, 7, "/x");
    fill(&mut db, 5, "/line");
    db.seal().unwrap();
    db.settle().unwrap();
    let _op = db.op();
    let segs = db.segs();
    assert_eq!(
        segs.iter().map(|s| s.level > 0).collect::<Vec<_>>(),
        [true, false],
        "the premise: a piece over one partition"
    );
    let (seg, p) = (&segs[0], &segs[1]);
    assert!(p.blob.keys() > 4 * crate::ordindex::TOP_STRIDE);
    let key_at = |r: usize, out: &mut Vec<u8>| db.r.cache_key_at(seg, r, out);
    let counts = &db.shared.asks;
    let walk = |by_heads| {
        BOUNDS_READ.set(0);
        let at = piece_bounds_rested(seg, p, (by_heads, counts), &db.r, &key_at).unwrap();
        (at, BOUNDS_READ.get())
    };
    let (by_records, _) = walk(false);
    let (at, read) = walk(true);
    assert_eq!(at, by_records);
    let most = p.blob.keys() + 4 * seg.blocks();
    assert!(read <= most, "{read} keys read, past {most}");
    drop(_op);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The bounds a scan walks for a build rest, so the scan's cursor over the
/// partition is put down first, in a store under a cipher, and stays where it
/// stands once they are walked.
#[test]
fn a_scans_cursor_is_put_down_before_the_bounds_its_build_walks() {
    let mut db = store_of_keys("put-down", 5_000);
    db.put(&rest_key(9), b"over");
    db.commit().unwrap();
    db.scan(&rest_key(0), 1, |_, _| {}).unwrap();
    let _op = db.op();
    let seg = &db.segs()[0];
    let keys = db.r.fs().scan_keys.borrow();
    let unsealed = &keys.as_ref().expect("the scan's snapshot").1;
    let table = db.r.make_table(seg, &[], unsealed).unwrap();
    let mut pr = PartReader::new(&db.r, seg);
    pr.at = 7;
    db.r.snap_ahead(&mut pr, &table, seg, unsealed).unwrap();
    assert_eq!(pr.at, usize::MAX, "put down");
    assert!(table.snap_at.get().is_some(), "and the bounds walked");
    pr.at = 7;
    db.r.snap_ahead(&mut pr, &table, seg, unsealed).unwrap();
    assert_eq!(pr.at, 7, "nothing walked, and it stands");
}

/// A settled store of `n` keys under a cipher.
fn store_of_keys(name: &str, n: u32) -> Db {
    store_of_keys_sealed_at(name, n, Options::default().seal_bytes)
}

fn store_of_keys_sealed_at(name: &str, n: u32, seal_bytes: usize) -> Db {
    let dir = std::env::temp_dir().join(format!("supdb-next-keys-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(
        &dir,
        Options {
            encryption: Encryption::Cipher(vault::tests::cipher(7)),
            seal_bytes,
            ..Options::default()
        },
    )
    .unwrap();
    for i in 0..n {
        db.put(&rest_key(i), &i.to_le_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db
}

fn rest_key(i: u32) -> Vec<u8> {
    format!("rest{i:08}").into_bytes()
}

/// What `Db` answers through `&self` can be asked while a cursor of the
/// store stands, whose slot says it holds nothing: each look begins as a
/// read does (`Db::look`), holds for its length, and leaves the cursor as
/// it was.
#[cfg(feature = "testing")]
#[test]
fn a_look_through_the_store_beside_a_cursor_of_it_begins_as_a_read() {
    let db = store_of_keys("look-beside-cursor", 3 * SCAN_REST as u32);
    let mut c = db.cursor(b"", usize::MAX);
    c.next_value().unwrap().unwrap();
    assert_eq!(held_from(&db.r), None, "premise: the cursor rests");
    type Look = fn(&Db);
    let looks: [(&str, Look); 6] = [
        ("segments", |db| assert!(db.segments() > 0)),
        ("ranges", |db| drop(db.partition_ranges())),
        ("names", |db| drop(db.piece_names())),
        ("frozen", |db| assert_eq!(db.frozen_tables(), 0)),
        ("sharing", |db| assert!(!db.sharing())),
        ("ordered", |db| assert!(!db.live_ordered())),
    ];
    for (name, look) in looks {
        look(&db);
        assert_eq!(held_from(&db.r), None, "{name}: the cursor rests on");
    }
    let mut left = 1;
    while c.next_value().unwrap().is_some() {
        left += 1;
    }
    assert_eq!(left, 3 * SCAN_REST);
}

/// A scan of a store whose every value lies in line reads no record to
/// size its walk: a segment says by its count of blocks that it holds none
/// out of line. Asked of its file's length, a segment with an index of its
/// keys read as one that may, and a scan read each record it was to hand
/// over once more, looking for such a value.
#[test]
fn a_scan_of_values_in_line_reads_no_record_to_be_sized() {
    let db = store_of_keys("in-line", 60_000);
    let r = db.reader().unwrap();
    assert!(r.segs().iter().all(|s| s.raw().blocks() == 0), "premise");
    let looks = || crate::blob::APART_LOOKS.with(|n| n.get());
    let before = looks();
    for n in [10, 100, 5000] {
        let mut seen = 0;
        r.scan(&rest_key(7), n, |_, _| seen += 1).unwrap();
        assert_eq!(seen, n);
    }
    assert_eq!(looks(), before, "records read to size the scans");
}

/// A scan that asks ahead (`ReadAdvice::Prefetch`) hands over every key of a
/// store under a cipher that holds deleted ones, whose walks stop at their
/// bytes and say where (`Reader::scan_walk`): none is cut into the windows of
/// the asks, whose walks say nothing of where they ended.
#[test]
fn a_scan_that_asks_ahead_past_deleted_keys_reaches_the_end() {
    const KEYS: u32 = 3 * SCAN_REST as u32;
    let dir = std::env::temp_dir().join(format!("supdb-next-ask-stops-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(7)),
        read_advice: ReadAdvice::Prefetch,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..KEYS {
        db.put(&rest_key(i), &[7; 8000]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    for i in (0..KEYS).step_by(3) {
        db.delete(&rest_key(i));
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    {
        let _e = r.entered();
        let fits = r.rest_keys(b"", SCAN_REST);
        assert_eq!(fits, None, "premise: walks that stop at their bytes");
    }
    assert!(page_of(r.state().mean_key_bytes, 1) < SCAN_REST, "premise");
    let mut seen = Vec::new();
    r.scan(b"", usize::MAX, |k, _| seen.push(k.to_vec()))
        .unwrap();
    let want: Vec<_> = (0..KEYS).filter(|i| i % 3 != 0).map(rest_key).collect();
    assert!(seen == want, "{} keys of {}", seen.len(), want.len());
    drop((r, db));
    let _ = std::fs::remove_dir_all(&dir);
}

/// What `r`'s slot says of what it holds of the store's files
/// (`Slot::page`): `None` where it says it holds nothing.
fn held_from(r: &Reader) -> Option<u64> {
    match r.own().page.load(AtomicOrdering::SeqCst) {
        u64::MAX => None,
        at => Some(at),
    }
}

/// A cursor advanced to its next page, run to its end or dropped inside
/// another read's callback, on the same handle, leaves what the slot says
/// to that read: from where the read began it holds what it was lent. Said
/// again from the cursor's step, with the epoch moved on by a pass of the
/// cache's evictor, the slot let the pass free what the read still walked;
/// and said to hold nothing at the read's end, with no cursor left to say
/// otherwise, it left every later read of the handle unprotected.
#[test]
fn a_cursors_step_inside_a_reads_callback_leaves_the_slots_word_to_the_read() {
    let n = 3 * SCAN_REST as u32;
    let db = store_of_keys("cursor-in-callback", n);
    type Step = fn(&mut Option<Cursor<'_>>);
    let steps: [(&str, Step, bool); 3] = [
        (
            "advanced",
            |c| {
                let c = c.as_mut().unwrap();
                for _ in 0..SCAN_REST {
                    c.next_value().unwrap().unwrap();
                }
            },
            true,
        ),
        (
            "run to its end",
            |c| while c.as_mut().unwrap().next_value().unwrap().is_some() {},
            false,
        ),
        ("dropped", |c| drop(c.take()), false),
    ];
    for (name, step, stands) in steps {
        for point in [false, true] {
            let r = db.reader().unwrap();
            let mut c = Some(r.cursor(b"", usize::MAX));
            c.as_mut().unwrap().next_value().unwrap().unwrap();
            assert_eq!(held_from(&r), None, "premise: the cursor rests");
            let mut calls = 0;
            let mut see = || {
                calls += 1;
                let from = held_from(&r);
                assert!(from.is_some(), "{name}: the read holds what it is lent");
                r.shared.readers.epoch.fetch_add(1, AtomicOrdering::SeqCst);
                step(&mut c);
                assert_eq!(held_from(&r), from, "{name}: the read's word moved");
            };
            if point {
                r.read_all(&rest_key(1), |_| see()).unwrap();
            } else {
                r.scan(b"", 1, |_, _| see()).unwrap();
            }
            assert_eq!(calls, 1);
            assert_eq!(held_from(&r).is_none(), stands, "{name}: after the read");
            r.read_all(&rest_key(2), |_| {
                assert!(held_from(&r).is_some(), "{name}: a later read holds");
            })
            .unwrap();
            drop(c);
            r.read_all(&rest_key(2), |_| assert!(held_from(&r).is_some()))
                .unwrap();
        }
    }
}

/// A handle in whose operations nothing but cursors is in progress says it
/// holds nothing: from a cursor's making, after its last page, with one of
/// two cursors ended, and under a snapshot, whose cursors rest as any
/// handle's do.
#[test]
fn a_handle_with_cursors_alone_in_progress_says_it_holds_nothing() {
    let db = store_of_keys("cursors-alone", 3 * SCAN_REST as u32);
    for snap in [false, true] {
        let r = db.reader().unwrap();
        if snap {
            r.snapshot();
        }
        let mut short = r.cursor(b"", 10);
        assert_eq!(held_from(&r), None, "snapshot {snap}: made, nothing read");
        short.next_value().unwrap().unwrap();
        assert_eq!(held_from(&r), None, "snapshot {snap}: at its last page");
        let mut long = r.cursor(b"", usize::MAX);
        for _ in 0..=SCAN_REST {
            long.next_value().unwrap().unwrap();
        }
        assert_eq!(held_from(&r), None, "snapshot {snap}: two at rest");
        drop(short);
        assert_eq!(held_from(&r), None, "snapshot {snap}: one of two dropped");
        r.scan(b"", 1, |_, _| {
            assert!(held_from(&r).is_some(), "snapshot {snap}: a read holds");
        })
        .unwrap();
        assert_eq!(held_from(&r), None, "snapshot {snap}: the read ended");
        while long.next_value().unwrap().is_some() {}
        assert_eq!(held_from(&r).is_none(), snap, "snapshot {snap}: none left");
        drop(long);
        r.release();
        r.read_all(&rest_key(1), |_| assert!(held_from(&r).is_some()))
            .unwrap();
    }
}

/// The writer's operations hold what they read beside a cursor of the
/// store's own handle that is still in progress after its caller forgot it
/// (`std::mem::forget`), each from its own start, so that the cache gives
/// back what was read before; and a look through `&` holds beside one that
/// stands.
#[test]
fn a_writers_operation_beside_a_cursor_of_the_stores_holds_what_it_reads() {
    let mut db = store_of_keys("cursor-writer", 3 * SCAN_REST as u32);
    let mut c = db.cursor(b"", usize::MAX);
    c.next_value().unwrap().unwrap();
    assert_eq!(held_from(&db.r), None, "premise: at rest");
    {
        let _look = db.look();
        assert!(held_from(&db.r).is_some(), "beside one that stands");
    }
    assert_eq!(held_from(&db.r), None, "the look ended");
    std::mem::forget(c);
    {
        let _op = db.op();
        assert!(held_from(&db.r).is_some(), "beside one forgotten");
    }
    let epoch = db.shared.readers.bump();
    {
        let _op = db.op();
        assert_eq!(held_from(&db.r), Some(epoch), "the next from its own start");
    }
    db.put(b"after", b"it");
    db.commit().unwrap();
    db.read_all(b"after", |_| assert!(held_from(&db.r).is_some()))
        .unwrap();
}

/// A read that began beside a cursor and ends the handle's last operation,
/// the cursor dropped in its callback, says of the handle what the move
/// made while the cursor stood leaves it: a snapshot's pin is known to the
/// quiet sweep for one, and holds nothing of a cipher's cache, and a
/// snapshot released is neither.
#[test]
fn a_read_that_outlives_the_cursor_it_began_beside_settles_the_handles_move() {
    for paged in [false, true] {
        for release in [false, true] {
            let what = format!("cipher {paged}, release {release}");
            let mut db = if paged {
                store_of_keys(&format!("outlives-{release}"), 200)
            } else {
                let dir = std::env::temp_dir().join(format!(
                    "supdb-next-outlives-{release}-{}",
                    std::process::id()
                ));
                let _ = std::fs::remove_dir_all(&dir);
                let mut db = Db::create(&dir, Options::default()).unwrap();
                for i in 0..200 {
                    db.put(&rest_key(i), &i.to_le_bytes());
                }
                db.commit().unwrap();
                db
            };
            let r = db.reader().unwrap();
            let slot = r.slot.unwrap();
            let flagged = |r: &Reader| {
                r.shared.write_counts[slot]
                    .snapshot
                    .load(AtomicOrdering::SeqCst)
            };
            if release {
                r.snapshot();
                assert!(flagged(&r), "{what}: premise");
            }
            let mut c = Some(r.cursor(b"", usize::MAX));
            c.as_mut().unwrap().next_value().unwrap().unwrap();
            db.put(&rest_key(0), b"later");
            db.commit().unwrap();
            if release {
                r.release();
            } else {
                r.snapshot();
            }
            let mut calls = 0;
            r.read_all(&rest_key(1), |_| {
                calls += 1;
                drop(c.take());
            })
            .unwrap();
            assert_eq!(calls, 1, "{what}: premise");
            assert_eq!(r.depth.get(), 0, "{what}");
            assert!(r.moved_under.borrow().is_empty(), "{what}");
            assert_eq!(flagged(&r), !release, "{what}: what the quiet sweep reads");
            assert!(!r.snap_owed.get(), "{what}");
            assert_eq!(r.page_snap.get(), paged && !release, "{what}");
            if paged {
                assert_eq!(held_from(&r).is_none(), !release, "{what}: the slot");
            }
            assert_eq!(
                r.held.load(AtomicOrdering::Relaxed).is_null(),
                release,
                "{what}: the state held"
            );
        }
    }
}

std::thread_local! {
    /// The most of the writer's operations this thread had nested
    /// (`nested`).
    static DEEPEST: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// The keys this thread's bounds walks read (`bounds_read`).
    static BOUNDS_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A bounds walk is to read a key (`Reader::bounds_rest`).
pub(super) fn bounds_read() {
    BOUNDS_READ.set(BOUNDS_READ.get() + 1);
}

/// One of the writer's operations begins, `deep` of them in progress with
/// it (`Reader::enter_writer`).
pub(super) fn nested(deep: u32) {
    DEEPEST.set(DEEPEST.get().max(deep));
}

/// The census counts a handle's outermost operation and none begun inside
/// it, whatever the handle's depth carries beside the depth: a read while a
/// cursor stands, whose store is under a cipher, and one in the callback of
/// a read that moved the handle.
#[test]
fn the_census_takes_no_operation_inside_another_for_the_outermost() {
    let db = store_of_keys("census-outermost", 2000);
    let r = db.reader().unwrap();
    let one = r.entered();
    assert!(r.zcensus_outermost(), "alone");
    r.snapshot();
    let two = r.entered();
    assert!(r.depth.get() & MOVED != 0, "the premise");
    assert!(!r.zcensus_outermost(), "inside a call, the handle moved");
    drop((two, one));
    let c = r.cursor(b"", usize::MAX);
    let one = r.entered();
    assert!(r.depth.get() & RESTED != 0, "the premise");
    assert!(!r.zcensus_outermost(), "while a cursor stands");
    drop((one, c));
    let op = db.r.enter_writer();
    let read = db.r.entered();
    assert!(db.r.zcensus_outermost(), "a read of the writer's operation");
    drop((read, op));
}

/// The writer's operations nest -- a commit seals, and the seal takes the
/// live table -- and however deep they go the handle's depth stays under
/// the marks it carries beside it, a cursor of the store's own that nobody
/// ends beneath them included, and is known for a writer's.
#[test]
fn the_writers_nested_operations_reach_no_mark() {
    for forgotten in [false, true] {
        let mut db = store_of_keys_sealed_at(&format!("nested-{forgotten}"), 200, 4096);
        if forgotten {
            let mut c = db.cursor(b"", usize::MAX);
            c.next_value().unwrap().unwrap();
            std::mem::forget(c);
        }
        let marks = db.r.depth.get() & MARKS;
        assert_eq!(marks, if forgotten { RESTED } else { 0 }, "premise");
        let mut ops = Vec::new();
        for deep in 1..RESTED / WRITER_OP {
            ops.push(db.r.enter_writer());
            assert_eq!(db.r.depth.get() & MARKS, marks, "{deep} deep");
            assert_eq!(
                db.r.depth_plain(),
                deep * (1 + WRITER_OP) + u32::from(forgotten),
                "{deep} deep"
            );
            assert!(db.r.depth_plain() >= WRITER_OP, "{deep} deep");
        }
        // One more would carry into the marks, and is caught at its start.
        #[cfg(debug_assertions)]
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            std::mem::forget(db.r.enter_writer());
        }))
        .is_err());
        for op in ops {
            std::mem::forget(op);
            db.r.leave_writer();
        }
        assert_eq!(db.r.depth.get(), marks | u32::from(forgotten));
        // And as the store nests them: a commit that seals.
        DEEPEST.set(0);
        for i in 0..200 {
            db.put(&rest_key(i), b"sealed");
        }
        db.commit().unwrap();
        assert_eq!(DEEPEST.get(), 2);
        db.flush().unwrap();
        assert_eq!(db.r.depth.get(), marks | u32::from(forgotten));
    }
}

/// Any number of cursors standing is no operation of the writer's
/// (`WRITER_OP`): a scan inside another read's callback, whose settle looks
/// up from its work, leaves the slot's word to the read whose callback it is.
#[test]
fn cursors_past_a_16_bit_count_are_no_writers_operation() {
    let mut db = store_of_keys("cursors-many", 200);
    let r = db.reader().unwrap();
    let cursors: Vec<_> = (0..1 << 16).map(|_| r.cursor(b"", 0)).collect();
    for i in 0..200 {
        db.put(&rest_key(i), b"again");
    }
    db.commit().unwrap();
    let mut calls = 0;
    r.read_all(&rest_key(1), |_| {
        calls += 1;
        let from = held_from(&r);
        r.shared.readers.epoch.fetch_add(1, AtomicOrdering::SeqCst);
        r.scan(b"", 10, |_, _| {
            let _ = r.abandon_slow();
        })
        .unwrap();
        assert_eq!(held_from(&r), from, "the read's word moved");
    })
    .unwrap();
    assert_eq!(calls, 1);
    drop(cursors);
}

/// The call that first answers `None` ends the cursor's read, whether the
/// store's last page was a whole one or not: the handle is unpinned, and
/// what the read's end would answer is answered.
#[test]
fn a_cursors_first_none_ends_its_read_after_a_whole_last_page() {
    for n in [SCAN_REST - 1, SCAN_REST, SCAN_REST + 1, 2 * SCAN_REST] {
        let dir =
            std::env::temp_dir().join(format!("supdb-next-cursor-none-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = Db::create(&dir, Options::default()).unwrap();
        for i in 0..n as u32 {
            db.put(&rest_key(i), b"v");
        }
        db.commit().unwrap();
        let r = db.reader().unwrap();
        let mut c = r.cursor(b"", usize::MAX);
        let mut seen = 0;
        while c.next_value().unwrap().is_some() {
            seen += 1;
        }
        assert_eq!(seen, n);
        assert_eq!(r.depth.get(), 0, "{n} keys: the read ended at the `None`");
        assert!(c.next_value().unwrap().is_none());
    }
}

/// A handle past the cursors it may hold refuses one more by a panic that
/// leaves it as it was, and does not count it into the writer's operations.
#[test]
fn a_cursor_past_the_most_a_handle_holds_is_refused() {
    let dir = std::env::temp_dir().join(format!("supdb-next-cursors-most-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let db = Db::create(&dir, Options::default()).unwrap();
    let r = db.reader().unwrap();
    let first = r.cursor(b"", 1);
    // As so many made and forgotten leave the handle.
    let (depth, cursors) = (r.depth.get(), r.cursors.get());
    r.depth.set(CURSORS_MOST - 1);
    r.cursors.set(CURSORS_MOST - 1);
    let past = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        r.cursor(b"", 1);
    }));
    let said = past.expect_err("one more is refused");
    let said = said.downcast_ref::<String>().unwrap();
    assert!(said.contains("cursors at the most"), "{said}");
    assert_eq!(r.depth.get(), CURSORS_MOST - 1);
    assert_eq!(r.cursors.get(), CURSORS_MOST - 1);
    r.depth.set(depth);
    r.cursors.set(cursors);
    drop(first);
    assert_eq!(r.depth.get(), 0);
}

/// A walk of a handle's operations drawn at random, held at every step to
/// what the handle's slot, its marks and its isolation have to say.
struct CountsWalk<'a, 'w> {
    r: &'a Reader,
    /// The store's writer, which commits inside the walk's callbacks; none
    /// where the walk is of the store's own handle.
    db: Option<&'w std::cell::RefCell<Db>>,
    cursors: Vec<Cursor<'a>>,
    rng: u64,
    /// The epoch each call in progress was lent at, at the latest.
    lent: Vec<u64>,
    /// Each key's value now, and as the snapshot the handle was last asked
    /// for took them.
    now: Vec<u32>,
    snap: Option<Vec<u32>>,
    steps: u64,
}

impl CountsWalk<'_, '_> {
    fn draw(&mut self, n: u64) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 11) % n
    }

    fn check(&self, at: &str) {
        let (r, calls) = (self.r, self.lent.len() as u32);
        let page = held_from(r);
        assert_eq!(r.depth_plain(), calls + r.cursors.get(), "{at}: depth");
        assert_eq!(
            r.isolation_now() == Isolation::Snapshot,
            self.snap.is_some(),
            "{at}: asked"
        );
        if r.depth_plain() == 0 {
            assert_eq!(r.depth.get(), 0, "{at}: a mark left");
            assert!(
                r.moved.get().is_none() && r.moved_under.borrow().is_empty(),
                "{at}: a move left"
            );
            let snap = self.snap.is_some();
            assert_eq!(
                r.isolation.get() == Isolation::Snapshot,
                snap,
                "{at}: isolation"
            );
            assert_eq!(
                (r.page_snap.get(), page.is_none()),
                (snap, snap),
                "{at}: the slot at rest"
            );
            assert!(!r.snap_owed.get(), "{at}: a snapshot owed");
            if let Some(slot) = r.slot {
                let said = r.shared.write_counts[slot]
                    .snapshot
                    .load(AtomicOrdering::SeqCst);
                assert_eq!(said, snap, "{at}: the snapshot's flag");
                let pin = r.own().epoch.load(AtomicOrdering::SeqCst);
                assert_eq!(pin != u64::MAX, snap, "{at}: the pin");
            }
        } else if calls == 0 {
            assert_eq!(page, None, "{at}: cursors alone hold nothing");
        } else {
            let page = page.expect("a call in progress with its slot saying it holds nothing");
            let from = r.own().epoch.load(AtomicOrdering::SeqCst).max(page);
            assert!(
                from <= *self.lent.last().unwrap(),
                "{at}: holds from {from}, lent at {:?}",
                self.lent
            );
        }
    }

    /// `key`'s value where the walk knows what a read begun now sees.
    fn want(&self, key: usize) -> Option<u32> {
        match &self.snap {
            Some(s) => Some(s[key]),
            None => (self.r.depth.get() == 0).then(|| self.now[key]),
        }
    }

    /// Inside a call's callback: what it was lent stands through what is
    /// drawn there, and one in eight ends in a panic.
    fn inside(&mut self, deep: u32, lent: &[&[u8]], more: bool, boom: bool) {
        let epoch = self.r.shared.readers.epoch.load(AtomicOrdering::SeqCst);
        self.lent
            .push(self.lent.last().map_or(epoch, |&e| e.min(epoch)));
        self.check("in a callback");
        let copy: Vec<Vec<u8>> = lent.iter().map(|b| b.to_vec()).collect();
        if more {
            for _ in 0..self.draw(5) {
                self.step(deep + 1);
            }
        }
        for (a, b) in lent.iter().zip(&copy) {
            assert_eq!(a, b, "bytes lent to a callback moved");
        }
        if boom {
            std::panic::resume_unwind(Box::new(7u8));
        }
        self.lent.pop();
    }

    /// `f`, a call whose callback may end in the walk's own panic.
    fn caught(&mut self, f: impl FnOnce(&mut Self)) {
        let calls = self.lent.len();
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        if let Err(e) = ran {
            if !e.is::<u8>() {
                std::panic::resume_unwind(e);
            }
            self.lent.truncate(calls);
        }
    }

    fn step(&mut self, deep: u32) {
        const KEYS: u64 = 3000;
        self.steps += 1;
        let r = self.r;
        let k = self.draw(KEYS) as usize;
        let key = rest_key(k as u32);
        let want = self.want(k);
        if self.draw(3) == 0 {
            r.shared.readers.bump();
        }
        let boom = self.draw(8) == 0;
        match self.draw(18) {
            0..=2 if deep < 5 => self.caught(|w| {
                r.read_all(&key, |v| {
                    if let Some(want) = want {
                        assert_eq!(v, want.to_le_bytes(), "key {k}");
                    }
                    w.inside(deep, &[v], true, boom);
                })
                .unwrap();
            }),
            3..=5 if deep < 5 => self.caught(|w| {
                let (limit, mut i) = (1 + w.draw(4) as usize, 0);
                r.scan(&key, limit, |key, v| {
                    if let (Some(want), 0) = (want, i) {
                        assert_eq!(v, want.to_le_bytes(), "key {k}");
                    }
                    w.inside(deep, &[key, v], i == 0, boom);
                    i += 1;
                })
                .unwrap();
            }),
            6 | 7 if self.cursors.len() < 6 => {
                let limit = [0, 1, 5, 1500, usize::MAX][self.draw(5) as usize];
                self.cursors.push(r.cursor(&key, limit));
            }
            8 | 9 if !self.cursors.is_empty() => {
                let i = self.draw(self.cursors.len() as u64) as usize;
                for _ in 0..[1, 3, 1100][self.draw(3) as usize] {
                    if self.cursors[i].next_value().unwrap().is_none() {
                        break;
                    }
                }
            }
            10 | 11 if !self.cursors.is_empty() => {
                let i = self.draw(self.cursors.len() as u64) as usize;
                drop(self.cursors.swap_remove(i));
            }
            12 | 13 if r.slot.is_some() => {
                let to = [Isolation::Latest, Isolation::Dirty, Isolation::Snapshot]
                    [self.draw(3) as usize];
                match (to, self.draw(2)) {
                    // Kept where one stands.
                    (Isolation::Snapshot, 0) => {
                        r.snapshot();
                        self.snap.get_or_insert_with(|| self.now.clone());
                    }
                    (Isolation::Latest, 0) => {
                        let stood = r.isolation_now() == Isolation::Snapshot;
                        r.release();
                        assert!(!stood || r.isolation_now() == Isolation::Latest);
                        self.snap = None;
                    }
                    // Taken again where one stands.
                    _ => {
                        r.set_isolation(to);
                        self.snap = (to == Isolation::Snapshot).then(|| self.now.clone());
                    }
                }
            }
            14 | 15 => {
                if let Some(db) = self.db {
                    let v = self.now[k].wrapping_add(1 << 16);
                    let land = self.draw(8) == 0;
                    let mut db = db.borrow_mut();
                    db.put(&key, &v.to_le_bytes());
                    db.commit().unwrap();
                    if land {
                        db.flush().unwrap();
                        db.settle().unwrap();
                    }
                    self.now[k] = v;
                }
            }
            _ => assert_eq!(r.count(&key).unwrap(), 1),
        }
        self.check("after a step");
    }
}

/// Whatever a caller does with a handle -- reads and scans nested in each
/// other's callbacks, cursors made, stepped and dropped in any order and at
/// any depth, the isolation set, commits and landings beside it, callbacks
/// that panic -- the slot holds from the start of the calls in progress and
/// says it holds nothing where cursors alone are, a snapshot reads what it
/// took, and nothing is left on the handle once all of it has ended.
#[test]
fn a_random_walk_of_a_handles_operations_leaves_its_word_and_its_view_right() {
    let env = |n: &str, d: u64| {
        std::env::var(n)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(d)
    };
    let (from, to) = (env("WALK_FROM", 0), env("WALK_TO", 40));
    let mut steps = 0;
    for seed in from..to {
        let mut db = store_of_keys(&format!("walk-{seed}"), 3000);
        db.commit().unwrap();
        let own = seed % 5 == 4;
        let db = std::cell::RefCell::new(db);
        let (theirs, writer);
        let (r, db_of): (&Reader, _) = if own {
            writer = db.borrow();
            (&writer.r, None)
        } else {
            theirs = db.borrow().reader().unwrap();
            (&theirs, Some(&db))
        };
        let mut w = CountsWalk {
            r,
            db: db_of,
            cursors: Vec::new(),
            rng: (seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
            lent: Vec::new(),
            now: (0..3000).collect(),
            snap: None,
            steps: 0,
        };
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for _ in 0..400 {
                w.step(0);
            }
            w.cursors.clear();
            w.check("at the end");
        }));
        if let Err(e) = ran {
            eprintln!("seed {seed}, step {}", w.steps);
            std::mem::forget(std::mem::take(&mut w.cursors));
            std::panic::resume_unwind(e);
        }
        steps += w.steps;
    }
    assert!(steps > 400 * (to - from), "premise: steps inside callbacks");
}

/// A block's state asked while a cursor of the handle is at rest is a read
/// like any other: it reads the partition's keys with the slot saying from
/// where it may be lent them, and leaves the rest as it found it.
#[test]
fn a_blocks_state_asked_beside_a_resting_cursor_breaks_its_rest() {
    let d = std::env::temp_dir().join(format!("supdb-next-state-rest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(13)),
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..4000u32 {
        db.put(format!("k{k:05}").as_bytes(), &[b'v'; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let h = db.reader().unwrap();
    let mut c = h.cursor(b"", usize::MAX);
    c.next_value().unwrap();
    let resting = || h.shared.readers.page_is_idle_at(h.own());
    assert!(resting(), "the premise: the cursor rests");
    // A read of the files with the slot saying it holds nothing panics in a
    // build with assertions (`pager::debug_pinned`).
    h.block_state(b"k00001");
    assert!(resting(), "the rest, once it has answered");
    drop(c);
    drop((h, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A store at `dir` of partitions of 2 MiB each with a form file, a merge
/// over them due and held at its start, its files in memory or not.
fn a_merge_due(dir: &std::path::Path, in_memory: bool, memory: u64) -> Db {
    let _ = std::fs::remove_dir_all(dir);
    let mut opts = Options {
        partition_bytes: Some(2 << 20),
        partition_on_flush: true,
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        memory_budget: Some(memory),
        merge_parallel: 2,
        merge_parallel_quiet: 2,
        publish_in_background: false,
        upkeep: Upkeep::Inline,
        ..Options::default()
    };
    if in_memory {
        opts.encryption = Encryption::Cipher(vault::tests::cipher(31));
    }
    let mut db = Db::create(dir, opts).unwrap();
    let load = |db: &mut Db| {
        for i in 0..50_000u32 {
            db.put(
                format!("k{:06}", (i * 7919) % 50_000).as_bytes(),
                &[b'v'; 100],
            );
        }
        db.commit().unwrap();
    };
    load(&mut db);
    db.flush().unwrap();
    db.settle().unwrap();
    db.hold_merge_start(true);
    load(&mut db);
    db.seal().unwrap();
    db.settle().unwrap();
    db
}

/// Under a cipher the files the merges and the form files' builds write are
/// memory until they are durable, and as many are written at once as an
/// eighth of the memory holds: a merge starts beside another and a form
/// file's build beside a merge only within it, and one of either always
/// may. A store in the clear has no such bound.
#[test]
fn merges_and_form_builds_write_what_the_memory_holds_at_once() {
    assert_eq!(zselect::outputs_most(8 << 20, 2 << 20), 1, "one always");
    for (in_memory, memory, most) in [
        (true, 16 << 20, 1usize),
        (true, 32 << 20, 2),
        (true, 48 << 20, 3),
        (false, 16 << 20, usize::MAX),
    ] {
        let what = format!("memory files {in_memory} of {memory}");
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-outputs-room-{in_memory}-{most}-{}",
            std::process::id()
        ));
        let mut db = a_merge_due(&dir, in_memory, memory);
        let shared = db.shared.clone();
        let starts = || shared.z.build_starts.load(AtomicOrdering::Relaxed);
        let was = starts();
        let MaintHome::Here(m) = &mut db.maint else {
            panic!("the premise: segment work done inline")
        };
        assert!(m.compacting.is_empty(), "the premise: no merge yet");
        assert_eq!(m.outputs_room(), most, "{what}");
        assert_eq!(m.merges_room(), 2, "{what}: with none in flight");
        assert!(m.z_build_room(), "{what}: with nothing written");
        let _op = m.op();
        m.start_compact(None).unwrap();
        assert_eq!(m.compacting.len(), 1, "the premise: a merge, held");
        assert_eq!(m.merges_room(), most.min(2), "{what}");
        assert_eq!(m.z_build_room(), most > 1, "{what}: beside a merge");
        // The controller's plan for a build at each output's finish, which is
        // beside the next output.
        m.z_auto = true;
        m.z_past_budget = true;
        assert_eq!(m.z_finish_plan().is_some(), most > 1, "{what}");
        m.z_auto = false;
        let seg = m.segs().iter().find(|s| s.level > 0).unwrap().clone();
        m.z_settling = true;
        m.z_start(seg.clone(), ZKind::Build, false);
        assert_eq!(starts() - was, u64::from(most > 1), "{what}: asked for");
        // A move to the other form that has no room keeps what it was paid.
        let built = m.zbuild.take();
        m.z_conv_rent.insert(seg.name.clone(), Default::default());
        m.z_convert(seg.clone());
        assert_eq!(m.z_conv_rent.remove(&seg.name).is_some(), most == 1);
        m.zbuild = built;
        // Nor is one that failed counted tried again.
        let retries = || shared.z.build_retries.load(AtomicOrdering::Relaxed);
        if most == 1 {
            m.z_start(seg.clone(), ZKind::Retry, false);
            assert_eq!((starts() - was, retries()), (0, 0), "{what}: a retry");
        }
        // Beside a merge and a build, in whichever slot, or at a finish.
        assert_eq!(m.z_build_room(), most > 2, "{what}: beside both");
        m.zahead = m.zbuild.take();
        assert_eq!(m.z_build_room(), most > 2, "{what}: ahead");
        m.zbuild = m.zahead.take();
        shared.z_finish_live.fetch_add(1, AtomicOrdering::AcqRel);
        assert_eq!(m.z_build_room(), most > 3, "{what}: and a finish's");
        shared.z_finish_live.fetch_sub(1, AtomicOrdering::AcqRel);
        // The merge over, what was left is started at the next turn.
        shared
            .merge_hold
            .fetch_and(!MERGE_HOLD_START, AtomicOrdering::AcqRel);
        m.join_compact().unwrap();
        if let Some(b) = m.zbuild.take() {
            m.z_collect(b);
        }
        let was = starts();
        m.z_step();
        assert_eq!(starts() - was, 1, "{what}: after the merge");
        assert!(m.zbuild.is_some());
        assert_eq!(m.z_build_room(), most > 1, "{what}: beside a build");
        m.z_settling = false;
        // The second build ahead, beside the first.
        m.z_auto = true;
        m.zbuild.as_mut().unwrap().dormant = true;
        m.z_prebuild_step();
        assert_eq!(m.zahead.is_some(), most > 1, "{what}: a second ahead");
        for b in [m.zbuild.take(), m.zahead.take()].into_iter().flatten() {
            m.z_collect(b);
        }
        m.z_auto = false;
        drop(_op);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A merge that begins past what the memory holds has the builds in flight
/// stop, the one ahead first and no more of them than it needs.
#[test]
fn a_merge_that_begins_has_a_build_past_the_room_stop() {
    for (in_memory, memory, slot_ahead, stops) in [
        (true, 16 << 20, false, [true, false]),
        (true, 16 << 20, true, [false, true]),
        (true, 32 << 20, false, [false, true]),
        (true, 48 << 20, false, [false, false]),
        (false, 16 << 20, false, [false, false]),
    ] {
        let what = format!("memory files {in_memory} of {memory}, ahead {slot_ahead}");
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-builds-stop-{in_memory}-{memory}-{slot_ahead}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = a_merge_due(&dir, in_memory, memory);
        let shared = db.shared.clone();
        let MaintHome::Here(m) = &mut db.maint else {
            panic!("the premise: segment work done inline")
        };
        let _op = m.op();
        let segs = m.segs().iter().filter(|s| s.level > 0).take(2);
        let segs: Vec<_> = segs.cloned().collect();
        m.z_settling = true;
        m.z_start(segs[0].clone(), ZKind::Build, false);
        if memory > 16 << 20 || slot_ahead {
            m.zahead = m.zbuild.take();
        }
        if memory > 16 << 20 {
            m.z_start(segs[1].clone(), ZKind::Build, false);
        }
        m.z_settling = false;
        let begun = [m.zbuild.is_some(), m.zahead.is_some()];
        let both = memory > 16 << 20;
        assert_eq!(begun, [both || !slot_ahead, both || slot_ahead], "{what}");
        let stopped = |b: &Option<ZBuild>| {
            let b = b.as_ref();
            b.is_some_and(|b| b.cancel.load(AtomicOrdering::Acquire))
        };
        assert!(!stopped(&m.zbuild) && !stopped(&m.zahead), "{what}");
        m.start_compact(None).unwrap();
        assert_eq!(m.compacting.len(), 1, "the premise: a merge, held");
        assert_eq!([stopped(&m.zbuild), stopped(&m.zahead)], stops, "{what}");
        shared
            .merge_hold
            .fetch_and(!MERGE_HOLD_START, AtomicOrdering::AcqRel);
        m.join_compact().unwrap();
        for b in [m.zbuild.take(), m.zahead.take()].into_iter().flatten() {
            m.z_collect(b);
        }
        // What stopped is built again.
        drop(_op);
        db.zpages_settle().unwrap();
        let _op = db.op();
        let parts = || db.segs().iter().filter(|s| s.level > 0);
        let without = parts().filter(|s| s.z.get().is_none()).count();
        assert_eq!(without, 0, "{what}: of {}", parts().count());
        drop(_op);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A settle, a settle of the forms and a close each end where the memory
/// holds one output and form files are due beside a merge: a build that has
/// no room is left and not waited in, so none waits for a merge that waits
/// for the settle.
#[test]
fn a_settle_and_a_close_end_with_builds_left_beside_a_merge() {
    for closed in [false, true] {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-builds-left-{closed}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = || Options {
            encryption: Encryption::Cipher(vault::tests::cipher(32)),
            partition_bytes: Some(2 << 20),
            seal_bytes: 512 << 10,
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            zpages_eager: true,
            zpages_retry_ms: 3_600_000,
            // An eighth of it is one partition's.
            memory_budget: Some(16 << 20),
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts()).unwrap();
        let load = |db: &mut Db, but: Option<&Seg>| {
            for i in 0..60_000u32 {
                let k = format!("k{:06}", (i * 7919) % 60_000).into_bytes();
                if but.is_none_or(|s| k < s.lo || s.hi.as_ref().is_some_and(|hi| k >= *hi)) {
                    db.put(&k, &[b'v'; 100]);
                }
                if i % 500 == 499 {
                    db.commit().unwrap();
                }
            }
        };
        load(&mut db, None);
        db.settle().unwrap();
        db.zpages_settle().unwrap();
        // One partition's build failed, its next try far off: that of the
        // one a key's pieces are merged into, with no merge due after it,
        // which would take the partition away and the failure with it.
        db.shared.fail_zbuild.store(true, AtomicOrdering::Release);
        for _ in 0..64 {
            db.put(b"k000000", b"again");
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            db.zpages_settle().unwrap();
            if db.zpage_counts().build_failed > 0 {
                break;
            }
        }
        let failed = |s: &&std::sync::Arc<Seg>| {
            s.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_FAILED
        };
        let formless = {
            let _op = db.op();
            let mut all = db.segs().iter().filter(failed);
            let one = all.next().expect("the premise: a build failed").clone();
            assert!(all.next().is_none(), "the premise: one with no form");
            one
        };
        // The merge held takes in none of that partition.
        db.hold_merge_start(true);
        load(&mut db, Some(&formless));
        db.seal().unwrap();
        crate::bytes::wait_for("a merge in flight, held", || {
            db.shared.in_merge.load(AtomicOrdering::Acquire) > 0
        });
        let c = db.zpage_counts();
        assert_eq!(c.build_failed, 1, "the premise: one with no form");
        assert_eq!(c.build_starts, c.build_collected, "the premise: none runs");
        // As one never tried, which the turns build.
        formless.z_declined.store(0, AtomicOrdering::Relaxed);
        drop(formless);
        // Several turns of the segment work, each of which finds it due: a
        // seal's landing is one, and no join of the merge.
        for _ in 0..3 {
            db.put(b"k000000", b"again");
            db.commit().unwrap();
            db.seal().unwrap();
            crate::bytes::wait_for("the seal landed", || !db.in_flight().0);
        }
        let shared = db.shared.clone();
        let joins = shared.joins_begun.load(AtomicOrdering::Acquire);
        let left = db.zpage_counts();
        assert_eq!(left.build_starts, c.build_starts, "a build beside it");
        // Let go once the settle or the close below waits for the merge.
        let free = std::thread::spawn(move || {
            crate::bytes::wait_for("the merge waited for", || {
                shared.joins_begun.load(AtomicOrdering::Acquire) > joins
            });
            shared
                .merge_hold
                .fetch_and(!MERGE_HOLD_START, AtomicOrdering::AcqRel);
        });
        if closed {
            db.close().unwrap();
            free.join().unwrap();
            db = Db::open(&dir, opts()).unwrap();
        } else {
            db.settle().unwrap();
            free.join().unwrap();
        }
        assert_eq!(db.seal_waits().merges_beside, 0, "one output at a time");
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(c.partitions > 1, "the premise: {c:?}");
        assert_eq!(c.form_files, c.partitions, "each has its form: {c:?}");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A store ends on the thread that lets go of it last, and never on its
/// cache's evictor: here the store's only owner drops it while the evictor
/// is inside a question of the reader table.
#[test]
fn a_store_does_not_end_on_its_caches_evictor() {
    for handle in [false, true] {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-grace-ends-{handle}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            encryption: Encryption::Cipher(vault::tests::cipher(3)),
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        for i in 0..20_000u32 {
            db.put(&i.to_be_bytes(), &[7; 100]);
        }
        db.flush().unwrap();
        db.settle().unwrap();
        let r = handle.then(|| db.reader().unwrap());
        let segs = {
            let _op = db.op();
            db.segs().to_vec()
        };
        let pager = db.shared.pager.clone().unwrap();
        let hold = db.shared.grace_hold.clone();
        hold.held.store(GRACE_HOLD, AtomicOrdering::Release);
        crate::bytes::wait_for("the evictor held", || {
            db.read_all(&7u32.to_be_bytes(), |_| {}).unwrap();
            segs.iter().for_each(|s| s.raw().advise_dontneed());
            hold.held.load(AtomicOrdering::Acquire) == GRACE_HELD
        });
        drop(segs);
        let closer = std::thread::Builder::new()
            .name("closer".into())
            .spawn(move || {
                drop(db);
                drop(r);
            })
            .unwrap();
        // Told to stop by the last user of the cache: the store's own share
        // has gone.
        crate::bytes::wait_for("the evictor told to stop", || pager.ended());
        hold.held.store(0, AtomicOrdering::Release);
        closer.join().unwrap();
        let on = hold.ended_on.lock().unwrap().clone();
        assert_eq!(on.as_deref(), Some("closer"), "a handle: {handle}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// In a child the process forked, whose locks are as the fork found them,
/// the last handle's drop returns and leaves the store as it is.
#[test]
#[cfg(target_os = "linux")]
fn a_store_does_not_end_in_a_forked_child() {
    let dir = std::env::temp_dir().join(format!("supdb-next-grace-child-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(3)),
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.put(b"k", b"v");
    db.flush().unwrap();
    let r = db.reader().unwrap();
    let hold = db.shared.grace_hold.clone();
    drop(db);
    assert!(hold.ended_on.lock().unwrap().is_none());
    // SAFETY: the child drops one value and leaves by `_exit`, or by the
    // alarm's signal where the drop does not end.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // SAFETY: as above.
        unsafe { libc::alarm(20) };
        let drops = std::panic::AssertUnwindSafe(|| drop(r));
        let ok = std::panic::catch_unwind(drops).is_ok();
        let stands = hold.ended_on.try_lock().is_ok_and(|on| on.is_none());
        // SAFETY: as above.
        unsafe { libc::_exit(i32::from(!(ok && stands))) };
    }
    assert!(pid > 0, "no child");
    let mut status = 0;
    // SAFETY: a wait for the child just made.
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    assert_eq!(status, 0, "the child ended the store, or hung");
    assert!(hold.ended_on.lock().unwrap().is_none());
    drop(r);
    assert!(hold.ended_on.lock().unwrap().is_some());
    let _ = std::fs::remove_dir_all(&dir);
}
