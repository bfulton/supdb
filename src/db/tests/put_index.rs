use super::*;

fn table() -> MemTable {
    MemTable::new(BlockShape {
        index_populated: true,
        seed: crate::db::test_seed(),
        pool: None,
        tables: None,
    })
    .unwrap()
}

/// The hash index's population (`Options::index_populated`) goes from
/// the options to the table's shape, from the shape to the index's
/// source, and from that source to every index the table doubles into,
/// whose source is the one before's: on by default, and off where the
/// option is.
#[test]
fn the_index_population_reaches_every_index_a_table_grows() {
    assert!(Options::default().index_populated, "the default");
    let rd = Readers::new(false);
    for on in [true, false] {
        let opts = Options {
            index_populated: on,
            ..Options::default()
        };
        let shape = opts.block_shape(&(None, None, None, Default::default()));
        assert_eq!(shape.index_populated, on);
        let m = MemTable::new(shape).unwrap();
        assert_eq!(
            m.index().unwrap().slots.src.populates(),
            on,
            "the first index"
        );
        let first = m.index().unwrap().slots.len();
        for i in 0..4_000u32 {
            let k = format!("pop-{i:08}").into_bytes();
            m.room(
                unsafe { super::Writing::for_test() },
                k.len(),
                MemTable::put_bytes(b"v"),
                &rd,
            )
            .unwrap();
            m.put(
                unsafe { super::Writing::for_test() },
                mem_hash(&k),
                &k,
                b"v",
                &rd,
                false,
            );
        }
        let ix = m.index().unwrap();
        assert!(ix.slots.len() > first, "the index grew");
        assert_eq!(ix.slots.src.populates(), on, "a grown index");
    }
}

/// The occupied slots of a table's index.
fn occupied(m: &MemTable) -> usize {
    let idx = m.index().unwrap();
    (0..idx.slots.len())
        .filter(|&i| idx.slots[i].load(AtomicOrdering::Relaxed) != 0)
        .count()
}

/// A growth places each entry once: after every key an append
/// (`index_insert`) or a put (`index_insert_at`) makes, through several
/// doublings of the index, the index holds one slot an entry.
#[test]
fn a_growth_places_each_entry_once() {
    let rd = Readers::new(false);
    for by_put in [false, true] {
        let m = table();
        let mut slots = m.index().unwrap().slots.len();
        for i in 0..5_000u64 {
            let k = format!("{i:016}").into_bytes();
            let chunks = if by_put {
                MemTable::put_bytes(b"v")
            } else {
                MemTable::append_bytes(b"v")
            };
            // The room the engine makes before each write (`room`),
            // where the index grows.
            m.room(unsafe { super::Writing::for_test() }, k.len(), chunks, &rd)
                .unwrap();
            let w = unsafe { super::Writing::for_test() };
            if by_put {
                m.put(w, mem_hash(&k), &k, b"v", &rd, false);
            } else {
                m.append(w, mem_hash(&k), &k, b"v", &rd);
            }
            let now = m.index().unwrap().slots.len();
            if now != slots {
                eprintln!(
                    "put {by_put}: grew {slots} -> {now} at entry {i}: {} occupied of {} entries",
                    occupied(&m),
                    m.len()
                );
                slots = now;
            }
            assert_eq!(occupied(&m), m.len(), "put {by_put}: after key {i}");
        }
        assert!(
            slots >= 8 * INDEX_FIRST_SLOTS,
            "put {by_put}: grew three times"
        );
    }
}

/// An index made ahead of a table's writes (`MemTable::index_ahead`) is the
/// size asked for, of the source the first one was, with the first one's
/// bytes given back, and is not grown before it is half full. One no larger
/// than the first is not made, nor one of an eighth of what the table's top
/// leaves it, nor any where the block is refused.
#[test]
fn an_index_made_ahead_takes_a_tables_writes_without_a_doubling() {
    const SLOTS: usize = 8 * INDEX_FIRST_SLOTS;
    let slots = |m: &MemTable| m.index().unwrap().slots.len();
    let rd = Readers::new(false);
    let mut m = table();
    let first = m.charge.bytes();
    for few in [0, INDEX_FIRST_SLOTS / 2, INDEX_FIRST_SLOTS] {
        m.index_ahead(few);
        assert_eq!(slots(&m), INDEX_FIRST_SLOTS, "{few}");
    }
    m.charge.set_room(first + 8 * 8 * SLOTS, 0);
    m.index_ahead(SLOTS);
    assert_eq!(slots(&m), INDEX_FIRST_SLOTS, "an eighth of the room");
    m.charge.set_room(first + 8 * 8 * SLOTS + 8, 0);
    m.index_ahead(SLOTS);
    assert_eq!(slots(&m), SLOTS);
    assert!(m.index().unwrap().slots.src.populates());
    assert_eq!(m.charge.bytes(), first + 8 * (SLOTS - INDEX_FIRST_SLOTS));
    let none = &mut Undo::default();
    let key = |i: usize| format!("{i:016}").into_bytes();
    for i in 0..SLOTS / 2 {
        put_roomed(&m, &rd, &key(i), &i.to_le_bytes(), false, none);
    }
    assert_eq!((slots(&m), occupied(&m)), (SLOTS, SLOTS / 2), "half full");
    put_roomed(&m, &rd, &key(SLOTS / 2), b"", false, none);
    assert_eq!(slots(&m), 2 * SLOTS, "past half");
    for i in 0..SLOTS / 2 {
        assert_eq!(table_values(&m, &key(i)), [i.to_le_bytes()], "{i}");
    }
}

/// The table made in a full one's place begins with half the index the full
/// one came to; one made at a flush, or on one processor, with the first.
#[cfg(target_os = "linux")]
#[test]
fn a_full_tables_successor_begins_with_half_its_index() {
    let live = |db: &Db| {
        let _op = db.op();
        (db.state().lives, db.mem().own_slots())
    };
    assert!(
        crate::bytes::processors() > 1,
        "premise: a processor for each"
    );
    for (publish_in_background, alone) in [(false, false), (true, false), (true, true)] {
        if alone {
            // The thread this test is on, and those it makes from here.
            // SAFETY: the set is written by the calls that take it, and is of
            // the size passed.
            unsafe {
                let mut one: libc::cpu_set_t = std::mem::zeroed();
                libc::CPU_SET(usize::try_from(libc::sched_getcpu()).unwrap(), &mut one);
                let size = std::mem::size_of_val(&one);
                assert_eq!(libc::sched_setaffinity(0, size, &one), 0);
            }
        }
        let dir = crate::scratch::path("index-ahead");
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            seal_bytes: 1 << 20,
            publish_in_background,
            memory_budget: Some(super::table_ends::ROOM),
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        let mut n = 0u64;
        let mut seals = 0;
        while seals < 3 {
            for _ in 0..64 {
                n += 1;
                let k = splitmix(n).to_be_bytes();
                db.put(&k, &[b'v'; 100]);
            }
            let (lives, had) = live(&db);
            db.commit().unwrap();
            let (now, has) = live(&db);
            if now == lives {
                assert_eq!(has, had, "a commit that seals nothing");
                continue;
            }
            seals += 1;
            assert!(had >= 8 * INDEX_FIRST_SLOTS, "premise: {had} slots");
            assert_eq!(
                has,
                if alone { INDEX_FIRST_SLOTS } else { had / 2 },
                "background {publish_in_background}, one processor {alone}, seal {seals}"
            );
        }
        for _ in 0..INDEX_FIRST_SLOTS {
            n += 1;
            db.put(&splitmix(n).to_be_bytes(), &[b'v'; 100]);
        }
        db.commit().unwrap();
        assert!(live(&db).1 > INDEX_FIRST_SLOTS, "premise");
        db.flush().unwrap();
        assert_eq!(live(&db).1, INDEX_FIRST_SLOTS, "after a flush");
        for i in 1..=n {
            let k = splitmix(i).to_be_bytes();
            let mut held = 0;
            db.read_all(&k, |v| held += usize::from(v == [b'v'; 100]))
                .unwrap();
            assert_eq!(held, 1, "{i}");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// One write of the one writer's table with the room the engine makes
/// before it: a put, over the head's bytes where `overwrite` may.
fn put_roomed(m: &MemTable, rd: &Readers, k: &[u8], v: &[u8], overwrite: bool, undo: &mut Undo) {
    m.room(
        unsafe { super::Writing::for_test() },
        k.len(),
        MemTable::put_bytes(v),
        rd,
    )
    .unwrap();
    m.put_with(
        unsafe { super::Writing::for_test() },
        mem_hash(k),
        k,
        v,
        rd,
        overwrite,
        undo,
    );
}

/// The key's values in the table, oldest first.
fn table_values(m: &MemTable, k: &[u8]) -> Vec<Vec<u8>> {
    let e = m.get(k, MemTable::ALL).expect("the key's entry");
    let mut out = Vec::new();
    m.look_values(&m.look(e), u64::MAX, &mut Vec::new(), |v| {
        out.push(v.to_vec())
    });
    out
}

/// An empty value whose chunk ends its arena block exactly has no byte in
/// the block, and the offset its bytes would start at is the next block's
/// first, a block no write has made yet. It is read, written over by
/// another put of nothing and put back, all by its chunk's header; found
/// by its own offset, each was a panic for an offset past what was
/// published, in the caller's read or on the seal's thread.
#[test]
fn an_empty_value_that_ends_its_arena_block_is_read_and_written_over() {
    let rd = Readers::new(false);
    let m = table();
    let block = 1usize << ARENA_SHIFT;
    let none = &mut Undo::default();
    // Puts of 4,096 bytes each, headers counted, to one short of the
    // block, then one that leaves the bytes of a put of nothing.
    let fill = 4096 - MemTable::put_bytes(b"");
    for i in 0..block / 4096 - 1 {
        let k = format!("fill-{i:06}").into_bytes();
        put_roomed(&m, &rd, &k, &vec![b'f'; fill], false, none);
    }
    let gap = 4096 - 2 * MemTable::put_bytes(b"");
    put_roomed(&m, &rd, b"gap", &vec![b'g'; gap], false, none);
    put_roomed(&m, &rd, b"last", b"", false, none);
    assert_eq!(
        m.vals.tail(unsafe { super::Writing::for_test() }),
        block,
        "premise: the empty value's chunk ends the block"
    );
    assert!(
        m.vals.blocks[1].load(AtomicOrdering::Relaxed).is_null(),
        "premise: the block after it is not made"
    );
    assert_eq!(table_values(&m, b"last"), [b""]);
    // Over itself, as a store with no handle live writes a put, and back
    // from the bytes the batch kept.
    let mut undo = Undo {
        on: true,
        ..Undo::default()
    };
    let head = m.get(b"last", MemTable::ALL).unwrap().head;
    put_roomed(&m, &rd, b"last", b"", true, &mut undo);
    assert_eq!(undo.heads.len(), 1, "premise: written over, not laid down");
    assert_eq!(
        m.get(b"last", MemTable::ALL).unwrap().head,
        head,
        "premise: the chain's head is where it was"
    );
    assert_eq!(table_values(&m, b"last"), [b""]);
    m.put_back(unsafe { super::Writing::for_test() }, &undo);
    assert_eq!(table_values(&m, b"last"), [b""]);
}

/// The empty key takes no bytes of the key arena, and where the keys
/// before it filled their block exactly the offset it is given is the next
/// block's first: the write makes that block, as the first write of a
/// fresh table makes the first.
#[test]
fn the_empty_key_after_a_full_key_block_makes_the_next() {
    let rd = Readers::new(false);
    let m = table();
    let none = &mut Undo::default();
    let block = 1usize << ARENA_SHIFT;
    let klen = 4096;
    for i in 0..block / klen {
        let mut k = vec![b'k'; klen];
        k[..8].copy_from_slice(&(i as u64).to_be_bytes());
        put_roomed(&m, &rd, &k, b"", false, none);
    }
    assert_eq!(
        m.keys.tail(unsafe { super::Writing::for_test() }),
        block,
        "premise: the keys fill their block"
    );
    assert!(
        m.keys.blocks[1].load(AtomicOrdering::Relaxed).is_null(),
        "premise: the block after it is not made"
    );
    put_roomed(&m, &rd, b"", b"value", false, none);
    assert_eq!(table_values(&m, b""), [b"value"]);
    put_roomed(&m, &rd, b"after", b"value", false, none);
    assert_eq!(table_values(&m, b"after"), [b"value"]);
    assert_eq!(table_values(&m, b""), [b"value"]);
}

/// Seeds of two words chosen by hand, a count's pin or a test's, key
/// the table's hash as a draw does: every secret is spread from the
/// words (`Seed::from_words`), so seeds of the words 1 to 128 and twice
/// them walk over numbered keys as the reference family does.
#[test]
fn a_seed_of_small_words_walks_as_a_drawn_one() {
    let keys: Vec<Vec<u8>> = (0..10_000usize)
        .map(|i| format!("{i:016}").into_bytes())
        .collect();
    let reference = family(&keys, 128, |d, _, i| {
        let s = splitmix(1_000_003 + d);
        splitmix(splitmix(s ^ i as u64).wrapping_add(s))
    });
    let pinned = family(&keys, 128, |d, k, _| {
        flatindex::Seed::from_words([d + 1, 2 * (d + 1)]).table_hash(k)
    });
    if let Err(e) = walks_as_random(&pinned, &reference) {
        panic!("seeds of small words: {e}");
    }
}

/// A hint ahead of a probe asks for the probe's own slot: from the slot
/// `hint_slot` names, the walk a probe takes reaches each key's entry
/// before a vacant slot, where a slot taken from other bits of the hash
/// starts a walk that meets a vacant slot first at most keys.
#[test]
fn the_hint_is_for_the_probes_slot() {
    let rd = Readers::new(false);
    let m = table();
    let keys: Vec<Vec<u8>> = (0..5_000u64)
        .map(|i| format!("{i:016}").into_bytes())
        .collect();
    for k in &keys {
        m.room(
            unsafe { super::Writing::for_test() },
            k.len(),
            MemTable::put_bytes(b"v"),
            &rd,
        )
        .unwrap();
        m.put(
            unsafe { super::Writing::for_test() },
            mem_hash(k),
            k,
            b"v",
            &rd,
            false,
        );
    }
    for (id, k) in keys.iter().enumerate() {
        let (idx, mut i) = m
            .hint_slot(mem_hash(k))
            .expect("a hashed table has an index");
        loop {
            let s = idx.slots[i].load(AtomicOrdering::Relaxed);
            assert_ne!(
                s, 0,
                "key {id}: the probe from the hint met a vacant slot first"
            );
            if s & 0xffff_ffff == id as u64 + 1 {
                break;
            }
            i = (i + 1) & idx.mask;
        }
    }
}

/// splitmix64, the walk tests' source of draws.
fn splitmix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The walk past each key's own slot in the live table's index as it
/// grows by its own rule (`INDEX_FIRST_SLOTS`, `index_full`, `slot_of`)
/// when `n` keys are put in order under `hash`, each entry's word the
/// table's (`Index::word`): the mean over the keys and the longest. A
/// growth places each entry once, as the table's does
/// (`a_growth_places_each_entry_once`).
fn walk(n: usize, hash: impl Fn(usize) -> u64) -> (f64, u64) {
    let mut slots = vec![0u64; INDEX_FIRST_SLOTS];
    let mut words: Vec<u64> = Vec::with_capacity(n);
    let place = |slots: &mut Vec<u64>, w: u64| {
        let mask = slots.len() - 1;
        let mut i = slot_of(w, mask);
        while slots[i] != 0 {
            i = (i + 1) & mask;
        }
        slots[i] = w;
    };
    for id in 0..n {
        let w = Index::word(hash(id), id);
        words.push(w);
        if index_full(words.len(), slots.len()) {
            slots = vec![0u64; slots.len() * 2];
            for &w in &words[..id] {
                place(&mut slots, w);
            }
        }
        place(&mut slots, w);
    }
    let mask = slots.len() - 1;
    let (mut sum, mut max) = (0u64, 0u64);
    for &w in &words {
        let (mut i, mut d) = (slot_of(w, mask), 0u64);
        while slots[i] != w {
            i = (i + 1) & mask;
            d += 1;
        }
        sum += d;
        max = max.max(d);
    }
    (sum as f64 / n as f64, max)
}

/// The two-sample Kolmogorov-Smirnov statistic of `a` and `b`.
fn ks(a: &[f64], b: &[f64]) -> f64 {
    let cdf = |v: &[f64], x: f64| v.iter().filter(|&&y| y <= x).count() as f64 / v.len() as f64;
    a.iter()
        .chain(b)
        .map(|&x| (cdf(a, x) - cdf(b, x)).abs())
        .fold(0.0, f64::max)
}

/// A family of `draws` hashes over `keys`: each draw's mean walk and
/// longest walk (`walk`), `hash` given the draw's number.
fn family(
    keys: &[Vec<u8>],
    draws: u64,
    hash: impl Fn(u64, &[u8], usize) -> u64,
) -> (Vec<f64>, Vec<f64>) {
    (0..draws)
        .map(|d| {
            let (m, x) = walk(keys.len(), |i| hash(d, &keys[i], i));
            (m, x as f64)
        })
        .unzip()
}

/// What a family of hashes must hold to over numbered keys: the mean of
/// its draws' mean walks within a hundredth of the reference family's,
/// and the two-sample Kolmogorov-Smirnov statistic of its per-draw means,
/// and of its per-draw longest walks, against the reference's, under
/// the critical value at 0.001.
fn walks_as_random(
    f: &(Vec<f64>, Vec<f64>),
    r: &(Vec<f64>, Vec<f64>),
) -> std::result::Result<(), String> {
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    let crit = (-(0.001f64 / 2.0).ln() / 2.0).sqrt() * (2.0 / f.0.len() as f64).sqrt();
    let (dm, kmean, kmax) = (
        mean(&f.0) / mean(&r.0) - 1.0,
        ks(&f.0, &r.0),
        ks(&f.1, &r.1),
    );
    if dm.abs() > 0.01 || kmean >= crit || kmax >= crit {
        return Err(format!(
            "mean {:+.2}% of the reference's, KS {kmean:.3} on the means and {kmax:.3} on the \
                 longest walks against {crit:.3}",
            100.0 * dm
        ));
    }
    Ok(())
}

/// The walk past a key's own slot over the suite's numbered keys, under
/// many draws of the live table's seed, is a random function's: held to
/// a reference family, a splitmix word for each key under each draw, by
/// the mean and by the two-sample Kolmogorov-Smirnov statistic of the
/// draws' mean and longest walks, and the reference held to linear
/// probing's mean displacement under an ideal hash, (1/(1-a) - 1)/2 at
/// load a. The draws are the first of splitmix's from fixed starts.
/// And the test tells a family that only looks random from one that
/// is: the seeded fold alone, `(a^s0)*(b^s1)` folded, whose spread
/// follows the draw, and the unkeyed hash before seeds, a family of one
/// function, each fail it.
#[test]
fn the_walk_over_numbered_keys_is_a_random_functions() {
    const DRAWS: u64 = 128;
    let fold = |a: u64, b: u64| {
        let m = u128::from(a) * u128::from(b);
        (m as u64) ^ ((m >> 64) as u64)
    };
    let words = |k: &[u8]| {
        (
            u64::from_le_bytes(k[..8].try_into().unwrap()),
            u64::from_le_bytes(k[8..].try_into().unwrap()),
        )
    };
    // The suite's numbered keys, and a big-endian counter in the first
    // word with the second constant, where a fold alone multiplies by a
    // constant.
    type Shape = (&'static str, fn(usize) -> Vec<u8>);
    let shapes: [Shape; 2] = [
        ("numbered", |i| format!("{i:016}").into_bytes()),
        ("a counter", |i| {
            [(i as u64).to_be_bytes(), [0u8; 8]].concat()
        }),
    ];
    // The reference hashes a key's rank, the same family over either shape.
    let sizes = [10_000usize, 100_000].map(|n| {
        let of_rank = family(&vec![Vec::new(); n], DRAWS, |d, _, i| {
            let s = splitmix(1_000_003 + d);
            splitmix(splitmix(s ^ i as u64).wrapping_add(s))
        });
        (n, of_rank)
    });
    for (shape, (n, reference)) in shapes
        .iter()
        .flat_map(|s| sizes.iter().map(move |of| (s, of)))
    {
        let n = *n;
        let (shape, key_of) = (shape.0, shape.1);
        let keys: Vec<Vec<u8>> = (0..n).map(key_of).collect();
        let ours = family(&keys, DRAWS, |d, k, _| {
            flatindex::Seed::from_words([splitmix(2 * d), splitmix(2 * d + 1)]).table_hash(k)
        });
        let single = family(&keys, DRAWS, |d, k, _| {
            let (a, b) = words(k);
            fold(a ^ splitmix(2 * d), b ^ splitmix(2 * d + 1))
        });
        // No draw in it, so every draw's walks are the first's.
        let one = family(&keys, 1, |_, k, _| {
            let (a, b) = words(k);
            fold(a ^ 0x9E37_79B9_7F4A_7C15, b ^ 0xD6E8_FEB8_6659_FD93)
        });
        let before = (one.0.repeat(DRAWS as usize), one.1.repeat(DRAWS as usize));
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let range = |v: &[f64]| {
            (
                v.iter().cloned().fold(f64::MAX, f64::min),
                v.iter().cloned().fold(0.0, f64::max),
            )
        };
        let mut cap = INDEX_FIRST_SLOTS;
        while index_full(n, cap) {
            cap *= 2;
        }
        let load = n as f64 / cap as f64;
        let model = (1.0 / (1.0 - load) - 1.0) / 2.0;
        eprintln!(
            "{shape}, {n} keys, load {load:.3}: model {model:.4}; reference {:.4}, means {:.4?}, \
                 longest {:?}; ours {:.4}, longest {:?}; the seeded fold {:.4}, longest {:?}; \
                 before seeds {:.4}, longest {:?}",
            mean(&reference.0),
            range(&reference.0),
            range(&reference.1),
            mean(&ours.0),
            range(&ours.1),
            mean(&single.0),
            range(&single.1),
            mean(&before.0),
            range(&before.1),
        );
        assert!(
            (mean(&reference.0) / model - 1.0).abs() < 0.01,
            "{shape}, {n}: the reference family's mean walk {:.4} against the model's {model:.4}",
            mean(&reference.0)
        );
        if let Err(e) = walks_as_random(&ours, reference) {
            panic!("{shape}, {n} keys, the seeded hash: {e}");
        }
        assert!(
            walks_as_random(&single, reference).is_err(),
            "{n}: the seeded fold passed"
        );
        assert!(
            walks_as_random(&before, reference).is_err(),
            "{n}: the hash before seeds passed"
        );
    }
}

/// A table hashes every key by its seed, the same way at the writer's
/// entry (`MemTable::hash`) as at a reader's that has the word already
/// (`hash_with`), and finds every key it was handed both ways, sixteen
/// bytes and not, in one table.
#[test]
fn a_table_hashes_one_way_at_both_ends() {
    let rd = Readers::new(false);
    let m = MemTable::new(BlockShape {
        index_populated: true,
        seed: crate::db::test_seed(),
        pool: None,
        tables: None,
    })
    .unwrap();
    let keys: Vec<Vec<u8>> = (0..3_000u64)
        .map(|i| {
            if i % 3 == 0 {
                format!("k{i:06}").into_bytes()
            } else {
                format!("{i:016}").into_bytes()
            }
        })
        .collect();
    for k in &keys {
        let kw = KeyWord::of(&test_seed(), k);
        assert_eq!(m.hash(k), m.hash_with(k, kw), "both ends");
        assert_eq!(m.hash(k), mem_hash(k));
        // A frozen table's hash for a read: by the read's word where
        // it took one, under the table's seed or another's, and the
        // table's own where the read took none (`Reader::table_word`).
        let other = KeyWord::of(&flatindex::Seed::from_words([7, 11]), k);
        for word in [Some(kw), Some(other), None] {
            assert_eq!(super::Reader::frozen_hash(&m, k, word), m.hash(k));
        }
        m.room(
            unsafe { super::Writing::for_test() },
            k.len(),
            MemTable::put_bytes(b"v"),
            &rd,
        )
        .unwrap();
        m.put(
            unsafe { super::Writing::for_test() },
            m.hash(k),
            k,
            b"v",
            &rd,
            false,
        );
    }
    for k in &keys {
        let kw = KeyWord::of(&test_seed(), k);
        assert!(m.get(k, MemTable::ALL).is_some(), "found by its own hash");
        assert!(
            m.get_with(m.hash_with(k, kw), k, MemTable::ALL).is_some(),
            "found by the reader's"
        );
    }
}

/// A table that overwrites (`Options::put_in_place`) writes a put over
/// the value a put left, where the lengths agree, and grows its arena
/// by nothing; a value of another length, and a chain an append has
/// grown past one value, take a tombstone and a value as before. Every
/// read answers the last put either way, and a table that does not
/// overwrite appends every put.
#[test]
fn a_put_overwrites_a_put_of_its_length_and_appends_anything_else() {
    let rd = Readers::new(false);
    for in_place in [true, false] {
        let m = MemTable::new(BlockShape {
            index_populated: true,
            seed: crate::db::test_seed(),
            pool: None,
            tables: None,
        })
        .unwrap();
        let k = b"overwritten-key".to_vec();
        let wrote = |m: &MemTable, v: &[u8]| {
            m.room(
                unsafe { super::Writing::for_test() },
                k.len(),
                MemTable::put_bytes(v),
                &rd,
            )
            .unwrap();
            m.put(
                unsafe { super::Writing::for_test() },
                m.hash(&k),
                &k,
                v,
                &rd,
                in_place,
            )
        };
        assert!(!wrote(&m, b"first"), "a new key's put appends");
        let used = m.vals.used();
        assert_eq!(wrote(&m, b"secnd"), in_place, "a put of the same length");
        assert_eq!(m.vals.used() == used, in_place, "the arena is where it was");
        assert_eq!(values(&m, &k), Some((vec![b"secnd".to_vec()], true)));
        assert!(
            !wrote(&m, b"longer value"),
            "a put of another length appends"
        );
        assert_eq!(values(&m, &k), Some((vec![b"longer value".to_vec()], true)));
        assert_eq!(wrote(&m, b"longer VALUE"), in_place, "and is a put's again");
        assert_eq!(values(&m, &k), Some((vec![b"longer VALUE".to_vec()], true)));
        // An append makes the chain two values: the head's predecessor
        // is a value, not the tombstone, so the next put appends.
        m.room(
            unsafe { super::Writing::for_test() },
            k.len(),
            MemTable::append_bytes(b"extra value!"),
            &rd,
        )
        .unwrap();
        m.append(
            unsafe { super::Writing::for_test() },
            m.hash(&k),
            &k,
            b"extra value!",
            &rd,
        );
        assert!(!wrote(&m, b"after append"), "a chain of two values");
        assert_eq!(values(&m, &k), Some((vec![b"after append".to_vec()], true)));
        // The writes are logged as writes either way.
        assert_eq!(m.log_len(), 6);
        // An empty value's chunk is a header alone, as long as a
        // tombstone's, so a head appended right after one sits where a
        // put's would: only the tombstone check tells them apart.
        let j = b"empty-then-more".to_vec();
        m.room(
            unsafe { super::Writing::for_test() },
            j.len(),
            MemTable::append_bytes(b""),
            &rd,
        )
        .unwrap();
        m.append(
            unsafe { super::Writing::for_test() },
            m.hash(&j),
            &j,
            b"",
            &rd,
        );
        m.room(
            unsafe { super::Writing::for_test() },
            j.len(),
            MemTable::append_bytes(b"abc"),
            &rd,
        )
        .unwrap();
        m.append(
            unsafe { super::Writing::for_test() },
            m.hash(&j),
            &j,
            b"abc",
            &rd,
        );
        m.room(
            unsafe { super::Writing::for_test() },
            j.len(),
            MemTable::put_bytes(b"xyz"),
            &rd,
        )
        .unwrap();
        assert!(
            !m.put(
                unsafe { super::Writing::for_test() },
                m.hash(&j),
                &j,
                b"xyz",
                &rd,
                in_place
            ),
            "no tombstone under the head"
        );
        assert_eq!(values(&m, &j), Some((vec![b"xyz".to_vec()], true)));
        // A key whose first write in the table is an append: its one
        // value links to nothing and stands over no tombstone, so an
        // older source's values below it are live, and a put of its
        // length appends the tombstone that masks them.
        let a = b"appended-first".to_vec();
        m.room(
            unsafe { super::Writing::for_test() },
            a.len(),
            MemTable::append_bytes(b"abcd"),
            &rd,
        )
        .unwrap();
        m.append(
            unsafe { super::Writing::for_test() },
            m.hash(&a),
            &a,
            b"abcd",
            &rd,
        );
        m.room(
            unsafe { super::Writing::for_test() },
            a.len(),
            MemTable::put_bytes(b"wxyz"),
            &rd,
        )
        .unwrap();
        assert!(
            !m.put(
                unsafe { super::Writing::for_test() },
                m.hash(&a),
                &a,
                b"wxyz",
                &rd,
                in_place
            ),
            "a value that links to nothing"
        );
        assert_eq!(values(&m, &a), Some((vec![b"wxyz".to_vec()], true)));
    }
}

/// A key's live values in the table as a reader takes them, oldest
/// first, and whether a tombstone ends its chain.
fn values(m: &MemTable, key: &[u8]) -> Option<(Vec<Vec<u8>>, bool)> {
    let e = m.get(key, MemTable::ALL)?;
    let (offs, tomb) = m.live_chain(e, SEE_ALL);
    Some((offs.iter().map(|&o| m.value_at(o).to_vec()).collect(), tomb))
}

/// A table that takes nothing but puts of keys it does not hold grows
/// its index as one that takes appends does, before it is half full,
/// since a put inserts at the slot its probe found (`index_insert_at`)
/// and the insert that rebuilds is reached only at half load: twenty
/// thousand keys, nineteen doublings of none, and every key a put of a
/// value over a tombstone, read back. A put that missed the rebuild
/// would fill the index and probe for a vacant slot for ever.
#[test]
fn a_table_of_puts_alone_grows_its_index_at_half_load() {
    let rd = Readers::new(false);
    let m = table();
    let key = |i: u32| format!("put-{i:011}").into_bytes();
    let mut grew = 0;
    let mut slots = m.index().unwrap().slots.len();
    for i in 0..20_000u32 {
        let k = key(i);
        m.room(
            unsafe { super::Writing::for_test() },
            k.len(),
            MemTable::put_bytes(format!("v{i}").as_bytes()),
            &rd,
        )
        .unwrap();
        m.put(
            unsafe { super::Writing::for_test() },
            mem_hash(&k),
            &k,
            format!("v{i}").as_bytes(),
            &rd,
            false,
        );
        let now = m.index().unwrap().slots.len();
        if now != slots {
            grew += 1;
            slots = now;
        }
        assert!(
            m.len() * 2 <= slots,
            "{} entries in an index of {slots} slots",
            m.len()
        );
    }
    assert!(grew >= 4, "the index grew {grew} times");
    for i in 0..20_000u32 {
        assert_eq!(
            values(&m, &key(i)),
            Some((vec![format!("v{i}").into_bytes()], true)),
            "key {i}"
        );
    }
    // Again over every key: the put of a key the table holds.
    for i in (0..20_000u32).step_by(3) {
        let k = key(i);
        m.room(
            unsafe { super::Writing::for_test() },
            k.len(),
            MemTable::put_bytes(format!("w{i}").as_bytes()),
            &rd,
        )
        .unwrap();
        m.put(
            unsafe { super::Writing::for_test() },
            mem_hash(&k),
            &k,
            format!("w{i}").as_bytes(),
            &rd,
            false,
        );
    }
    for i in 0..20_000u32 {
        let want = if i % 3 == 0 { "w" } else { "v" };
        assert_eq!(
            values(&m, &key(i)),
            Some((vec![format!("{want}{i}").into_bytes()], true)),
            "key {i} after the second put"
        );
    }
    assert_eq!(m.len(), 20_000, "a second put makes no entry");
}

/// Two keys whose hashes share the half an index slot keeps, found by
/// search, are two entries: the put's probe tells a key from another
/// that shares its tag by the key, as a reader's does, and the second
/// key's put lands at the vacant slot after the first's. A compare the
/// probe reaches only on such a pair is tested with the pair built.
#[test]
fn two_keys_that_share_a_tag_are_two_entries() {
    let key = |i: u32| format!("k{i:015}").into_bytes();
    let mut seen: std::collections::HashMap<u32, u32> = Default::default();
    let (a, b) = (0u32..4_000_000)
        .find_map(|i| {
            let tag = (mem_hash(&key(i)) >> 32) as u32;
            seen.insert(tag, i).map(|j| (j, i))
        })
        .expect("two keys of one tag among four million");
    let (ka, kb) = (key(a), key(b));
    assert_ne!(ka, kb);
    assert_eq!(mem_hash(&ka) >> 32, mem_hash(&kb) >> 32, "one tag");
    let rd = Readers::new(false);
    let m = table();
    m.room(
        unsafe { super::Writing::for_test() },
        ka.len(),
        MemTable::put_bytes(b"a1"),
        &rd,
    )
    .unwrap();
    m.put(
        unsafe { super::Writing::for_test() },
        mem_hash(&ka),
        &ka,
        b"a1",
        &rd,
        false,
    );
    m.room(
        unsafe { super::Writing::for_test() },
        kb.len(),
        MemTable::put_bytes(b"b1"),
        &rd,
    )
    .unwrap();
    m.put(
        unsafe { super::Writing::for_test() },
        mem_hash(&kb),
        &kb,
        b"b1",
        &rd,
        false,
    );
    assert_eq!(m.len(), 2, "two keys, two entries");
    assert_eq!(values(&m, &ka), Some((vec![b"a1".to_vec()], true)));
    assert_eq!(values(&m, &kb), Some((vec![b"b1".to_vec()], true)));
    let (ia, ib) = (
        m.probe_or_vacant(mem_hash(&ka), &ka),
        m.probe_or_vacant(mem_hash(&kb), &kb),
    );
    assert!(ia.is_ok() && ib.is_ok() && ia != ib, "{ia:?} {ib:?}");
    // A second put of each lands on its own chain.
    m.room(
        unsafe { super::Writing::for_test() },
        kb.len(),
        MemTable::put_bytes(b"b2"),
        &rd,
    )
    .unwrap();
    m.put(
        unsafe { super::Writing::for_test() },
        mem_hash(&kb),
        &kb,
        b"b2",
        &rd,
        false,
    );
    m.room(
        unsafe { super::Writing::for_test() },
        ka.len(),
        MemTable::put_bytes(b"a2"),
        &rd,
    )
    .unwrap();
    m.put(
        unsafe { super::Writing::for_test() },
        mem_hash(&ka),
        &ka,
        b"a2",
        &rd,
        false,
    );
    assert_eq!(m.len(), 2);
    assert_eq!(values(&m, &ka), Some((vec![b"a2".to_vec()], true)));
    assert_eq!(values(&m, &kb), Some((vec![b"b2".to_vec()], true)));
}
