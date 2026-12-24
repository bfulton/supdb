use super::*;

/// The Bloom and the tombstone facts the writer hands the landing
/// (`PieceWriter::landing_facts`) are the ones a walk of the finished
/// segment's records builds (`Seg::bloom_and_tombs`), bit for bit, and
/// a segment opened either way answers `may_hold` alike.
#[test]
fn the_writers_facts_are_the_walks() {
    let dir = std::env::temp_dir().join(format!("supdb-next-landing-facts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opts = Options::default();
    let sopts = Db::segment_opts(&opts);
    let name = Db::seg_name(7, 7);
    let tmp = dir.join("seal-00000007.tmp");
    let mut w = PieceWriter::create(&tmp, &sopts, 0, opts.inline_bytes).unwrap();
    w.reserve_keys(5000, 5000 * 16);
    for i in 0..5000u32 {
        let key = format!("key-{i:08}");
        w.begin(key.as_bytes()).unwrap();
        // Every eleventh key a delete with nothing after it.
        if i % 11 != 0 {
            w.value(format!("value-{i}").as_bytes());
        }
        w.end_with(i % 7 == 0 || i % 11 == 0).unwrap();
    }
    let facts = w
        .landing_facts()
        .expect("a records-first segment has every key's hash");
    assert_eq!(
        facts.1,
        Tombs {
            any: true,
            bare: true
        },
        "keys ended with a tombstone, some with no value"
    );
    let (seg, ord) = w.finish_unsynced().unwrap();
    drop(seg);
    write_ord_unsynced(&dir, &name, &ord).unwrap();
    std::fs::rename(&tmp, dir.join(&name)).unwrap();
    let walked = Seg::open(
        &dir,
        &name,
        false,
        false,
        true,
        KeyCheck::AtOpen,
        &Default::default(),
    )
    .unwrap();
    let handed = Seg::open_landed(&dir, &name, false, false, true, Some(facts)).unwrap();
    // The slot a read asks for by the table the open took is the one
    // the blob finds, for keys it holds and keys it does not: a hint
    // aimed anywhere else would pass every check of what reads answer.
    for k in ["key-00000001", "key-00004999", "nope", "key-99999999"] {
        let w = walked.key_hash.hash(k.as_bytes());
        assert!(
            walked.slot_ask[0] != 0,
            "a segment's index has a slot table"
        );
        assert_eq!(walked.slot_addr(w), walked.raw().slot_addr(w), "{k}");
        assert_eq!(handed.slot_addr(w), handed.raw().slot_addr(w), "{k}");
    }
    // And it is the slot the lookup's probe starts at: from it the
    // probe passes the key's tag before a vacant slot, for every key
    // the segment holds, where a slot taken from other bits of the
    // word starts a walk that meets a vacant slot first at most keys.
    for i in 0..5000u32 {
        let key = format!("key-{i:08}");
        let w = walked.key_hash.hash(key.as_bytes());
        let tag = ((w >> 56) | 1) & 0xff;
        let [base, mask] = walked.slot_ask;
        let mut s = walked.slot_addr(w).expect("a slot table") - base;
        loop {
            // SAFETY: inside the slot table the open took, which the
            // mapping the segment holds keeps.
            let packed = unsafe { std::ptr::read_unaligned((base + s) as *const u64) };
            assert_ne!(
                packed, 0,
                "{key}: the probe from the hint met a vacant slot first"
            );
            if packed >> 56 == tag {
                break;
            }
            s = (s + crate::flatindex::SLOT_BYTES) & (mask * crate::flatindex::SLOT_BYTES);
        }
    }
    assert_eq!((walked.tombs, walked.bare), (handed.tombs, handed.bare));
    assert!(walked.bare, "the walk found the records with no value");
    assert_eq!(
        walked.bloom.as_ref().unwrap().blocks,
        handed.bloom.as_ref().unwrap().blocks,
        "the filter from the writer's hashes is the filter from the walk"
    );
    for k in ["key-00000001", "key-00004999", "nope", "key-99999999"] {
        assert_eq!(
            walked.may_hold(k.as_bytes()),
            handed.may_hold(k.as_bytes()),
            "{k}"
        );
    }
    drop((walked, handed));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The two halves of the Bloom's hash, taken apart, give the hash: the
/// filter's word of a key is the finish of its key index word, under
/// either kind of index's hash.
#[test]
fn the_hash_halves_agree() {
    for kh in [
        flatindex::KeyHash::Seeded(test_seed()),
        flatindex::KeyHash::Fnv,
    ] {
        for k in [
            "key-00000000",
            "key-00004999",
            "",
            "x",
            "a longer key than sixteen bytes",
        ] {
            let k = k.as_bytes();
            assert_eq!(
                BlockedBloom::hash(&kh, k),
                BlockedBloom::finalize(kh.hash(k)),
                "{}",
                String::from_utf8_lossy(k)
            );
        }
        let keys: Vec<String> = (0..5000u32).map(|i| format!("key-{i:08}")).collect();
        let mut by_key = BlockedBloom::with_capacity(keys.len());
        for k in &keys {
            by_key.insert(&kh, k.as_bytes());
        }
        let hashes: Vec<u64> = keys.iter().map(|k| kh.hash(k.as_bytes())).collect();
        let by_hash = BlockedBloom::from_key_words(&hashes);
        assert_eq!(by_key.blocks, by_hash.blocks, "inserted by key and by word");
        for n in [0usize, 1, 15, 16, 17, 40, 5000] {
            let mut plain = BlockedBloom::with_capacity(n);
            for k in &keys[..n] {
                plain.insert(&kh, k.as_bytes());
            }
            let ahead = BlockedBloom::from_key_words(&hashes[..n]);
            assert_eq!(plain.blocks, ahead.blocks, "{n} words, asked ahead");
        }
    }
}

/// The block a hash names is its high half's remainder by the block
/// count, the mapping a stored filter's words were set under
/// (`BLOOM_SIG`), whatever takes the remainder: `reduce`, which takes
/// it by two multiplies, is held to the divide it stands in for, at
/// block counts of one, of powers of two and either side of them, of
/// primes, at the last count thirty-two bits hold and past it, and at
/// dividends at each count's edges, at the half's own and across it.
#[test]
fn the_block_a_hash_names_is_the_remainder_a_divide_gives() {
    let top = u64::from(u32::MAX);
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let mut counts = vec![
        1u64,
        2,
        3,
        5,
        7,
        8,
        63,
        64,
        65,
        1000,
        4096,
        4097,
        123_457,
        1 << 20,
        (1 << 20) + 1,
        (1 << 31) - 1,
        1 << 31,
        (1 << 31) + 1,
        top - 1,
        top,
        top + 1,
        1 << 40,
    ];
    for _ in 0..200 {
        counts.push(next() % top + 1);
    }
    for n in counts {
        let magic = BlockedBloom::magic_for(n as usize);
        let mut halves = vec![0u64, 1, 2, top - 1, top, top / 2, top / 2 + 1];
        for edge in [n.saturating_sub(1), n, n + 1, 2 * n, 2 * n + 1, 3 * n - 1] {
            if edge <= top {
                halves.push(edge);
            }
        }
        for _ in 0..2000 {
            halves.push(next() >> 32);
        }
        for a in halves {
            assert_eq!(
                BlockedBloom::reduce(a, n, magic) as u64,
                a % n,
                "{a} by {n}"
            );
        }
    }
    // And a filter's own: every key's block is the one the divide
    // names, so its words are the ones a stored filter holds.
    for keys in [1usize, 7, 51, 52, 1000, 5000] {
        let b = BlockedBloom::with_capacity(keys);
        assert_eq!(b.magic, BlockedBloom::magic_for(b.blocks.len()));
        for _ in 0..2000 {
            let h = next();
            assert_eq!(b.block_of(h), (h >> 32) as usize % b.blocks.len());
        }
        let words = b.words();
        let back = BlockedBloom::from_words(&words).expect("whole blocks");
        assert_eq!(back.magic, b.magic, "a filter read back reduces as it did");
    }
}

/// A pending slot's syncs are made and answered where the system refuses
/// the thread they are for (`SyncHelper::spawn_by`): by the caller, with
/// the slot's failure and the directory's told as the thread tells them,
/// each once, and nothing left counted for a crash to wait on.
#[test]
fn a_slots_syncs_are_the_callers_where_their_thread_is_refused() {
    let dir = std::env::temp_dir().join(format!("supdb-next-sync-here-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for refuse in [true, false] {
        let life = Life::new();
        let held = vault::hold_dir(&dir).unwrap();
        let helper = SyncHelper::spawn_by(held, |body| {
            if refuse {
                return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
            }
            std::thread::Builder::new().spawn(body)
        });
        assert_eq!(helper.thread.is_none(), refuse, "the premise");
        let start = |fail| {
            let slot = vault::create(dir.join("manifest")).unwrap();
            helper.start(slot, fail, life.job()).unwrap();
            helper.wait()
        };
        start(false).unwrap();
        assert!(start(true).is_err(), "refused {refuse}: a slot's failure");
        #[cfg(all(feature = "cipher", target_os = "linux"))]
        {
            vault::mark_failed_dir(&dir);
            assert!(start(false).is_err(), "refused {refuse}: a directory's");
        }
        start(false).unwrap();
        drop(helper);
        assert_eq!(
            life.jobs.load(AtomicOrdering::SeqCst),
            0,
            "refused {refuse}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A table a seal has landed, and the ordered copy the seal made of it, are
/// held by nobody once the state that named them is swept: held between the
/// seal's two phases, neither its thread nor the segment work keeps them
/// for the time its segments take to be durable.
#[test]
fn a_landed_table_is_let_go_before_its_segments_are_durable() {
    let dir = std::env::temp_dir().join(format!("supdb-next-letgo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(
        &dir,
        Options {
            // The seal makes its ordered copy with no scan beside it.
            seal_snapshot_far: true,
            ..Options::default()
        },
    )
    .unwrap();
    for i in 0..5_000u32 {
        // Out of order, for a table and not a run's file.
        let k = u64::from(i) * 7919 % 5_000;
        db.append(format!("key-{k:08}").as_bytes(), &[7; 100]);
    }
    db.commit().unwrap();
    db.hold_seal_landing(true);
    db.hold_seal_durable(true);
    db.seal().unwrap();
    let wait = |done: &dyn Fn() -> bool, what: &str| {
        crate::bytes::wait_for_with(done, || what.to_string());
    };
    let copy = || {
        let _op = db.op();
        db.state().frozen.first()?.snaps.copied.get()
    };
    wait(&|| copy().is_some(), "the seal's copy");
    let (table, copy) = {
        let _op = db.op();
        let table = std::sync::Arc::downgrade(&db.state().frozen[0]);
        (table, std::sync::Arc::downgrade(&copy().unwrap()))
    };
    db.hold_seal_landing(false);
    wait(&|| db.frozen_tables() == 0, "the readable landing");
    let gone = || {
        db.r.sweep_retired_states();
        table.strong_count() == 0 && copy.strong_count() == 0
    };
    wait(&gone, "the landed table let go of");
    db.hold_seal_durable(false);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
