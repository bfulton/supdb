//! What a store and its handles keep in memory past the read or the write
//! that made it.

use super::*;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn values(r: &Reader, key: &[u8]) -> Vec<Vec<u8>> {
    let mut got = Vec::new();
    r.read_all(key, |v| got.push(v.to_vec())).unwrap();
    got
}

/// A handle's list of the unsealed keys keeps, against each partition a
/// scan builds over, a cut for each of its keys that falls in that
/// partition and none for the others': over a store with an unsealed key in
/// every partition, one word a key, and not one a key a partition.
#[test]
fn the_unsealed_keys_cuts_are_one_a_key_however_many_partitions() {
    let dir = scratch("kept-cuts");
    let opts = Options {
        seal_bytes: 256 << 10,
        partition_bytes: Some(64 << 10),
        ..Options::default()
    };
    let key = |i: usize| format!("k{i:08}").into_bytes();
    let n = 20_000usize;
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..n {
        db.append(&key(i), &[b'v'; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let parts = {
        let _op = db.op();
        db.r.segs().iter().filter(|s| s.level > 0).count()
    };
    assert!(parts >= 16, "premise: partitions, {parts}");
    // A write every few hundred bytes of keys: some in every partition.
    let written = |i: usize| i % 50 == 25;
    for i in (0..n).filter(|&i| written(i)) {
        db.put(&key(i), b"new");
    }
    db.commit().unwrap();
    let rd = db.reader().unwrap();
    let mut at = 0;
    rd.scan(b"", usize::MAX, |k, v| {
        assert_eq!(k, key(at));
        assert_eq!(v == b"new", written(at), "key {at}");
        at += 1;
    })
    .unwrap();
    assert_eq!(at, n);
    let kept = rd.fs().scan_keys.borrow();
    let (_, list) = kept.as_ref().expect("premise: the scan's list");
    let (mut bounds, mut cuts, mut known) = (0, 0, 0);
    list.bounds.each(|b: &SnapBounds| {
        bounds += 1;
        cuts += b.cuts.len();
        // Asked by a key's place in the list, as a build asks.
        let (lo, hi) = (b.at[0] as usize, b.at[b.at.len() - 1] as usize);
        known += (lo..hi).filter(|&i| b.cuts().of(i) != u32::MAX).count();
    });
    assert_eq!(list.len(), n / 50, "premise: the keys of the list");
    assert!(bounds >= 16, "premise: bounds against {bounds} partitions");
    assert_eq!(cuts, list.len(), "a word a key, over {bounds} partitions");
    assert_eq!(known, cuts, "each cut is written where its block looks");
    drop(kept);
    drop(rd);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}
