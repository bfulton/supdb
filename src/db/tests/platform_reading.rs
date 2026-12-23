use super::*;

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The platform's readings an open takes on its own thread.
fn reads_of(f: impl FnOnce() -> Db) -> (Db, usize) {
    let before = zfile::BUDGET_READS.with(|n| n.get());
    let db = f();
    (db, zfile::BUDGET_READS.with(|n| n.get()) - before)
}

/// An open reads the platform's budget once and hands that reading to
/// every part of itself that asks -- the block pool, the frozen tables'
/// and the upkeep's bytes, the scan cache, the first table's room --
/// where it read it once for each; a create the same; with a room and
/// without one. A read once a part was the open's largest cost on a
/// store with nothing to replay (the held log's crash, `recover`).
#[test]
fn an_open_reads_the_platform_once() {
    for room in [true, false] {
        let d = fresh(&format!("platform-once-{room}"));
        let opts = Options {
            seal_room: room,
            ..Options::default()
        };
        let (mut db, created) = reads_of(|| Db::create(&d, opts.clone()).unwrap());
        assert_eq!(created, 1, "a create, room {room}");
        db.put(b"k", b"v");
        db.sync().unwrap();
        drop(db);
        let (db, opened) = reads_of(|| Db::open(&d, opts.clone()).unwrap());
        assert_eq!(opened, 1, "an open, room {room}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Every quantity a store takes from the memory limit is taken again from
/// one that has moved (`Db::limit_moved`): the kept tables' bytes, the
/// frozen tables', the block cache's own budget, the two pools' caps, and
/// the room's reach, which the next reading sets.
#[test]
fn a_moved_limit_moves_all_that_was_sized_by_it() {
    let d = fresh("limit-moved-all");
    let opts = Options::default();
    let db = Db::create(&d, opts.clone()).unwrap();
    let s = &db.shared;
    let sized = || {
        let pool = |p: &Option<std::sync::Arc<blocks::BlockPool>>| p.as_ref().unwrap().cap() as u64;
        [
            s.keep_bytes.load(AtomicOrdering::Relaxed),
            s.frozen_bytes.load(AtomicOrdering::Relaxed),
            s.auto_cache_bytes.load(AtomicOrdering::Relaxed) as u64,
            pool(&s.block_pool),
            pool(&s.piece_pool),
        ]
    };
    for limit in [1u64 << 30, 1 << 40, 256 << 20] {
        Db::limit_moved(&opts, s, limit);
        let pool = (limit / 64).min(BLOCK_POOL_BYTES as u64);
        assert_eq!(sized(), [limit / 8, limit / 8, limit / 8, pool, pool]);
        assert_eq!(s.mem_limit.load(AtomicOrdering::Relaxed), limit);
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}
