//! Pieces merged with each other while they are thin beside their partition
//! (`gather.rs`).

use super::*;
use std::collections::BTreeMap;

type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

const KEYS: u32 = 4000;

fn scratch(name: &str) -> PathBuf {
    let d = crate::scratch::path(&format!("gather-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Partitions of a few hundred keys, and a merge that is one range's.
fn opts() -> Options {
    Options {
        direct_ingest: false,
        publish_in_background: false,
        partition_bytes: Some(256 << 10),
        l0_trigger: 4,
        zpages: ZPages::Off,
        ..Options::default()
    }
}

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:06}").into_bytes()
}

/// Half a kilobyte that does not compress.
fn value(k: u32, round: u32) -> Vec<u8> {
    let mut x = (u64::from(k) << 32 | u64::from(round)) ^ 0x9e37_79b9_7f4a_7c15;
    let mut v = Vec::with_capacity(512);
    while v.len() < 512 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v
}

/// One write of `k`: a put, an append, a delete, or a delete and an append,
/// by `how`.
fn write_one(db: &mut Db, model: &mut Model, k: u32, round: u32, how: u32) {
    let (name, v) = (key(k), value(k, round));
    match how % 4 {
        0 => {
            db.put(&name, &v);
            model.insert(name, vec![v]);
        }
        1 => {
            db.append(&name, &v);
            model.entry(name).or_default().push(v);
        }
        2 => {
            db.delete(&name);
            model.remove(&name);
        }
        _ => {
            db.delete(&name);
            db.append(&name, &v);
            model.insert(name, vec![v]);
        }
    }
}

/// The `i`th of the keys a round writes, spread over every partition: one in
/// four is every round's, so that the pieces merged hold values of one key, and
/// deletes of what the ones before them hold.
fn thin_key(i: u32, round: u32) -> u32 {
    if i.is_multiple_of(4) {
        i * 100
    } else {
        (i * 100 + round * 37) % KEYS
    }
}

/// A store of `KEYS` keys in partitions, with no piece.
fn store(d: &Path, o: Options) -> (Db, Model) {
    let mut db = Db::create(d, o).unwrap();
    let mut model = Model::new();
    for k in 0..KEYS {
        db.append(&key(k), &value(k, 0));
        model.insert(key(k), vec![value(k, 0)]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let (parts, l0) = db.levels();
    assert!(parts >= 5 && l0 == 0, "premise: {parts} partitions, {l0}");
    (db, model)
}

/// The table sealed, and every merge its landing planned landed.
fn landed(db: &mut Db) {
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    // A merge's landing plans too.
    crate::bytes::wait_for("the merges' landings", || {
        db.settle().unwrap();
        !db.in_flight().1
    });
}

fn parts(db: &Db) -> Vec<String> {
    let _op = db.op();
    let names = db.segs().iter().filter(|s| s.level > 0);
    names.map(|s| s.name.clone()).collect()
}

/// The pieces over each partition, newest first, by the bytes they hold.
fn pieces(db: &Db) -> Vec<Vec<u64>> {
    let _op = db.op();
    let segs = db.segs();
    let over = |p: &Seg| {
        let mut v: Vec<(u64, u64)> = segs
            .iter()
            .filter(|s| s.level == 0 && fences_overlap(&s.lo, &s.hi, &p.lo, &p.hi))
            .map(|s| (s.seq, s.data))
            .collect();
        v.sort_unstable();
        v.into_iter().rev().map(|(_, b)| b).collect()
    };
    segs.iter()
        .filter(|s| s.level > 0)
        .map(|p| over(p))
        .collect()
}

/// The newest commit each partition's newest piece is named by.
fn newest_over(db: &Db) -> Vec<u64> {
    let _op = db.op();
    let st = db.state();
    let np = st.segs.partition_point(|s| s.level > 0);
    let newest = |at| st.pieces_over(np, at).last().map_or(0, |s| s.seq);
    (0..np).map(newest).collect()
}

/// Every segment and index in the store's directory that no live segment has.
fn strays(db: &Db) -> Vec<String> {
    let live: Vec<String> = {
        let _op = db.op();
        db.segs().iter().map(|s| s.name.clone()).collect()
    };
    let ords: Vec<String> = live.iter().filter_map(|n| Db::ord_name_for(n)).collect();
    let mut names = vault::names(&db.dir).unwrap();
    names.retain(|n| {
        (n.ends_with(".sup") && !live.contains(n))
            || (n.starts_with("ord-") && !ords.contains(n))
            || n.starts_with("compact-")
    });
    names
}

/// `r`'s point reads of every key ever written, and its scan of the store.
fn holds(r: &Reader, model: &Model, what: &str) {
    for k in 0..KEYS {
        let mut got = Vec::new();
        r.read_all(&key(k), |v| got.push(v.to_vec())).unwrap();
        let want = model.get(&key(k)).cloned().unwrap_or_default();
        assert!(
            got == want,
            "{what}: key {k}: {} values read, {} written",
            got.len(),
            want.len()
        );
    }
    let mut seen = Model::new();
    r.scan(b"", usize::MAX, |k, v| {
        seen.entry(k.to_vec()).or_default().push(v.to_vec())
    })
    .unwrap();
    assert!(seen == *model, "{what}: the scan");
}

/// The four shapes a store's files take.
fn stores() -> Vec<(&'static str, Options)> {
    vec![
        ("files", opts()),
        (
            "one-file",
            Options {
                one_file: true,
                ..opts()
            },
        ),
        #[cfg(all(target_os = "linux", feature = "cipher"))]
        (
            "cipher",
            Options {
                encryption: Encryption::Cipher(vault::tests::cipher(11)),
                ..opts()
            },
        ),
        (
            "inline",
            Options {
                inline_bytes: 1024,
                ..opts()
            },
        ),
    ]
}

/// Writes a hundredth of a partition at a time have its pieces merged with
/// each other and leave it as it is, whatever was written, until they come to
/// a quarter of it; and a store's reads are the same at every step, through a
/// handle and after an open. With no gathers the same writes write the
/// partitions again and again.
#[test]
fn thin_pieces_are_merged_with_each_other_until_they_are_a_quarter() {
    for (name, o) in stores() {
        let d = scratch(name);
        let (mut db, mut model) = store(&d, o.clone());
        let before = parts(&db);
        let (gathers0, merges0) = (db.seal_waits().gathers, db.seal_waits().merges);
        let (mut round, mut most) = (0, 0);
        let mut newest = vec![0; before.len()];
        // The writes that a tenth of the store's keys take.
        while round < 12 {
            round += 1;
            for i in 0..KEYS / 100 {
                let k = thin_key(i, round);
                write_one(&mut db, &mut model, k, round, i + round);
            }
            landed(&mut db);
            assert_eq!(parts(&db), before, "{name}: round {round}");
            for (at, over) in pieces(&db).iter().enumerate() {
                most = most.max(over.len());
                // Each run of a trigger's pieces, no older one more than those
                // newer than it together, was merged.
                let run = gather::gather_run(over.iter().copied());
                assert!(run < 4, "{name}: round {round}: range {at} holds {over:?}");
            }
            // What was merged is named by the newest of it, this round's.
            let now = newest_over(&db);
            assert!(
                newest.iter().zip(&now).all(|(was, is)| was < is),
                "{name}: round {round}: {newest:?}, then {now:?}"
            );
            newest = now;
            assert_eq!(strays(&db), Vec::<String>::new(), "{name}: round {round}");
            holds(&db, &model, &format!("{name}, round {round}"));
        }
        let (gathers, merges) = (db.seal_waits().gathers, db.seal_waits().merges);
        assert!(
            gathers >= gathers0 + 3 && merges - merges0 == gathers - gathers0,
            "{name}: {gathers0} to {gathers} gathers, {merges0} to {merges} merges"
        );
        assert!(most <= 6, "{name}: {most} pieces over a range");
        drop(db);
        let mut db = Db::open(&d, o.clone()).unwrap();
        holds(&db, &model, &format!("{name}, reopened"));
        // On to the quarter: every partition is written again, once each for
        // a quarter of its keys.
        while parts(&db).iter().any(|p| before.contains(p)) {
            round += 1;
            assert!(round < 80, "{name}: {before:?} against {:?}", parts(&db));
            for i in 0..KEYS / 100 {
                let k = thin_key(i, round);
                write_one(&mut db, &mut model, k, round, i);
            }
            landed(&mut db);
        }
        assert!(round >= 20, "{name}: a partition written at round {round}");
        holds(&db, &model, &format!("{name}, merged"));
        db.flush().unwrap();
        assert_eq!(db.levels().1, 0);
        holds(&db, &model, &format!("{name}, flushed"));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);

        // The writes of the first rounds with no gathers.
        let none = Options {
            gather_share: 0,
            ..o
        };
        let (mut db, mut model) = store(&d, none);
        let before = parts(&db);
        for round in 1..=12 {
            for i in 0..KEYS / 100 {
                let k = thin_key(i, round);
                write_one(&mut db, &mut model, k, round, i + round);
            }
            landed(&mut db);
        }
        assert_eq!(db.seal_waits().gathers, 0, "{name}");
        assert!(
            parts(&db).iter().all(|p| !before.contains(p)),
            "{name}: the control's partitions were all written again"
        );
        holds(&db, &model, &format!("{name}, no gathers"));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Pieces are gathered where the tables they are of were small for the store,
/// and not where each brought a share of it, however few of its keys: the same
/// thin writes made ten times over before each seal, as a threshold that grows
/// with the store counts them, have the partitions written again as with no
/// gathers, and leave no piece that a scan would read.
#[test]
fn a_store_whose_tables_are_a_share_of_it_gathers_nothing() {
    for times in [1, 10] {
        let d = scratch(&format!("times-{times}"));
        let (mut db, mut model) = store(&d, opts());
        let before = parts(&db);
        let gathers0 = db.seal_waits().gathers;
        for round in 1..=12 {
            for i in 0..times * (KEYS / 100) {
                // A put, so that of the ten the piece holds the last.
                let k = thin_key(i % (KEYS / 100), round);
                write_one(&mut db, &mut model, k, round, 0);
            }
            landed(&mut db);
        }
        let gathers = db.seal_waits().gathers - gathers0;
        let kept = parts(&db).iter().filter(|p| before.contains(p)).count();
        assert_eq!(gathers > 0, times == 1, "{times}: {gathers} gathers");
        let want = if times == 1 { before.len() } else { 0 };
        assert_eq!(kept, want, "{times}: partitions kept");
        holds(&db, &model, &format!("written {times} times"));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Tables at a threshold that is the store's size over four times the trigger,
/// or a tenth of the store, are not small for it, and those of a threshold that
/// has stopped growing are once the store is a quarter past where it stopped.
/// The last `trigger` sealed are read, or as many as there are, and nothing is
/// small of which none is known.
#[test]
fn tables_are_small_for_a_store_past_what_they_grow_to() {
    let share = gather::GATHER_SHARE;
    let small = |sealed: &[u64], trigger, data| {
        gather::seals_small(sealed.iter().copied(), trigger, share, data)
    };
    for trigger in [1usize, 2, 4, 9] {
        for data in [1u64 << 20, 40 << 20, 7 << 30, 1 << 40] {
            let grown = data / (4 * trigger as u64);
            for n in [1, trigger, gather::SEALS_KEPT] {
                assert!(!small(&vec![grown; n], trigger, data));
                assert!(small(&vec![grown / 5 * 3; n], trigger, data));
            }
        }
    }
    let mib = 1u64 << 20;
    assert!(!small(&[4 * mib; 4], 4, 40 * mib), "a tenth");
    let stops = 256 * mib;
    assert!(!small(&[stops; 4], 4, stops * 20));
    assert!(small(&[stops; 4], 4, stops * 20 + 1));
    assert!(
        small(&[900 * mib, mib, mib, mib, mib], 4, 40 * mib),
        "the last"
    );
    assert!(!small(&[mib, 900 * mib, mib, mib, mib], 4, 40 * mib));
    assert!(!small(&[mib, mib, mib, 900 * mib], 4, 40 * mib));
    assert!(!small(&[], 4, 1 << 40), "none known");
    assert!(!small(&[u64::MAX; 8], 8, u64::MAX));
    assert!(!small(&[mib; 4], 4, 0));
}

/// A hundredth of the store's keys written, spread over every partition.
fn write_thin(db: &mut Db, model: &mut Model, round: u32) {
    for i in 0..KEYS / 100 {
        write_one(db, model, thin_key(i, round), round, i + round);
    }
}

/// The table sealed and its landing taken in, whatever merge runs.
fn sealed(db: &mut Db) {
    db.commit().unwrap();
    db.seal().unwrap();
    crate::bytes::wait_for("the seal's landing", || {
        db.commit().unwrap();
        !db.in_flight().0
    });
}

/// While a range's pieces are being merged with each other, no merge takes
/// what lies over the range, though the pieces sealed meanwhile are worth the
/// partition's rewrite: it would write them under the older values the gather
/// holds, and a key's values would come back out of order. Handles and
/// snapshots from before, amid and after read what they are of.
#[test]
fn a_range_whose_pieces_are_being_merged_waits_for_them() {
    for (name, o) in stores() {
        let d = scratch(&format!("held-{name}"));
        let (mut db, mut model) = store(&d, o);
        // Puts alone, so that the pieces are of one size and every range's
        // are gathered.
        let puts = |db: &mut Db, model: &mut Model, round: u32| {
            for i in 0..KEYS / 50 {
                write_one(db, model, (i * 50 + round * 7) % KEYS, round, 0);
            }
            sealed(db);
        };
        for round in 1..=3 {
            puts(&mut db, &mut model, round);
        }
        let (plain, old) = (db.reader().unwrap(), db.reader().unwrap());
        old.snapshot();
        let was = model.clone();
        let before = parts(&db);
        let gathers0 = db.seal_waits().gathers;
        db.hold_merge_landing(true);
        puts(&mut db, &mut model, 4);
        assert_eq!(db.seal_waits().gathers, gathers0 + 1, "{name}");
        let held = db
            .with_maint(|m| Ok(m.compacting.iter().map(|m| m.inputs.len()).sum::<usize>()))
            .unwrap();
        assert_eq!(held, 4 * before.len(), "{name}: premise: every range's");
        for round in 5..=9 {
            for k in (0..KEYS).filter(|k| k % 5 == round % 5) {
                write_one(&mut db, &mut model, k, round, k / 5 + round);
            }
            sealed(&mut db);
            assert_eq!(db.stats().merges_in_flight, 1, "{name}: round {round}");
        }
        assert_eq!(parts(&db), before, "{name}");
        let amid = db.reader().unwrap();
        amid.snapshot();
        holds(&plain, &model, &format!("{name}: a handle, held"));
        holds(&old, &was, &format!("{name}: a snapshot, held"));
        db.hold_merge_landing(false);
        let now = model.clone();
        write_thin(&mut db, &mut model, 10);
        landed(&mut db);
        assert!(
            parts(&db).iter().all(|p| !before.contains(p)),
            "{name}: the rewrite the gather kept waiting"
        );
        holds(&db, &model, &format!("{name}: the writer, after"));
        holds(&plain, &model, &format!("{name}: a handle, after"));
        holds(&old, &was, &format!("{name}: a snapshot, after"));
        holds(&amid, &now, &format!("{name}: a snapshot from amid, after"));
        drop((plain, old, amid));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A process that dies with a gather begun, written and not yet synced, synced
/// and not landed, or landed, leaves a store that opens with every write and
/// nothing of the gather's that it does not list.
#[test]
fn a_crash_beside_a_gather_leaves_every_write_and_no_stray() {
    for (name, o) in stores() {
        for at in ["begun", "written", "synced", "landed"] {
            let d = scratch(&format!("crash-{name}-{at}"));
            let (mut db, mut model) = store(&d, o.clone());
            for round in 1..=3 {
                write_thin(&mut db, &mut model, round);
                sealed(&mut db);
            }
            let gathers0 = db.seal_waits().gathers;
            match at {
                "begun" => db.hold_merge_start(true),
                "written" => db.hold_merge_sync(true),
                "synced" => db.hold_merge_landing(true),
                _ => {}
            }
            write_thin(&mut db, &mut model, 4);
            sealed(&mut db);
            assert_eq!(db.seal_waits().gathers, gathers0 + 1, "{name}, {at}");
            let waits = |db: &Db| {
                let hold = db.shared.merge_hold.load(AtomicOrdering::Acquire);
                match at {
                    "begun" => db.in_flight().1,
                    "written" => hold & MERGE_HOLD_AT_SYNC != 0,
                    "synced" => hold & MERGE_HOLD_WAITING != 0,
                    _ => true,
                }
            };
            crate::bytes::wait_for("the gather at its hold", || waits(&db));
            if at == "landed" {
                landed(&mut db);
                assert!(pieces(&db).iter().any(|over| over.len() == 1), "{name}");
            }
            // Writes the log alone holds.
            write_thin(&mut db, &mut model, 5);
            db.commit().unwrap();
            db.crash();
            let mut db = Db::open(&d, o.clone()).unwrap();
            assert_eq!(strays(&db), Vec::<String>::new(), "{name}, {at}");
            holds(&db, &model, &format!("{name}, {at}: opened"));
            for round in 6..=9 {
                write_thin(&mut db, &mut model, round);
                landed(&mut db);
            }
            assert!(db.seal_waits().gathers > 0, "{name}, {at}: gathers go on");
            holds(&db, &model, &format!("{name}, {at}: written on"));
            db.flush().unwrap();
            holds(&db, &model, &format!("{name}, {at}: flushed"));
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A piece that does not read as it was written fails the gather that reads it,
/// which leaves none of its outputs; the failure is told, by the piece's name,
/// and the piece's range alone is left as it stands.
#[test]
fn a_gather_that_meets_a_damaged_piece_leaves_nothing_and_its_range_alone_waits() {
    let o = Options {
        inline_bytes: 0,
        ..opts()
    };
    let d = scratch("damaged");
    let (mut db, mut model) = store(&d, o.clone());
    for round in 1..=3 {
        write_thin(&mut db, &mut model, round);
        landed(&mut db);
    }
    // The oldest piece of the last range, which a gather comes to when it has
    // written the ranges before it.
    let bad = {
        let _op = db.op();
        let segs = db.segs();
        let lo = segs.iter().filter(|s| s.level == 0).map(|s| &s.lo).max();
        let lo = lo.unwrap().clone();
        let over = segs.iter().filter(|s| s.level == 0 && s.lo == lo);
        over.min_by_key(|s| s.seq).unwrap().name.clone()
    };
    drop(db);
    {
        use std::os::unix::fs::FileExt;
        let bytes = std::fs::read(d.join(&bad)).unwrap();
        // In the middle of a value of its, whose rounds are known.
        let of = |v: Vec<u8>| bytes.windows(64).position(|w| *w == v[..64]);
        let at = (0..KEYS).find_map(|k| (1..=3).find_map(|r| of(value(k, r))));
        let at = at.expect("a value as it was written") + 100;
        let f = std::fs::OpenOptions::new().write(true).open(d.join(&bad));
        f.unwrap()
            .write_all_at(&[bytes[at] ^ 1], at as u64)
            .unwrap();
    }
    let mut db = Db::open(&d, o).unwrap();
    let before = parts(&db);
    let mut told = 0;
    for round in 4..=12 {
        for i in 0..KEYS / 100 {
            write_one(&mut db, &mut model, i * 100 + round, round, 0);
        }
        for e in [db.commit().err(), db.seal().err()].into_iter().flatten() {
            assert!(e.to_string().contains(&bad), "round {round}: {e}");
            told += 1;
        }
        crate::bytes::wait_for("the landings", || {
            for e in [db.settle().err(), db.commit().err()].into_iter().flatten() {
                assert!(e.to_string().contains(&bad), "round {round}: {e}");
                told += 1;
            }
            let (seal, merge) = db.in_flight();
            !seal && !merge
        });
        assert_eq!(strays(&db), Vec::<String>::new(), "round {round}");
    }
    assert!(told > 0, "the damage was told");
    let over: Vec<usize> = pieces(&db).iter().map(Vec::len).collect();
    let (last, rest) = over.split_last().unwrap();
    assert!(
        *last == 12 && rest.iter().all(|n| *n <= 5),
        "pieces over each range: {over:?}"
    );
    assert_eq!(parts(&db), before);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Under a cipher a value that does not decrypt reads as bytes that are not
/// there: a gather that met one names no output, and its pieces stand.
#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_gather_that_meets_what_does_not_decrypt_names_no_output() {
    // One partition, and pieces of several chunks each.
    let o = || Options {
        encryption: Encryption::Cipher(vault::tests::cipher(11)),
        partition_bytes: Some(64 << 20),
        inline_bytes: 0,
        key_check: KeyCheck::AtFirstRead,
        ..opts()
    };
    let d = scratch("undecrypted");
    let mut db = Db::create(&d, o()).unwrap();
    for k in 0..KEYS {
        db.append(&key(k), &value(k, 0));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let thin = |db: &mut Db, round: u32| {
        for i in 0..KEYS / 32 {
            db.put(&key(i * 32 + round), &value(i, round));
        }
        sealed(db);
    };
    for round in 1..=3 {
        thin(&mut db, round);
    }
    assert_eq!(db.levels(), (1, 3), "premise");
    drop(db);
    let files = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().path());
    let files: Vec<(PathBuf, Vec<u8>)> = files
        .map(|p| (p.clone(), std::fs::read(&p).unwrap()))
        .collect();
    // Whichever piece's: the partition's is two megabytes.
    let of_piece = |(p, bytes): &(PathBuf, Vec<u8>)| {
        let name = p.file_name().unwrap().to_str().unwrap();
        name.starts_with("x-") && !name.contains('.') && bytes.len() < 1 << 20
    };
    let bad = files.iter().position(of_piece).expect("a piece's file");
    let mut met = 0;
    for at in (500..files[bad].1.len()).step_by(4 << 10) {
        std::fs::remove_dir_all(&d).unwrap();
        std::fs::create_dir_all(&d).unwrap();
        for (i, (p, bytes)) in files.iter().enumerate() {
            let mut bytes = bytes.clone();
            if i == bad {
                bytes[at] ^= 1;
            }
            std::fs::write(p, bytes).unwrap();
        }
        // One the open refuses is no gather's to meet.
        let Ok(mut db) = Db::open(&d, o()) else {
            continue;
        };
        let before = parts(&db);
        db.hold_merge_start(true);
        thin(&mut db, 4);
        assert!(db.in_flight().1 && db.seal_waits().gathers > 0, "premise");
        db.hold_merge_start(false);
        let told = db.settle().expect_err("a gather of what did not decrypt");
        assert!(told.to_string().contains("failed its check"), "{told}");
        assert_eq!((parts(&db), db.levels()), (before, (1, 4)), "byte {at}");
        met += 1;
        db.crash();
    }
    assert!(met > 0, "premise: a byte no open refuses");
    std::fs::remove_dir_all(&d).unwrap();
}

/// A gather makes each output durable behind it, before it writes the next, so
/// that under a cipher, whose cache can give back no page of a file until then,
/// it holds one range's bytes at a time; and says what each will take before it
/// writes it, and what its writer held.
#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_gather_holds_one_output_at_a_time() {
    let mut o = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(11)),
        ..opts()
    };
    // Small enough for a writer of one range's to say what it holds
    // (`HELD_BLOCKS`).
    o.segment.block_size = 1024;
    let d = scratch("one-at-a-time");
    let (mut db, mut model) = store(&d, o);
    for round in 1..=3 {
        write_thin(&mut db, &mut model, round);
        landed(&mut db);
    }
    db.hold_merge_start(true);
    write_thin(&mut db, &mut model, 4);
    sealed(&mut db);
    assert!(db.in_flight().1 && db.seal_waits().gathers > 0, "premise");
    let first: u64 = {
        let _op = db.op();
        let pieces = db.segs().iter().filter(|s| s.level == 0);
        let over = pieces.filter(|s| s.lo.is_empty());
        over.map(|s| vault::len(db.dir.join(&s.name)).unwrap())
            .sum()
    };
    let gate = vault::tests::gate_persists(&d);
    let said = db.cipher_counts().unwrap().expected;
    db.shared.writer_held.store(0, AtomicOrdering::Relaxed);
    db.hold_merge_start(false);
    crate::bytes::wait_for("the first output at its envelope", || {
        vault::tests::persist_gate_reached(&d)
    });
    let mut written = strays(&db);
    written.retain(|n| !n.starts_with("ord-"));
    assert_eq!(written.len(), 1, "{written:?}");
    assert_eq!(db.cipher_counts().unwrap().expected - said, first);
    assert!(db.shared.writer_held.load(AtomicOrdering::Relaxed) > 0);
    drop(gate);
    landed(&mut db);
    assert!(pieces(&db).iter().all(|over| over.len() == 1));
    holds(&db, &model, "gathered");
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
}

/// A gather whose landing finds an output gone lands nothing and leaves nothing,
/// tells it once, and is made again when its while has passed.
#[test]
fn a_gather_whose_landing_fails_leaves_nothing_and_is_made_again() {
    for (name, o) in stores() {
        let d = scratch(&format!("landing-{name}"));
        let (mut db, mut model) = store(&d, o);
        for round in 1..=3 {
            write_thin(&mut db, &mut model, round);
            sealed(&mut db);
        }
        db.hold_merge_landing(true);
        write_thin(&mut db, &mut model, 4);
        sealed(&mut db);
        crate::bytes::wait_for("the gather at its landing", || db.merge_waits_at_landing());
        let before = pieces(&db);
        let outputs = strays(&db);
        let output = outputs.iter().rfind(|n| n.starts_with("pcs-"));
        let output = output.expect("premise: an output").clone();
        vault::remove_file(db.dir.join(&output)).unwrap();
        db.hold_merge_landing(false);
        db.settle().expect_err("the landing's failure");
        assert_eq!(strays(&db), Vec::<String>::new(), "{name}");
        assert_eq!(pieces(&db), before, "{name}");
        holds(&db, &model, &format!("{name}: failed"));
        db.with_maint(|m| {
            assert_eq!(m.failing.len(), 1);
            m.failing[0].until = std::time::Instant::now();
            Ok(())
        })
        .unwrap();
        write_thin(&mut db, &mut model, 5);
        landed(&mut db);
        assert!(
            db.levels().1 < before.iter().map(Vec::len).sum::<usize>(),
            "{name}: gathered again: {:?}",
            pieces(&db)
        );
        assert_eq!(strays(&db), Vec::<String>::new(), "{name}");
        holds(&db, &model, &format!("{name}: gathered again"));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store dropped with a gather in flight that fails gives back what the gather
/// wrote, and opens with every write.
#[test]
fn a_gather_that_fails_as_the_store_closes_leaves_nothing() {
    for (name, o) in stores() {
        let d = scratch(&format!("close-{name}"));
        let (mut db, mut model) = store(&d, o.clone());
        for round in 1..=3 {
            write_thin(&mut db, &mut model, round);
            sealed(&mut db);
        }
        db.hold_merge_landing(true);
        write_thin(&mut db, &mut model, 4);
        sealed(&mut db);
        crate::bytes::wait_for("the gather at its landing", || db.merge_waits_at_landing());
        let outputs = strays(&db);
        let output = outputs.iter().rfind(|n| n.starts_with("pcs-"));
        vault::remove_file(db.dir.join(output.expect("premise: an output"))).unwrap();
        drop(db);
        let db = Db::open(&d, o).unwrap();
        let left = vault::names(&d).unwrap();
        for n in outputs {
            assert!(!left.contains(&n), "{name}: {n} is left");
        }
        holds(&db, &model, name);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Deletes are keys without bytes: their pieces come to a quarter of a
/// partition by its keys, so that a store emptied a little at a time gives
/// back its room with nobody asking for a flush.
#[test]
fn a_store_deleted_a_little_at_a_time_gives_back_its_room() {
    let d = scratch("deleted");
    let (mut db, mut model) = store(&d, opts());
    let data = |db: &Db| -> u64 {
        let _op = db.op();
        db.segs().iter().map(|s| s.data).sum()
    };
    let full = data(&db);
    for round in 0..40 {
        for k in (0..KEYS).filter(|k| k % 40 == round) {
            db.delete(&key(k));
            model.remove(&key(k));
        }
        landed(&mut db);
        holds(&db, &model, &format!("round {round}"));
        // No more than a quarter of the partitions' keys, and the trigger's
        // pieces, stand deleted and kept.
        let kept = full * (40 - u64::from(round) - 1) / 40;
        assert!(
            data(&db) <= kept + full / 2,
            "round {round}: {} bytes stand, {kept} of keys that do",
            data(&db)
        );
    }
    assert!(db.seal_waits().gathers > 0, "premise: thin at first");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Where every piece makes its range due, each goes into its partition,
/// however little it holds: no other stands to merge it with.
#[test]
fn a_trigger_of_one_leaves_no_piece_over_a_partition() {
    let d = scratch("trigger-one");
    let one = Options {
        l0_trigger: 1,
        ..opts()
    };
    let (mut db, mut model) = store(&d, one);
    for round in 1..4u32 {
        write_one(&mut db, &mut model, 7 * round, round, 0);
        landed(&mut db);
        assert_eq!(db.levels().1, 0, "round {round}: pieces");
    }
    assert_eq!(db.seal_waits().gathers, 0);
    holds(&db.reader().unwrap(), &model, "at the end");
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
}

/// What a plan takes, of a store no plan merges.
fn planned(db: &mut Db) -> (Vec<Fence>, Vec<Vec<String>>) {
    db.with_maint(|m| {
        let due = m.merge_due(4, false).expect("partitions");
        let p = m.thin_out(due, 4);
        Ok((p.worth, p.gathers.into_iter().map(|f| f.inputs).collect()))
    })
    .unwrap()
}

/// A store no plan merges, and its ranges, with four pieces over each: worth the
/// rewrite of their partition by their bytes over the first, a tenth of the
/// partition's in one key each, and by their keys over the second, a tenth of
/// the partition's with four bytes each; and one such key each over any other.
fn two_worth_it(d: &Path, o: Options) -> (Db, Vec<Fence>) {
    let idle = Options {
        l0_trigger: 100,
        merge_chains: false,
        ..o
    };
    let (mut db, _) = store(d, idle);
    let ranges: Vec<Fence> = {
        let _op = db.op();
        let parts = db.segs().iter().filter(|s| s.level > 0);
        parts.map(|s| (s.lo.clone(), s.hi.clone())).collect()
    };
    for round in 0..4usize {
        for (at, (lo, hi)) in ranges.iter().enumerate() {
            let within = |k: &Vec<u8>| k > lo && hi.as_ref().is_none_or(|h| k < h);
            let keys: Vec<_> = (0..KEYS).map(key).filter(within).collect();
            let (some, len) = match at {
                0 => (1, keys.len() * 512 / 10),
                1 => (keys.len() / 10, 4),
                _ => (1, 4),
            };
            for k in &keys[round * some..(round + 1) * some] {
                db.put(k, &vec![round as u8; len]);
            }
        }
        sealed(&mut db);
    }
    assert!(pieces(&db).iter().all(|over| over.len() == 4), "premise");
    (db, ranges)
}

/// Pieces are worth their partition's rewrite by a quarter of its bytes, however
/// few the keys they are of, or by a quarter of its keys, however small: values
/// written over by short ones would never come to a share of the bytes, nor
/// their room be given back.
#[test]
fn pieces_are_worth_a_rewrite_by_their_bytes_or_by_their_keys() {
    let d = scratch("worth");
    let (mut db, ranges) = two_worth_it(&d, opts());
    let (worth, gathers) = planned(&mut db);
    assert_eq!(worth, ranges[..2], "of {ranges:?}");
    assert_eq!(gathers.len(), ranges.len() - 2);
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
}

/// Where one merge may run, a plan starts the one whose range holds the most
/// pieces, of its merge into partitions and its gathers, so that neither
/// starves the other; where two may, both.
#[test]
fn the_range_with_the_most_pieces_is_merged_first() {
    let (gather, merge) = (true, false);
    for (room, more, want) in [
        (1, false, &[gather][..]),
        (1, true, &[merge]),
        (2, false, &[gather, merge]),
        (2, true, &[merge, gather]),
    ] {
        let d = scratch(&format!("first-{room}-{more}"));
        let o = Options {
            merge_parallel: room,
            merge_parallel_quiet: 0,
            ..opts()
        };
        let (mut db, _) = two_worth_it(&d, o);
        if more {
            db.put(&key(0), b"a fifth over the first range");
            sealed(&mut db);
        }
        db.hold_merge_start(true);
        let started: Vec<bool> = db
            .with_maint(|m| {
                let due = m.merge_due(4, false).expect("partitions");
                let plan = m.thin_out(due, 4);
                m.start_parted(plan)?;
                let of_pieces = |names: &[String]| names.iter().all(|n| n.starts_with("pcs-"));
                Ok(m.compacting.iter().map(|c| of_pieces(&c.inputs)).collect())
            })
            .unwrap();
        db.hold_merge_start(false);
        assert_eq!(started, want, "room for {room}, a fifth piece: {more}");
        drop(db);
        std::fs::remove_dir_all(&d).unwrap();
    }
}

/// A plan made before a gather started names what that gather takes: started
/// after it, it starts nothing, though there be room for another. And a slot no
/// sync has answered for is synced before a gather of what it may name.
#[test]
fn a_range_is_gathered_once_and_from_pieces_a_synced_slot_names() {
    let d = scratch("once");
    let o = Options {
        merge_parallel: 3,
        ..opts()
    };
    let (mut db, _) = two_worth_it(&d, o);
    db.hold_merge_start(true);
    db.with_maint(|m| {
        let plan = || {
            let due = m.merge_due(4, false).expect("partitions");
            m.thin_out(due, 4).gathers
        };
        let (first, second) = (plan(), plan());
        m.slot_unsynced = true;
        m.start_gathers(first)?;
        assert!(!m.slot_unsynced, "the slot that names its inputs");
        assert_eq!(m.compacting.len(), 1, "premise");
        m.start_gathers(second)?;
        assert_eq!(m.compacting.len(), 1);
        Ok(())
    })
    .unwrap();
    db.hold_merge_start(false);
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
}

/// What a landing took since the plan is gathered no more: the start answers
/// `Ok` and starts nothing.
#[test]
fn a_gather_of_pieces_that_are_gone_is_not_started() {
    let d = scratch("gone");
    let (mut db, ranges) = two_worth_it(&d, opts());
    db.with_maint(|m| {
        let due = m.merge_due(4, false).expect("partitions");
        let plan = m.thin_out(due, 4);
        m.start_compact(Some(ranges), false)?;
        crate::bytes::wait_for("the merge's end", || m.merge_finished());
        m.collect();
        assert!(m.compacting.is_empty() && !plan.gathers.is_empty());
        m.start_gathers(plan.gathers)?;
        assert!(m.compacting.is_empty());
        Ok(())
    })
    .unwrap();
    assert_eq!(db.seal_waits().gathers, 0);
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
}

/// A range of the trigger's pieces, whose newest are too few to be merged with
/// each other and all of them too little to have the partition written again,
/// waits for more: two merged at a time, each byte would be written once a
/// seal.
#[test]
fn a_range_waits_until_the_trigger_of_its_newest_pieces_are_of_a_size() {
    let d = scratch("waits");
    let idle = Options {
        l0_trigger: 100,
        merge_chains: false,
        ..opts()
    };
    let (mut db, mut model) = store(&d, idle);
    let mut next = 0;
    let mut seal = |db: &mut Db, keys: u32| {
        for k in next..next + keys {
            write_one(db, &mut model, k, 1, 0);
        }
        next += keys;
        sealed(db);
    };
    for keys in [20, 10, 1, 1] {
        seal(&mut db, keys);
    }
    assert_eq!(pieces(&db)[0].len(), 4, "premise");
    assert_eq!(planned(&mut db), (Vec::new(), Vec::new()));
    // Two more, and the four of a size are merged, and they alone.
    seal(&mut db, 1);
    seal(&mut db, 1);
    let (worth, gathers) = planned(&mut db);
    assert!(worth.is_empty(), "{worth:?}");
    assert_eq!(gathers.iter().map(Vec::len).collect::<Vec<_>>(), [4]);
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
}

/// What its deletes make due is merged into its partition, where a quarter of
/// the keys is no whole number too: left for its pieces to be a quarter, the
/// range would be due at every plan and merged by none.
#[test]
fn a_range_its_deletes_make_due_waits_for_no_more() {
    let d = scratch("dead-due");
    let idle = Options {
        l0_trigger: 100,
        merge_chains: false,
        ..opts()
    };
    let (mut db, _) = store(&d, idle);
    let held: Vec<(Fence, usize)> = {
        let _op = db.op();
        let parts = db.segs().iter().filter(|s| s.level > 0);
        parts
            .map(|s| ((s.lo.clone(), s.hi.clone()), s.blob.keys()))
            .collect()
    };
    assert!(held.iter().any(|(_, n)| n % 4 > 0), "premise: {held:?}");
    let mut from = 0;
    for (_, n) in &held {
        for k in from..from + n / 4 {
            db.delete(&key(k as u32));
        }
        from += n;
    }
    sealed(&mut db);
    let (worth, gathers) = planned(&mut db);
    let all: Vec<Fence> = held.into_iter().map(|(f, _)| f).collect();
    assert_eq!((worth, gathers.len()), (all, 0));
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
}

/// A partition an older release left holding a deleted key goes into its merge
/// whatever lies over it, here nothing: no quarter of it need come first.
#[test]
fn a_partition_with_a_deleted_key_in_it_waits_for_no_pieces() {
    let d = scratch("bare");
    let promoting = Options {
        join_partitions: false,
        merge_plan_idle: false,
        partition_on_flush: false,
        l0_trigger: 1,
        partition_bytes: Some(1 << 20),
        ..opts()
    };
    let mut db = Db::create(&d, promoting.clone()).unwrap();
    db.write_as_older_release(true);
    for round in 0..3u32 {
        for k in round * 100..round * 100 + 10 {
            db.append(&key(k), &value(k, 0));
        }
        if round == 2 {
            db.delete(&key(205));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    }
    assert_eq!(db.levels(), (3, 0), "premise");
    drop(db);
    let idle = Options {
        l0_trigger: 4,
        merge_chains: false,
        ..promoting
    };
    let mut db = Db::open(&d, idle).unwrap();
    let left: Vec<Fence> = {
        let _op = db.op();
        let bare = db.segs().iter().filter(|s| s.bare);
        bare.map(|s| (s.lo.clone(), s.hi.clone())).collect()
    };
    assert_eq!(left.len(), 1, "premise");
    let (worth, gathers) = planned(&mut db);
    assert_eq!((worth, gathers.len()), (left, 0));
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
}

/// A plan gathers the ranges with the most pieces first, up to an eighth of the
/// bytes one merge takes and one range at least; and merges every range into
/// its partition while a piece is cut at fences no partition has.
#[test]
fn a_plan_takes_the_ranges_with_the_most_pieces_and_no_more_than_a_merge_may() {
    let idle = || Options {
        l0_trigger: 100,
        // A settle merges a piece over every partition that holds a delete.
        merge_chains: false,
        ..opts()
    };
    let d = scratch("planned");
    let (mut db, mut model) = store(&d, idle());
    let ranges: Vec<Fence> = {
        let _op = db.op();
        let parts = db.segs().iter().filter(|s| s.level > 0);
        parts.map(|s| (s.lo.clone(), s.hi.clone())).collect()
    };
    let n = ranges.len();
    // Three pieces over the first range, four over each other, and two more
    // over the third.
    for round in 0..6u32 {
        for (at, (lo, hi)) in ranges.iter().enumerate() {
            if round < 3 || (round == 3 && at > 0) || at == 2 {
                let within = |k: &u32| key(*k) > *lo && hi.as_ref().is_none_or(|h| key(*k) < *h);
                let k = (0..KEYS).filter(within).nth(round as usize).unwrap();
                write_one(&mut db, &mut model, k, round, 0);
            }
        }
        sealed(&mut db);
    }
    let over: Vec<usize> = pieces(&db).iter().map(Vec::len).collect();
    let mut want = vec![4; n];
    (want[0], want[2]) = (3, 6);
    assert_eq!(over, want, "premise");
    let (worth, gathers) = planned(&mut db);
    assert!(worth.is_empty(), "{worth:?}");
    let sizes: Vec<usize> = gathers.iter().map(Vec::len).collect();
    let mut want = vec![4; n - 1];
    want[0] = 6;
    assert_eq!(sizes, want, "the pieces each gather takes");
    drop(db);
    for (cap, some) in [(1, 1), (600 * 10 * 8, 2), (0, n - 1)] {
        let o = Options {
            merge_bytes_cap: cap,
            ..idle()
        };
        let mut db = Db::open(&d, o).unwrap();
        let (_, gathers) = planned(&mut db);
        assert_eq!((gathers.len(), gathers[0].len()), (some, 6), "cap {cap}");
    }
    // Pieces sealed while the store is cut anew from every key.
    let mut db = Db::open(&d, idle()).unwrap();
    for k in 0..KEYS / 2 {
        write_one(&mut db, &mut model, k, 7, 1);
    }
    sealed(&mut db);
    db.hold_merge_landing(true);
    db.with_maint(|m| m.start_compact(None, false)).unwrap();
    for round in 8..12 {
        write_thin(&mut db, &mut model, round);
        sealed(&mut db);
    }
    db.hold_merge_landing(false);
    db.settle().unwrap();
    assert!(!db.pieces_aligned(), "premise: {:?}", pieces(&db));
    let (worth, gathers) = planned(&mut db);
    assert!(
        gathers.is_empty() && !worth.is_empty(),
        "{worth:?} {gathers:?}"
    );
    holds(&db, &model, "unaligned");
    db.flush().unwrap();
    holds(&db, &model, "flushed");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A gather whose thread the system refuses is one not made yet: the commits
/// and the settle answer `Ok`, its pieces stand, and the next plan starts it.
#[test]
fn a_gather_whose_thread_is_refused_is_planned_again() {
    let d = scratch("refused-thread");
    let (mut db, mut model) = store(&d, opts());
    let before = parts(&db);
    for round in 1..4 {
        write_thin(&mut db, &mut model, round);
        landed(&mut db);
    }
    let refuse = |db: &Db, by: u8| {
        let was = db
            .shared
            .refuse_threads
            .fetch_or(by, AtomicOrdering::AcqRel);
        was & REFUSE_MERGE != 0
    };
    refuse(&db, REFUSE_MERGE);
    write_thin(&mut db, &mut model, 4);
    landed(&mut db);
    assert!(!refuse(&db, 0), "premise: a thread was refused");
    assert_eq!(db.seal_waits().gathers, 0, "none made");
    let over = pieces(&db).iter().map(Vec::len).max();
    assert_eq!(over, Some(4), "its pieces stand: {:?}", pieces(&db));
    holds(&db, &model, "refused");
    write_thin(&mut db, &mut model, 5);
    landed(&mut db);
    assert!(db.seal_waits().gathers > 0, "made by the next plan");
    let over = pieces(&db).iter().map(Vec::len).min();
    assert_eq!(over, Some(1), "{:?}", pieces(&db));
    assert_eq!(parts(&db), before, "and no partition written again");
    holds(&db, &model, "made");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A range whose pieces' records would not fit one output's key section is
/// merged into its partition, whose merge is cut to fit.
#[test]
fn pieces_with_more_records_than_an_output_may_have_go_to_their_partition() {
    let d = scratch("records");
    let mut o = Options {
        l0_trigger: 100,
        partition_bytes: Some(1 << 20),
        inline_bytes: 1024,
        ..opts()
    };
    let mut db = Db::create(&d, o.clone()).unwrap();
    let mut model = Model::new();
    for k in 0..KEYS {
        write_one(&mut db, &mut model, k, 0, 0);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert!(db.levels().0 >= 2, "premise: {:?}", db.levels());
    // Four pieces of forty values over the first range, and of ten over the
    // last.
    for round in 1..=4 {
        for k in (0..40).chain(KEYS - 10..KEYS) {
            write_one(&mut db, &mut model, k, round, 0);
        }
        sealed(&mut db);
    }
    let (worth, gathers) = planned(&mut db);
    assert_eq!((worth.len(), gathers.len()), (0, 2), "premise: both thin");
    drop(db);
    o.segment.max_recs = 88 << 10;
    let mut db = Db::open(&d, o).unwrap();
    let (worth, gathers) = planned(&mut db);
    assert_eq!((worth.len(), gathers.len()), (1, 1));
    assert!(worth[0].0.is_empty(), "the first range: {worth:?}");
    holds(&db, &model, "planned");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The run a gather takes: from the newest, each older piece no more than a
/// quarter larger than those newer than it together.
#[test]
fn a_gather_takes_the_pieces_not_much_larger_than_those_after_them() {
    for (newest_first, want) in [
        (&[][..], 0),
        (&[5], 1),
        (&[8, 11], 1),
        (&[8, 10], 2),
        (&[8, 10, 22, 51, 1], 3),
        (&[1, 1, 1, 1], 4),
        (&[1, 1, 1, 4, 7], 3),
        (&[1, 1, 1, 3, 6, 16, 1], 5),
        (&[0, 0, 0, 1], 3),
        (&[u64::MAX, u64::MAX, u64::MAX], 3),
    ] {
        let run = gather::gather_run(newest_first.iter().copied());
        assert_eq!(run, want, "{newest_first:?}");
    }
}

/// What the rule costs a store whose table has stopped growing: pieces of about
/// one size over a partition of many. A byte is merged a few times over, into a
/// gather or a partition, where a merge at every four pieces wrote a quarter of
/// the partition for each piece's worth, and a dozen pieces stand over a range
/// at most (docs/design.md, **Write.**).
#[test]
fn a_byte_is_merged_a_few_times_however_large_its_partition() {
    // The partitions of 100 GiB and of 1 TiB, in the pieces a table is cut to.
    for (part, most) in [(136, 7.0), (1316, 9.0)] {
        let part = part * 1000u64;
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let (mut new, mut merged, mut stood) = (0, 0, 0);
        let mut over: Vec<u64> = Vec::new();
        for _ in 0..50_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let piece = 750 + x % 500;
            new += piece;
            over.insert(0, piece);
            stood = stood.max(over.len());
            if over.len() < 4 {
                continue;
            }
            let bytes: u64 = over.iter().sum();
            if bytes * gather::GATHER_SHARE >= part {
                merged += part + bytes;
                over.clear();
                continue;
            }
            let n = gather::gather_run(over.iter().copied());
            if n >= 4 {
                let bytes = over.drain(..n).sum();
                merged += bytes;
                over.insert(0, bytes);
            }
        }
        let per = merged as f64 / new as f64;
        assert!(per <= most, "{part}: {per:.2} bytes merged a new one");
        assert!(per > most - 1.0, "{part}: {per:.2}, less than the doc says");
        assert!(stood <= 12, "{part}: {stood} pieces");
    }
}
