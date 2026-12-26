//! A segment's ordered index written behind its landing
//! (`Options::ords_behind`): when its file comes, what reads meanwhile, and
//! where every index is written at its landing as before.
#![cfg(target_os = "linux")]

use std::path::Path;
use supdb::{Db, KeyCheck, Options};

mod common;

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

/// The least that an index is owed with no flush behind its landing.
const LATE: std::time::Duration = std::time::Duration::from_secs(1);

/// A seal with no flush behind it has its index written a second later, on
/// the segment work's own look, though the writer commits all the while.
#[test]
fn an_index_no_flush_asks_for_is_written_while_the_writer_writes() {
    let d = scratch("ords-late");
    let mut db = Db::create(&d, opts()).unwrap();
    for i in 0..KEYS {
        db.append(&key(i), b"one");
    }
    db.commit().unwrap();
    let handed = std::time::Instant::now();
    db.seal().unwrap();
    let mut i = 0;
    while counts(&db).0 == 0 {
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
    db.hold_idle_sleep(false);
    wait_for("the index written", || counts(&db) == (1, 0, 0));
    right(&db, 0, &[b"one"], "landed");
    drop(h);
    db.close().unwrap();
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(db.ord_rebuilt(), 0);
    drop(db);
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
