use super::*;
use crate::blob::KEYS_ASKED;

/// The blobs `f` asked for their keys on this thread.
fn keys_asked(f: impl FnOnce()) -> u64 {
    let before = KEYS_ASKED.with(|n| n.get());
    f();
    KEYS_ASKED.with(|n| n.get()) - before
}

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:07}").into_bytes()
}

/// `f` of the state, inside an operation of the writer's.
fn in_op<T>(db: &Db, f: impl FnOnce(&State) -> T) -> T {
    let op = db.op();
    let out = f(db.r.state());
    drop(op);
    out
}

/// A store flushed into partitions, `least` of them or more, and its keys.
fn partitioned(name: &str, least: usize, opts: Options) -> (Db, std::path::PathBuf, u32) {
    let d = std::env::temp_dir().join(format!("supdb-next-walks-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        partition_bytes: Some(4 << 10),
        ..opts
    };
    let mut db = Db::create(&d, opts).unwrap();
    let keys = least as u32 * 1100;
    for k in 0..keys {
        db.put(&key(k), b"value-of-a-few-bytes");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let parts = in_op(&db, |st| st.parts);
    assert!(parts >= least, "premise: {parts} partitions of {least}");
    (db, d, keys)
}

/// A commit, a scan through a handle and the writer's own ask no more
/// segments for their keys in a store of many partitions than in one of
/// few: what the partitions come to is the state's (`State::part_totals`).
#[test]
fn a_commit_and_a_scan_do_not_add_up_the_partitions() {
    let asked = |parts: usize, upkeep: Upkeep| {
        let opts = Options {
            upkeep,
            ..Options::default()
        };
        let (mut db, d, keys) = partitioned(&format!("commit-{parts}"), parts, opts);
        in_op(&db, |st| {
            assert_eq!(st.part_totals.keys, keys as usize);
            let blocks: usize = st.segs[..st.parts].iter().map(|s| s.blocks()).sum();
            assert_eq!(st.part_totals.blocks, blocks);
        });
        let h = db.reader().unwrap();
        let scan = |r: &Reader, at: u32| {
            let mut n = 0;
            r.scan(&key(at), 10, |_, _| n += 1).unwrap();
            assert_eq!(n, 10);
        };
        // Once unmeasured: a first commit and a first scan make what the
        // later ones find made.
        db.put(&key(3), b"again");
        db.commit().unwrap();
        scan(&h, 5);
        scan(&db, 5);
        let pruned = keys_asked(|| in_op(&db, |_| db.prune_settle_built()));
        assert_eq!(pruned, 0, "a prune of the forms' list");
        // The least of several: a state's tables are made once, by some of
        // the commits after it, a partition each.
        let mut least = [u64::MAX; 3];
        for i in 0..32 {
            let commit = keys_asked(|| {
                db.put(&key(3 + i), b"again");
                db.commit().unwrap();
            });
            let handle = keys_asked(|| scan(&h, 5));
            let own = keys_asked(|| scan(&db, 5));
            for (m, n) in least.iter_mut().zip([commit, handle, own]) {
                *m = n.min(*m);
            }
        }
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        least
    };
    // The upkeep on its own thread, and on this one, whose pass is counted.
    for upkeep in [Upkeep::Background(1), Upkeep::Inline] {
        let (few, many) = (asked(4, upkeep), asked(64, upkeep));
        for (few, many) in few.into_iter().zip(many) {
            assert!(many <= few + 8, "{upkeep:?}: {many} segments, {few} of few");
        }
    }
}
