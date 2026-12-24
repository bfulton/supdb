//! What the writer pays at an operation's end while something retired waits
//! for a pin that stands (`Readers::blocks`).

use super::*;

const LANDINGS: usize = 40;

fn store(name: &str) -> (PathBuf, Db) {
    let d = std::env::temp_dir().join(format!("supdb-next-held-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    // The segment work inline: no other thread sweeps.
    let opts = Options {
        publish_in_background: false,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    land(&mut db, 1);
    (d, db)
}

fn land(db: &mut Db, times: usize) {
    for n in 0..times {
        db.put(format!("k{:04}", n % 16).as_bytes(), b"v");
        db.commit().unwrap();
        db.flush().unwrap();
    }
}

fn warm(db: &mut Db) {
    for i in 0..50u32 {
        db.put(format!("w{i:04}").as_bytes(), b"v");
    }
}

/// The sweeps that were no publish's: a publish retires one state and sweeps
/// once, and nothing is freed while the pin stands.
fn sweeps(db: &Db) -> i64 {
    let r = &db.shared.retired;
    r.asks.load(AtomicOrdering::SeqCst) as i64 - r.len() as i64
}

/// Under a snapshot no write walks the states that wait for it, which are as
/// many as the publishes since it was taken; its release frees them all.
#[test]
fn a_write_under_a_held_snapshot_walks_no_list_of_what_it_holds() {
    let (d, mut db) = store("snapshot");
    let r = db.reader().unwrap();
    r.snapshot();
    land(&mut db, LANDINGS);
    let held = db.shared.retired.len();
    assert!(held >= LANDINGS, "premise: {held} states wait");
    // The first writes past a landing publish, and their ends find the pin.
    warm(&mut db);
    let held = db.shared.retired.len();
    let (before, hits) = (sweeps(&db), db.sweep_shortcuts());
    for i in 0..200u32 {
        db.put(format!("w{i:04}").as_bytes(), b"v");
    }
    assert_eq!(sweeps(&db), before, "a put swept what the snapshot holds");
    assert!(
        db.sweep_shortcuts() >= hits + 200,
        "premise: the puts asked"
    );
    assert!(db.shared.retired.len() >= held);
    drop(r);
    assert_eq!(db.shared.retired.len(), 0, "the release frees them");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A read's pin is no snapshot's: its end sweeps nothing, and the writer's
/// next operation past it does.
#[test]
fn a_write_after_the_read_that_held_them_frees_what_waited() {
    let (d, mut db) = store("read");
    let r = db.reader().unwrap();
    let mut held = 0;
    r.scan(b"", 1, |_, _| {
        land(&mut db, LANDINGS);
        held = db.shared.retired.len();
        warm(&mut db);
        let before = sweeps(&db);
        warm(&mut db);
        assert_eq!(sweeps(&db), before, "a put swept what the read holds");
    })
    .unwrap();
    assert!(held >= LANDINGS, "premise: {held} states wait");
    assert!(
        db.shared.retired.len() >= held,
        "premise: the read's end swept nothing"
    );
    db.put(b"x", b"v");
    assert_eq!(db.shared.retired.len(), 0, "the write past the read's end");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// And so the form files that wait for a pin: the sweep of theirs is left out
/// while the pin stands, and made once it has gone.
#[test]
fn a_form_file_a_snapshot_holds_is_swept_once_the_snapshot_goes() {
    let d = std::env::temp_dir().join(format!("supdb-next-held-form-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let opts = Options {
        publish_in_background: false,
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        zpages_eager: true,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for i in 0..20_000u32 {
        db.append(format!("k{i:06}").as_bytes(), &[b'v'; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.zpages_settle().unwrap();
    let r = db.reader().unwrap();
    r.snapshot();
    let shared = db.shared.clone();
    {
        let _op = db.op();
        let seg = db.segs().iter().find(|s| s.z.get().is_some());
        let seg = seg.expect("premise: a form file is attached").clone();
        let _ = z_retire_cell(&shared, &db.dir, &seg);
    }
    let list = &shared.retired_z;
    assert_eq!(list.len(), 1, "premise: the snapshot holds it");
    db.sweep_retired_z();
    let asks = list.asks.load(AtomicOrdering::SeqCst);
    for _ in 0..100 {
        db.sweep_retired_z();
    }
    assert_eq!(list.asks.load(AtomicOrdering::SeqCst), asks, "swept");
    drop(r);
    db.sweep_retired_z();
    assert_eq!(list.len(), 0);
    drop(shared);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A sweep beside another has a part of the list, and its lowest tag is not the
/// list's: it says none, so that no operation's end takes a pin above the
/// other's item for one that holds the whole list (`RetireList::kept`).
#[test]
fn a_sweep_beside_another_says_no_lowest_tag() {
    let list = RetireList::<u64>::new();
    let kept = || list.kept.load(AtomicOrdering::SeqCst);
    list.push(9, 0);
    let mut said = Vec::new();
    list.sweep(|_| {
        said.push(kept());
        if said.len() == 1 {
            // Another thread's push and sweep, with this one's part in hand.
            list.push(5, 0);
            list.sweep(|_| 0);
            assert_eq!(kept(), 5, "premise: the other sweep kept its item");
        }
        0
    });
    assert_eq!(said, [0, 0], "a part's lowest tag said for the list's");
    assert_eq!(kept(), 5, "alone again, the whole list's");
}
