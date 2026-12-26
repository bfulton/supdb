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
