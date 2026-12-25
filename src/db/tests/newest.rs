use super::count_kept::steps_of;
use super::*;
use crate::index::tests::VALUES;

fn store(name: &str, opts: Options) -> (std::path::PathBuf, Db) {
    let d = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let db = Db::create(&d, opts).unwrap();
    (d, db)
}

/// The steps along chains and the values of runs `f` passes.
fn passed<T>(f: impl FnOnce() -> T) -> (u64, T) {
    let was = VALUES.with(std::cell::Cell::get);
    let (steps, r) = steps_of(f);
    (steps + VALUES.with(std::cell::Cell::get) - was, r)
}

fn formed(zpages: ZPages) -> Options {
    Options {
        direct_ingest: false,
        zpages,
        zpages_min_bytes: 0,
        zpages_eager: true,
        ..Options::default()
    }
}

fn shared() -> Options {
    Options {
        shared_writers: true,
        sync: SyncPolicy::Explicit,
        held_frames: false,
        scan_block_cache: false,
        upkeep: Upkeep::Inline,
        ..formed(ZPages::Off)
    }
}

/// The refused writes of a condition on `key`, whose newest value is not
/// what they expect, and what each passes.
fn refusals(db: &mut Db, key: &[u8], into: &mut Vec<u64>) {
    let mut note = |(n, wrote): (u64, crate::Result<bool>)| {
        assert!(!wrote.unwrap());
        into.push(n);
    };
    note(passed(|| db.put_if(key, None, b"new")));
    note(passed(|| db.delete_if(key, Some(b"other"))));
    let mut t = db.begin();
    note(passed(|| t.put_if(key, None, b"new")));
    note(passed(|| t.delete_if(key, Some(b"other"))));
}

/// What a refused conditional write passes does not follow the values its key
/// holds, wherever they lie: the live table, a frozen one, a piece, a
/// partition read raw and one read through its form file; and a handle's,
/// of a key the shared table lacks.
#[test]
fn a_refused_write_passes_as_many_values_at_any_number_of_them() {
    let at = |n: u32| {
        let mut all = Vec::new();
        for zpages in [ZPages::Off, ZPages::Always] {
            let (d, mut db) = store(&format!("newest-{zpages:?}-{n}"), formed(zpages));
            for k in [b"a", b"b"] {
                for _ in 0..n {
                    // Of two widths, so that the run is a prefixed one.
                    db.append(k, if k == b"a" { b"fixed" } else { b"" });
                    db.append(k, b"value");
                }
            }
            db.commit().unwrap();
            refusals(&mut db, b"a", &mut all);
            db.hold_seal_landing(true);
            db.seal().unwrap();
            {
                let _op = db.op();
                assert_eq!(db.state().frozen.len(), 1, "premise: a frozen table");
            }
            refusals(&mut db, b"a", &mut all);
            db.hold_seal_landing(false);
            db.flush().unwrap();
            let shape = |db: &Db| {
                let _op = db.op();
                let segs = &db.state().segs;
                let parts = segs.iter().filter(|s| s.level > 0);
                (parts.count(), segs.len(), db.r.z_on())
            };
            if zpages == ZPages::Always {
                db.settle().unwrap();
                assert_eq!(shape(&db), (1, 1, true), "premise: a partition formed");
            }
            for k in [b"a", b"b"] {
                refusals(&mut db, k, &mut all);
            }
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
        let (d, mut db) = store(&format!("newest-shared-{n}"), shared());
        for _ in 0..n {
            db.append(b"a", b"value");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        let h = db.reader().unwrap();
        let (passed, did) = passed(|| h.put_if(b"a", None, b"new").unwrap());
        assert!(matches!(did, CondWrite::Refused));
        all.push(passed);
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        all
    };
    // A short run read where its record lies passes nothing, and a long one,
    // in a block, its newest value.
    let (few, many) = (at(50), at(5_000));
    assert_eq!(few.len(), many.len());
    assert!(
        few.iter().zip(&many).all(|(f, m)| *m <= f + 1),
        "{few:?} {many:?}"
    );
}

/// The record most keys have, one run of values of one width beside its key,
/// is read where it lies, in a piece and in a partition: its run goes
/// through no walk of values.
#[test]
fn a_condition_reads_the_common_record_where_it_lies() {
    for n in [1, 3] {
        let (d, mut db) = store(&format!("newest-common-{n}"), formed(ZPages::Off));
        for layer in 0..2 {
            for i in 0..n {
                db.append(b"a", &[b'a' + i; 40]);
            }
            db.append(b"z", b"z");
            db.commit().unwrap();
            if layer == 0 {
                db.flush().unwrap();
            } else {
                db.seal().unwrap();
                db.settle().unwrap();
            }
            let newest = [b'a' + n - 1; 40];
            let (values, holds) = passed(|| db.holds_newest(b"a", Some(&newest)).unwrap());
            assert!(holds, "{n} {layer}");
            assert_eq!(values, 0, "{n} {layer}: values walked");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A delete that is the newest thing a key has, over values in its partition,
/// leaves the key with no newest value from a frozen table and from a piece
/// over it; and a put over them is the newest from each.
#[test]
fn a_tombstone_over_a_partition_answers_from_where_it_lies() {
    let (d, mut db) = store("newest-tomb", formed(ZPages::Off));
    for k in [b"a", b"b"] {
        db.append(k, b"old");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    // A flush may answer before its partition is one a read sees.
    db.settle().unwrap();
    db.hold_seal_landing(true);
    db.delete(b"a");
    db.put(b"b", b"new");
    db.commit().unwrap();
    db.seal().unwrap();
    let held = |db: &Db| {
        assert!(db.holds_newest(b"a", None).unwrap());
        assert!(!db.holds_newest(b"a", Some(b"old")).unwrap());
        assert!(db.holds_newest(b"b", Some(b"new")).unwrap());
    };
    let shape = |db: &Db| {
        let _op = db.op();
        let st = db.state();
        let pieces = st.segs.iter().filter(|s| s.level == 0 && s.tombs);
        (st.frozen.len(), pieces.count(), st.segs.len())
    };
    assert_eq!(shape(&db), (1, 0, 1), "premise: over a partition, frozen");
    held(&db);
    // The landing plans the merge that takes the piece in again.
    db.hold_merge_landing(true);
    db.hold_seal_landing(false);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while shape(&db).0 > 0 && std::time::Instant::now() < until {
        std::thread::yield_now();
        db.commit().unwrap();
    }
    assert_eq!(shape(&db), (0, 1, 2), "premise: a piece over a partition");
    held(&db);
    db.hold_merge_landing(false);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The newest value a condition is held to is the last a read of the key
/// hands over, after every step of a store written, dropped, sealed and
/// merged at random: values of one width and of several, empty ones and ones
/// in blocks, deletes over older sources, and staged writes.
#[test]
fn a_condition_is_held_to_the_last_value_a_read_hands_over() {
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut draw = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let mut met = [0u32; 2];
    for (which, opts) in [
        formed(ZPages::Off),
        formed(ZPages::Always),
        Options::default(),
        shared(),
    ]
    .into_iter()
    .enumerate()
    {
        let (d, mut db) = store(&format!("newest-any-{which}"), opts);
        let keys: Vec<Vec<u8>> = (0..12u8).map(|i| vec![b'k'; i as usize]).collect();
        for step in 0..1_500u32 {
            let k = &keys[draw(12) as usize];
            let width = [5, 5, 5, 0, draw(40), draw(3_000)][draw(6) as usize];
            let v = vec![step as u8; width as usize];
            match draw(40) {
                0 => db.flush().unwrap(),
                1 => {
                    db.rollback().unwrap();
                }
                2..=4 => {
                    db.commit().unwrap();
                }
                5..=7 => db.delete(k),
                8..=11 => db.put(k, &v),
                _ => (0..draw(30)).for_each(|_| db.append(k, &v)),
            }
            let k = &keys[draw(12) as usize];
            let mut last = None;
            db.read_all(k, |v| last = Some(v.to_vec())).unwrap();
            met[usize::from(last.is_some())] += 1;
            assert!(
                db.holds_newest(k, last.as_deref()).unwrap(),
                "{which} {step}"
            );
            assert!(!db.holds_newest(k, Some(b"no such")).unwrap());
            assert_eq!(db.holds_newest(k, None).unwrap(), last.is_none());
            let mut t = db.begin();
            assert!(t.holds_newest(k, last.as_deref()).unwrap());
            t.delete(k);
            assert!(t.holds_newest(k, None).unwrap());
            t.append(k, b"staged");
            assert!(t.holds_newest(k, Some(b"staged")).unwrap());
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
    assert!(
        met[0] > 200 && met[1] > 200,
        "premise: both are met: {met:?}"
    );
}
