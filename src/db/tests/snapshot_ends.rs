//! The end of what a snapshot's pin holds (`Slot::upto`): what each kind
//! of retired thing waits for, and where the end is taken away.
use super::*;

fn held(list: &RetireList<u32>, rd: &Readers) -> usize {
    list.sweep(rd);
    list.len()
}

/// A pin with an end holds what was published at or before it and retired
/// after the pin, and nothing else; one with none holds whatever was
/// retired after it. The same past the table's first array, and by the
/// walk the tables' own lists ask (`Readers::oldest_reaching`).
#[test]
fn a_pin_holds_what_it_stood_between_the_ends_of() {
    for asym in [false, true] {
        for past in [false, true] {
            let rd = Readers::new(asym);
            let mut slots = Vec::new();
            while slots.len() <= if past { super::READER_SLOTS + 8 } else { 1 } {
                slots.push(rd.claim().unwrap());
            }
            let s = slots.pop().unwrap();
            let what = format!("asym {asym}, past the first array {past}");
            while rd.epoch.load(AtomicOrdering::SeqCst) < 10 {
                rd.bump();
            }
            rd.pin(s);
            rd.bump();
            let end = rd.close_at(&rd.slots[s]);
            assert_eq!(end, 11, "{what}");
            for _ in 0..9 {
                rd.bump();
            }
            // Published, retired, and whether the snapshot reaches it.
            let table = [
                (0, 10, false),
                (0, 11, true),
                (11, 12, true),
                (11, 20, true),
                (12, 13, false),
                (12, 20, false),
                (REACHED_OPEN, 20, false),
            ];
            for (born, retired, reaches) in table {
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
                // And lets it go once the end is back.
                rd.reclose_at(&rd.slots[s], end);
                assert_eq!(
                    held(&open, &rd),
                    usize::from(reaches),
                    "{what}: {born}..{retired}"
                );
                assert_eq!(
                    rd.oldest_reaching(born),
                    if born <= end { 10 } else { u64::MAX },
                    "{what}: {born}"
                );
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
    let dir = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let db = Db::create(&dir, opts).unwrap();
    (dir, db)
}

fn fill(db: &mut Db, round: u8) {
    for i in 0..4000u32 {
        db.put(&i.to_be_bytes(), &[round; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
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

    assert!(
        new.own_heads(None) && old.own_heads(None),
        "premise: copies"
    );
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
                assert!(r.reaches(), "no end while the move stands");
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
        assert_eq!(r.reached.get(), 0);
        assert_eq!(r.own().upto.load(AtomicOrdering::SeqCst), r.upto.get());
        if release {
            assert_eq!(r.upto.get(), u64::MAX);
            sees(&r, 3);
        } else {
            assert!(first < r.upto.get() && r.upto.get() < u64::MAX);
            assert!(r.state().born <= r.upto.get(), "short of its own state");
            sees(&r, 2);
        }
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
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
/// it holds only with its end taken away, which each load of one asserts:
/// the published forms a scan walks, and the look for the seal's snapshot
/// of the frozen table. Its end is back after each.
#[test]
fn a_snapshots_scans_take_its_end_away_for_what_is_replaced_in_place() {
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
                ..Options::default()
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
