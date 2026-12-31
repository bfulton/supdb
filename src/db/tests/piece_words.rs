use super::*;

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:012}").into_bytes()
}

/// A level-0 piece of the keys `keys`, in order, written under a seed
/// of its own (`id`'s) and opened under the fences `lo` and `hi`, as a
/// seal's aligned piece is. The file may hold keys below the low fence
/// (`Db::name_fits`).
fn piece(dir: &Path, id: u64, keys: &[u32], lo: &[u8], hi: Option<&[u8]>) -> std::sync::Arc<Seg> {
    let opts = Options::default();
    let mut sopts = Db::segment_opts(&opts);
    sopts.seed = Some(flatindex::Seed::from_words([id, !id]));
    let name = fenced_name(NAME_PCS, id, id, lo, hi);
    let tmp = dir.join(format!("seal-{id:08}.tmp"));
    let mut w = PieceWriter::create(&tmp, &sopts, 0, opts.inline_bytes).unwrap();
    for &k in keys {
        w.begin(&key(k)).unwrap();
        w.value(format!("v{id}-{k}").as_bytes());
        w.end_with(false).unwrap();
    }
    let (seg, ord) = w.finish_unsynced().unwrap();
    drop(seg);
    write_ord(dir, &name, &ord).unwrap();
    std::fs::rename(&tmp, dir.join(&name)).unwrap();
    let seg = Seg::open(
        Home::at(dir),
        &name,
        false,
        false,
        true,
        KeyCheck::AtOpen,
        &Default::default(),
    )
    .unwrap();
    assert_eq!(
        seg.key_hash,
        flatindex::KeyHash::Seeded(sopts.seed.unwrap())
    );
    assert!(seg.bloom.is_some(), "a piece carries a filter");
    std::sync::Arc::new(seg)
}

/// The words a read takes of the pieces over its key
/// (`PieceWords::ask`) are each piece's own: for more pieces than the
/// read asks ahead, every one under a seed of its own, some fenced
/// below the key and some above it, the word handed for a piece is
/// that piece's hash of the key; it is handed for the lookup where the
/// piece's fences hold the key and its filter lets the key through,
/// as the tests' own ask says (`Seg::may_hold`), and nowhere else, a
/// key the piece's file holds below its fence included; and the
/// lookup by it finds the key in every piece that holds it and in no
/// other. A word taken under another piece's seed finds nothing, and
/// under debug assertions the piece refuses it (`Seg::bits`).
#[test]
fn a_read_hands_each_piece_its_own_word() {
    let dir = crate::scratch::path("piece-words");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    const PIECES: u32 = PLACED_ASKS as u32 + 4;
    // The fences by turn: open, a middle range, and from a key up.
    let fences = |s: u32| -> (Vec<u8>, Option<Vec<u8>>) {
        match s % 3 {
            0 => (Vec::new(), None),
            1 => (key(1_000), Some(key(3_000))),
            _ => (key(2_000), None),
        }
    };
    let within = |s: u32, k: u32| match s % 3 {
        0 => true,
        1 => (1_000..3_000).contains(&k),
        _ => k >= 2_000,
    };
    // What a piece's file holds, its fences aside, and what the piece
    // holds: the file's keys within the fences.
    let filed = |s: u32, k: u32| {
        let end = if s % 3 == 1 { 3_000 } else { 4_000 };
        k < end && (k % PIECES == s || k % 5 == s % 5)
    };
    let holds = |s: u32, k: u32| filed(s, k) && within(s, k);
    let l0: Vec<std::sync::Arc<Seg>> = (0..PIECES)
        .map(|s| {
            let keys: Vec<u32> = (0..4_000).filter(|&k| filed(s, k)).collect();
            assert!(keys.len() > 100, "piece {s} holds keys");
            let (lo, hi) = fences(s);
            piece(&dir, u64::from(s) + 1, &keys, &lo, hi.as_deref())
        })
        .collect();
    assert!(l0.len() > PLACED_ASKS, "pieces older than the asks reach");
    // Every piece's word of one key is its own.
    let one = key(2_500);
    let mut seen: Vec<u64> = l0.iter().map(|s| s.key_hash.hash(&one).bits()).collect();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), l0.len(), "a seed a piece");
    let mut probes: Vec<Vec<u8>> = (0..4_200).step_by(7).map(key).collect();
    probes.extend([
        Vec::new(),
        vec![0xff; 16],
        key(999),
        key(1_000),
        key(2_999),
        key(3_000),
    ]);
    let (mut found, mut passed, mut out, mut late) = (0u32, 0u32, 0u32, 0u32);
    let (mut shut, mut shut_late) = (0u32, 0u32);
    for p in &probes {
        let k: Option<u32> = std::str::from_utf8(p)
            .ok()
            .and_then(|t| t.strip_prefix("key-"))
            .and_then(|t| t.parse().ok());
        let mut words = PieceWords::unasked();
        words.ask(&l0, p);
        assert_eq!(words.n, PLACED_ASKS, "the newest pieces' words");
        for (i, seg) in l0.iter().enumerate() {
            let s = i as u32;
            let in_fences = match k {
                Some(k) => within(s, k),
                // The empty key is below every fence and the key of
                // 0xff bytes above every one.
                None => p.is_empty() && s.is_multiple_of(3) || !p.is_empty() && s % 3 != 1,
            };
            let j = l0.len() - 1 - i;
            let of = words.of(j, seg, p);
            assert_eq!(seg.bits(of), seg.key_hash.hash(p), "piece {s}, {p:?}");
            let held = words.held(j, seg, p);
            assert_eq!(
                held.is_some(),
                seg.may_hold(p),
                "piece {s}, {p:?}: the filter"
            );
            if !in_fences {
                assert!(held.is_none(), "piece {s}, {p:?}: the fences");
                out += 1;
                // A key the file holds, which the filter lets through
                // and the fences alone keep out.
                if k.is_some_and(|k| filed(s, k)) {
                    assert!(seg.filter_may(of), "piece {s}, {p:?}: a filter's own key");
                    shut += 1;
                    shut_late += u32::from(j >= PLACED_ASKS);
                }
            }
            let has = k.is_some_and(|k| holds(s, k));
            match held {
                Some(w) => {
                    passed += 1;
                    assert_eq!(
                        seg.raw().tomb_hashed(p, seg.bits(w)).is_some(),
                        has,
                        "piece {s}, {p:?}: the lookup by the word handed"
                    );
                    found += u32::from(has);
                    late += u32::from(has && j >= PLACED_ASKS);
                }
                None => assert!(!has, "piece {s}, {p:?}: a piece's key its filter refused"),
            }
        }
    }
    // What the loop met: keys found, by pieces past the asks too;
    // filters that turned a key away within the fences; and fences
    // that left a key out.
    assert!(
        found > 1_000 && late > 50,
        "{found} found, {late} past the asks"
    );
    assert!(
        passed < found + found / 4,
        "{passed} passed a filter, {found} held"
    );
    assert!(out > 5_000, "{out} left out by a fence");
    assert!(
        shut > 100 && shut_late > 5,
        "{shut} of a file's keys kept out by a fence alone, {shut_late} past the asks"
    );
    // A word under one piece's seed is no other piece's: it finds
    // nothing there.
    let (a, b) = (&l0[0], &l0[3]);
    let both: Vec<u32> = (0..4_000).filter(|&k| holds(0, k) && holds(3, k)).collect();
    assert!(both.len() > 20, "keys the two open pieces both hold");
    for &k in &both {
        let p = key(k);
        assert!(b.raw().tomb_hashed(&p, b.key_hash.hash(&p)).is_some());
        assert!(
            b.raw().tomb_hashed(&p, a.key_hash.hash(&p)).is_none(),
            "key {k} found by another piece's word"
        );
    }
    drop(l0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Each of the point read's paths, called by name over one store,
/// answers as the model does where it answers at all: a partition
/// under five pieces of a seal each, every piece under a seed of its
/// own and several holding the key, then a sixth with tombstones, a
/// live table over them, and that table sealed. The placed read, the layered read, the
/// general read and the count each take the pieces' words from the
/// read's asks, the general read's and the count's through the
/// tombstone pass once a tombstone stands; a word handed to the wrong
/// piece finds nothing there and is refused (`Seg::bits`). The
/// two-source read first, over the partition alone, and it and the
/// placed read again by the partition's word a read past a shared table
/// takes with it (`Fell`).
#[test]
fn each_read_over_pieces_answers_as_the_model() {
    let dir = crate::scratch::path("piece-words-reads");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        zpages: ZPages::Off,
        l0_trigger: 64,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let mut model: std::collections::BTreeMap<Vec<u8>, Vec<Vec<u8>>> = Default::default();
    let add = |db: &mut Db,
               model: &mut std::collections::BTreeMap<_, Vec<Vec<u8>>>,
               k: u32,
               v: String| {
        db.append(&key(k), v.as_bytes());
        model.entry(key(k)).or_default().push(v.into_bytes());
    };
    // The partition: the even keys.
    for k in (0..2_000).step_by(2) {
        add(&mut db, &mut model, k, format!("v0-{k}"));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "a partition, no piece");
    let probes: Vec<Vec<u8>> = (0..2_010)
        .map(key)
        .chain([Vec::new(), vec![0xff; 16], b"key-".to_vec()])
        .collect();
    let all = probes.len() as u32;
    // The two-source read over the partition alone, by the word it
    // takes itself and by the one it is given (`Fell`).
    {
        let _e = db.entered();
        let st = db.state();
        let mut lone = 0;
        for p in &probes {
            let want = model.get(p).cloned().unwrap_or_default();
            let fell = db.fell(st, p, st.mem.hash(p));
            assert!(
                fell.is_some_and(|f| f.part.is_some()),
                "the partition's word was taken"
            );
            for pre in [None, fell] {
                let mut got: Vec<Vec<u8>> = Vec::new();
                let mut f = |v: &[u8]| got.push(v.to_vec());
                if let Some(n) = db.read_lone(st, p, false, pre, &mut f) {
                    assert_eq!(
                        n.unwrap() as usize,
                        want.len(),
                        "the two-source read's count: {p:?}"
                    );
                    assert_eq!(got, want, "the two-source read: {p:?}");
                    lone += 1;
                }
            }
        }
        assert_eq!(lone, 2 * all, "every two-source read answered, both ways");
    }
    // Five pieces over it: a fifth of the keys in each, and every
    // seventh key in all five.
    for r in 0..5u32 {
        for k in 0..2_000 {
            if k % 5 == r || k % 7 == 0 {
                add(&mut db, &mut model, k, format!("p{r}-{k}"));
            }
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        assert_eq!(db.levels(), (1, r as usize + 1), "a piece a seal");
    }
    // Every path over every probe: (placed, layered) reads that
    // answered, which the others are held to as well as the model.
    // The placed read by the words it takes itself, and again by the
    // partition's word it is given (`Fell`).
    let check = |db: &Db, model: &std::collections::BTreeMap<Vec<u8>, Vec<Vec<u8>>>, when: &str| {
        let _e = db.entered();
        let st = db.state();
        let (mut placed, mut layered) = (0u32, 0u32);
        for p in &probes {
            let want = model.get(p).cloned().unwrap_or_default();
            let mut got: Vec<Vec<u8>> = Vec::new();
            let n = db
                .read_sources::<_, false>(st, p, |v: &[u8]| got.push(v.to_vec()))
                .unwrap();
            assert_eq!(got, want, "{when}, the general read: {p:?}");
            assert_eq!(
                n as usize,
                want.len(),
                "{when}, the general read's count: {p:?}"
            );
            assert_eq!(
                db.count_in(p).unwrap() as usize,
                want.len(),
                "{when}, the count: {p:?}"
            );
            let fell = db.fell(st, p, st.mem.hash(p));
            assert!(
                fell.is_some_and(|f| f.part.is_some()),
                "{when}: the partition's word was taken"
            );
            let mut answered = [false; 2];
            for (way, pre) in [None, fell].into_iter().enumerate() {
                got.clear();
                let mut f = |v: &[u8]| got.push(v.to_vec());
                if let Some(n) = db.read_placed(st, p, false, pre, &mut f) {
                    assert_eq!(
                        n.unwrap() as usize,
                        want.len(),
                        "{when}, the placed read's count, way {way}: {p:?}"
                    );
                    assert_eq!(got, want, "{when}, the placed read, way {way}: {p:?}");
                    answered[way] = true;
                }
            }
            assert_eq!(
                answered[0], answered[1],
                "{when}: the placed read both ways: {p:?}"
            );
            placed += u32::from(answered[0]);
            got.clear();
            let mut f = |v: &[u8]| got.push(v.to_vec());
            if let Some(n) = db.read_layers(st, p, &mut f) {
                assert_eq!(
                    n.unwrap() as usize,
                    want.len(),
                    "{when}, the layered read's count: {p:?}"
                );
                assert_eq!(got, want, "{when}, the layered read: {p:?}");
                layered += 1;
            }
        }
        (placed, layered)
    };
    // The premise: five pieces over the one range, a seed each, and
    // keys that several of them hold.
    {
        let _e = db.entered();
        let st = db.state();
        let l0 = st.pieces_over(st.parts, 0);
        assert_eq!((st.parts, l0.len()), (1, 5));
        let one = key(700);
        let mut seen: Vec<u64> = l0.iter().map(|s| s.key_hash.hash(&one).bits()).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), 5, "a seed a piece");
        assert!(
            l0.iter()
                .all(|s| s.raw().tomb_hashed(&one, s.key_hash.hash(&one)).is_some()),
            "key 700 in every piece"
        );
        assert!(!st.has_tombstones(), "no tombstone yet");
    }
    assert_eq!(
        check(&db, &model, "five pieces"),
        (all, all),
        "every read answered on both paths"
    );
    // A sixth piece, of tombstones each with a value after it: a
    // record of the common shape still, as every record so far is.
    for k in (0..2_000).step_by(11) {
        db.delete(&key(k));
        model.insert(key(k), Vec::new());
        add(&mut db, &mut model, k, format!("t-{k}"));
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels(), (1, 6), "the piece of tombstones");
    {
        let _e = db.entered();
        assert!(db.state().has_tombstones(), "a tombstone stands");
    }
    assert_eq!(
        check(&db, &model, "a piece of tombstones"),
        (all, all),
        "every read answered on both paths"
    );
    // A live table over all of it, with values and tombstones.
    let bare = |k: u32| !k.is_multiple_of(13) && k.is_multiple_of(17);
    for k in 0..2_010 {
        if k % 13 == 0 {
            add(&mut db, &mut model, k, format!("l-{k}"));
        } else if bare(k) {
            db.delete(&key(k));
            model.insert(key(k), Vec::new());
        }
    }
    db.commit().unwrap();
    assert_eq!(check(&db, &model, "a live table over them"), (all, all));
    // And that table sealed, a seventh piece: a tombstone with no
    // value after it is no record of the common shape, and the lean
    // reads leave its key to the general one, with any key whose
    // probe meets such a record of its tag on the way, which follows
    // the seeds drawn. Every path that answers still answers as the
    // model.
    db.seal().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels(), (1, 7), "the live table's piece");
    let bares = (0..2_010).filter(|&k| bare(k)).count() as u32;
    let (placed, layered) = check(&db, &model, "a piece of bare tombstones");
    assert!(
        placed <= all - bares && layered <= all - bares && placed.min(layered) > all / 2,
        "{placed} placed and {layered} layered reads of {all}, {bares} keys under a bare tombstone"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A piece refuses a word taken under another piece's seed, in every
/// build that has debug assertions, which every test's has: the
/// check each read's hand-over is held to.
#[cfg(debug_assertions)]
#[test]
fn a_piece_refuses_anothers_word() {
    let dir = crate::scratch::path("piece-words-refuse");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let keys: Vec<u32> = (0..200).collect();
    let a = piece(&dir, 1, &keys, &[], None);
    let b = piece(&dir, 2, &keys, &[], None);
    let p = key(7);
    assert_eq!(a.bits(a.word(&p)), a.key_hash.hash(&p));
    let w = a.word(&p);
    let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| b.bits(w)));
    drop((a, b));
    let _ = std::fs::remove_dir_all(&dir);
    let e = refused.expect_err("another piece's word taken");
    let said = e
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| e.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(
        said.contains("was handed to another segment"),
        "the refusal's words: {said}"
    );
}

/// A point read finds its own partition among as many as a store has, from one
/// to twelve: every key, the keys between two and past each fence, and those
/// below the first and past the last, with nothing of the key in the live
/// table, a record of it and a tombstone.
#[test]
fn a_point_read_finds_its_partition_among_any_number() {
    let dir = crate::scratch::path("searched-parts");
    let mut counts = Vec::new();
    for keys in [100u32, 700, 1_300, 2_000, 2_700, 3_300, 4_000, 4_700, 5_400] {
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            partition_bytes: Some(64 << 10),
            publish_in_background: false,
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        let value = |k: u32| format!("{k:0100}").into_bytes();
        // Every third number is a key's.
        for k in 0..keys {
            db.put(&key(3 * k), &value(3 * k));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let fences: Vec<Vec<u8>> = {
            let _op = db.op();
            let st = db.state();
            let by_words = st.fences.part_by(st.parts, b"", || usize::MAX);
            assert!(st.parts == 1 || by_words == 0, "a word for each fence");
            assert_eq!(st.parts, st.segs.len(), "no piece over the partitions");
            let his = st.segs.iter().filter_map(|s| s.hi.clone());
            his.map(|h| h.to_vec()).collect()
        };
        counts.push(fences.len() + 1);
        let read = |db: &Db, k: &[u8]| {
            let mut got = Vec::new();
            let n = db.read_all(k, |v| got.push(v.to_vec())).unwrap();
            assert_eq!(n, got.len() as u64);
            got
        };
        let check = |db: &Db, of: &dyn Fn(u32) -> Vec<Vec<u8>>| {
            for k in 0..3 * keys + 2 {
                assert_eq!(read(db, &key(k)), of(k), "{k} of {} fences", fences.len());
            }
            for h in &fences {
                // No key is a fence, or a byte either side of one, but what
                // the numbers above are.
                let mut past = h.clone();
                past.push(0);
                assert!(read(db, &past).is_empty(), "{past:?}");
            }
            for k in [&b""[..], b"a", b"key-", b"key-9", b"z", &[0xff; 20]] {
                assert!(read(db, k).is_empty(), "{k:?}");
            }
        };
        let there = |k: u32| k.is_multiple_of(3) && k < 3 * keys;
        check(&db, &|k| there(k).then(|| value(k)).into_iter().collect());
        // The live table over the partitions: a tombstone of every fifth
        // number, a record more of every seventh.
        for k in (0..3 * keys).step_by(5) {
            db.delete(&key(k));
        }
        for k in (0..3 * keys).step_by(7) {
            db.append(&key(k), b"live");
        }
        db.commit().unwrap();
        check(&db, &|k| {
            let old = (there(k) && !k.is_multiple_of(5)).then(|| value(k));
            let new = (k.is_multiple_of(7) && k < 3 * keys).then(|| b"live".to_vec());
            old.into_iter().chain(new).collect()
        });
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        counts[0] == 1 && counts[1..3].iter().all(|n| (2..4).contains(n)) && counts[8] > 8,
        "premise: {counts:?} partitions"
    );
}

/// A point read beside a run of ordered ingest answers what every source
/// holds, by the read of the sources under the run alone or of the run alone
/// (`MemTable::under_run`, `run_entry`): keys below what the run opened above,
/// keys between that and the run's first, the run's own, those between and
/// past them, keys that share their first sixteen bytes with the greatest key
/// before the run, and the batch no commit has covered, which the writer reads
/// and a handle does not. Over partitions alone, over pieces beside them, and
/// with the run closed and its landing held, where a key the run may hold is
/// the layered read's.
#[test]
fn a_point_read_beside_a_run_reads_one_side_of_it() {
    type Model = std::collections::BTreeMap<Vec<u8>, Vec<Vec<u8>>>;
    for pieces in [false, true] {
        let dir = crate::scratch::path(&format!("beside-run-{pieces}"));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            partition_bytes: Some(64 << 10),
            publish_in_background: false,
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        let mut model = Model::new();
        for k in (0..6_000u32).step_by(3) {
            db.put(&key(k), &[b'v'; 100]);
            model.insert(key(k), vec![vec![b'v'; 100]]);
        }
        // The greatest key, and the run's beside it, are of more than
        // sixteen bytes and tie in the first of them.
        let long = |n: u32| format!("key-900000000000/{n:03}").into_bytes();
        assert_eq!(long(0)[..16], long(900)[..16]);
        db.put(&long(100), b"greatest");
        model.insert(long(100), vec![b"greatest".to_vec()]);
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        if pieces {
            for k in (0..6_000u32).step_by(300) {
                db.append(&key(k), b"piece");
                model.entry(key(k)).or_default().push(b"piece".to_vec());
            }
            db.commit().unwrap();
            db.seal().unwrap();
            db.settle_work().unwrap();
        }
        let r = db.reader().unwrap();
        for k in [200, 300, 400] {
            db.append(&long(k), b"run");
            model.insert(long(k), vec![b"run".to_vec()]);
        }
        db.commit().unwrap();
        db.append(&long(500), b"staged");
        {
            let _op = db.op();
            let st = db.state();
            assert!(st.mem.ordered && st.frozen.is_empty() && st.parts > 1);
            assert_eq!(st.segs.len() > st.parts, pieces, "premise: the pieces");
            assert!(st.mem.under_run(&key(5_999)), "told from the key alone");
            assert!(!st.mem.under_run(&long(0)), "a tie is not");
        }
        let read = |r: &Reader, k: &[u8]| {
            let mut got = Vec::new();
            let n = r.read_all(k, |v| got.push(v.to_vec())).unwrap();
            assert_eq!(n, got.len() as u64);
            got
        };
        let asked: Vec<Vec<u8>> = (0..6_010)
            .map(key)
            .chain((0..600).step_by(50).map(long))
            .chain([Vec::new(), b"z".to_vec()])
            .collect();
        // The run's keys, and past its first those it lacks: the run ends
        // the read.
        let over = |k: &&Vec<u8>| k.as_slice() >= long(200).as_slice();
        let check = |r: &Reader, model: &Model, staged: bool, closed: bool| {
            let lean = |r: &Reader| {
                let (lone, layers) = r.point_lean_reads();
                (
                    lone + layers,
                    r.point_placed_reads(),
                    r.point_live_ended_reads(),
                )
            };
            let before = lean(r);
            for k in &asked {
                let mut want = model.get(k).cloned().unwrap_or_default();
                if staged && *k == long(500) {
                    want.push(b"staged".to_vec());
                }
                assert_eq!(read(r, k), want, "{:?}", String::from_utf8_lossy(k));
            }
            let after = lean(r);
            let (n, ended) = (asked.len() as u64, asked.iter().filter(over).count() as u64);
            assert!(ended > 5, "premise: keys the run may hold");
            assert_eq!(after.0 - before.0, n, "no read is the general one");
            if closed {
                assert_eq!(after.1 - before.1, n - ended, "those under the run");
            } else {
                assert_eq!(after.2 - before.2, ended, "the run's");
                let placed = if pieces { n - ended } else { 0 };
                assert_eq!(after.1 - before.1, placed, "those over a piece");
            }
        };
        check(&r, &model, false, false);
        check(&db, &model, true, false);
        // The run closed, its landing held, by a write of a key under it.
        db.hold_seal_landing(true);
        db.append(&key(1), b"below");
        db.commit().unwrap();
        model.insert(long(500), vec![b"staged".to_vec()]);
        model.insert(key(1), vec![b"below".to_vec()]);
        {
            let _op = db.op();
            let st = db.state();
            assert!(!st.mem.ordered && st.frozen.len() == 1 && st.frozen[0].ordered);
        }
        check(&r, &model, false, true);
        check(&db, &model, false, true);
        db.hold_seal_landing(false);
        drop(r);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
