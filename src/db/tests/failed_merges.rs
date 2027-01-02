use super::*;
use std::collections::BTreeMap;

type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

fn scratch(name: &str) -> PathBuf {
    let d = crate::scratch::path(&format!("failed-merge-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Values past the inline limit, so that they are in blocks, which a
/// merge reads and its open does not.
fn opts() -> Options {
    Options {
        direct_ingest: false,
        publish_in_background: false,
        partition_bytes: Some(256 << 10),
        l0_trigger: 2,
        zpages: ZPages::Off,
        ..Options::default()
    }
}

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:06}").into_bytes()
}

/// A value of a kilobyte that does not compress.
fn value(k: u32, round: u32) -> Vec<u8> {
    let mut x = (u64::from(k) << 32 | u64::from(round)) ^ 0x9e37_79b9_7f4a_7c15;
    let mut v = Vec::with_capacity(1024);
    while v.len() < 1024 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v
}

fn write(db: &mut Db, model: &mut Model, keys: impl Iterator<Item = u32>, round: u32) {
    for k in keys {
        db.append(&key(k), &value(k, round));
        model.entry(key(k)).or_default().push(value(k, round));
    }
    db.commit().unwrap();
}

/// The live segments' names, partitions first.
fn live(db: &Db) -> Vec<String> {
    let _op = db.op();
    db.segs().iter().map(|s| s.name.clone()).collect()
}

/// Every file of a segment's, a merge's temp name or an ordered index in
/// the store's directory that no live segment has.
fn strays(db: &Db) -> Vec<String> {
    let names = live(db);
    let ords: Vec<String> = names.iter().filter_map(|n| Db::ord_name_for(n)).collect();
    vault::names(&db.dir)
        .unwrap()
        .into_iter()
        .filter(|n| {
            (n.ends_with(".sup") && !names.contains(n))
                || (n.starts_with("ord-") && !ords.contains(n))
                || n.starts_with("compact-")
                || n.starts_with("zpg-")
        })
        .collect()
}

/// The outputs the store's merges have begun: each takes an id.
fn next_id(db: &Db) -> u64 {
    db.shared.next_seg.load(AtomicOrdering::Acquire)
}

fn holds(db: &Db, model: &Model, what: &str) {
    for (k, want) in model {
        let mut got = Vec::new();
        db.read_all(k, |v| got.push(v.to_vec())).unwrap();
        assert!(got == *want, "{what}: {}", String::from_utf8_lossy(k));
    }
}

/// The partitions' fences and the pieces cut at each, in key order.
fn pieces_a_range(db: &Db) -> Vec<(Fence, usize)> {
    let _op = db.op();
    let segs = db.segs();
    segs.iter()
        .filter(|s| s.level > 0)
        .map(|p| {
            let over = segs
                .iter()
                .filter(|s| s.level == 0 && fences_overlap(&s.lo, &s.hi, &p.lo, &p.hi))
                .count();
            ((p.lo.clone(), p.hi.clone()), over)
        })
        .collect()
}

fn landed(db: &mut Db) {
    db.seal().unwrap();
    crate::bytes::wait_for("the seal's landing", || {
        if db.in_flight().0 {
            db.commit().unwrap();
        }
        !db.in_flight().0
    });
}

/// A block of the last partition's values that does not read as it was
/// written: the merge that reads it gives back the outputs it had
/// finished and the one it was writing, the input is refused from then on
/// with the merge's words, by its name, and no merge reads it again. The
/// ranges beside it are merged all the same, by the plans and by the
/// flush, which answers the refusal.
#[test]
fn a_merge_that_meets_a_damaged_block_leaves_nothing_and_its_range_alone_waits() {
    let d = scratch("block");
    let mut model = Model::new();
    let mut db = Db::create(&d, opts()).unwrap();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    let (parts, l0) = db.levels();
    assert!(parts >= 4 && l0 == 0, "premise: {parts} partitions");
    let last = live(&db).pop().unwrap();
    drop(db);
    let at = |d: &Path| {
        let bytes = std::fs::read(d.join(&last)).unwrap();
        (bytes[bytes.len() / 4 * 3], bytes.len() as u64 / 4 * 3)
    };
    let write_at = |byte: u8, at: u64| {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(d.join(&last))
            .unwrap();
        f.write_all_at(&[byte], at).unwrap();
    };
    let (byte, off) = at(&d);
    write_at(byte ^ 1, off);
    let mut db = Db::open(&d, opts()).unwrap();
    // Every range due at once, so that one merge takes them, in key order,
    // and has finished outputs as it meets the damage.
    write(&mut db, &mut model, (0..2000).step_by(10), 1);
    landed(&mut db);
    assert_eq!(db.levels(), (parts, parts), "premise: a piece a range");
    let before = next_id(&db);
    let mut words = Vec::new();
    for round in 0..3 {
        let e = db.flush().expect_err("the damage answered").to_string();
        assert!(
            e.contains(&format!("compact input {last}")) && e.contains("block checksum mismatch"),
            "flush {round}: {e}"
        );
        words.push(e);
        assert_eq!(strays(&db), Vec::<String>::new(), "flush {round}");
        if round == 0 {
            assert!(
                next_id(&db) >= before + 2,
                "premise: outputs finished ahead of the damage"
            );
            // The byte put back: a merge that read the input again would
            // be made.
            write_at(byte, off);
        }
    }
    assert!(words.iter().all(|w| *w == words[0]), "{words:?}");
    let over = |db: &Db| -> Vec<usize> { pieces_a_range(db).iter().map(|(_, n)| *n).collect() };
    let mut want = vec![0; parts];
    want[parts - 1] = 1;
    assert_eq!(over(&db), want, "the flush drained the ranges beside");
    // And the plans of the landings merge the ranges beside, though the
    // refused one holds the most pieces from here on.
    let mut told = 0;
    for round in 2..8 {
        write(&mut db, &mut model, (0..2000).step_by(10), round);
        db.seal().unwrap();
        // A commit after the seal's landing answers the refusal, where the
        // landing's plan found nothing else due.
        let mut landed = false;
        crate::bytes::wait_for("the seal's landing and a commit after", || {
            let last_look = landed;
            landed = !db.in_flight().0;
            if let Err(e) = db.commit() {
                assert!(e.to_string().contains(&last), "round {round}: {e}");
                told += 1;
            }
            last_look
        });
        let _ = db.settle();
        let _ = db.commit();
    }
    let _ = db.settle();
    assert!(told > 0, "no landing answered the refusal");
    let n = over(&db);
    assert!(
        n[..parts - 1].iter().all(|n| *n <= opts().l0_trigger) && n[parts - 1] >= 7,
        "the pieces over each range: {n:?}"
    );
    assert_eq!(strays(&db), Vec::<String>::new());
    // Sound in the file by now, every key reads.
    holds(&db, &model, "live");
    drop(db);
    let mut db = Db::open(&d, opts()).unwrap();
    db.flush().expect("a reopened store reads the input again");
    assert_eq!(db.levels().1, 0);
    holds(&db, &model, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The last byte but a quarter of a live segment's file flipped, in its
/// values, while no store has it open.
fn damage(d: &Path, name: &str) {
    use std::os::unix::fs::FileExt;
    let at = d.join(name);
    let bytes = std::fs::read(&at).unwrap();
    let off = bytes.len() / 4 * 3;
    let f = std::fs::OpenOptions::new().write(true).open(at).unwrap();
    f.write_all_at(&[bytes[off] ^ 1], off as u64).unwrap();
}

/// A store with no partitions yet, one of whose pieces is damaged, tells
/// its refusal at a seal's landing and to a flush, and not at the plans
/// the scans make: told at each, it refused every commit that followed a
/// scan.
#[test]
fn a_store_of_no_partitions_over_a_damaged_piece_goes_on_committing() {
    let d = scratch("unpartitioned");
    let mut model = Model::new();
    let laying = || Options {
        l0_trigger: 100,
        ..opts()
    };
    let mut db = Db::create(&d, laying()).unwrap();
    for round in 0..2 {
        write(&mut db, &mut model, 0..600, round);
        landed(&mut db);
    }
    assert_eq!(db.levels(), (0, 2), "premise: two pieces");
    let bad = live(&db).pop().unwrap();
    drop(db);
    damage(&d, &bad);
    let mut db = Db::open(&d, opts()).unwrap();
    let scan_and_plan = |db: &mut Db| {
        db.scan(b"", 1, |_, _| ()).unwrap();
        db.with_maint(|m| {
            // Joined here, and landed by no second look of the plan's.
            hold_starts(m, true);
            m.idle_plan();
            hold_starts(m, false);
            while !m.compacting.is_empty() {
                m.join_merge(0)?;
            }
            Ok(())
        })
    };
    // The merge that meets the damage, and its answer.
    let e = scan_and_plan(&mut db).expect_err("the merge's failure");
    assert!(e.to_string().contains(&bad), "{e}");
    let ids = next_id(&db);
    for i in 0..20 {
        scan_and_plan(&mut db).unwrap();
        db.append(&key(9000 + i), b"after");
        db.commit().unwrap_or_else(|e| panic!("commit {i}: {e}"));
        model.insert(key(9000 + i), vec![b"after".to_vec()]);
    }
    assert_eq!(next_id(&db), ids, "no merge planned over it");
    // At a landing the refusal is told, once.
    db.seal().unwrap();
    let mut told = 0;
    crate::bytes::wait_for("the landing's answer", || {
        if let Err(e) = db.commit() {
            assert!(e.to_string().contains(&bad), "{e}");
            told += 1;
        }
        told > 0
    });
    for _ in 0..5 {
        db.commit().unwrap();
    }
    let e = db.flush().expect_err("the damage answered");
    assert!(e.to_string().contains(&bad), "{e}");
    assert_eq!(strays(&db), Vec::<String>::new());
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// `opts` in a store that takes each write by itself, or in one that commits
/// batches.
fn taking(by_write: bool) -> Options {
    match by_write {
        true => Options {
            sync: SyncPolicy::Unlogged,
            atomicity: Atomicity::Write,
            ..opts()
        },
        false => opts(),
    }
}

/// A seal that cannot make its segment durable stops the seals, in a store that
/// takes each write by itself as in one that commits batches: the next seal
/// answers it, and every one after, and none of them freezes a table.
#[test]
fn a_seal_behind_one_that_failed_answers_the_kept_failure() {
    for by_write in [true, false] {
        let d = scratch(&format!("seal-kept-{by_write}"));
        let mut db = Db::create(&d, taking(by_write)).unwrap();
        db.append(&key(0), b"v");
        db.fail_next_seal_sync();
        db.seal().unwrap();
        for i in 1..4 {
            db.append(&key(i), b"v");
            db.seal().expect_err("the failure is kept");
            let _op = db.op();
            assert_eq!(db.frozen().len(), 1, "by write: {by_write}, seal {i}");
        }
        assert!(db.lost.is_some(), "premise: kept");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A seal in a store that takes each write by itself, its segment work on the
/// writer's thread, goes past what the landing it waits for tells of a damaged
/// piece: the failure is the next commit's answer, every write stands, and the
/// seal after it is made. One that commits batches answers the seal with it, as
/// its commit does.
#[test]
fn a_seal_that_waits_for_a_landing_over_a_damaged_piece_is_made_where_writes_stand() {
    for by_write in [true, false] {
        let d = scratch(&format!("landing-told-{by_write}"));
        let mut model = Model::new();
        let laying = Options {
            l0_trigger: 100,
            ..taking(by_write)
        };
        let mut db = Db::create(&d, laying).unwrap();
        for round in 0..2 {
            write(&mut db, &mut model, 0..600, round);
            landed(&mut db);
        }
        assert_eq!(db.levels(), (0, 2), "premise: two pieces");
        let bad = live(&db).pop().unwrap();
        drop(db);
        damage(&d, &bad);
        let mut db = Db::open(&d, taking(by_write)).unwrap();
        db.scan(b"", 1, |_, _| ()).unwrap();
        db.with_maint(|m| {
            // Joined here, and landed by no second look of the plan's.
            hold_starts(m, true);
            m.idle_plan();
            hold_starts(m, false);
            while !m.compacting.is_empty() {
                m.join_merge(0)?;
            }
            Ok(())
        })
        .expect_err("the merge's failure");
        // Each seal waits for the landing of the one before.
        let (mut told, mut after) = (0, Model::new());
        for i in 0..4 {
            db.append(&key(9000 + i), b"after");
            after.insert(key(9000 + i), vec![b"after".to_vec()]);
            match db.seal() {
                // One with no seal before it in flight waits for none.
                Ok(()) => {}
                Err(e) => {
                    assert!(!by_write, "seal {i}: {e}");
                    assert!(e.to_string().contains(&bad), "seal {i}: {e}");
                    told += 1;
                }
            }
        }
        if by_write {
            assert!(db.shared.maint_err_waits(), "premise: a landing told");
            let e = db.commit().expect_err("the failure is a commit's");
            assert!(e.to_string().contains(&bad), "{e}");
            told += 1;
            holds(&db, &after, "written past the failure");
        }
        assert!(told > 0, "premise: a landing told");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A merge in flight past the close's settle, which the segment work joins
/// as it stops, that fails is the close's answer: no call comes after it.
/// Every commit stays, and one that ends whole is no answer.
#[test]
fn a_close_answers_a_merge_that_fails_past_its_settle() {
    for damaged in [true, false] {
        let d = scratch(&format!("close-{damaged}"));
        let mut model = Model::new();
        let laying = || Options {
            l0_trigger: 100,
            ..opts()
        };
        let mut db = Db::create(&d, laying()).unwrap();
        for round in 0..2 {
            write(&mut db, &mut model, 0..600, round);
            landed(&mut db);
        }
        let bad = live(&db).pop().unwrap();
        drop(db);
        if damaged {
            damage(&d, &bad);
        }
        let mut db = Db::open(&d, opts()).unwrap();
        db.scan(b"", 1, |_, _| ()).unwrap();
        db.with_maint(|m| {
            hold_starts(m, true);
            m.idle_plan();
            assert_eq!(m.compacting.len(), 1, "premise: a merge in flight");
            hold_starts(m, false);
            Ok(())
        })
        .unwrap();
        // The close from its settle's answer on.
        let closed = db.close_ended(Met::default());
        if damaged {
            let e = closed.expect_err("the merge's failure").to_string();
            assert!(e.contains(&bad), "{e}");
        } else {
            closed.unwrap();
            let db = Db::open(&d, opts()).unwrap();
            holds(&db, &model, "reopened");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A close is the last call that can tell of a failure, and tells of each that
/// waited as it began: the write refused, which is its answer, and the segment
/// work's beside it, whichever of its steps would have answered that one, and
/// where none would.
#[test]
fn a_close_tells_of_every_failure_that_waited() {
    for by_write in [false, true] {
        for publish_in_background in [false, true] {
            let what = format!("by write {by_write}, a thread {publish_in_background}");
            let d = scratch("close-tells-both");
            let o = Options {
                publish_in_background,
                ..taking(by_write)
            };
            let mut db = Db::create(&d, o).unwrap();
            db.append(&key(0), b"v");
            db.append(&vec![b'k'; crate::db::MAX_KEY_LEN + 1], b"v");
            db.put_segment_work_err("a merge that failed before it");
            let e = db.close().expect_err("two failures waited");
            assert_eq!(e.kind(), crate::ErrorKind::Refused, "{what}: {e}");
            let words = e.to_string();
            for told in ["a key of", "a merge that failed before it"] {
                assert_eq!(words.matches(told).count(), 1, "{what}: {words}");
            }
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A failure that waited as a close began is told beside one the store keeps,
/// which the close meets itself and every step of it answers from there: its
/// seal's.
#[test]
fn a_close_tells_of_a_failure_that_waited_beside_one_that_is_kept() {
    for by_write in [false, true] {
        for publish_in_background in [false, true] {
            let what = format!("by write {by_write}, a thread {publish_in_background}");
            let d = scratch("close-tells-beside-kept");
            let o = Options {
                publish_in_background,
                ..taking(by_write)
            };
            let mut db = Db::create(&d, o).unwrap();
            db.append(&key(0), b"v");
            db.put_segment_work_err("a merge that failed before it");
            db.fail_next_seal_sync();
            let e = db.close().expect_err("a seal's sync that failed");
            assert_eq!(e.kind(), crate::ErrorKind::Kept, "{what}: {e}");
            let words = e.to_string();
            let told = words.matches("a merge that failed before it").count();
            assert_eq!(told, 1, "{what}: {words}");
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// What the segment work left for a close is told beside what its steps met. A
/// want of room is not, where one met already is of the same code: a merge that
/// is made again names another file. One of another code is, and one the store
/// keeps whatever its code, which is the answer.
#[test]
fn a_want_of_room_left_for_a_close_is_told_once() {
    let of = |code: i32, file: &str| {
        let e = std::io::Error::from_raw_os_error(code);
        vault::reworded(&e, format!("{file}: {e}"))
    };
    let kept = |file: &str| crate::error::marked(crate::ErrorKind::Kept, of(libc::ENOSPC, file));
    let mut met = Met::default();
    met.add_left(of(libc::ENOSPC, "first"));
    met.add_left(of(libc::ENOSPC, "again"));
    met.add_left(of(libc::EDQUOT, "a quota"));
    met.add_left(of(libc::EIO, "a device"));
    met.add_left(of(libc::EIO, "a device again"));
    met.add_left(kept("a sync"));
    let e = met.answer().expect_err("five failures");
    assert_eq!(e.kind(), crate::ErrorKind::Kept, "{e}");
    let words = e.to_string();
    for (told, times) in [
        ("first", 1),
        ("again", 1),
        ("a quota", 1),
        ("a device", 2),
        ("a sync", 1),
    ] {
        assert_eq!(words.matches(told).count(), times, "{told}: {words}");
    }
}

/// Once a store closes each failure left for it is kept beside those before it,
/// in the order they came, where a store that goes on has a place for one; and
/// so is what the seal queue's stop leaves, which takes that place itself.
#[test]
fn a_closing_store_is_left_every_failure() {
    let d = scratch("close-left");
    let db = Db::create(&d, opts()).unwrap();
    for failure in ["the first", "the second"] {
        db.put_segment_work_err(failure);
    }
    db.shared.begin_close();
    for failure in ["the third", "the fourth"] {
        db.put_segment_work_err(failure);
    }
    let stop = std::io::Error::other("the stop's");
    db.shared.wedge(crate::db::KEPT_SEAL, &stop);
    let left: Vec<String> = db
        .shared
        .left_closing()
        .iter()
        .map(|e| e.to_string())
        .collect();
    let want = ["the first", "the third", "the fourth", "the stop's"];
    assert_eq!(left.len(), want.len(), "{left:?}");
    for (left, want) in left.iter().zip(want) {
        assert!(left.contains(want), "{left} where {want} was left");
    }
    assert!(db.shared.left_closing().is_empty(), "told twice");
    db.close().expect_err("the seal queue stopped");
    let _ = std::fs::remove_dir_all(&d);
}

/// What waits for a call once the close is past its steps is told, the writer's
/// own and the segment work's, and so is what the store's drop then meets: a
/// merge still in flight that fails as it is joined.
#[test]
fn a_closes_end_tells_of_what_waits_and_of_what_the_drop_meets() {
    let d = scratch("close-end");
    let mut model = Model::new();
    let o = || Options {
        partition_on_flush: false,
        flush_schedules: true,
        ..opts()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    let last = live(&db).pop().unwrap();
    drop(db);
    damage(&d, &last);
    let mut db = Db::open(&d, o()).unwrap();
    // One piece over the last range alone: the merge it makes due meets the
    // damage, and nothing joins it before the drop.
    write(&mut db, &mut model, 1990..2000, 1);
    db.flush().expect("the merge scheduled");
    assert!(db.in_flight().1, "premise: a merge in flight");
    let (own, works) = ("the writer's own failure", "a merge that failed before it");
    db.pending_err = Some(err(own));
    db.put_segment_work_err(works);
    let e = db.close_ended(Met::default()).expect_err("three failures");
    let words = e.to_string();
    for told in [own, works, last.as_str()] {
        assert!(words.contains(told), "{told}: {words}");
    }
    assert_eq!(words.matches("a failure that waited").count(), 2, "{words}");
    let _ = std::fs::remove_dir_all(&d);
}

/// A step of the close that fails is made once more, and both tries are told
/// where they differ. Of one kind and one code of the system's the second alone
/// is, whose words may name another file; but not where the first told of a
/// refusal that had waited. A step that goes well at its second try goes on.
#[test]
fn both_tries_of_a_closes_step_are_told_where_they_differ() {
    use std::io::Error;
    thread_local! {
        static TRIES: std::cell::RefCell<Vec<Error>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let os = |code: i32, file: &str| {
        let e = Error::from_raw_os_error(code);
        vault::reworded(&e, format!("{file}: {e}"))
    };
    let kept = |e: Error| crate::error::marked(crate::ErrorKind::Kept, e);
    let full = |file: &str| os(libc::ENOSPC, file);
    let d = scratch("close-step");
    let mut db = Db::create(&d, opts()).unwrap();
    for (what, waits, first, second, both) in [
        (
            "one code",
            false,
            full("first"),
            Some(full("second")),
            false,
        ),
        (
            "one that waited",
            true,
            full("first"),
            Some(full("second")),
            true,
        ),
        (
            "two codes",
            false,
            full("first"),
            Some(os(libc::EDQUOT, "second")),
            true,
        ),
        (
            "two kinds",
            false,
            full("first"),
            Some(kept(full("second"))),
            true,
        ),
        ("no code", false, err("first"), Some(err("second")), true),
        ("well at last", false, full("first"), None, true),
    ] {
        let goes_on = second.is_none();
        TRIES.set(second.into_iter().chain([first]).collect());
        db.pending_err = waits.then(|| err("a refusal"));
        let mut met = Met::default();
        let step = |_: &mut Db| {
            TRIES
                .with_borrow_mut(Vec::pop)
                .map_or(Ok(()), |e| Err(e.into()))
        };
        let last = db.close_step(&mut met, step);
        db.pending_err = None;
        assert_eq!(last.is_ok(), goes_on, "{what}");
        let met: Vec<String> = met.all.iter().map(|e| e.to_string()).collect();
        assert_eq!(met.len(), usize::from(both), "{what}: {met:?}");
        assert!(met.iter().all(|m| m.contains("first")), "{what}: {met:?}");
        if let Err(e) = last {
            assert!(e.to_string().contains("second"), "{what}: {e}");
        }
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// What a close has met is answered whole, each failure once: the one the store
/// keeps first, or else the one that ended the close, or else the first met, and
/// every other beside it in the order they were met.
#[test]
fn a_closes_answer_is_of_the_failure_that_matters_most() {
    use std::io::Error;
    let io = |words: &str| Error::other(words.to_string());
    let kept = || crate::error::marked(crate::ErrorKind::Kept, io("kept"));
    assert!(Met::default().answer().is_ok());
    for (ended, keeps, want) in [
        (None, false, ["first", "second", "third"]),
        (Some(1), false, ["second", "first", "third"]),
        (None, true, ["kept", "first", "second"]),
        (Some(1), true, ["kept", "first", "second"]),
    ] {
        let mut met = Met::default();
        for (i, words) in ["first", "second", "first"].into_iter().enumerate() {
            let at = met.add(io(words).into());
            assert_eq!(at, i % 2, "one told already has its place");
            if Some(i) == ended {
                met.ended = Some(at);
            }
        }
        let last = if keeps { kept() } else { io("third") };
        assert_eq!(met.add(last.into()), 2);
        let e = met.answer().expect_err("three failures");
        assert_eq!(e.kind() == crate::ErrorKind::Kept, keeps, "{e}");
        let words = e.to_string();
        let at = want.map(|w| words.find(w).unwrap_or(usize::MAX));
        let in_order = at.windows(2).all(|two| two[0] < two[1]);
        assert!(at[0] == 0 && in_order, "{words}");
        assert_eq!(words.matches("a failure that waited").count(), 2, "{words}");
    }
}

/// A flush that leaves the merges to the background answers a range it
/// can schedule none for, since an input of it is refused.
#[test]
fn a_flush_that_schedules_its_merges_answers_a_refused_input() {
    let d = scratch("scheduled");
    let mut model = Model::new();
    let o = || Options {
        partition_on_flush: false,
        flush_schedules: true,
        ..opts()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    let last = live(&db).pop().unwrap();
    drop(db);
    damage(&d, &last);
    let mut db = Db::open(&d, o()).unwrap();
    // One piece over the last range alone: nothing else is due.
    write(&mut db, &mut model, 1990..2000, 1);
    db.flush().expect("the merge scheduled");
    let e = db.settle().expect_err("the merge that met the damage");
    assert!(e.to_string().contains(&last), "{e}");
    db.commit().expect("answered");
    let e = db.flush().expect_err("the refusal");
    assert!(e.to_string().contains(&last), "{e}");
    assert!(!db.in_flight().1, "no merge started");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A flush that meets a failure of its own while an earlier one of the segment
/// work's waits to be told, in a store that takes each write by itself, whose
/// flush goes past it: the flush takes the one that waits, which no call after
/// would find, and answers both.
#[test]
fn a_flush_that_meets_a_second_failure_answers_both() {
    let d = scratch("both");
    let mut model = Model::new();
    let o = || Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        publish_in_background: true,
        ..opts()
    };
    let mut db = Db::create(&d, o()).unwrap();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    let last = live(&db).pop().unwrap();
    db.close().unwrap();
    damage(&d, &last);
    let mut db = Db::open(&d, o()).unwrap();
    write(&mut db, &mut model, 1990..2000, 1);
    let first = "a merge that failed before it";
    db.put_segment_work_err(first);
    let e = db.flush().expect_err("the merge that met the damage");
    let e = e.to_string();
    assert!(e.contains(&last) && e.contains(first), "{e}");
    db.commit().expect("both are told");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store of batches with a write refused and, behind it, a failure of the
/// segment work's: a commit, a seal and a flush each answer the refusal first,
/// its batch dropped with it, and the failure by the call after. The other way
/// round the refusal would be left for a batch that holds no such write.
#[test]
fn what_waits_is_answered_by_a_seal_and_a_flush_in_a_commits_order() {
    type Call = fn(&mut Db) -> crate::Result<()>;
    let calls: [(&str, Call); 3] = [
        ("commit", Db::commit),
        ("seal", Db::seal),
        ("flush", Db::flush),
    ];
    let (long, why) = (vec![b'k'; MAX_KEY_LEN + 1], "a merge that failed before it");
    for (call, ask) in calls {
        let d = scratch(&format!("order-{call}"));
        let mut db = Db::create(&d, opts()).unwrap();
        let mut model = Model::new();
        write(&mut db, &mut model, 0..1, 0);
        db.append(&key(0), b"dropped with its batch");
        db.append(&long, b"v");
        db.put_segment_work_err(why);
        let e = ask(&mut db).expect_err("the refused write");
        assert_eq!(e.kind(), crate::ErrorKind::Refused, "{call}: {e}");
        let e = ask(&mut db).expect_err("the failure");
        assert!(e.to_string().contains(why), "{call}: {e}");
        write(&mut db, &mut model, 0..2, 1);
        ask(&mut db).unwrap_or_else(|e| panic!("{call}: nothing waits: {e}"));
        holds(&db, &model, call);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store that takes each write by itself, a write too long for it refused and
/// waiting for its commit, and its seal queue stopped since with nobody told.
fn stopped_behind_a_refusal(name: &str) -> (PathBuf, Db) {
    let d = scratch(name);
    let o = Options {
        publish_in_background: true,
        ..taking(true)
    };
    let mut db = Db::create(&d, o).unwrap();
    db.append(&vec![b'k'; MAX_KEY_LEN + 1], b"v");
    let e = std::io::Error::other("a seal's sync");
    db.shared.wedge(KEPT_SEAL, &e);
    (d, db)
}

/// A call behind a refusal that waits and a stop nobody has heard of. A
/// conditional write is answered by the stop, and the refusal by the commit
/// after it; a rollback answers the refusal, whether the stop has been told by
/// then or not, and a close both. The stop is every answer after.
#[test]
fn a_refusal_that_waits_behind_a_stop_is_told_by_the_call_that_takes_it() {
    use crate::ErrorKind::{Kept, Refused};
    let of = |r: crate::Result<()>| r.map_err(|e| e.kind());
    for first in ["a conditional write", "a settle", "a rollback"] {
        let (d, mut db) = stopped_behind_a_refusal("told-behind");
        let answer = match first {
            "a conditional write" => of(db.put_if(b"k", None, b"v").map(|_| ())),
            "a settle" => of(db.settle()),
            _ => of(db.rollback()),
        };
        let want = match first {
            "a rollback" => Refused,
            _ => Kept,
        };
        assert_eq!(answer, Err(want), "{first}");
        if want == Kept {
            let then = match first {
                "a settle" => of(db.rollback()),
                _ => of(db.commit()),
            };
            assert_eq!(then, Err(Refused), "behind {first}");
        }
        for _ in 0..2 {
            assert_eq!(of(db.commit()), Err(Kept), "after {first}");
        }
        assert_eq!(of(db.rollback()), Err(Kept), "after {first}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
    let (d, db) = stopped_behind_a_refusal("told-by-close");
    let e = db.close().expect_err("the two");
    assert_eq!(e.kind(), Kept, "{e}");
    let words = e.to_string();
    let told = |part: &str| words.matches(part).count();
    assert_eq!((told(KEPT_SEAL), told("a key of")), (1, 1), "{words}");
    let _ = std::fs::remove_dir_all(&d);
    // The stop alone, which is every step's answer, is told once.
    let (d, mut db) = stopped_behind_a_refusal("told-once-by-close");
    db.commit().expect_err("the refusal");
    let words = db.close().expect_err("the stop").to_string();
    assert_eq!(words.matches(KEPT_SEAL).count(), 1, "{words}");
    let _ = std::fs::remove_dir_all(&d);
}

/// A form a commit's upkeep cannot build, over a damaged block, is no
/// commit's failure: every commit is taken, on the upkeep's thread and on
/// the writer's own, the block is read for a form once, and the scan that
/// walks it answers the damage.
#[test]
fn a_form_over_a_damaged_block_fails_the_scan_that_walks_it_and_no_commit() {
    for upkeep in [Upkeep::Inline, Upkeep::Background(1)] {
        let d = scratch(&format!("form-{upkeep:?}").replace(['(', ')'], "-"));
        let mut model = Model::new();
        let o = || Options {
            l0_trigger: 100,
            upkeep,
            ..opts()
        };
        let mut db = Db::create(&d, o()).unwrap();
        write(&mut db, &mut model, 0..2000, 0);
        db.flush().unwrap();
        let last = live(&db).pop().unwrap();
        drop(db);
        damage(&d, &last);
        let mut db = Db::open(&d, o()).unwrap();
        let h = db.reader().unwrap();
        let first = |r: &Reader| {
            let mut got = Model::new();
            r.scan(b"", 500, |k, v| {
                got.entry(k.to_vec()).or_default().push(v.to_vec())
            })
            .unwrap();
            got
        };
        let sh = db.shared.clone();
        let unmade = || sh.forms_not_made.load(AtomicOrdering::Relaxed);
        for i in 0..60u32 {
            for k in (i..2000).step_by(97) {
                db.append(&key(k), format!("late-{i}").as_bytes());
                model
                    .get_mut(&key(k))
                    .unwrap()
                    .push(format!("late-{i}").into_bytes());
            }
            db.commit()
                .unwrap_or_else(|e| panic!("{upkeep:?}, commit {i}: {e}"));
            let want: Model = model
                .iter()
                .take(500)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            assert!(first(&h) == want, "{upkeep:?}: a handle's scan, {i}");
            assert!(first(&db) == want, "{upkeep:?}: the writer's scan, {i}");
        }
        db.settle().unwrap();
        db.commit().unwrap();
        let n = unmade();
        assert!(n > 0, "premise, {upkeep:?}: a form over the damage");
        assert!(n <= 4, "{upkeep:?}: {n} builds over one damaged block");
        for r in [&h, &*db] {
            let e = r
                .scan(b"", usize::MAX, |_, _| ())
                .expect_err("the scan that walks it");
            assert!(e.to_string().contains("checksum"), "{e}");
        }
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A form of a damaged block's updates alone, which a scan makes without a
/// look at the block's records, is read into a copy once and never again
/// after that read met the damage: the form stands, and every pass after
/// fills past it.
#[test]
fn a_form_read_past_its_line_over_a_damaged_block_is_converted_once() {
    const WALK: usize = 12;
    assert!((8..CACHE_DENSE).contains(&WALK));
    let d = scratch("form-light");
    let o = || Options {
        forms_convert_from: 8,
        forms_convert_reads: 1,
        l0_trigger: 100,
        upkeep: Upkeep::Inline,
        ..opts()
    };
    let mut db = Db::create(&d, o()).unwrap();
    let mut model = Model::new();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    db.shared.await_owed_landing();
    let last = live(&db).pop().unwrap();
    drop(db);
    damage(&d, &last);
    let db = Db::open(&d, o()).unwrap();
    // The block of the damaged records, and some of its keys to one side of
    // them, more than a form's reads convert it from and fewer than make it
    // dense.
    let from = {
        let _op = db.op();
        let parts = db.segs();
        parts.iter().rfind(|s| s.level > 0).unwrap().lo.clone()
    };
    let keys: Vec<Vec<u8>> = model.into_keys().filter(|k| *k >= from).collect();
    let bad = |k: &Vec<u8>| db.read_all(k, |_| ()).is_err();
    let first = keys
        .iter()
        .position(bad)
        .expect("premise: a damaged record");
    let start = first - first % CACHE_BLOCK;
    let block = &keys[start..keys.len().min(start + CACHE_BLOCK)];
    let good = |r: &&[Vec<u8>]| !r.iter().any(bad);
    let run = block
        .windows(WALK)
        .find(good)
        .expect("premise: a sound run");
    drop(db);
    let mut db = Db::open(&d, o()).unwrap();
    let h = db.reader().unwrap();
    for k in run {
        db.put(k, b"now");
    }
    db.commit().unwrap();
    let walk = |r: &Reader| {
        let got = r.scan(&run[0], WALK, |_, v| assert_eq!(v, b"now"));
        assert_eq!(got.unwrap(), WALK);
    };
    let mut tried = Vec::new();
    for i in 0..10u32 {
        walk(&h);
        walk(&db);
        db.append(&key(i), b"late");
        db.commit().unwrap();
        tried.push(db.shared.forms_not_made.load(AtomicOrdering::Relaxed));
    }
    assert!(tried[9] > 0, "premise: a pass met the damage: {tried:?}");
    assert_eq!(tried[9], 1, "read again at a pass: {tried:?}");
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The settle that would make a copy of such a form, dense by the writes it
/// files, leaves the form as it was where the block's records do not read:
/// a scan of another block answers, and the form's own keys as well.
#[test]
fn a_settle_over_a_damaged_block_leaves_the_form_it_would_copy() {
    const WALK: usize = 12;
    const { assert!(WALK < CACHE_DENSE && WALK + 4 >= CACHE_DENSE) };
    let d = scratch("form-settle");
    let o = || Options {
        l0_trigger: 100,
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        ..opts()
    };
    let mut db = Db::create(&d, o()).unwrap();
    let mut model = Model::new();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    db.shared.await_owed_landing();
    let last = live(&db).pop().unwrap();
    drop(db);
    damage(&d, &last);
    let db = Db::open(&d, o()).unwrap();
    let from = {
        let _op = db.op();
        let parts = db.segs();
        parts.iter().rfind(|s| s.level > 0).unwrap().lo.clone()
    };
    let keys: Vec<Vec<u8>> = model.into_keys().collect();
    let part = &keys[keys.partition_point(|k| *k < from)..];
    let bad = |k: &Vec<u8>| db.read_all(k, |_| ()).is_err();
    let first = part
        .iter()
        .position(bad)
        .expect("premise: a damaged record");
    let start = first - first % CACHE_BLOCK;
    assert!(
        from > keys[0] || start > 0,
        "premise: the first key is in another block"
    );
    let block = &part[start..part.len().min(start + CACHE_BLOCK)];
    let run = block
        .windows(WALK)
        .find(|r| !r.iter().any(bad))
        .expect("premise: a sound run");
    drop(db);
    let mut db = Db::open(&d, o()).unwrap();
    for k in run {
        db.put(k, b"now");
    }
    db.commit().unwrap();
    let not_made = |db: &Db| db.shared.forms_not_made.load(AtomicOrdering::Relaxed);
    for round in 0..3 {
        let walk = |db: &Db| {
            db.scan(&run[0], WALK, |_, v| assert!(v == b"now" || v == b"new"))
                .unwrap()
        };
        assert_eq!(walk(&db), WALK, "round {round}");
        for k in &run[..4] {
            db.put(k, b"new");
        }
        assert_eq!(db.scan(b"", 1, |_, _| ()).unwrap(), 1, "round {round}");
        assert_eq!(walk(&db), WALK, "round {round}: the form's own keys");
        assert_eq!(not_made(&db), 1, "round {round}: met once and passed by");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// And over a damaged block of a piece, whose partition is sound: the
/// forms are not called whole over the block that has none, which would
/// have a handle read it as one no piece writes to.
#[test]
fn a_block_whose_piece_is_damaged_is_never_read_as_clean() {
    for upkeep in [Upkeep::Inline, Upkeep::Background(1)] {
        let d = scratch(&format!("piece-{upkeep:?}").replace(['(', ')'], "-"));
        let mut model = Model::new();
        let o = || Options {
            l0_trigger: 100,
            upkeep,
            ..opts()
        };
        let mut db = Db::create(&d, o()).unwrap();
        write(&mut db, &mut model, 0..2000, 0);
        db.flush().unwrap();
        let parts = live(&db);
        write(&mut db, &mut model, 1700..2000, 1);
        landed(&mut db);
        let piece = live(&db)
            .into_iter()
            .rfind(|n| !parts.contains(n))
            .expect("premise: a piece");
        drop(db);
        damage(&d, &piece);
        let mut db = Db::open(&d, o()).unwrap();
        let h = db.reader().unwrap();
        for i in 0..40u32 {
            for r in [&h, &*db] {
                r.scan(b"", 200, |_, _| ()).unwrap();
            }
            db.append(&key(i), b"late");
            db.commit().unwrap();
            // After each fill, whatever it left the forms called.
            h.scan(b"", usize::MAX, |_, _| ())
                .expect_err("a handle's scan of the damage");
        }
        db.settle().unwrap();
        db.commit().unwrap();
        let n = db.shared.forms_not_made.load(AtomicOrdering::Relaxed);
        assert!(n > 0, "premise, {upkeep:?}: a form over the damage");
        for r in [&h, &*db] {
            let e = r
                .scan(b"", usize::MAX, |_, _| ())
                .expect_err("the scan that walks it");
            assert!(e.to_string().contains("checksum"), "{e}");
        }
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The bytes of `v`, a value no compression shrinks, in the segment
/// `name`, one of them flipped until it is given back.
struct Flipped {
    f: std::fs::File,
    at: u64,
    was: u8,
}

impl Flipped {
    fn of(d: &Path, name: &str, v: &[u8]) -> Flipped {
        let path = d.join(name);
        let bytes = std::fs::read(&path).unwrap();
        let at = bytes
            .windows(v.len())
            .position(|w| w == v)
            .expect("the value as it was written");
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        let it = Flipped {
            f,
            at: at as u64 + 8,
            was: bytes[at + 8],
        };
        it.write(it.was ^ 1);
        it
    }

    fn write(&self, b: u8) {
        use std::os::unix::fs::FileExt;
        self.f.write_all_at(&[b], self.at).unwrap();
    }
}

/// A store of two thousand keys in partitions, and the rank its first
/// partition's third block begins at: with `ahead` a builder ahead for it,
/// of any size, and the upkeep on the writer, and otherwise no builder and
/// the upkeep on its thread, whose fill makes a form of four keys dense.
fn blocks_of_a_partition(d: &Path, model: &mut Model, ahead: bool) -> (Db, u32) {
    let mut db = Db::create(d, blocks_opts(ahead)).unwrap();
    write(&mut db, model, 0..2000, 0);
    db.flush().unwrap();
    db.shared.await_owed_landing();
    let lo = 2 * CACHE_BLOCK as u32;
    let _op = db.op();
    let keys = db.segs()[0].blob.keys();
    assert!(keys > 3 * CACHE_BLOCK, "premise: {keys} keys");
    assert_eq!(db.segs()[0].raw().key_at(lo as usize), Some(&key(lo)[..]));
    drop(_op);
    (db, lo)
}

/// The settings `blocks_of_a_partition` makes its store under.
fn blocks_opts(ahead: bool) -> Options {
    // Every partition's pages in memory, whatever the machine holds as the
    // test runs: a builder leaves out a partition whose pages are not.
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_records_resident(1.0);
    Options {
        zpages_inject: Some(inject),
        l0_trigger: 100,
        upkeep: if ahead {
            Upkeep::Inline
        } else {
            Upkeep::Background(1)
        },
        scan_cache_ahead: ahead,
        scan_cache_ahead_min_blocks: 0,
        ahead_in_core_scans_div: 0,
        // A value a block, so that one is damaged alone.
        segment: SegmentOptions {
            block_size: 1024,
            ..SegmentOptions::default()
        },
        ..opts()
    }
}

/// The rows `r` gives of the `n` keys from `from`, against the model's.
fn scans_as(r: &Reader, model: &Model, from: u32, n: usize, what: &str) {
    let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    r.scan(&key(from), n, |k, v| got.push((k.to_vec(), v.to_vec())))
        .unwrap_or_else(|e| panic!("{what}: {e}"));
    let want: Vec<(Vec<u8>, Vec<u8>)> = model
        .range(key(from)..)
        .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
        .take(got.len())
        .collect();
    assert!(got.len() >= n && got == want, "{what}: {} rows", got.len());
}

/// A sparse form over a damaged value it never read, grown dense: the copy
/// that would replace it reads the value, and cannot be made. The forms are
/// not called whole over the block, and its rows ahead of the damage read.
#[test]
fn a_form_that_cannot_be_made_dense_leaves_no_block_called_clean() {
    let d = scratch("dense");
    let mut model = Model::new();
    let (mut db, lo) = blocks_of_a_partition(&d, &mut model, false);
    let bad = lo + CACHE_BLOCK as u32 - 1;
    let _flipped = Flipped::of(&d, &live(&db)[0], &value(bad, 0));
    let h = db.reader().unwrap();
    // Every write here replaces, so that none reads what it is over.
    let mut put = |db: &mut Db, keys: &[u32]| {
        for &k in keys {
            db.put(&key(k), b"later");
            model.insert(key(k), vec![b"later".to_vec()]);
        }
        db.commit().unwrap();
        model.clone()
    };
    let m = put(&mut db, &[lo, lo + 1]);
    scans_as(&db, &m, lo, 4, "the writer, a sparse form");
    let m = put(&mut db, &[lo + 2]);
    let unmade = |db: &Db| db.shared.forms_not_made.load(AtomicOrdering::Relaxed);
    assert_eq!(unmade(&db), 0, "premise: no read of the damage");
    scans_as(&h, &m, lo, 4, "a handle, a sparse form");
    scans_as(&db, &m, lo, 4, "the writer again");
    // Past four keys, and a key in a block with no form, for which the
    // fill walks the tables and meets the other.
    put(&mut db, &[0, lo + 3, lo + 4, lo + 5, lo + 6]);
    // The whole pass waited for, and not the forms' position: a pass lent
    // to publishes that ahead of its fill, and what the fill says of the
    // table after it (`Reader::fill_forms`).
    db.hold_for_upkeep();
    assert!(unmade(&db) > 0, "premise: a dense form over the damage");
    // The claim itself: the block carries a mark that has a reader build
    // its own (`publish_marker`), so no scan here tells it from a true one.
    let _op = db.op();
    assert_eq!(
        db.state().forms_at.load(AtomicOrdering::Acquire),
        db.mem().committed_log(),
        "premise: the forms at the last commit"
    );
    assert!(
        !db.state().forms_complete.load(AtomicOrdering::Acquire),
        "the forms are called whole over a block that has none"
    );
    drop(_op);
    // The rows ahead of the damage read, with every write.
    scans_as(&h, &model, lo, 16, "a handle, no form");
    scans_as(&db, &model, lo, 16, "the writer, no form");
    scans_as(&h, &model, 0, 16, "a block beside");
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A form of the builder ahead's, installed with a write since that cannot
/// be spliced into it, the value under the write unreadable at that moment:
/// it is not kept without the write.
#[test]
fn a_form_built_ahead_that_a_write_cannot_be_spliced_into_is_not_kept() {
    let d = scratch("splice");
    let mut model = Model::new();
    let (mut db, lo) = blocks_of_a_partition(&d, &mut model, true);
    db.put(&key(lo), b"later");
    model.insert(key(lo), vec![b"later".to_vec()]);
    db.commit().unwrap();
    {
        let _op = db.op();
        db.start_ahead();
        let fs = db.fs();
        let ahead = fs.ahead.borrow();
        let a = ahead.as_ref().expect("premise: a builder ahead");
        crate::bytes::wait_for("the builder's form", || {
            a.posted.load(AtomicOrdering::Acquire)
        });
    }
    let bad = lo + CACHE_BLOCK as u32 / 2;
    let flipped = Flipped::of(&d, &live(&db)[0], &value(bad, 0));
    let count = |db: &Db| {
        (
            db.shared.forms_events[3].load(AtomicOrdering::Relaxed),
            db.shared.forms_not_made.load(AtomicOrdering::Relaxed),
        )
    };
    assert_eq!(count(&db), (0, 0), "premise: nothing installed");
    db.append(&key(bad), b"since");
    model.get_mut(&key(bad)).unwrap().push(b"since".to_vec());
    db.commit().unwrap();
    // Installed by the commit or by the scan.
    let _ = db.scan(&key(lo), 1, |_, _| ());
    let (installed, unmade) = count(&db);
    assert!(
        installed == 1 && unmade > 0,
        "premise: {installed} installed, {unmade} not made"
    );
    flipped.write(flipped.was);
    let h = db.reader().unwrap();
    scans_as(&db, &model, lo, CACHE_BLOCK, "the writer");
    scans_as(&h, &model, lo, CACHE_BLOCK, "a handle");
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What the builder ahead made of a partition, met by an install that cannot
/// read that partition: it goes, counted, and the rest is installed. The
/// scan that installs answers for what it reads, the builder is done, and
/// the commit after calls the tables complete.
#[test]
fn a_part_of_the_builder_aheads_that_cannot_be_installed_strands_no_other() {
    use reader_forms::{InstallStep, INSTALL_FAILS};
    for step in [InstallStep::Table, InstallStep::Bounds] {
        let d = scratch("strands");
        let mut model = Model::new();
        let (mut db, lo) = blocks_of_a_partition(&d, &mut model, true);
        let far = 1_990;
        write(&mut db, &mut model, [lo, far].into_iter(), 1);
        {
            let _op = db.op();
            let part = |k: u32| db.segs().iter().position(|s| s.may_hold(&key(k)));
            assert!(part(lo) != part(far), "premise: two partitions");
            db.start_ahead();
            db.join_ahead();
        }
        let count = |db: &Db| {
            (
                db.shared.forms_events[3].load(AtomicOrdering::Relaxed),
                db.shared.forms_not_made.load(AtomicOrdering::Relaxed),
            )
        };
        assert_eq!(count(&db), (0, 0), "premise: nothing installed");
        INSTALL_FAILS.set(Some(step));
        let scanned = db.scan(&key(far), 1, |_, _| ());
        assert_eq!(INSTALL_FAILS.get(), None, "premise: an install failed");
        write(&mut db, &mut model, std::iter::once(lo), 2);
        {
            let _op = db.op();
            let ahead = db.fs().ahead.borrow();
            let a = ahead.as_ref().expect("premise: the state's builder");
            assert!(a.done.get(), "{step:?}: the builder is done");
        }
        let (installed, unmade) = count(&db);
        assert!(installed > 0 && unmade == 1, "{installed} {unmade}");
        assert!(scanned.is_ok(), "{step:?}: {scanned:?}");
        assert!(db.fs().tables_complete.get(), "{step:?}: complete");
        scans_as(&db, &model, 0, 2_000, "the writer");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The key the block after a form's begins at does not read: the builder
/// ahead, which cannot tell where the block ends, makes no form of it, and a
/// write since in the block after is spliced into none. A scan over the edge
/// answers the damage and never that write in the place of the keys before
/// it.
#[test]
fn a_block_whose_end_does_not_read_is_no_form_of_the_builder_aheads() {
    use std::os::unix::fs::FileExt;
    for (over, damaged) in [(1, false), (1, true), (40, false), (40, true)] {
        let d = scratch("edge");
        let mut model = Model::new();
        let (mut db, lo) = blocks_of_a_partition(&d, &mut model, true);
        for k in lo..lo + over {
            db.put(&key(k), b"later");
            model.insert(key(k), vec![b"later".to_vec()]);
        }
        db.commit().unwrap();
        let edge = lo + CACHE_BLOCK as u32;
        if damaged {
            let path = d.join(&live(&db)[0]);
            let (bytes, k) = (std::fs::read(&path).unwrap(), key(edge));
            let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            // The length of the key, three bytes before it.
            for at in (0..bytes.len() - k.len()).filter(|&at| bytes[at..].starts_with(&k)) {
                f.write_all_at(&[0xff], at as u64 - 3).unwrap();
            }
        }
        {
            let _op = db.op();
            let seg = &db.segs()[0];
            assert!(
                edge as usize + 5 < seg.blob.keys(),
                "premise: one partition"
            );
            assert_eq!(seg.raw().key_at(edge as usize).is_none(), damaged);
            db.start_ahead();
            db.join_ahead();
        }
        db.put(&key(edge + 5), b"since");
        model.insert(key(edge + 5), vec![b"since".to_vec()]);
        db.commit().unwrap();
        let h = db.reader().unwrap();
        for (r, what) in [(&*db, "the writer"), (&h, "a handle")] {
            let what = format!("{what}, {over} written, damaged {damaged}");
            let mut got = Vec::new();
            let answered = r.scan(&key(edge - 4), 8, |k, _| got.push(k.to_vec()));
            let n = if damaged { 4 } else { 8 };
            let want: Vec<_> = (edge - 4..).take(n).map(key).collect();
            assert_eq!(answered.is_err(), damaged, "{what}: {answered:?}");
            assert!(got == want, "{what}: {got:?}");
        }
        let made = db.shared.forms_events[3].load(AtomicOrdering::Relaxed);
        assert_eq!(made, u64::from(!damaged), "installed");
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A block the builder ahead cannot build, a value it copies damaged, and a
/// partition whose bounds it cannot read, over a piece and over unsealed
/// keys: counted, and what comes after is built.
#[test]
fn what_the_builder_ahead_cannot_build_ends_no_other() {
    use std::os::unix::fs::FileExt;
    #[derive(Debug, PartialEq)]
    enum Bad {
        Value,
        PieceBounds,
        UnsealedBounds,
    }
    for bad in [Bad::Value, Bad::PieceBounds, Bad::UnsealedBounds] {
        let d = scratch("ends-no-other");
        let mut model = Model::new();
        let (lo, far) = (2 * CACHE_BLOCK as u32, 1_990);
        let o = Options {
            bounds_by_heads: false,
            ..blocks_opts(true)
        };
        let mut db = Db::create(&d, o).unwrap();
        if bad != Bad::Value {
            // A key of another length: a head is no whole key, and a
            // boundary's record is read.
            db.put(b"key-000000-longer", b"v");
        }
        write(&mut db, &mut model, 0..2000, 0);
        db.flush().unwrap();
        db.shared.await_owed_landing();
        let next = lo + CACHE_BLOCK as u32 + 5;
        for k in (lo..lo + 40).chain([next, far]) {
            db.put(&key(k), b"later");
        }
        db.commit().unwrap();
        if bad == Bad::PieceBounds {
            landed(&mut db);
        }
        let part = {
            let _op = db.op();
            let part = |k: u32| db.segs().iter().position(|s| s.may_hold(&key(k)));
            assert_eq!((part(lo), part(next)), (Some(0), Some(0)), "premise");
            assert_ne!(part(far), Some(0), "premise: two partitions");
            let piece = db.segs().iter().any(|s| s.level == 0);
            assert_eq!(piece, bad == Bad::PieceBounds, "premise: a piece");
            assert_eq!(db.mem().is_empty(), piece, "premise: unsealed keys");
            db.segs()[0].name.clone()
        };
        let path = d.join(&part);
        if bad == Bad::Value {
            Flipped::of(&d, &part, &value(lo + CACHE_BLOCK as u32 - 1, 0));
        } else {
            // The length of the key a block begins at, three bytes before
            // it.
            let (bytes, k) = (std::fs::read(&path).unwrap(), key(lo - 1));
            let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            for at in (0..bytes.len() - k.len()).filter(|&at| bytes[at..].starts_with(&k)) {
                f.write_all_at(&[0xff], at as u64 - 3).unwrap();
            }
            let _op = db.op();
            assert_eq!(db.segs()[0].raw().key_at(lo as usize), None, "premise");
        }
        {
            let _op = db.op();
            db.start_ahead();
            db.join_ahead();
        }
        let count = (
            db.shared.forms_events[9].load(AtomicOrdering::Relaxed),
            db.shared.forms_not_made.load(AtomicOrdering::Relaxed),
        );
        let built = 1 + u64::from(bad == Bad::Value);
        assert_eq!(count, (built, 1), "{bad:?}: built, not made");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Two pieces over one partition, their merge held before its landing,
/// and an output taken from its name: what the landing opens is not
/// there.
fn a_landing_that_fails(db: &mut Db, model: &mut Model, start: impl FnOnce(&mut Db, &mut Model)) {
    db.hold_merge_landing(true);
    start(db, model);
    assert!(db.in_flight().1, "premise: a merge");
    crate::bytes::wait_for("the merge at its landing", || db.merge_waits_at_landing());
    let outputs: Vec<String> = strays(db)
        .into_iter()
        .filter(|n| n.starts_with("par-"))
        .collect();
    assert!(outputs.len() >= 2, "premise: outputs: {outputs:?}");
    vault::remove_file(db.dir.join(outputs.last().unwrap())).unwrap();
    db.hold_merge_landing(false);
}

/// A merge that fails for what may pass gives back what it wrote, and is
/// planned again after a while, twice as long at each failure, and not at
/// every scan of a store nothing writes; a flush waits for no such while.
#[test]
fn a_merge_that_failed_is_planned_again_after_a_while_and_by_a_flush_at_once() {
    planned_again_after_a_while("files", true, opts());
}

/// And so for the merge that makes the first partitions.
#[test]
fn a_first_partitioning_that_failed_is_planned_again_after_a_while() {
    planned_again_after_a_while("files", false, opts());
}

/// And in a store kept in one file, whose table gives the room back.
#[test]
fn a_merge_that_failed_in_one_file_is_planned_again_after_a_while() {
    let o = Options {
        one_file: true,
        ..opts()
    };
    planned_again_after_a_while("one", true, o);
}

/// And under a cipher.
#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_merge_that_failed_under_a_cipher_is_planned_again_after_a_while() {
    let o = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(12)),
        ..opts()
    };
    planned_again_after_a_while("cipher", true, o);
}

fn planned_again_after_a_while(name: &str, partitioned: bool, o: Options) {
    let d = scratch(&format!("passing-{name}-{partitioned}"));
    let mut model = Model::new();
    let mut db = Db::create(&d, o).unwrap();
    if partitioned {
        write(&mut db, &mut model, 0..1000, 0);
        db.flush().unwrap();
    }
    let parts = db.levels().0;
    let step = if partitioned { 10 } else { 1 };
    a_landing_that_fails(&mut db, &mut model, |db, model| {
        for round in 1..3 {
            write(db, model, (0..1000).step_by(step), round);
            landed(db);
        }
    });
    let e = db.settle().expect_err("the landing's failure answered");
    assert_ne!(e.kind(), crate::ErrorKind::Kept, "{e}");
    assert_eq!(strays(&db), Vec::<String>::new(), "after {e}");
    assert_eq!(db.levels(), (parts, 2 * parts.max(1)));
    {
        let _op = db.op();
        let left = |s: &std::sync::Arc<Seg>| s.left.load(AtomicOrdering::Relaxed);
        assert!(!db.segs().iter().any(left), "none is replaced");
    }
    let scan_and_plan = |db: &mut Db| {
        let mut n = 0;
        db.scan(b"", 10, |_, _| n += 1).unwrap();
        assert!(n > 0);
        db.with_maint(|m| {
            m.idle_plan();
            Ok(())
        })
        .unwrap();
    };
    let spans = |db: &mut Db| {
        db.with_maint(|m| Ok(m.failing.iter().map(|f| f.span).collect::<Vec<_>>()))
            .unwrap()
    };
    assert_eq!(spans(&mut db), [MERGE_RETRY_FIRST]);
    // What the clock would pass, held off: the plans meet it at once.
    let wait = |db: &mut Db, on: bool| {
        db.with_maint(|m| {
            for f in &mut m.failing {
                let now = std::time::Instant::now();
                f.until = if on { now + MERGE_RETRY_MOST } else { now };
            }
            Ok(())
        })
        .unwrap()
    };
    wait(&mut db, true);
    let ids = next_id(&db);
    for _ in 0..20 {
        scan_and_plan(&mut db);
        assert!(!db.in_flight().1, "planned again at a scan");
    }
    assert_eq!(next_id(&db), ids);
    // Its while passed, the next plan makes it, and it fails again.
    a_landing_that_fails(&mut db, &mut model, |db, _| {
        wait(db, false);
        scan_and_plan(db);
    });
    let e = db.settle().expect_err("the second failure");
    assert_eq!(strays(&db), Vec::<String>::new(), "after {e}");
    assert_eq!(spans(&mut db), [MERGE_RETRY_FIRST * 2], "one, and doubled");
    wait(&mut db, true);
    db.commit().unwrap();
    db.flush().expect("a flush is asked for the merge");
    assert_eq!(db.levels().1, 0);
    assert_eq!(strays(&db), Vec::<String>::new());
    assert!(
        db.with_maint(|m| Ok(m.failing_inputs().is_empty() && m.failing.is_empty()))
            .unwrap(),
        "a failed merge whose inputs are gone is dropped"
    );
    holds(&db, &model, "merged");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// An output of a merge that failed, which the system would not let the store
/// remove, under an id above every id of the segments that hold its keys: it
/// goes once the system lets it, and until then no range that holds no key is
/// given to a neighbour, so that the slot names a later id than the file's.
/// Given away, the next open took the file for the output of a merge whose
/// slot is lost, and refused the store.
#[test]
#[cfg(target_os = "linux")]
fn a_failed_merges_output_that_stands_refuses_no_open() {
    let d = scratch("stands");
    // No unlink is tried again in this life.
    SECOND.set(Some(std::time::Duration::from_secs(3600)));
    let mut model = Model::new();
    let mut db = Db::create(&d, opts()).unwrap();
    write(&mut db, &mut model, 0..1000, 0);
    db.flush().unwrap();
    db.settle().unwrap();
    // From a partition's low fence on, so that those below keep their ids.
    let from = {
        let _op = db.op();
        let parts: Vec<_> = db.segs().iter().filter(|s| s.level > 0).collect();
        let lo = &parts[parts.len() / 2].lo;
        (0..1000).find(|&k| key(k) >= *lo).unwrap()
    };
    db.hold_merge_landing(true);
    for round in 1..3 {
        write(&mut db, &mut model, (from..1000).step_by(10), round);
        landed(&mut db);
    }
    assert!(db.in_flight().1, "premise: a merge");
    crate::bytes::wait_for("the merge at its landing", || db.merge_waits_at_landing());
    let mut outputs: Vec<String> = strays(&db)
        .into_iter()
        .filter(|n| n.starts_with("par-"))
        .collect();
    outputs.sort_unstable();
    assert!(outputs.len() > 2, "premise: outputs: {outputs:?}");
    let last = outputs.pop().unwrap();
    vault::remove_file(d.join(&outputs[0])).unwrap();
    let word: &'static str = String::leak(last.clone());
    vault::tests::UNLINK_FAILS
        .lock()
        .unwrap()
        .push((d.clone(), word, 1));
    db.hold_merge_landing(false);
    db.settle().expect_err("the landing's failure answered");
    assert_eq!(strays(&db), [&*last], "premise: the one refused");
    assert_eq!(db.stats().unlinks_owed, 1, "kept, to be tried again");
    db.flush().unwrap();
    for k in from..1000 {
        db.delete(&key(k));
        model.remove(&key(k));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(strays(&db), [last], "premise: it stands");
    let empty = |db: &Db| {
        let _op = db.op();
        db.segs().iter().filter(|s| s.blob.keys() == 0).count()
    };
    let (emptied, given) = (empty(&db), db.ranges_given());
    db.close().unwrap();
    let mut db = Db::open(&d, opts()).unwrap();
    assert!(emptied > 0 && given == 0, "given away over the file");
    assert_eq!(strays(&db), Vec::<String>::new());
    holds(&db, &model, "opened");
    let mut n = 0;
    db.scan(b"", usize::MAX, |_, _| n += 1).unwrap();
    assert_eq!(n, model.values().map(Vec::len).sum::<usize>());
    write(&mut db, &mut model, 0..1, 3);
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.ranges_given() > 0, "given once the file is gone");
    assert_eq!(empty(&db), 0);
    db.close().unwrap();
    let db = Db::open(&d, opts()).unwrap();
    holds(&db, &model, "and again");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store dropped with a merge in flight that fails gives back what the
/// merge wrote.
#[test]
fn a_merge_that_fails_as_the_store_closes_leaves_nothing() {
    let d = scratch("close");
    let mut model = Model::new();
    let mut db = Db::create(&d, opts()).unwrap();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    let last = live(&db).pop().unwrap();
    db.hold_merge_start(true);
    for round in 1..3 {
        write(&mut db, &mut model, (0..2000).step_by(10), round);
        landed(&mut db);
    }
    assert!(db.in_flight().1, "premise: a merge");
    let names = live(&db);
    let ids = next_id(&db);
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(d.join(&last))
            .unwrap();
        let at = f.metadata().unwrap().len() / 4 * 3;
        let mut b = [0u8];
        f.read_exact_at(&mut b, at).unwrap();
        f.write_all_at(&[b[0] ^ 1], at).unwrap();
    }
    let shared = db.shared.clone();
    drop(db);
    assert!(
        shared.next_seg.load(AtomicOrdering::Acquire) >= ids + 2,
        "premise: the merge finished outputs"
    );
    let left: Vec<String> = std::fs::read_dir(&d)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with("compact-") || (n.ends_with(".sup") && !names.contains(n)))
        .collect();
    assert_eq!(left, Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&d);
}

/// A piece cut before a merge split its range is over every part of it: a
/// refused input in one part keeps the merge from the others the piece is
/// over, whose values the piece is newer than, and from no range beside.
#[test]
fn a_wide_piece_over_a_refused_input_keeps_its_ranges_and_no_other() {
    let d = scratch("wide");
    let mut model = Model::new();
    let mut db = Db::create(&d, opts()).unwrap();
    write(&mut db, &mut model, (0..20_000).step_by(20), 0);
    db.flush().unwrap();
    let parts = db.levels().0;
    assert!(parts >= 3, "premise: {parts} partitions");
    // Keys of the first range alone, enough that its merge splits it, and
    // a piece over it that lands while the merge runs.
    db.hold_merge_start(true);
    let hi = pieces_a_range(&db)[0].0 .1.clone().unwrap();
    let first: Vec<u32> = (0..20_000).filter(|k| key(*k) < hi).collect();
    for round in 1..3 {
        write(
            &mut db,
            &mut model,
            first.iter().copied().skip(1).step_by(2),
            round,
        );
        landed(&mut db);
    }
    assert!(db.in_flight().1, "premise: the first range's merge");
    write(&mut db, &mut model, first.iter().copied().step_by(50), 3);
    landed(&mut db);
    db.hold_merge_start(false);
    db.settle().unwrap();
    let ranges = pieces_a_range(&db);
    let split = ranges.iter().filter(|(_, n)| *n == 1).count();
    assert!(
        split >= 2 && db.levels().1 == 1 && ranges.len() == parts - 1 + split,
        "premise: one piece over the {split} parts of the first range: {ranges:?}"
    );
    {
        let _op = db.op();
        segment_walks::found_right(db.state());
    }
    // The first part refused, as a damaged input is.
    let refused = live(&db)[0].clone();
    db.with_maint(|m| {
        m.refused.push((refused.clone(), "a test's refusal".into()));
        Ok(())
    })
    .unwrap();
    let beside: Vec<u32> = (0..20_000).step_by(100).filter(|k| key(*k) >= hi).collect();
    for round in 4..8 {
        write(&mut db, &mut model, beside.iter().copied(), round);
        landed(&mut db);
        let _ = db.settle();
        let _ = db.commit();
    }
    let over: Vec<usize> = pieces_a_range(&db).iter().map(|(_, n)| *n).collect();
    assert!(over[..split].iter().all(|n| *n == 1), "{over:?}");
    assert!(
        over[split..].iter().all(|n| *n < opts().l0_trigger),
        "the ranges beside merged: {over:?}"
    );
    let e = db.flush().expect_err("the refusal answered").to_string();
    assert!(e.contains("a test's refusal"), "{e}");
    let over: Vec<usize> = pieces_a_range(&db).iter().map(|(_, n)| *n).collect();
    assert!(
        over[..split].iter().all(|n| *n == 1) && over[split..].iter().all(|n| *n == 0),
        "the flush drained the ranges beside: {over:?}"
    );
    holds(&db, &model, "live");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A form file whose build at a merge's finish ends once its output is
/// retired, or its merge has failed, is removed as the segment work takes
/// the build in, since the output's removal found no file yet; one of a
/// live segment stays, and one of an output its merge has not handed over.
#[test]
fn a_form_file_built_for_an_output_that_is_gone_is_removed() {
    let d = scratch("forms");
    let mut db = Db::create(&d, opts()).unwrap();
    // Values in the records, which a form file is made of.
    let write = |db: &mut Db, keys: &mut dyn Iterator<Item = u32>, round: u8| {
        for k in keys {
            db.append(&key(k), &[round; 100]);
        }
        db.commit().unwrap();
    };
    write(&mut db, &mut (0..6000), 0);
    db.flush().unwrap();
    let retired = live(&db)[0].clone();
    let mut plan = zfile::BuildPlan::new(0, false);
    plan.coding = zpages::ZCODING_BLOCK;
    plan.hold = Some(db.shared.zbuild_hold.clone());
    let finish = ZFinish {
        dir: db.dir.clone(),
        plan,
        shared: db.shared.clone(),
        slots: 4,
        trace: false,
        epoch: std::time::Instant::now(),
    };
    let form = |name: &str| zfile::zpg_name_for(name).unwrap();
    let forms = |db: &Db| -> Vec<String> {
        let mut names = vault::names(&db.dir).unwrap();
        names.retain(|n| n.starts_with("zpg-"));
        names.sort();
        names
    };
    let built = |db: &Db| {
        crate::bytes::wait_for("the finish builds end", || {
            db.shared.z_finish_live.load(AtomicOrdering::Acquire) == 0
        })
    };
    let take_in = |db: &mut Db| {
        db.with_maint(|m| {
            m.z_take_finish_codings();
            Ok(())
        })
        .unwrap()
    };
    // A live segment's stays.
    finish.build(&retired);
    built(&db);
    take_in(&mut db);
    assert_eq!(forms(&db), [form(&retired)]);
    vault::remove_file(db.dir.join(form(&retired))).unwrap();
    // The build of the same output held at its rename, its file not named
    // yet, while a merge retires the output.
    db.shared
        .zbuild_hold
        .fetch_or(ZHOLD_RENAME, AtomicOrdering::AcqRel);
    finish.build(&retired);
    db.hold_merge_landing(true);
    for round in 1..3 {
        write(&mut db, &mut (0..6000).step_by(10), round);
        landed(&mut db);
    }
    crate::bytes::wait_for("the merge at its landing", || db.merge_waits_at_landing());
    let names = live(&db);
    let output = strays(&db)
        .into_iter()
        .find(|n| n.starts_with("par-") && !names.contains(n))
        .expect("premise: an output");
    // An output a merge has yet to hand over keeps its file: the build
    // of it ends ahead of the landing, held here at its hold.
    db.shared
        .z_finish_coded
        .lock()
        .unwrap()
        .push((form(&output), Some(false), None));
    vault::create(db.dir.join(form(&output))).unwrap();
    take_in(&mut db);
    assert_eq!(forms(&db).len(), 2, "{:?}", forms(&db));
    vault::remove_file(db.dir.join(form(&output))).unwrap();
    db.hold_merge_landing(false);
    // Not a settle, which waits for the build.
    db.with_maint(|m| m.join_compact()).unwrap();
    assert!(!live(&db).contains(&retired), "premise: retired");
    assert!(live(&db).contains(&output), "premise: landed");
    db.shared
        .zbuild_hold
        .fetch_and(!ZHOLD_RENAME, AtomicOrdering::AcqRel);
    built(&db);
    assert_eq!(forms(&db), [form(&retired)], "premise: named after");
    take_in(&mut db);
    assert_eq!(forms(&db), Vec::<String>::new());
    drop(finish);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The record of the form files' codings, cut once it outgrows the live
/// partitions, keeps what it holds of an output its merge has not handed
/// over: the file is that partition's as the merge lands, and with no
/// coding on record it would be attached whatever the pick. A name nothing
/// has goes.
#[test]
fn a_form_file_of_a_merge_in_flight_stays_on_record() {
    let d = scratch("on-record");
    let mut db = Db::create(&d, opts()).unwrap();
    let mut model = Model::new();
    write(&mut db, &mut model, 0..3000, 0);
    db.flush().unwrap();
    db.hold_merge_landing(true);
    for round in 1..3 {
        write(&mut db, &mut model, (0..3000).step_by(10), round);
        landed(&mut db);
    }
    crate::bytes::wait_for("the merge at its landing", || db.merge_waits_at_landing());
    let names = live(&db);
    let output = strays(&db)
        .into_iter()
        .find(|n| n.starts_with("par-") && !names.contains(n))
        .expect("premise: an output");
    let form = zfile::zpg_name_for(&output).unwrap();
    // The build at the output's finish: its file, its coding, its word on
    // the stride form and its seal.
    vault::create(db.dir.join(&form)).unwrap();
    let sh = db.shared.clone();
    sh.z_finish_coded
        .lock()
        .unwrap()
        .push((form.clone(), Some(true), Some(3)));
    sh.z_left_seals.lock().unwrap().insert(form.clone(), 7);
    let dead = |i: usize| format!("dead-{i}");
    let n = 4 * live(&db).len().max(8) + 1;
    db.with_maint(|m| {
        for i in 0..n {
            m.z_ahead_coding.insert(dead(i), false);
            m.z_finish_stride.insert(dead(i), 1);
            sh.z_left_seals.lock().unwrap().insert(dead(i), 1);
        }
        m.z_take_finish_codings();
        assert_eq!(m.z_ahead_coding.get(&form), Some(&true));
        assert_eq!(m.z_finish_stride.get(&form), Some(&3));
        let seals = sh.z_left_seals.lock().unwrap();
        assert_eq!(seals.get(&form), Some(&7));
        let kept = (m.z_ahead_coding.len(), m.z_finish_stride.len(), seals.len());
        assert_eq!(kept, (1, 1, 1), "the dead names cut");
        Ok(())
    })
    .unwrap();
    db.hold_merge_landing(false);
    db.with_maint(|m| m.join_compact()).unwrap();
    assert!(live(&db).contains(&output), "premise: landed");
    db.with_maint(|m| {
        assert_eq!(m.z_ahead_coding.get(&form), Some(&true));
        Ok(())
    })
    .unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A job the segment work finds on its way to a sleep (`second_look_due`)
/// is owed no plan once it is handled, as one its turn takes is not: a
/// flush whose merge failed left the plan it was joined for owed, no turn
/// after it made one, and the writer's next freeze waited for that plan
/// with the pieces standing over their share of the room.
#[test]
fn a_job_found_on_the_way_to_a_sleep_leaves_no_plan_owed() {
    let d = scratch("late-job");
    SECOND.set(Some(std::time::Duration::from_millis(20)));
    let mut db = Db::create(
        &d,
        Options {
            memory_budget: Some(1 << 30),
            ..opts()
        },
    )
    .unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let sh = db.shared.clone();
    let owed = || {
        let room = sh.table_pool.2.as_ref().expect("premise: a room");
        &room.plan_owed
    };
    let late = sh.idle.late_jobs.load(AtomicOrdering::Relaxed);
    let (tx, rx) = std::sync::mpsc::channel();
    let (reply, answer) = std::sync::mpsc::channel();
    tx.send(MaintJob::Ask(MaintAsk::Settle, reply)).unwrap();
    owed().store(true, AtomicOrdering::Release);
    db.with_maint(|m| {
        // The second look in a row that finds the store at rest reads the
        // jobs again.
        for _ in 0..4 {
            m.second_look_due(std::time::Instant::now(), &rx);
        }
        Ok(())
    })
    .unwrap();
    assert!(
        sh.idle.late_jobs.load(AtomicOrdering::Relaxed) > late,
        "premise: found on the way to a sleep"
    );
    answer.try_recv().expect("answered").unwrap();
    assert!(!owed().load(AtomicOrdering::Acquire));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A range due by its deletes over a damaged partition ends no settle's
/// rounds: the settle that meets the damage answers it, and the ranges
/// beside it are merged by the next, which ends.
#[test]
fn a_damaged_partition_due_by_its_deletes_ends_a_settle() {
    let d = scratch("dead-damaged");
    let mut model = Model::new();
    let o = Options {
        join_partitions: false,
        l0_trigger: 64,
        partition_bytes: Some(1 << 20),
        ..opts()
    };
    let mut db = Db::create(&d, o.clone()).unwrap();
    for r in 0..6 {
        write(&mut db, &mut model, r * 100..r * 100 + 10, 0);
        db.flush().unwrap();
    }
    assert_eq!(db.levels(), (6, 0), "premise");
    let cold = live(&db)[2].clone();
    drop(db);
    damage(&d, &cold);
    let mut db = Db::open(&d, o).unwrap();
    // Half of each range's keys, so that a merge reads the rest.
    for k in (0..600).filter(|k| k % 100 < 5) {
        db.delete(&key(k));
    }
    db.commit().unwrap();
    db.seal().unwrap();
    // More than one, where the first merge takes the ranges together.
    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || {
        let said: Vec<String> = (0..4)
            .filter_map(|_| db.settle().err().map(|e| e.to_string()))
            .collect();
        tx.send(()).unwrap();
        (db, said)
    });
    rx.recv_timeout(std::time::Duration::from_secs(30))
        .expect("a settle that ends");
    let (db, said) = t.join().unwrap();
    assert!(said.iter().any(|e| e.contains(&cold)), "{said:?}");
    let names = live(&db);
    assert!(names.contains(&cold));
    let (parts, pieces) = db.levels();
    assert_eq!((parts, pieces), (6, 1), "the damaged one's piece alone");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A merge of what deletes made due that failed for what may pass is tried
/// again by the settle after it, whatever while the plans still hold it off:
/// a settle's `Ok` leaves no range due.
#[test]
fn a_settle_waits_for_no_while_a_failed_merge_is_held_off() {
    let d = scratch("dead-passing");
    let mut model = Model::new();
    let o = Options {
        join_partitions: false,
        l0_trigger: 64,
        partition_bytes: Some(1 << 20),
        ..opts()
    };
    let mut db = Db::create(&d, o).unwrap();
    for r in 0..6 {
        write(&mut db, &mut model, r * 100..r * 100 + 10, 0);
        db.flush().unwrap();
    }
    a_landing_that_fails(&mut db, &mut model, |db, _| {
        for k in (0..600).filter(|k| k % 100 < 5) {
            db.delete(&key(k));
        }
        db.commit().unwrap();
        db.seal().unwrap();
        landed(db);
    });
    let e = db.settle().expect_err("the failure answered");
    assert_ne!(e.kind(), crate::ErrorKind::Kept, "{e}");
    let held_off = db
        .with_maint(|m| {
            for f in &mut m.failing {
                f.until = std::time::Instant::now() + MERGE_RETRY_MOST;
            }
            Ok((m.failing.len(), m.range_behind(usize::MAX)))
        })
        .unwrap();
    assert!(held_off.0 > 0 && held_off.1, "premise: {held_off:?}");
    db.settle().unwrap();
    assert_eq!(db.levels(), (6, 0), "nothing due is left behind an Ok");
    let mut n = 0;
    db.scan(b"", 1000, |_, _| n += 1).unwrap();
    assert_eq!(n, 30);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The merges an open begins of what deletes made due were asked for by
/// nobody: one that meets damage refuses no commit elsewhere, and the
/// ranges beside it are merged. Every settle answers it, since the range is
/// due; where the deletes make nothing due the damage is no settle's.
#[test]
fn a_merge_an_open_began_over_damage_answers_the_settle_and_no_commit() {
    SECOND.set(Some(std::time::Duration::from_millis(20)));
    // The ranges in one merge, and each in one of its own, the damaged
    // one's chained from the first's landing.
    for (share, due, cap) in [
        (5, true, MERGE_BYTES_CAP),
        (5, true, 1),
        (1, false, MERGE_BYTES_CAP),
    ] {
        let d = scratch(&format!("dead-open-{share}-{cap}"));
        let mut model = Model::new();
        let o = Options {
            join_partitions: false,
            l0_trigger: 64,
            partition_bytes: Some(1 << 20),
            publish_in_background: true,
            merge_bytes_cap: cap,
            ..opts()
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        for r in 0..6 {
            write(&mut db, &mut model, r * 100..r * 100 + 10, 0);
            db.flush().unwrap();
        }
        assert_eq!(db.levels(), (6, 0), "premise");
        let cold = live(&db)[2].clone();
        drop(db);
        // The deletes sealed with no merge planned over them.
        let off = Options {
            compact: false,
            ..o.clone()
        };
        let mut db = Db::open(&d, off).unwrap();
        for k in (0..600).filter(|k| k % 100 < share) {
            db.delete(&key(k));
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        let pieces = db.levels().1;
        assert!(pieces > 0, "premise");
        drop(db);
        damage(&d, &cold);
        let mut db = Db::open(&d, o).unwrap();
        if due {
            crate::bytes::wait_for("the open's merges", || db.levels().1 == 1);
            let shared = db.shared.clone();
            crate::bytes::wait_for("the damage met", || shared.store_checks.damage().is_some());
        }
        for k in 0..20 {
            db.append(&key(550 + k), b"elsewhere");
            db.commit().unwrap_or_else(|e| panic!("commit {k}: {e}"));
            // Taken between two turns of the segment work: what the turn
            // before it met is posted by now.
            drop(db.pause_segment_work().expect("a thread of its own"));
        }
        for round in 0..3 {
            let said = db.settle();
            match due {
                true => {
                    let e = said.expect_err("the range is due").to_string();
                    assert!(e.contains(&cold), "round {round}: {e}");
                }
                false => said.unwrap_or_else(|e| panic!("round {round}: {e}")),
            }
        }
        assert_eq!(db.levels(), (6, if due { 1 } else { pieces }));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Six partitions of ten keys, half of each deleted by a piece over it, and
/// no merge begun: the landing's was refused its thread.
fn due_and_unmerged(name: &str, cap: u64) -> (PathBuf, Db) {
    let d = scratch(name);
    let mut model = Model::new();
    let o = Options {
        join_partitions: false,
        l0_trigger: 64,
        partition_bytes: Some(1 << 20),
        merge_bytes_cap: cap,
        ..opts()
    };
    let mut db = Db::create(&d, o).unwrap();
    for r in 0..6 {
        write(&mut db, &mut model, r * 100..r * 100 + 10, 0);
        db.flush().unwrap();
    }
    refuse_a_merge(&db);
    for k in (0..600).filter(|k| k % 100 < 5) {
        db.delete(&key(k));
    }
    db.commit().unwrap();
    landed(&mut db);
    assert_eq!(db.levels(), (6, 6), "premise: due, and no merge begun");
    (d, db)
}

/// The next merge refused its thread.
fn refuse_a_merge(db: &Db) {
    db.shared
        .refuse_threads
        .fetch_or(REFUSE_MERGE, AtomicOrdering::AcqRel);
}

/// The open's look at what is due, by hand in a store of no thread of its
/// own, and as of a store that has landed no seal.
fn look_as_an_open(db: &mut Db) {
    db.with_maint(|m| {
        m.seal_landed = false;
        m.plan_at_open();
        Ok(())
    })
    .unwrap();
}

/// And a merge the open could not begin, an input of it gone from its name,
/// refuses no commit either: the settle answers it.
#[test]
fn a_merge_an_open_could_not_begin_refuses_no_commit() {
    let (d, mut db) = due_and_unmerged("dead-unbegun", MERGE_BYTES_CAP);
    vault::remove_file(db.dir.join(&live(&db)[0])).unwrap();
    look_as_an_open(&mut db);
    assert!(!db.in_flight().1, "premise: none begun");
    db.append(b"elsewhere", b"1");
    db.commit().unwrap();
    db.settle().expect_err("the range is due");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// `Db::hold_merge_start`, by the segment work itself: a plan looks again
/// where a second merge may run (`Maint::plan_merges`), and lands one it has
/// begun that ended meanwhile, so a test that counts what a plan began holds
/// it until it has.
fn hold_starts(m: &Maint, on: bool) {
    Db::set_hold(&m.shared.merge_hold, MERGE_HOLD_START, on);
}

/// Merges that land in one turn chain merges nobody asked for only where
/// nobody asked for any of them, whichever was joined last, and no seal has
/// landed since the open, in that turn or before it.
#[test]
fn a_merge_chained_from_a_seals_beside_an_opens_is_asked_for() {
    for (unasked, sealed) in [
        ([true, true], false),
        ([true, true], true),
        ([true, false], false),
        ([false, true], false),
        ([false, false], false),
    ] {
        let (d, mut db) = due_and_unmerged(&format!("dead-two-{unasked:?}-{sealed}"), 1);
        let chained = db
            .with_maint(|m| {
                // The fixture's seal landed in this life: said and unsaid.
                assert!(m.seal_landed, "a seal's landing is noted");
                m.seal_landed = sealed;
                let ranges = m.merge_due(usize::MAX, false).unwrap();
                // The second start lands a first that has ended, and gives
                // its plan up: neither runs until both are begun.
                hold_starts(m, true);
                for (f, by_open) in ranges.into_iter().zip(unasked) {
                    m.unasked = by_open;
                    m.start_compact(Some(vec![f]), false)?;
                }
                m.unasked = false;
                assert_eq!(m.compacting.len(), 2, "premise: two in flight");
                hold_starts(m, false);
                crate::bytes::wait_for("both to finish", || {
                    m.compacting.iter().all(|c| c.handle.is_finished())
                });
                hold_starts(m, true);
                m.collect();
                let chained = m.compacting.iter().map(|c| c.unasked).collect::<Vec<_>>();
                hold_starts(m, false);
                Ok(chained)
            })
            .unwrap();
        assert!(!chained.is_empty(), "premise: a merge chained");
        let nobodys = unasked == [true, true] && !sealed;
        assert!(
            chained.iter().all(|&c| c == nobodys),
            "{unasked:?}, {sealed}"
        );
        db.settle().unwrap();
        assert_eq!(db.levels(), (6, 0));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A join of small partitions says nothing of who asked for the merges: one
/// that lands between an open's merges leaves what it chains nobody's.
#[test]
fn a_join_between_an_opens_merges_asks_for_none() {
    let (d, mut db) = due_and_unmerged("dead-join-between", 1);
    let chained = db
        .with_maint(|m| {
            m.seal_landed = false;
            let ranges = m.merge_due(usize::MAX, false).unwrap();
            m.start_compact(Some(ranges[..2].to_vec()), true)?;
            assert!(m.compacting.iter().all(|c| c.join), "premise");
            assert_eq!(m.compacting.len(), 1, "premise: a join in flight");
            crate::bytes::wait_for("it to finish", || m.compacting[0].handle.is_finished());
            hold_starts(m, true);
            m.collect();
            let chained = m.compacting.iter().map(|c| c.unasked).collect::<Vec<_>>();
            hold_starts(m, false);
            Ok(chained)
        })
        .unwrap();
    assert!(!chained.is_empty(), "premise: a merge chained");
    assert!(chained.iter().all(|&c| c), "{chained:?}");
    db.settle().unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store of no partition whose deletes a landing could not merge is due by
/// them, and a settle merges it.
#[test]
fn a_settle_merges_the_deletes_of_a_store_of_no_partition() {
    let d = scratch("dead-whole");
    let mut model = Model::new();
    let o = Options {
        l0_trigger: 64,
        ..opts()
    };
    let mut db = Db::create(&d, o).unwrap();
    write(&mut db, &mut model, 0..100, 0);
    db.seal().unwrap();
    landed(&mut db);
    refuse_a_merge(&db);
    (0..100).for_each(|k| db.delete(&key(k)));
    db.commit().unwrap();
    db.seal().unwrap();
    landed(&mut db);
    assert_eq!(db.levels(), (0, 2), "premise: no merge, no partition");
    db.settle().unwrap();
    assert_eq!(db.levels().1, 0, "a piece left due");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The segment work does not sleep over the merges its store was opened
/// with, which nothing would wake it for.
#[test]
fn a_store_that_owes_its_opens_merges_is_not_idle() {
    let (d, mut db) = due_and_unmerged("dead-owed-open", MERGE_BYTES_CAP);
    let mut idle = |owed: bool, stopped: bool| {
        db.with_maint(|m| {
            m.open_plan = owed.then(|| std::time::Instant::now() + MERGE_RETRY_MOST);
            let was = std::mem::replace(&mut m.seals_stopped, stopped);
            let idle = m.idle_now();
            m.seals_stopped = was;
            Ok(idle)
        })
        .unwrap()
    };
    assert!(idle(false, false), "premise: nothing else is owed");
    assert!(!idle(true, false));
    assert!(idle(true, true), "a stopped store begins none");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A look of the segment work at itself (`Maint::second_look`) made at `now`
/// behind what its turn does first, and whether it slept: a sleep ends at
/// once.
fn look_slept(m: &mut Maint, now: std::time::Instant) -> bool {
    let slept = |m: &Maint| {
        let idle = &m.shared.idle;
        idle.sleeps.load(AtomicOrdering::Relaxed) + idle.clock_sleeps.load(AtomicOrdering::Relaxed)
    };
    let (_tx, rx) = std::sync::mpsc::channel();
    let before = slept(m);
    m.idle_plan();
    m.sweep_spares();
    m.run_spare_look();
    std::thread::current().unpark();
    m.second_look_due(now, &rx);
    slept(m) > before
}

/// An open owes merges only where it finds a range due by its deletes: a
/// store made, or opened with nothing due, sleeps at the second look that
/// finds it at rest, ahead of the second an open's merges wait for.
#[test]
fn an_open_that_finds_nothing_due_sleeps_at_its_second_look() {
    let d = scratch("dead-none-owed");
    let opened = |db: &mut Db, what: &str| {
        db.with_maint(|m| {
            m.quiet_looks = 0;
            m.opened();
            assert!(m.open_plan.is_none(), "{what}");
            let now = std::time::Instant::now();
            assert!(!look_slept(m, now), "{what}: asleep at one look");
            assert!(look_slept(m, now), "{what}: awake past two");
            Ok(())
        })
        .unwrap()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    opened(&mut db, "a store made");
    write(&mut db, &mut Model::new(), 0..100, 0);
    db.flush().unwrap();
    drop(db);
    let mut db = Db::open(&d, opts()).unwrap();
    assert!(db.levels().0 > 0, "premise: a store with segments");
    opened(&mut db, "a store with nothing due");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The merges an open finds due are begun once the store has been open for
/// `OPEN_PLAN_AFTER`: at no look ahead of it, at none of which the segment
/// work sleeps, and at the first look past it.
#[test]
fn an_opens_merges_wait_until_it_has_been_open_for_a_while() {
    let (d, mut db) = due_and_unmerged("dead-owed-found", MERGE_BYTES_CAP);
    db.with_maint(|m| {
        let before = std::time::Instant::now();
        m.opened();
        let at = m.open_plan.expect("a range is due");
        assert!(at >= before + OPEN_PLAN_AFTER);
        assert!(at <= std::time::Instant::now() + OPEN_PLAN_AFTER);
        let short = std::time::Duration::from_nanos(1);
        for _ in 0..3 {
            assert!(!look_slept(m, at - short), "asleep over merges owed");
        }
        assert!(m.compacting.is_empty(), "begun ahead of its time");
        hold_starts(m, true);
        assert!(!look_slept(m, at));
        assert!(!m.compacting.is_empty(), "not begun at its time");
        hold_starts(m, false);
        assert!(m.open_plan.is_none(), "owed past its beginning");
        Ok(())
    })
    .unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels(), (6, 0));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The merges a store was opened with wait while a seal's segments are
/// published and not durable: what they publish would name those.
#[test]
fn an_opens_merges_wait_for_a_seal_between_its_phases() {
    let (d, mut db) = due_and_unmerged("dead-open-between", MERGE_BYTES_CAP);
    let look = |db: &mut Db| {
        db.with_maint(|m| {
            let now = std::time::Instant::now();
            m.open_plan = Some(now);
            hold_starts(m, true);
            m.open_look(now);
            hold_starts(m, false);
            Ok((m.open_plan.is_none(), m.compacting.len()))
        })
        .unwrap()
    };
    db.hold_seal_durable(true);
    db.append(&key(50), b"v");
    db.commit().unwrap();
    db.seal().unwrap();
    crate::bytes::wait_for("the seal between its phases", || {
        db.commit().unwrap();
        db.with_maint(|m| Ok(m.seal_between_phases())).unwrap()
    });
    assert_eq!(look(&mut db), (false, 0), "begun beside the seal");
    // Its durable landing begins none in its place.
    refuse_a_merge(&db);
    db.hold_seal_durable(false);
    landed(&mut db);
    assert!(!db.in_flight().1, "premise: none begun");
    assert_eq!(look(&mut db), (true, 1), "begun past it");
    db.settle().unwrap();
    assert_eq!(db.levels(), (6, 0));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A join of small partitions that failed, and a fold of empty ones, are
/// work nobody asked for: a settle answers neither and makes neither again.
#[test]
fn a_settle_makes_no_failed_join_again() {
    for fold in [false, true] {
        let d = scratch(&format!("dead-join-failed-{fold}"));
        let mut model = Model::new();
        let o = Options {
            join_partitions: false,
            partition_bytes: Some(1 << 20),
            ..opts()
        };
        let mut db = Db::create(&d, o).unwrap();
        for r in 0..4 {
            write(&mut db, &mut model, r * 100..r * 100 + 10, 0);
            db.flush().unwrap();
        }
        if fold {
            (100..110).for_each(|k| db.delete(&key(k)));
            db.commit().unwrap();
            db.flush().unwrap();
        }
        assert_eq!(db.levels(), (4, 0), "premise");
        if fold {
            db.shared
                .refuse_links
                .0
                .store(libc::ENOSPC, AtomicOrdering::Release);
        } else {
            db.hold_merge_landing(true);
        }
        db.with_maint(|m| {
            m.r.opts.join_partitions = true;
            m.join_ranges(true).map(drop)
        })
        .unwrap();
        if fold {
            assert_eq!(db.stats().merge_put_off_for, Some(libc::ENOSPC));
            db.shared.refuse_links.0.store(0, AtomicOrdering::Release);
        } else {
            crate::bytes::wait_for("the join at its landing", || db.merge_waits_at_landing());
            for n in strays(&db).iter().filter(|n| n.starts_with("par-")) {
                vault::remove_file(db.dir.join(n)).unwrap();
            }
            db.hold_merge_landing(false);
        }
        db.settle().unwrap();
        let failed = |db: &mut Db| {
            db.with_maint(|m| Ok(m.failing.iter().map(|f| f.join).collect::<Vec<_>>()))
                .unwrap()
        };
        assert_eq!(failed(&mut db), [true], "premise, fold {fold}: it failed");
        let ids = db.shared.next_seg.load(AtomicOrdering::Acquire);
        db.settle().unwrap();
        assert_eq!(db.shared.next_seg.load(AtomicOrdering::Acquire), ids);
        assert_eq!(db.levels(), (4, 0), "fold {fold}: made again");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// One in flight that fails for what may pass under a flush or a settle is
/// made again by it, and not answered as work it could not do.
#[test]
fn a_merge_an_open_began_that_fails_is_made_again_by_who_waits_for_it() {
    for flush in [true, false] {
        let (d, mut db) = due_and_unmerged(&format!("dead-again-{flush}"), MERGE_BYTES_CAP);
        a_landing_that_fails(&mut db, &mut Model::new(), |db, _| look_as_an_open(db));
        match flush {
            true => db.flush().unwrap(),
            false => db.settle().unwrap(),
        }
        assert_eq!(db.levels(), (6, 0), "flush {flush}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A settle whose merges the system refuses a thread says so each time, and
/// the first after it is refused no more leaves nothing due.
#[test]
fn a_settle_whose_merges_get_no_thread_answers_it() {
    let (d, mut db) = due_and_unmerged("dead-threads", MERGE_BYTES_CAP);
    for _ in 0..3 {
        refuse_a_merge(&db);
        let e = db.settle().expect_err("no thread, and the ranges due");
        assert!(e.to_string().contains("a merge's thread"), "{e}");
    }
    assert_eq!(db.levels(), (6, 6));
    db.settle().unwrap();
    assert_eq!(db.levels(), (6, 0));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Nor is a settle `Ok` over ranges whose merge refused its output, which no
/// plan makes again while its inputs stand (`merges_refused`).
#[test]
fn a_settle_over_a_merge_refused_for_good_answers_it() {
    let (d, mut db) = due_and_unmerged("dead-refused", MERGE_BYTES_CAP);
    let mut inputs = live(&db);
    inputs.sort_unstable();
    db.with_maint(|m| {
        m.merges_refused.push(inputs);
        // What earlier plans left, which is no reason of this settle's.
        assert!(m.merge_unstarted.is_some(), "premise: a refused thread");
        m.refused_due = Some(err("another plan's"));
        Ok(())
    })
    .unwrap();
    for _ in 0..2 {
        let e = db.settle().expect_err("no merge may take what is due");
        assert!(e.to_string().contains("no merge may take"), "{e}");
    }
    assert_eq!(db.levels(), (6, 6));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A partition nobody writes to, damaged, among small ones that a join
/// would take: no flush answers for it, the partitions beside it are
/// joined, and it is refused by its name to the first write over it.
#[test]
fn a_damaged_partition_a_join_meets_fails_no_flush() {
    let d = scratch("join-damaged");
    let mut model = Model::new();
    let apart = Options {
        join_partitions: false,
        partition_bytes: Some(1 << 20),
        ..opts()
    };
    let mut db = Db::create(&d, apart.clone()).unwrap();
    for r in 0..12 {
        write(&mut db, &mut model, r * 100..r * 100 + 10, 0);
        db.flush().unwrap();
    }
    assert_eq!(db.levels(), (12, 0), "premise");
    let cold = live(&db)[5].clone();
    drop(db);
    damage(&d, &cold);
    let o = Options {
        join_partitions: true,
        ..apart
    };
    let mut db = Db::open(&d, o).unwrap();
    for r in 0..30 {
        write(&mut db, &mut model, 1100..1110, r + 1);
        db.flush().unwrap_or_else(|e| panic!("flush {r}: {e}"));
        db.commit().unwrap_or_else(|e| panic!("commit {r}: {e}"));
    }
    let refused = db
        .with_maint(|m| Ok(m.refused.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>()))
        .unwrap();
    assert_eq!(
        refused,
        std::slice::from_ref(&cold),
        "premise: a join met the damage"
    );
    assert!(live(&db).contains(&cold));
    assert!(db.levels().0 <= 4, "{:?}", db.levels());
    assert_eq!(strays(&db), Vec::<String>::new());
    write(&mut db, &mut model, 500..510, 31);
    let e = db.flush().expect_err("a write over it").to_string();
    assert!(e.contains(&cold), "{e}");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A join beside a load leaves the last partition as it stands, whose lower
/// fence the pieces of ascending keys are cut at, and one a flush makes
/// takes it.
#[test]
fn a_join_beside_a_load_leaves_the_last_partition() {
    for emptied in [false, true] {
        let d = scratch(&format!("join-last-{emptied}"));
        let mut model = Model::new();
        let apart = Options {
            join_partitions: false,
            partition_bytes: Some(1 << 20),
            ..opts()
        };
        let mut db = Db::create(&d, apart.clone()).unwrap();
        for r in 0..8 {
            write(&mut db, &mut model, r * 100..r * 100 + 10, 0);
            db.flush().unwrap();
        }
        if emptied {
            for k in 0..800 {
                db.delete(&key(k));
            }
            db.commit().unwrap();
            db.flush().unwrap();
        }
        assert_eq!(db.levels(), (8, 0), "premise");
        drop(db);
        let o = Options {
            join_partitions: true,
            ..apart
        };
        let mut db = Db::open(&d, o).unwrap();
        let last = live(&db).pop().unwrap();
        for (whole, left) in [(false, 2), (true, if emptied { 1 } else { 2 })] {
            db.with_maint(|m| {
                let _op = m.op();
                assert_eq!(m.join_ranges(whole)?, !whole || emptied);
                m.join_compact()
            })
            .unwrap();
            assert_eq!(db.levels(), (left, 0), "emptied {emptied}, whole {whole}");
            assert_eq!(live(&db).contains(&last), left == 2);
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// No join is begun beside a seal in flight, whose segments no manifest may
/// name yet, nor behind one that failed.
#[test]
fn a_join_waits_for_the_seals() {
    let d = scratch("join-seals");
    let mut model = Model::new();
    let apart = Options {
        join_partitions: false,
        partition_bytes: Some(1 << 20),
        ..opts()
    };
    let mut db = Db::create(&d, apart.clone()).unwrap();
    for r in 0..8 {
        write(&mut db, &mut model, r * 100..r * 100 + 10, 0);
        db.flush().unwrap();
    }
    drop(db);
    let o = Options {
        join_partitions: true,
        ..apart
    };
    let mut db = Db::open(&d, o).unwrap();
    let begun = |db: &mut Db, stopped: bool| {
        db.with_maint(|m| {
            let _op = m.op();
            assert_eq!(m.sealing.is_empty(), stopped, "premise");
            m.seals_stopped = stopped;
            let begun = m.join_ranges(true)?;
            m.seals_stopped = false;
            Ok(begun)
        })
        .unwrap()
    };
    assert!(!begun(&mut db, true), "a join behind a failed seal");
    db.hold_seal_durable(true);
    write(&mut db, &mut model, 2000..2010, 0);
    db.seal().unwrap();
    assert!(!begun(&mut db, false), "a join beside a seal");
    assert_eq!(db.levels().0, 8, "premise");
    db.hold_seal_durable(false);
    db.settle().unwrap();
    assert!(db.levels().0 < 8, "premise: they were there to join");
    holds(&db, &model, "joined");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A merge's landing makes the merge that is due and no join ahead of it,
/// whatever makes it due: here a partition an older release left holding a
/// deleted key, which no piece stands over.
#[test]
fn a_join_waits_for_the_merge_that_is_due() {
    let d = scratch("join-due");
    let mut model = Model::new();
    let apart = Options {
        join_partitions: false,
        merge_plan_idle: false,
        partition_on_flush: false,
        l0_trigger: 1,
        partition_bytes: Some(1 << 20),
        ..opts()
    };
    let mut db = Db::create(&d, apart.clone()).unwrap();
    db.write_as_older_release(true);
    for r in 0..8 {
        write(&mut db, &mut model, r * 100..r * 100 + 10, 0);
        // The last, since the next flush would merge it away.
        if r == 7 {
            db.delete(&key(705));
            model.remove(&key(705));
            db.commit().unwrap();
        }
        db.flush().unwrap();
        db.settle().unwrap();
    }
    assert_eq!(db.levels(), (8, 0), "premise");
    drop(db);
    let o = Options {
        join_partitions: true,
        ..apart
    };
    let mut db = Db::open(&d, o).unwrap();
    let bare = |db: &mut Db| {
        db.with_maint(|m| Ok(m.segs().iter().filter(|s| s.bare).count()))
            .unwrap()
    };
    assert_eq!(bare(&mut db), 1, "premise: one bare partition");
    // No settle's to merge, which goes on until no delete makes a range due.
    db.settle().unwrap();
    assert_eq!(bare(&mut db), 1, "a settle leaves it to a landing");
    let begun = |db: &mut Db| {
        db.with_maint(|m| {
            let first = (m.segs()[0].lo.clone(), m.segs()[0].hi.clone());
            m.start_compact(Some(vec![first]), false)?;
            assert!(!m.compacting.is_empty(), "premise: a merge to land");
            crate::bytes::wait_for("the merge's end", || m.merge_finished());
            // No read since the last landing, or this one plans for it.
            m.chain_life = m.scan_life();
            // Landed by the plan's own second look, it would have the join
            // begun behind it at once.
            hold_starts(m, true);
            m.collect();
            let begun = m.compacting.iter().map(|c| c.inputs.len()).sum::<usize>();
            hold_starts(m, false);
            let _op = m.op();
            m.join_compact()?;
            Ok((begun, m.segs().iter().filter(|s| s.bare).count()))
        })
        .unwrap()
    };
    assert_eq!(begun(&mut db), (1, 0), "a join ahead of the due merge");
    let (joined, _) = begun(&mut db);
    assert!(joined >= 4, "premise: they were there to join: {joined}");
    holds(&db, &model, "joined");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A range that holds the trigger's pieces and waits for the next seal's plan
/// (`Reader::range_behind`) holds no join back: a merge's landing joins the
/// small partitions no piece lies over.
#[test]
fn a_range_at_the_trigger_holds_no_join_back() {
    let d = scratch("join-beside-due");
    let mut model = Model::new();
    let apart = Options {
        join_partitions: false,
        merge_plan_idle: false,
        partition_on_flush: false,
        l0_trigger: 1,
        partition_bytes: Some(1 << 20),
        ..opts()
    };
    let mut db = Db::create(&d, apart.clone()).unwrap();
    for r in 0..8 {
        write(&mut db, &mut model, r * 100..r * 100 + 10, 0);
        db.flush().unwrap();
        db.settle().unwrap();
    }
    drop(db);
    // A piece over the seventh, left by a store that merges nothing.
    let mut db = Db::open(
        &d,
        Options {
            compact: false,
            ..apart.clone()
        },
    )
    .unwrap();
    write(&mut db, &mut model, 602..604, 1);
    db.seal().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels(), (8, 1), "premise");
    drop(db);
    let o = Options {
        join_partitions: true,
        ..apart
    };
    let mut db = Db::open(&d, o).unwrap();
    let joined = db
        .with_maint(|m| {
            let first = (m.segs()[0].lo.clone(), m.segs()[0].hi.clone());
            m.start_compact(Some(vec![first]), false)?;
            assert!(!m.compacting.is_empty(), "premise: a merge to land");
            crate::bytes::wait_for("the merge's end", || m.merge_finished());
            assert!(m.range_behind(1) && !m.range_behind(2), "premise");
            // No read since the last landing, or this one plans for it.
            m.chain_life = m.scan_life();
            m.collect();
            let joined = m.compacting.iter().map(|c| c.inputs.len()).sum::<usize>();
            let _op = m.op();
            m.join_compact()?;
            Ok(joined)
        })
        .unwrap();
    assert_eq!(joined, 6, "the partitions below the piece");
    assert_eq!(db.levels(), (3, 1));
    holds(&db, &model, "joined");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A merge that has ended may be landed by a plan and not by the landings'
/// own look: a reader's (`Maint::idle_plan`) or an open's
/// (`Maint::plan_at_open`) lands it before it reads what is due. What it
/// emptied is given away then too, since at rest no landing follows.
#[test]
fn a_plan_that_lands_a_merge_gives_away_what_it_emptied() {
    for open in [false, true] {
        let d = scratch(&format!("plan-lands-{open}"));
        let mut model = Model::new();
        let apart = Options {
            join_partitions: false,
            partition_on_flush: false,
            partition_bytes: Some(1 << 20),
            ..opts()
        };
        let mut db = Db::create(&d, apart.clone()).unwrap();
        for r in 0..4 {
            write(&mut db, &mut model, r * 100..r * 100 + 10, 0);
            db.flush().unwrap();
            db.settle().unwrap();
        }
        assert_eq!(db.levels(), (4, 0), "premise");
        drop(db);
        let o = Options {
            join_partitions: true,
            ..apart
        };
        let mut db = Db::open(&d, o).unwrap();
        for k in 100..110 {
            db.delete(&key(k));
            model.remove(&key(k));
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.with_maint(|m| {
            // The seal's landing begins the merge its deletes make due.
            m.join_seal(false)?;
            assert_eq!((m.compacting.len(), m.l0_len()), (1, 1), "premise");
            crate::bytes::wait_for("the merge's end", || m.merge_finished());
            if open {
                m.plan_at_open();
            } else {
                m.idle_life = m.scan_life().wrapping_sub(1);
                m.idle_plan();
            }
            assert_eq!(m.l0_len(), 0, "premise: the plan landed it");
            let empty = |s: &&std::sync::Arc<Seg>| s.blob.keys() == 0;
            let left = m.segs().iter().filter(empty).count();
            assert_eq!(left, 0, "open {open}: an emptied partition stands");
            let _op = m.op();
            m.join_compact()
        })
        .unwrap();
        holds(&db, &model, "given away");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The partitions that hold no key.
fn empties(db: &mut Db) -> usize {
    db.with_maint(|m| {
        let empty = |s: &&std::sync::Arc<Seg>| s.level > 0 && s.blob.keys() == 0;
        Ok(m.segs().iter().filter(empty).count())
    })
    .unwrap()
}

/// A store of `n` partitions of ten keys, a hundred apart, that joins none
/// until `joins_on`, and whose merges take `cap` bytes.
fn apart(d: &Path, model: &mut Model, n: u32, partition_on_flush: bool, cap: u64) -> Db {
    let o = Options {
        join_partitions: false,
        partition_on_flush,
        partition_bytes: Some(1 << 20),
        l0_trigger: 64,
        merge_bytes_cap: cap,
        merge_parallel: 1,
        ..opts()
    };
    let mut db = Db::create(d, o).unwrap();
    for r in 0..n {
        write(&mut db, model, r * 100..r * 100 + 10, 0);
        db.flush().unwrap();
        db.settle().unwrap();
    }
    assert_eq!(db.levels(), (n as usize, 0), "premise");
    db
}

fn joins_on(db: &mut Db) {
    db.with_maint(|m| {
        m.r.opts.join_partitions = true;
        Ok(())
    })
    .unwrap();
}

/// The keys from `r * 100 + from` of each range `r` deleted, and sealed.
fn thin(db: &mut Db, model: &mut Model, ranges: &[u32], from: u32) {
    for k in ranges.iter().flat_map(|r| r * 100 + from..r * 100 + 10) {
        db.delete(&key(k));
        model.remove(&key(k));
    }
    db.commit().unwrap();
    db.seal().unwrap();
}

/// A failed join keeps its own inputs from a settle's fold and no others,
/// and none once one of them is gone.
#[test]
fn a_failed_join_holds_back_no_fold_but_its_own() {
    // The failed join's inputs, and the ranges emptied after it.
    for (inputs, gone) in [(0..2, [3, 4]), (0..5, [1, 3])] {
        let d = scratch(&format!("fold-beside-{}", inputs.end));
        let mut model = Model::new();
        let mut db = apart(&d, &mut model, 6, true, MERGE_BYTES_CAP);
        joins_on(&mut db);
        db.with_maint(|m| {
            let names = m.segs()[inputs.clone()].iter().map(|s| s.name.clone());
            let names = names.collect();
            m.not_yet_again(names, true);
            for f in &mut m.failing {
                f.until += std::time::Duration::from_secs(3600);
            }
            Ok(())
        })
        .unwrap();
        thin(&mut db, &mut model, &gone, 0);
        db.settle().unwrap();
        assert_eq!(empties(&mut db), 0, "a join of {inputs:?} failed");
        holds(&db, &model, "folded");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A settle that merges a range due by its deletes makes no fold that failed
/// again before its wait is past, and merges the range where the failed fold
/// was of it too.
#[test]
fn a_settle_with_a_range_due_makes_no_failed_fold_again() {
    // Two clear of the failed fold's inputs, of which the seal's landing
    // merges one, and one that is of them, which it leaves.
    for due in [&[5, 6][..], &[2]] {
        let d = scratch(&format!("fold-again-{}", due.len()));
        let mut model = Model::new();
        let mut db = apart(&d, &mut model, 8, true, 1);
        thin(&mut db, &mut model, &[1], 0);
        db.flush().unwrap();
        assert_eq!((db.levels(), empties(&mut db)), ((8, 0), 1), "premise");
        let links = |db: &Db| db.shared.refuse_links.1.load(AtomicOrdering::Acquire);
        db.shared
            .refuse_links
            .0
            .store(libc::ENOSPC, AtomicOrdering::Release);
        joins_on(&mut db);
        db.with_maint(|m| {
            m.fold_emptied()?;
            let joins: Vec<bool> = m.failing.iter().map(|f| f.join).collect();
            assert_eq!(joins, [true], "premise: the fold failed");
            let at = m.segs()[2].name.clone();
            m.failing[0].until += std::time::Duration::from_secs(3600);
            if !m.failing[0].inputs.contains(&at) {
                m.failing[0].inputs.push(at);
            }
            Ok(())
        })
        .unwrap();
        thin(&mut db, &mut model, due, 5);
        let was = links(&db);
        db.settle().unwrap();
        assert_eq!(db.levels().1, 0, "ranges {due:?} merged");
        if due.len() == 2 {
            assert_eq!(links(&db), was, "the fold was made again");
        }
        holds(&db, &model, "settled");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// `db` settled, or flushed, on a thread of its own, its merges let go one at a
/// time, the
/// first in flight already and held at its start (`Db::hold_merge_start`): at
/// the call's wait for each, how many of the segments live before it have
/// gone from the directory, once nothing holds any of those, nor the table a
/// flush has sealed.
fn replaced_by_round(db: &mut Db, flush: bool) -> Vec<usize> {
    // Lifted however the test ends, for the settle's thread to end.
    struct Holds(std::sync::Arc<Shared>);
    impl Drop for Holds {
        fn drop(&mut self) {
            self.0.merge_hold.store(0, AtomicOrdering::Release);
        }
    }
    let sh = db.shared.clone();
    let was: Vec<(PathBuf, std::sync::Weak<Seg>)> = {
        let _op = db.op();
        let of = |s: &std::sync::Arc<Seg>| (db.dir.join(&s.name), std::sync::Arc::downgrade(s));
        db.segs().iter().map(of).collect()
    };
    let live = {
        let _op = db.op();
        std::sync::Arc::downgrade(&db.state().mem)
    };
    let hold = |bit: u8, on: bool| Db::set_hold(&sh.merge_hold, bit, on);
    let joins = || sh.joins_begun.load(AtomicOrdering::Acquire);
    let begun = joins();
    let mut rounds = Vec::new();
    std::thread::scope(|s| {
        let _lifted = Holds(sh.clone());
        let call = s.spawn(|| if flush { db.flush() } else { db.settle() }.unwrap());
        loop {
            crate::bytes::wait_for("the call's next wait for a merge, or its end", || {
                joins() > begun + rounds.len() || call.is_finished()
            });
            if joins() == begun + rounds.len() {
                break;
            }
            crate::bytes::wait_for_with(
                || !flush || live.strong_count() == 0,
                || format!("the table it sealed to go, past {rounds:?}"),
            );
            let gone: Vec<_> = was.iter().filter(|(p, _)| !vault::exists(p)).collect();
            let kept = || gone.iter().filter(|(_, s)| s.strong_count() > 0).count();
            crate::bytes::wait_for_with(
                || kept() == 0,
                || format!("{} of {} to go, past {rounds:?}", kept(), gone.len()),
            );
            rounds.push(gone.len());
            // This merge let by, and the next one held: it stands at its
            // landing while the starts are held again.
            hold(MERGE_HOLD_LANDING, true);
            hold(MERGE_HOLD_START, false);
            crate::bytes::wait_for("the merge at its landing", || {
                sh.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_WAITING != 0
            });
            hold(MERGE_HOLD_START, true);
            hold(MERGE_HOLD_LANDING, false);
        }
        call.join().unwrap();
    });
    rounds
}

/// A settle lets go of what each of its merges replaced before it waits for
/// the next: of the one it found in flight, of those that had failed, of the
/// ranges due by their deletes, and of the joins of what these left small.
/// Kept until it answered, the inputs of them all would have their room
/// beside the outputs.
#[test]
fn a_settle_lets_go_of_what_each_merge_replaced_before_the_next() {
    let d = scratch("settle-rounds");
    let mut model = Model::new();
    let mut db = apart(&d, &mut model, 13, true, 1);
    db.hold_merge_start(true);
    // The first three ranges due by their deletes, and three that are not.
    for k in [8, 9, 108, 109, 208, 209, 305, 405, 505] {
        db.delete(&key(k));
        model.remove(&key(k));
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.with_maint(|m| {
        m.join_seal(false)?;
        assert_eq!((m.compacting.len(), m.l0_len()), (1, 6), "premise");
        for r in [3, 4] {
            let at = (m.segs()[r].lo.clone(), m.segs()[r].hi.clone());
            let of = |s: &&std::sync::Arc<Seg>| s.lo == at.0 && s.hi == at.1;
            let names: Vec<String> = m.segs().iter().filter(of).map(|s| s.name.clone()).collect();
            assert_eq!(names.len(), 2, "premise: a piece over range {r}");
            m.not_yet_again(names, false);
        }
        Ok(())
    })
    .unwrap();
    joins_on(&mut db);
    // The first range, the two that failed, the two others that are due, and
    // the joins of the six above the piece that stays and of the five below.
    assert_eq!(replaced_by_round(&mut db, false), [0, 2, 4, 6, 8, 10, 16]);
    assert_eq!(db.levels(), (4, 1));
    holds(&db, &model, "settled");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// As above where the segment work has a thread, whose answer the writer
/// waits for: neither of the two keeps what a merge replaced.
#[test]
fn a_settle_keeps_nothing_replaced_while_it_waits_for_the_works_thread() {
    let d = scratch("settle-rounds-away");
    let mut model = Model::new();
    let db = apart(&d, &mut model, 6, true, 1);
    let o = Options {
        publish_in_background: true,
        ..db.opts.clone()
    };
    drop(db);
    let mut db = Db::open(&d, o).unwrap();
    db.hold_merge_start(true);
    thin(&mut db, &mut model, &[0, 1, 2, 3, 4, 5], 5);
    crate::bytes::wait_for("a merge in flight", || db.in_flight().1);
    assert_eq!(db.levels(), (6, 6), "premise: a piece a range");
    assert_eq!(replaced_by_round(&mut db, false), [0, 2, 4, 6, 8, 10]);
    assert_eq!(db.levels(), (6, 0));
    holds(&db, &model, "settled");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A flush lets go of the table it sealed before it waits for a merge, and of
/// what each merge replaced before the next, as a settle does: of the one it
/// found in flight and of the one that merges the piece it sealed. Of a flush that
/// starts no merge, its store's `partition_on_flush` off, the settle after it
/// begins the one it left owed once it has let go of the first's.
#[test]
fn a_flush_lets_go_of_what_it_sealed_and_of_what_each_merge_replaced() {
    for (away, owed) in [(false, false), (true, false), (false, true)] {
        let d = scratch(&format!("flush-rounds-{away}-{owed}"));
        let mut model = Model::new();
        let mut db = apart(&d, &mut model, 3, !owed, 1);
        if away {
            let o = Options {
                publish_in_background: true,
                ..db.opts.clone()
            };
            drop(db);
            db = Db::open(&d, o).unwrap();
        }
        db.hold_merge_start(true);
        thin(&mut db, &mut model, &[0], 5);
        if away {
            crate::bytes::wait_for("a merge in flight", || db.in_flight().1);
        } else {
            db.with_maint(|m| m.join_seal(false)).unwrap();
        }
        assert_eq!(db.levels(), (3, 1), "premise: a piece, and its merge begun");
        // A piece over the second range.
        write(&mut db, &mut model, 100..101, 1);
        if owed {
            db.flush().unwrap();
            let left = db
                .shared
                .seal_counts
                .drains_owed
                .load(AtomicOrdering::Relaxed);
            assert_eq!(left, 1, "premise: the flush left its merge owed");
        }
        let rounds = replaced_by_round(&mut db, !owed);
        assert_eq!(rounds, [0, 2], "away: {away}, owed: {owed}");
        holds(&db, &model, "flushed");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A flush that does not partition, and an inline store's commit, land a
/// merge that has ended, and give away what it emptied.
#[test]
fn a_flush_or_a_commit_that_lands_a_merge_gives_away_what_it_emptied() {
    for commit in [false, true] {
        let d = scratch(&format!("flush-lands-{commit}"));
        let mut model = Model::new();
        let mut db = apart(&d, &mut model, 8, false, MERGE_BYTES_CAP);
        joins_on(&mut db);
        db.hold_merge_landing(commit);
        thin(&mut db, &mut model, &[1], 0);
        db.with_maint(|m| {
            // The seal's landing begins the merge its deletes make due.
            m.join_seal(false)?;
            assert_eq!((m.compacting.len(), m.l0_len()), (1, 1), "premise");
            Ok(())
        })
        .unwrap();
        if commit {
            db.flush().unwrap();
            assert_eq!(db.levels().1, 1, "premise: the flush left it in flight");
            db.hold_merge_landing(false);
        }
        db.with_maint(|m| {
            crate::bytes::wait_for("the merge's end", || m.merge_finished());
            Ok(())
        })
        .unwrap();
        if commit {
            write(&mut db, &mut model, 0..1, 1);
        } else {
            db.flush().unwrap();
        }
        assert_eq!(db.levels().1, 0, "premise: it landed");
        assert_eq!(empties(&mut db), 0, "commit {commit}");
        // The join of the small ones left is landed by the next commit.
        db.with_maint(|m| {
            assert_eq!(m.compacting.len(), 1, "premise: a join begun");
            crate::bytes::wait_for("the join's end", || m.merge_finished());
            Ok(())
        })
        .unwrap();
        let parts = db.levels().0;
        write(&mut db, &mut model, 1..2, 1);
        assert!(db.levels().0 < parts, "commit {commit}: the join stands");
        holds(&db, &model, "given away");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Flushed ascending batches past the bound of a small partition are joined
/// once the store holds more partitions than it keeps, and until then by
/// nothing.
#[test]
fn an_ascending_load_of_many_flushes_is_held_to_a_count() {
    for keeps in [0, 4] {
        let d = scratch(&format!("held-count-{keeps}"));
        let mut model = Model::new();
        let o = Options {
            join_partitions: true,
            partition_bytes: Some(64 << 10),
            ..opts()
        };
        let mut db = Db::create(&d, o).unwrap();
        db.shared.join_parts.store(keeps, AtomicOrdering::Relaxed);
        for r in 0..24 {
            write(&mut db, &mut model, r * 100..r * 100 + 12, 0);
            db.flush().unwrap();
        }
        let (parts, pieces) = db.levels();
        assert_eq!(pieces, 0, "premise");
        match keeps {
            0 => assert_eq!(parts, 24, "joined under the count"),
            _ => assert!(parts <= 4 + 24 * 13 / 64 + 1, "{parts} partitions"),
        }
        holds(&db, &model, "joined");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Emptied partitions count for no bytes where a join is chosen and where it
/// is begun: on a filesystem of no links, whose joins are merges, a run of
/// them longer than an output's bytes in files is joined, and not asked for
/// at every landing and refused.
#[test]
fn emptied_partitions_count_for_nothing_in_a_join() {
    const PART: usize = 128 << 10;
    let d = scratch("join-emptied");
    let mut model = Model::new();
    let apart = Options {
        join_partitions: false,
        merge_plan_idle: false,
        partition_bytes: Some(PART),
        ..opts()
    };
    let mut db = Db::create(&d, apart.clone()).unwrap();
    // Ten partitions of keys that stay, and between them the emptied.
    let kept = |r: u32| r.is_multiple_of(20);
    for r in 0..200 {
        for i in r * 120..r * 120 + 120 {
            db.append(&key(i), b"v");
            model.entry(key(i)).or_default().push(b"v".to_vec());
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    for i in (0..200)
        .filter(|&r| !kept(r))
        .flat_map(|r| r * 120..r * 120 + 120)
    {
        db.delete(&key(i));
        model.remove(&key(i));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    let o = Options {
        join_partitions: true,
        ..apart
    };
    let mut db = Db::open(&d, o).unwrap();
    let refuse = &db.shared.clone().refuse_links.0;
    refuse.store(libc::EPERM, AtomicOrdering::Release);
    let begun = db
        .with_maint(|m| {
            let (mut held, mut empty) = (0, 0);
            for s in m.segs() {
                let bytes = std::fs::metadata(d.join(&s.name))?.len() as usize;
                match s.blob.keys() {
                    0 => empty += bytes,
                    _ => held += bytes,
                }
            }
            let keys: usize = m.segs().iter().map(|s| s.blob.keys()).sum();
            assert!(
                held <= PART && empty > PART && keys > 1_000,
                "premise: {held} bytes of {keys} keys, {empty} of none, {:?}",
                m.segs().len()
            );
            let _op = m.op();
            let begun = m.join_ranges(true)?;
            m.join_compact()?;
            Ok(begun)
        })
        .unwrap();
    assert!(begun, "chosen and not begun: {:?}", db.levels());
    assert_eq!(db.levels(), (1, 0));
    holds(&db, &model, "joined");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A join of more than one output holds is not begun: cut into partitions
/// again, it would be due at its own landing.
#[test]
fn a_join_of_more_than_an_output_holds_is_not_begun() {
    let d = scratch("join-cut");
    let mut model = Model::new();
    let mut db = Db::create(&d, opts()).unwrap();
    write(&mut db, &mut model, 0..4000, 0);
    db.flush().unwrap();
    let (parts, l0) = db.levels();
    assert!(parts >= 4 && l0 == 0, "premise: {parts} partitions");
    let (joined, merged) = db
        .with_maint(|m| {
            let _op = m.op();
            let all: Vec<Fence> = m
                .segs()
                .iter()
                .map(|s| (s.lo.clone(), s.hi.clone()))
                .collect();
            m.start_compact(Some(all.clone()), true)?;
            let joined = !m.compacting.is_empty();
            m.join_compact()?;
            m.start_compact(Some(all), false)?;
            let merged = !m.compacting.is_empty();
            m.join_compact()?;
            Ok((joined, merged))
        })
        .unwrap();
    assert!(merged, "premise: a merge of them would be");
    assert!(!joined);
    holds(&db, &model, "after");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The ask made ahead of a step that needs the room the owed indexes take
/// (`Db::seals_land`) has them written whatever a landing it waited for
/// answers: a range due over a damaged input is told at the landing, and
/// the index of the piece that landed is on its file as the ask returns.
#[test]
fn an_owed_index_is_written_though_a_landing_answers_a_refused_merge() {
    let d = scratch("ords-owed-refused");
    let laying = || Options {
        publish_in_background: true,
        ords_behind: true,
        ..opts()
    };
    let mut model = Model::new();
    let mut db = Db::create(&d, laying()).unwrap();
    write(&mut db, &mut model, 0..2000, 0);
    db.flush().unwrap();
    let last = live(&db).pop().unwrap();
    drop(db);
    damage(&d, &last);
    let mut db = Db::open(&d, laying()).unwrap();
    write(&mut db, &mut model, (0..2000).step_by(10), 1);
    let e = db.flush().expect_err("the damage answered").to_string();
    assert!(e.contains(&last), "premise: {e}");
    let mut told = 0;
    for round in 2..8 {
        write(&mut db, &mut model, (0..2000).step_by(10), round);
        // Held until the ask is waiting for the landing.
        let soon = std::time::Instant::now() + std::time::Duration::from_millis(200);
        db.hold_seal_landing_until(soon);
        db.seal().unwrap();
        if let Err(e) = db.maint_request(MaintAsk::Seals) {
            assert!(e.to_string().contains(&last), "round {round}: {e}");
            assert_eq!(db.seal_waits().ords_owed, 0, "round {round}");
            told += 1;
        }
        while db.commit().is_err() {}
    }
    assert!(told > 0, "premise: no landing answered the ask");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
