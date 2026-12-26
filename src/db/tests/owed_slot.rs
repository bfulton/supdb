use super::*;

/// A slot a drain wrote and answered before its fdatasync, with the store
/// then stopped by a failure of another seal's: the presync of a run a
/// flush closes, on the writer's thread, while the segment work stands
/// before the slot's fdatasync. The slot was written of segments durable
/// when it was, so it is synced all the same, and the log file it covers
/// retired behind it; with the slot's own fdatasync failing too, nothing is
/// retired. Either way every call answers the first failure, and the store
/// reopens to every commit.
#[test]
fn an_owed_slot_is_synced_after_another_seals_failure_is_kept() {
    let logs = |d: &Path| {
        let names = std::fs::read_dir(d).unwrap();
        let mut v: Vec<PathBuf> = names.map(|e| e.unwrap().path()).collect();
        v.retain(|p| p.file_name().unwrap().to_string_lossy().starts_with("wal-"));
        v.sort();
        v
    };
    for slot_fails in [false, true] {
        let what = format!("the slot's own sync failing: {slot_fails}");
        let d = std::env::temp_dir().join(format!(
            "supdb-next-owed-kept-{slot_fails}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        let opts = Options {
            sync: SyncPolicy::Always,
            publish_in_background: true,
            seal_rotates_wal: true,
            drain_answers_readable: true,
            compact: false,
            // The run's close that owes a presync.
            close_readable_inline: false,
            ..Options::default()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in (0..100u32).rev() {
            db.put(format!("a{i:03}").as_bytes(), b"table");
        }
        db.commit().unwrap();
        let covered = logs(&d)[0].clone();
        db.hold_owed_slot(true);
        db.flush().unwrap();
        assert!(db.owed_slots_held() > 0, "{what}: premise, a slot is owed");
        for i in 0..100u32 {
            db.append(format!("b{i:03}").as_bytes(), b"run");
        }
        db.commit().unwrap();
        assert!(db.run_synced_bytes().is_some(), "{what}: premise, a run");
        db.fail_next_presync();
        // The flush waits on the segment work, which the hold has parked:
        // let go once the run's failure has stopped the store.
        let shared = db.shared.clone();
        let at_stop = std::thread::scope(|s| {
            let let_go = s.spawn(|| {
                crate::bytes::wait_for("the stop at the run's presync", || {
                    shared.seal_wedged.load(AtomicOrdering::Acquire)
                });
                let owed = shared.owed_slots_held.load(AtomicOrdering::Acquire);
                let stands = covered.exists();
                if slot_fails {
                    shared.fail_slot_sync.store(true, AtomicOrdering::Release);
                }
                shared
                    .seal_hold
                    .fetch_and(!SEAL_HOLD_OWED_SLOT, AtomicOrdering::AcqRel);
                (owed, stands)
            });
            let answers = [db.flush(), db.commit(), db.settle()];
            for (n, r) in answers.into_iter().enumerate() {
                let e = r.expect_err(&what).to_string();
                assert!(
                    e.contains("the records' sync failed"),
                    "{what}, call {n}: the first failure's words: {e}"
                );
            }
            let_go.join().unwrap()
        });
        assert_eq!(at_stop, (1, true), "{what}: premise, owed at the stop");
        assert!(
            !shared.fail_slot_sync.load(AtomicOrdering::Acquire),
            "{what}: the owed slot's fdatasync was reached"
        );
        assert_eq!(
            covered.exists(),
            slot_fails,
            "{what}: the log file stands where the slot that covers it was not synced"
        );
        drop(shared);
        drop(db);
        let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{what}: reopens: {e}"));
        for i in 0..100u32 {
            for (k, v) in [
                (format!("a{i:03}"), &b"table"[..]),
                (format!("b{i:03}"), b"run"),
            ] {
                let mut got = Vec::new();
                db.read_all(k.as_bytes(), |v| got.push(v.to_vec())).unwrap();
                assert_eq!(got, [v.to_vec()], "{what}: {k} reopened");
            }
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}
