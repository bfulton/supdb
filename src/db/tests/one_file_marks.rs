use super::*;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:06}").into_bytes()
}

/// A merge's output parked inside its sync, the sync of the data file
/// through the output's own description, opened when the output was
/// made (`One::hook_mid_sync`).
struct Parked {
    go: Arc<AtomicBool>,
    one: Arc<onefile::One>,
}

impl Parked {
    fn release(&self) {
        self.go.store(true, AtomicOrdering::Release);
    }
}

impl Drop for Parked {
    fn drop(&mut self) {
        self.release();
        self.one.hook_mid_sync(None);
    }
}

/// A store kept in one file of one partition over 400,000 keys and two
/// pieces over keys it holds, whose merge is parked in the first sync of
/// its output; `before` runs with the merge held at its start. Nothing
/// else syncs a file of the store's own until it returns: no form is
/// built, whose file's sync would hear a failure of the data file's before
/// the merge's does, and no seal is made for want of memory.
fn merge_parked(
    tag: &str,
    before: impl FnOnce(&mut Db),
) -> (Db, PathBuf, Options, Parked, BTreeMap<Vec<u8>, Vec<u8>>) {
    let d = std::env::temp_dir().join(format!("supdb-next-one-marks-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let opts = Options {
        one_file: true,
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 20),
        l0_trigger: 2,
        // The merge parked is the partition's, for twenty keys of it.
        fold_share: 0,
        zpages: ZPages::Off,
        memory_budget: Some(table_ends::ROOM),
        ..Options::default()
    };
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    assert!(
        db.stats().one.is_some(),
        "{tag}: premise: the store is kept in one file"
    );
    for k in 0..400_000 {
        db.append(&key(k), b"p");
        model.insert(key(k), b"p".to_vec());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "{tag}: one partition over every key");
    db.hold_merge_start(true);
    for base in [1000u32, 2000] {
        for i in 0..10 {
            db.append(&key(base + i), b"a");
            model.insert(key(base + i), b"a".to_vec());
        }
        db.commit().unwrap();
        db.seal().unwrap();
        crate::bytes::wait_for("the seal's landing", || !db.in_flight().0);
    }
    crate::bytes::wait_for("the merge's start", || db.in_flight().1);
    before(&mut db);
    let one = vault::one_under(&d).expect("the store's table");
    let armed = Arc::new(AtomicBool::new(true));
    let parked = Arc::new(AtomicBool::new(false));
    let go = Arc::new(AtomicBool::new(false));
    {
        let (armed, parked, go) = (armed.clone(), parked.clone(), go.clone());
        one.hook_mid_sync(Some(Arc::new(move || {
            if armed.swap(false, AtomicOrdering::AcqRel) {
                parked.store(true, AtomicOrdering::Release);
                while !go.load(AtomicOrdering::Acquire) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        })));
    }
    let p = Parked { go, one };
    db.hold_merge_start(false);
    crate::bytes::wait_for("the merge's output at its sync", || {
        parked.load(AtomicOrdering::Acquire)
    });
    (db, d, opts, p, model)
}

/// Every key of `model` read back, by point read.
fn reads(db: &Db, model: &BTreeMap<Vec<u8>, Vec<u8>>, what: &str) {
    for (k, v) in model {
        let mut got = Vec::new();
        db.read_all(k, |x: &[u8]| got.push(x.to_vec())).unwrap();
        assert_eq!(
            got.last(),
            Some(v),
            "{what}: {}",
            String::from_utf8_lossy(k)
        );
    }
}

/// The store reopened as a kill leaves it, read whole, and a seal made
/// and landed there: a description opened after the marks made before
/// it hears none of them (`onefile::ExtFile`'s `heard`, read at its
/// open).
fn reopened(db: Db, d: &Path, opts: &Options, model: &mut BTreeMap<Vec<u8>, Vec<u8>>, tag: &str) {
    drop(db);
    let mut db = Db::open(d, opts.clone()).expect("the store opens");
    reads(&db, model, &format!("{tag}: reopened"));
    for i in 0..10 {
        db.append(&key(4000 + i), b"d");
        model.insert(key(4000 + i), b"d".to_vec());
    }
    db.commit().unwrap();
    db.flush()
        .unwrap_or_else(|e| panic!("{tag}: a seal after the reopen heard a mark made before: {e}"));
    db.settle().unwrap();
    reads(&db, model, &format!("{tag}: after a seal past the reopen"));
    drop(db);
    let _ = std::fs::remove_dir_all(d);
}

/// A seal whose sync of the data file fails while a merge's output,
/// its description opened before the failure, is inside its own sync:
/// the kernel reports the error to every description of the file open
/// when it recorded it, and so the merge's sync fails too. The failed
/// seal stops the queue, which holds the finished merge, landed or not,
/// for good (`seal_between_phases`, `join_merge` never reached): the
/// first commit answers the seal's failure, the sync answers `Ok` over
/// the log that holds the failed seal's commits, every flush and settle
/// answers the stop, and the store a kill leaves reopens whole, naming
/// neither the failed seal's segment nor the merge's output.
#[test]
fn a_merge_beside_a_seal_whose_data_file_sync_failed_hears_it_at_its_own() {
    let mut third = BTreeMap::new();
    let (mut db, d, opts, p, mut model) = merge_parked("seal", |db| {
        db.hold_seal_durable(true);
        let segs = db.segments();
        for i in 0..10 {
            db.append(&key(3000 + i), b"c");
            third.insert(key(3000 + i), b"c".to_vec());
        }
        db.commit().unwrap();
        db.seal().unwrap();
        crate::bytes::wait_past("the third seal's freeze", segs as u64, || {
            db.segments() as u64
        });
    });
    model.extend(third);
    let heard = p.one.heard();
    db.fail_next_one_sync(true);
    db.hold_seal_durable(false);
    crate::bytes::wait_for("the queue's stop", || db.seals_wedged());
    assert!(
        !db.one_sync_fault_pending(),
        "premise: the seal's sync took the failure, the merge parked in its own"
    );
    assert_eq!(
        p.one.heard(),
        heard,
        "premise: nothing heard before the merge's sync goes on"
    );
    p.release();
    crate::bytes::wait_past(
        "the merge's sync hearing of the seal's failure",
        heard,
        || p.one.heard(),
    );
    assert_eq!(
        db.levels(),
        (1, 3),
        "the failed seal's piece is published and named by no manifest"
    );
    let e = db
        .commit()
        .expect_err("the first commit answers the seal's failure");
    assert!(
        e.to_string().contains("the data file's fdatasync failed"),
        "the seal's failure: {e}"
    );
    // Kept (`Db::lost`): every call after it answers it.
    for (what, r) in [
        ("a commit after", db.commit()),
        ("a sync", db.sync()),
        ("a flush", db.flush()),
        ("a settle", db.settle()),
    ] {
        let e = r.expect_err(what);
        assert!(
            e.to_string().contains(KEPT_PREFIX) && e.to_string().contains("fdatasync failed"),
            "{what} answers the kept failure: {e}"
        );
    }
    reads(&db, &model, "after the failure");
    drop(p);
    reopened(db, &d, &opts, &mut model, "seal");
}

/// A sync of the data file through another description that fails --
/// the table's own, which syncs the files that rode -- while a merge's
/// output, its description opened before, is inside its own sync: the
/// error is the data file's and may be any of its pages, the merge's
/// among them, so the merge's sync fails too and its outputs are named
/// by no manifest. A failed sync is kept (`Db::lost`), a merge's as a
/// seal's: the queue stops, the first commit answers the merge's
/// failure and every call after it does, no merge lands, and the store
/// a kill leaves reopens whole. Once nothing stopped, and a merge landed
/// at the next settle.
#[test]
fn a_merge_hears_a_failed_sync_of_the_data_file_through_another_description() {
    let (mut db, d, opts, p, mut model) = merge_parked("other", |_| {});
    let one = vault::one_under(&d).expect("the store's table");
    let heard = p.one.heard();
    one.fail_next_sync(false);
    one.sync().expect_err("premise: the table's sync failed");
    assert_eq!(
        p.one.heard(),
        heard,
        "premise: nothing heard before the merge's sync goes on"
    );
    p.release();
    crate::bytes::wait_for("the merge's end", || !db.in_flight().1);
    // The count falls where the segment work takes the merge up, before
    // it has the thread's answer (`Maint::join_merge`): a commit between
    // the two answered `Ok`, once in a gate, and every run with that
    // join held there. What the commit below reads is the answer left
    // for the writer.
    crate::bytes::wait_for("the merge's failure left for the writer", || {
        !db.shared.maint_err.load(AtomicOrdering::Acquire).is_null()
    });
    assert!(
        p.one.heard() > heard,
        "the merge's sync heard the table's failure"
    );
    assert!(db.seals_wedged(), "a merge's failed sync stops the queue");
    for (what, r) in [
        ("the first commit", db.commit()),
        ("a commit after", db.commit()),
        ("a sync", db.sync()),
        ("a flush", db.flush()),
        ("a settle", db.settle()),
    ] {
        let e = r.expect_err(what);
        assert!(
            e.to_string().contains(KEPT_PREFIX)
                && e.to_string().contains(KEPT_SYNC)
                && e.to_string().contains("compact finish"),
            "{what} answers the merge's kept failure: {e}"
        );
    }
    assert_eq!(
        db.levels(),
        (1, 2),
        "the merge's inputs stand, its outputs named by none"
    );
    reads(&db, &model, "after the failure");
    drop(p);
    reopened(db, &d, &opts, &mut model, "other");
}
