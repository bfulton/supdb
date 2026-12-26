use super::*;
use std::collections::BTreeMap;

fn opts() -> Options {
    let mut o = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(256 << 10),
        l0_trigger: 2,
        publish_in_background: true,
        promote: false,
        sync: SyncPolicy::EveryN(u32::MAX),
        ..Options::default()
    };
    o.segment.max_recs = 8 << 20;
    o
}

fn shuffled(keys: &mut [Vec<u8>], mut x: u64) {
    for at in (1..keys.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        keys.swap(at, (x % (at as u64 + 1)) as usize);
    }
}

fn put(db: &mut Db, keys: &[Vec<u8>], want: &mut BTreeMap<Vec<u8>, u64>) {
    for (i, k) in keys.iter().enumerate() {
        db.append(k, b"");
        *want.entry(k.clone()).or_default() += 1;
        if (i + 1).is_multiple_of(100) {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
}

/// The live partitions' files sharing an id with another, by name.
fn twins(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("par-") && n.ends_with(".sup"))
        .collect();
    names.sort();
    let id = |n: &str| n[4..12].to_string();
    names
        .iter()
        .filter(|n| names.iter().filter(|m| id(m) == id(n)).count() > 1)
        .cloned()
        .collect()
}

fn reads(db: &Db, want: &BTreeMap<Vec<u8>, u64>, when: &str) {
    let mut model = want.iter().flat_map(|(k, &n)| (0..n).map(move |_| k));
    db.scan(b"", usize::MAX, |k: &[u8], _: &[u8]| {
        assert_eq!(
            Some(k),
            model.next().map(|k| k.as_slice()),
            "{when}: the scan against the model"
        );
    })
    .unwrap();
    assert_eq!(model.next(), None, "{when}: past the scan's end");
    for (k, n) in want.iter().step_by(97) {
        assert_eq!(
            db.read_all(k, |_: &[u8]| {}).unwrap(),
            *n,
            "{when}: key {k:02x?}"
        );
    }
}

/// A store an older release left with two partitions of one id and one
/// covered sequence, so one ordered index's name (the ids a merge
/// reserved ahead, which a fence's slices outnumbered), built here by
/// one merge whose second output is named by its first's id: it opens,
/// and reads and scans whole; each open refuses the index that is the
/// other partition's and rebuilds it (`Db::ord_rebuilt`), the price the
/// pair costs at every open; and once a merge retires one of the pair,
/// the next open rebuilds the twin's index at most once and the open
/// after it none.
#[test]
fn a_pair_of_one_id_opens_reads_and_stops_costing_once_one_retires() {
    let dir = std::env::temp_dir().join(format!("supdb-next-twin-ids-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut db = Db::create(&dir, opts()).unwrap();
    let mut want: BTreeMap<Vec<u8>, u64> = BTreeMap::new();
    let mut small: Vec<Vec<u8>> = (0u32..600_000)
        .map(|i| i.to_be_bytes()[1..].to_vec())
        .collect();
    shuffled(&mut small, 0x9e37_79b9);
    put(&mut db, &small, &mut want);
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(twins(&dir).is_empty(), "premise: no pair before the seam");
    // One merge over two ranges, its second output named by its first's.
    db.shared.twin_next_merge.store(1, AtomicOrdering::Release);
    let mut dense: Vec<Vec<u8>> = Vec::new();
    for base in [[0u8, 0, 5], [5, 0, 0]] {
        for i in 0u32..2000 {
            let mut k = base.to_vec();
            k.extend_from_slice(&i.to_be_bytes()[1..]);
            dense.push(k);
        }
    }
    shuffled(&mut dense, 0x1234_5678);
    put(&mut db, &dense, &mut want);
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(
        db.shared.twin_next_merge.load(AtomicOrdering::Acquire),
        0,
        "premise: the twin's name handed out"
    );
    let pair = twins(&dir);
    assert_eq!(pair.len(), 2, "premise: one pair of one id: {pair:?}");
    assert_eq!(
        pair[0][13..29],
        pair[1][13..29],
        "premise: one covered sequence"
    );
    reads(&db, &want, "the life that made the pair");
    // A checkpoint asks for the pair's one index twice, and the store's own
    // file, which the first ask linked, is as it was after the second.
    let ord = Db::ord_name_for(&pair[0]).unwrap();
    assert_eq!(Some(&ord), Db::ord_name_for(&pair[1]).as_ref(), "premise");
    let ord = dir.join(ord);
    let before = std::fs::read(&ord).unwrap();
    assert!(!before.is_empty(), "premise: the pair's index stands");
    let copy = dir.with_extension("checkpoint");
    let _ = std::fs::remove_dir_all(&copy);
    db.checkpoint(&copy).unwrap();
    assert!(
        std::fs::read(&ord).unwrap() == before,
        "a checkpoint wrote into the store's own index"
    );
    reads(&db, &want, "after a checkpoint");
    let ck = Db::open(&copy, opts()).unwrap();
    reads(&ck, &want, "the checkpoint");
    drop(ck);
    let _ = std::fs::remove_dir_all(&copy);
    db.close().unwrap();
    // Each open pays for the pair.
    for open in 0..2 {
        let db = Db::open(&dir, opts()).unwrap();
        assert!(
            db.ord_rebuilt() >= 1,
            "open {open}: the pair's index taken as it stood"
        );
        assert_eq!(twins(&dir), pair, "open {open}: the pair stands");
        reads(&db, &want, &format!("open {open}"));
        db.close().unwrap();
    }
    // A merge that retires one of the pair: keys into its range.
    let mut db = Db::open(&dir, opts()).unwrap();
    let h = pair[0]
        .trim_end_matches(".sup")
        .split('-')
        .nth(3)
        .unwrap()
        .to_string();
    let lo: Vec<u8> = (0..h.len() / 2)
        .map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    let mut more: Vec<Vec<u8>> = (0u32..60_000)
        .map(|i| {
            let mut k = lo.clone();
            k.extend_from_slice(&i.to_be_bytes()[1..]);
            k
        })
        .collect();
    shuffled(&mut more, 0x5151);
    put(&mut db, &more, &mut want);
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(
        twins(&dir).is_empty(),
        "premise: the merge retired one of the pair"
    );
    reads(&db, &want, "after the merge");
    db.close().unwrap();
    let db = Db::open(&dir, opts()).unwrap();
    // One where the retire removed the index name both outputs shared,
    // so the twin's index is missing at this open and composed again;
    // none where the name was left holding the twin's own, the last
    // rebuild before the retire having been the twin's.
    let first = db.ord_rebuilt();
    assert!(first <= 1, "the open after the retire rebuilt {first}");
    reads(&db, &want, "the open after the retire");
    db.close().unwrap();
    let db = Db::open(&dir, opts()).unwrap();
    assert_eq!(db.ord_rebuilt(), 0, "the open after that one rebuilt");
    reads(&db, &want, "the open after that one");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
