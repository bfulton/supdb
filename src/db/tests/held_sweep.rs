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
        db.shared.await_owed_landing();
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

/// What waits for a held snapshot is what it reads: forty landings under one
/// leave no more waiting than the first few did, and a write's end reads no
/// more than that (`Pins::holds`). Its release frees them all.
#[test]
fn landings_under_a_held_snapshot_leave_a_few_states_waiting() {
    const MOST: usize = 4;
    let (d, mut db) = store("snapshot");
    let r = db.reader().unwrap();
    r.snapshot();
    for n in 0..LANDINGS {
        land(&mut db, 1);
        let held = db.shared.retired.len();
        assert!((1..=MOST).contains(&held), "landing {n}: {held} wait");
    }
    // The first writes past a landing publish, and their ends find the pin.
    warm(&mut db);
    let held = db.shared.retired.len();
    assert!((1..=MOST).contains(&held), "{held} wait");
    let read = SWEPT_READ.with(|n| n.get());
    for i in 0..200u32 {
        db.put(format!("w{i:04}").as_bytes(), b"v");
    }
    let read = SWEPT_READ.with(|n| n.get()) - read;
    assert!(read <= 201 * MOST as u64, "200 puts read {read} items");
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

/// And so the form files that wait for a snapshot's pin: a sweep of theirs is
/// answered by that pin, with no walk of the reader table, while it stands,
/// and frees them once it has gone.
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
    let walks = db.sweep_walks();
    for _ in 0..100 {
        db.sweep_retired_z();
    }
    assert_eq!(db.sweep_walks(), walks, "the reader table walked");
    assert_eq!(list.len(), 1);
    drop(r);
    db.sweep_retired_z();
    assert_eq!(list.len(), 0);
    drop(shared);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A sweep beside another has a part of the list, and the pin that holds its
/// part is not one that holds the list: it says none, so that no operation's
/// end takes that pin for one that keeps the other's item too
/// (`RetireList::kept_by`).
#[test]
fn a_sweep_beside_another_says_no_pin_that_holds_the_list() {
    /// Two pins with no end, slot 0's at epoch 7 and slot 1's at 3, of which
    /// the first sweep finds the later one alone, with another thread's push
    /// and sweep made while it has its part in hand.
    struct Two<'a> {
        list: &'a RetireList<u64>,
        asked: std::cell::Cell<usize>,
        said: std::cell::RefCell<Vec<usize>>,
    }
    impl PinTable for Two<'_> {
        fn stands(&self, by: usize, at: u64, _born: u64) -> bool {
            let said = self.list.kept_by.load(AtomicOrdering::SeqCst);
            self.said.borrow_mut().push(said);
            [(0, 7), (1, 3)].contains(&(by, at))
        }
        fn pins_for(&self, _lowest: u64) -> Pins {
            self.asked.set(self.asked.get() + 1);
            if self.asked.get() > 1 {
                return Pins::open(3, 1);
            }
            self.list.push(0, 5, 0);
            self.list.sweep(self);
            let kept = self.list.kept_by.load(AtomicOrdering::SeqCst);
            assert_eq!(kept, 1, "premise: the other sweep kept its item");
            Pins::open(7, 0)
        }
    }
    let list = RetireList::<u64>::new();
    list.push(0, 9, 0);
    let pins = Two {
        list: &list,
        asked: std::cell::Cell::new(0),
        said: Default::default(),
    };
    list.sweep(&pins);
    assert_eq!(pins.asked.get(), 2, "premise: one sweep inside the other");
    assert!(
        !pins.said.borrow().contains(&0),
        "a part's pin said for the list's: {:?}",
        pins.said.borrow()
    );
    let kept = list.kept_by.load(AtomicOrdering::SeqCst);
    assert_eq!(kept, 1, "alone again, the pin that holds the whole list");
    assert_eq!(list.len(), 2);
}
