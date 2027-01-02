//! A segment's ordered index written behind its landing
//! (`Options::ords_behind`): when its file comes, what reads meanwhile, and
//! where every index is written at its landing as before.
#![cfg(target_os = "linux")]

use std::path::Path;
use supdb::{Db, KeyCheck, Options};

mod common;
mod cutfs;

use common::{scratch, vf, wait_for};

const KEYS: u32 = 3000;

fn key(i: u32) -> Vec<u8> {
    format!("k{i:06}").into_bytes()
}

fn read_vec(db: &Db, key: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    db.read_all(key, vf(&mut |v| out.push(v.to_vec()))).unwrap();
    out
}

fn opts() -> Options {
    Options {
        ords_behind: true,
        publish_in_background: true,
        ..common::files(common::options())
    }
}

/// `KEYS` keys from `from`, in one commit and one flush.
fn load(db: &mut Db, from: u32, value: &[u8]) {
    for i in from..from + KEYS {
        db.append(&key(i), value);
    }
    db.commit().unwrap();
    db.flush().unwrap();
}

/// Every key from `from` read by a point read and reached by a scan.
fn right(db: &Db, from: u32, values: &[&[u8]], when: &str) {
    for i in (from..from + KEYS).step_by(7) {
        assert_eq!(read_vec(db, &key(i)), values, "{when}: key {i}");
        let mut got = None;
        let mut take = |k: &[u8], _: &[u8]| got = Some(k.to_vec());
        db.scan(&key(i), 1, common::kv(&mut take)).unwrap();
        assert_eq!(got, Some(key(i)), "{when}: the scan from key {i}");
    }
}

fn ords(d: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("ord-"))
        .collect();
    names.sort();
    names
}

/// The indexes written behind, never written, and owed.
fn counts(db: &Db) -> (u64, u64, u64) {
    let w = db.seal_waits();
    (w.ords_behind, w.ords_unwritten, w.ords_owed)
}

/// A flush is answered with its index in memory, which reads go through, and
/// no file of it under any name; the file comes with no further call, the
/// reads go on over it, and the next open composes nothing.
#[test]
fn an_index_is_written_behind_the_flush_and_read_before_and_after() {
    for key_check in [KeyCheck::AtOpen, KeyCheck::AtFirstRead] {
        let opts = Options {
            key_check,
            ..opts()
        };
        let d = scratch("ords-behind");
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.hold_ords_behind(true);
        load(&mut db, 0, b"one");
        wait_for("the landing", || !db.in_flight().0);
        assert_eq!(counts(&db), (0, 0, 1), "{key_check:?}: owed");
        assert_eq!(ords(&d), Vec::<String>::new(), "{key_check:?}: no file");
        right(&db, 0, &[b"one"], "from memory");
        db.hold_ords_behind(false);
        wait_for("the index written", || counts(&db) == (1, 0, 0));
        assert_eq!(ords(&d).len(), 1, "{key_check:?}: {:?}", ords(&d));
        assert!(!ords(&d)[0].ends_with(".tmp"), "{:?}", ords(&d));
        right(&db, 0, &[b"one"], "from its file");
        db.close().unwrap();
        let db = Db::open(&d, opts).unwrap();
        assert_eq!(db.ord_rebuilt(), 0, "{key_check:?}");
        right(&db, 0, &[b"one"], "reopened");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store that dies before its index is written composes it at the open,
/// which owes it as a landing does: no file until the write behind the
/// open, and none composed at the open after that.
#[test]
fn an_index_a_crash_came_before_is_composed_and_written_behind_the_open() {
    for key_check in [KeyCheck::AtOpen, KeyCheck::AtFirstRead] {
        let opts = Options {
            key_check,
            ..opts()
        };
        let d = scratch("ords-crash");
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.hold_ords_behind(true);
        load(&mut db, 0, b"one");
        wait_for("the landing", || !db.in_flight().0);
        db.crash();
        assert_eq!(ords(&d), Vec::<String>::new(), "premise: no index");
        let db = Db::open(&d, opts.clone()).unwrap();
        assert_eq!(db.ord_rebuilt(), 1, "{key_check:?}: composed");
        right(&db, 0, &[b"one"], "composed");
        wait_for("the composed one written", || counts(&db) == (1, 0, 0));
        right(&db, 0, &[b"one"], "its file in place");
        db.crash();
        let db = Db::open(&d, opts).unwrap();
        assert_eq!(db.ord_rebuilt(), 0, "{key_check:?}: read from its file");
        right(&db, 0, &[b"one"], "reopened");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A piece merged away before its index is written never has one written,
/// and a settle leaves every live segment its file and nothing owed.
#[test]
fn an_index_whose_segment_is_merged_away_is_never_written() {
    let d = scratch("ords-merged");
    let mut db = Db::create(&d, opts()).unwrap();
    load(&mut db, 0, b"one");
    db.settle().unwrap();
    let before = counts(&db);
    assert_eq!(before, (1, 0, 0), "premise: the first written");
    // Over the partition's own keys, so that the piece is merged into it.
    load(&mut db, 0, b"two");
    db.settle().unwrap();
    assert_eq!(
        counts(&db),
        (2, 1, 0),
        "the merge's output written and the piece's own never"
    );
    assert_eq!(ords(&d).len(), db.levels().0 + db.levels().1);
    right(&db, 0, &[b"one", b"two"], "merged");
    db.close().unwrap();
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(db.ord_rebuilt(), 0);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What the store holds of indexes with no file behind them.
fn charged(db: &Db) -> u64 {
    let own = db.own_bytes().into_iter().find(|o| o.0 == "indexes owed");
    own.unwrap().1
}

/// An index owed is counted in the memory the store holds, by the bytes of
/// its file, until the file is in the memory's place, where the segment's
/// readers go on over it.
#[test]
fn an_index_owed_is_counted_until_its_file_is_there() {
    let stated = Options {
        memory_budget: Some(64 << 20),
        ..opts()
    };
    for (name, opts) in [("free", opts()), ("stated", stated)] {
        let d = scratch("ords-charge");
        let mut db = Db::create(&d, opts).unwrap();
        db.hold_ords_behind(true);
        load(&mut db, 0, b"one");
        let held = charged(&db);
        assert!(held > 8 * u64::from(KEYS), "{name}: {held}");
        db.hold_ords_behind(false);
        wait_for("the index written", || counts(&db) == (1, 0, 0));
        assert_eq!(charged(&db), 0, "{name}: a file's pages");
        let file = std::fs::metadata(d.join(&ords(&d)[0])).unwrap().len();
        assert_eq!(held, file, "{name}: counted by the file's bytes");
        right(&db, 0, &[b"one"], name);
        db.hold_ords_behind(true);
        load(&mut db, KEYS, b"two");
        assert!(charged(&db) > 0, "{name}: owed");
        db.hold_ords_behind(false);
        db.settle().unwrap();
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Between two indexes the segment work reads what it was handed: with two
/// owed and the first on its way, a job handed meanwhile is taken before the
/// second is begun.
#[test]
fn a_job_waits_for_one_index_at_the_most() {
    let d = scratch("ords-between");
    let mut db = Db::create(&d, opts()).unwrap();
    db.hold_ords_behind(true);
    for from in [0, KEYS] {
        for i in from..from + KEYS {
            db.append(&key(i), b"one");
        }
        db.commit().unwrap();
        db.seal().unwrap();
        wait_for("the landing", || !db.in_flight().0);
    }
    wait_for("both owed", || counts(&db) == (0, 0, 2));
    let owed = std::time::Instant::now();
    wait_for("both late", || owed.elapsed() > LATE);
    wait_for("one begun", || db.seal_waits().ords_held > 0);
    let paused = db.pause_asked().unwrap();
    db.hold_ords_behind(false);
    let paused = paused().unwrap();
    assert_eq!(counts(&db), (1, 0, 1), "the job taken between the two");
    drop(paused);
    wait_for("the other", || counts(&db) == (2, 0, 0));
    for from in [0, KEYS] {
        right(&db, from, &[b"one"], "both written");
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// No index is written in the first ten milliseconds behind a flush's
/// answer, which the caller has to itself.
#[test]
fn an_index_is_written_a_moment_behind_the_answer() {
    let d = scratch("ords-moment");
    let mut db = Db::create(&d, opts()).unwrap();
    for n in 0..20 {
        wait_for("nothing owed", || counts(&db).2 == 0);
        db.append(&key(n), b"one");
        db.commit().unwrap();
        let before = counts(&db).0;
        // From ahead of the flush, so that a slow machine asks nothing.
        let asked = std::time::Instant::now();
        db.flush().unwrap();
        loop {
            let now = counts(&db).0;
            if asked.elapsed() >= std::time::Duration::from_millis(10) {
                break;
            }
            assert_eq!(now, before, "flush {n}: {:?}", asked.elapsed());
            std::thread::yield_now();
        }
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The least that an index is owed with no flush behind its landing.
const LATE: std::time::Duration = std::time::Duration::from_secs(1);

/// A seal with no flush behind it has its index written a second later, on
/// the segment work's own look, though the writer commits all the while.
#[test]
fn an_index_no_flush_asks_for_is_written_while_the_writer_writes() {
    let d = scratch("ords-late");
    let mut db = Db::create(&d, opts()).unwrap();
    // A flush answered before it says nothing of an index owed since.
    load(&mut db, KEYS, b"one");
    wait_for("the flush's own", || counts(&db) == (1, 0, 0));
    for i in 0..KEYS {
        db.append(&key(i), b"one");
    }
    db.commit().unwrap();
    let handed = std::time::Instant::now();
    db.seal().unwrap();
    let mut i = 0;
    while counts(&db).0 == 1 {
        assert!(handed.elapsed().as_secs() < 60, "never written");
        db.append(b"z", b"more");
        db.commit().unwrap();
        i += 1;
    }
    assert!(handed.elapsed() >= LATE, "ahead of its time");
    assert!(i > 1, "premise: the writer wrote on: {i}");
    right(&db, 0, &[b"one"], "a second later");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The index of a seal that is still landing is nobody's to let go: a look
/// that runs ahead of the hand-off, with the index owed for longer than one
/// is, leaves it to the landing, which composes nothing again.
#[test]
fn an_index_of_a_seal_the_segment_work_has_not_taken_is_kept() {
    let d = scratch("ords-ahead");
    let mut db = Db::create(&d, opts()).unwrap();
    for i in 0..KEYS {
        db.append(&key(i), b"one");
    }
    db.commit().unwrap();
    let h = db.reader().unwrap();
    let held = h.idle_counts().held;
    db.hold_idle_sleep(true);
    wait_for("the turn held", || h.idle_counts().held > held);
    db.seal().unwrap();
    wait_for("the index owed", || counts(&db).2 == 1);
    let owed = std::time::Instant::now();
    wait_for("a second and more", || owed.elapsed() > LATE + LATE / 5);
    assert_eq!(counts(&db), (0, 0, 1));
    // The first write of one comes behind the landing and not ahead of it.
    db.hold_ords_behind(true);
    db.hold_idle_sleep(false);
    wait_for("an index begun", || db.seal_waits().ords_held > 0);
    assert!(!db.in_flight().0, "begun ahead of its segment's landing");
    db.hold_ords_behind(false);
    wait_for("the index written", || counts(&db) == (1, 0, 0));
    right(&db, 0, &[b"one"], "landed");
    drop(h);
    db.close().unwrap();
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(db.ord_rebuilt(), 0);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A settle, a checkpoint and the close write what is owed, of a seal with no
/// flush behind it as well, whose time has not come.
#[test]
fn a_settle_a_checkpoint_and_a_close_write_what_is_owed() {
    for by in ["settle", "checkpoint", "close", "drop"] {
        let (d, c) = (scratch("ords-ends"), common::scratch_name("ords-ends-to"));
        let mut db = Db::create(&d, opts()).unwrap();
        for i in 0..KEYS {
            db.append(&key(i), b"one");
        }
        db.commit().unwrap();
        // A drop names no seal it finds in flight.
        match by {
            "drop" => db.flush().unwrap(),
            _ => db.seal().unwrap(),
        }
        match by {
            "settle" => db.settle().unwrap(),
            "checkpoint" => {
                db.checkpoint(&c).unwrap();
            }
            _ => {}
        }
        if by == "close" {
            db.close().unwrap();
        } else if by == "drop" {
            drop(db);
        } else {
            assert_eq!(counts(&db), (1, 0, 0), "{by}");
            db.crash();
        }
        assert_eq!(ords(&d).len(), 1, "{by}: {:?}", ords(&d));
        let db = Db::open(&d, opts()).unwrap();
        assert_eq!(db.ord_rebuilt(), 0, "{by}");
        right(&db, 0, &[b"one"], by);
        drop(db);
        for d in [&d, &c] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// While a merge is under way, what a flush owed waits for it, since the
/// merge may take the segment and the write with it, but for no longer than
/// an index is owed at all.
#[test]
fn an_index_waits_for_a_merge_and_no_longer_than_a_second() {
    let d = scratch("ords-beside");
    let opts = Options {
        partition_on_flush: false,
        l0_trigger: 1,
        ..opts()
    };
    let mut db = Db::create(&d, opts).unwrap();
    load(&mut db, 0, b"one");
    db.settle().unwrap();
    let before = counts(&db);
    db.hold_merge_start(true);
    let flushed = std::time::Instant::now();
    load(&mut db, 0, b"two");
    wait_for("the landing", || !db.in_flight().0);
    wait_for("the merge", || db.in_flight().1);
    while flushed.elapsed() < LATE / 2 {
        let now = counts(&db);
        // Read first, so that a slow machine asks nothing.
        if flushed.elapsed() < LATE {
            assert_eq!(now, (before.0, before.1, 1), "beside the merge");
        }
        std::thread::yield_now();
    }
    wait_for("the index late", || {
        counts(&db) == (before.0 + 1, before.1, 0)
    });
    assert!(db.in_flight().1, "premise: the merge stands");
    db.hold_merge_start(false);
    db.settle().unwrap();
    // The merge's own was written at its landing: a settle waits for it.
    assert_eq!(counts(&db), (before.0 + 1, before.1, 0));
    assert_eq!(ords(&d).len(), db.levels().0 + db.levels().1);
    right(&db, 0, &[b"one", b"two"], "merged");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// Where the store cannot write them behind, or is told not to, each is
/// written at its landing: the option off, `KeyCheck::Never`, the segment
/// work inline, and a store kept in one file.
#[test]
fn an_index_is_written_at_its_landing_where_it_is_not_written_behind() {
    let arms = [
        (
            "off",
            Options {
                ords_behind: false,
                ..opts()
            },
        ),
        (
            "never",
            Options {
                key_check: KeyCheck::Never,
                ..opts()
            },
        ),
        (
            "inline",
            Options {
                publish_in_background: false,
                ..opts()
            },
        ),
        (
            "one file",
            Options {
                one_file: true,
                ..opts()
            },
        ),
    ];
    for (name, opts) in arms {
        let d = scratch("ords-landed");
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.hold_ords_behind(true);
        load(&mut db, 0, b"one");
        wait_for("the landing", || !db.in_flight().0);
        assert_eq!(counts(&db), (0, 0, 0), "{name}");
        if !opts.one_file {
            assert_eq!(ords(&d).len(), 1, "{name}: {:?}", ords(&d));
        }
        right(&db, 0, &[b"one"], name);
        db.hold_ords_behind(false);
        db.close().unwrap();
        let db = Db::open(&d, opts).unwrap();
        assert_eq!(db.ord_rebuilt(), 0, "{name}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A checkpoint answers for itself: a failure of the segment work's that came to
/// wait while the checkpoint was made is the next commit's, once, and the copy
/// that was made stands whole.
#[test]
fn a_checkpoint_that_was_made_leaves_anothers_failure_to_the_next_commit() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let root = scratch("ords-ckpt-told");
    std::fs::create_dir_all(&root).unwrap();
    let (d, c) = (root.join("store"), root.join("copy"));
    // Before the store is made: it goes on making files beside its commits.
    let s = cutfs::watch(&[&root]);
    let mut db = Db::create(&d, opts()).unwrap();
    load(&mut db, 0, b"one");
    let (h, why) = (db.reader().unwrap(), "a merge met a damaged segment");
    let posted = std::sync::Arc::new(AtomicBool::new(false));
    let once = posted.clone();
    s.fault(Box::new(move |_, p| {
        let copying = p.to_string_lossy().contains("checkpoint-tmp");
        if copying && !once.swap(true, SeqCst) {
            h.put_segment_work_err(why);
        }
        None
    }));
    let made = db.checkpoint(&c);
    s.fault(Box::new(|_, _| None));
    assert!(
        posted.load(SeqCst),
        "premise: it came while the copy was made"
    );
    made.expect("the checkpoint was made");
    let e = db.commit().expect_err("the merge's failure");
    assert!(e.to_string().contains(why), "{e}");
    db.commit().expect("told once");
    let copy = Db::open(&c, opts()).unwrap();
    right(&copy, 0, &[b"one"], "the copy");
    drop((copy, db, s));
    let _ = std::fs::remove_dir_all(&root);
}

/// A checkpoint made with indexes owed has them all: its open composes none.
#[test]
fn a_checkpoint_has_the_indexes_the_store_owed() {
    let (d, c) = (scratch("ords-ckpt"), common::scratch_name("ords-ckpt-to"));
    let mut db = Db::create(&d, opts()).unwrap();
    load(&mut db, 0, b"one");
    db.checkpoint(&c).unwrap();
    assert_eq!(counts(&db).2, 0, "nothing owed");
    drop(db);
    let db = Db::open(&c, opts()).unwrap();
    assert_eq!(db.ord_rebuilt(), 0);
    right(&db, 0, &[b"one"], "the checkpoint");
    drop(db);
    for d in [d, c] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A merge's index refused a step that is no sync is let go: nobody is told,
/// commits go on, reads go through the memory, nothing of its file is left,
/// and the next open composes it. A failed sync of it is kept, as every
/// failed sync is.
#[test]
fn a_merges_index_refused_a_step_is_let_go_and_a_failed_sync_of_it_kept() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    let steps = [
        ("create", libc::EMFILE, true),
        ("write", libc::EIO, true),
        ("rename", libc::EIO, true),
        ("fsync", libc::EIO, false),
    ];
    for (step, code, goes) in steps {
        let what = format!("{step} answers {code}");
        let d = scratch("ords-spare");
        let s = cutfs::watch(&[&d]);
        let mk = || Options {
            // Past what a seal alone begins: the merge is the flush's own.
            l0_trigger: 8,
            partition_on_flush: true,
            sync: supdb::SyncPolicy::Always,
            ..opts()
        };
        let mut db = Db::create(&d, mk()).unwrap();
        load(&mut db, 0, b"one");
        db.settle().unwrap();
        db.hold_ords_behind(true);
        load(&mut db, 0, b"two");
        let w = db.seal_waits();
        assert_eq!((w.ords_owed, w.merges), (1, 1), "premise, {what}: {w:?}");
        let hits = std::sync::Arc::new(AtomicU64::new(0));
        let hit = hits.clone();
        s.fault(Box::new(move |w: &str, p: &Path| {
            let of = p.file_name()?.to_str()?.starts_with("ord-");
            (of && (w == step || step == "write" && w.contains(step) && w != "writeback")).then(
                || {
                    hit.fetch_add(1, SeqCst);
                    code
                },
            )
        }));
        db.hold_ords_behind(false);
        wait_for("the step refused", || hits.load(SeqCst) > 0);
        if goes {
            wait_for("the index let go", || db.seal_waits().ords_refused == 1);
            s.fault(Box::new(|_, _| None));
            db.append(b"later", b"on");
            db.commit().unwrap_or_else(|e| panic!("{what}: {e}"));
            db.sync().unwrap_or_else(|e| panic!("{what}: {e}"));
            right(&db, 0, &[b"one", b"two"], &what);
            let left = ords(&d);
            assert!(
                !left.iter().any(|n| n.ends_with(".tmp")),
                "{what}: {left:?}"
            );
            db.close().unwrap_or_else(|e| panic!("{what}: {e}"));
        } else {
            let mut n = 0;
            wait_for("the failure told", || {
                n += 1;
                db.append(&key(KEYS + n), b"late");
                db.commit().is_err()
            });
            s.fault(Box::new(|_, _| None));
            assert!(db.commit().is_err() && db.sync().is_err(), "{what}: kept");
            assert!(db.flush().is_err(), "{what}: kept");
            right(&db, 0, &[b"one", b"two"], &what);
            drop(db);
        }
        drop(s);
        let db = Db::open(&d, mk()).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert!(db.ord_rebuilt() > 0, "{what}");
        right(&db, 0, &[b"one", b"two"], &what);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// An index a seal owes that no flush followed is written with no call after
/// it, a second later, by a store that was asleep before the seal.
#[test]
fn an_index_no_flush_follows_is_written_at_rest() {
    let d = scratch("ords-rest");
    let mut db = Db::create(&d, opts()).unwrap();
    wait_for("the store asleep", || db.idle_counts().sleeps > 0);
    for i in 0..KEYS {
        db.append(&key(i), b"one");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    wait_for("the index written", || counts(&db) == (1, 0, 0));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A merge that fails past its first output leaves none of its indexes owed,
/// and the settle that makes it again writes them at its landing.
#[test]
fn a_failed_merges_indexes_are_owed_no_longer() {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    let d = scratch("ords-merge-fails");
    let s = cutfs::watch(&[&d]);
    let opts = Options {
        partition_on_flush: true,
        l0_trigger: 8,
        partition_bytes: Some(64 << 10),
        ..opts()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let long = [b'v'; 200];
    load(&mut db, 0, &long);
    db.settle().unwrap();
    // From the merge's second index on, which it owes too, so that the
    // first is owed: no output has room.
    let made = std::sync::Arc::new(AtomicU64::new(0));
    s.fault(Box::new({
        let made = made.clone();
        move |w: &str, p: &Path| {
            let name = p.file_name()?.to_str()?;
            let out = name.starts_with("par-") || name.starts_with("compact-");
            (out && w == "create" && made.fetch_add(1, SeqCst) > 1).then_some(libc::ENOSPC)
        }
    }));
    for i in 0..KEYS {
        db.append(&key(i), &long);
    }
    db.commit().unwrap();
    assert!(db.flush().is_err(), "premise: the merge had no room");
    assert!(made.load(SeqCst) > 2, "premise");
    s.fault(Box::new(|_, _| None));
    let (behind, merges) = (counts(&db).0, db.seal_waits().merges);
    db.settle().unwrap();
    let w = db.seal_waits();
    assert_eq!(w.merges, merges + 1, "premise: made again by the settle");
    let outputs = ords(&d).len() as u64;
    assert!(outputs > 2, "premise: {outputs}");
    // The piece's own may have been written ahead of the settle.
    assert_eq!(w.ords_owed, 0, "{w:?}");
    assert!(w.ords_behind <= behind + 1, "{behind}, then {w:?}");
    assert_eq!(ords(&d).len(), db.levels().0 + db.levels().1);
    right(&db, 0, &[&long, &long], "merged");
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// An index an open writes again for the facts it lacks is the one its
/// segment reads from then on: the file it stood in is let go.
#[cfg(not(supdb_emulated))]
#[test]
fn an_index_written_again_behind_an_open_is_the_one_read() {
    let d = scratch("ords-again");
    let at = |key_check| Options {
        key_check,
        direct_ingest: false,
        promote: false,
        flush_schedules: false,
        partition_on_flush: false,
        ..opts()
    };
    let mut db = Db::create(&d, at(KeyCheck::AtOpen)).unwrap();
    load(&mut db, 0, b"one");
    db.close().unwrap();
    let of = |n: &String| std::fs::read(d.join(n)).unwrap();
    let was: Vec<_> = ords(&d).iter().map(of).collect();
    let db = Db::open(&d, at(KeyCheck::AtFirstRead)).unwrap();
    wait_for("the index written", || counts(&db) == (1, 0, 0));
    let now: Vec<_> = ords(&d).iter().map(of).collect();
    assert!(now[0].len() > was[0].len(), "premise: with its facts");
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let of = |l: &&str| l.contains(d.to_str().unwrap()) && l.contains(".oidx");
    let maps: Vec<&str> = maps.lines().filter(of).collect();
    assert!(!maps.is_empty(), "premise: read from the file");
    assert!(!maps.iter().any(|l| l.contains("(deleted)")), "{maps:#?}");
    right(&db, 0, &[b"one"], "with its facts");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
