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
            dels: 455
        },
        "keys ended with a tombstone, some with no value"
    );
    let (seg, ord) = w.finish_unsynced().unwrap();
    drop(seg);
    write_ord(&dir, &name, &ord).unwrap();
    std::fs::rename(&tmp, dir.join(&name)).unwrap();
    let walked = Seg::open(
        Home::at(&dir),
        &name,
        false,
        false,
        true,
        KeyCheck::AtOpen,
        &Default::default(),
    )
    .unwrap();
    let handed = Seg::open_landed(Home::at(&dir), &name, false, false, true, Some(facts)).unwrap();
    // The slot a read asks for by the table the open took is the one
    // the blob finds, for keys it holds and keys it does not: a hint
    // aimed anywhere else would pass every check of what reads answer.
    for k in ["key-00000001", "key-00004999", "nope", "key-99999999"] {
        let w = walked.key_hash.hash(k.as_bytes()).bits();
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
        let w = walked.key_hash.hash(key.as_bytes()).bits();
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
    assert_eq!(
        (walked.tombs, walked.bare, walked.dels),
        (handed.tombs, handed.bare, handed.dels)
    );
    assert!(walked.bare, "the walk found the records with no value");
    // The ordered index's facts keep how many such records there are. A
    // word no writer writes is no facts, and the records are read.
    let facts = piece_facts(
        handed.bloom.as_ref().unwrap(),
        Tombs { any: true, dels: 3 },
        0,
    );
    let read = |word: u64| {
        let mut f = facts.clone();
        f[16..24].copy_from_slice(&word.to_le_bytes());
        let body = f.len() - 4;
        let crc = crate::block::crc32(&f[..body]);
        f[body..].copy_from_slice(&crc.to_le_bytes());
        stored_facts(&f, 5000).map(|f| (f.1.any, f.1.dels))
    };
    assert_eq!(facts[16..24], (3u64 | 3 << 2).to_le_bytes());
    assert_eq!(read(3 | 3 << 2), Some((true, 3)));
    assert_eq!(read(2 | 5000 << 2), Some((false, 5000)));
    assert_eq!(read(3), None);
    assert_eq!(read(1), Some((true, 0)));
    assert_eq!(read(1 | 3 << 2), None);
    assert_eq!(read(3 | 5001 << 2), None);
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
                BlockedBloom::finalize(kh.hash(k).bits()),
                "{}",
                String::from_utf8_lossy(k)
            );
        }
        let keys: Vec<String> = (0..5000u32).map(|i| format!("key-{i:08}")).collect();
        let mut by_key = BlockedBloom::with_capacity(keys.len());
        for k in &keys {
            by_key.insert(&kh, k.as_bytes());
        }
        let hashes: Vec<u64> = keys.iter().map(|k| kh.hash(k.as_bytes()).bits()).collect();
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

/// The barrier before the first slot to say that a log stands is made
/// through the segment work's own description of the directory: a sync of
/// it that another party's description reported as failed is heard here,
/// and no slot is written.
#[cfg(all(feature = "cipher", target_os = "linux"))]
#[test]
fn a_first_slot_to_say_a_log_stands_hears_of_a_directory_sync_that_failed() {
    let dir = std::env::temp_dir().join(format!("supdb-next-log-said-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        publish_in_background: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let slots = || MANIFEST_SLOTS.map(|n| std::fs::read(dir.join(n)).ok());
    db.with_maint(|m| {
        // As in a store whose slot does not say it, a checkpoint among them.
        m.has_log = false;
        m.publish()
    })
    .unwrap();
    let was = slots();
    vault::mark_failed_dir(&dir);
    let e = db
        .with_maint(|m| {
            m.has_log = false;
            m.publish()
        })
        .unwrap_err();
    let heard = "a sync of this directory failed through another description";
    assert!(e.to_string().contains(heard), "{e}");
    assert!(slots() == was, "a slot was written");
    drop(db);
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

/// Nor by the segment work's own pin while it writes the slot that names the
/// segments: with the seal's thread returned before the landing began, the
/// table is let go ahead of the slot's sync.
#[test]
fn a_landed_table_is_let_go_before_the_slot_that_names_its_segments() {
    let dir = std::env::temp_dir().join(format!("supdb-next-letgo-slot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, Options::default()).unwrap();
    for i in 0..5_000u32 {
        let k = u64::from(i) * 7919 % 5_000;
        db.append(format!("key-{k:08}").as_bytes(), &[7; 100]);
    }
    db.commit().unwrap();
    db.hold_readable_landing(true);
    db.hold_landing_slot(true);
    db.seal().unwrap();
    let wait = |done: &dyn Fn() -> bool, what: &str| {
        crate::bytes::wait_for_with(done, || what.to_string());
    };
    let table = {
        let _op = db.op();
        std::sync::Arc::downgrade(&db.state().frozen[0])
    };
    // Polls enough past the seal's segments for its syncs to have answered
    // and its thread to be gone, so that its landings are due together.
    let held = db.seal_waits().readable_held;
    wait(
        &|| db.seal_waits().readable_held > held + 200,
        "the polls past the seal",
    );
    db.hold_readable_landing(false);
    wait(&|| db.frozen_tables() == 0, "the readable landing");
    let gone = || {
        db.r.sweep_retired_states();
        table.strong_count() == 0
    };
    wait(&gone, "the landed table let go of");
    db.hold_landing_slot(false);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
