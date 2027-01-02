//! A retired file whose unlink fails is counted and tried again
//! (`Maint::unlink_retired`).

use super::vault::tests::{BETWEEN_UNLINKS, UNLINK_FAILS};
use super::*;
use std::collections::BTreeMap;

fn scratch(name: &str) -> PathBuf {
    let d = crate::scratch::path(&format!("unlinks-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn opts(background: bool) -> Options {
    Options {
        publish_in_background: background,
        partition_bytes: Some(32 << 10),
        l0_trigger: 2,
        seal_bytes: 32 << 10,
        recycle_wal: false,
        run_spare: false,
        sync: SyncPolicy::Always,
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        zpages_eager: true,
        ..Options::default()
    }
}

/// The next `times` unlinks in `d` of a name with `word` in it fail.
fn fail(d: &Path, word: &'static str, times: usize) {
    UNLINK_FAILS
        .lock()
        .unwrap()
        .push((d.to_path_buf(), word, times));
}

/// How many of the failures asked for in `d` are still to come.
fn to_come(d: &Path) -> usize {
    let f = UNLINK_FAILS.lock().unwrap();
    f.iter().filter(|(at, ..)| at == d).map(|f| f.2).sum()
}

fn write(db: &mut Db, model: &mut BTreeMap<Vec<u8>, Vec<u8>>, round: u32) {
    for i in 0..1500u32 {
        let k = format!("key-{:06}", i.wrapping_mul(7919) % 1500).into_bytes();
        let v = format!("value-{round}-{i}").into_bytes();
        db.put(&k, &v);
        model.insert(k, v);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
}

/// The files of `d`, by name, that no live segment, index or form file of
/// the store's has, of the kinds a landing retires. A live segment's form
/// file under its temp name is one being made, which nothing retired.
fn retired_files(db: &Db, d: &Path) -> Vec<String> {
    let live: Vec<String> = {
        let _op = db.op();
        db.segs()
            .iter()
            .flat_map(|s| {
                [
                    Some(s.name.clone()),
                    Db::ord_name_for(&s.name),
                    zfile::zpg_name_for(&s.name),
                ]
            })
            .flatten()
            .collect()
    };
    let wal = db
        .wal
        .path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| {
            ["wal-", "direct-", "seg-", "pcs-", "par-", "ord-", "zpg-"]
                .iter()
                .any(|p| n.starts_with(p))
        })
        .filter(|n| {
            let made = n.strip_suffix(".tmp").filter(|m| m.starts_with("zpg-"));
            *n != wal && !live.iter().any(|l| l == n || Some(l.as_str()) == made)
        })
        .collect()
}

/// Every kind of file a landing retires -- a log file, a run's temp name, a
/// piece, a partition, their ordered indexes, a form file under its own name
/// or its dead one -- whose unlink fails once is counted, stands, and is
/// removed by the next try: on the segment work's thread by a turn of its
/// loop, and inline by a landing. The store reads as it
/// was written throughout.
#[test]
fn every_kind_of_retired_file_whose_unlink_fails_is_removed_later() {
    let case = |background: bool, word: &'static str| {
        let what = format!("{word}, on a thread {background}");
        let d = scratch(&format!("{word}{background}"));
        let mut model = BTreeMap::new();
        if !background {
            // The next try is this test's to make due, and no landing's
            // before it, however long the rounds take.
            SECOND.set(Some(std::time::Duration::from_secs(3600)));
        }
        let mut db = Db::create(&d, opts(background)).unwrap();
        fail(&d, word, 1);
        // A run of ordered ingest first, whose temp name its landing
        // retires.
        for i in 0..600u32 {
            let k = format!("aaa-{i:06}").into_bytes();
            db.append(&k, b"run");
            model.insert(k, b"run".to_vec());
        }
        db.commit().unwrap();
        for round in 0..4 {
            write(&mut db, &mut model, round);
            db.zpages_settle().unwrap();
        }
        crate::bytes::wait_for(&format!("{what}: the unlink that fails"), || {
            to_come(&d) == 0
        });
        if !background {
            db.with_maint(|m| {
                assert_eq!(m.unlinks_owed.len(), 1);
                let first = m.unlinks_owed[0].at;
                m.unlink_owed_at(first - std::time::Duration::from_millis(1));
                assert_eq!(m.unlinks_owed.len(), 1, "before its wait is over");
                // Due, as it is a second on.
                m.unlinks_owed[0].at = std::time::Instant::now();
                Ok(())
            })
            .unwrap();
            write(&mut db, &mut model, 4);
            db.zpages_settle().unwrap();
        }
        crate::bytes::wait_for(&format!("{what}: the next try"), || {
            let s = db.stats();
            s.unlinks_failed == 1 && s.unlinks_owed == 0
        });
        crate::bytes::wait_for(&format!("{what}: {:?}", retired_files(&db, &d)), || {
            retired_files(&db, &d).is_empty()
        });
        for (k, v) in &model {
            let mut got = Vec::new();
            db.read_all(k, |x| got = x.to_vec()).unwrap();
            assert_eq!(got, *v, "{what}");
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    };
    let words = ["wal-", "direct-", "pcs-", "par-", "ord-"];
    // Each on a thread of the store's waits a second for its next try, so
    // those are beside each other. A form file is retired there under its
    // dead name: the temp name of a build a merge cancelled is no retired
    // file, and its unlink is counted by nobody.
    std::thread::scope(|s| {
        let case = &case;
        for word in words.into_iter().chain(["zpg-dead-"]) {
            s.spawn(move || case(true, word));
        }
    });
    for word in words.into_iter().chain(["zpg-"]) {
        case(false, word);
    }
}

/// A form file retired under its dead name and not unlinked yet when a
/// settle of the forms sweeps the directory: the unlink that fails there is
/// counted and owed as at the idle tick.
#[test]
fn a_settles_sweep_counts_the_unlink_of_a_retired_form_file() {
    let d = scratch("settled");
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, opts(false)).unwrap();
    write(&mut db, &mut model, 0);
    db.with_maint(|m| {
        let dead = d.join(zfile::zpg_dead_name(7));
        std::fs::write(&dead, b"x").unwrap();
        m.spares.push(dead.clone());
        fail(&d, "zpg-dead-", 1);
        m.z_sweep_settled().unwrap();
        let owed: Vec<&PathBuf> = m.unlinks_owed.iter().map(|o| &o.path).collect();
        assert_eq!(owed, [&dead]);
        assert!(m.spares.is_empty(), "left to the tick as well");
        Ok(())
    })
    .unwrap();
    assert_eq!(db.stats().unlinks_failed, 1);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// What is owed is tried in the order it was retired, so many a turn, at
/// waits that double to a most; a name found gone is owed no longer, nor is
/// one a live segment has again, whose file stays; and past a bound a name
/// is counted alone.
#[test]
fn owed_unlinks_are_few_a_turn_wait_longer_and_never_take_a_live_name() {
    let d = scratch("schedule");
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, opts(false)).unwrap();
    write(&mut db, &mut model, 0);
    db.with_maint(|m| {
        let owed = |m: &Maint| -> Vec<String> {
            m.unlinks_owed
                .iter()
                .map(|o| o.path.file_name().unwrap().to_str().unwrap().to_owned())
                .collect()
        };
        let names: Vec<String> = (0..6).map(|i| format!("owed-{i}")).collect();
        for n in &names {
            std::fs::write(d.join(n), b"x").unwrap();
        }
        fail(&d, "owed-", 6);
        for n in &names {
            m.unlink_retired(d.join(n));
        }
        // Asked again while it is owed, it is owed once.
        fail(&d, "owed-0", 1);
        m.unlink_retired(d.join("owed-0"));
        assert_eq!(owed(m), names);
        // Four a turn, the first retired first.
        let mut now = m.unlinks_owed.iter().map(|o| o.at).max().unwrap();
        m.unlink_owed_at(now);
        assert_eq!(owed(m), names[4..]);
        // One that fails at every try waits twice as long after each.
        fail(&d, "owed-", 100);
        let mut waits = Vec::new();
        for _ in 0..8 {
            m.unlink_owed_at(now);
            let o = &m.unlinks_owed[0];
            assert_eq!(o.at - now, o.wait);
            waits.push(o.wait.as_secs());
            now = o.at;
        }
        assert_eq!(waits, [2, 4, 8, 16, 32, 64, 64, 64]);
        // Gone by another hand: owed no longer, whatever its try says.
        UNLINK_FAILS.lock().unwrap().retain(|(at, ..)| *at != d);
        std::fs::remove_file(d.join("owed-4")).unwrap();
        std::fs::remove_file(d.join("owed-5")).unwrap();
        m.unlink_owed_at(now);
        assert_eq!(owed(m), Vec::<String>::new());
        // A live segment's names.
        let seg = m.segs()[0].name.clone();
        let live = [
            seg.clone(),
            Db::ord_name_for(&seg).unwrap(),
            zfile::zpg_name_for(&seg).unwrap(),
        ];
        std::fs::write(d.join(&live[2]), b"x").unwrap();
        for n in &live {
            fail(&d, "", 1);
            m.unlink_retired(d.join(n));
        }
        assert_eq!(owed(m), live, "premise");
        m.unlink_owed_at(now + MERGE_RETRY_MOST);
        assert_eq!(owed(m), Vec::<String>::new());
        assert!(live.iter().all(|n| d.join(n).exists()), "a live file taken");
        std::fs::remove_file(d.join(&live[2])).unwrap();
        // The bound.
        let failed = |m: &Maint| {
            m.shared
                .seal_counts
                .unlinks_failed
                .load(AtomicOrdering::Relaxed)
        };
        let before = failed(m);
        fail(&d, "many-", UNLINKS_OWED_MOST + 5);
        for i in 0..UNLINKS_OWED_MOST + 5 {
            std::fs::write(d.join(format!("many-{i}")), b"x").unwrap();
            m.unlink_retired(d.join(format!("many-{i}")));
        }
        assert_eq!(m.unlinks_owed.len(), UNLINKS_OWED_MOST);
        assert_eq!(failed(m) - before, UNLINKS_OWED_MOST as u64 + 5);
        Ok(())
    })
    .unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store at rest that owes an unlink sleeps until it is due, and not past
/// it: a file that stands through its first tries goes with nothing else
/// asked of the store.
#[test]
fn a_store_asleep_wakes_for_the_unlink_it_owes() {
    let d = scratch("asleep");
    let mut model = BTreeMap::new();
    SECOND.set(Some(std::time::Duration::from_millis(200)));
    let mut db = Db::create(
        &d,
        Options {
            merge_plan_idle: false,
            forms_fit_when_short: false,
            zpages: ZPages::Off,
            ..opts(true)
        },
    )
    .unwrap();
    write(&mut db, &mut model, 0);
    // One file, a run's temp name, fails at the first try, and a second and
    // three seconds after it; the fourth is four seconds past that, and the
    // store asleep by its second quiet look.
    let clock = db.idle_counts().clock_sleeps;
    fail(&d, "direct-", 3);
    db.append(b"zzz", b"run");
    db.commit().unwrap();
    db.flush().unwrap();
    // With none owed the store sleeps for as long as it is let, before the
    // first try and after the last: such a sleep is one too many where it is
    // counted past a look that found the file owed and ahead of another.
    let mut rested = None;
    let mut slept_owing = 0;
    crate::bytes::wait_for("the fourth try", || {
        let slept = db.idle_counts().sleeps;
        // The third failure leaves none to come, and the file owed.
        let failed = to_come(&d) == 0;
        let owed = db.stats().unlinks_owed != 0;
        if owed {
            let from = *rested.get_or_insert_with(|| db.idle_counts().sleeps);
            slept_owing = slept.saturating_sub(from);
        }
        failed && !owed
    });
    assert_eq!(slept_owing, 0, "asleep with one owed");
    assert!(db.idle_counts().clock_sleeps > clock, "never asleep");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A log file retired into the spare as it is guarded, the guard found by
/// the rename's second look and its unlink failing: the rename answers an
/// error over a file that has moved (`vault::rename`). The landing's removal
/// of the old name takes the guard, the store goes on, and the open after a
/// crash sweeps the file and reads every commit. The open builds a form file
/// meanwhile, held here before it has its name: the look counts it as none
/// retired, and counts one of a segment that is gone.
#[test]
fn a_rename_that_answers_an_error_over_a_moved_file_loses_no_commit() {
    let d = scratch("moved");
    let mut model = BTreeMap::new();
    let o = Options {
        recycle_wal: true,
        l0_trigger: 100,
        ..opts(true)
    };
    let mut db = Db::create(&d, o.clone()).unwrap();
    let wal = db.wal.path.clone();
    let at = wal.clone();
    *BETWEEN_UNLINKS.lock().unwrap() = Some((
        wal.clone(),
        Box::new(move || {
            assert!(matches!(vault::guard(&at), Ok(vault::Linked::Made)));
        }),
    ));
    fail(&d, ".guard", 1);
    for round in 0..3 {
        write(&mut db, &mut model, round);
    }
    crate::bytes::wait_for("the guard's failed unlink", || to_come(&d) == 0);
    assert!(!wal.exists(), "premise: the log file has moved");
    // The landing took the error as "not renamed" and removed the old name,
    // which is gone, and the guard with it.
    crate::bytes::wait_for("the guard gone", || !wal.with_extension("guard").exists());
    write(&mut db, &mut model, 3);
    db.crash();
    assert!(
        Db::spare_path(&d, 0).exists(),
        "premise: under its new name"
    );
    let named = |end: &str| -> Vec<PathBuf> {
        let all = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().path());
        let form = |p: &PathBuf| {
            let n = p.file_name().unwrap().to_str().unwrap();
            n.starts_with("zpg-") && n.ends_with(end)
        };
        all.filter(form).collect()
    };
    for form in named(".zpg") {
        std::fs::remove_file(form).unwrap();
    }
    let held = Options {
        zpages_hold_rename: true,
        ..o
    };
    let db = Db::open(&d, held).unwrap();
    crate::bytes::wait_for("a build at its rename", || db.zpage_build_waiting());
    assert!(!named(".tmp").is_empty(), "premise: a file being made");
    assert!(!Db::spare_path(&d, 0).exists(), "swept at the open");
    assert_eq!(retired_files(&db, &d), Vec::<String>::new());
    let gone = "zpg-00009999-0000000000009999.zpg.tmp";
    std::fs::write(d.join(gone), b"x").unwrap();
    assert_eq!(retired_files(&db, &d), [gone]);
    std::fs::remove_file(d.join(gone)).unwrap();
    assert!(!named(".tmp").is_empty(), "premise: it is being made yet");
    db.hold_zpage_rename(false);
    for (k, v) in &model {
        let mut got = Vec::new();
        db.read_all(k, |x| got = x.to_vec()).unwrap();
        assert_eq!(got, *v);
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// How many segments a store names that hold no key.
fn empty_ranges(db: &Db) -> usize {
    let _op = db.op();
    db.segs().iter().filter(|s| s.blob.keys() == 0).count()
}

/// The keys of `model` and no other, in order, from the store at `d`.
fn opens_with(d: &Path, o: &Options, model: &BTreeMap<Vec<u8>, Vec<u8>>, what: &str) -> Db {
    let db = Db::open(d, o.clone()).unwrap_or_else(|e| panic!("{what}: {e}"));
    let mut got = Vec::new();
    db.scan(b"", usize::MAX, |k, v| got.push((k.to_vec(), v.to_vec())))
        .unwrap();
    let want: Vec<_> = model.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    assert!(got == want, "{what}: {} of {} keys", got.len(), want.len());
    db
}

/// The unlink of a merge's input refused, and every key past some partition
/// deleted, so that the merge's outputs there, the segments of the highest
/// ids, hold none: the ranges are given to no neighbour while the input
/// stands, or the next open, finding it above every id its slot names and
/// its last key nowhere, takes it for the output of a merge whose slot is
/// lost. So for an input the open itself could not remove, for one of more
/// than are kept to be tried again, and for a store that is killed. Once the
/// input is gone the ranges go, and while it stands once a segment of a later
/// id than its own stays.
#[test]
fn a_range_is_given_away_only_once_no_replaced_file_stands() {
    let case = |word: &'static str, how: &str| {
        let what = format!("{word} {how}");
        let d = scratch(&format!("fold-{word}{how}"));
        // No unlink is tried again but where the test asks.
        SECOND.set(Some(std::time::Duration::from_secs(3600)));
        let o = Options {
            zpages: ZPages::Off,
            ..opts(false)
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        let key = |i: u32| format!("key-{i:06}").into_bytes();
        let mut model = BTreeMap::new();
        for i in 0..4000 {
            db.put(&key(i), &[i as u8; 100]);
            model.insert(key(i), vec![i as u8; 100]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        // From a partition's low fence on.
        let from = {
            let _op = db.op();
            let parts: Vec<_> = db.segs().iter().filter(|s| s.level > 0).collect();
            assert!(
                parts.len() > 6,
                "{what}, premise: {} partitions",
                parts.len()
            );
            parts[parts.len() / 2].lo.clone()
        };
        fail(&d, word, 1);
        for k in model.split_off(&from).into_keys() {
            db.delete(&k);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        assert_eq!(to_come(&d), 0, "{what}, premise: one unlink refused");
        let kept = (empty_ranges(&db), db.ranges_given());
        if how == "dropped" {
            db.crash();
        } else {
            db.close().unwrap();
        }
        let mut again = kept;
        if how != "opened" {
            // The open's own removal of it refused, and settled over again.
            fail(&d, word, 1);
            let mut db = opens_with(&d, &o, &model, &what);
            assert_eq!(to_come(&d), 0, "{what}, premise: the open's refused");
            db.with_maint(|m| {
                assert_eq!(m.unlinks_owed.len(), 1);
                if how == "past the bound" {
                    m.unlinks_owed.clear();
                }
                Ok(())
            })
            .unwrap();
            db.settle().unwrap();
            again = (empty_ranges(&db), db.ranges_given());
            if how == "over" {
                db.put(&key(0), b"over");
                model.insert(key(0), b"over".to_vec());
                db.commit().unwrap();
                db.flush().unwrap();
                db.settle().unwrap();
                assert!(db.ranges_given() > 0, "{what}: a later id stays");
                assert_eq!(empty_ranges(&db), 0, "{what}");
                assert_eq!(
                    retired_files(&db, &d).len(),
                    1,
                    "{what}, premise: it stands"
                );
            }
            db.close().unwrap();
        }
        let mut db = opens_with(&d, &o, &model, &what);
        for (empty, given) in [kept, again] {
            assert!(empty > 0 && given == 0, "{what}: given away over the file");
        }
        assert_eq!(retired_files(&db, &d), Vec::<String>::new(), "{what}");
        db.put(&key(0), b"again");
        model.insert(key(0), b"again".to_vec());
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        assert!(
            db.ranges_given() > 0 || how == "over",
            "{what}: given once the file is gone"
        );
        assert_eq!(empty_ranges(&db), 0, "{what}");
        db.close().unwrap();
        opens_with(&d, &o, &model, &what).close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    };
    std::thread::scope(|s| {
        for word in ["pcs-", "par-"] {
            for how in ["opened", "again", "past the bound", "dropped", "over"] {
                let case = &case;
                s.spawn(move || case(word, how));
            }
        }
    });
}

/// The ranges that hold no key are given away where the fences are longer
/// than a directory's names, and the live segments' files stand under shorter
/// ones; and in a store kept in one file, whose table has them whole.
#[test]
fn ranges_of_long_fences_are_given_away() {
    for one_file in [false, true] {
        let d = scratch(&format!("long-{one_file}"));
        let o = Options {
            zpages: ZPages::Off,
            one_file,
            ..opts(false)
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        let key = |i: u32| format!("{}{i:06}", "k".repeat(150)).into_bytes();
        let mut model = BTreeMap::new();
        for i in 0..2000 {
            db.put(&key(i), &[i as u8; 100]);
            model.insert(key(i), vec![i as u8; 100]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let shorter = |n: &String| vault::fitted(n) != n.as_str();
        {
            let _op = db.op();
            let long = db.segs().iter().filter(|s| shorter(&s.name)).count();
            assert!(long > 6, "premise: {long} long names");
        }
        for k in model.split_off(&key(1000)).into_keys() {
            db.delete(&k);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        assert!(db.ranges_given() > 0, "one file {one_file}");
        assert_eq!(empty_ranges(&db), 0, "one file {one_file}");
        db.close().unwrap();
        opens_with(&d, &o, &model, "long fences").close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A partition whose range grows over an emptied neighbour's and is cut
/// again at the next load asks for the name it had, and a file whose unlink
/// was refused may stand there. While the system refuses that removal too,
/// the load is merged and no flush answers an error; the file goes once the
/// system lets it, and the store opens with every write.
#[test]
fn a_former_name_that_cannot_be_removed_fails_no_flush() {
    let d = scratch("former");
    let o = Options {
        publish_in_background: false,
        recycle_wal: false,
        run_spare: false,
        ..Options::default()
    };
    let mut db = Db::create(&d, o.clone()).unwrap();
    let joins = |db: &mut Db, on: bool| {
        db.with_maint(|m| {
            m.r.opts.join_partitions = on;
            let _op = m.op();
            m.join_ranges(true)
        })
        .unwrap()
    };
    joins(&mut db, false);
    let mut model = BTreeMap::new();
    let mut load = |db: &mut Db, from: u32, round: u8| {
        for i in from..from + 200 {
            let k = format!("key-{i:06}").into_bytes();
            db.put(&k, &[round; 8]);
            model.insert(k, vec![round; 8]);
        }
        db.commit().unwrap();
        db.flush()
    };
    let first = |db: &Db| {
        let _op = db.op();
        let s = &db.segs()[0];
        (s.name.clone(), s.hi.clone())
    };
    load(&mut db, 0, 0).unwrap();
    load(&mut db, 200, 0).unwrap();
    assert_eq!(db.levels(), (2, 0), "premise");
    let (closed, hi) = first(&db);
    assert!(hi.is_some(), "premise: closed below the second");

    // The range given back, and that name's unlink refused.
    fail(&d, String::leak(closed.clone()), usize::MAX);
    for i in 200..400 {
        db.delete(format!("key-{i:06}").as_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert!(joins(&mut db, true), "premise: a range given");
    assert_eq!(db.levels(), (1, 0), "premise");
    let (open, _) = first(&db);
    assert_ne!(open, closed, "premise: renamed");
    assert!(vault::exists(d.join(&closed)), "premise: it stands");

    let refused = to_come(&d);
    load(&mut db, 200, 1).unwrap();
    db.settle().unwrap();
    assert!(to_come(&d) < refused, "premise: asked again");
    let whole = |db: &Db| {
        let mut got = BTreeMap::new();
        db.scan(b"", 1000, |k, v| {
            got.insert(k.to_vec(), v.to_vec());
        })
        .unwrap();
        got
    };
    assert!(whole(&db) == model, "beside the file");
    UNLINK_FAILS.lock().unwrap().retain(|f| f.0 != d);
    db.with_maint(|m| {
        m.unlink_owed_at(std::time::Instant::now() + std::time::Duration::from_secs(3600));
        Ok(())
    })
    .unwrap();
    assert_eq!(db.stats().unlinks_owed, 0, "still owed");
    assert_eq!(retired_files(&db, &d), Vec::<String>::new());
    db.close().unwrap();
    opens_with(&d, &o, &model, "a former name").close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A run of ordered ingest whose piece was linked and which no slot named
/// before the process died, and the system refuses the next open the removal
/// of that link: the open takes the run into a piece of its own and its temp
/// name goes, so the link is all that is left of a run past what the slot
/// covers. The range the open noted says that a piece holds it: the store
/// opens with every write, at once, and once it has taken more.
#[test]
fn a_run_s_link_that_could_not_be_removed_opens_again() {
    for more in [false, true] {
        let what = format!("more {more}");
        let d = scratch(&format!("link{more}"));
        let c = scratch(&format!("link{more}-kill"));
        let o = Options {
            // A machine short of memory writes the piece's ordered index before
            // the seal lands, under a name that goes.
            seal_room: false,
            ..opts(true)
        };
        let mut db = Db::create(&d, o).unwrap();
        let mut model = BTreeMap::new();
        for i in 0..200u32 {
            let k = format!("key-{i:06}").into_bytes();
            db.append(&k, b"run");
            model.insert(k, b"run".to_vec());
        }
        db.commit().unwrap();
        db.hold_seal_durable(true);
        db.seal().unwrap();
        let linked = |d: &Path| -> Vec<String> {
            let names = vault::names(d).unwrap().into_iter();
            names
                .filter(|n| n.ends_with(".sup") && Db::name_id(n).is_some())
                .collect()
        };
        crate::bytes::wait_for("the run's link", || !linked(&d).is_empty());
        let link = linked(&d);
        for n in vault::names(&d).unwrap() {
            if n != StoreLock::NAME {
                std::fs::copy(d.join(&n), c.join(&n)).unwrap();
            }
        }
        db.hold_seal_durable(false);
        drop(db);

        // No unlink is tried again.
        SECOND.set(Some(std::time::Duration::from_secs(3600)));
        fail(&c, ".sup", 1);
        let db = opens_with(&c, &opts(false), &model, &what);
        assert_eq!(to_come(&c), 0, "{what}, premise: the unlink refused");
        db.close().unwrap();
        let names = vault::names(&c).unwrap();
        assert!(
            names.contains(&link[0]) && !names.iter().any(|n| Db::run_id(n).is_some()),
            "{what}, premise: the link alone is left of the run: {names:?}"
        );
        if more {
            fail(&c, link[0].clone().leak(), 1);
            let mut db = opens_with(&c, &opts(false), &model, &what);
            write(&mut db, &mut model, 1);
            db.close().unwrap();
        }
        let db = opens_with(&c, &opts(false), &model, &what);
        assert_eq!(retired_files(&db, &c), Vec::<String>::new(), "{what}");
        db.close().unwrap();
        for d in [&d, &c] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// A run of ordered ingest an open finished and linked under its piece's name,
/// killed before a slot named the piece, and the system refuses the next open
/// the removal of that name, which is the one it gives the piece again: the
/// piece takes the name over. It is no file to remove from then on, and each
/// open after reads every write.
#[test]
fn a_piece_takes_over_the_name_an_open_could_not_remove() {
    // A store under a cipher writes no run.
    for one_file in [false, true] {
        let what = format!("one file {one_file}");
        let d = scratch(&format!("again{one_file}"));
        let o = Options {
            one_file,
            ..opts(false)
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        let mut model = BTreeMap::new();
        for i in 0..200u32 {
            let k = format!("key-{i:06}").into_bytes();
            db.append(&k, b"run");
            model.insert(k, b"run".to_vec());
        }
        db.commit().unwrap();
        db.crash();
        // What an open that finished the run leaves, its temp name kept by a
        // refusal, less the slot it wrote and the range it noted.
        let slots = MANIFEST_SLOTS.map(|n| (d.join(n), std::fs::read(d.join(n)).ok()));
        let before = vault::names(&d).unwrap();
        SECOND.set(Some(std::time::Duration::from_secs(3600)));
        fail(&d, "direct-", usize::MAX);
        opens_with(&d, &o, &model, &what).crash();
        UNLINK_FAILS.lock().unwrap().retain(|f| f.0 != d);
        for (at, bytes) in slots {
            match bytes {
                Some(b) => std::fs::write(at, b).unwrap(),
                None => drop(std::fs::remove_file(at)),
            }
        }
        let piece = vault::names(&d)
            .unwrap()
            .into_iter()
            .filter(|n| !before.contains(n) && n.ends_with(".sup"))
            .find(|n| Db::name_id(n).is_some());
        let piece = piece.expect("premise: the piece's name stands");

        fail(&d, String::leak(piece.clone()), 1);
        let mut db = opens_with(&d, &o, &model, &what);
        assert_eq!(to_come(&d), 0, "{what}, premise: the unlink refused");
        {
            let _op = db.op();
            assert_eq!(db.segs()[0].name, piece, "{what}, premise: the name again");
        }
        db.with_maint(|m| {
            m.unlink_owed_at(std::time::Instant::now() + std::time::Duration::from_secs(7200));
            Ok(())
        })
        .unwrap();
        assert_eq!(db.stats().unlinks_owed, 0, "{what}: still owed");
        db.close().unwrap();
        let db = opens_with(&d, &o, &model, &what);
        assert_eq!(retired_files(&db, &d), Vec::<String>::new(), "{what}");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A seal's file whose slot the process died before, under an id far above
/// the slot's, the ranges of the ids between having been given away, or in a
/// store that names no segment yet; and the system refuses the next open its
/// removal. The open's own ids start past the file's, so that the slot that
/// covers its records names a greater one, also once every record of it has
/// been deleted: started from the slot's, the open after took the file for
/// the output of a merge whose slot is lost, and refused the store.
#[test]
fn a_seal_s_file_that_could_not_be_removed_opens_again() {
    for keys in [0u32, 4000] {
        let what = format!("{keys} keys before");
        let d = scratch(&format!("seal{keys}"));
        let c = scratch(&format!("seal{keys}-kill"));
        let o = Options {
            zpages: ZPages::Off,
            ..opts(false)
        };
        let key = |i: u32| format!("key-{i:06}").into_bytes();
        let segments = |d: &Path| -> Vec<String> {
            let mut names = vault::names(d).unwrap();
            names.retain(|n| matches!(name_kind(n), Some((Named::Segment, _))));
            names
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        let mut model = BTreeMap::new();
        if keys > 0 {
            for i in 0..keys {
                db.put(&key(i), &[i as u8; 100]);
                model.insert(key(i), vec![i as u8; 100]);
            }
            db.commit().unwrap();
            db.flush().unwrap();
            for k in model.split_off(&key(50)).into_keys() {
                db.delete(&k);
            }
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            assert!(db.ranges_given() > 0, "{what}, premise: ranges given away");
        }
        for i in 100..200 {
            db.put(&key(i), b"last");
            model.insert(key(i), b"last".to_vec());
            db.commit().unwrap();
        }
        // The store as a process that died between the seal's rename and its
        // slot leaves it.
        for n in vault::names(&d).unwrap() {
            if n != StoreLock::NAME {
                std::fs::copy(d.join(&n), c.join(&n)).unwrap();
            }
        }
        let before: Vec<_> = segments(&d).iter().map(|n| Db::name_id(n)).collect();
        db.seal().unwrap();
        db.flush().unwrap();
        // The last partition may have another name by then, its fence closed.
        let sealed: Vec<String> = segments(&d)
            .into_iter()
            .filter(|n| !before.contains(&Db::name_id(n)))
            .collect();
        assert_eq!(sealed.len(), 1, "{what}, premise: one file: {sealed:?}");
        std::fs::copy(d.join(&sealed[0]), c.join(&sealed[0])).unwrap();
        drop(db);

        // No unlink is tried again.
        SECOND.set(Some(std::time::Duration::from_secs(3600)));
        fail(&c, sealed[0].clone().leak(), 1);
        let mut db = opens_with(&c, &o, &model, &what);
        assert_eq!(to_come(&c), 0, "{what}, premise: the unlink refused");
        for k in model.split_off(&key(100)).into_keys() {
            db.delete(&k);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        db.close().unwrap();
        assert!(
            segments(&c).contains(&sealed[0]),
            "{what}, premise: it stands"
        );
        let db = opens_with(&c, &o, &model, &what);
        assert_eq!(retired_files(&db, &c), Vec::<String>::new(), "{what}");
        db.close().unwrap();
        for d in [&d, &c] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}
