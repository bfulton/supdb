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

/// A handle that scanned while a seal was in flight lets go of the sealed
/// table's copy at the end of its next operation after the landing, though
/// it never scans again, and of its whole list of the unsealed keys once
/// their table is sealed as well: the order kept for scans inside a scan
/// goes at the first. What stands of the list stays and answers, and an
/// operation over the state it was made in leaves it as it is.
#[test]
fn a_handle_drops_the_copies_of_a_landed_table_at_its_next_read() {
    let dir = scratch("kept-lists");
    let mut db = Db::create(&dir, Options::default()).unwrap();
    let key = |i: usize| format!("k{i:06}").into_bytes();
    let walk = |r: &Reader| {
        let mut n = 0;
        r.scan(b"", usize::MAX, |k, v| {
            assert_eq!((k, v), (&key(n)[..], &key(n)[..]));
            n += 1;
        })
        .unwrap();
        n
    };
    let get = |r: &Reader| assert_eq!(values(r, &key(7)), [key(7)]);
    for i in 0..3_000 {
        db.put(&key(i), &key(i));
    }
    db.commit().unwrap();
    let rd = db.reader().unwrap();
    // Scans near, so that the seal publishes its copy.
    assert_eq!(walk(&rd), 3_000);
    db.hold_seal_landing(true);
    db.seal().unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while db.seals_at_landing_hold() == 0 {
        assert!(std::time::Instant::now() < end, "premise: a seal held");
        std::thread::yield_now();
    }
    for i in 3_000..3_100 {
        db.put(&key(i), &key(i));
    }
    db.commit().unwrap();
    // A scan with one inside it: the handle's list and the order kept for
    // the scans inside.
    let mut inner = 0;
    rd.scan(b"", 1, |_, _| inner = walk(&rd)).unwrap();
    assert_eq!(inner, 3_100);
    assert_eq!(walk(&rd), 3_100);
    let list = || {
        let kept = rd.fs().scan_keys.borrow();
        let (_, s) = kept.as_ref()?;
        Some((std::sync::Arc::downgrade(s), s.bases.len()))
    };
    let (mine, bases) = list().expect("premise: a list");
    assert_eq!(bases, 1, "premise: the seal's copy in it");
    get(&rd);
    assert!(
        std::ptr::eq(list().unwrap().0.as_ptr(), mine.as_ptr()),
        "a read over the state it was made in keeps it"
    );
    // A handle whose scan had none inside it, for the other end an
    // operation has.
    let flat = db.reader().unwrap();
    assert_eq!(walk(&flat), 3_100);

    db.hold_seal_landing(false);
    db.settle().unwrap();
    {
        let _op = db.op();
        assert_eq!(db.r.frozen().len(), 0, "premise: the table landed");
        assert!(db.r.mem_len() == 100, "premise: the live table stands");
    }
    // Asked of the handle and not of the copy, which the table holds as
    // well, for as long as the writer's own next look at it is to come.
    let nested = || rd.fs().nested_keys.borrow().is_some();
    assert!(nested() && list().unwrap().1 == 1, "premise: both held");
    get(&rd);
    assert!(!nested(), "the order for the scans inside");
    let (_, bases) = list().expect("the live table's keys stand");
    assert_eq!(bases, 0, "the landed table's copy");
    let held = |r: &Reader| {
        r.fs()
            .scan_keys
            .borrow()
            .as_ref()
            .map(|(_, s)| s.bases.len())
    };
    assert_eq!(held(&flat), Some(1), "premise: held until its next read");
    assert_eq!(flat.count(&key(5)).unwrap(), 1);
    assert_eq!(held(&flat), Some(0), "by a count's end");
    assert_eq!(walk(&rd), 3_100);

    assert!(list().is_some(), "premise: a list");
    db.flush().unwrap();
    get(&rd);
    assert!(list().is_none(), "the list of a sealed table");
    assert_eq!(
        rd.attn_open.get() & ATTN_LISTS,
        0,
        "a handle that keeps none looks for none"
    );
    assert_eq!(walk(&rd), 3_100);
    drop((rd, flat));
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Values past an arena's block, each of a length no table asks for again,
/// do not keep the pool of given-back blocks from the tables after them:
/// of two ordinary tables the second takes its arena's blocks from what the
/// first gave back.
#[test]
fn the_tables_after_long_values_fill_their_blocks_from_the_pool() {
    let dir = scratch("kept-blocks");
    let mut db = Db::create(&dir, Options::default()).unwrap();
    let pool = db.shared.block_pool.clone().expect("premise: a pool");
    for i in 0..13usize {
        let len = (4 << 20) + (i + 1) * (150 << 10);
        db.put(format!("long{i:02}").as_bytes(), &vec![b'v'; len]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let (held, ..) = pool.counts();
    assert!(
        held + (8 << 20) > pool.cap(),
        "premise: {held} bytes held of {}, no room for two blocks",
        pool.cap()
    );
    let mut fresh = Vec::new();
    for round in 0..2 {
        let (_, before) = pool.misses();
        for i in 0..12_000 {
            db.put(format!("k{round}{i:06}").as_bytes(), &[b'v'; 1_000]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        fresh.push(pool.misses().1 - before);
    }
    assert!(
        fresh[0] >= 8 << 20,
        "premise: the first table maps its arena's blocks: {fresh:?}"
    );
    assert!(
        fresh[1] < 4 << 20,
        "the second table maps no arena block of its own: {fresh:?}"
    );
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}
