use super::*;
use std::collections::BTreeMap;

type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "supdb-next-failed-merge-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Values past the inline limit, so that they are in blocks, which a
/// merge reads and its open does not.
fn opts() -> Options {
    Options {
        direct_ingest: false,
        publish_in_background: false,
        partition_bytes: Some(256 << 10),
        l0_trigger: 2,
        zpages: ZPages::Off,
        ..Options::default()
    }
}

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:06}").into_bytes()
}

/// A value of a kilobyte that does not compress.
fn value(k: u32, round: u32) -> Vec<u8> {
    let mut x = (u64::from(k) << 32 | u64::from(round)) ^ 0x9e37_79b9_7f4a_7c15;
    let mut v = Vec::with_capacity(1024);
    while v.len() < 1024 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v
}

fn write(db: &mut Db, model: &mut Model, keys: impl Iterator<Item = u32>, round: u32) {
    for k in keys {
        db.append(&key(k), &value(k, round));
        model.entry(key(k)).or_default().push(value(k, round));
    }
    db.commit().unwrap();
}

/// The live segments' names, partitions first.
fn live(db: &Db) -> Vec<String> {
    let _op = db.op();
    db.segs().iter().map(|s| s.name.clone()).collect()
}

/// Every file of a segment's, a merge's temp name or an ordered index in
/// the store's directory that no live segment has.
fn strays(db: &Db) -> Vec<String> {
    let names = live(db);
    let ords: Vec<String> = names.iter().filter_map(|n| Db::ord_name_for(n)).collect();
    vault::names(&db.dir)
        .unwrap()
        .into_iter()
        .filter(|n| {
            (n.ends_with(".sup") && !names.contains(n))
                || (n.starts_with("ord-") && !ords.contains(n))
                || n.starts_with("compact-")
                || n.starts_with("zpg-")
        })
        .collect()
}

/// The outputs the store's merges have begun: each takes an id.
fn next_id(db: &Db) -> u64 {
    db.shared.next_seg.load(AtomicOrdering::Acquire)
}

fn holds(db: &Db, model: &Model, what: &str) {
    for (k, want) in model {
        let mut got = Vec::new();
        db.read_all(k, |v| got.push(v.to_vec())).unwrap();
        assert!(got == *want, "{what}: {}", String::from_utf8_lossy(k));
    }
}

/// The partitions' fences and the pieces cut at each, in key order.
fn pieces_a_range(db: &Db) -> Vec<(Fence, usize)> {
    let _op = db.op();
    let segs = db.segs();
    segs.iter()
        .filter(|s| s.level > 0)
        .map(|p| {
            let over = segs
                .iter()
                .filter(|s| s.level == 0 && fences_overlap(&s.lo, &s.hi, &p.lo, &p.hi))
                .count();
            ((p.lo.clone(), p.hi.clone()), over)
        })
        .collect()
}

fn landed(db: &mut Db) {
    db.seal().unwrap();
    crate::bytes::wait_for("the seal's landing", || {
        if db.in_flight().0 {
            db.commit().unwrap();
        }
        !db.in_flight().0
    });
}

/// A block of the last partition's values that does not read as it was
/// written: the merge that reads it gives back the outputs it had
/// finished and the one it was writing, the input is refused from then on
/// with the merge's words, by its name, and no merge reads it again. The
/// ranges beside it are merged all the same, by the plans and by the
/// flush, which answers the refusal.
#[test]
fn a_merge_that_meets_a_damaged_block_leaves_nothing_and_its_range_alone_waits() {
    let d = scratch("block");
    let mut model = Model::new();
    let mut db = Db::create(&d, opts()).unwrap();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    let (parts, l0) = db.levels();
    assert!(parts >= 4 && l0 == 0, "premise: {parts} partitions");
    let last = live(&db).pop().unwrap();
    drop(db);
    let at = |d: &Path| {
        let bytes = std::fs::read(d.join(&last)).unwrap();
        (bytes[bytes.len() / 4 * 3], bytes.len() as u64 / 4 * 3)
    };
    let write_at = |byte: u8, at: u64| {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(d.join(&last))
            .unwrap();
        f.write_all_at(&[byte], at).unwrap();
    };
    let (byte, off) = at(&d);
    write_at(byte ^ 1, off);
    let mut db = Db::open(&d, opts()).unwrap();
    // Every range due at once, so that one merge takes them, in key order,
    // and has finished outputs as it meets the damage.
    write(&mut db, &mut model, (0..2000).step_by(10), 1);
    landed(&mut db);
    assert_eq!(db.levels(), (parts, parts), "premise: a piece a range");
    let before = next_id(&db);
    let mut words = Vec::new();
    for round in 0..3 {
        let e = db.flush().expect_err("the damage answered").to_string();
        assert!(
            e.contains(&format!("compact input {last}")) && e.contains("block checksum mismatch"),
            "flush {round}: {e}"
        );
        words.push(e);
        assert_eq!(strays(&db), Vec::<String>::new(), "flush {round}");
        if round == 0 {
            assert!(
                next_id(&db) >= before + 2,
                "premise: outputs finished ahead of the damage"
            );
            // The byte put back: a merge that read the input again would
            // be made.
            write_at(byte, off);
        }
    }
    assert!(words.iter().all(|w| *w == words[0]), "{words:?}");
    let over = |db: &Db| -> Vec<usize> { pieces_a_range(db).iter().map(|(_, n)| *n).collect() };
    let mut want = vec![0; parts];
    want[parts - 1] = 1;
    assert_eq!(over(&db), want, "the flush drained the ranges beside");
    // And the plans of the landings merge the ranges beside, though the
    // refused one holds the most pieces from here on.
    let mut told = 0;
    for round in 2..8 {
        write(&mut db, &mut model, (0..2000).step_by(10), round);
        db.seal().unwrap();
        // A commit after the seal's landing answers the refusal, where the
        // landing's plan found nothing else due.
        let mut landed = false;
        crate::bytes::wait_for("the seal's landing and a commit after", || {
            let last_look = landed;
            landed = !db.in_flight().0;
            if let Err(e) = db.commit() {
                assert!(e.to_string().contains(&last), "round {round}: {e}");
                told += 1;
            }
            last_look
        });
        let _ = db.settle();
        let _ = db.commit();
    }
    let _ = db.settle();
    assert!(told > 0, "no landing answered the refusal");
    let n = over(&db);
    assert!(
        n[..parts - 1].iter().all(|n| *n <= opts().l0_trigger) && n[parts - 1] >= 7,
        "the pieces over each range: {n:?}"
    );
    assert_eq!(strays(&db), Vec::<String>::new());
    // Sound in the file by now, every key reads.
    holds(&db, &model, "live");
    drop(db);
    let mut db = Db::open(&d, opts()).unwrap();
    db.flush().expect("a reopened store reads the input again");
    assert_eq!(db.levels().1, 0);
    holds(&db, &model, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The last byte but a quarter of a live segment's file flipped, in its
/// values, while no store has it open.
fn damage(d: &Path, name: &str) {
    use std::os::unix::fs::FileExt;
    let at = d.join(name);
    let bytes = std::fs::read(&at).unwrap();
    let off = bytes.len() / 4 * 3;
    let f = std::fs::OpenOptions::new().write(true).open(at).unwrap();
    f.write_all_at(&[bytes[off] ^ 1], off as u64).unwrap();
}

/// A store with no partitions yet, one of whose pieces is damaged, tells
/// its refusal at a seal's landing and to a flush, and not at the plans
/// the scans make: told at each, it refused every commit that followed a
/// scan.
#[test]
fn a_store_of_no_partitions_over_a_damaged_piece_goes_on_committing() {
    let d = scratch("unpartitioned");
    let mut model = Model::new();
    let laying = || Options {
        l0_trigger: 100,
        ..opts()
    };
    let mut db = Db::create(&d, laying()).unwrap();
    for round in 0..2 {
        write(&mut db, &mut model, 0..600, round);
        landed(&mut db);
    }
    assert_eq!(db.levels(), (0, 2), "premise: two pieces");
    let bad = live(&db).pop().unwrap();
    drop(db);
    damage(&d, &bad);
    let mut db = Db::open(&d, opts()).unwrap();
    let scan_and_plan = |db: &mut Db| {
        db.scan(b"", 1, |_, _| ()).unwrap();
        db.with_maint(|m| {
            m.idle_plan();
            while !m.compacting.is_empty() {
                m.join_merge(0)?;
            }
            Ok(())
        })
    };
    // The merge that meets the damage, and its answer.
    let e = scan_and_plan(&mut db).expect_err("the merge's failure");
    assert!(e.to_string().contains(&bad), "{e}");
    let ids = next_id(&db);
    for i in 0..20 {
        scan_and_plan(&mut db).unwrap();
        db.append(&key(9000 + i), b"after");
        db.commit().unwrap_or_else(|e| panic!("commit {i}: {e}"));
        model.insert(key(9000 + i), vec![b"after".to_vec()]);
    }
    assert_eq!(next_id(&db), ids, "no merge planned over it");
    // At a landing the refusal is told, once.
    db.seal().unwrap();
    let mut told = 0;
    crate::bytes::wait_for("the landing's answer", || {
        if let Err(e) = db.commit() {
            assert!(e.to_string().contains(&bad), "{e}");
            told += 1;
        }
        told > 0
    });
    for _ in 0..5 {
        db.commit().unwrap();
    }
    let e = db.flush().expect_err("the damage answered");
    assert!(e.to_string().contains(&bad), "{e}");
    assert_eq!(strays(&db), Vec::<String>::new());
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A flush that leaves the merges to the background answers a range it
/// can schedule none for, since an input of it is refused.
#[test]
fn a_flush_that_schedules_its_merges_answers_a_refused_input() {
    let d = scratch("scheduled");
    let mut model = Model::new();
    let o = || Options {
        partition_on_flush: false,
        flush_schedules: true,
        ..opts()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    let last = live(&db).pop().unwrap();
    drop(db);
    damage(&d, &last);
    let mut db = Db::open(&d, o()).unwrap();
    // One piece over the last range alone: nothing else is due.
    write(&mut db, &mut model, 1990..2000, 1);
    db.flush().expect("the merge scheduled");
    let e = db.settle().expect_err("the merge that met the damage");
    assert!(e.to_string().contains(&last), "{e}");
    db.commit().expect("answered");
    let e = db.flush().expect_err("the refusal");
    assert!(e.to_string().contains(&last), "{e}");
    assert!(!db.in_flight().1, "no merge started");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A form a commit's upkeep cannot build, over a damaged block, is no
/// commit's failure: every commit is taken, on the upkeep's thread and on
/// the writer's own, the block is read for a form once, and the scan that
/// walks it answers the damage.
#[test]
fn a_form_over_a_damaged_block_fails_the_scan_that_walks_it_and_no_commit() {
    for upkeep in [Upkeep::Inline, Upkeep::Background(1)] {
        let d = scratch(&format!("form-{upkeep:?}").replace(['(', ')'], "-"));
        let mut model = Model::new();
        let o = || Options {
            l0_trigger: 100,
            upkeep,
            ..opts()
        };
        let mut db = Db::create(&d, o()).unwrap();
        write(&mut db, &mut model, 0..2000, 0);
        db.flush().unwrap();
        let last = live(&db).pop().unwrap();
        drop(db);
        damage(&d, &last);
        let mut db = Db::open(&d, o()).unwrap();
        let h = db.reader().unwrap();
        let first = |r: &Reader| {
            let mut got = Model::new();
            r.scan(b"", 500, |k, v| {
                got.entry(k.to_vec()).or_default().push(v.to_vec())
            })
            .unwrap();
            got
        };
        let sh = db.shared.clone();
        let unmade = || sh.forms_not_made.load(AtomicOrdering::Relaxed);
        for i in 0..60u32 {
            for k in (i..2000).step_by(97) {
                db.append(&key(k), format!("late-{i}").as_bytes());
                model
                    .get_mut(&key(k))
                    .unwrap()
                    .push(format!("late-{i}").into_bytes());
            }
            db.commit()
                .unwrap_or_else(|e| panic!("{upkeep:?}, commit {i}: {e}"));
            let want: Model = model
                .iter()
                .take(500)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            assert!(first(&h) == want, "{upkeep:?}: a handle's scan, {i}");
            assert!(first(&db) == want, "{upkeep:?}: the writer's scan, {i}");
        }
        db.settle().unwrap();
        db.commit().unwrap();
        let n = unmade();
        assert!(n > 0, "premise, {upkeep:?}: a form over the damage");
        assert!(n <= 4, "{upkeep:?}: {n} builds over one damaged block");
        for r in [&h, &*db] {
            let e = r
                .scan(b"", usize::MAX, |_, _| ())
                .expect_err("the scan that walks it");
            assert!(e.to_string().contains("checksum"), "{e}");
        }
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A form of a damaged block's updates alone, which a scan makes without a
/// look at the block's records, is read into a copy once and never again
/// after that read met the damage: the form stands, and every pass after
/// fills past it.
#[test]
fn a_form_read_past_its_line_over_a_damaged_block_is_converted_once() {
    const WALK: usize = 12;
    assert!((8..CACHE_DENSE).contains(&WALK));
    let d = scratch("form-light");
    let o = || Options {
        forms_convert_from: 8,
        forms_convert_reads: 1,
        l0_trigger: 100,
        upkeep: Upkeep::Inline,
        ..opts()
    };
    let mut db = Db::create(&d, o()).unwrap();
    let mut model = Model::new();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    let last = live(&db).pop().unwrap();
    drop(db);
    damage(&d, &last);
    let db = Db::open(&d, o()).unwrap();
    // The block of the damaged records, and some of its keys to one side of
    // them, more than a form's reads convert it from and fewer than make it
    // dense.
    let from = {
        let _op = db.op();
        let parts = db.segs();
        parts.iter().rfind(|s| s.level > 0).unwrap().lo.clone()
    };
    let keys: Vec<Vec<u8>> = model.into_keys().filter(|k| *k >= from).collect();
    let bad = |k: &Vec<u8>| db.read_all(k, |_| ()).is_err();
    let first = keys
        .iter()
        .position(bad)
        .expect("premise: a damaged record");
    let start = first - first % CACHE_BLOCK;
    let block = &keys[start..keys.len().min(start + CACHE_BLOCK)];
    let good = |r: &&[Vec<u8>]| !r.iter().any(bad);
    let run = block
        .windows(WALK)
        .find(good)
        .expect("premise: a sound run");
    drop(db);
    let mut db = Db::open(&d, o()).unwrap();
    let h = db.reader().unwrap();
    for k in run {
        db.put(k, b"now");
    }
    db.commit().unwrap();
    let walk = |r: &Reader| {
        let got = r.scan(&run[0], WALK, |_, v| assert_eq!(v, b"now"));
        assert_eq!(got.unwrap(), WALK);
    };
    let mut tried = Vec::new();
    for i in 0..10u32 {
        walk(&h);
        walk(&db);
        db.append(&key(i), b"late");
        db.commit().unwrap();
        tried.push(db.shared.forms_not_made.load(AtomicOrdering::Relaxed));
    }
    assert!(tried[9] > 0, "premise: a pass met the damage: {tried:?}");
    assert_eq!(tried[9], 1, "read again at a pass: {tried:?}");
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The settle that would make a copy of such a form, dense by the writes it
/// files, leaves the form as it was where the block's records do not read:
/// a scan of another block answers, and the form's own keys as well.
#[test]
fn a_settle_over_a_damaged_block_leaves_the_form_it_would_copy() {
    const WALK: usize = 12;
    const { assert!(WALK < CACHE_DENSE && WALK + 4 >= CACHE_DENSE) };
    let d = scratch("form-settle");
    let o = || Options {
        l0_trigger: 100,
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        ..opts()
    };
    let mut db = Db::create(&d, o()).unwrap();
    let mut model = Model::new();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    let last = live(&db).pop().unwrap();
    drop(db);
    damage(&d, &last);
    let db = Db::open(&d, o()).unwrap();
    let from = {
        let _op = db.op();
        let parts = db.segs();
        parts.iter().rfind(|s| s.level > 0).unwrap().lo.clone()
    };
    let keys: Vec<Vec<u8>> = model.into_keys().collect();
    let part = &keys[keys.partition_point(|k| *k < from)..];
    let bad = |k: &Vec<u8>| db.read_all(k, |_| ()).is_err();
    let first = part
        .iter()
        .position(bad)
        .expect("premise: a damaged record");
    let start = first - first % CACHE_BLOCK;
    assert!(
        from > keys[0] || start > 0,
        "premise: the first key is in another block"
    );
    let block = &part[start..part.len().min(start + CACHE_BLOCK)];
    let run = block
        .windows(WALK)
        .find(|r| !r.iter().any(bad))
        .expect("premise: a sound run");
    drop(db);
    let mut db = Db::open(&d, o()).unwrap();
    for k in run {
        db.put(k, b"now");
    }
    db.commit().unwrap();
    let not_made = |db: &Db| db.shared.forms_not_made.load(AtomicOrdering::Relaxed);
    for round in 0..3 {
        let walk = |db: &Db| {
            db.scan(&run[0], WALK, |_, v| assert!(v == b"now" || v == b"new"))
                .unwrap()
        };
        assert_eq!(walk(&db), WALK, "round {round}");
        for k in &run[..4] {
            db.put(k, b"new");
        }
        assert_eq!(db.scan(b"", 1, |_, _| ()).unwrap(), 1, "round {round}");
        assert_eq!(walk(&db), WALK, "round {round}: the form's own keys");
        assert_eq!(not_made(&db), 1, "round {round}: met once and passed by");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// And over a damaged block of a piece, whose partition is sound: the
/// forms are not called whole over the block that has none, which would
/// have a handle read it as one no piece writes to.
#[test]
fn a_block_whose_piece_is_damaged_is_never_read_as_clean() {
    for upkeep in [Upkeep::Inline, Upkeep::Background(1)] {
        let d = scratch(&format!("piece-{upkeep:?}").replace(['(', ')'], "-"));
        let mut model = Model::new();
        let o = || Options {
            l0_trigger: 100,
            upkeep,
            ..opts()
        };
        let mut db = Db::create(&d, o()).unwrap();
        write(&mut db, &mut model, 0..2000, 0);
        db.flush().unwrap();
        let parts = live(&db);
        write(&mut db, &mut model, 1700..2000, 1);
        landed(&mut db);
        let piece = live(&db)
            .into_iter()
            .rfind(|n| !parts.contains(n))
            .expect("premise: a piece");
        drop(db);
        damage(&d, &piece);
        let mut db = Db::open(&d, o()).unwrap();
        let h = db.reader().unwrap();
        for i in 0..40u32 {
            for r in [&h, &*db] {
                r.scan(b"", 200, |_, _| ()).unwrap();
            }
            db.append(&key(i), b"late");
            db.commit().unwrap();
            // After each fill, whatever it left the forms called.
            h.scan(b"", usize::MAX, |_, _| ())
                .expect_err("a handle's scan of the damage");
        }
        db.settle().unwrap();
        db.commit().unwrap();
        let n = db.shared.forms_not_made.load(AtomicOrdering::Relaxed);
        assert!(n > 0, "premise, {upkeep:?}: a form over the damage");
        for r in [&h, &*db] {
            let e = r
                .scan(b"", usize::MAX, |_, _| ())
                .expect_err("the scan that walks it");
            assert!(e.to_string().contains("checksum"), "{e}");
        }
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The bytes of `v`, a value no compression shrinks, in the segment
/// `name`, one of them flipped until it is given back.
struct Flipped {
    f: std::fs::File,
    at: u64,
    was: u8,
}

impl Flipped {
    fn of(d: &Path, name: &str, v: &[u8]) -> Flipped {
        let path = d.join(name);
        let bytes = std::fs::read(&path).unwrap();
        let at = bytes
            .windows(v.len())
            .position(|w| w == v)
            .expect("the value as it was written");
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        let it = Flipped {
            f,
            at: at as u64 + 8,
            was: bytes[at + 8],
        };
        it.write(it.was ^ 1);
        it
    }

    fn write(&self, b: u8) {
        use std::os::unix::fs::FileExt;
        self.f.write_all_at(&[b], self.at).unwrap();
    }
}

/// A store of two thousand keys in partitions, and the rank its first
/// partition's third block begins at: with `ahead` a builder ahead for it,
/// of any size, and the upkeep on the writer, and otherwise no builder and
/// the upkeep on its thread, whose fill makes a form of four keys dense.
fn blocks_of_a_partition(d: &Path, model: &mut Model, ahead: bool) -> (Db, u32) {
    let mut db = Db::create(d, blocks_opts(ahead)).unwrap();
    write(&mut db, model, 0..2000, 0);
    db.flush().unwrap();
    let lo = 2 * CACHE_BLOCK as u32;
    let _op = db.op();
    let keys = db.segs()[0].blob.keys();
    assert!(keys > 3 * CACHE_BLOCK, "premise: {keys} keys");
    assert_eq!(db.segs()[0].raw().key_at(lo as usize), Some(&key(lo)[..]));
    drop(_op);
    (db, lo)
}

/// The settings `blocks_of_a_partition` makes its store under.
fn blocks_opts(ahead: bool) -> Options {
    Options {
        l0_trigger: 100,
        upkeep: if ahead {
            Upkeep::Inline
        } else {
            Upkeep::Background(1)
        },
        scan_cache_ahead: ahead,
        scan_cache_ahead_min_blocks: 0,
        ahead_in_core_scans_div: 0,
        // A value a block, so that one is damaged alone.
        segment: SegmentOptions {
            block_size: 1024,
            ..SegmentOptions::default()
        },
        ..opts()
    }
}

/// The rows `r` gives of the `n` keys from `from`, against the model's.
fn scans_as(r: &Reader, model: &Model, from: u32, n: usize, what: &str) {
    let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    r.scan(&key(from), n, |k, v| got.push((k.to_vec(), v.to_vec())))
        .unwrap_or_else(|e| panic!("{what}: {e}"));
    let want: Vec<(Vec<u8>, Vec<u8>)> = model
        .range(key(from)..)
        .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
        .take(got.len())
        .collect();
    assert!(got.len() >= n && got == want, "{what}: {} rows", got.len());
}

/// A sparse form over a damaged value it never read, grown dense: the copy
/// that would replace it reads the value, and cannot be made. The forms are
/// not called whole over the block, and its rows ahead of the damage read.
#[test]
fn a_form_that_cannot_be_made_dense_leaves_no_block_called_clean() {
    let d = scratch("dense");
    let mut model = Model::new();
    let (mut db, lo) = blocks_of_a_partition(&d, &mut model, false);
    let bad = lo + CACHE_BLOCK as u32 - 1;
    let _flipped = Flipped::of(&d, &live(&db)[0], &value(bad, 0));
    let h = db.reader().unwrap();
    // Every write here replaces, so that none reads what it is over.
    let mut put = |db: &mut Db, keys: &[u32]| {
        for &k in keys {
            db.put(&key(k), b"later");
            model.insert(key(k), vec![b"later".to_vec()]);
        }
        db.commit().unwrap();
        model.clone()
    };
    let m = put(&mut db, &[lo, lo + 1]);
    scans_as(&db, &m, lo, 4, "the writer, a sparse form");
    let m = put(&mut db, &[lo + 2]);
    let unmade = |db: &Db| db.shared.forms_not_made.load(AtomicOrdering::Relaxed);
    assert_eq!(unmade(&db), 0, "premise: no read of the damage");
    scans_as(&h, &m, lo, 4, "a handle, a sparse form");
    scans_as(&db, &m, lo, 4, "the writer again");
    // Past four keys, and a key in a block with no form, for which the
    // fill walks the tables and meets the other.
    put(&mut db, &[0, lo + 3, lo + 4, lo + 5, lo + 6]);
    // The whole pass waited for, and not the forms' position: a pass lent
    // to publishes that ahead of its fill, and what the fill says of the
    // table after it (`Reader::fill_forms`).
    db.hold_for_upkeep();
    assert!(unmade(&db) > 0, "premise: a dense form over the damage");
    // The claim itself: the block carries a mark that has a reader build
    // its own (`publish_marker`), so no scan here tells it from a true one.
    let _op = db.op();
    assert_eq!(
        db.state().forms_at.load(AtomicOrdering::Acquire),
        db.mem().committed_log(),
        "premise: the forms at the last commit"
    );
    assert!(
        !db.state().forms_complete.load(AtomicOrdering::Acquire),
        "the forms are called whole over a block that has none"
    );
    drop(_op);
    // The rows ahead of the damage read, with every write.
    scans_as(&h, &model, lo, 16, "a handle, no form");
    scans_as(&db, &model, lo, 16, "the writer, no form");
    scans_as(&h, &model, 0, 16, "a block beside");
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A form of the builder ahead's, installed with a write since that cannot
/// be spliced into it, the value under the write unreadable at that moment:
/// it is not kept without the write.
#[test]
fn a_form_built_ahead_that_a_write_cannot_be_spliced_into_is_not_kept() {
    let d = scratch("splice");
    let mut model = Model::new();
    let (mut db, lo) = blocks_of_a_partition(&d, &mut model, true);
    db.put(&key(lo), b"later");
    model.insert(key(lo), vec![b"later".to_vec()]);
    db.commit().unwrap();
    {
        let _op = db.op();
        db.start_ahead();
        let fs = db.fs();
        let ahead = fs.ahead.borrow();
        let a = ahead.as_ref().expect("premise: a builder ahead");
        crate::bytes::wait_for("the builder's form", || {
            a.posted.load(AtomicOrdering::Acquire)
        });
    }
    let bad = lo + CACHE_BLOCK as u32 / 2;
    let flipped = Flipped::of(&d, &live(&db)[0], &value(bad, 0));
    let count = |db: &Db| {
        (
            db.shared.forms_events[3].load(AtomicOrdering::Relaxed),
            db.shared.forms_not_made.load(AtomicOrdering::Relaxed),
        )
    };
    assert_eq!(count(&db), (0, 0), "premise: nothing installed");
    db.append(&key(bad), b"since");
    model.get_mut(&key(bad)).unwrap().push(b"since".to_vec());
    db.commit().unwrap();
    // Installed by the commit or by the scan.
    let _ = db.scan(&key(lo), 1, |_, _| ());
    let (installed, unmade) = count(&db);
    assert!(
        installed == 1 && unmade > 0,
        "premise: {installed} installed, {unmade} not made"
    );
    flipped.write(flipped.was);
    let h = db.reader().unwrap();
    scans_as(&db, &model, lo, CACHE_BLOCK, "the writer");
    scans_as(&h, &model, lo, CACHE_BLOCK, "a handle");
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What the builder ahead made of a partition, met by an install that cannot
/// read that partition: it goes, counted, and the rest is installed. The
/// scan that installs answers for what it reads, the builder is done, and
/// the commit after calls the tables complete.
#[test]
fn a_part_of_the_builder_aheads_that_cannot_be_installed_strands_no_other() {
    use reader_forms::{InstallStep, INSTALL_FAILS};
    for step in [InstallStep::Table, InstallStep::Bounds] {
        let d = scratch("strands");
        let mut model = Model::new();
        let (mut db, lo) = blocks_of_a_partition(&d, &mut model, true);
        let far = 1_990;
        write(&mut db, &mut model, [lo, far].into_iter(), 1);
        {
            let _op = db.op();
            let part = |k: u32| db.segs().iter().position(|s| s.may_hold(&key(k)));
            assert!(part(lo) != part(far), "premise: two partitions");
            db.start_ahead();
            db.join_ahead();
        }
        let count = |db: &Db| {
            (
                db.shared.forms_events[3].load(AtomicOrdering::Relaxed),
                db.shared.forms_not_made.load(AtomicOrdering::Relaxed),
            )
        };
        assert_eq!(count(&db), (0, 0), "premise: nothing installed");
        INSTALL_FAILS.set(Some(step));
        let scanned = db.scan(&key(far), 1, |_, _| ());
        assert_eq!(INSTALL_FAILS.get(), None, "premise: an install failed");
        write(&mut db, &mut model, std::iter::once(lo), 2);
        {
            let _op = db.op();
            let ahead = db.fs().ahead.borrow();
            let a = ahead.as_ref().expect("premise: the state's builder");
            assert!(a.done.get(), "{step:?}: the builder is done");
        }
        let (installed, unmade) = count(&db);
        assert!(installed > 0 && unmade == 1, "{installed} {unmade}");
        assert!(scanned.is_ok(), "{step:?}: {scanned:?}");
        assert!(db.fs().tables_complete.get(), "{step:?}: complete");
        scans_as(&db, &model, 0, 2_000, "the writer");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The key the block after a form's begins at does not read: the builder
/// ahead, which cannot tell where the block ends, makes no form of it, and a
/// write since in the block after is spliced into none. A scan over the edge
/// answers the damage and never that write in the place of the keys before
/// it.
#[test]
fn a_block_whose_end_does_not_read_is_no_form_of_the_builder_aheads() {
    use std::os::unix::fs::FileExt;
    for (over, damaged) in [(1, false), (1, true), (40, false), (40, true)] {
        let d = scratch("edge");
        let mut model = Model::new();
        let (mut db, lo) = blocks_of_a_partition(&d, &mut model, true);
        for k in lo..lo + over {
            db.put(&key(k), b"later");
            model.insert(key(k), vec![b"later".to_vec()]);
        }
        db.commit().unwrap();
        let edge = lo + CACHE_BLOCK as u32;
        if damaged {
            let path = d.join(&live(&db)[0]);
            let (bytes, k) = (std::fs::read(&path).unwrap(), key(edge));
            let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            // The length of the key, three bytes before it.
            for at in (0..bytes.len() - k.len()).filter(|&at| bytes[at..].starts_with(&k)) {
                f.write_all_at(&[0xff], at as u64 - 3).unwrap();
            }
        }
        {
            let _op = db.op();
            let seg = &db.segs()[0];
            assert!(
                edge as usize + 5 < seg.blob.keys(),
                "premise: one partition"
            );
            assert_eq!(seg.raw().key_at(edge as usize).is_none(), damaged);
            db.start_ahead();
            db.join_ahead();
        }
        db.put(&key(edge + 5), b"since");
        model.insert(key(edge + 5), vec![b"since".to_vec()]);
        db.commit().unwrap();
        let h = db.reader().unwrap();
        for (r, what) in [(&*db, "the writer"), (&h, "a handle")] {
            let what = format!("{what}, {over} written, damaged {damaged}");
            let mut got = Vec::new();
            let answered = r.scan(&key(edge - 4), 8, |k, _| got.push(k.to_vec()));
            let n = if damaged { 4 } else { 8 };
            let want: Vec<_> = (edge - 4..).take(n).map(key).collect();
            assert_eq!(answered.is_err(), damaged, "{what}: {answered:?}");
            assert!(got == want, "{what}: {got:?}");
        }
        let made = db.shared.forms_events[3].load(AtomicOrdering::Relaxed);
        assert_eq!(made, u64::from(!damaged), "installed");
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A block the builder ahead cannot build, a value it copies damaged, and a
/// partition whose bounds it cannot read, over a piece and over unsealed
/// keys: counted, and what comes after is built.
#[test]
fn what_the_builder_ahead_cannot_build_ends_no_other() {
    use std::os::unix::fs::FileExt;
    #[derive(Debug, PartialEq)]
    enum Bad {
        Value,
        PieceBounds,
        UnsealedBounds,
    }
    for bad in [Bad::Value, Bad::PieceBounds, Bad::UnsealedBounds] {
        let d = scratch("ends-no-other");
        let mut model = Model::new();
        let (lo, far) = (2 * CACHE_BLOCK as u32, 1_990);
        let o = Options {
            bounds_by_heads: false,
            ..blocks_opts(true)
        };
        let mut db = Db::create(&d, o).unwrap();
        if bad != Bad::Value {
            // A key of another length: a head is no whole key, and a
            // boundary's record is read.
            db.put(b"key-000000-longer", b"v");
        }
        write(&mut db, &mut model, 0..2000, 0);
        db.flush().unwrap();
        let next = lo + CACHE_BLOCK as u32 + 5;
        for k in (lo..lo + 40).chain([next, far]) {
            db.put(&key(k), b"later");
        }
        db.commit().unwrap();
        if bad == Bad::PieceBounds {
            landed(&mut db);
        }
        let part = {
            let _op = db.op();
            let part = |k: u32| db.segs().iter().position(|s| s.may_hold(&key(k)));
            assert_eq!((part(lo), part(next)), (Some(0), Some(0)), "premise");
            assert_ne!(part(far), Some(0), "premise: two partitions");
            let piece = db.segs().iter().any(|s| s.level == 0);
            assert_eq!(piece, bad == Bad::PieceBounds, "premise: a piece");
            assert_eq!(db.mem().is_empty(), piece, "premise: unsealed keys");
            db.segs()[0].name.clone()
        };
        let path = d.join(&part);
        if bad == Bad::Value {
            Flipped::of(&d, &part, &value(lo + CACHE_BLOCK as u32 - 1, 0));
        } else {
            // The length of the key a block begins at, three bytes before
            // it.
            let (bytes, k) = (std::fs::read(&path).unwrap(), key(lo - 1));
            let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            for at in (0..bytes.len() - k.len()).filter(|&at| bytes[at..].starts_with(&k)) {
                f.write_all_at(&[0xff], at as u64 - 3).unwrap();
            }
            let _op = db.op();
            assert_eq!(db.segs()[0].raw().key_at(lo as usize), None, "premise");
        }
        {
            let _op = db.op();
            db.start_ahead();
            db.join_ahead();
        }
        let count = (
            db.shared.forms_events[9].load(AtomicOrdering::Relaxed),
            db.shared.forms_not_made.load(AtomicOrdering::Relaxed),
        );
        let built = 1 + u64::from(bad == Bad::Value);
        assert_eq!(count, (built, 1), "{bad:?}: built, not made");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Two pieces over one partition, their merge held before its landing,
/// and an output taken from its name: what the landing opens is not
/// there.
fn a_landing_that_fails(db: &mut Db, model: &mut Model, start: impl FnOnce(&mut Db, &mut Model)) {
    db.hold_merge_landing(true);
    start(db, model);
    assert!(db.in_flight().1, "premise: a merge");
    crate::bytes::wait_for("the merge at its landing", || db.merge_waits_at_landing());
    let outputs: Vec<String> = strays(db)
        .into_iter()
        .filter(|n| n.starts_with("par-"))
        .collect();
    assert!(outputs.len() >= 2, "premise: outputs: {outputs:?}");
    vault::remove_file(db.dir.join(outputs.last().unwrap())).unwrap();
    db.hold_merge_landing(false);
}

/// A merge that fails for what may pass gives back what it wrote, and is
/// planned again after a while, twice as long at each failure, and not at
/// every scan of a store nothing writes; a flush waits for no such while.
#[test]
fn a_merge_that_failed_is_planned_again_after_a_while_and_by_a_flush_at_once() {
    planned_again_after_a_while("files", true, opts());
}

/// And so for the merge that makes the first partitions.
#[test]
fn a_first_partitioning_that_failed_is_planned_again_after_a_while() {
    planned_again_after_a_while("files", false, opts());
}

/// And in a store kept in one file, whose table gives the room back.
#[test]
fn a_merge_that_failed_in_one_file_is_planned_again_after_a_while() {
    let o = Options {
        one_file: true,
        ..opts()
    };
    planned_again_after_a_while("one", true, o);
}

/// And under a cipher.
#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_merge_that_failed_under_a_cipher_is_planned_again_after_a_while() {
    let o = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(12)),
        ..opts()
    };
    planned_again_after_a_while("cipher", true, o);
}

fn planned_again_after_a_while(name: &str, partitioned: bool, o: Options) {
    let d = scratch(&format!("passing-{name}-{partitioned}"));
    let mut model = Model::new();
    let mut db = Db::create(&d, o).unwrap();
    if partitioned {
        write(&mut db, &mut model, 0..1000, 0);
        db.flush().unwrap();
    }
    let parts = db.levels().0;
    let step = if partitioned { 10 } else { 1 };
    a_landing_that_fails(&mut db, &mut model, |db, model| {
        for round in 1..3 {
            write(db, model, (0..1000).step_by(step), round);
            landed(db);
        }
    });
    let e = db.settle().expect_err("the landing's failure answered");
    assert_ne!(e.kind(), crate::ErrorKind::Kept, "{e}");
    assert_eq!(strays(&db), Vec::<String>::new(), "after {e}");
    assert_eq!(db.levels(), (parts, 2 * parts.max(1)));
    let scan_and_plan = |db: &mut Db| {
        let mut n = 0;
        db.scan(b"", 10, |_, _| n += 1).unwrap();
        assert!(n > 0);
        db.with_maint(|m| {
            m.idle_plan();
            Ok(())
        })
        .unwrap();
    };
    let spans = |db: &mut Db| {
        db.with_maint(|m| Ok(m.failing.iter().map(|f| f.span).collect::<Vec<_>>()))
            .unwrap()
    };
    assert_eq!(spans(&mut db), [MERGE_RETRY_FIRST]);
    // What the clock would pass, held off: the plans meet it at once.
    let wait = |db: &mut Db, on: bool| {
        db.with_maint(|m| {
            for f in &mut m.failing {
                let now = std::time::Instant::now();
                f.until = if on { now + MERGE_RETRY_MOST } else { now };
            }
            Ok(())
        })
        .unwrap()
    };
    wait(&mut db, true);
    let ids = next_id(&db);
    for _ in 0..20 {
        scan_and_plan(&mut db);
        assert!(!db.in_flight().1, "planned again at a scan");
    }
    assert_eq!(next_id(&db), ids);
    // Its while passed, the next plan makes it, and it fails again.
    a_landing_that_fails(&mut db, &mut model, |db, _| {
        wait(db, false);
        scan_and_plan(db);
    });
    let e = db.settle().expect_err("the second failure");
    assert_eq!(strays(&db), Vec::<String>::new(), "after {e}");
    assert_eq!(spans(&mut db), [MERGE_RETRY_FIRST * 2], "one, and doubled");
    wait(&mut db, true);
    db.commit().unwrap();
    db.flush().expect("a flush is asked for the merge");
    assert_eq!(db.levels().1, 0);
    assert_eq!(strays(&db), Vec::<String>::new());
    assert!(
        db.with_maint(|m| Ok(m.failing_inputs().is_empty() && m.failing.is_empty()))
            .unwrap(),
        "a failed merge whose inputs are gone is dropped"
    );
    holds(&db, &model, "merged");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store dropped with a merge in flight that fails gives back what the
/// merge wrote.
#[test]
fn a_merge_that_fails_as_the_store_closes_leaves_nothing() {
    let d = scratch("close");
    let mut model = Model::new();
    let mut db = Db::create(&d, opts()).unwrap();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    let last = live(&db).pop().unwrap();
    db.hold_merge_start(true);
    for round in 1..3 {
        write(&mut db, &mut model, (0..2000).step_by(10), round);
        landed(&mut db);
    }
    assert!(db.in_flight().1, "premise: a merge");
    let names = live(&db);
    let ids = next_id(&db);
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(d.join(&last))
            .unwrap();
        let at = f.metadata().unwrap().len() / 4 * 3;
        let mut b = [0u8];
        f.read_exact_at(&mut b, at).unwrap();
        f.write_all_at(&[b[0] ^ 1], at).unwrap();
    }
    let shared = db.shared.clone();
    drop(db);
    assert!(
        shared.next_seg.load(AtomicOrdering::Acquire) >= ids + 2,
        "premise: the merge finished outputs"
    );
    let left: Vec<String> = std::fs::read_dir(&d)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with("compact-") || (n.ends_with(".sup") && !names.contains(n)))
        .collect();
    assert_eq!(left, Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&d);
}

/// A piece cut before a merge split its range is over every part of it: a
/// refused input in one part keeps the merge from the others the piece is
/// over, whose values the piece is newer than, and from no range beside.
#[test]
fn a_wide_piece_over_a_refused_input_keeps_its_ranges_and_no_other() {
    let d = scratch("wide");
    let mut model = Model::new();
    let mut db = Db::create(&d, opts()).unwrap();
    write(&mut db, &mut model, (0..20_000).step_by(20), 0);
    db.flush().unwrap();
    let parts = db.levels().0;
    assert!(parts >= 3, "premise: {parts} partitions");
    // Keys of the first range alone, enough that its merge splits it, and
    // a piece over it that lands while the merge runs.
    db.hold_merge_start(true);
    let hi = pieces_a_range(&db)[0].0 .1.clone().unwrap();
    let first: Vec<u32> = (0..20_000).filter(|k| key(*k) < hi).collect();
    for round in 1..3 {
        write(
            &mut db,
            &mut model,
            first.iter().copied().skip(1).step_by(2),
            round,
        );
        landed(&mut db);
    }
    assert!(db.in_flight().1, "premise: the first range's merge");
    write(&mut db, &mut model, first.iter().copied().step_by(50), 3);
    landed(&mut db);
    db.hold_merge_start(false);
    db.settle().unwrap();
    let ranges = pieces_a_range(&db);
    let split = ranges.iter().filter(|(_, n)| *n == 1).count();
    assert!(
        split >= 2 && db.levels().1 == 1 && ranges.len() == parts - 1 + split,
        "premise: one piece over the {split} parts of the first range: {ranges:?}"
    );
    {
        let _op = db.op();
        segment_walks::found_right(db.state());
    }
    // The first part refused, as a damaged input is.
    let refused = live(&db)[0].clone();
    db.with_maint(|m| {
        m.refused.push((refused.clone(), "a test's refusal".into()));
        Ok(())
    })
    .unwrap();
    let beside: Vec<u32> = (0..20_000).step_by(100).filter(|k| key(*k) >= hi).collect();
    for round in 4..8 {
        write(&mut db, &mut model, beside.iter().copied(), round);
        landed(&mut db);
        let _ = db.settle();
        let _ = db.commit();
    }
    let over: Vec<usize> = pieces_a_range(&db).iter().map(|(_, n)| *n).collect();
    assert!(over[..split].iter().all(|n| *n == 1), "{over:?}");
    assert!(
        over[split..].iter().all(|n| *n < opts().l0_trigger),
        "the ranges beside merged: {over:?}"
    );
    let e = db.flush().expect_err("the refusal answered").to_string();
    assert!(e.contains("a test's refusal"), "{e}");
    let over: Vec<usize> = pieces_a_range(&db).iter().map(|(_, n)| *n).collect();
    assert!(
        over[..split].iter().all(|n| *n == 1) && over[split..].iter().all(|n| *n == 0),
        "the flush drained the ranges beside: {over:?}"
    );
    holds(&db, &model, "live");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A form file whose build at a merge's finish ends once its output is
/// retired, or its merge has failed, is removed as the segment work takes
/// the build in, since the output's removal found no file yet; one of a
/// live segment stays, and one of an output its merge has not handed over.
#[test]
fn a_form_file_built_for_an_output_that_is_gone_is_removed() {
    let d = scratch("forms");
    let mut db = Db::create(&d, opts()).unwrap();
    // Values in the records, which a form file is made of.
    let write = |db: &mut Db, keys: &mut dyn Iterator<Item = u32>, round: u8| {
        for k in keys {
            db.append(&key(k), &[round; 100]);
        }
        db.commit().unwrap();
    };
    write(&mut db, &mut (0..6000), 0);
    db.flush().unwrap();
    let retired = live(&db)[0].clone();
    let mut plan = zfile::BuildPlan::new(0, false);
    plan.coding = zpages::ZCODING_BLOCK;
    plan.hold = Some(db.shared.zbuild_hold.clone());
    let finish = ZFinish {
        dir: db.dir.clone(),
        plan,
        shared: db.shared.clone(),
        slots: 4,
        trace: false,
        epoch: std::time::Instant::now(),
    };
    let form = |name: &str| zfile::zpg_name_for(name).unwrap();
    let forms = |db: &Db| -> Vec<String> {
        let mut names = vault::names(&db.dir).unwrap();
        names.retain(|n| n.starts_with("zpg-"));
        names.sort();
        names
    };
    let built = |db: &Db| {
        crate::bytes::wait_for("the finish builds end", || {
            db.shared.z_finish_live.load(AtomicOrdering::Acquire) == 0
        })
    };
    let take_in = |db: &mut Db| {
        db.with_maint(|m| {
            m.z_take_finish_codings();
            Ok(())
        })
        .unwrap()
    };
    // A live segment's stays.
    finish.build(&retired);
    built(&db);
    take_in(&mut db);
    assert_eq!(forms(&db), [form(&retired)]);
    vault::remove_file(db.dir.join(form(&retired))).unwrap();
    // The build of the same output held at its rename, its file not named
    // yet, while a merge retires the output.
    db.shared
        .zbuild_hold
        .fetch_or(ZHOLD_RENAME, AtomicOrdering::AcqRel);
    finish.build(&retired);
    db.hold_merge_landing(true);
    for round in 1..3 {
        write(&mut db, &mut (0..6000).step_by(10), round);
        landed(&mut db);
    }
    crate::bytes::wait_for("the merge at its landing", || db.merge_waits_at_landing());
    let names = live(&db);
    let output = strays(&db)
        .into_iter()
        .find(|n| n.starts_with("par-") && !names.contains(n))
        .expect("premise: an output");
    // An output a merge has yet to hand over keeps its file: the build
    // of it ends ahead of the landing, held here at its hold.
    db.shared
        .z_finish_coded
        .lock()
        .unwrap()
        .push((form(&output), Some(false), None));
    vault::create(db.dir.join(form(&output))).unwrap();
    take_in(&mut db);
    assert_eq!(forms(&db).len(), 2, "{:?}", forms(&db));
    vault::remove_file(db.dir.join(form(&output))).unwrap();
    db.hold_merge_landing(false);
    // Not a settle, which waits for the build.
    db.with_maint(|m| m.join_compact()).unwrap();
    assert!(!live(&db).contains(&retired), "premise: retired");
    assert!(live(&db).contains(&output), "premise: landed");
    db.shared
        .zbuild_hold
        .fetch_and(!ZHOLD_RENAME, AtomicOrdering::AcqRel);
    built(&db);
    assert_eq!(forms(&db), [form(&retired)], "premise: named after");
    take_in(&mut db);
    assert_eq!(forms(&db), Vec::<String>::new());
    drop(finish);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The record of the form files' codings, cut once it outgrows the live
/// partitions, keeps what it holds of an output its merge has not handed
/// over: the file is that partition's as the merge lands, and with no
/// coding on record it would be attached whatever the pick. A name nothing
/// has goes.
#[test]
fn a_form_file_of_a_merge_in_flight_stays_on_record() {
    let d = scratch("on-record");
    let mut db = Db::create(&d, opts()).unwrap();
    let mut model = Model::new();
    write(&mut db, &mut model, 0..3000, 0);
    db.flush().unwrap();
    db.hold_merge_landing(true);
    for round in 1..3 {
        write(&mut db, &mut model, (0..3000).step_by(10), round);
        landed(&mut db);
    }
    crate::bytes::wait_for("the merge at its landing", || db.merge_waits_at_landing());
    let names = live(&db);
    let output = strays(&db)
        .into_iter()
        .find(|n| n.starts_with("par-") && !names.contains(n))
        .expect("premise: an output");
    let form = zfile::zpg_name_for(&output).unwrap();
    // The build at the output's finish: its file, its coding, its word on
    // the stride form and its seal.
    vault::create(db.dir.join(&form)).unwrap();
    let sh = db.shared.clone();
    sh.z_finish_coded
        .lock()
        .unwrap()
        .push((form.clone(), Some(true), Some(3)));
    sh.z_left_seals.lock().unwrap().insert(form.clone(), 7);
    let dead = |i: usize| format!("dead-{i}");
    let n = 4 * live(&db).len().max(8) + 1;
    db.with_maint(|m| {
        for i in 0..n {
            m.z_ahead_coding.insert(dead(i), false);
            m.z_finish_stride.insert(dead(i), 1);
            sh.z_left_seals.lock().unwrap().insert(dead(i), 1);
        }
        m.z_take_finish_codings();
        assert_eq!(m.z_ahead_coding.get(&form), Some(&true));
        assert_eq!(m.z_finish_stride.get(&form), Some(&3));
        let seals = sh.z_left_seals.lock().unwrap();
        assert_eq!(seals.get(&form), Some(&7));
        let kept = (m.z_ahead_coding.len(), m.z_finish_stride.len(), seals.len());
        assert_eq!(kept, (1, 1, 1), "the dead names cut");
        Ok(())
    })
    .unwrap();
    db.hold_merge_landing(false);
    db.with_maint(|m| m.join_compact()).unwrap();
    assert!(live(&db).contains(&output), "premise: landed");
    db.with_maint(|m| {
        assert_eq!(m.z_ahead_coding.get(&form), Some(&true));
        Ok(())
    })
    .unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A job the segment work finds on its way to a sleep (`second_look_due`)
/// is owed no plan once it is handled, as one its turn takes is not: a
/// flush whose merge failed left the plan it was joined for owed, no turn
/// after it made one, and the writer's next freeze waited for that plan
/// with the pieces standing over their share of the room.
#[test]
fn a_job_found_on_the_way_to_a_sleep_leaves_no_plan_owed() {
    let d = scratch("late-job");
    let mut db = Db::create(
        &d,
        Options {
            memory_budget: Some(1 << 30),
            ..opts()
        },
    )
    .unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let sh = db.shared.clone();
    let owed = || {
        let room = sh.table_pool.2.as_ref().expect("premise: a room");
        &room.plan_owed
    };
    let late = sh.idle.late_jobs.load(AtomicOrdering::Relaxed);
    let (tx, rx) = std::sync::mpsc::channel();
    let (reply, answer) = std::sync::mpsc::channel();
    tx.send(MaintJob::Ask(MaintAsk::Settle, reply)).unwrap();
    owed().store(true, AtomicOrdering::Release);
    db.with_maint(|m| {
        // The second look in a row that finds the store at rest reads the
        // jobs again.
        for _ in 0..4 {
            m.second_look_due(std::time::Instant::now(), &rx);
        }
        Ok(())
    })
    .unwrap();
    assert!(
        sh.idle.late_jobs.load(AtomicOrdering::Relaxed) > late,
        "premise: found on the way to a sleep"
    );
    answer.try_recv().expect("answered").unwrap();
    assert!(!owed().load(AtomicOrdering::Acquire));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
