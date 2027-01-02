//! The end of what a snapshot's pin holds (`Slot::upto`): what each kind
//! of retired thing waits for, and where the end is taken away.
use super::*;

fn held(list: &RetireList<u32>, rd: &Readers) -> usize {
    list.sweep(rd);
    list.len()
}

/// A pin with an end holds what was published at or before it and retired
/// after the pin, and nothing else; one with none holds whatever was
/// retired after it. A published form is held by an end that says so
/// (`IN_PLACE`), whenever it was published, and by no other; a published scan
/// snapshot by no end. The same past the table's first array, and by the
/// walk the tables' own lists ask (`Readers::oldest_reaching`).
#[test]
fn a_pin_holds_what_it_stood_between_the_ends_of() {
    for asym in [false, true] {
        for (past, words) in [(false, 0), (true, 0), (false, IN_PLACE), (true, IN_PLACE)] {
            let rd = Readers::new(asym);
            let mut slots = Vec::new();
            while slots.len() <= if past { super::READER_SLOTS + 8 } else { 1 } {
                slots.push(rd.claim().unwrap());
            }
            let s = slots.pop().unwrap();
            let what = format!("asym {asym}, past the first array {past}, {words:x}");
            while rd.epoch.load(AtomicOrdering::SeqCst) < 10 {
                rd.bump();
            }
            rd.pin(s);
            rd.bump();
            let end = rd.close_holding(&rd.slots[s], words);
            assert_eq!(end, 11 | words, "{what}");
            for _ in 0..9 {
                rd.bump();
            }
            // Published, retired, and whether the end reaches the publish.
            let in_place = words == IN_PLACE;
            let table = [
                (0, 10, true),
                (0, 11, true),
                (11, 12, true),
                (11, 20, true),
                (12, 13, false),
                (12, 20, false),
                (IN_PLACE, 10, in_place),
                (IN_PLACE, 20, in_place),
                (REACHED_OPEN, 20, false),
            ];
            for (born, retired, reached) in table {
                let reaches = reached && retired > 10;
                let list = RetireList::new();
                list.push(born, retired, 0);
                assert_eq!(
                    held(&list, &rd),
                    usize::from(reaches),
                    "{what}: {born}..{retired}"
                );
                // Again, by the pin the first sweep found holding it.
                assert_eq!(
                    held(&list, &rd),
                    usize::from(reaches),
                    "{what}: {born}..{retired}"
                );
                // With no end the pin holds all but what went before it.
                rd.reopen_at(&rd.slots[s]);
                let open = RetireList::new();
                open.push(born, retired, 0);
                assert_eq!(
                    held(&open, &rd),
                    usize::from(retired > 10),
                    "{what}: {born}..{retired}"
                );
                assert_eq!(rd.oldest_reaching(born), 10, "{what}");
                // And lets it go once an end is set: a snapshot's, moved to
                // by the operation that took the first away. A long scan's
                // is given to no pin short of what it was found holding
                // (`Readers::stands`).
                rd.move_up_at(&rd.slots[s], (10, end));
                if !in_place {
                    let left = usize::from(reaches);
                    assert_eq!(held(&open, &rd), left, "{what}: {born}..{retired}");
                }
                let at = if reached { 10 } else { u64::MAX };
                assert_eq!(rd.oldest_reaching(born), at, "{what}: {born}");
            }
            rd.release(s);
            assert_eq!(rd.slots[s].upto.load(AtomicOrdering::SeqCst), u64::MAX);
        }
    }
}

/// What is published is stamped with an epoch past the end of every
/// snapshot already taken, and no later than the end of any taken from
/// then on.
#[test]
fn a_birth_stands_between_the_ends_of_the_snapshots_beside_it() {
    let rd = Readers::new(false);
    let (a, b) = (rd.claim().unwrap(), rd.claim().unwrap());
    rd.pin(a);
    let before = rd.close_at(&rd.slots[a]);
    let born = rd.birth();
    rd.pin(b);
    let after = rd.close_at(&rd.slots[b]);
    assert!(before < born && born <= after, "{before} {born} {after}");
}

/// A sweep of a list a snapshot holds part of frees the rest, and one of
/// nothing but what the snapshot holds walks no slot; the snapshot gone,
/// the next sweep frees it.
#[test]
fn a_sweep_under_a_snapshot_frees_the_rest_and_walks_no_more() {
    let rd = Readers::new(false);
    let s = rd.claim().unwrap();
    rd.pin(s);
    rd.close_at(&rd.slots[s]);
    let list = RetireList::new();
    for i in 0..4u32 {
        // One published before the snapshot's end, three after it.
        let born = rd.epoch.load(AtomicOrdering::SeqCst) + u64::from(i > 0);
        list.push(born, rd.bump() + 1, i);
        rd.bump();
    }
    assert_eq!(held(&list, &rd), 1);
    let walks = rd.block_walks.load(AtomicOrdering::Relaxed);
    for _ in 0..5 {
        assert_eq!(held(&list, &rd), 1);
    }
    assert_eq!(rd.block_walks.load(AtomicOrdering::Relaxed), walks);
    rd.release(s);
    assert_eq!(held(&list, &rd), 0);
}

fn fixture(name: &str, opts: Options) -> (std::path::PathBuf, Db) {
    let dir = crate::scratch::path(name);
    let _ = std::fs::remove_dir_all(&dir);
    crate::db::vault::leave_unsynced(&dir);
    let db = Db::create(&dir, forms_room::room_to_build(opts)).unwrap();
    (dir, db)
}

fn fill(db: &mut Db, round: u8) {
    for i in 0..4000u32 {
        db.put(&i.to_be_bytes(), &[round; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.shared.await_owed_landing();
}

/// Every key read by a scan with the one round's value.
fn sees(r: &Reader, round: u8) {
    let mut n = 0;
    r.scan(b"", usize::MAX, |_: &[u8], v: &[u8]| {
        assert_eq!(v, [round; 100]);
        n += 1;
    })
    .unwrap();
    assert_eq!(n, 4000);
}

/// That `v` is of `round`, as read in an operation begun before the next
/// round was written: or of that next one where the store takes each write by
/// itself, whose live table in the operation's state went on taking writes.
fn of_its_state(r: &Reader, round: u8, v: &[u8], what: &str) {
    let since = r.opts.atomicity == Atomicity::Write && v == [round + 1; 100];
    assert!(v == [round; 100] || since, "{what}: {} of {round}", v[0]);
}

/// `sees` from inside an operation begun before the next round was written
/// (`of_its_state`).
fn sees_its_state(r: &Reader, round: u8, what: &str) {
    let mut n = 0;
    r.scan(b"", usize::MAX, |_: &[u8], v: &[u8]| {
        of_its_state(r, round, v, what);
        n += 1;
    })
    .unwrap();
    assert_eq!(n, 4000, "{what}");
}

/// What is replaced in a segment's own words -- its form file, its copy of
/// the heads -- waits for a snapshot that holds the segment, and not for
/// one taken before the segment was.
#[test]
fn a_segments_form_file_waits_for_the_snapshots_that_hold_the_segment() {
    let (dir, mut db) = fixture(
        "ends-seg",
        Options {
            upkeep: Upkeep::Inline,
            publish_in_background: false,
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            ..Options::default()
        },
    );
    fill(&mut db, 1);
    db.zpages_settle().unwrap();
    let sh = db.shared.clone();
    let before = db.reader().unwrap();
    before.snapshot();
    let first = |db: &Db| {
        let _op = db.op();
        db.segs()[0].clone()
    };
    let old = first(&db);
    fill(&mut db, 2);
    db.zpages_settle().unwrap();
    let new = first(&db);
    assert!(!std::sync::Arc::ptr_eq(&old, &new), "premise: rewritten");
    let epoch = sh.readers.epoch.load(AtomicOrdering::SeqCst);
    let born = new.born.load(AtomicOrdering::Relaxed);
    assert!((1..=epoch).contains(&born), "stamped at its making: {born}");

    assert!(z_take_cell(&sh, &new, false), "premise: a form file");
    assert_eq!(
        sh.retired_z.len(),
        0,
        "the snapshot is older than the segment"
    );
    assert!(z_take_cell(&sh, &old, false), "premise: a form file");
    assert_eq!(sh.retired_z.len(), 1, "the snapshot holds the segment");

    assert!(new.own_heads(&sh) && old.own_heads(&sh), "premise: copies");
    assert!(heads_retire(&sh, &new));
    sh.retired_heads.sweep(&sh.readers);
    assert_eq!(sh.retired_heads.len(), 0);
    assert!(heads_retire(&sh, &old));
    sh.retired_heads.sweep(&sh.readers);
    assert_eq!(sh.retired_heads.len(), 1);

    sees(&before, 1);
    before.release();
    assert_eq!((sh.retired_z.len(), sh.retired_heads.len()), (0, 0));
    sees(&db, 2);
    drop((old, new, before));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A call inside an operation that moves a snapshot's handle to the current
/// state takes the end of the snapshot away before it loads that state, and
/// the operation's end sets the end the handle has from there: a later one
/// for the snapshot it moved to, and none past a release.
#[test]
fn a_move_inside_a_snapshots_scan_holds_what_it_moves_to() {
    for release in [false, true] {
        let (dir, mut db) = fixture(
            "ends-move",
            Options {
                upkeep: Upkeep::Inline,
                publish_in_background: false,
                ..Options::default()
            },
        );
        fill(&mut db, 1);
        let r = db.reader().unwrap();
        r.snapshot();
        let first = r.upto.get();
        assert_ne!(first, u64::MAX, "a snapshot has an end");
        assert_eq!(r.own().upto.load(AtomicOrdering::SeqCst), first);
        fill(&mut db, 2);
        let db = std::cell::RefCell::new(db);
        let mut n = 0;
        r.scan(b"", usize::MAX, |_: &[u8], v: &[u8]| {
            assert_eq!(v, [1; 100], "the scan's own state to its end");
            if n == 10 {
                r.release();
                if !release {
                    r.snapshot();
                }
                assert_eq!(r.own().upto.load(AtomicOrdering::SeqCst), u64::MAX);
                // What the handle moved to is replaced under it.
                let mut db = db.borrow_mut();
                let state = db.shared.state.load(AtomicOrdering::Acquire);
                assert_eq!(r.moved.get().unwrap().held, state);
                let waits = db.retired_states();
                fill(&mut db, 3);
                assert!(db.retired_states() > waits, "it waits for the handle");
                let mut got = 0;
                r.read_all(&7u32.to_be_bytes(), |v: &[u8]| {
                    assert_eq!(v, [2; 100]);
                    got += 1;
                })
                .unwrap();
                assert_eq!(got, 1, "read as it was moved to");
            }
            n += 1;
        })
        .unwrap();
        assert_eq!(n, 4000);
        assert!(!r.reaching.get());
        assert_eq!(r.own().upto.load(AtomicOrdering::SeqCst), r.upto.get());
        if release {
            assert_eq!(r.upto.get(), u64::MAX);
            sees(&r, 3);
        } else {
            assert!(first < r.upto.get() && r.upto.get() < u64::MAX);
            assert!(r.state().born <= r.upto.get(), "short of its own state");
            let since = {
                let db = db.borrow();
                let _op = db.op();
                db.state().born
            };
            assert!(r.upto.get() < since, "past what came after its taking");
            sees(&r, 2);
        }
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A cursor that stands holds what a snapshot of its state would: its
/// handle's pin has an end from the cursor's making, and none once the last
/// cursor is gone, in whichever order they go and whether each is dropped or
/// read out. Every read begun beside them reads their state, and a state
/// published since is held by none of them. In the clear, under a cipher,
/// whose cursors mark their handle's depth (`RESTED`), and in a store that
/// takes each write by itself, whose handles are held as under
/// `Isolation::Dirty` and asked for the latest commit (`Reader::held_as`).
#[test]
fn a_standing_cursors_pin_ends_until_the_last_cursor_goes() {
    for (name, opts) in each_store() {
        a_cursors_end(name, opts);
    }
}

fn a_cursors_end(name: &str, opts: Options) {
    let (d, mut db) = fixture(&format!("cursor-ends-{name}"), opts);
    let slot = |r: &Reader| r.own().upto.load(AtomicOrdering::SeqCst);
    let mut round = 1;
    fill(&mut db, round);
    for read_out in [false, true] {
        for order in [[0usize, 1, 2], [2, 1, 0], [1, 0, 2], [1, 2, 0]] {
            let what = format!("{name}, {order:?}, read out {read_out}");
            let r = db.reader().unwrap();
            asks_for_the_latest(&r, &what);
            let mut stand = [Some(r.cursor(b"", usize::MAX)), None, None];
            let end = r.upto.get();
            assert!(r.state().born <= end && end < u64::MAX, "{what}");
            fill(&mut db, round + 1);
            let now = {
                let _op = db.op();
                db.state().mem.born.max(db.state().born)
            };
            assert!(end < now, "{what}: the premise, a state past the end");
            let held = db.shared.readers.oldest_reaching(now);
            assert_eq!(held, u64::MAX, "{what}: nothing past it is held");
            sees_its_state(&r, round, &what);
            for c in &mut stand[1..] {
                *c = Some(r.cursor(b"", usize::MAX));
            }
            for (gone, &i) in order.iter().enumerate() {
                assert_eq!((r.upto.get(), slot(&r)), (end, end), "{what}, {gone} gone");
                sees_its_state(&r, round, &what);
                let mut c = stand[i].take().unwrap();
                if read_out {
                    while let Some((_, v)) = c.next_value().unwrap() {
                        of_its_state(&r, round, v, &what);
                    }
                }
            }
            assert_eq!((r.upto.get(), slot(&r)), (u64::MAX, u64::MAX), "{what}");
            round += 1;
            sees(&r, round);
        }
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A cursor beside anything else its handle holds or does: under a
/// snapshot the end is the snapshot's and outlives it, inside a read and
/// under `Isolation::Dirty` none is given, and a move of the handle beside
/// one takes the end away before the state it moves to is loaded, until the
/// cursor's end.
#[test]
fn a_cursor_beside_a_snapshot_a_read_or_a_move_leaves_the_ends_they_have() {
    for (name, opts) in each_store() {
        a_cursor_beside(name, opts);
    }
}

fn a_cursor_beside(name: &str, opts: Options) {
    let (d, mut db) = fixture(&format!("cursor-beside-{name}"), opts);
    let slot = |r: &Reader| r.own().upto.load(AtomicOrdering::SeqCst);
    fill(&mut db, 1);
    let r = db.reader().unwrap();
    r.snapshot();
    let end = r.upto.get();
    drop(r.cursor(b"", usize::MAX));
    assert_eq!((r.upto.get(), slot(&r)), (end, end), "a snapshot's stands");
    r.release();

    let mut in_read = None;
    let mut f = |_: &[u8], _: &[u8]| {
        in_read.get_or_insert_with(|| {
            let c = r.cursor(b"", usize::MAX);
            let at = (r.upto.get(), slot(&r));
            drop(c);
            at
        });
    };
    r.scan(b"", 1, &mut f).unwrap();
    assert_eq!(in_read, Some((u64::MAX, u64::MAX)), "inside a scan");

    // Dropped inside a scan begun beside it, which goes on over what it
    // began under and keeps the end for itself until it ends; and moved
    // beside, to a snapshot and to none.
    let mut c = Some(r.cursor(b"", usize::MAX));
    let end = ends_of(&r);
    assert!(end.0 < u64::MAX, "{name}: premise: a cursor's end");
    let (mut n, mut bad) = (0, 0);
    let mut f = |_: &[u8], v: &[u8]| {
        if n == 0 {
            fill(&mut db, 2);
            drop(c.take());
        }
        assert_eq!(ends_of(&r), end, "{name}: the scan's, at {n}");
        n += 1;
        bad += usize::from(v[0] != 1);
    };
    r.scan(b"", usize::MAX, &mut f).unwrap();
    assert_eq!(bad, 0, "of {n}");
    assert_eq!(ends_of(&r), ENDLESS, "{name}: none past the scan");
    for to in [Isolation::Snapshot, Isolation::Dirty] {
        let c = r.cursor(b"", usize::MAX);
        let end = r.upto.get();
        assert!(end < u64::MAX, "{name}: premise: an end to take away");
        assert_eq!(slot(&r), end);
        r.set_isolation(to);
        assert_eq!(slot(&r), u64::MAX, "to {to:?}");
        sees(&r, 2);
        drop(c);
        assert_eq!(slot(&r), r.upto.get());
        assert_eq!(r.upto.get() < u64::MAX, to == Isolation::Snapshot);
        r.set_isolation(Isolation::Latest);
        assert_eq!((r.upto.get(), slot(&r)), (u64::MAX, u64::MAX));
    }
    r.set_isolation(Isolation::Dirty);
    let dirty = r.cursor(b"", usize::MAX);
    assert_eq!(ends_of(&r), ENDLESS, "{name}: a dirty one's");
    drop((dirty, c));
    drop((r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// The end of `r`'s pin, as the handle has it and as its slot says it.
fn ends_of(r: &Reader) -> (u64, u64) {
    (r.upto.get(), r.own().upto.load(AtomicOrdering::SeqCst))
}

const ENDLESS: (u64, u64) = (u64::MAX, u64::MAX);

/// Whether an end is a long scan's, which alone holds beside what it is past
/// the words replaced in place there (`IN_PLACE`).
fn a_scans((end, _): (u64, u64)) -> bool {
    (IN_PLACE..u64::MAX).contains(&end)
}

/// A scan over `r` whose callback is the one argument.
type Scan<'a> = &'a dyn Fn(&Reader, &mut dyn FnMut()) -> crate::Result<usize>;

/// The end of `r`'s pin at the first key `scan` hands over and at its last,
/// which is past the state it reads where there is one; and nothing of it
/// left on the handle after.
fn ends_over(r: &Reader, what: &str, scan: Scan) -> [(u64, u64); 2] {
    let before = ends_of(r);
    let mut at = Vec::new();
    let n = scan(r, &mut || {
        let (end, slot) = ends_of(r);
        assert_eq!(end, slot, "{what}: the slot says what the handle has");
        let past = end & !IN_PLACE;
        assert!(r.state().born <= past, "{what}: short of its own state");
        at.push((end, slot));
    });
    assert!(n.unwrap() > 0 && !at.is_empty(), "{what}: premise: a key");
    assert_eq!(ends_of(r), before, "{what}: left as it was");
    [at[0], at[at.len() - 1]]
}

/// A scan that is long by its limit, or by the keys a range has walked, gives
/// its handle's pin an end, past the state it reads, where it is the
/// handle's one operation in progress; and the end goes with it. One of a few
/// keys gives none, nor does one inside another read, beside a cursor, under
/// `Isolation::Dirty` or of the store's own; and under a snapshot the end is
/// the snapshot's and outlives it.
#[test]
fn a_long_scan_alone_on_its_handle_ends_its_pin() {
    for (name, opts) in each_store() {
        a_long_scan_alone(name, opts);
    }
}

fn a_long_scan_alone(name: &str, opts: Options) {
    let (d, mut db) = fixture(&format!("scan-alone-{name}"), opts);
    fill(&mut db, 1);
    let r = db.reader().unwrap();
    asks_for_the_latest(&r, name);
    let all: Scan = &|r, f| r.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| f());
    let few: Scan = &|r, f| r.scan(b"", 20, |_: &[u8], _: &[u8]| f());
    let past = [0xff; 5];
    let range: Scan = &|r, f| r.scan_range(b"", &past, usize::MAX, |_: &[u8], _: &[u8]| f());
    let to = 20u32.to_be_bytes();
    let at_once: [(&str, Scan); 3] = [
        ("no limit", all),
        ("as many keys as it holds", &|r, f| {
            r.scan(b"", 4000, |_: &[u8], _: &[u8]| f())
        }),
        ("a page of it", &|r, f| {
            r.scan_page(b"", 4000, |_: &[u8], _: &[u8]| f())
                .map(|p| p.keys)
        }),
    ];
    for (what, scan) in at_once {
        let [first, last] = ends_over(&r, what, scan);
        assert!(a_scans(first), "{name}, {what}: none at its first key");
        assert_eq!(first, last, "{name}, {what}: one end");
    }
    let later: [(&str, Scan); 2] = [
        ("a range", range),
        ("a prefix", &|r, f| {
            r.scan_prefix(b"", usize::MAX, |_: &[u8], _: &[u8]| f())
        }),
    ];
    for (what, scan) in later {
        let [first, last] = ends_over(&r, what, scan);
        assert_eq!(first, ENDLESS, "{name}, {what}: no longer yet");
        assert!(a_scans(last), "{name}, {what}: none at its last key");
    }
    let short: [(&str, Scan); 2] = [
        ("a few keys", few),
        ("a range of a few", &|r, f| {
            r.scan_range(b"", &to, usize::MAX, |_: &[u8], _: &[u8]| f())
        }),
    ];
    for (what, scan) in short {
        assert_eq!(ends_over(&r, what, scan), [ENDLESS; 2], "{name}, {what}");
    }

    // Inside a read, whatever its callback does; and beside a cursor of the
    // handle's, one with an end and one with none, whose next pages are no
    // scan's either.
    let mut inside = None;
    r.read_all(&7u32.to_be_bytes(), |_: &[u8]| {
        inside = Some([all, range].map(|scan| ends_over(&r, "inside a read", scan)));
    })
    .unwrap();
    assert_eq!(inside, Some([[ENDLESS; 2]; 2]), "{name}: inside a read");
    let c = r.cursor(b"", usize::MAX);
    let end = ends_of(&r);
    assert!(end.0 < IN_PLACE, "premise: a cursor's");
    assert_eq!(ends_over(&r, "beside a cursor", all), [end; 2], "{name}");
    drop(c);
    let mut c = endless(&r);
    assert_eq!(ends_over(&r, "beside an endless one", all), [ENDLESS; 2]);
    let mut n = 0;
    while c.next_value().unwrap().is_some() {
        assert_eq!(ends_of(&r), ENDLESS, "{name}: at a page of a cursor's");
        n += 1;
    }
    assert_eq!(n, 4000, "premise: pages past a long scan's first");
    drop(c);

    r.snapshot();
    let end = ends_of(&r);
    fill(&mut db, 2);
    assert_eq!(ends_over(&r, "a snapshot's", all), [end; 2], "{name}");
    sees(&r, 1);
    r.release();
    r.set_isolation(Isolation::Dirty);
    assert_eq!(ends_over(&r, "a dirty one", all), [ENDLESS; 2], "{name}");
    r.set_isolation(Isolation::Latest);
    assert!(a_scans(ends_over(&r, "again", all)[0]), "{name}: again");
    for scan in [all, range] {
        assert_eq!(ends_over(&db, "the store's own", scan), [ENDLESS; 2]);
    }
    drop((r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// Long is long whatever the store advises the kernel, and over a store with
/// nothing sealed, whose keys have no mean by which to call a scan of some
/// keys long, a scan of no limit is.
#[test]
fn a_scan_of_no_limit_ends_its_pin_whatever_it_reads() {
    use ReadAdvice::{Adaptive, Normal, Prefetch, Random};
    let advised = [Adaptive, Normal, Random, Prefetch];
    let stores = advised.map(|a| batch_stores().into_iter().map(move |s| (a, s)));
    for (read_advice, (store, base)) in stores.into_iter().flatten() {
        for sealed in [true, false] {
            let opts = Options {
                read_advice,
                ..base.clone()
            };
            let (d, mut db) = fixture("scan-advised", opts);
            for i in 0..4000u32 {
                db.put(&i.to_be_bytes(), &[1; 100]);
            }
            db.commit().unwrap();
            if sealed {
                db.flush().unwrap();
                db.shared.await_owed_landing();
            }
            let what = format!("{store}, {read_advice:?}, sealed {sealed}");
            let r = db.reader().unwrap();
            {
                let _op = r.entered();
                assert_eq!(r.state().mean_key_bytes > 0, sealed, "premise: {what}");
            }
            let of = |limit: usize| {
                ends_over(&r, &what, &|r, f| {
                    r.scan(b"", limit, |_: &[u8], _: &[u8]| f())
                })
            };
            let [first, last] = of(usize::MAX);
            assert!(a_scans(first) && first == last, "{what}");
            assert_eq!(of(20), [ENDLESS; 2], "{what}: of a few keys");
            // One with an end is long once it has walked as many keys as the
            // walks between two rests come to.
            let to = |n: u32| {
                let to = n.to_be_bytes();
                ends_over(&r, &what, &|r, f| {
                    r.scan_range(b"", &to, usize::MAX, |_: &[u8], _: &[u8]| f())
                })
            };
            let prefix = ends_over(&r, &what, &|r, f| {
                r.scan_prefix(b"", usize::MAX, |_: &[u8], _: &[u8]| f())
            });
            for [first, last] in [to(4000), prefix] {
                assert_eq!(first, ENDLESS, "{what}: a range, no longer yet");
                assert!(a_scans(last), "{what}: none at a range's last key");
            }
            assert_eq!(to(900), [ENDLESS; 2], "{what}: of a short range");
            sees(&r, 1);
            drop((r, db));
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// Where something is sealed a range is long by its bytes, as a scan of a
/// limit is: one of many pages of keys that stops short of them gives its
/// handle's pin no end.
#[test]
fn a_range_over_sealed_records_is_long_by_its_bytes() {
    const LONG: usize = 1 << 30;
    for (store, base) in batch_stores() {
        let opts = Options {
            scan_readahead_bytes: LONG,
            ..base
        };
        let (d, mut db) = fixture("range-by-bytes", opts);
        fill(&mut db, 1);
        let r = db.reader().unwrap();
        {
            let _op = r.entered();
            let mean = r.state().mean_key_bytes;
            assert!(mean > 0, "premise: {store}: something sealed");
            assert!(mean * 8000 < LONG, "premise: {store}: {mean} a key");
        }
        let past = [0xff; 5];
        let range: Scan = &|r, f| {
            let n = r.scan_range(b"", &past, usize::MAX, |_: &[u8], _: &[u8]| f());
            assert!(
                matches!(n, Ok(4000)),
                "premise: pages up to their most: {n:?}"
            );
            n
        };
        assert_eq!(ends_over(&r, store, range), [ENDLESS; 2], "{store}");
        let all: Scan = &|r, f| r.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| f());
        assert!(a_scans(ends_over(&r, store, all)[0]), "premise: {store}");
        drop((r, db));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The end a long scan gives its handle's pin stands for every operation
/// begun inside the scan, a cursor kept past it included, and goes with the
/// last of them however that ends: by its keys, by a panic of the callback, or
/// by a move of the handle inside it, which has the slot say none before the
/// state it moves to is loaded and makes that one's end the handle's.
#[test]
fn a_long_scans_end_goes_with_its_handles_last_operation() {
    for (name, opts) in each_store() {
        a_long_scans_end_goes(name, opts);
    }
}

fn a_long_scans_end_goes(name: &str, opts: Options) {
    let (d, mut db) = fixture(&format!("scan-goes-{name}"), opts);
    fill(&mut db, 1);
    let r = db.reader().unwrap();
    let ended = || {
        let end = ends_of(&r);
        assert!(end.0 == end.1 && a_scans(end), "{name}: premise: {end:?}");
        end
    };
    // What is begun inside, and a cursor kept.
    {
        let (mut kept, mut end) = (None, ENDLESS);
        r.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {
            if kept.is_some() {
                return;
            }
            end = ended();
            sees(&r, 1);
            r.read_all(&7u32.to_be_bytes(), |_: &[u8]| {}).unwrap();
            drop(r.cursor(b"", 1));
            assert_eq!(ends_of(&r), end, "{name}: beside what is begun inside");
            kept = Some(r.cursor(b"", usize::MAX));
        })
        .unwrap();
        fill(&mut db, 2);
        assert_eq!(ends_of(&r), end, "{name}: a cursor made inside stands");
        sees(&r, 1);
        let _other = r.cursor(b"", usize::MAX);
        let mut first = kept.take().unwrap();
        assert_eq!(first.next_value().unwrap().unwrap().1, [1; 100]);
        drop(first);
        assert_eq!(ends_of(&r), end, "{name}: another beside it stands");
    }
    assert_eq!((ends_of(&r), r.depth.get()), (ENDLESS, 0), "{name}");
    sees(&r, 2);

    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        r.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {
            ended();
            std::panic::resume_unwind(Box::new(7u8));
        })
    }));
    assert!(ran.is_err_and(|e| e.is::<u8>()), "premise: a panic");
    assert_eq!(
        (ends_of(&r), r.depth.get()),
        (ENDLESS, 0),
        "{name}: a panic"
    );
    sees(&r, 2);

    let db = std::cell::RefCell::new(db);
    for (i, to) in [Isolation::Snapshot, Isolation::Dirty, Isolation::Latest]
        .into_iter()
        .enumerate()
    {
        let round = 2 + i as u8;
        let what = format!("{name}, to {to:?}");
        let mut moved = false;
        r.scan(b"", usize::MAX, |_: &[u8], v: &[u8]| {
            of_its_state(&r, round, v, &what);
            if moved {
                return;
            }
            moved = true;
            ended();
            if to == Isolation::Latest {
                // By the release of a snapshot taken here.
                r.snapshot();
                r.release();
            } else {
                r.set_isolation(to);
            }
            assert_eq!(ends_of(&r).1, u64::MAX, "{what}");
            fill(&mut db.borrow_mut(), round + 1);
            let now = if to == Isolation::Snapshot {
                round
            } else {
                round + 1
            };
            let mut got = 0;
            r.read_all(&7u32.to_be_bytes(), |v: &[u8]| {
                got += usize::from(v == [now; 100] || to != Isolation::Snapshot);
            })
            .unwrap();
            assert_eq!(got, 1, "{what}: read as it was moved to");
        })
        .unwrap();
        let (end, slot) = ends_of(&r);
        assert_eq!(end, slot, "{what}");
        assert_eq!(end < IN_PLACE, to == Isolation::Snapshot, "{what}");
        if to == Isolation::Snapshot {
            assert!(r.state().born <= end, "{what}: short of its own state");
            sees(&r, round);
        }
        r.set_isolation(Isolation::Latest);
        assert_eq!((ends_of(&r), r.depth.get()), (ENDLESS, 0), "{what}");
        sees(&r, round + 1);
        assert_eq!(waits(&db.borrow().shared), [0; 5], "{what}: nothing left");
    }
    // A handle moved before its scan is long has none to take away.
    for to in [Isolation::Snapshot, Isolation::Dirty] {
        let mut n = 0;
        r.scan_range(b"", &[0xff; 5], usize::MAX, |_: &[u8], _: &[u8]| {
            n += 1;
            if n == 10 {
                r.set_isolation(to);
            }
            assert_eq!(ends_of(&r), ENDLESS, "{name}: to {to:?}, key {n}");
        })
        .unwrap();
        assert_eq!(n, 4000, "{name}: premise: a long one");
        r.set_isolation(Isolation::Latest);
        assert_eq!((ends_of(&r), r.depth.get()), (ENDLESS, 0), "{name}");
        sees(&r, 5);
    }
    drop((r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// The state, the live table and the segment a landing publishes are
/// stamped with an epoch no later than any snapshot of them ends at.
#[test]
fn what_a_snapshot_loads_was_published_before_its_end() {
    let (dir, mut db) = fixture("ends-born", Options::default());
    let r = db.reader().unwrap();
    for round in 1..=4 {
        fill(&mut db, round);
        r.snapshot();
        let (st, end) = (r.state(), r.upto.get());
        assert!(st.born > 0 && st.born <= end, "{} of {end}", st.born);
        assert!(st.mem.born > 0 && st.mem.born <= end);
        for s in &st.segs {
            let born = s.born.load(AtomicOrdering::Relaxed);
            assert!(born > 0 && born <= end, "{born} of {end}");
        }
        sees(&r, round);
        r.release();
    }
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a run's table replaces in itself -- its index as it grows, its
/// run's mapping, the blocks of its stream the file holds -- is freed under
/// a snapshot taken before the table was made, and waits for one that holds
/// the table.
#[test]
fn a_runs_table_waits_for_the_snapshots_that_hold_it() {
    for holds in [false, true] {
        let (dir, mut db) = fixture(
            "ends-run",
            Options {
                // No other thread's pin beside the snapshot's.
                upkeep: Upkeep::Inline,
                publish_in_background: false,
                direct_map_bytes: 16 << 10,
                seal_bytes: 64 << 20,
                segment: crate::SegmentOptions {
                    write_piece: 4096,
                    ..Default::default()
                },
                ..Options::default()
            },
        );
        let r = db.reader().unwrap();
        if !holds {
            r.snapshot();
        }
        let mut waits = (0, 0, 0);
        for b in 0..16u32 {
            for k in b * 1000..(b + 1) * 1000 {
                db.append(&k.to_be_bytes(), &[7; 250]);
            }
            db.commit().unwrap();
            if holds && b == 0 {
                r.snapshot();
            }
            let mem = {
                let _op = db.op();
                db.mem().clone()
            };
            let w = &mut db.wkey;
            waits.0 = waits.0.max(mem.retired.with(w.writing(), |l| l.len()));
            waits.1 = waits.1.max(mem.retired_runs.with(w.writing(), |l| l.len()));
            waits.2 = waits
                .2
                .max(mem.vals.tail.with(w.writing(), |t| t.retired.len()));
        }
        assert!(db.stream_recycled() >= 2, "premise: blocks given up");
        assert!(db.run_remaps() >= 4, "premise: the mapping replaced");
        if holds {
            assert!(waits.1 >= 2 && waits.2 >= 2, "{waits:?}");
        } else {
            // The last of each, which the commit that replaced it holds.
            assert!(waits.0 <= 1 && waits.1 <= 1 && waits.2 <= 1, "{waits:?}");
        }
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// An index its table outgrows is freed under a snapshot taken before the
/// table was made, and waits for one that holds the table.
#[test]
fn a_tables_index_waits_for_the_snapshots_that_hold_it() {
    for holds in [false, true] {
        let (dir, mut db) = fixture(
            "ends-index",
            Options {
                upkeep: Upkeep::Inline,
                publish_in_background: false,
                seal_bytes: 64 << 20,
                ..Options::default()
            },
        );
        let r = db.reader().unwrap();
        if !holds {
            r.snapshot();
        }
        // A table of its own, made after that snapshot and hashed: its
        // keys come in no order.
        fill(&mut db, 1);
        let mut waits = Vec::new();
        let mut slots = Vec::new();
        for i in 0..64_000u32 {
            db.put(&i.wrapping_mul(2_654_435_761).to_be_bytes(), &[3; 8]);
            if i % 1000 != 999 {
                continue;
            }
            db.commit().unwrap();
            if holds && i == 999 {
                r.snapshot();
            }
            let mem = {
                let _op = db.op();
                db.mem().clone()
            };
            slots.push(mem.index().expect("a hashed table").slots.len());
            waits.push(mem.retired.with(db.wkey.writing(), |l| l.len()));
        }
        slots.dedup();
        assert!(slots.len() > 3, "premise: the index grew, {slots:?}");
        let most = *waits.iter().max().unwrap();
        if holds {
            assert!(most >= 2, "{waits:?}");
        } else {
            // The last, which the commit that replaced it holds.
            assert!(most <= 1, "{waits:?}");
        }
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The live table a landing makes in the place of the one it was handed is
/// stamped as every other is.
#[test]
fn a_landings_live_table_is_stamped() {
    let (dir, mut db) = fixture(
        "ends-landing",
        Options {
            adaptive_shape: true,
            seal_bytes: 1 << 20,
            partition_bytes: Some(8 << 20),
            ..Options::default()
        },
    );
    for i in 0..14_000u32 {
        db.append(&i.to_be_bytes(), &[7; 100]);
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    crate::bytes::wait_for("the mid-load seal's landing", || !db.in_flight().0);
    db.sync().unwrap();
    crate::bytes::wait_for("the handed table's replacing", || db.tail_swaps() == (0, 1));
    let r = db.reader().unwrap();
    r.snapshot();
    let born = r.state().mem.born;
    assert!(0 < born && born <= r.upto.get(), "{born}");
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A snapshot's scans follow what a publish replaces in place in the state
/// it holds only under a look's pin, which each load of one asserts: the
/// published forms a scan takes, and the look for the seal's snapshot of
/// the frozen table. Its own end stands throughout.
#[test]
fn a_snapshots_scans_look_at_what_is_replaced_in_place_and_keep_its_end() {
    let (dir, mut db) = fixture("ends-scan", Options::default());
    fill(&mut db, 1);
    sees(&db, 1);
    db.put(&5u32.to_be_bytes(), &[1; 100]);
    db.commit().unwrap();
    sees(&db, 1);
    let r = db.reader().unwrap();
    r.snapshot();
    let end = r.upto.get();
    sees(&r, 1);
    assert!(
        r.own().hit.load(AtomicOrdering::Relaxed) > 0,
        "premise: a scan over the published forms"
    );
    assert_eq!(r.own().upto.load(AtomicOrdering::SeqCst), end);
    r.release();
    assert_eq!(
        r.own().upto.load(AtomicOrdering::SeqCst),
        u64::MAX,
        "the slot's next pin has no end"
    );
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);

    // No scan before the seal, which so publishes no copy of its table.
    let (dir, mut db) = fixture("ends-seal", Options::default());
    for i in 0..4000u32 {
        db.put(&i.to_be_bytes(), &[1; 100]);
    }
    db.commit().unwrap();
    db.hold_seal_landing(true);
    db.seal().unwrap();
    let r = db.reader().unwrap();
    r.snapshot();
    let end = r.upto.get();
    sees(&r, 1);
    {
        let cache = r.fs().scan_keys.borrow();
        let (gen, own) = cache.as_ref().expect("premise: a snapshot of its own");
        assert!(!own.frozen_copied() && !r.state().frozen.is_empty());
        assert!(!r.seal_snapshot_ahead(*gen, cache.as_ref()));
    }
    sees(&r, 1);
    assert_eq!(r.own().upto.load(AtomicOrdering::SeqCst), end);
    r.release();
    drop(r);
    db.hold_seal_landing(false);
    db.settle().unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The forms a snapshot's state held are asked of the allocator at its
/// release, by a store that fits no forms and so had no trim thread.
#[test]
fn a_snapshots_release_asks_for_what_it_freed_to_be_given_back() {
    if !Db::trim_supported() {
        return;
    }
    for stride in [1, 1 << 40] {
        let (dir, mut db) = fixture(
            "ends-trim",
            Options {
                forms_trim_bytes: stride,
                // The release alone asks: no segment work's thread, whose
                // own look would, and no reading of the tables' room, which
                // does where other programs have taken memory since the last.
                seal_room: false,
                ..inline()
            },
        );
        fill(&mut db, 1);
        sees(&db, 1);
        db.put(&5u32.to_be_bytes(), &[1; 100]);
        db.commit().unwrap();
        sees(&db, 1);
        let r = db.reader().unwrap();
        r.snapshot();
        assert!(
            r.state().forms_bytes.load(AtomicOrdering::Relaxed) > 0,
            "premise: forms published"
        );
        let asleep = || db.shared.trim_thread.get().is_none();
        assert!(asleep());
        // The current state's forms go nowhere.
        r.release();
        assert!(asleep(), "nothing is freed of a state that stands");
        r.snapshot();
        fill(&mut db, 2);
        r.release();
        if stride == 1 {
            crate::bytes::wait_for("the look the release asked for", || {
                db.shared.trim_begun.load(AtomicOrdering::Acquire) > 0
            });
        } else {
            assert!(db.shared.trim_thread.get().is_none(), "less than a stride");
        }
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// `inline` for a store in the clear, where the build has the cipher for
/// one whose files are sealed, and for one that takes each write by itself,
/// each by name.
fn each_store() -> Vec<(&'static str, Options)> {
    let mut stores = batch_stores();
    stores.push(("each-write", each_write()));
    stores
}

/// That `r` asked for the latest commit and is held to it, or in a store that
/// takes each write by itself to every write made, as a handle under
/// `Isolation::Dirty` is: what was asked alone tells the two apart there
/// (`Reader::isolation_now`).
fn asks_for_the_latest(r: &Reader, what: &str) {
    let held = match r.opts.atomicity {
        Atomicity::Write => Isolation::Dirty,
        Atomicity::Batch => Isolation::Latest,
    };
    let of = (r.isolation(), r.isolation.get());
    assert_eq!(of, (Isolation::Latest, held), "premise: {what}");
}

/// The stores of batches among them: for the forms the scans publish, which
/// are none while the live table is one every handle writes
/// (`Reader::cache_on`), and for the closes, which are no handle's.
fn batch_stores() -> Vec<(&'static str, Options)> {
    vec![
        ("clear", inline()),
        #[cfg(all(target_os = "linux", feature = "cipher"))]
        (
            "sealed",
            Options {
                encryption: Encryption::Cipher(vault::tests::cipher(7)),
                ..inline()
            },
        ),
    ]
}

fn inline() -> Options {
    Options {
        upkeep: Upkeep::Inline,
        publish_in_background: false,
        ..Options::default()
    }
}

/// What a snapshot's handle holds was published no later than its end.
fn ends_past_what_it_loads(r: &Reader, what: &str) {
    let (st, end) = (r.state(), r.upto.get());
    assert!(
        st.born <= end,
        "{what}: the state's {} past the end {end}",
        st.born
    );
    assert!(
        st.mem.born <= end,
        "{what}: the table's {} past the end {end}",
        st.mem.born
    );
    for s in &st.segs {
        let born = s.born.load(AtomicOrdering::Relaxed);
        assert!(born <= end, "{what}: a segment's {born} past the end {end}");
    }
}

/// A snapshot taken the moment a state is published, before anything else
/// its publisher does.
#[test]
fn a_snapshot_at_each_publish_ends_past_what_it_loads() {
    let (dir, mut db) = fixture("snapshot-ends-publish", inline());
    let r = std::rc::Rc::new(db.reader().unwrap());
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let (h, n) = (r.clone(), seen.clone());
    super::reader_enter::AFTER_PUBLISH.with(|b| {
        *b.borrow_mut() = Some(Box::new(move || {
            if n.get() > 0 {
                ends_past_what_it_loads(&h, "at a publish");
            }
            h.release();
            h.snapshot();
            n.set(n.get() + 1);
        }))
    });
    for round in 1..=4 {
        fill(&mut db, round);
        ends_past_what_it_loads(&r, "after a round");
    }
    super::reader_enter::AFTER_PUBLISH.with(|b| *b.borrow_mut() = None);
    assert!(seen.get() >= 8, "premise: {} publishes", seen.get());
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A state published while a snapshot is being taken, right before it
/// loads its state, is one the snapshot's end is past: the end read any
/// earlier is short of it.
#[test]
fn a_state_published_as_a_snapshot_is_taken_is_held() {
    let (dir, mut db) = fixture("snapshot-ends-between", inline());
    fill(&mut db, 1);
    let r = db.reader().unwrap();
    let db = std::rc::Rc::new(std::cell::RefCell::new(db));
    let d = db.clone();
    super::reader_enter::BEFORE_LOAD
        .with(|b| *b.borrow_mut() = Some(Box::new(move || fill(&mut d.borrow_mut(), 2))));
    r.snapshot();
    ends_past_what_it_loads(&r, "a snapshot");
    sees(&r, 2);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store that takes each write by itself, over `inline`.
fn each_write() -> Options {
    Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        ..inline()
    }
}

/// The same of a snapshot taken inside a read of its handle, the store
/// rewritten and its new state published between the snapshot's first look at
/// the store and the last one it takes its state by: it is of the store
/// rewritten, and what it holds then is there after every later publish. In a
/// store of batches it reads the state of the first look, whose live table took
/// the writes, and in one that takes each write by itself it looks again.
#[test]
fn a_state_published_as_a_snapshot_is_taken_inside_a_read_is_held() {
    for (what, opts) in [("batches", inline()), ("each write", each_write())] {
        let (dir, mut db) = fixture("ends-between-inside", opts);
        fill(&mut db, 1);
        let r = db.reader().unwrap();
        let db = std::rc::Rc::new(std::cell::RefCell::new(db));
        let mut first = true;
        r.scan(b"", 10, |_: &[u8], _: &[u8]| {
            if std::mem::take(&mut first) {
                let d = db.clone();
                super::reader_enter::BEFORE_LOAD.with(|b| {
                    *b.borrow_mut() = Some(Box::new(move || fill(&mut d.borrow_mut(), 2)))
                });
                r.snapshot();
                assert!(
                    super::reader_enter::BEFORE_LOAD.with(|b| b.borrow().is_none()),
                    "{what}: premise: published as it was taken"
                );
            }
        })
        .unwrap();
        ends_past_what_it_loads(&r, what);
        let table = std::sync::Arc::downgrade(&r.state().mem);
        for later in 3..6 {
            fill(&mut db.borrow_mut(), later);
        }
        assert!(table.upgrade().is_some(), "{what}: the table it holds");
        sees(&r, 2);
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// And of one taken where the handle's pin has an end, a cursor's here, which
/// the state it looks at first is past: the end is out of the slot before that
/// look, so that the state and its live table stand though the store is
/// rewritten and swept before the look is over.
#[test]
fn a_state_replaced_as_a_cursors_handle_takes_a_snapshot_is_held() {
    use super::reader_enter::BEFORE_LOAD;
    for (what, opts) in [("batches", inline()), ("each write", each_write())] {
        let (dir, mut db) = fixture("ends-past-a-cursor", opts);
        fill(&mut db, 1);
        let r = db.reader().unwrap();
        let c = r.cursor(b"", usize::MAX);
        let end = r.upto.get();
        assert!(end < u64::MAX, "{what}: premise: an end to take away");
        fill(&mut db, 2);
        let db = std::rc::Rc::new(std::cell::RefCell::new(db));
        let d = db.clone();
        let rewrite = move || {
            let mut db = d.borrow_mut();
            let looked_at = {
                let _op = db.op();
                assert!(db.state().born > end, "{what}: premise: past the end");
                std::sync::Arc::downgrade(db.mem())
            };
            fill(&mut db, 3);
            waits(&db.shared);
            assert!(looked_at.upgrade().is_some(), "{what}: freed in the look");
        };
        BEFORE_LOAD.with(|b| *b.borrow_mut() = Some(Box::new(rewrite)));
        r.snapshot();
        let ran = BEFORE_LOAD.with(|b| b.borrow().is_none());
        assert!(ran, "{what}: premise: rewritten as it was taken");
        drop(c);
        ends_past_what_it_loads(&r, what);
        sees(&r, 3);
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// And of what a builder ahead holds (`Reader::pin_at`), its state published
/// right before it loads it by a segment's return to the plain mapping, which
/// leaves what a form is made of.
#[test]
fn a_state_published_as_a_builder_takes_it_is_held() {
    let opts = Options {
        key_check: crate::KeyCheck::AtFirstRead,
        ..inline()
    };
    let (dir, mut db) = fixture("ends-a-builders", opts.clone());
    fill(&mut db, 1);
    db.close().unwrap();
    let db = Db::open(&dir, opts).unwrap();
    let r = db.reader().unwrap();
    let (at, was) = {
        let _op = db.op();
        let (log, len, wm) = db.commit_at();
        let gen = db.state().forms_gen;
        (AtCommit { gen, wm, log, len }, db.state().born)
    };
    let db = std::rc::Rc::new(std::cell::RefCell::new(db));
    let d = db.clone();
    super::reader_enter::BEFORE_LOAD
        .with(|b| *b.borrow_mut() = Some(Box::new(move || d.borrow_mut().settle().unwrap())));
    assert!(r.pin_at(&at), "premise: a return leaves the forms' mark");
    assert!(r.state().born > was, "premise: published as it was taken");
    ends_past_what_it_loads(&r, "a builder's");
    sees(&r, 1);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// And of one taken beside a cursor of its handle as the writer leaves a run
/// of ordered ingest: the snapshot waits for the table past the run
/// (`Reader::dirty_at`), which is published after its first look, and holds
/// that one.
#[test]
fn a_snapshot_that_waits_out_a_run_beside_a_cursor_holds_what_it_loads() {
    use super::dirty::{set_look, At};
    use std::sync::mpsc::{channel, Receiver};
    fn next<T>(of: &Receiver<T>, what: &str) -> T {
        let most = std::time::Duration::from_secs(60);
        of.recv_timeout(most)
            .unwrap_or_else(|e| panic!("{what}: {e}"))
    }
    let (dir, mut db) = fixture("ends-past-a-run", each_write());
    fill(&mut db, 1);
    for i in 5000..5100u32 {
        db.append(&i.to_be_bytes(), &[1; 100]);
    }
    db.commit().unwrap();
    {
        let _op = db.op();
        assert!(db.mem().ordered, "premise: a run of ordered ingest");
    }
    let r = db.reader().unwrap();
    let (stands, standing) = channel();
    let (cut, is_cut) = channel();
    let (waits, is_waiting) = channel();
    let (taken, is_taken) = channel();
    let (rewritten, is_rewritten) = channel::<()>();
    let reader = std::thread::spawn(move || {
        {
            let c = r.cursor(b"", usize::MAX);
            stands.send(()).unwrap();
            next(&is_cut, "the run's cut");
            set_look(At::RunLeaving, move || waits.send(()).unwrap());
            r.snapshot();
            drop(c);
        }
        ends_past_what_it_loads(&r, "beside a cursor");
        let table = std::sync::Arc::downgrade(&r.state().mem);
        taken.send(()).unwrap();
        next(&is_rewritten, "the later rounds");
        assert!(table.upgrade().is_some(), "the table it holds");
        let mut got = Vec::new();
        r.read_all(&5050u32.to_be_bytes(), |v: &[u8]| got.push(v.to_vec()))
            .unwrap();
        assert_eq!(got, [vec![1; 100]], "a key of the run");
    });
    next(&standing, "the cursor");
    set_look(At::RunCut, move || {
        cut.send(()).unwrap();
        next(&is_waiting, "the snapshot at the run");
    });
    // Under the run's keys, so that the run is left for it.
    db.append(&7u32.to_be_bytes(), &[9; 100]);
    next(&is_taken, "the snapshot");
    for round in 2..5 {
        fill(&mut db, round);
    }
    rewritten.send(()).unwrap();
    reader.join().unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A snapshot let go inside a read of its handle, one taken there or one the
/// read began under, leaves the handle's next no pin and no end of a move's:
/// that one has its own, past what it loads.
#[test]
fn a_snapshot_let_go_inside_a_read_leaves_the_next_its_own_end() {
    for taken_before in [false, true] {
        let what = format!("taken before the read: {taken_before}");
        let (dir, mut db) = fixture("ends-let-go", inline());
        fill(&mut db, 1);
        let r = db.reader().unwrap();
        if taken_before {
            r.snapshot();
        }
        let mut first = true;
        r.scan(b"", 10, |_: &[u8], _: &[u8]| {
            if std::mem::take(&mut first) {
                r.snapshot();
                r.release();
            }
        })
        .unwrap();
        assert_eq!(ends_of(&r), ENDLESS, "{what}: premise: let go");
        fill(&mut db, 2);
        r.snapshot();
        ends_past_what_it_loads(&r, &what);
        sees(&r, 2);
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// An item a snapshot holds, in a list with one a read holds: the sweep
/// that the remembered pin answers for the second leaves the first.
#[test]
fn a_sweep_answered_by_a_reads_pin_leaves_what_a_snapshot_holds() {
    let rd = Readers::new(false);
    let (s, o) = (rd.claim().unwrap(), rd.claim().unwrap());
    rd.bump();
    rd.pin(s);
    rd.close_at(&rd.slots[s]);
    let list = RetireList::new();
    list.push(0, rd.bump(), 0);
    assert_eq!(held(&list, &rd), 1, "the snapshot's");
    rd.bump();
    rd.pin(o);
    list.push(REACHED_OPEN, rd.bump(), 1);
    assert_eq!(held(&list, &rd), 2, "the snapshot's and the read's");
    list.push(REACHED_OPEN, rd.bump(), 2);
    assert_eq!(held(&list, &rd), 3, "answered by the read's pin");
    rd.unpin(o);
    assert_eq!(held(&list, &rd), 1, "the snapshot's");
    rd.release(s);
    assert_eq!(held(&list, &rd), 0);
}

/// A list one pin holds whole is left as it is while the pin has no end,
/// and read again once it has one: what is published after that end goes
/// though the pin stands. Beside what a snapshot holds from before the pin,
/// no pin holds the list whole, and each sweep reads it.
#[test]
fn a_sweep_leaves_a_list_to_a_pin_with_no_end_alone() {
    use super::state::SWEPT_READ;
    let rd = Readers::new(false);
    let list = RetireList::new();
    let read = || {
        let before = SWEPT_READ.with(|n| n.get());
        let left = held(&list, &rd);
        (left, SWEPT_READ.with(|n| n.get()) - before)
    };
    let (s, o) = (rd.claim().unwrap(), rd.claim().unwrap());
    rd.bump();
    rd.pin(o);
    let born = rd.birth();
    list.push(born, rd.bump(), 0);
    assert_eq!(read(), (1, 1), "found held");
    let born = rd.birth();
    list.push(born, rd.bump(), 1);
    assert_eq!(read(), (2, 0), "held with the first");
    rd.close_at(&rd.slots[o]);
    rd.bump();
    let born = rd.birth();
    list.push(born, rd.bump(), 2);
    assert_eq!(read(), (2, 3), "published past the pin's end");
    rd.release(o);
    assert_eq!(read().0, 0);

    rd.pin(s);
    rd.close_at(&rd.slots[s]);
    list.push(0, rd.bump(), 3);
    assert_eq!(read(), (1, 1), "the snapshot's");
    rd.pin(o);
    list.push(REACHED_OPEN, rd.bump(), 4);
    assert_eq!(read(), (2, 2), "the snapshot's and the read's");
    rd.release(s);
    assert_eq!(read(), (1, 2), "the snapshot's part goes");
    assert_eq!(read(), (1, 0), "the read's alone");
    rd.unpin(o);
    assert_eq!(read().0, 0);
}

/// The replaced forms' list is left as it is beside a long scan's end as
/// beside no end, since that holds whatever a commit replaces: one it was
/// found held by with none, and one it was found held by with the end. A
/// snapshot's holds none of them. Another list is read again beside either
/// end, for what it has come to hold since.
#[test]
fn a_sweep_leaves_the_replaced_forms_to_a_long_scans_pin() {
    use super::state::SWEPT_READ;
    for found_open in [true, false] {
        let rd = Readers::new(false);
        let (mut forms, other) = (RetireList::new(), RetireList::new());
        forms.whole = IN_PLACE;
        let read = |list: &RetireList<u32>| {
            let before = SWEPT_READ.with(|n| n.get());
            let left = held(list, &rd);
            (left, SWEPT_READ.with(|n| n.get()) - before)
        };
        let s = rd.claim().unwrap();
        rd.bump();
        rd.pin(s);
        let ends = || rd.close_holding(&rd.slots[s], IN_PLACE);
        if !found_open {
            ends();
        }
        for list in [&forms, &other] {
            list.push(IN_PLACE, rd.bump(), 0);
            assert_eq!(read(list), (1, 1), "found held");
        }
        ends();
        for n in 1..4 {
            for list in [&forms, &other] {
                list.push(IN_PLACE, rd.bump(), n);
            }
            let held = n as usize + 1;
            assert_eq!(read(&forms), (held, 0), "held with the first");
            assert_eq!(read(&other), (held, n as u64 + 1), "read for the last");
        }
        rd.close_at(&rd.slots[s]);
        assert_eq!(read(&forms), (0, 4), "a snapshot's end");
        assert_eq!(read(&other), (0, 4), "a snapshot's end");
        rd.release(s);
    }
}

/// A handle that held a snapshot and released it: its next reads' pins
/// have no end, so that what a publish replaces under one waits for it.
#[test]
fn a_read_after_a_release_is_held_whole() {
    let (dir, mut db) = fixture("snapshot-ends-after-release", inline());
    fill(&mut db, 1);
    let r = db.reader().unwrap();
    r.snapshot();
    r.release();
    let end = r.own().upto.load(AtomicOrdering::SeqCst);
    fill(&mut db, 2);
    let db = std::cell::RefCell::new(db);
    let mut n = 0;
    let mut waits = 0;
    r.scan(b"", 20, |_: &[u8], _: &[u8]| {
        if n == 10 {
            assert_eq!(r.upto.get(), u64::MAX, "premise: a scan that ends nothing");
            let mut db = db.borrow_mut();
            assert_eq!(db.retired_states(), 0, "premise: nothing waits");
            fill(&mut db, 3);
            waits = db.retired_states();
        }
        n += 1;
    })
    .unwrap();
    assert!(waits > 0, "the state under the scan was freed (end {end})");
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The lists' lengths after a sweep of each: what somebody still reaches.
fn waits(sh: &Shared) -> [usize; 5] {
    for l in sh.quiet_lists() {
        l.sweep_past(&sh.readers);
    }
    sh.quiet_lists().map(|l| l.len_quiet())
}

/// Nothing is left in any list, and what was is freed. Waited for, in a store
/// whose segment work or upkeep has a thread of its own: a sweep of that
/// thread's may have a list in its hands. In one without (`inline`) one sweep
/// of the test's leaves none, and is held to it (`waits`).
fn all_gone(sh: &Shared) {
    let left = std::cell::Cell::new([0; 5]);
    let gone = || {
        left.set(waits(sh));
        left.get() == [0; 5]
    };
    crate::bytes::wait_for_with(gone, || format!("the lists to empty: {:?}", left.get()));
}

/// A store whose scans publish its forms, round 1 in it.
fn published(name: &str, opts: Options) -> (std::path::PathBuf, Db) {
    let (dir, mut db) = fixture(name, opts);
    fill(&mut db, 1);
    sees(&db, 1);
    db.put(&5u32.to_be_bytes(), &[1; 100]);
    db.commit().unwrap();
    sees(&db, 1);
    (dir, db)
}

/// A scan of a snapshot holds nothing of the published forms while its
/// callback runs: what the store replaces meanwhile is kept as beside a
/// snapshot that reads nothing, and the scan answers its own state to its
/// end, a scan inside it with it.
#[test]
fn a_snapshots_scan_keeps_no_more_than_the_snapshot() {
    let mut kept = Vec::new();
    for how in ["at rest", "a scan", "a scan with one inside"] {
        let (dir, db) = published("snapshot-ends-scan-holds", inline());
        let r = db.reader().unwrap();
        r.snapshot();
        let sh = db.shared.clone();
        let db = std::cell::RefCell::new(db);
        let mut most = [0; 5];
        let mut rewrite = || {
            for round in 2..8 {
                let mut db = db.borrow_mut();
                fill(&mut db, round);
                sees(&db, round);
                db.put(&5u32.to_be_bytes(), &[round; 100]);
                db.commit().unwrap();
                sees(&db, round);
                for (m, w) in most.iter_mut().zip(waits(&sh)) {
                    *m = (*m).max(w);
                }
            }
        };
        if how == "at rest" {
            rewrite();
        } else {
            let (hit, takes) = (&r.own().hit, &r.own().takes);
            let before = [hit, takes].map(|c| c.load(AtomicOrdering::Relaxed));
            let mut n = 0;
            r.scan(b"", usize::MAX, |_: &[u8], v: &[u8]| {
                assert_eq!(v, [1; 100]);
                if n == 10 {
                    if how == "a scan with one inside" {
                        sees(&r, 1);
                    }
                    rewrite();
                }
                n += 1;
            })
            .unwrap();
            assert_eq!(n, 4000);
            let after = [hit, takes].map(|c| c.load(AtomicOrdering::Relaxed));
            assert!(
                after[0] > before[0] && after[1] > before[1],
                "premise: a scan of the published forms, {before:?} {after:?}"
            );
        }
        assert!(most[0] > 0, "premise: the snapshot's own state waits");
        kept.push(most);
        sees(&r, 1);
        r.release();
        assert_eq!(waits(&sh), [0; 5]);
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert_eq!(kept[1], kept[0], "a scan beside a snapshot at rest");
    assert_eq!(kept[2], kept[0], "a scan inside one");
}

/// Of what waits (`waits`), what a long scan's end holds as a cursor's does:
/// all but the forms.
fn by_the_end(w: [usize; 5]) -> [usize; 4] {
    [w[0], w[1], w[3], w[4]]
}

/// What the store replaces beside a long scan held up in its callback goes as
/// it does beside a cursor at rest over the same state, whatever the scan
/// does meanwhile, its callback's own cursors included, kept or not, and the
/// end of one that stood as the scan began; beside one of a range it goes from
/// where the range is long. Of the forms it keeps what
/// `the_forms_a_long_scan_holds_are_bounded` says. The scan answers its own
/// state to its end. One of a few keys keeps it all until it ends.
#[test]
fn a_long_scan_keeps_no_more_than_a_cursor_over_its_walk() {
    for (name, opts) in batch_stores() {
        let hows = [
            ("a cursor", 0),
            ("a scan", 10),
            ("a scan with one inside", 10),
            ("a scan that drops the cursor it began beside", 10),
            ("a range", 2100),
            ("a range that drops the cursor it began beside", 2100),
            ("a range that makes a cursor", 2100),
            ("a range that makes a cursor and keeps it", 2100),
            ("a few keys", 10),
        ];
        let mut kept = Vec::new();
        for (how, at) in hows {
            let (dir, db) = published(&format!("scan-keeps-{name}"), opts.clone());
            let r = db.reader().unwrap();
            let sh = db.shared.clone();
            let db = std::cell::RefCell::new(db);
            let mut rounds = Vec::new();
            let mut rewrite = || {
                for round in 2..8 {
                    let mut db = db.borrow_mut();
                    let mut most = [0; 5];
                    fill(&mut db, round);
                    sees(&db, round);
                    for from in 5..8u32 {
                        db.put(&from.to_be_bytes(), &[round; 100]);
                        db.commit().unwrap();
                        sees(&db, round);
                        // A handle's first scan publishes its snapshot over
                        // the last.
                        sees(&db.reader().unwrap(), round);
                        for (m, w) in most.iter_mut().zip(waits(&sh)) {
                            *m = (*m).max(w);
                        }
                    }
                    rounds.push(most);
                }
            };
            let mut n = 0;
            let beside = how.ends_with("the cursor it began beside");
            let mut cursor = beside.then(|| r.cursor(b"", 1));
            let mut see = |_: &[u8], v: &[u8]| {
                assert_eq!(v, [1; 100], "{name}, {how}");
                n += 1;
                if n == 1 {
                    drop(cursor.take());
                    if how.starts_with("a range that makes a cursor") {
                        cursor = Some(r.cursor(b"", 1));
                    }
                    if !how.ends_with("keeps it") {
                        cursor = None;
                    }
                }
                if n == at {
                    if how == "a scan with one inside" {
                        sees(&r, 1);
                    }
                    rewrite();
                }
            };
            let past = [0xff; 5];
            let walked = match how {
                "a cursor" => {
                    let _c = r.cursor(b"", usize::MAX);
                    rewrite();
                    at
                }
                _ if how.starts_with("a range") => {
                    r.scan_range(b"", &past, usize::MAX, &mut see).unwrap()
                }
                "a few keys" => r.scan(b"", 20, &mut see).unwrap(),
                _ => r.scan(b"", usize::MAX, &mut see).unwrap(),
            };
            assert_eq!(cursor.is_some(), how.ends_with("keeps it"), "premise");
            drop(cursor);
            assert_eq!(walked, n, "{name}, {how}");
            assert!(n >= at, "premise: {name}, {how}: held at a key");
            kept.push(rounds);
            sees(&r, 7);
            assert_eq!(waits(&sh), [0; 5], "{name}, {how}: and nothing after");
            drop(r);
            drop(db);
            let _ = std::fs::remove_dir_all(&dir);
        }
        let ends = |i: usize| kept[i].iter().map(|w| by_the_end(*w)).collect::<Vec<_>>();
        assert!(ends(0)[0][0] > 0, "premise: its own state waits");
        for (i, (how, _)) in hows.iter().enumerate().skip(1) {
            let (first, last) = (kept[i][0], kept[i][5]);
            if *how == "a few keys" {
                assert!(last[0] > 2 * ends(0)[5][0], "{name}: {kept:?}");
                assert!(last[3] > first[3], "{name}: premise: {kept:?}");
            } else {
                assert_eq!(ends(i), ends(0), "{name}: {how} beside a cursor");
            }
        }
    }
}

/// A long scan walks the published forms where they lie, as any read's scan
/// does, with no pin of a look's and none made its own. So the form its
/// callback runs over waits for it, though a commit replaces it. A published
/// scan snapshot does not, of the state the scan began at or of a later one:
/// the scan walks by an `Arc` of its own, and each snapshot is of every key
/// not yet sealed, one a commit where a new handle scans after each.
#[test]
fn a_long_scan_holds_the_forms_it_walks_and_no_scan_snapshot() {
    for (name, opts) in batch_stores() {
        let (dir, db) = published(&format!("scan-in-place-{name}"), opts);
        let sh = db.shared.clone();
        let r = db.reader().unwrap();
        let took = || r.own().takes.load(AtomicOrdering::Relaxed);
        sees(&r, 1);
        let (before, own) = (took(), r.fs().cache_bytes.get());
        sees(&r, 1);
        let blocks = r.state().forms[0].len() as u64;
        assert!(took() >= before + blocks, "{name}: walked where they lie");
        assert_eq!(r.fs().cache_bytes.get(), own, "{name}: a form of its own");
        // The snapshots looked at, kept so that no two have one address.
        let looked = std::cell::RefCell::new(Vec::new());
        {
            let _op = db.op();
            looked.borrow_mut().push(db.adopt_snapshot());
        }
        let db = std::cell::RefCell::new(db);
        // The words of the state published last, over the first block.
        let words = |st: &State| {
            let form = st.forms[0][0].load(AtomicOrdering::Acquire);
            (
                form as usize,
                st.snap.load(AtomicOrdering::Acquire) as usize,
            )
        };
        // A quarter of the keys written over, across every block, and the
        // scans that publish what they find: a handle's first its snapshot,
        // over the last.
        let rewrite = |from: u32, round: u8| {
            let mut db = db.borrow_mut();
            for i in (from..4000).step_by(4) {
                db.put(&i.to_be_bytes(), &[round; 100]);
            }
            db.commit().unwrap();
            sees_all(&db);
            sees_all(&db.reader().unwrap());
            let _op = db.op();
            looked.borrow_mut().push(db.adopt_snapshot());
            words(db.state())
        };
        let waiting = || {
            let _ = waits(&sh);
            let forms = walked(&sh, &sh.retired_forms, |f| f.0 as usize);
            (forms, walked(&sh, &sh.retired_snaps, |s| s.0 as usize))
        };
        let mut n = 0;
        r.scan(b"", usize::MAX, |_: &[u8], v: &[u8]| {
            assert_eq!(v, [1; 100], "{name}: key {n}");
            n += 1;
            if n != 10 {
                return;
            }
            assert!(a_scans(ends_of(&r)), "{name}: premise: a long one");
            assert!(!r.reaching.get(), "{name}: under a look's pin");
            let (form, snap) = words(r.state());
            assert!(form != 0 && snap != 0, "{name}: premise: published");
            let now = rewrite(1, 2);
            assert!(now.0 != form && now.1 != snap, "{name}: premise: replaced");
            assert_eq!(words(r.state()), now, "{name}: premise: in its state");
            let (forms, snaps) = waiting();
            assert!(forms.contains(&form), "{name}: the form walked went");
            assert!(snaps.is_empty(), "{name}: a snapshot of its state's");
            // One the handle looks at waits for the look.
            let look = r.reach();
            let seen = r.snap_of(r.state()) as usize;
            assert_ne!(rewrite(2, 2).1, seen, "{name}: premise: replaced");
            assert!(waiting().1.contains(&seen), "{name}: one looked at went");
            drop(look);
            assert!(waiting().1.is_empty(), "{name}: past the look");
            // And in states published since.
            for round in 3..8 {
                fill(&mut db.borrow_mut(), round);
                let first = rewrite(1, round);
                let then = rewrite(2, round);
                assert!(first.1 != 0 && then.1 != first.1, "{name}: premise");
                assert!(waiting().1.is_empty(), "{name}: of a later state's");
            }
        })
        .unwrap();
        assert_eq!(n, 4000, "{name}");
        assert_eq!(waits(&sh), [0; 5], "{name}: nothing after");
        drop((r, db));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A commit beside a long scan leaves the replaced forms that wait for the
/// scan where they are, however many: none of them is read again for the
/// ones it adds.
#[test]
fn a_commit_beside_a_long_scan_reads_none_of_the_forms_it_holds() {
    use super::state::SWEPT_READ;
    let (dir, db) = published("scan-forms-read", inline());
    let sh = db.shared.clone();
    let (r, o) = (db.reader().unwrap(), db.reader().unwrap());
    sees(&o, 1);
    let db = std::cell::RefCell::new(db);
    let (mut n, mut held, mut read) = (0, Vec::new(), 0);
    r.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {
        n += 1;
        if n != 10 {
            return;
        }
        let mut db = db.borrow_mut();
        for i in 0..4000u32 {
            db.put(&i.to_be_bytes(), &[1; 100]);
        }
        db.commit().unwrap();
        sees(&db, 1);
        for i in 0..40u32 {
            db.put(&(i * 100).to_be_bytes(), &[1; 100]);
            db.commit().unwrap();
            if i == 0 {
                read = SWEPT_READ.with(|n| n.get());
            }
            held.push(sh.retired_forms.len());
        }
        read = SWEPT_READ.with(|n| n.get()) - read;
    })
    .unwrap();
    assert!(
        held[0] > 30 && held[39] >= held[0] + 39,
        "premise: forms held, and one more a commit: {held:?}"
    );
    assert!(read < held[0] as u64, "{read} read, {held:?} held");
    assert_eq!(waits(&sh), [0; 5]);
    drop((r, o, db));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A range that is found long gives its pin its end there, over a walk part
/// way through: what was replaced until then and could still be reached waits
/// for its end, what is published and replaced from there does not, and the
/// range goes on over the state it began at.
#[test]
fn a_range_found_long_keeps_nothing_made_since() {
    for (name, opts) in each_store() {
        let (dir, mut db) = published(&format!("range-late-{name}"), opts);
        let r = db.reader().unwrap();
        let sh = db.shared.clone();
        let mut round = 1;
        let mut rewrite = |rounds: u8| {
            for _ in 0..rounds {
                round += 1;
                fill(&mut db, round);
                sees(&db, round);
            }
            waits(&sh)
        };
        let (mut n, mut kept) = (0, Vec::new());
        r.scan_range(b"", &[0xff; 5], usize::MAX, |_: &[u8], v: &[u8]| {
            of_its_state(&r, 1, v, name);
            n += 1;
            match n {
                10 => {
                    assert_eq!(ends_of(&r), ENDLESS, "{name}: premise: short yet");
                    kept.push(rewrite(1));
                    kept.push(rewrite(3));
                }
                2100 => {
                    assert!(a_scans(ends_of(&r)), "{name}: premise: long");
                    kept.push(rewrite(1));
                    kept.push(rewrite(6));
                }
                _ => {}
            }
        })
        .unwrap();
        assert_eq!(n, 4000, "{name}");
        assert!(kept[1][0] > kept[0][0], "{name}: premise: kept {kept:?}");
        let [then, last] = [kept[2], kept[3]];
        assert_eq!(by_the_end(last), by_the_end(then), "{name}: {kept:?}");
        sees(&r, round);
        assert_eq!(waits(&sh), [0; 5], "{name}: and nothing after");
        drop((r, db));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A block a snapshot's scan took of the published ones is the handle's
/// own from there: its next scan takes none, and after a release and more
/// commits the handle reads them right.
#[test]
fn a_form_a_snapshot_took_serves_its_next_scans() {
    let (dir, mut db) = published("snapshot-ends-took", inline());
    let r = db.reader().unwrap();
    r.snapshot();
    let takes = || r.own().takes.load(AtomicOrdering::Relaxed);
    sees(&r, 1);
    let first = takes();
    assert!(first > 0, "premise: forms taken");
    assert_eq!(
        r.own().built.load(AtomicOrdering::Relaxed),
        0,
        "every block was published, the clean ones by the table's word"
    );
    sees(&r, 1);
    assert_eq!(takes(), first, "taken once");
    r.release();
    for i in 0..4000u32 {
        db.put(&i.to_be_bytes(), &[2; 100]);
        if i % 100 == 99 {
            db.commit().unwrap();
            r.scan(b"", 200, |_: &[u8], _: &[u8]| {}).unwrap();
        }
    }
    sees(&r, 2);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A snapshot's handle takes a published form where the published table
/// has reached its position and the form is of it, and no other: each of
/// the words that say so, moved in turn.
#[test]
fn a_form_is_taken_by_the_words_that_vouch_for_it() {
    let (dir, db) = published("snapshot-ends-vouched", inline());
    let r = db.reader().unwrap();
    let null = std::ptr::null_mut();
    let part = |r: &Reader| {
        r.state().forms[0]
            .iter()
            .position(|s| !s.load(AtomicOrdering::Relaxed).is_null())
            .expect("premise: a form published")
    };
    {
        let _op = r.entered();
        assert!(r.adopt_form(0, part(&r)).is_none(), "under `Latest`");
    }
    r.snapshot();
    let _op = r.entered();
    let (st, b) = (r.state(), part(&r));
    let bound = r.forms_bound().unwrap();
    assert!(bound > 0 && st.forms_at.load(AtomicOrdering::Relaxed) == bound);
    let slot = &st.forms[0][b];
    let was = slot.load(AtomicOrdering::Relaxed);
    // SAFETY: the state's own, and nothing publishes while the test runs.
    let form = unsafe { &*was }.form.clone();
    let wide = std::sync::Arc::new(Cached::Wide(WideBlock {
        sorted: Vec::new(),
        seen: 0,
        covered: false,
        walks: 0,
        rent_keys: 0,
        heavy: false,
        short: false,
        counted_by: CountedBy::new(),
    }));
    // The table's position, whether it is complete, the block's form and
    // the form's position; and whether it is taken.
    let table = [
        (bound, true, Some((&form, bound)), true),
        (bound, false, Some((&form, bound)), true),
        (bound + 1, false, Some((&form, bound)), true),
        (bound - 1, true, Some((&form, bound - 1)), false),
        (FORMS_AT_NONE, true, Some((&form, bound)), false),
        (bound + 1, true, Some((&form, bound + 1)), false),
        (bound, true, Some((&wide, 0)), false),
        (bound, true, None, true),
        (bound + 1, true, None, true),
        (bound, false, None, false),
        (bound - 1, true, None, false),
    ];
    for (i, (at, complete, f, takes)) in table.into_iter().enumerate() {
        let p = f.map_or(null, |(form, at)| {
            Box::into_raw(Box::new(CanonicalForm {
                form: form.clone(),
                bytes: 0,
                at,
            }))
        });
        st.forms_at.store(at, AtomicOrdering::Relaxed);
        st.forms_complete.store(complete, AtomicOrdering::Relaxed);
        slot.store(p, AtomicOrdering::Relaxed);
        let took = r.adopt_form(0, b);
        assert_eq!(took.is_some(), takes, "row {i}");
        if let Some(took) = took {
            let want = if f.is_some() { &form } else { &r.fs().clean };
            assert!(std::sync::Arc::ptr_eq(&took, want), "row {i}");
        }
        slot.store(was, AtomicOrdering::Relaxed);
        if !p.is_null() {
            // SAFETY: made above, and out of the slot again.
            drop(unsafe { Box::from_raw(p) });
        }
    }
    st.forms_at.store(bound, AtomicOrdering::Relaxed);
    drop(_op);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A handle that lets its snapshot go and takes another inside its own
/// reads keeps, from the read's end, what one that does so between reads
/// keeps.
#[test]
fn a_snapshot_taken_inside_a_read_keeps_what_one_between_reads_does() {
    let mut kept = Vec::new();
    for inside in [false, true] {
        let (dir, mut db) = fixture("snapshot-ends-refresh", inline());
        fill(&mut db, 1);
        let sh = db.shared.clone();
        let r = db.reader().unwrap();
        r.snapshot();
        let mut seen = Vec::new();
        for round in 2..8 {
            fill(&mut db, round);
            let refresh = || {
                r.release();
                r.snapshot();
            };
            if inside {
                let mut first = true;
                r.scan(b"", 10, |_: &[u8], _: &[u8]| {
                    if std::mem::take(&mut first) {
                        refresh();
                    }
                })
                .unwrap();
            } else {
                refresh();
            }
            // As the operation's end left them, with no sweep after it.
            seen.push(sh.retired.len());
            assert!(r.state().born <= r.upto.get());
            sees(&r, round);
        }
        kept.push(seen);
        r.release();
        assert_eq!(waits(&sh), [0; 5]);
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert_eq!(kept[1], kept[0], "inside a read, and between two");
    assert_eq!(kept[0].last(), Some(&0));
}

/// A look of a snapshot's handle is an ordinary read to the quiet sweep,
/// which looks again while it stands and leaves nothing it held once it
/// has ended, the handle looking again since or not.
#[test]
fn a_quiet_sweep_beside_a_snapshots_looks_leaves_nothing() {
    let (dir, db) = published("snapshot-ends-quiet", inline());
    let r = db.reader().unwrap();
    r.snapshot();
    let sh = db.shared.clone();
    let look = r.reach();
    let i = r.look_slot.get().expect("a slot for the look");
    retire_bumped(
        &sh.readers,
        &sh.retired_heads,
        REACHED_OPEN,
        std::sync::Arc::new(HeadsBuf {
            p: blocks::alloc(1 << 20, false, true).unwrap(),
            len: 1 << 20,
            of: u64::MAX,
        }),
    );
    assert_eq!(sh.sweep_quiet(false), QuietEnd::Floor, "a read in flight");
    drop(look);
    // Again, as a handle that scans and scans does.
    let look = r.reach();
    assert_eq!(r.look_slot.get(), Some(i), "one slot for them all");
    assert_eq!(sh.sweep_quiet(false), QuietEnd::Sleep);
    assert_eq!(sh.retired_heads.len(), 0, "left under a look begun since");
    drop(look);
    drop(r);
    assert_eq!(sh.readers.slots[i].epoch.load(AtomicOrdering::SeqCst), 0);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a handle kept goes at its drop and waits for no later sweep, since
/// the store's thread, gone quiet over a snapshot's pin, makes none: with
/// nothing else on the handle, in the operation of a cursor given to
/// `std::mem::forget`, which nobody ends, and where the snapshot was released
/// beside that cursor.
#[test]
fn a_dropped_handle_leaves_nothing_whatever_it_forgot() {
    for (forgets, releases) in [(false, false), (true, false), (true, true)] {
        let what = format!("a cursor forgotten: {forgets}, released beside it: {releases}");
        let (dir, mut db) = fixture("snapshot-ends-forgotten", inline());
        let sh = db.shared.clone();
        fill(&mut db, 1);
        let r = db.reader().unwrap();
        r.snapshot();
        if forgets {
            std::mem::forget(r.cursor(b"", usize::MAX));
        }
        fill(&mut db, 2);
        if releases {
            r.release();
        }
        assert!(waits(&sh)[0] > 0, "{what}: premise: its state waits");
        // A look at the allocator, owed until nothing holds what was given up.
        sh.owe_trim(1);
        drop(r);
        let left = sh.quiet_lists().map(|l| l.len_quiet());
        assert_eq!(left, [0; 5], "{what}");
        let look = [&sh.trim_owed, &sh.trim_asked].map(|n| n.load(AtomicOrdering::Relaxed));
        assert_eq!(look[0], look[1], "{what}: the look it owed is asked for");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What a store that has dropped kept for a read is swept with no thread of it
/// left to: for a cursor of its own given to `std::mem::forget`, as it drops, and
/// for a handle's cursor or long scan that stood over the drop, as that ends. For
/// a read of a few keys that did, as its handle drops.
#[test]
fn a_dropped_store_leaves_nothing_behind_the_read_that_kept_it() {
    use std::cell::RefCell;
    for reads in [
        "its own",
        "a cursor",
        "a cursor to its end",
        "a scan",
        "a few",
    ] {
        let (dir, mut db) = fixture("ends-dropped", inline());
        let sh = db.shared.clone();
        fill(&mut db, 1);
        let r = db.reader().unwrap();
        let waits_now = || sh.quiet_lists().map(|l| l.len_quiet());
        // Written over, and dropped, under the read.
        let drops = |mut db: Db| {
            fill(&mut db, 2);
            assert!(waits(&sh)[0] > 0, "{reads}: premise: a state waits");
            drop(db);
        };
        let db = RefCell::new(Some(db));
        let scan = |limit: usize| {
            r.scan(b"", limit, |_: &[u8], _: &[u8]| {
                db.borrow_mut().take().into_iter().for_each(&drops)
            })
            .unwrap();
        };
        match reads {
            "its own" => {
                let db = db.borrow_mut().take().expect("the store");
                std::mem::forget(db.cursor(b"", usize::MAX));
                drops(db);
            }
            "a scan" => scan(usize::MAX),
            "a few" => scan(10),
            _ => {
                let mut c = r.cursor(b"", usize::MAX);
                drops(db.borrow_mut().take().expect("the store"));
                assert!(waits_now()[0] > 0, "{reads}: premise: kept for it");
                while reads == "a cursor to its end" && c.next_value().unwrap().is_some() {}
                if reads == "a cursor" {
                    drop(c);
                }
            }
        }
        if reads == "a few" {
            assert!(waits_now()[0] > 0, "{reads}: premise: left to the handle");
            drop(r);
        }
        assert_eq!(waits_now(), [0; 5], "{reads}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Nor behind a long scan that moved its handle, which took the end its pin had
/// away, whichever move it was; nor behind one begun under `Isolation::Dirty`,
/// whose pin has none.
#[test]
fn a_dropped_store_leaves_nothing_behind_a_long_scan_that_moved_its_handle() {
    for by in [
        "dirty",
        "a snapshot let go",
        "a snapshot",
        "a write",
        "none",
    ] {
        let opts = match by {
            "a write" => each_write(),
            _ => inline(),
        };
        let (dir, mut db) = fixture("ends-dropped-moved", opts);
        let sh = db.shared.clone();
        fill(&mut db, 1);
        let r = db.reader().unwrap();
        if by == "none" {
            r.set_isolation(Isolation::Dirty);
        }
        let db = std::cell::RefCell::new(Some(db));
        r.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {
            let Some(mut db) = db.borrow_mut().take() else {
                return;
            };
            let ended = r.upto.get() != u64::MAX;
            assert_eq!(ended, by != "none", "{by}: premise: a long scan's end");
            match by {
                "dirty" => r.set_isolation(Isolation::Dirty),
                "a snapshot" => r.snapshot(),
                "a snapshot let go" => {
                    r.snapshot();
                    r.release();
                }
                "a write" => {
                    let _ = r.put(b"k", b"v").unwrap();
                }
                _ => {}
            }
            fill(&mut db, 2);
            assert!(waits(&sh)[0] > 0, "{by}: premise: a state waits");
            drop(db);
        })
        .unwrap();
        // Its own state is the snapshot's to keep, and no other.
        let left = sh.quiet_lists().map(|l| l.len_quiet());
        assert_eq!(left[0], usize::from(by == "a snapshot"), "{by}: {left:?}");
        r.release();
        let left = sh.quiet_lists().map(|l| l.len_quiet());
        assert_eq!(left, [0; 5], "{by}");
        drop(r);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A read made inside another read sees what the live table of the state that
/// one began with has taken since, where handles write that table; one the
/// store's writer alone writes it reads as it was when the first began.
#[test]
fn a_read_inside_a_read_sees_what_its_states_shared_table_took() {
    for shared in [false, true] {
        let (d, mut db) = fixture(&format!("inside-table-{shared}"), each_write());
        let r = db.reader().unwrap();
        db.append(b"a", b"1");
        db.commit().unwrap();
        if shared {
            while !r.put(b"a", b"2").unwrap() {
                db.commit().unwrap();
            }
        }
        {
            let _op = r.entered();
            assert_eq!(r.state().mem.shared.is_some(), shared, "premise");
        }
        let mut inside = None;
        r.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {
            if inside.is_none() {
                db.append(b"b", b"1");
                db.commit().unwrap();
                inside = Some(r.read_all(b"b", |_: &[u8]| {}).unwrap());
            }
        })
        .unwrap();
        assert_eq!(inside, Some(u64::from(shared)), "shared: {shared}");
        drop((r, db));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A release that finds the list in a census's hands leaves nothing behind:
/// the census makes the sweep the release could not, which in a store at rest
/// is the last there is.
#[test]
fn a_release_beside_a_census_leaves_nothing() {
    let (dir, mut db) = fixture("snapshot-ends-census", inline());
    fill(&mut db, 1);
    let r = db.reader().unwrap();
    let sh = db.shared.clone();
    r.snapshot();
    fill(&mut db, 2);
    sh.retired.sweep(&sh.readers);
    assert_eq!(sh.retired.len(), 1, "premise: the snapshot's state waits");
    let mut seen = 0;
    sh.retired.census(&sh.readers, |_| {
        seen += 1;
        r.release();
    });
    assert_eq!(seen, 1, "premise: released inside the walk");
    assert_eq!(sh.retired.len(), 0, "the state left behind");
    sees(&r, 2);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A snapshot let go while an older one's handle looks at what is replaced
/// in place leaves nothing: the look's pin is at the epoch as it stands,
/// past what the later snapshot alone held, and its end sweeps nothing.
#[test]
fn a_release_beside_an_older_snapshots_look_leaves_nothing() {
    let (dir, mut db) = fixture("snapshot-ends-beside", inline());
    fill(&mut db, 1);
    let (older, later) = (db.reader().unwrap(), db.reader().unwrap());
    let sh = db.shared.clone();
    older.snapshot();
    fill(&mut db, 2);
    later.snapshot();
    fill(&mut db, 3);
    sh.retired.sweep(&sh.readers);
    assert_eq!(sh.retired.len(), 2, "premise: a state for each");
    let look = older.reach();
    later.release();
    assert_eq!(sh.retired.len(), 1, "the later one's state left behind");
    drop(look);
    sees(&older, 1);
    drop((older, later));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A state nothing holds but a snapshot gives up the tables it lists for
/// the upkeep's look, and one an ordinary read holds keeps them until that
/// read has ended.
#[test]
fn a_state_snapshots_alone_hold_gives_up_the_tables_before_it() {
    let (dir, mut db) = fixture("snapshot-ends-replaced", inline());
    fill(&mut db, 1);
    let (r, o) = (db.reader().unwrap(), db.reader().unwrap());
    let sh = db.shared.clone();
    r.snapshot();
    let held = r.held.load(AtomicOrdering::Relaxed);
    // SAFETY: the snapshot's pin holds it.
    let held = unsafe { &*held };
    let table = std::sync::Arc::new(
        MemTable::new(BlockShape {
            index_populated: false,
            seed: crate::db::test_seed(),
            pool: None,
            tables: None,
        })
        .unwrap(),
    );
    held.replaced().push(table.clone());
    let slot = o.slot.unwrap();
    sh.readers.pin(slot);
    fill(&mut db, 2);
    waits(&sh);
    assert_eq!(std::sync::Arc::strong_count(&table), 2, "a read may look");
    sh.readers.unpin(slot);
    waits(&sh);
    assert_eq!(std::sync::Arc::strong_count(&table), 1, "no snapshot does");
    assert!(sh.retired.len() > 0, "premise: the state itself waits");
    sees(&r, 1);
    drop((r, o));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A form file and a copy of the heads given up and wanted again in a
/// segment a snapshot holds: the one it keeps serves again, and there is
/// never a second.
#[test]
fn what_a_snapshot_keeps_of_a_segment_serves_it_again() {
    let (dir, mut db) = fixture(
        "snapshot-ends-again",
        Options {
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            partition_bytes: Some(128 << 10),
            ..inline()
        },
    );
    fill(&mut db, 1);
    db.zpages_settle().unwrap();
    let sh = db.shared.clone();
    let (seg, other) = {
        let _op = db.op();
        assert!(db.segs().len() > 1, "premise: two segments");
        (db.segs()[0].clone(), db.segs()[1].clone())
    };
    let r = db.reader().unwrap();
    assert!(z_take_cell(&sh, &seg, true), "premise: a form file");
    assert!(!z_take_back(&sh, &seg), "freed, with nobody to keep it");
    seg.z_declined.store(0, AtomicOrdering::Relaxed);
    db.zpages_settle().unwrap();
    r.snapshot();
    let was = std::ptr::from_ref(seg.z.get().expect("premise: attached"));
    assert!(seg.own_heads(&sh), "premise: the heads copied");
    for _ in 0..5 {
        assert!(z_take_cell(&sh, &seg, true));
        assert!(heads_retire(&sh, &seg));
        assert_eq!(sh.retired_z.len(), 1);
        let made = other.own_heads(&sh);
        assert!(made && sh.retired_heads.len() == 1, "another's copy");
        assert!(heads_retire(&sh, &other));
        assert!(z_take_back(&sh, &seg));
        assert!(std::ptr::eq(was, seg.z.get().unwrap()));
        assert!(seg.own_heads(&sh));
        assert_eq!((sh.retired_z.len(), sh.retired_heads.len()), (0, 1));
        sees(&r, 1);
    }
    // Another segment's is not taken, nor one out of service.
    assert!(z_take_cell(&sh, &seg, true));
    assert!(z_take_cell(&sh, &other, false));
    assert!(!z_take_back(&sh, &other));
    assert!(z_take_back(&sh, &seg));
    seg.z.get().unwrap().fail(0);
    assert!(z_take_cell(&sh, &seg, true));
    assert!(!z_take_back(&sh, &seg));
    seg.z_declined.store(0, AtomicOrdering::Relaxed);
    db.zpages_settle().unwrap();
    assert_eq!(sh.retired_z.len(), 2);
    // One whose file is no longer the segment's is not taken either.
    assert!(z_take_cell(&sh, &seg, false));
    assert!(!z_take_back(&sh, &seg));
    assert_eq!(sh.retired_z.len(), 3);
    r.release();
    assert_eq!(waits(&sh), [0; 5]);
    drop((seg, other, r));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The live table a landing makes over one the writer handed is stamped
/// as any other.
#[test]
fn a_landings_table_is_stamped() {
    let (dir, mut db) = fixture(
        "snapshot-ends-landing-table",
        Options {
            adaptive_shape: true,
            seal_bytes: 1 << 40,
            partition_bytes: Some(64 << 20),
            ..Options::default()
        },
    );
    for i in 0..4000u32 {
        db.put(&(i * 7919 % 4000).to_be_bytes(), &[1; 100]);
    }
    db.commit().unwrap();
    let before = db.seal_waits().landing_tables;
    db.sync().unwrap();
    crate::bytes::wait_for("the handed table's replacing", || db.tail_swaps() != (0, 0));
    db.settle().unwrap();
    assert_eq!(
        db.seal_waits().landing_tables - before,
        1,
        "premise: the landing made the live table"
    );
    let r = db.reader().unwrap();
    r.snapshot();
    let (born, end) = (r.state().mem.born, r.upto.get());
    assert!(
        born > 0 && born <= end,
        "the landing's table {born} of {end}"
    );
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// And the one a rollback makes.
#[test]
fn a_rollbacks_table_is_stamped() {
    let (dir, mut db) = fixture("snapshot-ends-rollback-table", inline());
    fill(&mut db, 1);
    let was = {
        let _op = db.op();
        db.state().mem.born
    };
    // Out of order, which no run of ordered ingest takes.
    db.put(b"b", b"1");
    db.put(b"a", b"1");
    db.rollback().unwrap();
    let r = db.reader().unwrap();
    r.snapshot();
    assert!(!r.state().mem.ordered, "premise: a table of the hashed way");
    let (born, end) = (r.state().mem.born, r.upto.get());
    assert!(
        born > was && born <= end,
        "the rollback's table {born}, after {was}, of {end}"
    );
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A segment returned to the plain mapping (`Db::key_check_return`) is one
/// no older snapshot reaches: what is replaced in it waits for none.
#[test]
fn a_returned_segment_is_stamped() {
    let opts = Options {
        upkeep: Upkeep::Inline,
        publish_in_background: false,
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        key_check: crate::KeyCheck::AtFirstRead,
        ..Options::default()
    };
    let (dir, mut db) = fixture("snapshot-ends-returned", opts.clone());
    fill(&mut db, 1);
    db.zpages_settle().unwrap();
    db.close().unwrap();
    let mut db = Db::open(&dir, opts).unwrap();
    let before = db.reader().unwrap();
    before.snapshot();
    let first = |db: &Db| {
        let _op = db.op();
        db.segs()[0].clone()
    };
    let old = first(&db);
    db.settle().unwrap();
    db.zpages_settle().unwrap();
    let new = first(&db);
    assert!(!std::sync::Arc::ptr_eq(&old, &new), "premise: returned");
    let sh = db.shared.clone();
    let born = new.born.load(AtomicOrdering::Relaxed);
    let end = before.upto.get();
    assert!(z_take_cell(&sh, &new, false), "premise: a form file");
    let waits = sh.retired_z.len();
    assert_eq!(
        waits, 0,
        "held by a snapshot that ends at {end}, before the segment, stamped {born}"
    );
    drop((old, new, before));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a store replaces beside a standing cursor is freed as it goes, but
/// for what the cursor reads: the states that wait and the files that stay
/// come to no more after many rounds than after a few, under a cipher as in
/// the clear.
#[test]
fn what_is_replaced_beside_a_standing_cursor_goes_whatever_its_files_are() {
    for (name, opts) in each_store() {
        let opts = Options {
            partition_bytes: Some(128 << 10),
            ..opts
        };
        let (dir, mut db) = fixture(&format!("cursor-keeps-{name}"), opts);
        fill(&mut db, 1);
        let r = db.reader().unwrap();
        let c = r.cursor(b"", usize::MAX);
        let mut kept = Vec::new();
        for round in 2..=13 {
            fill(&mut db, round);
            db.settle().unwrap();
            kept.push(waits(&db.shared));
        }
        assert!(
            kept[2][0] > 0,
            "{name}: premise: the cursor keeps its state"
        );
        assert_eq!(kept[2], kept[11], "{name}: {kept:?}");
        sees(&r, 1);
        drop(c);
        sees(&r, 13);
        assert_eq!(
            waits(&db.shared),
            [0; 5],
            "{name}: and nothing once it goes"
        );
        drop((r, db));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The builder ahead holds the state it builds over and nothing published
/// since: what the store replaces while it stands goes as beside a cursor at
/// rest, tables, segments, forms and the blocks of the live table it reads
/// among it, and the forms it makes once it goes on are of its own state.
#[test]
fn a_builder_ahead_keeps_its_own_state_and_nothing_since() {
    for (name, opts) in batch_stores() {
        a_builder_keeps(name, opts);
    }
}

fn a_builder_keeps(name: &str, opts: Options) {
    let opts = Options {
        partition_bytes: Some(128 << 10),
        l0_trigger: 64,
        scan_cache_ahead: true,
        scan_cache_ahead_min_blocks: 0,
        // No scan of the test's starts another.
        ahead_in_core_scans_div: 1,
        ..opts
    };
    let (dir, mut db) = fixture(&format!("builder-keeps-{name}"), opts);
    // A third of the keys, over every block.
    let third = |db: &mut Db, from: u32, round: u8| {
        for i in (from..4000).step_by(3) {
            db.put(&i.to_be_bytes(), &[round; 100]);
        }
        db.commit().unwrap();
    };
    // Partitions, a piece over them and keys of the live table over them.
    fill(&mut db, 1);
    third(&mut db, 0, 1);
    db.seal().unwrap();
    db.settle().unwrap();
    third(&mut db, 1, 1);
    let sh = db.shared.clone();
    db.hold_ahead(true);
    let (blocks, segs, mem) = {
        let _op = db.op();
        let st = db.state();
        assert!(st.parts > 2, "premise: {name}: partitions");
        assert!(st.segs.len() > st.parts, "premise: {name}: a piece");
        db.start_ahead();
        let segs: Vec<_> = st.segs.iter().map(std::sync::Arc::downgrade).collect();
        let blocks: usize = st.segs[..st.parts].iter().map(|s| s.blocks()).sum();
        (blocks, segs, std::sync::Arc::downgrade(&st.mem))
    };
    crate::bytes::wait_for("the builder in its hold", || {
        sh.ahead_stands.load(AtomicOrdering::Acquire)
    });
    assert!(sh.readers.a_caller_holds(), "premise: {name}: its pin");
    // The keys it has yet to read written over where they lie, and then
    // every table, piece and partition of its state replaced, with the forms
    // the writer's scans make published for a handle that scans, which takes
    // them.
    let o = db.reader().unwrap();
    sees(&o, 1);
    let takes = || o.own().takes.load(AtomicOrdering::Relaxed);
    let before = takes();
    let mut kept = Vec::new();
    for round in 2..=13 {
        for _ in 0..3 {
            third(&mut db, 1, round);
        }
        fill(&mut db, round);
        for k in 5..8u32 {
            sees(&db, round);
            db.put(&k.to_be_bytes(), &[round; 100]);
            db.commit().unwrap();
        }
        sees(&o, round);
        kept.push(waits(&sh));
    }
    assert!(takes() > before, "premise: {name}: forms published");
    assert!(
        kept[2][0] > 0,
        "premise: {name}: the builder keeps its state"
    );
    assert_eq!(kept[2], kept[11], "{name}: {kept:?}");
    assert!(!sh.readers.a_caller_stands(), "{name}: a pin with an end");
    assert!(
        segs.iter().all(|s| s.strong_count() > 0) && mem.strong_count() > 0,
        "{name}: a segment or the table of its state is gone"
    );
    db.hold_ahead(false);
    let (mut forms, mut values) = (0, 0);
    {
        let _op = db.op();
        let ahead = db.r.fs().ahead.borrow();
        let a = ahead.as_ref().expect("the builder nobody has stopped");
        let mut see = |_: &[u8], v: &[u8]| {
            assert_eq!(v, [1; 100], "{name}: a value of another state's");
            values += 1;
        };
        for built in a.rx.iter() {
            for f in built.forms {
                forms += 1;
                match f.form {
                    Cached::Block(b) => assert!(b.walk(0, usize::MAX, &mut see) > 0),
                    Cached::Sparse(s) => s
                        .ents
                        .iter()
                        .for_each(|e| s.each_value(e, |v| see(s.key(e), v))),
                    _ => unreachable!("a form of no keys"),
                }
            }
        }
    }
    assert_eq!(forms, blocks, "{name}: a form a block");
    assert!(values >= 2 * 4000 / 3, "{name}: {values} values");
    // Gone, and what it kept with it.
    crate::bytes::wait_for("the builder's state to go", || {
        let _ = waits(&sh);
        segs.iter().all(|s| s.strong_count() == 0) && mem.strong_count() == 0
    });
    sees(&db, 13);
    sees(&o, 13);
    drop((o, db));
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a segment gave up under a scan of an older snapshot's is not taken
/// back by the segment returned in its place, which is stamped past that
/// snapshot's end: given up again from there, no pin would hold it, and the
/// scan still walks it. The form file and the copy of the heads.
#[test]
fn a_returned_segment_takes_nothing_an_older_snapshot_walks() {
    let opts = Options {
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        key_check: crate::KeyCheck::AtFirstRead,
        ..inline()
    };
    let (dir, mut db) = fixture("snapshot-ends-returned-back", opts.clone());
    fill(&mut db, 1);
    db.zpages_settle().unwrap();
    db.close().unwrap();
    let mut db = Db::open(&dir, opts).unwrap();
    let sh = db.shared.clone();
    let first = |db: &Db| {
        let _op = db.op();
        db.segs()[0].clone()
    };
    let old = first(&db);
    let r = db.reader().unwrap();
    r.snapshot();
    let mut n = 0;
    let mut f = |_: &[u8], v: &[u8]| {
        assert_eq!(v, [1; 100]);
        n += 1;
        if n > 1 {
            return;
        }
        // Released under the scan, as the hot-raw rule releases one.
        let walked: *const zfile::ZFile = old.z.get().expect("premise: attached");
        // SAFETY: the cell's count stands; this one is given up below.
        let walked = unsafe {
            std::sync::Arc::increment_strong_count(walked);
            std::sync::Arc::from_raw(walked)
        };
        assert!(z_take_cell(&sh, &old, true), "premise: a form file");
        assert!(old.own_heads(&sh), "premise: the heads copied");
        let heads = old.heads.lock().unwrap().clone().unwrap();
        assert!(heads_retire(&sh, &old));
        let held = || {
            let counts = std::sync::Arc::strong_count(&walked) > 1;
            (counts, std::sync::Arc::strong_count(&heads) > 1)
        };
        waits(&sh);
        assert_eq!(held(), (true, true), "premise: kept for the scan");
        db.settle().unwrap();
        let new = first(&db);
        assert!(!std::sync::Arc::ptr_eq(&old, &new), "premise: returned");
        assert!(new.z.get().is_none(), "premise: with no form file");
        for round in 0..3 {
            // Wanted again there, and given up again.
            let _ = z_take_back(&sh, &new);
            new.own_heads(&sh);
            z_take_cell(&sh, &new, true);
            assert!(heads_retire(&sh, &new), "round {round}: a copy of its own");
            waits(&sh);
            assert_eq!(held(), (true, true), "round {round}: under the scan");
        }
    };
    r.scan(b"", usize::MAX, &mut f).unwrap();
    assert_eq!(n, 4000);
    r.release();
    assert_eq!(waits(&sh), [0; 5]);
    drop((old, r));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A snapshot let go while a census has the retired states in its hands:
/// the release's sweep finds the list taken and leaves its part, and the
/// census frees what waited, in a store that does nothing more.
#[test]
fn a_census_beside_a_release_leaves_nothing_behind() {
    let rd = Readers::new(false);
    let s = rd.claim().unwrap();
    rd.pin(s);
    let list = RetireList::new();
    list.push(0, rd.bump(), 0u32);
    list.sweep(&rd);
    assert_eq!(list.len(), 1, "premise: the pin holds it");
    let mut seen = 0;
    list.census(&rd, |_| {
        seen += 1;
        rd.unpin(s);
        list.sweep(&rd);
        assert_eq!(list.len(), 1, "premise: the list was taken");
    });
    assert_eq!((seen, list.len()), (1, 0));
}

/// What commits and scans replace in place in the state a snapshot
/// holds, while it is still the current one, is freed under it.
#[test]
fn what_is_replaced_in_a_snapshots_own_state_is_freed_under_it() {
    let (dir, mut db) = fixture("snapshot-ends-own-state", inline());
    fill(&mut db, 1);
    sees(&db, 1);
    db.put(&5u32.to_be_bytes(), &[1; 100]);
    db.commit().unwrap();
    sees(&db, 1);
    let r = db.reader().unwrap();
    r.snapshot();
    let own = db.shared.state.load(AtomicOrdering::Acquire);
    let mut waits = Vec::new();
    for i in 0..50u32 {
        db.put(&(i * 7 + 1).to_be_bytes(), &[1; 100]);
        db.commit().unwrap();
        sees(&db, 1);
        let w = db.retired_waiting();
        waits.push(w.0 + w.1);
    }
    assert_eq!(
        own,
        db.shared.state.load(AtomicOrdering::Acquire),
        "premise: the snapshot's own state is the current one"
    );
    assert!(*waits.last().unwrap() <= 4, "{waits:?}");
    sees(&r, 1);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The index a table outgrows (`MemTable::reclaim`) waits for a snapshot
/// that holds the table, and not for one taken before the table was.
#[test]
fn an_index_outgrown_waits_for_the_snapshots_that_hold_its_table() {
    for holds in [false, true] {
        let (dir, mut db) = fixture("snapshot-ends-index", inline());
        let r = db.reader().unwrap();
        if !holds {
            r.snapshot();
        }
        fill(&mut db, 1);
        // A key below the store's greatest, so that no run opens.
        db.put(&5u32.to_be_bytes(), &[1; 100]);
        db.commit().unwrap();
        if holds {
            r.snapshot();
        }
        let mut waits = 0;
        let was = {
            let _op = db.op();
            db.mem().index().expect("a hashed table").slots.len()
        };
        for i in 0..40_000u32 {
            db.put(&(i.wrapping_mul(2_654_435_761)).to_be_bytes(), &[1; 8]);
            if i % 1000 == 999 {
                db.commit().unwrap();
                let mem = {
                    let _op = db.op();
                    db.mem().clone()
                };
                waits = waits.max(mem.retired.with(db.wkey.writing(), |l| l.len()));
            }
        }
        let now = {
            let _op = db.op();
            db.mem().index().expect("a hashed table").slots.len()
        };
        assert!(
            now >= was * 4,
            "premise: the index grew twice, {was} to {now}"
        );
        if holds {
            assert!(
                waits >= 2,
                "freed under the snapshot that holds it: {waits}"
            );
        } else {
            // The last one outgrown, which the put that replaced it holds.
            assert!(
                waits <= 1,
                "{waits} held by a snapshot older than the table"
            );
        }
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A census asked of a handle that holds a snapshot follows what a publish
/// replaces in place, and leaves the snapshot's end where it was.
#[test]
fn a_census_of_a_snapshots_handle_leaves_its_end() {
    let (dir, mut db) = fixture("snapshot-ends-census-handle", inline());
    fill(&mut db, 1);
    sees(&db, 1);
    db.put(&5u32.to_be_bytes(), &[1; 100]);
    db.commit().unwrap();
    sees(&db, 1);
    let r = db.reader().unwrap();
    r.snapshot();
    let end = r.own().upto.load(AtomicOrdering::SeqCst);
    assert!(!r.memory_census().is_empty());
    assert_eq!(r.own().upto.load(AtomicOrdering::SeqCst), end);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sweep under a snapshot's pin alone, the sweep fencing for the pins
/// (`asym`): what it frees it frees on a look past its barrier, since a
/// read's pin the look before it missed may hold it.
#[test]
fn a_sweep_under_a_snapshot_alone_fences_before_it_frees() {
    let rd = Readers::new(true);
    if !rd.asym {
        return;
    }
    let s = rd.claim().unwrap();
    rd.bump();
    rd.pin(s);
    rd.close_at(&rd.slots[s]);
    let list = RetireList::new();
    list.push(REACHED_OPEN, rd.bump(), 0);
    let before = rd.barriers.load(AtomicOrdering::Relaxed);
    assert_eq!(held(&list, &rd), 0, "past the snapshot's end");
    assert!(
        rd.barriers.load(AtomicOrdering::Relaxed) > before,
        "freed on a look no barrier came before"
    );
}

/// A cursor over the whole store whose handle's pin has no end: made inside
/// a scan of the handle's and kept past it (`Reader::cursor_ends`).
fn endless(r: &Reader) -> Cursor<'_> {
    let mut made = None;
    let mut f = |_: &[u8], _: &[u8]| {
        made.get_or_insert_with(|| r.cursor(b"", usize::MAX));
    };
    r.scan(b"", 1, &mut f).unwrap();
    assert_eq!(r.upto.get(), u64::MAX, "premise: no end");
    made.unwrap()
}

/// A cursor made inside a scan of its handle's and kept past it, whose pin
/// has no end (`Reader::cursor_ends`), stands beside commits and scans that would publish every block anew each time:
/// the replaced forms it holds keep a quarter of the cache's budget and
/// what stood published as they passed it, and no more however many rounds
/// go by; the scans beside it answer right; and once it is gone the forms
/// are published again.
#[test]
fn the_forms_a_standing_cursor_holds_are_bounded() {
    let budget = 1 << 20;
    let (dir, mut db) = published(
        "snapshot-ends-cursor",
        Options {
            scan_cache_bytes: budget,
            ..inline()
        },
    );
    let sh = db.shared.clone();
    let (r, o, s) = (
        db.reader().unwrap(),
        db.reader().unwrap(),
        db.reader().unwrap(),
    );
    let mut c = endless(&r);
    assert!(c.next_value().unwrap().is_some());
    let stood = forms_past_a_budget(&mut db, budget, [&o, &s]);
    // The cursor goes on over what it began with.
    let mut n = 1;
    while let Some((_, v)) = c.next_value().unwrap() {
        assert_eq!(v, [1; 100]);
        n += 1;
    }
    assert_eq!(n, 4000);
    drop(c);
    assert_eq!(waits(&sh), [0; 5]);
    assert_eq!(sh.retired_forms.bytes.load(AtomicOrdering::Relaxed), 0);
    // A handle's claim publishes what was owed, with no write between.
    let last = db.reader().unwrap();
    let again = standing(&db);
    assert!(again > stood / 2, "published again: {again}");
    sees(&last, 11);
    drop(last);
    sees(&o, 11);
    drop((r, o, s));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A long scan held up in its callback, which walks the published forms where
/// they lie, holds no more of those replaced than a cursor whose pin has no
/// end, and goes on over what it began with.
#[test]
fn the_forms_a_long_scan_holds_are_bounded() {
    let budget = 1 << 20;
    let (dir, db) = published(
        "snapshot-ends-scan-forms",
        Options {
            scan_cache_bytes: budget,
            ..inline()
        },
    );
    let sh = db.shared.clone();
    let [r, o, s] = [(); 3].map(|()| db.reader().unwrap());
    let db = std::cell::RefCell::new(db);
    let mut n = 0;
    r.scan(b"", usize::MAX, |_: &[u8], v: &[u8]| {
        assert_eq!(v, [1; 100]);
        n += 1;
        if n == 10 {
            assert!(a_scans(ends_of(&r)), "premise: a long one");
            forms_past_a_budget(&mut db.borrow_mut(), budget, [&o, &s]);
        }
    })
    .unwrap();
    assert_eq!(n, 4000);
    assert_eq!(waits(&sh), [0; 5]);
    assert_eq!(sh.retired_forms.bytes.load(AtomicOrdering::Relaxed), 0);
    sees(&r, 11);
    drop((r, o, s, db));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The bytes of the forms the last state publishes.
fn standing(db: &Db) -> usize {
    let _op = db.op();
    db.state().forms_bytes.load(AtomicOrdering::Relaxed)
}

/// Rounds of commits and scans, by the writer and two handles, which publish
/// every block anew many times, beside a pin the caller holds: what the pin
/// keeps of the forms is held to a quarter of `budget` and what stood
/// published, whose most is answered.
fn forms_past_a_budget(db: &mut Db, budget: usize, [o, s]: [&Reader; 2]) -> usize {
    let sh = db.shared.clone();
    let kept = || sh.retired_forms.bytes.load(AtomicOrdering::Relaxed);
    let (mut most, mut stood) = (0, standing(db));
    for round in 2..12u8 {
        for from in 0..40u32 {
            for i in 0..100u32 {
                db.put(&(i * 40 + from).to_be_bytes(), &[round; 100]);
            }
            db.commit().unwrap();
            // The writer's scan files the commit and publishes what it
            // rewrote.
            assert_eq!(
                db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap(),
                4000
            );
            db.put(&5u32.to_be_bytes(), &[round; 100]);
            db.commit().unwrap();
            stood = stood.max(standing(db));
            most = most.max(kept());
        }
        sees(db, round);
        sees(o, round);
        s.snapshot();
        sees(s, round);
        s.release();
        assert_eq!(
            {
                let mut n = 0;
                sh.retired_forms.census(&sh.readers, |f| {
                    // SAFETY: the walk's while it runs.
                    n += unsafe { &*f.0 }.bytes
                });
                n
            },
            kept(),
            "the count of what waits"
        );
    }
    assert!(most > budget / 4, "premise: the bound passed, {most}");
    assert!(
        most <= budget / 4 + 2 * stood,
        "{most} bytes wait under a budget of {budget}, {stood} standing"
    );
    stood
}

/// The bytes of the forms the census finds, each at its first owner: the
/// writer's table, the handles', the state, what waits retired, and the
/// retired states last.
fn forms_of(db: &Db, owners: &[&str]) -> usize {
    db.memory_census()
        .iter()
        .filter(|(k, _)| k.ends_with("_len") && owners.iter().any(|o| k.starts_with(o)))
        .map(|(_, v)| *v as usize)
        .sum()
}

fn forms_allocated(db: &Db) -> usize {
    forms_of(db, &["tab_", "tabshared_", "pub_", "retf_", "rets_"])
}

/// The forms a retired state alone keeps, which the bound does not count.
fn forms_uncounted(db: &Db) -> usize {
    forms_of(db, &["rets_"])
}

/// Under a cursor at rest whose pin has no end a pass that files writes to every block copies
/// no more of the forms the pin holds than a share of the cache's budget:
/// past it a block is walked from its sources, by the writer and by every
/// handle, until the pin goes.
#[test]
fn a_pass_beside_a_standing_cursor_copies_a_share_of_the_forms() {
    let budget = 800 << 10;
    copies_a_share(
        "snapshot-ends-pass",
        budget,
        Options {
            scan_cache_bytes: budget,
            ..inline()
        },
    );
}

/// The share is of the store's own budget as it opened, and not of what
/// that has grown to since from room that may have gone
/// (`Reader::grow_auto_budget`).
#[test]
fn a_grown_budget_lets_a_standing_cursor_hold_no_more() {
    let budget = 400 << 10;
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_budget(64 << 20);
    copies_a_share(
        "snapshot-ends-grown",
        budget,
        Options {
            scan_cache_auto_bytes: budget,
            scan_cache_auto_room: true,
            zpages_inject: Some(inject),
            ..inline()
        },
    );
}

/// What a cursor at rest keeps of the forms is held to the share across
/// freezes, whose states publish no form, so that no publish retires what
/// the state before one held.
#[test]
fn freezes_beside_a_standing_cursor_keep_a_share_of_the_forms() {
    let budget = 1 << 20;
    let (dir, mut db) = published(
        "snapshot-ends-freezes",
        Options {
            scan_cache_bytes: budget,
            ..inline()
        },
    );
    let sh = db.shared.clone();
    let r = db.reader().unwrap();
    let round = |db: &mut Db, round: u8| {
        // A fifth of the blocks, another each round.
        let from = u32::from(round) % 5 * 800;
        for i in from..from + 800 {
            db.put(&i.to_be_bytes(), &[round; 100]);
        }
        db.commit().unwrap();
        db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
        db.flush().unwrap();
    };
    for n in 2..12 {
        round(&mut db, n);
    }
    let before = forms_allocated(&db);
    let mut c = endless(&r);
    assert!(c.next_value().unwrap().is_some());
    let mut most = 0;
    for n in 12..42 {
        round(&mut db, n);
        most = most.max(forms_allocated(&db));
        assert_eq!(forms_uncounted(&db), 0, "round {n}");
    }
    assert!(before > budget / 4, "premise: {before} bytes of forms");
    assert!(
        most <= before + budget / 4 + (32 << 10),
        "{before} bytes of forms before the cursor and {most} beside it"
    );
    let mut n = 1;
    while c.next_value().unwrap().is_some() {
        n += 1;
    }
    assert_eq!(n, 4000);
    drop(c);
    assert_eq!(waits(&sh), [0; 5]);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same where the writer drops its forms whole after each freeze, and
/// builds them all again over the states a cursor keeps with theirs.
#[test]
fn forms_dropped_whole_beside_a_standing_cursor_are_counted() {
    let budget = 1 << 20;
    let (dir, mut db) = published(
        "snapshot-ends-dropped",
        Options {
            scan_cache_bytes: budget,
            ..inline()
        },
    );
    let sh = db.shared.clone();
    let r = db.reader().unwrap();
    let round = |db: &mut Db, round: u8| {
        for i in (0..4000u32).step_by(3) {
            db.put(&i.to_be_bytes(), &[round; 100]);
        }
        db.commit().unwrap();
        db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
        db.put(&5u32.to_be_bytes(), &[round; 100]);
        db.commit().unwrap();
        let most = forms_allocated(db);
        db.flush().unwrap();
        let _op = db.op();
        db.drop_blocks();
        most
    };
    let before = (2..6).map(|n| round(&mut db, n)).max().unwrap();
    let mut c = endless(&r);
    assert!(c.next_value().unwrap().is_some());
    let most = (6..36).map(|n| round(&mut db, n)).max().unwrap();
    assert!(before > budget / 8, "premise: {before} bytes of forms");
    // The forms that passed the share were a round's.
    assert!(
        most <= 2 * before + budget / 4,
        "{before} bytes of forms a round before the cursor and {most} beside it"
    );
    drop(c);
    assert_eq!(waits(&sh), [0; 5]);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// With no budget to take a share of, what a cursor at rest keeps is a
/// fixed least or a share of what the writer's cache holds.
#[test]
fn a_store_with_no_budget_bounds_what_a_standing_cursor_holds() {
    let (dir, mut db) = published(
        "snapshot-ends-no-budget",
        Options {
            scan_cache_auto: false,
            ..inline()
        },
    );
    let sh = db.shared.clone();
    let kept = || sh.retired_forms.bytes.load(AtomicOrdering::Relaxed);
    let round = |db: &mut Db, round: u8| {
        for i in 0..4000u32 {
            db.put(&i.to_be_bytes(), &[round; 100]);
        }
        db.commit().unwrap();
        sees(db, round);
        db.put(&5u32.to_be_bytes(), &[round; 100]);
        db.commit().unwrap();
    };
    let r = db.reader().unwrap();
    round(&mut db, 2);
    round(&mut db, 3);
    let before = forms_allocated(&db);
    let mut c = endless(&r);
    assert!(c.next_value().unwrap().is_some());
    let mut most = 0;
    for n in 4..40 {
        round(&mut db, n);
        most = most.max(kept());
    }
    let least = HELD_FORMS_LEAST;
    assert!(
        most > least / 2 && most <= least + before,
        "{most} bytes kept, {before} stood"
    );
    drop(c);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A form the writer lets go of is retired where the state does not publish
/// it, and is the next publish's to retire where it does; the writer's
/// drop of all it holds leaves none to that publish.
#[test]
fn a_form_the_writer_lets_go_of_is_retired_once() {
    let (dir, mut db) = published("snapshot-ends-leave", inline());
    for i in (0..4000u32).step_by(7) {
        db.put(&i.to_be_bytes(), &[2; 100]);
    }
    db.commit().unwrap();
    sees_all(&db);
    for _ in 0..2 {
        db.put(&5u32.to_be_bytes(), &[2; 100]);
        db.commit().unwrap();
        sees_all(&db);
    }
    let r = db.reader().unwrap();
    sees_all(&r);
    let sh = db.shared.clone();
    let kept = || sh.retired_forms.bytes.load(AtomicOrdering::Relaxed);
    let _op = db.op();
    let own = |b: usize| {
        let tables = db.fs().tables.borrow();
        let held = tables[0].borrow();
        held.as_ref().unwrap().slots[b].clone().unwrap()
    };
    let (one, two) = (own(0), own(1));
    assert_eq!(kept(), 0);
    assert!(!db.leave_form(0, 0, &one), "published");
    assert_eq!(kept(), 0);
    assert!(db.leave_form(0, 0, &two), "another is published there");
    assert!(db.leave_form(usize::MAX, 0, &one), "none is");
    assert_eq!(kept(), db.fbytes(&one) + db.fbytes(&two));
    assert_eq!(db.own_at_close(), kept() + db.fs().cache_bytes.get());
    {
        let tables = db.fs().tables.borrow();
        let mut held = tables[0].borrow_mut();
        let t = held.as_mut().unwrap();
        let bytes = db.fbytes(t.slots[2].as_ref().unwrap());
        db.convert_settled(0, 2, t);
        assert!(matches!(t.slots[2].as_deref(), Some(Cached::Block(_))));
        assert_eq!(sh.own().forms_over.load(AtomicOrdering::Relaxed), bytes);
        // One the state publishes no more, held by a reader's walk: retired
        // by the mark that replaced it, and again as the writer lets go of
        // it, and counted once.
        let walked = t.slots[3].clone().unwrap();
        let (before, len) = (kept(), sh.retired_forms.len());
        db.publish_marker(0, 3);
        assert_eq!(kept(), before + db.fbytes(&walked), "marked");
        db.unlist(0, 3, t);
        assert_eq!(kept(), before + db.fbytes(&walked), "unlisted");
        assert_eq!(sh.retired_forms.len(), len + 2, "premise: twice");
    }
    db.drop_blocks();
    assert_eq!(sh.own().forms_over.load(AtomicOrdering::Relaxed), 0);
    drop((one, two, _op, r));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A form the writer alone holds, which no state has published, goes with the
/// writer's let go: a pass that makes a copy of it, or finds that it comes to
/// more than one holds, counts nothing among what others keep. One that a
/// reader's walk holds as well is counted there, once.
#[test]
fn a_form_the_writer_alone_holds_is_no_others_to_keep() {
    let opts = Options {
        forms_convert_from: 4,
        forms_convert_reads: 1000,
        ..inline()
    };
    let (dir, mut db) = fixture("snapshot-ends-alone", opts);
    for i in 0..4000u32 {
        // The third and the fourth block's copies would hold too much.
        let long = if i == 129 || i == 193 {
            FORM_RUN_MAX + 1
        } else {
            100
        };
        db.put(&i.to_be_bytes(), &vec![1; long]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.shared.await_owed_landing();
    sees_all(&db);
    for i in (0..4000u32).step_by(7) {
        db.put(&i.to_be_bytes(), &[2; 100]);
    }
    db.commit().unwrap();
    sees_all(&db);
    let sh = db.shared.clone();
    let kept = || sh.retired_forms.bytes.load(AtomicOrdering::Relaxed);
    // By the fill, and by a settle, which finds the block's copy too large.
    for b in 0..4 {
        let (filled, walked) = (b < 2, b % 2 == 1);
        {
            let _op = db.op();
            let tables = db.fs().tables.borrow();
            assert!(tables[0].borrow().as_ref().unwrap().slots[b].is_some());
            db.publish_marker(0, b);
        }
        db.sweep_retired_forms();
        assert_eq!(kept(), 0, "premise: what the state had is gone");
        let _op = db.op();
        let bytes = {
            let tables = db.fs().tables.borrow();
            let mut held = tables[0].borrow_mut();
            let t = held.as_mut().unwrap();
            let form = t.slots[b].as_ref().unwrap();
            assert!(matches!(&**form, Cached::Sparse(_)), "premise: deltas");
            assert_eq!(std::sync::Arc::strong_count(form), 1, "premise: alone");
            t.reads[b] = 1000;
            db.fbytes(form)
        };
        let slot = |b: usize| {
            let tables = db.fs().tables.borrow();
            let held = tables[0].borrow();
            held.as_ref().unwrap().slots[b].clone()
        };
        let walk = walked.then(|| slot(b).unwrap());
        if filled {
            let snap = db.fs().scan_keys.borrow().as_ref().unwrap().1.clone();
            db.complete_forms(&snap);
            assert!(matches!(slot(b).as_deref(), Some(Cached::Block(_))), "made");
        } else {
            let tables = db.fs().tables.borrow();
            db.convert_settled(0, b, tables[0].borrow_mut().as_mut().unwrap());
            drop(tables);
            assert!(slot(b).is_none(), "premise: more than a form holds");
        }
        assert_eq!(kept(), if walked { bytes } else { 0 }, "block {b}");
        drop(walk);
        drop(_op);
        db.sweep_retired_forms();
        sees_all(&db);
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The shed to a budget lets go of a form of another partition than the one
/// in hand as it does of one of that partition's own.
#[test]
fn a_form_shed_from_another_partition_is_retired_as_well() {
    let budget = 64 << 20;
    let (dir, db) = published(
        "snapshot-ends-shed",
        Options {
            partition_bytes: Some(64 << 10),
            scan_cache_bytes: budget,
            ..inline()
        },
    );
    let mut db = db;
    for i in (0..4000u32).step_by(7) {
        db.put(&i.to_be_bytes(), &[2; 100]);
    }
    db.commit().unwrap();
    sees_all(&db);
    db.commit().unwrap();
    let _op = db.op();
    let kept = || {
        let bytes = &db.shared.retired_forms.bytes;
        bytes.load(AtomicOrdering::Relaxed)
    };
    let tables = db.fs().tables.borrow();
    // What readers' walks hold of the second partition, which the state
    // publishes no more.
    let walked: Vec<_> = {
        let second = tables[1].borrow();
        let slots = &second.as_ref().unwrap().slots;
        (0..slots.len()).filter_map(|b| slots[b].clone()).collect()
    };
    for b in 0..walked.len() {
        db.publish_marker(1, b);
    }
    let of = |forms: &[std::sync::Arc<Cached>]| -> usize {
        let forms = forms.iter().filter(|f| !matches!(***f, Cached::Clean));
        forms.map(|f| db.fbytes(f)).sum()
    };
    let bytes = of(&walked);
    assert!(bytes > 0, "premise");
    let before = kept();
    let mut held = tables[0].borrow_mut();
    let t = held.as_mut().unwrap();
    // No form of the first is published either, nor held but by its table.
    for b in 0..t.slots.len() {
        db.publish_marker(0, b);
    }
    let own = kept() - before;
    db.set_cache_bytes(db.fs().cache_bytes.get() + budget);
    db.shed(0, 0, t);
    drop(held);
    let left = tables[1].borrow();
    assert!(left.as_ref().unwrap().slots.iter().all(|s| s.is_none()));
    assert_eq!(kept(), before + own + bytes);
    drop(left);
    drop((walked, tables, _op));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

fn sees_all(r: &Reader) {
    assert_eq!(
        r.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap(),
        4000
    );
}

/// Past the share nobody makes a form or a larger one of what stands: not a
/// scan, a pass that files, the fill or the builder ahead. The count of
/// what waits is raised by hand, so that all of them are asked past it.
#[test]
fn past_the_share_no_form_is_made() {
    let budget = 8 << 20;
    let ahead = |upkeep| Options {
        scan_cache_ahead: true,
        scan_cache_ahead_min_blocks: 0,
        ahead_in_core_scans_div: 0,
        scan_cache_bytes: budget,
        upkeep,
        ..Options::default()
    };
    let scans = Options {
        forms_from_reader_scans: 0,
        ..Options::default()
    };
    // With a handle to publish to every form of the writer's is held by the
    // state too, and with none it is the writer's alone.
    for (n, (opts, live)) in [
        (inline(), true),
        (inline(), false),
        (scans.clone(), true),
        (scans, false),
        (ahead(Upkeep::Inline), true),
        (ahead(Upkeep::Background(1)), true),
    ]
    .into_iter()
    .enumerate()
    {
        let (dir, mut db) = published(
            &format!("snapshot-ends-makers-{n}"),
            Options {
                // The store's own: a budget given binds, and a bound cache
                // converts nothing.
                scan_cache_auto_bytes: budget,
                seal_bytes: 256 << 20,
                ..opts
            },
        );
        let r = live.then(|| db.reader().unwrap());
        // `per` writes to a block a commit, and every way a form is asked for.
        let round = |db: &mut Db, round: u8, per: u32| {
            for i in (0..4000u32).filter(|i| i % 64 < per) {
                db.put(&i.to_be_bytes(), &[round; 100]);
            }
            db.commit().unwrap();
            if let Some(r) = &r {
                sees_all(r);
            }
            // A short one, which starts the builder ahead of it.
            db.scan(b"", 3, |_: &[u8], _: &[u8]| {}).unwrap();
            db.settle().unwrap();
            sees_all(db);
        };
        let sh = db.shared.clone();
        let past = |by: usize| {
            let bytes = &sh.retired_forms.bytes;
            bytes.store(by, AtomicOrdering::Relaxed);
        };
        // The writer's sparse forms and its copies.
        let made = |db: &Db| {
            let (_, sparse, copies, _) = db.block_cache_kinds();
            (sparse, copies)
        };
        for i in 2..6 {
            round(&mut db, i, 6);
        }
        assert_eq!(made(&db), (63, 0), "{n}: premise");
        past(budget);
        for (i, per) in [(6, 12), (7, 24), (8, 40)] {
            round(&mut db, i, per);
            let (sparse, copies) = made(&db);
            assert_eq!(copies, 0, "{n}: made larger at {per} a block");
            assert!(!live || sparse == 0, "{n}: {sparse} copied to write into");
        }
        // A state anew, which the builder starts at once for each.
        db.flush().unwrap();
        {
            let _op = db.op();
            db.drop_blocks();
        }
        for i in 9..12 {
            round(&mut db, i, 6);
            assert_eq!(made(&db), (0, 0), "{n}: made anew");
        }
        past(0);
        for i in 12..12 + SHARE_TURNS as u8 {
            round(&mut db, i, 6);
        }
        let (sparse, copies) = made(&db);
        assert_eq!(sparse + copies, 63, "{n}: made again within it");
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The tables of partitions a merge rewrote go whole, and the forms in them
/// that the state before it alone keeps, for a cursor, are counted.
#[test]
fn forms_of_partitions_rewritten_beside_a_standing_cursor_are_counted() {
    let (dir, mut db) = published(
        "snapshot-ends-rebase",
        Options {
            partition_bytes: Some(64 << 10),
            l0_trigger: 1,
            ..inline()
        },
    );
    let r = db.reader().unwrap();
    // A form for every block, published.
    for round in 2..4 {
        for i in (0..4000u32).step_by(7) {
            db.put(&i.to_be_bytes(), &[round; 100]);
        }
        db.commit().unwrap();
        sees_all(&db);
    }
    db.commit().unwrap();
    let layout = |db: &Db| {
        let _op = db.op();
        db.state().layout.clone()
    };
    let before = layout(&db);
    let held = forms_allocated(&db);
    assert!(held > 64 << 10, "premise: {held} bytes of forms");
    let mut c = endless(&r);
    assert!(c.next_value().unwrap().is_some());
    // A key more in every block, so that each is cut anew.
    for i in (0..4000u32).step_by(16) {
        db.put(&[&i.to_be_bytes()[..], b"+"].concat(), &[4; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.scan(b"", 1, |_: &[u8], _: &[u8]| {}).unwrap();
    let after = layout(&db);
    assert!(
        before.iter().all(|l| !after.contains(l)),
        "premise: {before:?} and {after:?}"
    );
    // A job that ends lets go of the state it started from; what the cursor
    // keeps stays.
    let t = std::time::Instant::now();
    while forms_uncounted(&db) > 0 {
        let left = forms_uncounted(&db);
        assert!(t.elapsed().as_secs() < 20, "{left} bytes uncounted");
        std::thread::yield_now();
    }
    drop(c);
    drop((r, db));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The bound under the store's own threads: freezes, merges and the
/// upkeep's fills beside a cursor at rest, with every kind of form.
#[test]
fn merges_and_fills_beside_a_standing_cursor_keep_a_share_of_the_forms() {
    for upkeep in [Upkeep::Background(1), Upkeep::Inline] {
        let budget = 2 << 20;
        let (dir, mut db) = published(
            &format!("snapshot-ends-merges-{upkeep:?}"),
            Options {
                scan_cache_bytes: budget,
                upkeep,
                seal_bytes: 256 << 10,
                partition_bytes: Some(64 << 10),
                l0_trigger: 2,
                ..Options::default()
            },
        );
        let (r, o) = (db.reader().unwrap(), db.reader().unwrap());
        let mut x = 1u32;
        // New keys as well, for partitions to be cut anew.
        let mut keys = 4000u32;
        let mut round = |db: &mut Db, round: u8, most: &mut usize| {
            for _ in 0..8 {
                for _ in 0..500 {
                    x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                    db.put(&((x >> 8) % keys).to_be_bytes(), &[round; 100]);
                }
                db.commit().unwrap();
                keys += 50;
                db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
                o.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
                *most = forms_allocated(db).max(*most);
            }
        };
        let (mut before, mut most) = (0, 0);
        for n in 2..12 {
            round(&mut db, n, &mut before);
        }
        let mut c = endless(&r);
        assert!(c.next_value().unwrap().is_some());
        for n in 12..52 {
            round(&mut db, n, &mut most);
        }
        assert!(
            most <= 2 * before + budget / 4,
            "{upkeep:?}: {before} bytes of forms before the cursor and {most} beside it"
        );
        drop(c);
        drop((r, o));
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A caller stands where its pin has no end: a snapshot's, which reaches
/// nothing published since, does not, nor does the engine's own.
#[test]
fn a_caller_stands_with_no_end_alone() {
    for (name, opts) in each_store() {
        a_caller_stands(name, opts);
    }
}

fn a_caller_stands(name: &str, opts: Options) {
    let (dir, mut db) = fixture(&format!("snapshot-ends-stands-{name}"), opts);
    // A key for the scan that makes the cursor.
    db.put(b"k", b"v");
    db.commit().unwrap();
    let stands = || db.shared.readers.a_caller_stands();
    let r = db.reader().unwrap();
    assert!(!stands(), "a handle at rest");
    r.snapshot();
    assert!(!stands(), "a snapshot");
    r.release();
    {
        let _op = db.op();
        assert!(!stands(), "the writer");
    }
    {
        let mut c = endless(&r);
        let _ = c.next_value().unwrap();
        assert!(stands(), "{name}: a cursor made in a scan");
    }
    {
        let mut c = r.cursor(b"", usize::MAX);
        let _ = c.next_value().unwrap();
        assert!(
            !stands(),
            "{name}: a cursor at rest reaches its state alone"
        );
    }
    let mut seen = 0;
    r.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {
        seen += 1;
        assert!(a_scans(ends_of(&r)), "{name}: premise: a long scan");
        assert!(stands(), "{name}: a long scan walks forms in place");
    })
    .unwrap();
    assert_eq!(seen, 1, "premise: a key");
    assert!(!stands());
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same where the writes stay in the live table, so that a block with
/// no form is one a scan and a fill would build with bytes of its own, by
/// the writer's thread and by the upkeep's.
#[test]
fn nothing_is_built_beside_a_standing_cursor_past_the_share() {
    for upkeep in [Upkeep::Inline, Upkeep::Background(1)] {
        let budget = 800 << 10;
        let (dir, mut db) = published(
            &format!("snapshot-ends-built-{upkeep:?}"),
            Options {
                scan_cache_bytes: budget,
                upkeep,
                forms_from_reader_scans: 0,
                ..inline()
            },
        );
        let sh = db.shared.clone();
        let (r, o) = (db.reader().unwrap(), db.reader().unwrap());
        // Every third key, a few to a block's form, and the rest as filled.
        let filed = |db: &mut Db, round: u8| {
            for from in 0..4 {
                for i in (from * 3..4000u32).step_by(12) {
                    db.put(&i.to_be_bytes(), &[round; 100]);
                }
                db.commit().unwrap();
                db.scan(b"", 1, |_: &[u8], _: &[u8]| {}).unwrap();
            }
        };
        let look = |r: &Reader, round: u8| {
            let mut n = 0u32;
            r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
                assert_eq!(k, n.to_be_bytes());
                assert_eq!(
                    v,
                    [if n.is_multiple_of(3) { round } else { 1 }; 100],
                    "key {n}"
                );
                n += 1;
            })
            .unwrap();
            assert_eq!(n, 4000);
        };
        for _ in 0..2 {
            filed(&mut db, 2);
            look(&db, 2);
        }
        let before = forms_allocated(&db);
        let mut c = endless(&r);
        assert!(c.next_value().unwrap().is_some());
        let mut most = 0;
        for round in 3..9 {
            filed(&mut db, round);
            most = most.max(forms_allocated(&db));
            look(&db, round);
            most = most.max(forms_allocated(&db));
            look(&o, round);
        }
        assert!(
            most <= before + budget / 4 + (32 << 10),
            "{upkeep:?}: {before} bytes of forms before the cursor and {most} beside it"
        );
        while c.next_value().unwrap().is_some() {}
        drop(c);
        all_gone(&sh);
        look(&db, 8);
        let after = forms_allocated(&db);
        assert!(
            after > before / 2,
            "{upkeep:?}: built again: {after} of {before}"
        );
        look(&o, 8);
        drop((r, o));
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn copies_a_share(name: &str, budget: usize, opts: Options) {
    let (dir, mut db) = published(name, opts);
    let sh = db.shared.clone();
    let (r, o) = (db.reader().unwrap(), db.reader().unwrap());
    // Forms are published for a handle that scans.
    sees(&o, 1);
    // The forms copies of what the table holds, and published. Where no pin
    // is in the way what the flush replaced is gone before the scan: the
    // writer's tables keep a form across it that nobody else holds, and of
    // those a state on its way out still holds, a share.
    let filed = |db: &mut Db, round: u8, alone: bool| {
        fill(db, round);
        if alone {
            assert_eq!(waits(&sh), [0; 5]);
        }
        sees(db, round);
        db.put(&5u32.to_be_bytes(), &[round; 100]);
        db.commit().unwrap();
        let _op = db.op();
        db.state().forms_bytes.load(AtomicOrdering::Relaxed)
    };
    // With no pin in the way every form is copied and published again.
    filed(&mut db, 1, true);
    let stood = filed(&mut db, 2, true);
    assert_eq!(filed(&mut db, 2, true), stood);
    let before = forms_allocated(&db);
    assert!(
        before > budget / 2 && stood == before,
        "premise: {before} bytes of forms, {stood} published"
    );
    let grown = budget < before;
    assert_eq!(
        db.stats().reader.cache_growths > 0,
        grown,
        "premise: the budget grew"
    );
    let mut c = endless(&r);
    assert!(c.next_value().unwrap().is_some());
    let mut most = 0;
    for round in 3..9 {
        filed(&mut db, round, false);
        most = most.max(forms_allocated(&db));
        sees(&db, round);
        most = most.max(forms_allocated(&db));
        sees(&o, round);
    }
    // A copy may pass the share by its own block.
    assert!(
        most <= before + budget / 4 + (32 << 10),
        "{before} bytes of forms before the cursor and {most} beside it"
    );
    let mut n = 1;
    while let Some((_, v)) = c.next_value().unwrap() {
        assert_eq!(v, [2; 100]);
        n += 1;
    }
    assert_eq!(n, 4000);
    drop(c);
    assert_eq!(waits(&sh), [0; 5]);
    // With the pin gone the writes are filed and published as before it.
    filed(&mut db, 9, true);
    let again = filed(&mut db, 10, true);
    let own = sh.own();
    let counts = [
        &sh.retired_forms.bytes,
        &sh.retired_forms.given_bytes,
        &own.forms_over,
        &own.forms_held,
        &own.forms_made,
    ]
    .map(|n| n.load(AtomicOrdering::Relaxed));
    let made = [&sh.forms_not_made, &sh.forms_recut, &sh.forms_cloned];
    let made = made.map(|n| n.load(AtomicOrdering::Relaxed));
    assert_eq!(
        again,
        stood,
        "published again: forms waiting, handed over, copied, held and made {counts:?}, \
         not made, recut and cloned {made:?}, {} shed, \
         a caller's pin {}",
        db.fs().sheds.get(),
        sh.readers.a_caller_stands()
    );
    assert_eq!(forms_allocated(&db), before, "filed again");
    sees(&o, 10);
    drop((r, o));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store of forms past what an operation frees itself, published and
/// current, its commits' passes on the writer's thread. Written under the
/// store's own freeze, whose forms the writer's next look carries whatever
/// has landed since: the settling one (`Options::freeze_settles`), the
/// store's from here on where `opts` has it, gives them all up where a
/// landing publishes between its settle and its publish, and once the writes
/// are merged no block has any to build.
fn wide_forms(name: &str, opts: Options) -> (std::path::PathBuf, Db) {
    let settles = opts.freeze_settles;
    let own = Options {
        freeze_settles: false,
        ..opts
    };
    let (dir, mut db) = fixture(name, own);
    for k in 0..40_000u32 {
        db.put(&k.to_be_bytes(), &[1; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let all = |r: &Reader| r.scan(b"", usize::MAX, |_, _| ()).unwrap();
    let r = db.reader().unwrap();
    for from in 0..16 {
        all(&db);
        all(&r);
        for k in (from * 2500..(from + 1) * 2500).step_by(8) {
            db.put(&u32::to_be_bytes(k), &[2; 1000]);
        }
        db.commit().unwrap();
    }
    db.settle().unwrap();
    // A landing's state has none until the next pass.
    for _ in 0..8 {
        if db.forms_in_states().0 > 2 << 20 {
            break;
        }
        all(&db);
        all(&r);
        db.put(&0u32.to_be_bytes(), &[2; 1000]);
        db.commit().unwrap();
    }
    drop(r);
    let bytes = db.forms_in_states().0;
    assert!(bytes > 2 << 20, "premise: {bytes} bytes published");
    db.r.opts.freeze_settles = settles;
    (dir, db)
}

/// A state replaced while a pin holds it, and the pin gone with nothing
/// swept: the next sweep, whoever's, finds it. Returned is its table, which
/// nothing else holds.
fn state_left_waiting(db: &mut Db) -> std::sync::Weak<MemTable> {
    let sh = db.shared.clone();
    let slot = sh.readers.claim().unwrap();
    sh.readers.pin(slot);
    let table = std::sync::Arc::downgrade({
        let _op = db.op();
        db.mem()
    });
    db.seal().unwrap();
    // Without the frees, which a test may hold.
    db.settle_work().unwrap();
    assert!(db.shared.retired.len() > 1, "premise: held by the pin");
    assert!(table.strong_count() > 1, "premise: by more states than one");
    FORMS_FREED.set(0);
    sh.readers.unpin(slot);
    sh.readers.release(slot);
    table
}

/// Commits' passes on the writer's thread, the segment work on its own.
pub(super) fn threaded() -> Options {
    Options {
        upkeep: Upkeep::Inline,
        ..Options::default()
    }
}

/// The trim thread held at the head of its turn, before it frees or takes an
/// ask, and standing there once this returns where one runs; or let go. Where it
/// was not held already, what it was handed before is freed first, so that what
/// waits for it while it stands was handed over since.
pub(super) fn hold_frees(sh: &Shared, on: bool) {
    let [hold, stands, _] = &sh.free_hold;
    if on && !hold.load(AtomicOrdering::Acquire) {
        let freer = &sh.readers.freer;
        let states: &dyn QuietList = &freer.states;
        crate::bytes::wait_for("the frees before the hold", || {
            let lists = sh.quiet_lists();
            !freer.open.load(AtomicOrdering::Acquire)
                || lists.iter().chain([&states]).all(|l| l.given_gone())
        });
    }
    hold.store(on, AtomicOrdering::Release);
    if let Some(t) = sh.trim_thread.get() {
        t.unpark();
        crate::bytes::wait_for("the thread at the hold", || {
            stands.load(AtomicOrdering::Acquire) == on
        });
    }
}

/// Every sweep of `list` done with what no pin holds: the segment work's
/// thread pins and sweeps as it likes.
fn swept<T>(sh: &Shared, list: &RetireList<T>) {
    crate::bytes::wait_for("the list swept", || {
        list.sweep(&sh.readers);
        list.len() == 0
    });
}

/// What `of` says of every item of `list`, taken whole: where a sweep has it
/// the walk finds less than the list counts, and is made again. Work that is
/// settled says nothing of the sweep its thread makes after it. Taken only
/// where it stands, since a walk ends in an ask that a sweep under way answers
/// by taking the list again.
fn walked<T, R>(sh: &Shared, list: &RetireList<T>, mut of: impl FnMut(&T) -> R) -> Vec<R> {
    let mut got = Vec::new();
    crate::bytes::wait_for("the list in no other hands", || {
        got.clear();
        if list.stands() {
            list.census(&sh.readers, |t| got.push(of(t)));
        }
        got.len() >= list.len()
    });
    got
}

/// The forms states handed over that are not freed yet.
fn states_forms_waiting(sh: &Shared) -> usize {
    let mut n = 0;
    let states = &sh.readers.freer.states;
    states.census(&sh.readers, |f| {
        let slots = f.forms.0.iter().flat_map(|f| f.iter());
        n += slots
            .filter(|s| !s.load(AtomicOrdering::Relaxed).is_null())
            .count();
    });
    n
}

/// A commit whose end finds a replaced state no pin holds any more frees
/// none of its forms: the trim thread does, which the commit has not waited
/// for. The state's table goes at once, whose blocks are the next one's.
#[test]
fn a_commit_frees_no_replaced_states_forms_itself() {
    for stride in [Options::default().forms_trim_bytes, 0] {
        let (dir, mut db) = wide_forms(
            "aside-commit",
            Options {
                forms_trim_bytes: stride,
                ..threaded()
            },
        );
        let sh = db.shared.clone();
        hold_frees(&sh, true);
        let table = state_left_waiting(&mut db);
        db.put(&1u32.to_be_bytes(), &[3; 100]);
        db.commit().unwrap();
        swept(&sh, &sh.retired);
        assert_eq!(FORMS_FREED.get(), 0, "forms freed by the commit's thread");
        crate::bytes::wait_for("the table freed", || table.strong_count() == 0);
        assert!(states_forms_waiting(&sh) > 0, "handed over");
        assert!(db.forms_in_states().1, "and said to be held");
        hold_frees(&sh, false);
        crate::bytes::wait_for("the frees", || states_forms_waiting(&sh) == 0);
        assert_eq!(FORMS_FREED.get(), 0);
        db.close().unwrap();
        drop(sh);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The block tables handles dropped that are not freed yet.
fn tables_waiting(sh: &Shared) -> usize {
    let mut n = 0;
    let states = &sh.readers.freer.states;
    states.census(&sh.readers, |f| n += f.tables.len());
    n
}

/// A block cache dropped whole is the trim thread's to free, and is said to be
/// held until it is: past what a sweep frees itself, and where no more waits
/// than may. Any other goes where it is dropped, as does every one of a store
/// with no threads of its own.
#[test]
fn a_dropped_block_cache_is_the_trim_threads_to_free() {
    // The cache dropped: its bytes, and the tables that wait for the thread.
    let dropped = |db: &Db| {
        let bytes = db.fs().cache_bytes.get();
        let _op = db.op();
        db.r.drop_blocks();
        assert_eq!(db.fs().cache_bytes.get(), 0);
        (bytes, tables_waiting(&db.shared))
    };
    for (what, waits, publish_in_background) in [
        ("handed over", 0, true),
        ("as much waits as may", super::GIVEN_MOST, true),
        ("no thread of its own", 0, false),
    ] {
        let (dir, mut db) = wide_forms(
            &format!("aside-cache-{waits}-{publish_in_background}"),
            Options {
                publish_in_background,
                // Told little memory, the store bounds its cache and publishes
                // fewer forms.
                scan_cache_auto_bytes: 64 << 20,
                ..threaded()
            },
        );
        let sh = db.shared.clone();
        // The cache alone in holding its blocks: a landing's state has none,
        // and the states before it, which have, are swept and freed.
        db.seal().unwrap();
        db.settle_work().unwrap();
        let given = &sh.readers.freer.states.given_bytes;
        swept(&sh, &sh.retired);
        crate::bytes::wait_for("the states freed", || {
            given.load(AtomicOrdering::Relaxed) == 0
        });
        assert_eq!(db.forms_in_states(), (0, false), "premise: {what}");
        hold_frees(&sh, true);
        given.fetch_add(waits, AtomicOrdering::Relaxed);
        let before = given.load(AtomicOrdering::Relaxed);
        let (bytes, waiting) = dropped(&db);
        assert!(bytes >= FREED_HERE, "premise: much, {bytes}, {what}");
        let handed = waits == 0 && publish_in_background;
        assert_eq!(waiting > 0, handed, "{what}");
        let told: u64 = db
            .memory_census()
            .iter()
            .filter(|(k, _)| k.starts_with("rets_") && k.ends_with("_cap"))
            .map(|(_, v)| v)
            .sum();
        assert_eq!(told > 0, handed, "{what}: {told} bytes told of");
        let now = given.load(AtomicOrdering::Relaxed);
        assert_eq!(now, before + if handed { bytes } else { 0 }, "{what}");
        given.fetch_sub(waits, AtomicOrdering::Relaxed);
        // And little of it, whose blocks the scan makes over again.
        hold_frees(&sh, false);
        crate::bytes::wait_for("the frees", || {
            tables_waiting(&sh) == 0 && given.load(AtomicOrdering::Relaxed) == 0
        });
        hold_frees(&sh, true);
        db.scan(b"", 10, |_, _| ()).unwrap();
        let (bytes, waiting) = dropped(&db);
        assert!((1..FREED_HERE).contains(&bytes), "premise: little, {bytes}");
        assert_eq!(waiting, 0, "little of it, {what}");
        hold_frees(&sh, false);
        drop((db, sh));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What the thread has not freed as the store closes the close frees.
#[test]
fn a_close_frees_what_was_handed_over() {
    let (dir, mut db) = wide_forms("aside-close", threaded());
    let sh = db.shared.clone();
    hold_frees(&sh, true);
    state_left_waiting(&mut db);
    db.put(&1u32.to_be_bytes(), &[3; 100]);
    db.commit().unwrap();
    swept(&sh, &sh.retired);
    let waiting = states_forms_waiting(&sh);
    assert!(waiting > 0, "handed over");
    assert_eq!(FORMS_FREED.get(), 0);
    db.close().unwrap();
    assert!(FORMS_FREED.get() >= waiting as u64, "freed by the close");
    assert_eq!(states_forms_waiting(&sh), 0);
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A segment of `keys` thousand bytes that a merge has replaced, held by
/// this answer alone.
fn replaced_seg(db: &mut Db, keys: u32) -> std::sync::Arc<Seg> {
    let round = |db: &mut Db| {
        for k in 0..keys {
            db.put(&k.to_be_bytes(), &[1; 1000]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    };
    round(db);
    let seg = {
        let _op = db.op();
        db.segs()[0].clone()
    };
    for _ in 0..50 {
        round(db);
        if std::sync::Arc::strong_count(&seg) == 1 {
            break;
        }
    }
    assert_eq!(std::sync::Arc::strong_count(&seg), 1, "premise: the last");
    seg
}

/// Replaced states of the segments given, which a commit finds no pin to
/// hold: each segment's holds after it, the frees held. Pinned until all are
/// in the list, so that one sweep finds them together, the commit's or the
/// segment work's as it goes quiet: each sweep has a megabyte of its own.
fn holds_past_a_commit(db: &mut Db, of: Vec<Vec<std::sync::Arc<Seg>>>) -> Vec<usize> {
    let sh = db.shared.clone();
    let mut weak: Vec<std::sync::Weak<Seg>> = Vec::new();
    for seg in of.iter().flatten() {
        let w = std::sync::Arc::downgrade(seg);
        if !weak.iter().any(|x| x.ptr_eq(&w)) {
            weak.push(w);
        }
    }
    let states: Vec<_> = {
        let _op = db.op();
        let fresh = db.state().mem.clone();
        let made = of.into_iter().map(|segs| {
            let mut st = Db::frozen_over(db.state(), &fresh, None);
            st.segs = segs;
            Box::new(st)
        });
        made.collect()
    };
    hold_frees(&sh, true);
    let slot = sh.readers.claim().unwrap();
    sh.readers.pin(slot);
    for st in states {
        sh.retired.push(0, sh.readers.bump(), st);
    }
    sh.readers.unpin(slot);
    sh.readers.release(slot);
    db.put(&1u32.to_be_bytes(), &[3; 100]);
    db.commit().unwrap();
    swept(&sh, &sh.retired);
    let holds = weak.iter().map(|w| w.strong_count()).collect();
    hold_frees(&sh, false);
    crate::bytes::wait_for("the frees", || weak.iter().all(|w| w.strong_count() == 0));
    holds
}

/// Replaced states whose segments a merge has replaced and nothing else
/// holds: a commit that finds them frees no more of the segments than a
/// megabyte together, nor their files' blocks. One two states hold it lets
/// go last whichever state goes first, and once one state's went over the
/// next one's do, held by the first still or not.
#[test]
fn a_commit_frees_no_replaced_segments_itself() {
    let (dir, mut db) = fixture(
        "aside-segs",
        Options {
            direct_ingest: false,
            ..threaded()
        },
    );
    let much = |s: &Seg| s.file_bytes() >= FREED_HERE as u64;
    let seg = replaced_seg(&mut db, 4000);
    assert!(much(&seg), "premise: much");
    let of = vec![vec![seg.clone()], vec![seg]];
    assert_eq!(holds_past_a_commit(&mut db, of), [1], "with the second");
    // The state in the middle holds nothing alone, and is swept past one that
    // does from either end: what it shares goes over with it.
    let both = [(); 2].map(|()| replaced_seg(&mut db, 4000));
    let mut of = vec![both.to_vec(), both.to_vec(), both.to_vec()];
    of[0].push(replaced_seg(&mut db, 4000));
    of[2].push(replaced_seg(&mut db, 4000));
    drop(both);
    assert_eq!(holds_past_a_commit(&mut db, of), [3, 3, 1, 1]);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Segments of little each and much together: a commit frees those that fit
/// in the megabyte, and hands the last over.
#[test]
fn a_commit_frees_a_megabyte_of_replaced_segments_together() {
    let (dir, mut db) = fixture(
        "aside-segs-few",
        Options {
            direct_ingest: false,
            ..threaded()
        },
    );
    let few: Vec<_> = (0..3).map(|_| replaced_seg(&mut db, 450)).collect();
    assert!(
        few.iter().all(|s| s.file_bytes() < FREED_HERE as u64),
        "premise: little each"
    );
    let of = few.into_iter().map(|s| vec![s]).collect();
    let mut holds = holds_past_a_commit(&mut db, of);
    holds.sort();
    assert_eq!(holds, [0, 0, 1]);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store with a form file past a megabyte attached to its first segment.
fn large_form_file(name: &str) -> (std::path::PathBuf, Db, std::sync::Arc<Seg>) {
    let (dir, mut db) = fixture(
        name,
        Options {
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            partition_bytes: Some(32 << 20),
            ..threaded()
        },
    );
    let mut x = 1u64;
    for k in 0..40_000u32 {
        // Half of each byte is what no coding makes less of.
        let v: Vec<u8> = (0..100)
            .map(|_| {
                x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(11);
                (x >> 40) as u8 & 15
            })
            .collect();
        db.put(&k.to_be_bytes(), &v);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.zpages_settle().unwrap();
    let seg = {
        let _op = db.op();
        db.segs()[0].clone()
    };
    (dir, db, seg)
}

/// A form file past a megabyte that nothing walks any more is unmapped by
/// the trim thread, and not by the commit that finds it.
#[test]
fn a_commit_unmaps_no_large_form_file_itself() {
    let (dir, mut db, seg) = large_form_file("aside-form-file");
    let sh = db.shared.clone();
    hold_frees(&sh, true);
    let bytes = seg.z.get().expect("premise: attached").file_bytes();
    assert!(bytes >= FREED_HERE as u64, "premise: much, {bytes}");
    assert!(z_take_cell(&sh, &seg, false));
    db.put(&1u32.to_be_bytes(), &[3; 100]);
    db.commit().unwrap();
    swept(&sh, &sh.retired_z);
    let given = || !sh.retired_z.given.load(AtomicOrdering::Relaxed).is_null();
    assert!(given(), "handed over");
    hold_frees(&sh, false);
    crate::bytes::wait_for("the unmapping", || !given());
    drop(seg);
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Marks have no bytes, and a form the writer's cache shares gives none
/// back: a hundred thousand of either are not the sweep's to free.
#[test]
fn a_sweep_frees_no_hundred_thousand_marks_itself() {
    for shared in [false, true] {
        let (dir, db) = fixture(&format!("aside-marks-{shared}"), threaded());
        let sh = db.shared.clone();
        FORMS_FREED.set(0);
        let slot = sh.readers.claim().unwrap();
        sh.readers.pin(slot);
        let one = std::sync::Arc::new(Cached::Clean);
        for _ in 0..100_000 {
            let form = match shared {
                true => one.clone(),
                false => std::sync::Arc::new(Cached::Clean),
            };
            let (bytes, at) = (0, 0);
            let form = Box::into_raw(Box::new(CanonicalForm { form, bytes, at }));
            let list = &sh.retired_forms;
            list.push(REACHED_OPEN, sh.readers.bump(), RetiredForm(form));
        }
        sh.readers.unpin(slot);
        sh.readers.release(slot);
        swept(&sh, &sh.retired_forms);
        assert_eq!(FORMS_FREED.get(), 0, "freed by the sweep's thread");
        db.close().unwrap();
        drop(sh);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A store with no thread of its own frees them where it finds them.
#[test]
fn an_inline_store_frees_its_replaced_states_itself() {
    let opts = Options {
        // A landing that finds the tables' room less than it was starts the
        // trim thread.
        seal_room: false,
        ..inline()
    };
    let (dir, mut db) = wide_forms("aside-inline", opts);
    let table = state_left_waiting(&mut db);
    PARTS_READ.set(0);
    db.put(&1u32.to_be_bytes(), &[3; 100]);
    db.commit().unwrap();
    assert!(FORMS_FREED.get() > 0, "freed by the commit's thread");
    assert_eq!(PARTS_READ.get(), 0, "and not weighed for a hand-over");
    assert_eq!(table.strong_count(), 0);
    assert!(db.shared.trim_thread.get().is_none(), "no thread");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A form of `bytes`, as the count has it, retired with no pin to hold it,
/// and swept.
pub(super) fn form_swept(sh: &Shared, bytes: usize) {
    form_retired(sh, bytes);
    swept(sh, &sh.retired_forms);
}

/// A form of `bytes`, by its own word, retired.
fn form_retired(sh: &Shared, bytes: usize) {
    let form = std::sync::Arc::new(Cached::Wide(WideBlock {
        sorted: Vec::new(),
        seen: 0,
        covered: false,
        walks: 0,
        rent_keys: 0,
        heavy: false,
        short: false,
        counted_by: CountedBy::new(),
    }));
    let form = Box::into_raw(Box::new(CanonicalForm { form, bytes, at: 0 }));
    let list = &sh.retired_forms;
    list.push(REACHED_OPEN, sh.readers.bump(), RetiredForm(form));
}

/// What is handed over waits for no pin: the writer's cache makes room for
/// what one holds (`StoreBytes::forms_held`), and not for what the trim
/// thread has yet to free beside it.
#[test]
fn forms_handed_over_are_not_what_a_pin_holds() {
    let (dir, db) = fixture("aside-held", threaded());
    let sh = db.shared.clone();
    let ld = |n: &AtomicUsize| n.load(AtomicOrdering::Relaxed);
    let sweeps = || (0..3).for_each(|_| sh.retired_forms.sweep(&sh.readers));
    let counts = || (ld(&sh.own().forms_kept), ld(&sh.own().forms_held));
    hold_frees(&sh, true);
    form_swept(&sh, FREED_HERE);
    assert_eq!(counts(), (FREED_HERE, 0), "handed over, and no pin's");
    let op = db.op();
    form_retired(&sh, 1000);
    sweeps();
    assert_eq!(counts(), (FREED_HERE + 1000, 1000), "a pin's beside it");
    hold_frees(&sh, false);
    crate::bytes::wait_for("what was handed over freed", || counts().0 == 1000);
    sweeps();
    assert_eq!(counts(), (1000, 1000), "the pin's alone");
    drop(op);
    swept(&sh, &sh.retired_forms);
    assert_eq!(counts(), (0, 0));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The forms no pin holds are not what one costs, however long the thread
/// that frees them takes: the writer makes copies and publishes forms beside
/// them, and beside as many that a pin holds it does not.
#[test]
fn forms_handed_over_are_no_pins_to_answer_for() {
    let opts = Options {
        scan_cache_bytes: 4 << 20,
        ..threaded()
    };
    let (dir, db) = fixture("aside-bound", opts);
    let sh = db.shared.clone();
    let counts = || {
        let list = &sh.retired_forms;
        let at = |n: &std::sync::atomic::AtomicUsize| n.load(AtomicOrdering::Relaxed);
        (at(&list.bytes), at(&list.given_bytes))
    };
    hold_frees(&sh, true);
    let slot = sh.readers.claim().unwrap();
    sh.readers.pin(slot);
    form_retired(&sh, 1 << 20);
    form_retired(&sh, 1 << 20);
    sh.retired_forms.sweep(&sh.readers);
    assert_eq!(counts(), (2 << 20, 0), "premise: a pin's");
    assert!(db.r.held_forms_past(), "past the quarter, for a pin");
    sh.readers.unpin(slot);
    sh.readers.release(slot);
    swept(&sh, &sh.retired_forms);
    assert_eq!(counts(), (2 << 20, 2 << 20), "premise: handed over");
    assert!(!db.r.held_forms_past(), "for the thread");
    hold_frees(&sh, false);
    crate::bytes::wait_for("the frees", || counts() == (0, 0));
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What waits for the thread that frees is bounded, however long that thread
/// is at something else: past the bound a sweep frees what it finds itself.
#[test]
fn a_sweep_frees_its_own_past_what_waits_for_the_thread() {
    let (dir, db) = fixture("aside-most", threaded());
    let sh = db.shared.clone();
    let waits = || {
        let given = &sh.retired_forms.given_bytes;
        given.load(AtomicOrdering::Relaxed)
    };
    form_swept(&sh, FREED_HERE);
    assert!(sh.trim_thread.get().is_some(), "premise: started");
    crate::bytes::wait_for("nothing waiting", || waits() == 0);
    hold_frees(&sh, true);
    FORMS_FREED.set(0);
    for _ in 0..GIVEN_MOST / (4 << 20) {
        form_swept(&sh, 4 << 20);
    }
    assert_eq!((waits(), FORMS_FREED.get()), (GIVEN_MOST, 0), "handed over");
    for n in 1..4 {
        form_swept(&sh, 4 << 20);
        assert_eq!((waits(), FORMS_FREED.get()), (GIVEN_MOST, n));
    }
    hold_frees(&sh, false);
    crate::bytes::wait_for("the frees", || waits() == 0);
    form_swept(&sh, 4 << 20);
    assert_eq!(FORMS_FREED.get(), 3, "the thread's again");
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A trim thread that a panic ended is handed nothing more: a sweep frees
/// what it finds itself, and the close what the thread was handed.
#[test]
fn a_trim_thread_gone_by_a_panic_is_handed_nothing() {
    let (dir, db) = fixture("aside-panic", threaded());
    let sh = db.shared.clone();
    sh.free_hold[2].store(true, AtomicOrdering::Release);
    FORMS_FREED.set(0);
    form_swept(&sh, FREED_HERE);
    assert!(sh.trim_thread.get().is_some(), "premise: handed over");
    crate::bytes::wait_for("the panic", || {
        !sh.readers.freer.open.load(AtomicOrdering::Acquire)
    });
    let before = FORMS_FREED.get();
    form_swept(&sh, FREED_HERE);
    assert_eq!(FORMS_FREED.get(), before + 1, "freed where it was found");
    db.close().unwrap();
    assert_eq!(FORMS_FREED.get(), 2, "and the first by the close");
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What is handed over is counted until it is freed, by the bound on the
/// forms and by the census; what is little goes at once, on the sweep's
/// thread, and so does everything once the store has closed.
#[test]
fn forms_handed_over_are_counted_until_they_are_freed() {
    let (dir, db) = fixture("aside-bytes", threaded());
    let sh = db.shared.clone();
    let bytes = || sh.retired_forms.bytes.load(AtomicOrdering::Relaxed);
    let seen = || {
        let mut n = 0;
        sh.retired_forms.census(&sh.readers, |f| {
            // SAFETY: the list's, while its census runs.
            n += unsafe { &*f.0 }.bytes;
        });
        n
    };
    FORMS_FREED.set(0);
    form_swept(&sh, FREED_HERE - 1);
    assert_eq!((FORMS_FREED.get(), bytes()), (1, 0), "little");
    assert!(sh.trim_thread.get().is_none(), "no thread for it");
    hold_frees(&sh, true);
    form_swept(&sh, FREED_HERE);
    assert_eq!((FORMS_FREED.get(), bytes()), (1, FREED_HERE), "handed over");
    assert_eq!(seen(), FREED_HERE, "in the census");
    hold_frees(&sh, false);
    crate::bytes::wait_for("the thread to free it", || bytes() == 0);
    assert_eq!((FORMS_FREED.get(), seen()), (1, 0));
    // And of a thread that has nothing else to wake for.
    for _ in 0..20 {
        form_swept(&sh, FREED_HERE);
        crate::bytes::wait_for("the thread woken", || bytes() == 0);
    }
    // Before the look asked for past it, which is held as it begins.
    let begun = || sh.trim_begun.load(AtomicOrdering::Acquire);
    let was = begun();
    hold_frees(&sh, true);
    db.hold_trim(true);
    form_swept(&sh, FREED_HERE);
    sh.ask_trim();
    hold_frees(&sh, false);
    crate::bytes::wait_for("the look", || begun() > was);
    assert_eq!(bytes(), 0, "freed before the look");
    db.hold_trim(false);
    // And where the thread's turn came while a census had it in its hands.
    hold_frees(&sh, true);
    form_swept(&sh, FREED_HERE);
    sh.retired_forms.census(&sh.readers, |_| {
        let was = begun();
        sh.ask_trim();
        hold_frees(&sh, false);
        crate::bytes::wait_for("the turn", || begun() > was);
    });
    crate::bytes::wait_for("the census's frees", || bytes() == 0);
    assert_eq!(FORMS_FREED.get(), 1);
    db.close().unwrap();
    form_swept(&sh, FREED_HERE);
    assert_eq!((FORMS_FREED.get(), bytes()), (2, 0), "past the close");
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The refill owed for forms given up is asked for by the look made after
/// their frees, not by one that had begun: that one leaves the word.
#[test]
fn a_look_begun_before_the_frees_leaves_their_refill_to_the_next() {
    if !Db::trim_supported() {
        return;
    }
    let (dir, db) = fixture("aside-refill", threaded());
    let sh = db.shared.clone();
    let is = |f: &std::sync::atomic::AtomicBool| f.load(AtomicOrdering::Acquire);
    hold_frees(&sh, true);
    form_swept(&sh, FREED_HERE);
    db.hold_trim(true);
    let was = sh.trim_begun.load(AtomicOrdering::Acquire);
    sh.ask_trim();
    hold_frees(&sh, false);
    crate::bytes::wait_for("a look begun", || {
        sh.trim_begun.load(AtomicOrdering::Acquire) > was
    });
    // Past the frees of its turn, and to stand at the head of the next.
    let [hold, stands, _] = &sh.free_hold;
    hold.store(true, AtomicOrdering::Release);
    form_swept(&sh, FREED_HERE);
    sh.owe_trim(1);
    sh.trim_swept();
    assert!(is(&sh.trim_refills), "premise: asked");
    db.hold_trim(false);
    crate::bytes::wait_for("the next turn", || is(stands));
    assert!(is(&sh.trim_refills), "left for the look past the frees");
    let looks = sh.trim_begun.load(AtomicOrdering::Acquire);
    hold_frees(&sh, false);
    crate::bytes::wait_for("that look", || {
        sh.trim_begun.load(AtomicOrdering::Acquire) > looks
    });
    assert!(!is(&sh.trim_refills), "taken by it");
    // Nor taken by a turn that only frees, its word still to come.
    sh.trim_refills.store(true, AtomicOrdering::Release);
    form_swept(&sh, FREED_HERE);
    let bytes = &sh.retired_forms.bytes;
    crate::bytes::wait_for("the frees", || bytes.load(AtomicOrdering::Relaxed) == 0);
    assert!(is(&sh.trim_refills), "left for the look asked for");
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sweep waits for no lock another thread holds to start the thread that
/// would free for it: it frees where it is.
#[test]
fn a_sweep_waits_for_no_start_of_the_trim_thread() {
    let (dir, db) = fixture("aside-lock", threaded());
    let sh = db.shared.clone();
    let (held, go) = (std::sync::Barrier::new(2), std::sync::mpsc::channel::<()>());
    let (done, over) = go;
    std::thread::scope(|s| {
        s.spawn(|| {
            let over = over;
            let _slot = sh.trimmer.lock().unwrap();
            held.wait();
            // An end for a sweep that does wait.
            let _ = over.recv_timeout(std::time::Duration::from_secs(5));
        });
        held.wait();
        FORMS_FREED.set(0);
        form_swept(&sh, FREED_HERE);
        assert_eq!(FORMS_FREED.get(), 1, "freed here");
        drop(done);
    });
    assert!(sh.trim_thread.get().is_none(), "none started");
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A close waits for the trim thread holding nothing of the store's cache.
#[test]
fn a_close_that_joins_the_trim_thread_holds_nothing_of_the_cache() {
    // In the clear there is no cache to hold.
    for (name, opts) in batch_stores().into_iter().skip(1) {
        let opts = Options {
            forms_to_fit: true,
            publish_in_background: true,
            ..opts
        };
        let (dir, db) = fixture(&format!("aside-join-{name}"), opts);
        let sh = db.shared.clone();
        assert!(sh.trim_thread.get().is_some(), "premise: the thread");
        let slot = db.pin_slot.expect("the writer's slot");
        let (gate, gone) = (
            sh.trim_gate.clone(),
            std::sync::atomic::AtomicBool::new(false),
        );
        std::thread::scope(|s| {
            let shut = gate.lock().unwrap();
            s.spawn(|| {
                drop(db);
                gone.store(true, AtomicOrdering::Release);
            });
            // The join of the trim's thread is the first wait of a close with
            // nothing in flight; the thread is at its gate until `shut` goes.
            let idle = || sh.readers.page_is_idle_at(&sh.readers.slots[slot]);
            crate::bytes::wait_for("the close to join it", || sh.trimmer.lock().unwrap().closed);
            let t = std::time::Instant::now();
            while !idle() && t.elapsed() < std::time::Duration::from_secs(5) {
                std::thread::yield_now();
            }
            let (idle, gone) = (idle(), gone.load(AtomicOrdering::Acquire));
            drop(shut);
            assert!(idle && !gone, "{name}: idle {idle}, gone {gone}");
        });
        drop(sh);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What the trim thread was handed and had not freed goes at the close, on
/// the writer's thread and in its operation: a merged segment of a store of
/// one file whose device failed a write waits there for its room to be
/// written back, which a checked build refuses over anything lent.
#[test]
fn a_close_frees_what_waits_for_the_device_with_nothing_lent() {
    for (name, opts) in batch_stores() {
        let opts = Options {
            one_file: true,
            publish_in_background: true,
            ..opts
        };
        let (dir, mut db) = fixture(&format!("close-frees-{name}"), opts);
        let sh = db.shared.clone();
        let round = |db: &mut Db, round: u8| {
            for i in 0..40_000u32 {
                db.put(&i.to_be_bytes(), &[round; 100]);
            }
            db.commit().unwrap();
            db.flush().unwrap();
            // Its own work alone: a settle waits for the frees held below.
            db.settle_work().unwrap();
        };
        round(&mut db, 0);
        let first = {
            let _op = db.op();
            std::sync::Arc::downgrade(&db.state().segs[0])
        };
        hold_frees(&sh, true);
        round(&mut db, 1);
        // A pin of the engine's may have kept the states that name it past
        // the last sweep, and one sweep that finds two of them hands it over
        // with both (`State::hand_parts`).
        swept(&sh, &sh.retired);
        assert!(sh.trim_thread.get().is_some(), "premise: the thread");
        assert!(first.strong_count() > 0, "premise: handed, not freed");
        // As a failed sync of the data file leaves it.
        let one = db.one_table().expect("premise: one file");
        let file = one.reopen(&one.names().remove(0), false);
        file.expect("its file").unwrap().mark_failed();
        drop((sh, one));
        drop(db);
        assert_eq!(first.strong_count(), 0, "{name}: freed by the close");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The list of the segments scans walked lets the dead go where it is full:
/// it is bounded by twice what was alive, what replaced states hold until the
/// trim thread frees them among that, and comes down again after them.
#[test]
fn the_list_of_walked_segments_is_bounded_by_those_alive() {
    let (dir, mut db) = fixture(
        "aside-walked",
        Options {
            partition_bytes: Some(64 << 10),
            scan_readahead_bytes: 16 << 10,
            // Short of memory, what a round replaces may go in two parts, each
            // little enough for the sweep that finds it to free.
            seal_room: false,
            ..threaded()
        },
    );
    let sh = db.shared.clone();
    // Each round's segments beside those alive before it, and the listed.
    let round = |db: &mut Db, round: u8, held: bool| {
        for i in 0..4_000u32 {
            db.put(&i.to_be_bytes(), &[round; 100]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        // With the frees, but where they are held.
        if held {
            db.settle_work().unwrap();
        } else {
            db.settle().unwrap();
        }
        let alive = db.near_alive() + db.segments();
        db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
        (alive, db.near_listed())
    };
    let (mut most, mut listed) = (4, 0);
    for n in 0..12 {
        hold_frees(&sh, n > 3);
        let (alive, l) = round(&mut db, n, n > 3);
        (most, listed) = (most.max(alive), l);
        assert!(l <= 2 * most, "{l} listed, {most} alive");
    }
    let stands = db.segments();
    assert!(listed > 6 * stands, "premise: {listed} beside {stands}");
    hold_frees(&sh, false);
    crate::bytes::wait_for("the frees", || db.near_alive() <= 2 * stands);
    // Full once more, and then as long as what is alive now calls for.
    for n in 0..listed / stands + 4 {
        round(&mut db, n as u8, false);
    }
    let mut most = 4;
    for n in 0..20 {
        let (alive, l) = round(&mut db, n, false);
        most = most.max(alive);
        assert!(l <= 4 * most, "{l} listed, {most} alive");
        assert!(l < listed, "{l} listed, as beside the held");
    }
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store whose segment work has a thread, with one segment past what a
/// sweep frees itself, and that segment, held by the store alone.
fn store_of_much(name: &str) -> (std::path::PathBuf, Db, std::sync::Weak<Seg>) {
    let opts = Options {
        direct_ingest: false,
        ..threaded()
    };
    let (dir, mut db) = fixture(name, opts);
    rewrite_much(&mut db, 1);
    db.settle().unwrap();
    let seg = {
        let _op = db.op();
        let seg = &db.segs()[0];
        assert!(seg.file_bytes() >= FREED_HERE as u64, "premise: much");
        std::sync::Arc::downgrade(seg)
    };
    (dir, db, seg)
}

/// Every key of `store_of_much`'s written again.
fn rewrite_much(db: &mut Db, round: u8) {
    for k in 0..4000u32 {
        db.put(&k.to_be_bytes(), &[round; 1000]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
}

/// `settle` on another thread, and `stands` on this one, which is to end only
/// once the settle is seen to wait and answers whether it has returned; then
/// the settle's return.
fn settled_beside(db: &mut Db, stands: impl FnOnce(&dyn Fn() -> bool)) {
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            db.settle().unwrap();
            done.store(true, AtomicOrdering::Release);
        });
        stands(&|| done.load(AtomicOrdering::Acquire));
        crate::bytes::wait_for("the settle", || done.load(AtomicOrdering::Acquire));
    });
}

/// A settle returns once what a rewrite replaced is let go of, by the thread
/// it was handed to. That its file is unmapped then is `tests/held_snapshot.rs`'s.
#[test]
fn a_settle_waits_for_what_was_handed_over() {
    let (dir, mut db, seg) = store_of_much("settle-handed");
    let sh = db.shared.clone();
    hold_frees(&sh, true);
    rewrite_much(&mut db, 2);
    let parks = || sh.given_wakers.parks.load(AtomicOrdering::Relaxed);
    let out = || {
        let given = &sh.readers.freer.states.given_len;
        given.load(AtomicOrdering::Relaxed)
    };
    settled_beside(&mut db, |done| {
        crate::bytes::wait_for("the hand-over", || done() || out() > 0);
        let before = parks();
        crate::bytes::wait_for("the settle's wait", || done() || parks() > before + 3);
        let out = out();
        let (early, held) = (done(), seg.strong_count());
        // Before a failure, which the settle is to end past.
        hold_frees(&sh, false);
        assert!(!early, "returned over what is not let go of");
        assert!(out > 0 && held > 0, "premise: handed over, {out} {held}");
    });
    let woken = sh.given_wakers.woken.load(AtomicOrdering::Relaxed);
    assert!(woken > 0, "ended by the frees, not by its floor");
    assert_eq!(seg.strong_count(), 0);
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a snapshot holds a settle does not wait for, and leaves as it is;
/// the one after the release lets it go.
#[test]
fn a_settle_waits_for_no_snapshot() {
    let (dir, mut db, seg) = store_of_much("settle-snapshot");
    let r = db.reader().unwrap();
    r.snapshot();
    rewrite_much(&mut db, 2);
    settled_beside(&mut db, |done| {
        let waited = || crate::bytes::wait_for("a settle beside a snapshot", done);
        let waited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(waited));
        if let Err(e) = waited {
            // What such a settle waits for, so that it ends.
            r.release();
            std::panic::resume_unwind(e);
        }
    });
    assert!(seg.strong_count() > 0, "the snapshot's");
    let mut n = 0;
    r.scan(b"", usize::MAX, |_: &[u8], v: &[u8]| {
        assert_eq!(v, [1; 1000]);
        n += 1;
    })
    .unwrap();
    assert_eq!(n, 4000);
    r.release();
    db.settle().unwrap();
    assert_eq!(seg.strong_count(), 0);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// An operation of the engine's own holds what a settle is to let go of, and
/// ends: it is waited for, where a caller's is not.
#[test]
fn a_settle_waits_for_the_engines_operations() {
    let (dir, mut db, seg) = store_of_much("settle-engine-pin");
    let sh = db.shared.clone();
    let slot = sh.readers.claim_engine().unwrap();
    sh.readers.pin(slot);
    rewrite_much(&mut db, 2);
    let asks = || sh.retired_heads.asks.load(AtomicOrdering::Relaxed);
    let asks = || asks() + sh.retired.asks.load(AtomicOrdering::Relaxed);
    settled_beside(&mut db, |done| {
        let before = asks();
        crate::bytes::wait_for("the settle's sweeps", || done() || asks() > before + 20);
        let (early, held) = (done(), seg.strong_count());
        sh.readers.unpin(slot);
        assert!(!early, "returned over what an operation holds");
        assert!(held > 0, "premise: held");
    });
    assert_eq!(seg.strong_count(), 0);
    sh.readers.release(slot);
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A list in another's hands as a settle sweeps is waited for: what it holds
/// is freed or handed over only once it is put back.
#[test]
fn a_settle_waits_for_a_list_in_other_hands() {
    SECOND.set(Some(std::time::Duration::from_millis(20)));
    let (dir, mut db, seg) = store_of_much("settle-taken");
    let sh = db.shared.clone();
    let r = db.reader().unwrap();
    r.snapshot();
    rewrite_much(&mut db, 2);
    let found = || sh.retired.found_taken.load(AtomicOrdering::Relaxed);
    let go = std::sync::atomic::AtomicBool::new(false);
    let done = std::sync::atomic::AtomicBool::new(false);
    let is = |f: &std::sync::atomic::AtomicBool| f.load(AtomicOrdering::Acquire);
    std::thread::scope(|s| {
        s.spawn(|| {
            crate::bytes::wait_for("the list taken", || is(&go));
            db.settle().unwrap();
            done.store(true, AtomicOrdering::Release);
        });
        let (mut looked, mut early) = (false, false);
        // The snapshot's state is in the list, or in the hands of the
        // segment work's sweep, which puts it back.
        crate::bytes::wait_for("the snapshot's state in the list", || {
            if sh.retired.stands() {
                sh.retired.census(&sh.readers, |_| {
                    if !std::mem::replace(&mut looked, true) {
                        r.release();
                        let before = found();
                        go.store(true, AtomicOrdering::Release);
                        crate::bytes::wait_for("the settle's sweeps", || {
                            is(&done) || found() > before + 20
                        });
                        early = is(&done);
                    }
                });
            }
            looked
        });
        assert!(!early, "returned over a list it did not see");
        crate::bytes::wait_for("the settle", || is(&done));
    });
    assert_eq!(seg.strong_count(), 0);
    drop(r);
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What was handed over is counted as out until it is let go of, in the list
/// and in the hands of who frees it.
#[test]
fn what_is_handed_over_is_counted_past_its_free() {
    std::thread_local! {
        static OUT: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    struct Item(std::sync::Weak<RetireList<Item>>);
    impl Drop for Item {
        fn drop(&mut self) {
            let list = self.0.upgrade().expect("the test's");
            let out = list.given_len.load(AtomicOrdering::Relaxed);
            OUT.with_borrow_mut(|o| o.push(out));
        }
    }
    let list = std::sync::Arc::new(RetireList::new());
    let freer = Freer::default();
    freer.open.store(true, AtomicOrdering::Release);
    for n in 1..=3 {
        let item = Item(std::sync::Arc::downgrade(&list));
        list.hand(RetireNode::alone(item), &freer);
        assert_eq!(list.given_len.load(AtomicOrdering::Relaxed), n);
    }
    list.free_given();
    let out = OUT.take();
    assert!(out.len() == 3 && out.iter().all(|n| *n > 0), "{out:?}");
    assert_eq!(list.given_len.load(AtomicOrdering::Relaxed), 0);
}

/// Forms given up while the state their pass reads is replaced by one that
/// carries them are retired from both, and are counted once: what the first
/// retirement added is all the second leaves, and it comes off once.
#[test]
fn a_form_two_states_publish_is_counted_once_given_up() {
    let (dir, mut db) = published("snapshot-ends-carried", inline());
    let r = db.reader().unwrap();
    sees_all(&r);
    for i in (0..4000u32).step_by(7) {
        db.put(&i.to_be_bytes(), &[2; 100]);
    }
    db.commit().unwrap();
    sees_all(&db);
    db.put(&5u32.to_be_bytes(), &[2; 100]);
    db.commit().unwrap();
    let sh = db.shared.clone();
    let kept = || sh.retired_forms.bytes.load(AtomicOrdering::Relaxed);
    db.sweep_retired_forms();
    assert_eq!(kept(), 0, "premise: nothing waits");
    let op = db.op();
    let first = sh.state.load(AtomicOrdering::Acquire);
    // SAFETY: pinned.
    let mem = unsafe { &*first }.mem.clone();
    db.set_mem_with(mem, true);
    let second = sh.state.load(AtomicOrdering::Acquire);
    // SAFETY: both pinned, by the operation.
    let bytes = |p: *mut State| unsafe { &*p }.forms_bytes.load(AtomicOrdering::Relaxed);
    let stood = bytes(first);
    assert!(first != second && stood > 0, "premise: a second state");
    assert_eq!(bytes(second), stood, "premise: which carries the forms");
    db.r.held.store(first, AtomicOrdering::Relaxed);
    db.drop_blocks();
    assert_eq!((bytes(first), kept()), (0, stood));
    db.r.held.store(second, AtomicOrdering::Relaxed);
    db.retract_published();
    assert_eq!((bytes(second), kept()), (0, stood), "the same forms");
    drop(op);
    drop(r);
    swept(&sh, &sh.retired_forms);
    assert_eq!(kept(), 0, "and off as often as on");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A form retired twice is counted until the last retirement of it is freed,
/// whether the first is held as the second comes, waits for the trim thread
/// or is gone; and what a pin is said to hold of it is its bytes once.
#[test]
fn a_form_retired_twice_is_counted_until_the_last_is_freed() {
    let (dir, db) = fixture("snapshot-ends-twice", threaded());
    let sh = db.shared.clone();
    let list = &sh.retired_forms;
    let ld = |n: &AtomicUsize| n.load(AtomicOrdering::Relaxed);
    let counts = || (ld(&list.bytes), ld(&list.held), ld(&list.given_bytes));
    let bytes = FREED_HERE;
    let retire = |form: &std::sync::Arc<Cached>| {
        let form = form.clone();
        let form = Box::into_raw(Box::new(CanonicalForm { form, bytes, at: 0 }));
        list.push(REACHED_OPEN, sh.readers.bump(), RetiredForm(form));
    };
    let pinned = || {
        let slot = sh.readers.claim().unwrap();
        sh.readers.pin(slot);
        slot
    };
    let unpinned = |slot| {
        sh.readers.unpin(slot);
        sh.readers.release(slot);
    };
    let forms = || {
        [
            Cached::Block(CachedBlock::default()),
            Cached::Sparse(SparseBlock::default()),
            Cached::Wide(WideBlock::default()),
        ]
    };
    // A form the thread is handed, for it to stand at the hold.
    form_swept(&sh, FREED_HERE);
    crate::bytes::wait_for("the first", || counts() == (0, 0, 0));
    for (i, form) in forms().into_iter().enumerate() {
        // Both held by one pin, and then by none.
        let form = std::sync::Arc::new(form);
        let slot = pinned();
        retire(&form);
        retire(&form);
        list.sweep(&sh.readers);
        assert_eq!(counts(), (bytes, bytes, 0), "form {i}: held");
        // A copy of it is another form.
        let copy = std::sync::Arc::new((*form).clone());
        retire(&copy);
        list.sweep(&sh.readers);
        assert_eq!(counts(), (2 * bytes, 2 * bytes, 0), "form {i}: a copy");
        unpinned(slot);
        swept(&sh, list);
        crate::bytes::wait_for("the frees", || counts() == (0, 0, 0));

        // The first freed, the second held by a pin that came between them.
        let early = pinned();
        retire(&form);
        let late = pinned();
        retire(&form);
        unpinned(early);
        crate::bytes::wait_for("the first gone", || {
            list.sweep(&sh.readers);
            list.len() == 1 && list.given_len.load(AtomicOrdering::Relaxed) == 0
        });
        assert_eq!(counts(), (bytes, bytes, 0), "form {i}: the second's");
        unpinned(late);
        swept(&sh, list);
        crate::bytes::wait_for("the second", || counts() == (0, 0, 0));

        // Two handed over together as a third comes, with another form that
        // makes them dear enough to be.
        hold_frees(&sh, true);
        retire(&form);
        retire(&form);
        retire(&copy);
        drop(copy);
        swept(&sh, list);
        assert_eq!(counts(), (2 * bytes, 0, 2 * bytes), "form {i}: handed");
        let slot = pinned();
        retire(&form);
        list.sweep(&sh.readers);
        assert_eq!(
            counts(),
            (2 * bytes, bytes, bytes),
            "form {i}: a pin's again"
        );
        hold_frees(&sh, false);
        crate::bytes::wait_for("the thread's", || counts() == (bytes, bytes, 0));
        unpinned(slot);
        swept(&sh, list);
        crate::bytes::wait_for("all of it", || counts() == (0, 0, 0));
    }
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The most the writer's cache and what pins keep of its forms are counted
/// to come to together as `f` retires some, held to what they came to before
/// it: a form is moved from one count to the other, and is never in both.
fn counted_as_it_retires(db: &Db, f: impl FnOnce()) {
    let sum = |sh: &Shared| {
        let own = sh.own();
        let ld = |n: &AtomicUsize| n.load(AtomicOrdering::Relaxed);
        ld(&own.writers) + ld(&own.forms_kept)
    };
    let before = sum(&db.shared);
    let most = std::rc::Rc::new(std::cell::Cell::new((0, 0)));
    AT_RETIRED.set(Some(Box::new({
        let most = most.clone();
        move |sh: &Shared| {
            let (n, was) = most.get();
            most.set((n + 1, was.max(sum(sh))));
        }
    })));
    f();
    AT_RETIRED.set(None);
    let (n, most) = most.get();
    assert!(n > 0 && most > 0, "premise: published, and retired");
    assert!(most <= before, "{most} bytes counted of {before}");
}

/// The writer's cache given up is out of its count before what a state or a
/// reader keeps of it is counted as that: whoever sums the store's bytes
/// meanwhile, on another thread, finds no form in both.
#[test]
fn a_cache_given_up_is_never_counted_beside_what_is_kept_of_it() {
    let (dir, mut db) = published("snapshot-ends-given-up", inline());
    let r = db.reader().unwrap();
    sees_all(&r);
    for i in (0..4000u32).step_by(7) {
        db.put(&i.to_be_bytes(), &[2; 100]);
    }
    db.commit().unwrap();
    db.sweep_retired_forms();
    let ld = |n: &AtomicUsize| n.load(AtomicOrdering::Relaxed);
    let op = db.op();
    let before = ld(&db.shared.own().writers);
    assert!(
        before > 0 && ld(&db.shared.own().forms_kept) == 0,
        "premise"
    );
    let most = std::rc::Rc::new(std::cell::Cell::new((0, 0)));
    AT_RETIRED.set(Some(Box::new({
        let most = most.clone();
        move |sh: &Shared| {
            let own = sh.own();
            let (n, was) = most.get();
            most.set((n + 1, was.max(ld(&own.writers) + ld(&own.forms_kept))));
        }
    })));
    db.drop_blocks();
    AT_RETIRED.set(None);
    let (n, most) = most.get();
    assert!(n > 0 && most > 0, "premise: published, and retired");
    assert!(most <= before, "{most} bytes counted of {before}");
    drop(op);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// So is a block the writer lets go of alone, whether from the table in its
/// hand or shed from another partition's.
#[test]
fn a_block_let_go_of_is_never_counted_beside_what_is_kept_of_it() {
    let (dir, mut db) = published(
        "snapshot-ends-one-block",
        Options {
            partition_bytes: Some(64 << 10),
            scan_cache_bytes: 64 << 20,
            ..inline()
        },
    );
    let r = db.reader().unwrap();
    sees_all(&r);
    for i in (0..4000u32).step_by(7) {
        db.put(&i.to_be_bytes(), &[2; 100]);
    }
    db.commit().unwrap();
    db.sweep_retired_forms();
    let op = db.op();
    let tables = db.fs().tables.borrow();
    let mut held = tables[0].borrow_mut();
    let first = held.as_mut().unwrap();
    counted_as_it_retires(&db, || {
        db.unlist(0, 0, first);
    });
    // Nothing of the first partition is left to shed.
    for b in 1..first.slots.len() {
        db.unlist(0, b, first);
    }
    db.set_cache_bytes(db.fs().cache_bytes.get() + (64 << 20));
    counted_as_it_retires(&db, || db.shed(0, 0, first));
    let left = tables[1].borrow();
    let shed = left.as_ref().unwrap().slots.iter().all(|s| s.is_none());
    assert!(shed, "premise: another partition's");
    drop((left, held));
    drop((tables, op, r));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// And so are the forms of partitions a merge rewrote, which the writer drops
/// at its look at the new state.
#[test]
fn the_forms_of_rewritten_partitions_are_never_counted_twice() {
    let opts = Options {
        partition_bytes: Some(64 << 10),
        l0_trigger: 1,
        ..inline()
    };
    let (dir, mut db) = published("snapshot-ends-rewritten", opts);
    let r = db.reader().unwrap();
    sees_all(&r);
    for i in (0..4000u32).step_by(7) {
        db.put(&i.to_be_bytes(), &[2; 100]);
    }
    db.commit().unwrap();
    sees_all(&db);
    db.put(&5u32.to_be_bytes(), &[2; 100]);
    db.commit().unwrap();
    // A caller's pin, for which what it can read of the old state is kept.
    let mut c = endless(&r);
    assert!(c.next_value().unwrap().is_some());
    let op = db.op();
    let st = db.state();
    // A wide form a reader's walk holds, in a partition that is carried: it
    // goes at the look, which makes none.
    let wide = std::sync::Arc::new(Cached::Wide(WideBlock {
        sorted: vec![(0, 0); 1000],
        ..WideBlock::default()
    }));
    {
        let tables = db.fs().tables.borrow();
        let mut held = tables[0].borrow_mut();
        db.unlist(0, 0, held.as_mut().unwrap());
        held.as_mut().unwrap().slots[0] = Some(wide.clone());
    }
    db.set_cache_bytes(db.fs().cache_bytes.get() + db.fbytes(&wide));
    counted_as_it_retires(&db, || assert!(db.rebase_tables(st), "carried"));
    let was = std::mem::take(&mut *db.fs().tables.borrow_mut());
    // The tables as a rewrite of every partition finds them: of layouts the
    // state has none of.
    for t in &was {
        t.borrow_mut().as_mut().expect("a table").layout = u64::MAX;
    }
    *db.fs().tables.borrow_mut() = was;
    let ld = |n: &AtomicUsize| n.load(AtomicOrdering::Relaxed);
    let own = db.shared.own();
    let (cache, kept) = (ld(&own.writers), ld(&own.forms_kept));
    counted_as_it_retires(&db, || assert!(db.rebase_tables(st), "carried"));
    assert_eq!(ld(&own.forms_kept) - kept, cache, "premise: all of it kept");
    drop((op, c));
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A form a sweep finds retired twice goes to the thread that frees, as one
/// retired once does, with its last retirement: the one before it gives
/// nothing back, and is the sweep's. So are both of one that the writer's
/// cache holds as well.
#[test]
fn a_form_retired_twice_is_not_the_sweeps_to_free() {
    let (dir, db) = fixture("aside-twice", threaded());
    let sh = db.shared.clone();
    let list = &sh.retired_forms;
    let bytes = FREED_HERE;
    let retire = |form: std::sync::Arc<Cached>| {
        let form = Box::into_raw(Box::new(CanonicalForm { form, bytes, at: 0 }));
        list.push(REACHED_OPEN, sh.readers.bump(), RetiredForm(form));
    };
    let made = || std::sync::Arc::new(Cached::Block(CachedBlock::default()));
    let slot = sh.readers.claim().unwrap();
    let swept_of = |retired: Vec<std::sync::Arc<Cached>>| {
        sh.readers.pin(slot);
        let n = retired.len();
        retired.into_iter().for_each(retire);
        assert_eq!(list.len(), n, "premise: one sweep's");
        FORMS_FREED.set(0);
        sh.readers.unpin(slot);
        swept(&sh, list);
        FORMS_FREED.get()
    };
    for round in 0..2 {
        // The second round's are retired again, after a retirement that is
        // over and one of a copy.
        let form = made();
        if round == 1 {
            assert_eq!(swept_of(vec![form.clone()]), 1, "the cache's");
        }
        let form = std::sync::Arc::new((*form).clone());
        assert_eq!(swept_of(vec![form.clone(), form]), 1, "round {round}");
        let (form, cache) = (made(), made());
        let shared = vec![cache.clone(), cache.clone(), form.clone(), form.clone()];
        assert_eq!(swept_of(shared), 4, "round {round}: the cache's");
        let three = vec![form.clone(), form.clone(), form];
        assert_eq!(swept_of(three), 2, "let go of since");
        drop(cache);
    }
    sh.readers.release(slot);
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The bytes counted as waiting of what states handed over, and those of the
/// segments among it that nothing else holds.
fn states_wait(sh: &Shared) -> (usize, usize) {
    let states = &sh.readers.freer.states;
    let mut alone = 0;
    states.census(&sh.readers, |p| {
        let sole = |s: &&std::sync::Arc<Seg>| std::sync::Arc::strong_count(s) == 1;
        let segs = p._segs.iter().filter(sole);
        alone += segs.map(|s| s.file_bytes() as usize).sum::<usize>();
    });
    (states.given_bytes.load(AtomicOrdering::Relaxed), alone)
}

/// A store whose every flush merges what stands: each round replaces the
/// segments of the one before.
fn all_replaced(name: &str, one_file: bool) -> (std::path::PathBuf, Db) {
    let opts = Options {
        direct_ingest: false,
        one_file,
        ..threaded()
    };
    let (dir, mut db) = fixture(name, opts);
    round_of(&mut db, 0);
    // Started, for a hold to stand at.
    form_swept(&db.shared, FREED_HERE);
    assert!(db.shared.trim_thread.get().is_some(), "premise: started");
    (dir, db)
}

fn round_of(db: &mut Db, i: u8) {
    for k in 0..4000u32 {
        db.put(&k.to_be_bytes(), &[i; 1000]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle_work().unwrap();
}

/// What replaced states hand over is bounded, by the bound and the store's
/// own size beside it, however long the thread that
/// frees is at something else, whether they come one at a time or many a
/// reader's pin held together, whose segments several of them hold; and all
/// of it is counted off once freed, by the thread or by the close.
#[test]
fn states_free_their_own_past_what_waits_for_the_thread() {
    let (dir, mut db) = all_replaced("aside-states-most", false);
    let sh = db.shared.clone();
    let state = 16 << 20;
    for pinned in [false, true] {
        hold_frees(&sh, true);
        let (mut most, data) = (0, {
            let _op = db.op();
            db.state().data_bytes as usize
        });
        for i in 0..5 {
            let slot = pinned.then(|| sh.readers.claim().unwrap());
            slot.inspect(|&s| sh.readers.pin(s));
            for j in 0..4 {
                round_of(&mut db, i * 4 + j);
            }
            slot.inspect(|&s| {
                sh.readers.unpin(s);
                sh.readers.release(s);
            });
            swept(&sh, &sh.retired);
            let (counted, alone) = states_wait(&sh);
            assert!(counted <= GIVEN_MOST + state, "{counted} bytes wait");
            assert!(alone <= GIVEN_MOST + state, "{alone} bytes of segments");
            most = most.max(counted);
        }
        assert!(data > 2 << 20, "premise: {data} bytes of data");
        assert!(most >= GIVEN_MOST + data, "{most} beside {data}");
        if !pinned {
            hold_frees(&sh, false);
            crate::bytes::wait_for("the frees", || states_wait(&sh) == (0, 0));
        }
    }
    db.close().unwrap();
    let states = &sh.readers.freer.states;
    let left = (
        states_wait(&sh),
        states.given_len.load(AtomicOrdering::Relaxed),
    );
    assert_eq!(left, ((0, 0), 0), "the close's");
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A segment several replaced states hold is counted once as they wait, and
/// none is while the store reads it; a form is counted with the last state
/// that was published with it.
#[test]
fn what_waiting_states_share_is_counted_once() {
    let (dir, mut db) = all_replaced("aside-states-once", false);
    let sh = db.shared.clone();
    // None of the states that the store was made with is among those counted.
    swept(&sh, &sh.retired);
    hold_frees(&sh, true);
    let slot = sh.readers.claim().unwrap();
    sh.readers.pin(slot);
    let (first, bytes) = {
        let _op = db.op();
        let bytes = db.segs().iter().map(|s| s.file_bytes() as usize);
        (db.segs()[0].clone(), bytes.sum::<usize>())
    };
    assert!(bytes > 2 << 20, "premise: much, {bytes}");
    // Two freezes and their landings beside the partitions, then the merge
    // that replaces them all.
    let fences = |db: &mut Db| {
        let _op = db.op();
        db.segs().iter().map(|s| s.blob.id()).collect::<Vec<_>>()
    };
    let before = fences(&mut db);
    for k in 0..2u32 {
        db.put(&k.to_be_bytes(), &[9; 1000]);
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle_work().unwrap();
    }
    assert!(fences(&mut db).starts_with(&before), "premise: not merged");
    let holds = std::sync::Arc::strong_count(&first);
    assert!(holds > 3, "premise: several states hold it, {holds}");
    round_of(&mut db, 7);
    assert!(
        !fences(&mut db).contains(&first.blob.id()),
        "premise: merged"
    );
    drop(first);
    let lists = || sh.retired.len();
    assert!(lists() > 3, "premise: held by the pin");
    let mut left = std::collections::HashMap::new();
    walked(&sh, &sh.retired, |st| {
        let segs = st.segs.iter();
        for s in segs.filter(|s| s.left.load(AtomicOrdering::Relaxed)) {
            left.insert(s.blob.id(), s.file_bytes() as usize);
        }
    });
    let said = left.into_values().sum::<usize>();
    sh.readers.unpin(slot);
    sh.readers.release(slot);
    swept(&sh, &sh.retired);
    let (counted, alone) = states_wait(&sh);
    assert!(said >= bytes, "{said} left of {bytes}");
    assert_eq!(counted, said, "once, however many hold it");
    assert!(alone <= counted, "{alone} of {counted}");
    // Beside them the pieces, and what the writes sealed on the way.
    assert!(counted < 3 * bytes, "{counted} of {bytes}");
    hold_frees(&sh, false);
    crate::bytes::wait_for("the frees", || states_wait(&sh) == (0, 0));
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The forms the next state is published with are not counted with the one
/// it replaces: they wait with the last that has them.
#[test]
fn forms_carried_to_the_next_state_wait_with_it() {
    // A freeze that carries what is published.
    let opts = Options {
        freeze_settles: true,
        ..threaded()
    };
    let (dir, mut db) = wide_forms("aside-states-forms", opts);
    let sh = db.shared.clone();
    // None of the states that the store was made with is among those counted.
    swept(&sh, &sh.retired);
    hold_frees(&sh, true);
    let slot = sh.readers.claim().unwrap();
    sh.readers.pin(slot);
    db.put(&1u32.to_be_bytes(), &[3; 100]);
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle_work().unwrap();
    // And a freeze as the store makes it, whose state has none.
    db.r.opts.freeze_settles = false;
    db.put(&2u32.to_be_bytes(), &[3; 100]);
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle_work().unwrap();
    let of = |n: &AtomicUsize| n.load(AtomicOrdering::Relaxed);
    let forms = walked(&sh, &sh.retired, |st| {
        (of(&st.forms_bytes), of(&st.forms_carried))
    });
    let had = forms.iter().map(|f| f.0).sum::<usize>();
    let carried = forms.iter().map(|f| f.1).sum::<usize>();
    assert!(carried > 2 << 20, "premise: {carried} bytes carried");
    assert!(had > carried + (2 << 20), "premise: not all of {had}");
    sh.readers.unpin(slot);
    sh.readers.release(slot);
    swept(&sh, &sh.retired);
    let mut waits = 0;
    let states = &sh.readers.freer.states;
    states.census(&sh.readers, |p| waits += p.bytes);
    assert_eq!(waits, had, "premise: handed over, every state");
    let counted = states.given_bytes.load(AtomicOrdering::Relaxed);
    assert_eq!(counted, had - carried, "{had} in the states");
    hold_frees(&sh, false);
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The file of a store in one file grows by no more, while the thread that
/// frees is at something else, than what may wait for it.
#[test]
fn a_store_in_one_file_grows_by_no_more_than_may_wait() {
    let most = |held: bool| {
        let (dir, mut db) = all_replaced(&format!("aside-one-{held}"), true);
        let sh = db.shared.clone();
        hold_frees(&sh, held);
        for i in 0..24 {
            round_of(&mut db, i);
        }
        hold_frees(&sh, false);
        db.close().unwrap();
        drop(sh);
        let files = std::fs::read_dir(&dir).unwrap();
        let len = files.map(|f| f.unwrap().metadata().unwrap().len());
        let len = len.sum::<u64>() as usize;
        let _ = std::fs::remove_dir_all(&dir);
        len
    };
    let (free, held) = (most(false), most(true));
    let may = GIVEN_MOST + (32 << 20);
    assert!(held <= free + may, "{held} bytes against {free}");
}

/// Form files handed over are held to the bound too, and counted off.
#[test]
fn form_files_past_what_waits_for_the_thread_go_at_the_sweep() {
    let (dir, db, seg) = large_form_file("aside-files-most");
    let sh = db.shared.clone();
    hold_frees(&sh, true);
    let bytes = seg.z.get().expect("premise: attached").file_bytes() as usize;
    assert!(bytes >= FREED_HERE, "premise: much, {bytes}");
    assert!(z_take_cell(&sh, &seg, false));
    swept(&sh, &sh.retired_z);
    let list = &sh.retired_z;
    let first = list.given.load(AtomicOrdering::Relaxed);
    assert!(!first.is_null(), "premise: handed over");
    // SAFETY: the thread that frees it is held.
    let z = unsafe { &*first }._item.z;
    let waits = || list.given_bytes.load(AtomicOrdering::Relaxed);
    assert_eq!(waits(), bytes);
    let holds = || {
        // SAFETY: the first of the list holds it still.
        let one = std::mem::ManuallyDrop::new(unsafe { std::sync::Arc::from_raw(z) });
        std::sync::Arc::strong_count(&one)
    };
    let was = holds();
    let fit = GIVEN_MOST.div_ceil(bytes);
    for _ in 0..fit + 4 {
        // SAFETY: as above.
        unsafe { std::sync::Arc::increment_strong_count(z) };
        let one = RetiredZ { z, back: None };
        list.push(REACHED_OPEN, sh.readers.bump(), one);
        swept(&sh, list);
    }
    assert_eq!((waits(), holds() - was), (fit * bytes, fit - 1));
    hold_frees(&sh, false);
    crate::bytes::wait_for("the unmapping", || waits() == 0);
    drop(seg);
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A landing that another publish came before had carried forms into a
/// state that is never published: the one it read keeps them alone, and
/// they are counted with it.
#[test]
fn forms_a_lost_landing_carried_are_counted_where_they_stay() {
    let opts = Options {
        freeze_settles: true,
        // Told little memory, the store waits for a landing before a second
        // table freezes, and this one is held.
        memory_budget: Some(table_ends::ROOM),
        ..threaded()
    };
    let (dir, mut db) = wide_forms("aside-states-lost", opts);
    let sh = db.shared.clone();
    // None of the states that the store was made with is among those counted.
    swept(&sh, &sh.retired);
    hold_frees(&sh, true);
    let slot = sh.readers.claim().unwrap();
    sh.readers.pin(slot);
    db.put(&1u32.to_be_bytes(), &[3; 100]);
    db.commit().unwrap();
    db.hold_landing_swap(true);
    db.seal().unwrap();
    crate::bytes::wait_for("the landing at its swap", || db.landing_holding());
    let at = || {
        let _op = db.op();
        let st = db.state();
        let of = |n: &AtomicUsize| n.load(AtomicOrdering::Relaxed);
        (of(&st.forms_bytes), of(&st.forms_carried))
    };
    let (had, carried) = at();
    assert!(carried > 2 << 20, "premise: {carried} of {had} carried");
    // The freeze that comes first carries none.
    db.r.opts.freeze_settles = false;
    db.put(&2u32.to_be_bytes(), &[3; 100]);
    db.commit().unwrap();
    db.seal().unwrap();
    db.hold_landing_swap(false);
    db.settle_work().unwrap();
    let mut alone = walked(&sh, &sh.retired, |st| {
        let forms = st.forms_bytes.load(AtomicOrdering::Relaxed);
        forms - st.forms_carried.load(AtomicOrdering::Relaxed)
    });
    alone.retain(|&n| n > 0);
    assert_eq!(alone, [had], "the state the landing read, and no other");
    sh.readers.unpin(slot);
    sh.readers.release(slot);
    hold_frees(&sh, false);
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two states handed over with one replaced segment between them: its bytes
/// wait once, whichever goes first.
#[test]
fn a_segment_two_waiting_states_hold_is_counted_with_one() {
    let (dir, mut db) = all_replaced("aside-states-two", false);
    let sh = db.shared.clone();
    crate::bytes::wait_for("the first frees", || {
        sh.retired_forms.given_len.load(AtomicOrdering::Relaxed) == 0
    });
    let seg = replaced_seg(&mut db, 4000);
    let bytes = seg.file_bytes() as usize;
    // As its merge left it: the states that held it have gone, and one took it.
    seg.left.store(true, AtomicOrdering::Relaxed);
    hold_frees(&sh, true);
    let was = states_wait(&sh).0;
    {
        let _op = db.op();
        let fresh = db.state().mem.clone();
        for _ in 0..2 {
            let mut st = Db::frozen_over(db.state(), &fresh, None);
            st.segs = vec![seg.clone()];
            st.hand_parts(&sh.readers.freer, &mut 0);
        }
    }
    assert_eq!(std::sync::Arc::strong_count(&seg), 3, "premise: both wait");
    assert_eq!(states_wait(&sh).0 - was, bytes);
    drop(seg);
    hold_frees(&sh, false);
    crate::bytes::wait_for("the frees", || states_wait(&sh) == (0, 0));
    db.close().unwrap();
    drop(sh);
    let _ = std::fs::remove_dir_all(&dir);
}
