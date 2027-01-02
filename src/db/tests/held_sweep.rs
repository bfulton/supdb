//! What the writer pays at an operation's end while something retired waits
//! for a pin that stands (`Readers::blocks`).

use super::state::{kept_list, kept_pin, KEPT_BY_NONE};
use super::*;

const LANDINGS: usize = 40;

fn store(name: &str) -> (PathBuf, Db) {
    let d = crate::scratch::path(&format!("held-{name}"));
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
    let d = crate::scratch::path("held-form");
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

/// The slot of the pin a list says keeps it (`RetireList::kept_by`).
fn kept_slot(list: &RetireList<u64>) -> u64 {
    list.kept_by.load(AtomicOrdering::SeqCst) & 0xffff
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
        said: std::cell::RefCell<Vec<u64>>,
    }
    impl PinTable for Two<'_> {
        fn stands(&self, by: usize, at: u64, _born: u64) -> bool {
            let said = kept_slot(self.list);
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
            let kept = kept_slot(self.list);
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
    let kept = kept_slot(&list);
    assert_eq!(kept, 1, "alone again, the pin that holds the whole list");
    assert_eq!(list.len(), 2);
}

/// The sweeps of a thousand puts and the publishes among them, each of which
/// sweeps as it retires a state and at its operation's end.
fn swept_by(db: &mut Db) -> (u64, u64) {
    let now = |db: &Db| {
        let sh = &db.shared;
        let epoch = sh.readers.epoch.load(AtomicOrdering::SeqCst);
        (sh.retired.asks.load(AtomicOrdering::SeqCst), epoch)
    };
    let was = now(db);
    (0..20).for_each(|_| warm(db));
    let is = now(db);
    let published = is.1 - was.1;
    assert!(published < 50, "premise: {published} publishes");
    (is.0 - was.0, published)
}

/// What waits for held snapshots is read once a publish: a write's end that
/// finds nothing retired since, and the pin it was kept by where the last
/// sweep met it, sweeps nothing (`RetireList::kept_by`).
#[test]
fn a_write_under_a_held_snapshot_reads_no_list_it_has_read() {
    let (d, mut db) = store("ended");
    let r = db.reader().unwrap();
    r.snapshot();
    land(&mut db, 3);
    warm(&mut db);
    // And so past each landing after.
    for n in 0..5 {
        let (swept, published) = swept_by(&mut db);
        assert!(swept <= 2 * published, "{n}: {swept} sweeps, {published}");
        assert!(db.shared.retired.len() > 0, "premise: a state waits");
        land(&mut db, 1);
    }
    drop(r);
    assert_eq!(db.shared.retired.len(), 0, "the release frees them");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// What a cursor's pin held is freed by the write after it goes, with no
/// sweep of the cursor's own.
#[test]
fn a_write_after_the_cursor_that_held_them_frees_what_waited() {
    let (d, mut db) = store("cursor");
    let r = db.reader().unwrap();
    let c = r.cursor(b"", usize::MAX);
    land(&mut db, 1);
    warm(&mut db);
    assert!(
        db.shared.retired.len() > 0,
        "premise: the cursor holds a state"
    );
    let (swept, published) = swept_by(&mut db);
    assert!(swept <= 2 * published, "{swept} sweeps, {published}");
    let held = db.shared.retired.len();
    drop(c);
    assert_eq!(db.shared.retired.len(), held, "premise: it sweeps nothing");
    db.put(b"x", b"v");
    assert_eq!(db.shared.retired.len(), 0, "the write past the cursor");
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A pin with an end holds what it was found to hold and nothing said of
/// what is retired after, so its word stands for the list only as the sweep
/// left it: not for an item more, one taken back, nor for what another pin holds.
#[test]
fn a_pin_with_an_end_answers_for_the_list_it_was_read_beside() {
    let rd = Readers::new(false);
    let pin = |at: u64, end: u64| {
        let i = rd.claim().unwrap();
        rd.slots[i].upto.store(end, AtomicOrdering::SeqCst);
        rd.slots[i].epoch.store(at, AtomicOrdering::SeqCst);
        i
    };
    let list = RetireList::<u64>::new();
    let read = |f: &dyn Fn()| {
        let was = SWEPT_READ.with(|n| n.get());
        f();
        SWEPT_READ.with(|n| n.get()) - was
    };
    let sweep = || read(&|| list.sweep(&rd));
    let a = pin(5, 6);
    list.push(3, 8, 1);
    list.push(4, 9, 2);
    assert_eq!((sweep(), sweep(), list.len()), (2, 0, 2));
    assert!(rd.blocks(&list));
    // An end short of the later of the two.
    rd.slots[a].upto.store(3, AtomicOrdering::SeqCst);
    assert!(!rd.blocks(&list), "an end short of one of them");
    rd.slots[a].upto.store(6, AtomicOrdering::SeqCst);

    // Published past the end: held by nobody, and freed by the next sweep.
    list.push(7, 10, 3);
    assert!(!rd.blocks(&list), "an item more");
    assert_eq!((sweep(), list.len(), sweep()), (3, 2, 0));

    // As many again, one of them another.
    assert_eq!(list.take_back(&rd, 3, |&i| i == 1), Some(1));
    assert!(rd.blocks(&list), "what is left, read again");
    assert_eq!(list.take_back(&rd, 4, |&i| i == 2), Some(2));
    list.push(7, 11, 4);
    assert!(!rd.blocks(&list), "another list of the length");
    assert_eq!((sweep(), list.len()), (1, 0));
    list.push(4, 12, 5);
    assert_eq!((sweep(), sweep(), list.len()), (1, 0, 1));

    // The later birth is asked of whichever way the two were retired.
    list.push(2, 13, 8);
    assert_eq!((sweep(), sweep(), list.len()), (2, 0, 2));
    rd.slots[a].upto.store(3, AtomicOrdering::SeqCst);
    assert!(!rd.blocks(&list), "an end short of the one retired first");
    rd.slots[a].upto.store(6, AtomicOrdering::SeqCst);
    assert_eq!(list.take_back(&rd, 2, |&i| i == 8), Some(8));

    // An end moved short of what it held.
    rd.slots[a].upto.store(3, AtomicOrdering::SeqCst);
    assert!(!rd.blocks(&list), "an end short of the item");
    assert_eq!((sweep(), list.len()), (1, 0));

    // Two pins, each with an item the other does not reach.
    let b = pin(20, 21);
    list.push(2, 9, 6);
    list.push(21, 22, 7);
    assert_eq!((sweep(), list.len()), (2, 2));
    assert!(!rd.blocks(&list), "one pin's word for two pins' items");
    assert_eq!((sweep(), list.len()), (2, 2), "read, and put back whole");
    let gone = |i: usize| rd.slots[i].epoch.store(u64::MAX, AtomicOrdering::SeqCst);
    gone(a);
    assert_eq!((sweep(), list.len(), sweep()), (2, 1, 0));
    gone(b);
    assert_eq!((sweep(), list.len()), (1, 0));
}

/// What several pins hold between them goes back as it was taken where each
/// holds its own still (`RetireList::kept_apart`), and a sweep that came
/// meanwhile, past a pin that went, has the list read again.
#[test]
fn what_pins_hold_apart_goes_back_whole_and_is_read_again_past_a_leave() {
    /// Slot 0's pin of epoch 5, which goes as the list is in a sweep's
    /// hands where `goes` says so, and slot 1's of epoch 20.
    struct Apart<'a> {
        list: &'a RetireList<u64>,
        goes: std::cell::Cell<bool>,
        gone: std::cell::Cell<bool>,
        /// Whether slot 2's operation, of epoch 25, goes on.
        op: std::cell::Cell<bool>,
    }
    impl PinTable for Apart<'_> {
        fn stands(&self, by: usize, at: u64, born: u64) -> bool {
            match by {
                0 => at == 5 && born <= 6 && !self.gone.get(),
                1 => at == 20 && born <= 21,
                2 => at == 25 && self.op.get(),
                _ => false,
            }
        }
        fn pins_for(&self, _lowest: u64) -> Pins {
            let mut pins = Pins::open(u64::MAX, usize::MAX);
            pins.closed.push((20, 21, 1));
            if !self.gone.get() {
                pins.closed.push((5, 6, 0));
            }
            pins
        }
        fn answered(&self) {
            if self.goes.take() {
                self.gone.set(true);
                self.list.sweep(self);
                assert_eq!(self.list.len(), 2, "premise: the list was taken");
            }
        }
    }
    let list = RetireList::<u64>::new();
    let pins = Apart {
        list: &list,
        goes: Default::default(),
        gone: Default::default(),
        op: Default::default(),
    };
    list.push(2, 9, 1);
    list.push(21, 22, 2);
    list.sweep(&pins);
    let head = || list.head.load(AtomicOrdering::SeqCst);
    let was = head();
    list.sweep(&pins);
    assert_eq!((head(), list.len()), (was, 2), "put back in another order");
    assert!(list.sweep_holding(&pins, |&i| i == 1), "asked of each");
    pins.goes.set(true);
    list.sweep(&pins);
    assert_eq!(list.len(), 1, "what the pin that went had held");

    // A list that is weighed is read, for what of it an operation in
    // progress retired (`RetireList::held`).
    let mut list = RetireList::<u64>::new();
    list.weight = |&i| i as usize;
    let pins = Apart {
        list: &list,
        goes: Default::default(),
        gone: Default::default(),
        op: std::cell::Cell::new(true),
    };
    list.op_slot.store(2, AtomicOrdering::SeqCst);
    list.op_at.store(25, AtomicOrdering::SeqCst);
    list.push(2, 9, 1);
    list.push(21, 26, 2);
    list.sweep(&pins);
    let held = || list.held.load(AtomicOrdering::SeqCst);
    assert_eq!(held(), 1, "premise: the other is the operation's");
    pins.op.set(false);
    list.sweep(&pins);
    assert_eq!(held(), 3, "both, past the operation's end");
}

/// A sweep that came while the list was taken, and left it, has its holder
/// read the list again, and the pin that holds it whole is named after that.
#[test]
fn a_list_read_again_past_another_sweep_names_its_pin() {
    /// One pin with an end, as another thread sweeps beside the first look.
    struct One<'a>(&'a RetireList<u64>, std::cell::Cell<bool>);
    impl PinTable for One<'_> {
        fn stands(&self, by: usize, at: u64, born: u64) -> bool {
            (by, at) == (0, 5) && born <= 6
        }
        fn pins_for(&self, _lowest: u64) -> Pins {
            if !self.1.replace(true) {
                self.0.sweep(self);
            }
            let mut pins = Pins::open(u64::MAX, usize::MAX);
            pins.closed.push((5, 6, 0));
            pins
        }
    }
    let list = RetireList::<u64>::new();
    list.push(2, 9, 1);
    let pins = One(&list, Default::default());
    list.sweep(&pins);
    assert_eq!(list.found_taken.load(AtomicOrdering::SeqCst), 1, "premise");
    assert!(
        list.kept_stands(&pins),
        "the list read again at every sweep"
    );
}

/// What a word has no room for is said as nothing, and no word that says
/// something is the one that says nothing, nor one that says a pin holds all
/// that comes (`RetireList::whole`).
#[test]
fn a_pin_or_a_list_past_a_words_room_is_not_said() {
    let (slot, at) = (0xfffe, (1 << 47) - 1);
    assert_eq!(kept_pin((slot, at)), IN_PLACE - 2);
    assert_eq!(kept_pin((3, 5)), 5 << 16 | 3);
    assert_eq!(kept_pin((slot + 1, 0)), KEPT_BY_NONE);
    assert_eq!(kept_pin((0x1_0003, 5)), KEPT_BY_NONE);
    assert_eq!(kept_pin((3, at + 1)), KEPT_BY_NONE);
    assert_eq!(kept_list(REACHED_OPEN, 1), REACHED_OPEN);
    assert_eq!(kept_list(IN_PLACE | 1, 1), REACHED_OPEN);
    assert_eq!(kept_list(0, 0x1_0001), REACHED_OPEN);
}
