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
        let d = crate::scratch::path(&format!("owed-kept-{slot_fails}"));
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

/// A flush ended with an error by what the landing of an earlier seal
/// decided, here a promotion that failed: every seal it was asked to land
/// has landed by its answer, its own run's among them, which no other ask
/// is on its way to land. So the commits after it go on, past as many seals
/// as the list of frozen tables holds.
#[test]
fn a_flush_ended_by_an_earlier_seals_decision_leaves_no_seal_behind() {
    for sync in [SyncPolicy::Explicit, SyncPolicy::EveryN(1 << 20)] {
        let what = format!("{sync:?}");
        let d = crate::scratch::path(&format!(
            "flush-decision-{}",
            matches!(sync, SyncPolicy::Explicit)
        ));
        let _ = std::fs::remove_dir_all(&d);
        let opts = Options {
            sync,
            seal_bytes: 64 << 10,
            l0_trigger: 1,
            adaptive_shape: false,
            // Told little memory, the flush waits for a landing before it asks
            // for the first seal, which is held until it asks.
            memory_budget: Some(table_ends::ROOM),
            ..Options::default()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let shared = db.shared.clone();
        let mut next = 0u32;
        let commit = |db: &mut Db, next: &mut u32, n: u32| {
            for _ in 0..n {
                db.append(format!("k{next:08}").as_bytes(), &[b'v'; 64]);
                *next += 1;
            }
            db.commit()
        };
        commit(&mut db, &mut next, 200).unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        assert_eq!(db.levels(), (1, 0), "{what}: premise, one partition");

        let sealing = || shared.in_seal.load(AtomicOrdering::Acquire);
        db.hold_seal_landing(true);
        while sealing() == 0 {
            commit(&mut db, &mut next, 50).unwrap();
        }
        commit(&mut db, &mut next, 50).unwrap();
        assert!(
            db.run_synced_bytes().is_some() && sealing() == 1,
            "{what}: premise, a run open behind a seal in flight"
        );
        shared
            .refuse_links
            .0
            .store(libc::EIO, AtomicOrdering::Release);
        let parks = shared.seal_wakers.counts().0;
        let e = std::thread::scope(|s| {
            s.spawn(|| {
                crate::bytes::wait_for("the flush's ask to wait for the first seal", || {
                    shared.seal_wakers.counts().0 > parks
                });
                shared
                    .seal_hold
                    .fetch_and(!SEAL_HOLD_LANDING, AtomicOrdering::AcqRel);
            });
            db.flush().expect_err(&what)
        });
        let left = sealing();
        assert_eq!(e.raw_os_error(), Some(libc::EIO), "{what}: {e}");
        assert!(
            shared.refuse_links.1.load(AtomicOrdering::Acquire) > 0
                && !shared.seal_wedged.load(AtomicOrdering::Acquire),
            "{what}: premise, a promotion failed and stopped nothing"
        );
        shared.refuse_links.0.store(0, AtomicOrdering::Release);
        assert_eq!(
            left, 0,
            "{what}: a seal behind the one whose landing failed"
        );

        // Seals more, which wait for the ones before them to land.
        let (done, over) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            for _ in 0..60 {
                commit(&mut db, &mut next, 50).unwrap();
            }
            db.flush().unwrap();
            drop(db);
            done.send(next).unwrap();
        });
        let next = over
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap_or_else(|e| panic!("{what}: the writer waits for good: {e}"));
        writer.join().unwrap();
        drop(shared);
        let db = Db::open(&d, opts).unwrap();
        for i in 0..next {
            let mut n = 0;
            db.read_all(format!("k{i:08}").as_bytes(), |_| n += 1)
                .unwrap();
            assert_eq!(n, 1, "{what}: k{i:08} reopened");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// What `Maint::join_seal` does about a failure that a landing's decisions
/// answer, with a seal behind that landing. One that stops nothing is the
/// answer once the seal behind has landed too, whatever that landing's
/// decisions meet. A failed sync is kept first:
/// the seal behind does not land, and no slot is written after it.
#[test]
fn a_joins_answer_is_the_first_decisions_failure() {
    for sync in [false, true] {
        let what = format!("a failed sync: {sync}");
        let d = crate::scratch::path(&format!("join-decision-{sync}"));
        let _ = std::fs::remove_dir_all(&d);
        let opts = Options {
            publish_in_background: false,
            l0_trigger: 2,
            adaptive_shape: false,
            ..Options::default()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let shared = db.shared.clone();
        // Inline each hand-over lands the seal before it, so the first is
        // kept aside while the second is handed.
        let mut first = std::collections::VecDeque::new();
        for of in ["b", "a"] {
            db.put(of.as_bytes(), b"v");
            db.commit().unwrap();
            db.seal().unwrap();
            db.with_maint(|m| {
                first.append(&mut m.sealing);
                Ok(())
            })
            .unwrap();
        }
        // What the promotion meets that is due at the second piece landed.
        shared
            .refuse_links
            .0
            .store(libc::EIO, AtomicOrdering::Release);
        let (queued, slot, e, left, after) = db
            .with_maint(|m| {
                m.sealing.append(&mut first);
                let queued = m.sealing.len();
                let e = std::io::Error::from_raw_os_error(libc::EPERM);
                m.promotion_due = Some(if sync { vault::sync_failed(e) } else { e });
                let slot = m.manifest_seq;
                let e = m.join_seal(true).expect_err(&what);
                Ok((queued, slot, e, m.sealing.len(), m.manifest_seq))
            })
            .unwrap();
        assert_eq!(queued, 2, "{what}: premise, two seals in flight");
        assert_eq!(vault::is_sync_failure(&e), sync, "{what}: {e}");
        assert_eq!(crate::error::raw_code(&e), Some(libc::EPERM), "{what}: {e}");
        assert_eq!(
            db.shared.seal_wedged.load(AtomicOrdering::Acquire),
            sync,
            "{what}: kept"
        );
        assert_eq!(
            shared.refuse_links.1.load(AtomicOrdering::Acquire),
            u64::from(!sync),
            "{what}: premise, the second landing's decision failed too"
        );
        shared.refuse_links.0.store(0, AtomicOrdering::Release);
        let landed = if sync { 1 } else { 2 };
        assert_eq!(
            (left, after),
            (2 - landed, slot + landed as u64),
            "{what}: the seals left, and a slot for each that landed"
        );
        drop(db);
        let db = Db::open(&d, opts).unwrap();
        for k in ["a", "b"] {
            let mut n = 0;
            db.read_all(k.as_bytes(), |_| n += 1).unwrap();
            assert_eq!(n, 1, "{what}: {k} reopened");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}
