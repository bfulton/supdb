use super::*;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// The system refusing a thread of the store's, as past a limit on
/// threads: the call that wanted it answers and never panics, and what it
/// leaves is a store that still says what it holds.
fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("supdb-next-refused-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn refuse(db: &Db, bit: u8) {
    db.shared
        .refuse_threads
        .fetch_or(bit, AtomicOrdering::AcqRel);
}

fn standing(db: &Db, bit: u8) -> bool {
    db.shared.refuse_threads.load(AtomicOrdering::Acquire) & bit != 0
}

fn values(db: &Db, key: &[u8]) -> Vec<Vec<u8>> {
    let mut got = Vec::new();
    db.read_all(key, |v| got.push(v.to_vec())).unwrap();
    got
}

fn key(i: u32) -> Vec<u8> {
    format!("a{i:04}").into_bytes()
}

/// What hands the seal whose thread is refused.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hands {
    /// A seal of a hashed table (`Db::seal_table`).
    Seal,
    /// A run of ordered ingest closed by a seal (`Db::close_run`).
    Run,
    /// The same with a commit no sync covered, a run noted loose.
    Loose,
    /// The run closed by a flush, readable on the writer's thread.
    Drain,
    /// A `sync`'s hand-off of the live table (`Db::hand_tail`).
    Tail,
    /// And of a live run.
    TailRun,
}

/// A seal whose thread the system refuses is a failed step of the seal:
/// kept, answered by the call that handed it and by every commit after,
/// with its table readable where it stood, no manifest past it, and the
/// log or the run's file there for the reopen.
#[test]
fn a_seal_whose_thread_is_refused_is_kept_and_loses_nothing() {
    for background in [true, false] {
        for hands in [
            Hands::Seal,
            Hands::Run,
            Hands::Loose,
            Hands::Drain,
            Hands::Tail,
            Hands::TailRun,
        ] {
            // The tail is handed to a segment work of its own thread alone.
            if !background && matches!(hands, Hands::Tail | Hands::TailRun) {
                continue;
            }
            let what = format!("{hands:?}, background {background}");
            let d = scratch("seal");
            let ordered = matches!(
                hands,
                Hands::Run | Hands::Loose | Hands::Drain | Hands::TailRun
            );
            let opts = Options {
                sync: match hands {
                    Hands::Loose => SyncPolicy::Explicit,
                    _ => SyncPolicy::Always,
                },
                direct_ingest: ordered,
                publish_in_background: background,
                // What has a `sync` hand its tail.
                adaptive_shape: matches!(hands, Hands::Tail | Hands::TailRun),
                ..Options::default()
            };
            let mut db = Db::create(&d, opts).unwrap();
            let order: Vec<u32> = if ordered {
                (0..100).collect()
            } else {
                (0..100).rev().collect()
            };
            for i in order {
                db.append(&key(i), b"A");
            }
            db.commit().unwrap();
            assert_eq!(db.live_ordered(), ordered, "premise, {what}");
            refuse(&db, REFUSE_SEAL);
            let r = catch_unwind(AssertUnwindSafe(|| match hands {
                Hands::Seal | Hands::Run | Hands::Loose => db.seal(),
                Hands::Drain => db.flush(),
                Hands::Tail | Hands::TailRun => db.sync(),
            }));
            assert!(
                !standing(&db, REFUSE_SEAL),
                "premise, {what}: a seal's thread was refused"
            );
            let r = r.unwrap_or_else(|_| panic!("{what}: the refusal unwound"));
            let e = r.expect_err(&format!("{what}: the refusal answered"));
            assert_eq!(e.kind(), crate::ErrorKind::Kept, "{what}: {e}");
            assert!(e.to_string().contains("a seal's thread"), "{what}: {e}");
            assert_eq!(db.in_flight(), (false, false), "{what}");
            assert_eq!(
                db.loose_runs.len(),
                usize::from(hands == Hands::Loose),
                "{what}: runs noted loose"
            );
            // The commit after answers it, and writes nothing.
            for _ in 0..2 {
                for i in 0..100 {
                    db.append(&key(i), b"B");
                }
                let e = db.commit().expect_err(&format!("{what}: a commit after"));
                assert_eq!(e.kind(), crate::ErrorKind::Kept, "{what}: {e}");
            }
            assert!(db.flush().is_err() && db.settle().is_err(), "{what}");
            for i in 0..100 {
                assert_eq!(values(&db, &key(i)), [b"A"], "{what}: live, key {i}");
            }
            drop(db);
            let mut db = Db::open(&d, Options::default()).unwrap();
            for i in 0..100 {
                assert_eq!(values(&db, &key(i)), [b"A"], "{what}: reopened, key {i}");
            }
            db.append(&key(7), b"C");
            db.commit().unwrap();
            db.flush().unwrap();
            assert_eq!(values(&db, &key(7)), [b"A", b"C"], "{what}");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// The seal of the table over the log an open found (`Db::found`) goes
/// ahead of any other, and one whose thread is refused is kept as any is:
/// answered by the call that handed it, a commit's by the commit after it,
/// which committed its own batch; the log's records and this life's read as
/// before, those of a batch that call committed first among them, and there
/// for the reopen.
#[test]
fn a_found_logs_seal_whose_thread_is_refused_is_kept_and_loses_nothing() {
    for background in [true, false] {
        for by in ["seal", "seal, its batch staged", "flush", "sync", "commit"] {
            // A tail is handed to a segment work of its own thread alone.
            if !background && by == "sync" {
                continue;
            }
            let what = format!("by a {by}, background {background}");
            let d = scratch("found");
            let opts = Options {
                sync: SyncPolicy::Always,
                direct_ingest: false,
                publish_in_background: background,
                // What has a `sync` hand its tail.
                adaptive_shape: by == "sync",
                found_log_bytes: 0,
                ..Options::default()
            };
            let mut db = Db::create(&d, opts.clone()).unwrap();
            for i in (0..100).rev() {
                db.append(&key(i), b"A");
            }
            db.commit().unwrap();
            db.crash();
            let opts = Options {
                // What has the first commit of this life find a seal due.
                seal_bytes: if by == "commit" { 1 } else { opts.seal_bytes },
                seal_max_pct: 0,
                ..opts
            };
            let mut db = Db::open(&d, opts).unwrap();
            assert_eq!(db.seal_waits().found_logs, 1, "premise, {what}: served");
            assert_eq!(db.in_flight(), (false, false), "premise, {what}");
            if by == "commit" {
                refuse(&db, REFUSE_SEAL);
            }
            for i in (0..100).rev() {
                db.append(&key(i), b"B");
            }
            if !by.ends_with("staged") {
                db.commit()
                    .unwrap_or_else(|e| panic!("{what}: the batch is committed: {e}"));
            }
            if by != "commit" {
                refuse(&db, REFUSE_SEAL);
            }
            let r = catch_unwind(AssertUnwindSafe(|| match by {
                "flush" => db.flush(),
                "sync" => db.sync(),
                "commit" => {
                    db.append(&key(0), b"never committed");
                    db.commit()
                }
                _ => db.seal(),
            }));
            assert!(
                !standing(&db, REFUSE_SEAL),
                "premise, {what}: a seal's thread was refused"
            );
            let r = r.unwrap_or_else(|_| panic!("{what}: the refusal unwound"));
            let e = r.expect_err(&format!("{what}: the refusal answered"));
            assert_eq!(e.kind(), crate::ErrorKind::Kept, "{what}: {e}");
            assert!(e.to_string().contains("a seal's thread"), "{what}: {e}");
            db.append(&key(1), b"never committed");
            let e = db.commit().expect_err(&format!("{what}: a commit after"));
            assert_eq!(e.kind(), crate::ErrorKind::Kept, "{what}: {e}");
            for i in 0..100 {
                assert_eq!(values(&db, &key(i)), [b"A", b"B"], "{what}: live, key {i}");
            }
            drop(db);
            let mut db = Db::open(&d, Options::default()).unwrap();
            for i in 0..100 {
                assert_eq!(values(&db, &key(i)), [b"A", b"B"], "{what}: key {i}");
            }
            db.append(&key(7), b"C");
            db.commit().unwrap();
            db.flush().unwrap();
            assert_eq!(values(&db, &key(7)), [b"A", b"B", b"C"], "{what}");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A merge whose thread the system refuses is a merge not made yet: the
/// commits and the settle answer `Ok`, the ranges stay due, and the next
/// plan starts it. A flush, which promises the merge, answers the refusal
/// once, and the flush after it drains, as does one after a refusal the
/// background met.
#[test]
fn a_merge_whose_thread_is_refused_is_planned_again() {
    for background in [true, false] {
        for (flushed, flush_next) in [(false, false), (false, true), (true, false)] {
            let what =
                format!("background {background}, flushed {flushed}, a flush next {flush_next}");
            let d = scratch("merge");
            let opts = Options {
                sync: SyncPolicy::Always,
                direct_ingest: false,
                publish_in_background: background,
                l0_trigger: 3,
                ..Options::default()
            };
            let mut db = Db::create(&d, opts).unwrap();
            let round = |db: &mut Db, r: u32| {
                for i in (0..100).rev() {
                    db.append(&key(i), format!("{r}").as_bytes());
                }
                db.commit()
                    .unwrap_or_else(|e| panic!("{what}: round {r}: {e}"));
            };
            round(&mut db, 0);
            db.flush().unwrap();
            assert_eq!(db.levels(), (1, 0), "premise, {what}");
            let mut rounds = 1;
            let merges = db.seal_waits().merges;
            if flushed {
                round(&mut db, rounds);
                rounds += 1;
                refuse(&db, REFUSE_MERGE);
                let e = catch_unwind(AssertUnwindSafe(|| db.flush()))
                    .unwrap_or_else(|_| panic!("{what}: the refusal unwound"))
                    .expect_err(&what);
                assert!(e.to_string().contains("a merge's thread"), "{what}: {e}");
                assert!(!standing(&db, REFUSE_MERGE), "premise, {what}");
                assert!(!db.seals_wedged(), "{what}: kept");
                round(&mut db, rounds);
                rounds += 1;
                db.flush().unwrap();
            } else {
                refuse(&db, REFUSE_MERGE);
                while rounds < 4 {
                    round(&mut db, rounds);
                    rounds += 1;
                    let r = catch_unwind(AssertUnwindSafe(|| {
                        db.seal()?;
                        db.settle()
                    }));
                    r.unwrap_or_else(|_| panic!("{what}: the refusal unwound"))
                        .unwrap_or_else(|e| panic!("{what}: {e}"));
                }
                assert!(
                    !standing(&db, REFUSE_MERGE),
                    "premise, {what}: a merge's thread was refused"
                );
                assert_eq!(db.levels(), (1, 3), "{what}: the pieces wait");
                assert_eq!(db.seal_waits().merges, merges, "{what}");
                assert!(!db.seals_wedged(), "{what}: kept");
                // A flush of the pieces that wait makes it, and so does the
                // plan of the next landing.
                if flush_next {
                    db.flush()
                        .unwrap_or_else(|e| panic!("{what}: a refusal before it: {e}"));
                } else {
                    round(&mut db, rounds);
                    rounds += 1;
                    db.seal().unwrap();
                    db.settle().unwrap();
                }
            }
            assert_eq!(db.levels(), (1, 0), "{what}: merged");
            assert!(db.seal_waits().merges > merges, "{what}");
            let want: Vec<Vec<u8>> = (0..rounds).map(|r| format!("{r}").into_bytes()).collect();
            for i in 0..100 {
                assert_eq!(values(&db, &key(i)), want, "{what}: key {i}");
            }
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A builder ahead whose thread the system refuses is the state's one
/// builder spent: the scan that asked for it answers, and the scans after
/// it over the same state ask for no other.
#[test]
fn a_scan_whose_builder_ahead_is_refused_answers() {
    let d = scratch("ahead");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: true,
        scan_cache_ahead_min_blocks: 0,
        ahead_in_core_scans_div: 0,
        upkeep: Upkeep::Inline,
        zpages: ZPages::Auto,
        // Room for the builder, so that it is asked for and refused.
        memory_budget: Some(table_ends::ROOM),
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for v in [&b"p"[..], b"r1"] {
        for k in (0..1200).step_by(3) {
            db.append(&key(k), v);
        }
        db.commit().unwrap();
        if v == b"p" {
            db.flush().unwrap();
        }
    }
    db.seal().unwrap();
    db.settle().unwrap();
    let scan = |db: &Db| {
        let mut got = Vec::new();
        db.scan(&key(0), usize::MAX, |k, v| {
            got.push((k.to_vec(), v.to_vec()))
        })
        .unwrap();
        got
    };
    let want: Vec<_> = (0..1200)
        .step_by(3)
        .flat_map(|k| [(key(k), b"p".to_vec()), (key(k), b"r1".to_vec())])
        .collect();
    refuse(&db, REFUSE_AHEAD);
    let got = catch_unwind(AssertUnwindSafe(|| scan(&db)))
        .unwrap_or_else(|_| panic!("the refusal unwound a scan"));
    assert!(
        !standing(&db, REFUSE_AHEAD),
        "premise: the builder's thread was refused"
    );
    assert_eq!(got, want);
    refuse(&db, REFUSE_AHEAD);
    assert_eq!(scan(&db), want);
    assert!(
        standing(&db, REFUSE_AHEAD),
        "a second scan of the state asked for a builder again"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A landing whose table is not the one next in the state's order -- one
/// frozen before it has no seal, as a seal that never started leaves it --
/// is refused before its slot and its publish: no value is read twice, and
/// no manifest covers the older table's commits, which the open replays.
#[test]
fn a_seal_past_a_table_with_no_seal_is_refused() {
    for background in [true, false] {
        for pending in [false, true] {
            let what = format!("background {background}, pending {pending}");
            let d = scratch("past");
            let opts = Options {
                sync: SyncPolicy::Always,
                direct_ingest: false,
                publish_in_background: background,
                manifest_pending: pending,
                memory_budget: Some(table_ends::ROOM),
                ..Options::default()
            };
            let mut db = Db::create(&d, opts).unwrap();
            for i in (0..100).rev() {
                db.append(&key(i), b"A");
            }
            db.commit().unwrap();
            {
                let _op = db.op();
                db.freeze().unwrap();
            }
            for i in (0..100).rev() {
                db.append(&key(i), b"B");
            }
            db.commit().unwrap();
            db.seal().unwrap();
            let e = db.settle().expect_err(&what);
            assert_eq!(e.kind(), crate::ErrorKind::Kept, "{what}: {e}");
            assert!(e.to_string().contains("out of its order"), "{what}: {e}");
            for i in 0..100 {
                assert_eq!(values(&db, &key(i)), [b"A", b"B"], "{what}: live {i}");
            }
            drop(db);
            let db = Db::open(&d, Options::default()).unwrap();
            for i in 0..100 {
                assert_eq!(values(&db, &key(i)), [b"A", b"B"], "{what}: reopened {i}");
            }
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A creation starts the segment work's thread last, the store made and its
/// first slots synced: refused there, it puts back all it made and answers,
/// and the next creation takes the directory. So an open, which leaves the
/// store it found.
#[test]
fn a_store_whose_segment_works_thread_is_refused_is_not_made_or_opened() {
    let refused = |f: &dyn Fn() -> crate::Result<Db>| {
        REFUSE_AT_MAKING.set(REFUSE_MAINT);
        let r = f();
        REFUSE_AT_MAKING.set(0);
        r.err().expect("refused")
    };
    let names = |d: &Path| {
        let mut v: Vec<_> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        v.sort();
        v
    };
    for one_file in [false, true] {
        let d = scratch(&format!("making-{one_file}"));
        std::fs::create_dir(&d).unwrap();
        let opts = Options {
            publish_in_background: true,
            one_file,
            ..Options::default()
        };
        refused(&|| Db::create(&d, opts.clone()));
        assert_eq!(
            names(&d),
            [""; 0],
            "one file {one_file}: left by the creation"
        );
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.put(b"k", b"v");
        db.commit().unwrap();
        db.close().unwrap();
        refused(&|| Db::open(&d, opts.clone()));
        let db = Db::open(&d, opts).unwrap();
        assert_eq!(values(&db, b"k"), [b"v".to_vec()], "one file {one_file}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}
