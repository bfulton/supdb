use super::*;

/// A promotion that fails on the way takes back the names it linked and
/// leaves the store as it was, so that the flush after it makes the same
/// promotion under the same names.
fn key(k: u32) -> Vec<u8> {
    format!("key-{k:06}").into_bytes()
}

/// Where the promotion fails.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fails {
    /// At the last piece's link: its file is gone from its name.
    Link,
    /// At the last piece's open under its new name, the link made: what
    /// stands at its name is no segment.
    Open,
}

/// Two hundred ascending keys more, from `from`, sealed as one piece.
fn piece(db: &mut Db, from: u32) {
    for k in from..from + 200 {
        db.append(&key(k), b"v");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
}

/// The names in the store's directory that say a segment, or with
/// `indexes` an ordered index.
fn named(d: &Path, indexes: bool) -> Vec<String> {
    let mut names: Vec<String> = vault::names(d)
        .unwrap()
        .into_iter()
        .filter(|n| n.starts_with("ord-") == indexes && (indexes || n.ends_with(".sup")))
        .collect();
    names.sort();
    names
}

fn live(db: &Db) -> Vec<String> {
    let _op = db.op();
    let mut names: Vec<String> = db.segs().iter().map(|s| s.name.clone()).collect();
    names.sort();
    names
}

/// `parts` partitions of ascending keys and `pieces` pieces above them,
/// the last piece's name made to fail the flush's promotion as `fails`
/// says, then put back.
fn a_failed_promotion_is_made_again(tag: &str, opts: Options, parts: u32, pieces: u32) {
    for fails in [Fails::Link, Fails::Open] {
        let what = format!("{tag}, {parts} and {pieces}, {fails:?}");
        let d = crate::scratch::path(&format!("promote-{tag}-{parts}-{pieces}-{fails:?}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for p in 0..parts {
            piece(&mut db, p * 200);
            db.flush().unwrap();
        }
        for p in parts..parts + pieces {
            piece(&mut db, p * 200);
        }
        assert_eq!(
            db.levels(),
            (parts as usize, pieces as usize),
            "premise, {what}"
        );
        // Where the store's files are named, under a cipher in its vault.
        let at = db.dir.clone();
        let before = live(&db);
        assert_eq!(named(&at, false), before, "premise, {what}");
        let indexes = named(&at, true);
        assert_eq!(indexes.len(), before.len(), "premise, {what}");
        let promoted = db.promotions();
        let last = {
            let _op = db.op();
            let last = db
                .segs()
                .iter()
                .max_by_key(|s| s.raw().key_at(0).map(|k| k.to_vec()));
            last.unwrap().name.clone()
        };
        vault::rename(at.join(&last), at.join("aside")).unwrap();
        if fails == Fails::Open {
            use std::io::Write;
            let mut f = vault::create(at.join(&last)).unwrap();
            f.write_all(b"no segment").unwrap();
        }
        let e = db.flush().expect_err(&format!("premise, {what}"));
        assert_ne!(e.kind(), crate::ErrorKind::Kept, "premise, {what}: {e}");
        if fails == Fails::Open {
            vault::remove_file(at.join(&last)).unwrap();
        }
        vault::rename(at.join("aside"), at.join(&last)).unwrap();
        assert_eq!(live(&db), before, "{what}: the live set after {e}");
        assert_eq!(
            named(&at, false),
            before,
            "{what}: the names left after {e}"
        );
        assert_eq!(named(&at, true), indexes, "{what}: the indexes left");
        assert_eq!(db.promotions(), promoted, "{what}: counted and not made");
        if fails == Fails::Open {
            // Damage, which is kept until the store is opened again.
            let kept = db.flush().expect_err("the refusal is kept");
            assert_eq!(kept.to_string(), e.to_string(), "{what}");
            assert_eq!(live(&db), before, "{what}");
            drop(db);
            db = Db::open(&d, opts.clone()).unwrap();
        }
        db.flush()
            .unwrap_or_else(|e| panic!("{what}: the flush after: {e}"));
        let all = parts + pieces;
        assert_eq!(db.levels(), (all as usize, 0), "{what}: promoted");
        assert_eq!(named(&at, false), live(&db), "{what}: the names after");
        for reopened in [false, true] {
            if reopened {
                drop(db);
                db = Db::open(&d, opts.clone()).unwrap();
            }
            for k in 0..all * 200 {
                let mut got = Vec::new();
                db.read_all(&key(k), |v| got.push(v.to_vec())).unwrap();
                assert_eq!(got, [b"v"], "{what}: key {k}, reopened {reopened}");
            }
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

fn opts() -> Options {
    Options {
        partition_bytes: Some(64 << 20),
        l0_trigger: 64,
        publish_in_background: false,
        ..Options::default()
    }
}

#[test]
fn a_promotion_that_failed_is_made_by_the_next_flush() {
    for (parts, pieces) in [(1, 1), (1, 2), (0, 2)] {
        a_failed_promotion_is_made_again("files", opts(), parts, pieces);
        let one = Options {
            one_file: true,
            ..opts()
        };
        a_failed_promotion_is_made_again("one", one, parts, pieces);
    }
}

#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_promotion_that_failed_under_a_cipher_is_made_by_the_next_flush() {
    for (parts, pieces) in [(1, 1), (1, 2), (0, 2)] {
        let o = Options {
            encryption: Encryption::Cipher(vault::tests::cipher(11)),
            ..opts()
        };
        a_failed_promotion_is_made_again("cipher", o, parts, pieces);
    }
}

/// A promotion whose own slot fails its sync is published and kept as
/// failed: the names it linked and the ones they replace both stand, since
/// either slot may be the one the device holds, and the store opens whole on
/// each.
#[test]
fn a_promotion_whose_slot_fails_keeps_both_names_and_opens_on_either_slot() {
    for newest in [true, false] {
        let d = crate::scratch::path(&format!("promote-slot-{newest}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let o = Options {
            one_file: false,
            ..opts()
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        piece(&mut db, 0);
        db.flush().unwrap();
        piece(&mut db, 200);
        piece(&mut db, 400);
        assert_eq!(db.levels(), (1, 2), "premise");
        let before = live(&db);
        db.fail_next_slot_sync();
        let e = db.flush().expect_err("the promotion's slot failed");
        assert_eq!(e.kind(), crate::ErrorKind::Kept, "{e}");
        assert_eq!(db.levels(), (3, 0), "premise: published: {e}");
        let after = live(&db);
        assert_ne!(after, before, "premise: names given");
        let on_disk = named(&db.dir, false);
        for n in before.iter().chain(&after) {
            assert!(on_disk.contains(n), "{n} is gone: {on_disk:?}");
        }
        db.put(b"later", b"v");
        assert!(db.commit().is_err(), "a commit after a kept failure");
        drop(db);
        if !newest {
            let slot = MANIFEST_SLOTS
                .iter()
                .map(|n| d.join(n))
                .max_by_key(|p| {
                    let b = std::fs::read(p).unwrap();
                    u64::from_le_bytes(b[9..17].try_into().unwrap())
                })
                .unwrap();
            let mut b = std::fs::read(&slot).unwrap();
            b[25] ^= 0x5a;
            std::fs::write(&slot, &b).unwrap();
        }
        let db = Db::open(&d, o).unwrap();
        for k in 0..600 {
            let mut got = Vec::new();
            db.read_all(&key(k), |v| got.push(v.to_vec())).unwrap();
            assert_eq!(got, [b"v"], "key {k}, newest slot {newest}");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

type Model = std::collections::BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

/// `keys` appended with `v`, committed and sealed, a failure the segment
/// work met answered by whichever call it comes to: the answers.
fn round(db: &mut Db, model: &mut Model, keys: &[u32], v: &str) -> Vec<String> {
    let (mut told, settled) = round_and_settle(db, model, keys, v);
    told.extend(settled);
    told
}

/// `round`, with what its settle answered apart.
fn round_and_settle(
    db: &mut Db,
    model: &mut Model,
    keys: &[u32],
    v: &str,
) -> (Vec<String>, Option<String>) {
    let mut told = Vec::new();
    for &k in keys {
        db.append(&key(k), v.as_bytes());
        model.entry(key(k)).or_default().push(v.as_bytes().to_vec());
    }
    db.commit().expect("a batch of the store's");
    if let Err(e) = db.seal() {
        told.push(e.to_string());
    }
    // One commit more once the seal has landed, and its merges.
    let mut last = false;
    crate::bytes::wait_for("the landings and a commit after", || {
        let done = last;
        last = !db.in_flight().0;
        if let Err(e) = db.commit() {
            told.push(e.to_string());
        }
        done
    });
    let settled = db.settle().err().map(|e| e.to_string());
    if let Err(e) = db.commit() {
        told.push(e.to_string());
    }
    (told, settled)
}

fn holds(db: &Db, model: &Model, what: &str) {
    for (k, want) in model {
        let mut got = Vec::new();
        db.read_all(k, |v| got.push(v.to_vec())).unwrap();
        assert!(got == *want, "{what}: {}", String::from_utf8_lossy(k));
    }
}

/// The scans that have the segment work look for a plan, and a commit
/// after each.
fn scans_and_commits(db: &mut Db, what: &str) {
    for i in 0..3 {
        let plans = |db: &Db| {
            let c = &db.shared.seal_counts;
            c.plans.load(AtomicOrdering::Relaxed) + c.plans_kept.load(AtomicOrdering::Relaxed)
        };
        let made = plans(db);
        db.scan(b"", 10, |_, _| ()).unwrap();
        // And what a point read of a store of pieces leaves for the look
        // that shapes it (`count_unshaped`).
        SealCounts::add(&db.shared.seal_counts.unshaped, 1);
        db.shared.unshaped_wake.store(true, AtomicOrdering::Release);
        if db.opts.publish_in_background {
            crate::bytes::wait_for("the look a scan makes", || plans(db) > made);
        } else {
            db.with_maint(|m| {
                m.idle_plan();
                m.shape_if_read(false);
                Ok(())
            })
            .unwrap();
        }
        db.commit()
            .unwrap_or_else(|e| panic!("{what}: a commit after scan {i}: {e}"));
    }
}

/// The last segment in key order, its file put aside, so that its
/// promotion fails as `fails` says while the store reads it on.
fn aside(db: &Db, fails: Fails) -> PathBuf {
    let at = db.dir.clone();
    let last = {
        let _op = db.op();
        let last = db
            .segs()
            .iter()
            .max_by_key(|s| s.raw().key_at(0).map(|k| k.to_vec()));
        last.unwrap().name.clone()
    };
    vault::rename(at.join(&last), at.join("aside")).unwrap();
    if fails == Fails::Open {
        use std::io::Write;
        let mut f = vault::create(at.join(&last)).unwrap();
        f.write_all(b"no segment").unwrap();
    }
    at.join(last)
}

fn back(name: &Path, fails: Fails) {
    if fails == Fails::Open {
        vault::remove_file(name).unwrap();
    }
    vault::rename(name.with_file_name("aside"), name).unwrap();
}

/// A range whose promotion fails keeps no other range from its merges, by
/// the plans and by a flush, and its failure refuses no commit but the one
/// that answers it: once where it may pass, and at the landings that find
/// nothing else due where the segment is damaged.
#[test]
fn a_range_whose_promotion_fails_waits_alone() {
    for background in [false, true] {
        for fails in [Fails::Link, Fails::Open] {
            let what = format!("{fails:?}, background {background}");
            let d = crate::scratch::path(&format!("promote-alone-{fails:?}-{background}"));
            let _ = std::fs::remove_dir_all(&d);
            let o = || Options {
                publish_in_background: background,
                direct_ingest: false,
                partition_bytes: Some(16 << 10),
                l0_trigger: 4,
                // No landing promotes a piece by itself.
                adaptive_shape: false,
                ..Options::default()
            };
            let mut db = Db::create(&d, o()).unwrap();
            let mut model = Model::new();
            let all: Vec<u32> = (0..6000).collect();
            assert_eq!(
                round(&mut db, &mut model, &all, "first"),
                Vec::<String>::new()
            );
            db.flush().unwrap();
            let parts = db.levels().0;
            assert!(parts >= 4, "premise, {what}: {parts} partitions");
            // Pieces over every range, the last's past its partition's end:
            // ascending, three rounds of them.
            let low: Vec<u32> = (0..4000).step_by(20).collect();
            let keys = |r: u32| -> Vec<u32> {
                let tail = 6000 + r * 100..6100 + r * 100;
                low.iter().copied().chain(tail).collect()
            };
            for r in 0..3 {
                assert_eq!(
                    round(&mut db, &mut model, &keys(r), "later"),
                    Vec::<String>::new()
                );
            }
            let name = aside(&db, fails);
            let ids = |db: &Db| db.shared.next_seg.load(AtomicOrdering::Acquire);
            let begun = ids(&db);
            let mut told = Vec::new();
            // The wait before the range is tried again stopped: a try made
            // between a scan and its commit answers that commit.
            let stays = |db: &Db, on| db.shared.failing_stays.store(on, AtomicOrdering::Release);
            stays(&db, true);
            for r in 3..20 {
                let (commits, settled) = round_and_settle(&mut db, &mut model, &keys(r), "later");
                told.extend(commits);
                assert!(settled.is_some(), "{what}: round {r}: a settle's Ok");
                scans_and_commits(&mut db, &what);
            }
            assert!(ids(&db) > begun, "premise, {what}: merges beside");
            let over = |db: &Db| -> Vec<usize> {
                let _op = db.op();
                let segs = db.segs();
                let mut parts: Vec<_> = segs.iter().filter(|s| s.level > 0).collect();
                parts.sort_by(|a, b| a.lo.cmp(&b.lo));
                parts
                    .iter()
                    .map(|p| {
                        segs.iter()
                            .filter(|s| s.level == 0 && fences_overlap(&s.lo, &s.hi, &p.lo, &p.hi))
                            .count()
                    })
                    .collect()
            };
            let n = over(&db);
            let (last, beside) = n.split_last().unwrap();
            assert!(*last >= 20, "premise, {what}: the range waits: {n:?}");
            assert!(
                beside.iter().all(|n| *n < o().l0_trigger),
                "{what}: the pieces over each range: {n:?}"
            );
            // The settle of a round may be what hears of the first try, where
            // the segment work is another thread's.
            assert!(background || !told.is_empty(), "{what}: never answered");
            if fails == Fails::Link {
                assert!(told.len() <= 1, "{what}: once a try: {told:?}");
            }
            stays(&db, false);
            // The flush merges what is beside, and answers.
            let e = db.flush().expect_err("the range that waits").to_string();
            assert!(!e.contains("drained nothing"), "{what}: the cause: {e}");
            assert_eq!(e.contains("promotion input"), fails == Fails::Open, "{e}");
            let n = over(&db);
            let (last, beside) = n.split_last().unwrap();
            assert!(
                *last >= 20 && beside.iter().all(|n| *n == 0),
                "{what}: past the flush: {n:?}"
            );
            holds(&db, &model, &what);
            back(&name, fails);
            if fails == Fails::Open {
                drop(db);
                db = Db::open(&d, o()).unwrap();
            }
            db.flush().unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(db.levels().1, 0, "{what}");
            holds(&db, &model, &what);
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// The promotion that would make the first partitions, failed: no commit
/// after a scan is refused for it, a landing answers it, and so does a
/// flush, one that only schedules its merges too.
#[test]
fn a_first_promotion_that_fails_refuses_no_commit_after_a_scan() {
    for partitions in [false, true] {
        for fails in [Fails::Link, Fails::Open] {
            let what = format!("{fails:?}, a flush that partitions {partitions}");
            let d = crate::scratch::path(&format!("promote-first-{fails:?}-{partitions}"));
            let _ = std::fs::remove_dir_all(&d);
            let o = || Options {
                publish_in_background: false,
                l0_trigger: 3,
                partition_on_flush: partitions,
                flush_schedules: true,
                ..Options::default()
            };
            let mut db = Db::create(
                &d,
                Options {
                    adaptive_shape: false,
                    ..o()
                },
            )
            .unwrap();
            let mut model = Model::new();
            let keys = |r: u32| -> Vec<u32> { (r * 200..r * 200 + 200).collect() };
            for r in 0..2 {
                let told = round(&mut db, &mut model, &keys(r), "v");
                assert_eq!(told, Vec::<String>::new());
            }
            assert_eq!(db.levels(), (0, 2), "premise, {what}");
            let name = aside(&db, fails);
            db.with_maint(|m| {
                m.r.opts.adaptive_shape = true;
                Ok(())
            })
            .unwrap();
            // The first try is a scan's, or the landing's.
            scans_and_commits(&mut db, &what);
            let (told, settled) = round_and_settle(&mut db, &mut model, &keys(2), "v");
            assert_eq!(told.len(), 1, "{what}: {told:?}");
            assert!(settled.is_some(), "{what}: a settle tries it again");
            scans_and_commits(&mut db, &what);
            let e = db.flush().expect_err("a flush").to_string();
            assert!(!e.contains("drained nothing"), "{what}: the cause: {e}");
            assert_eq!(db.levels(), (0, 3), "{what}");
            scans_and_commits(&mut db, &what);
            if fails == Fails::Link {
                // A failure nothing has answered yet, which the flush that
                // makes the promotion leaves nobody.
                db.with_maint(|m| {
                    m.retry_failing();
                    m.maybe_compact()?;
                    assert!(m.promotion_due.is_some(), "premise: tried again");
                    Ok(())
                })
                .unwrap();
            }
            back(&name, fails);
            if fails == Fails::Open {
                drop(db);
                db = Db::open(&d, o()).unwrap();
            }
            db.flush().unwrap_or_else(|e| panic!("{what}: {e}"));
            db.settle().unwrap();
            assert_eq!(db.levels().1, 0, "{what}");
            let told = round(&mut db, &mut model, &keys(3), "v");
            assert_eq!(told, Vec::<String>::new(), "{what}: after the flush");
            holds(&db, &model, &what);
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A promotion whose links find no room is put off and refuses no commit:
/// it is counted with the reason, a settle answers it while there is none,
/// and makes it once there is.
#[test]
fn a_promotion_that_finds_no_room_is_put_off() {
    for partitioned in [true, false] {
        for code in [libc::ENOSPC, libc::EDQUOT, libc::ENOMEM, libc::EIO] {
            let what = format!("{code}, partitioned {partitioned}");
            let d = crate::scratch::path(&format!("promote-room-{partitioned}-{code}"));
            let _ = std::fs::remove_dir_all(&d);
            let o = Options {
                publish_in_background: false,
                direct_ingest: false,
                adaptive_shape: false,
                l0_trigger: 3,
                ..Options::default()
            };
            let mut db = Db::create(&d, o).unwrap();
            let mut model = Model::new();
            let keys = |r: u32| -> Vec<u32> { (r * 200..r * 200 + 200).collect() };
            assert!(round(&mut db, &mut model, &keys(0), "v").is_empty());
            if partitioned {
                db.flush().unwrap();
                assert_eq!(db.levels(), (1, 0), "premise, {what}");
            }
            let sh = db.shared.clone();
            sh.refuse_links.0.store(code, AtomicOrdering::Release);
            let mut told = Vec::new();
            for r in 1..8 {
                for k in keys(r) {
                    db.append(&key(k), b"v");
                    model.entry(key(k)).or_default().push(b"v".to_vec());
                }
                told.extend(db.commit().err().map(|e| e.to_string()));
                told.extend(db.seal().err().map(|e| e.to_string()));
                // No settle, which would answer it.
                crate::bytes::wait_for("the landing", || {
                    told.extend(db.commit().err().map(|e| e.to_string()));
                    !db.in_flight().0
                });
                told.extend(db.commit().err().map(|e| e.to_string()));
            }
            let asked = sh.refuse_links.1.load(AtomicOrdering::Acquire);
            assert!(asked > 0, "premise, {what}");
            let stats = db.stats();
            let put_off = (stats.merges_put_off, stats.merge_put_off_for);
            if code == libc::EIO {
                assert!(!told.is_empty(), "{what}: told");
                assert_eq!(put_off, (0, None), "{what}");
            } else {
                assert_eq!(told, Vec::<String>::new(), "{what}");
                assert!(put_off.0 > 0 && put_off.1 == Some(code), "{put_off:?}");
                let e = db.settle().expect_err("no room");
                assert_eq!(e.raw_os_error(), Some(code), "{what}: {e}");
            }
            sh.refuse_links.0.store(0, AtomicOrdering::Release);
            db.settle().unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(db.stats().merge_put_off_for, None, "{what}");
            assert!(db.levels().0 > 1, "{what}: made: {:?}", db.levels());
            holds(&db, &model, &what);
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// Which refusals of a link say none will be taken.
#[test]
fn a_link_refused_for_good_is_told_from_one_that_failed() {
    let never = [
        libc::EPERM,
        libc::EOPNOTSUPP,
        libc::ENOSYS,
        libc::EMLINK,
        libc::EXDEV,
        // A policy of the system's over what a process may ask.
        libc::EACCES,
    ];
    let failed = [libc::ENOENT, libc::EEXIST, libc::EIO, libc::ENOSPC];
    for (codes, want) in [(&never[..], true), (&failed[..], false)] {
        for &c in codes {
            let e = std::io::Error::from_raw_os_error(c);
            assert_eq!(vault::takes_no_link(&e), want, "{e}");
        }
    }
    assert!(!vault::takes_no_link(&err("no system call's")));
}

/// The copy a run's segment is made by where links are refused takes no
/// name that stands, as a link takes none, and leaves nothing beside it.
#[test]
fn a_runs_copy_takes_no_name_that_stands() {
    let d = crate::scratch::path("copy-name");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let run = d.join("direct-00000007.tmp");
    std::fs::write(&run, b"the run").unwrap();
    std::fs::write(d.join("seg"), b"another's").unwrap();
    let e = Db::copy_run(&d, 7, &run, "seg").unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists, "{e}");
    assert_eq!(std::fs::read(d.join("seg")).unwrap(), b"another's");
    Db::copy_run(&d, 7, &run, "own").unwrap();
    assert_eq!(std::fs::read(d.join("own")).unwrap(), b"the run");
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 3, "and the run's");
    let _ = std::fs::remove_dir_all(&d);
}

/// A store on a filesystem that takes no link: every range that a
/// promotion would have made partitions of is merged, by the plans and by
/// a flush, no call answers the refusal, and a plan asks for one link.
#[test]
fn a_store_whose_links_are_refused_merges_what_it_would_promote() {
    for background in [false, true] {
        let what = format!("background {background}");
        let d = crate::scratch::path(&format!("promote-nolinks-{background}"));
        let _ = std::fs::remove_dir_all(&d);
        let o = Options {
            publish_in_background: background,
            direct_ingest: false,
            partition_bytes: Some(16 << 10),
            l0_trigger: 4,
            ..Options::default()
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        let sh = db.shared.clone();
        sh.refuse_links
            .0
            .store(libc::EPERM, AtomicOrdering::Release);
        let asked = || sh.refuse_links.1.load(AtomicOrdering::Acquire);
        let none = Vec::<String>::new();
        let mut model = Model::new();
        let all: Vec<u32> = (0..6000).collect();
        // The first partitions, which a store of one piece would promote.
        assert_eq!(round(&mut db, &mut model, &all[..200], "first"), none);
        db.flush().unwrap_or_else(|e| panic!("{what}: {e}"));
        assert!(asked() > 0, "premise, {what}");
        assert_eq!(db.levels(), (1, 0), "{what}");
        assert_eq!(round(&mut db, &mut model, &all[200..], "first"), none);
        db.flush().unwrap_or_else(|e| panic!("{what}: {e}"));
        let parts = db.levels().0;
        assert!(parts >= 4 && db.levels().1 == 0, "{what}: {parts}");

        // Pieces past the last partition's end, which the landings would
        // promote: the plans merge them.
        let before = asked();
        for r in 0..12 {
            let keys: Vec<u32> = (6000 + r * 100..6100 + r * 100).collect();
            assert_eq!(round(&mut db, &mut model, &keys, "tail"), none, "{what}");
            scans_and_commits(&mut db, &what);
        }
        assert!(asked() > before, "premise, {what}");
        let pieces = db.levels().1;
        assert!(pieces < o.l0_trigger, "{what}: {pieces} pieces");

        // A piece above every partition's last key and below the next's
        // first, so that each range is one to promote.
        if !background {
            db.with_maint(|m| {
                m.r.opts.adaptive_shape = false;
                Ok(())
            })
            .unwrap();
            db.flush().unwrap();
            for k in 0..7200 {
                let mut k = key(k);
                k.push(b'x');
                let _op = db.op();
                let ends = db.segs().iter().any(|s| {
                    s.hi.as_ref().is_some_and(|h| {
                        let raw = s.raw();
                        let last = raw.key_at(raw.keys() - 1).unwrap().to_vec();
                        last < k && k < *h
                    })
                });
                drop(_op);
                if ends {
                    db.append(&k, b"between");
                    model.insert(k, vec![b"between".to_vec()]);
                }
            }
            db.commit().unwrap();
            db.seal().unwrap();
            db.settle().unwrap();
            db.with_maint(|m| {
                let _op = m.op();
                let due = m.merge_due(1, false).unwrap();
                assert!(due.len() >= 4, "premise: {} ranges", due.len());
                let (n, before) = (due.len(), asked());
                let rest = m.promote_ranges(due)?;
                assert_eq!((rest.len(), asked() - before), (n, 1), "left, and asked");
                Ok(())
            })
            .unwrap();
        }
        db.flush().unwrap_or_else(|e| panic!("{what}: {e}"));
        db.commit().unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(db.levels().1, 0, "{what}");
        assert_eq!(db.promotions(), (0, 0), "{what}");
        holds(&db, &model, &what);

        // Taken again, a link is what the next promotion is made by.
        sh.refuse_links.0.store(0, AtomicOrdering::Release);
        let keys: Vec<u32> = (8000..8100).collect();
        assert_eq!(round(&mut db, &mut model, &keys, "again"), none, "{what}");
        db.flush().unwrap();
        assert!(db.promotions().0 > 0, "{what}: no promotion made");
        holds(&db, &model, &what);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A piece above a partition whose merge is in flight waits for the
/// landing, though the merge took no piece of the range: the partition is
/// due by itself, one an older release left holding deleted keys
/// (`Seg::bare`). Promoted, the piece would close the partition's fence
/// under a new name, and the landing, which takes its inputs out of the
/// live set by name, would leave the partition beside its own rewrite.
/// Under one merge at a time, where a plan is made of every due range:
/// with room for more it leaves out those a merge holds (`plan_once`).
#[test]
fn a_piece_over_a_partition_a_merge_is_rewriting_is_not_promoted() {
    let d = crate::scratch::path("promote-flying");
    let _ = std::fs::remove_dir_all(&d);
    let o = Options {
        direct_ingest: false,
        publish_in_background: false,
        merge_plan_idle: false,
        partition_on_flush: false,
        merge_parallel: 1,
        l0_trigger: 1,
        ..Options::default()
    };
    let mut db = Db::create(&d, o.clone()).unwrap();
    db.write_as_older_release(true);
    let mut model = Model::new();
    for keys in [0..4, 4..40] {
        for k in keys.clone() {
            db.append(&key(k), b"v");
            model.insert(key(k), vec![b"v".to_vec()]);
        }
        for k in keys.skip(1).step_by(2).filter(|k| *k > 4) {
            db.delete(&key(k));
            model.remove(&key(k));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    }
    assert_eq!(db.levels(), (2, 0), "premise: the deletes promoted");
    db.close().unwrap();
    let mut db = Db::open(&d, o).unwrap();
    assert_eq!(db.bare_walks().1, 1, "premise: one bare partition");
    db.hold_merge_start(true);
    db.flush().unwrap();
    assert!(db.in_flight().1, "premise: the bare partition's merge");
    db.append(&key(40), b"tail");
    model.insert(key(40), vec![b"tail".to_vec()]);
    db.commit().unwrap();
    db.seal().unwrap();
    crate::bytes::wait_for("the seal's landing", || {
        if db.in_flight().0 {
            db.commit().unwrap();
        }
        !db.in_flight().0
    });
    let plans = db.with_maint(|m| m.maybe_compact_at(1));
    plans.unwrap();
    assert!(db.in_flight().1, "premise: the merge still held");
    assert_eq!(db.levels(), (2, 1), "the piece waits for the landing");
    // The merge's partition is found among the inputs in flight and the
    // other is not, and a plan beside a damaged input leaves it out.
    let found = db.with_maint(|m| {
        let parts: Vec<_> = m.segs().iter().filter(|s| s.level > 0).cloned().collect();
        let (bare, other): (Vec<_>, Vec<_>) = parts.iter().partition(|s| s.bare);
        let flying = m.in_flight_inputs();
        let found = (flying.has(&bare[0].name), flying.has(&other[0].name));
        m.refused.push((other[0].name.clone(), "damaged".into()));
        let due = vec![(bare[0].lo.clone(), bare[0].hi.clone())];
        let (due, _) = m.past_kept_out(due, 1, false);
        m.refused.pop();
        Ok((found, due.len()))
    });
    assert_eq!(found.unwrap(), ((true, false), 0));
    db.hold_merge_start(false);
    db.settle().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    holds(&db, &model, "after the landing");
    let segs = db.with_maint(|m| Ok(m.segs().to_vec())).unwrap();
    assert!(
        segs.iter().all(|s| s.level > 0)
            && segs.windows(2).all(|w| w[0].hi.as_ref() == Some(&w[1].lo)),
        "the partitions tile the keys: {:?}",
        live(&db)
    );
    drop((segs, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A segment under a cipher whose last key's read fails once, met by the
/// promotion that asks for it.
#[cfg(all(target_os = "linux", feature = "cipher"))]
mod a_last_key_that_does_not_read {
    use super::*;
    use crate::bytes::Bytes as _;

    const KEYS: u32 = 3000;

    /// A value of a kilobyte that does not compress.
    fn wide(k: u32) -> Vec<u8> {
        let mut x = (u64::from(k) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut v = Vec::with_capacity(1024);
        while v.len() < 1024 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            v.extend_from_slice(&x.to_le_bytes());
        }
        v
    }

    fn between() -> Vec<u8> {
        [key(KEYS / 2).as_slice(), b"x"].concat()
    }

    /// A store closed over one segment of `KEYS` keys, a partition or a
    /// piece, and with a piece of one key, `over`.
    fn store_over(tag: &str, level: usize, over: &[u8]) -> (PathBuf, Options) {
        let d = crate::scratch::path(&format!("promote-{tag}"));
        let _ = std::fs::remove_dir_all(&d);
        let o = Options {
            encryption: Encryption::Cipher(vault::tests::cipher(12)),
            direct_ingest: false,
            one_file: false,
            zpages: ZPages::Off,
            ..opts()
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        for k in 0..KEYS {
            db.append(&key(k), &wide(k));
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        if level > 0 {
            db.flush().unwrap();
        }
        db.append(over, b"over");
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        assert_eq!(db.levels(), (level, 2 - level), "premise");
        drop(db);
        (d, o)
    }

    /// The greatest segment of `db`, its chunk that holds what `at` finds
    /// in it given back by the cache, and the byte of its file inside that
    /// chunk. The chunk is waited for by its own state: one the evictor has
    /// only marked is read again as it was, and never from the file.
    fn out_of_cache(db: &Db, d: &Path, at: impl Fn(&Seg) -> usize) -> (PathBuf, u64) {
        let off = {
            let _op = db.op();
            let s = db.segs().iter().max_by_key(|s| s.blob.keys()).unwrap();
            let base = s.raw().source().slice_at(0, 1).unwrap().as_ptr() as usize;
            (at(s) - base) as u64
        };
        {
            let _op = db.op();
            for s in db.segs() {
                s.raw().source().advise_dontneed_range(0, usize::MAX);
            }
        }
        crate::bytes::wait_for("the chunk given back", || {
            let _op = db.op();
            let s = db.segs().iter().max_by_key(|s| s.blob.keys()).unwrap();
            s.raw().source().given_back(off)
        });
        let file = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap())
            .max_by_key(|e| e.metadata().unwrap().len())
            .unwrap()
            .path();
        (file, 4096 + off / 4080 * 4096 + 100)
    }

    fn last_key(s: &Seg) -> usize {
        let b = s.raw();
        b.key_at(b.keys() - 1).unwrap().as_ptr() as usize
    }

    fn flip((path, at): &(PathBuf, u64)) {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let mut b = [0u8];
        f.read_exact_at(&mut b, *at).unwrap();
        f.write_all_at(&[b[0] ^ 1], *at).unwrap();
    }

    fn holds(db: &Db, what: &str) {
        let one = |k: &[u8]| {
            let mut got = Vec::new();
            db.read_all(k, |v| got.push(v.to_vec())).unwrap();
            got
        };
        for k in 0..KEYS {
            assert!(one(&key(k)) == [wide(k)], "{what}: key {k}");
        }
        assert_eq!(one(&between()), [b"over".to_vec()], "{what}");
    }

    /// The range is left to the merge, which names nothing over a file
    /// that did not read: the store answers the failure, and opened again
    /// it holds every key. Taken for a segment with no key, the partition
    /// was closed below keys it held, and a piece laid over by the next one
    /// was promoted beside it.
    #[test]
    fn leaves_its_range_to_the_merge() {
        for (tag, level) in [("unread-floor", 1), ("unread-piece", 0)] {
            let (d, o) = store_over(tag, level, &between());
            let mut db = Db::open(&d, o.clone()).unwrap();
            let before = live(&db);
            let at = out_of_cache(&db, &d, last_key);
            flip(&at);
            // A promotion decided over it asks for its first link before the
            // store's failure is looked at.
            db.shared
                .refuse_links
                .0
                .store(libc::EIO, AtomicOrdering::Release);
            let e = db
                .flush()
                .expect_err("a flush over a file that did not read");
            let asked = db.shared.refuse_links.1.load(AtomicOrdering::Acquire);
            assert_eq!(asked, 0, "{tag}: a promotion was decided");
            let kept = db
                .read_all(b"key", |_| {})
                .expect_err("premise: the failure kept");
            assert!(
                kept.to_string().contains("failed its check"),
                "{tag}: {kept}, {e}"
            );
            assert_eq!(db.promotions().0, 0, "{tag}");
            assert_eq!(live(&db), before, "{tag}: the segments as they were");
            flip(&at);
            drop(db);
            let db = Db::open(&d, o).unwrap();
            holds(&db, tag);
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// A store whose cache keeps a failure names no promotion, one whose
    /// own keys all read among them, and takes back the names it linked.
    #[test]
    fn stops_every_promotion_after_it() {
        let (d, o) = store_over("unread-store", 1, &key(KEYS));
        let mut db = Db::open(&d, o).unwrap();
        assert_eq!(db.levels(), (1, 1), "premise: a piece to promote");
        let before = live(&db);
        let first_value = |s: &Seg| s.raw().source().slice_at(0, 1).unwrap().as_ptr() as usize;
        let mut at = out_of_cache(&db, &d, first_value);
        // The hundredth chunk: values, and no key.
        at.1 += 100 * 4096;
        flip(&at);
        for k in 0..KEYS {
            let _ = db.read_all(&key(k), |_| {});
        }
        assert!(
            db.read_all(b"key", |_| {}).is_err(),
            "premise: a failure kept"
        );
        flip(&at);
        assert!(
            db.cursor(&key(0), 1).next_value().is_err(),
            "a cursor's page after a failure kept"
        );
        db.with_maint(|m| {
            let _op = m.op();
            let due = m.merge_due(1, false).unwrap();
            assert_eq!(due.len(), 1, "premise: a range");
            m.promote_ranges(due).map(|_| ())
        })
        .unwrap();
        assert_eq!(db.promotions().0, 0);
        assert_eq!(live(&db), before);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The writer asks for the store's greatest key to know a write for one
    /// past every key: a last key that no longer reads is still counted, as
    /// it was learned (`Seg::last`), and no write below it is taken for one
    /// past every key.
    #[test]
    fn leaves_the_stores_greatest_key_known() {
        for shared in [false, true] {
            let (d, o) = store_over("unread-greatest", 1, &between());
            let mut db = Db::open(&d, o.clone()).unwrap();
            let at = out_of_cache(&db, &d, last_key);
            flip(&at);
            // The greatest known short of the store's, as a batch dropped
            // or a shared table frozen leaves it.
            db.max_key = key(1);
            let op = db.op();
            if shared {
                db.max_key_stale = true;
                db.max_key_short = true;
            } else {
                db.recount_max_key();
            }
            assert!(!db.nothing_at(&key(2)), "a key the store holds");
            assert_eq!(db.max_key, key(KEYS - 1));
            assert!(db.nothing_at(&key(KEYS)), "past every key");
            {
                let s = db.segs().iter().max_by_key(|s| s.blob.keys()).unwrap();
                assert!(s.last_key().is_err(), "premise: it does not read");
            }
            drop(op);
            flip(&at);
            drop(db);
            holds(&Db::open(&d, o).unwrap(), "unread-greatest");
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// So a write past every key goes on over it, however it is asked, and a
    /// put of a key the store holds replaces it.
    #[test]
    fn takes_the_writes_past_it() {
        type Write = fn(&mut Db, &[u8]);
        let append: Write = |db, k| db.append(k, b"past");
        let put: Write = |db, k| db.put(k, b"past");
        let batch: Write = |db, k| db.put_batch(&[(k, b"past")]);
        for (direct_ingest, direct_puts, write, replaces) in [
            (true, true, put, true),
            (true, true, batch, true),
            (true, true, append, false),
            (true, false, put, true),
            (true, false, batch, true),
            (false, true, put, true),
            (false, true, append, false),
        ] {
            let (d, o) = store_over("unread-past", 1, &between());
            let o = Options {
                direct_ingest,
                direct_puts,
                ..o
            };
            let mut db = Db::open(&d, o.clone()).unwrap();
            let at = out_of_cache(&db, &d, last_key);
            flip(&at);
            for k in [key(2), key(KEYS)] {
                db.max_key = key(1);
                db.max_key_stale = true;
                db.max_key_short = true;
                write(&mut db, &k);
                db.commit().unwrap();
            }
            assert!(db.max_key >= key(KEYS), "never short of a key it took");
            {
                let _op = db.op();
                let s = db.segs().iter().max_by_key(|s| s.blob.keys()).unwrap();
                assert!(s.last_key().is_err(), "premise: it does not read");
            }
            flip(&at);
            drop(db);
            let db = Db::open(&d, o).unwrap();
            let all = |k: &[u8]| {
                let mut got = Vec::new();
                db.read_all(k, |v| got.push(v.to_vec())).unwrap();
                got
            };
            let held = match replaces {
                true => vec![b"past".to_vec()],
                false => vec![wide(2), b"past".to_vec()],
            };
            assert!(all(&key(2)) == held, "a key the store held");
            assert_eq!(all(&key(KEYS)), [b"past".to_vec()], "past every key");
            assert!(all(&key(KEYS - 1)) == [wide(KEYS - 1)], "the last before");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A partition given back a range it had takes the name it had: with that
/// name still standing, its unlink having failed, the range is given back
/// all the same, and with a live segment's name at it nothing is removed.
#[test]
fn a_partition_takes_a_former_name_that_still_stands() {
    let d = crate::scratch::path("promote-former");
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        publish_in_background: false,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    piece(&mut db, 0);
    db.flush().unwrap();
    let [first] = &live(&db)[..] else {
        panic!("premise: one partition")
    };
    let first = first.clone();
    std::fs::hard_link(d.join(&first), d.join("aside")).unwrap();
    // Its fence closed below a second partition's keys: another name.
    db.with_maint(|m| {
        m.r.opts.join_partitions = false;
        Ok(())
    })
    .unwrap();
    piece(&mut db, 200);
    db.flush().unwrap();
    assert_eq!(db.levels(), (2, 0), "premise");
    assert!(!live(&db).contains(&first), "premise: renamed");
    std::fs::rename(d.join("aside"), d.join(&first)).unwrap();
    for k in 200..400 {
        db.delete(&key(k));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (2, 0), "premise: one of them empty");
    db.with_maint(|m| {
        m.r.opts.join_partitions = true;
        let _op = m.op();
        // A live segment's name is refused, and stands.
        let segs = live_of(m);
        assert!(m.link_name(&segs[0], &segs[1]).is_err());
        assert!(vault::exists(m.dir.join(&segs[1])));
        assert!(m.join_ranges(true)?);
        Ok(())
    })
    .unwrap();
    assert_eq!(
        live(&db),
        std::slice::from_ref(&first),
        "the range and the name it had"
    );
    assert_eq!(named(&d, false), live(&db));
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(db.scan(b"", 1000, |_, _| ()).unwrap(), 200);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Beside a load the last partition keeps its lower fence, at which the
/// load's pieces are cut: an empty range below it goes to the partition
/// below, and the last itself, empty, waits for a flush.
#[test]
fn the_last_partition_takes_and_gives_no_range_beside_a_load() {
    for emptied in [200..400, 400..600] {
        let d = crate::scratch::path(&format!("promote-last-{}", emptied.start));
        let _ = std::fs::remove_dir_all(&d);
        let opts = Options {
            publish_in_background: false,
            join_partitions: false,
            ..Options::default()
        };
        let mut db = Db::create(&d, opts).unwrap();
        for from in [0, 200, 400] {
            piece(&mut db, from);
            db.flush().unwrap();
        }
        for k in emptied.clone() {
            db.delete(&key(k));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert_eq!(db.levels(), (3, 0), "premise");
        let fences =
            |m: &Maint| -> Vec<Vec<u8>> { m.segs().iter().map(|s| s.lo.clone()).collect() };
        db.with_maint(|m| {
            m.r.opts.join_partitions = true;
            let _op = m.op();
            let (before, bytes) = (fences(m), m.opts.seal_bytes);
            // No partition of the three is small, so that none is merged.
            m.r.opts.seal_bytes = 1;
            let given = m.join_ranges(false)?;
            let last = emptied.start == 400;
            assert_eq!(given, !last);
            let kept = if last { vec![0, 1, 2] } else { vec![0, 2] };
            let want: Vec<Vec<u8>> = kept.iter().map(|&i| before[i].clone()).collect();
            assert_eq!(fences(m), want, "beside a load");
            assert_eq!(m.join_ranges(true)?, last);
            assert_eq!(m.segs().len(), 2, "at a flush");
            m.r.opts.seal_bytes = bytes;
            Ok(())
        })
        .unwrap();
        assert_eq!(db.scan(b"", 1000, |_, _| ()).unwrap(), 400);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The live segments' names, in the live order.
fn live_of(m: &Maint) -> Vec<String> {
    m.segs().iter().map(|s| s.name.clone()).collect()
}

/// The partitions a store's deletes left empty go to a neighbour by links,
/// or are made one by a merge where the filesystem takes none; a link that
/// fails fails no flush, leaves every partition as it was and is not asked
/// for again at once, and the next flush gives the ranges.
#[test]
fn empty_partitions_are_made_one_whatever_their_links_answer() {
    for (code, all) in [0, libc::EPERM, libc::EIO]
        .into_iter()
        .flat_map(|c| [(c, true), (c, false)])
    {
        let what = format!("links answer {code}, all emptied {all}");
        let d = crate::scratch::path(&format!("promote-empties-{code}-{all}"));
        let _ = std::fs::remove_dir_all(&d);
        let mut db = Db::create(
            &d,
            Options {
                publish_in_background: false,
                direct_ingest: false,
                partition_bytes: Some(16 << 10),
                ..Options::default()
            },
        )
        .unwrap();
        for k in 0..6000 {
            db.append(&key(k), b"v");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(db.levels().0 >= 4, "premise, {what}");
        // All of it, or the middle, with keys left on either side.
        let gone = if all { 0..6000 } else { 1000..5000 };
        for k in gone.clone() {
            db.delete(&key(k));
        }
        db.commit().unwrap();
        let sh = db.shared.clone();
        let asked = || sh.refuse_links.1.load(AtomicOrdering::Acquire);
        sh.refuse_links.0.store(code, AtomicOrdering::Release);
        let flushed = db.flush();
        assert_eq!(asked() > 0, code != 0, "premise, {what}");
        flushed.unwrap_or_else(|e| panic!("{what}: {e}"));
        if code == libc::EIO {
            assert!(db.levels().0 >= 4, "{what}: {:?}", db.levels());
            assert_eq!(live(&db), named(&d, false), "{what}");
            let before = asked();
            db.with_maint(|m| {
                let _op = m.op();
                assert!(!m.join_ranges(true)?, "{what}: joined");
                Ok(())
            })
            .unwrap();
            assert_eq!(asked(), before, "{what}: asked again at once");
            sh.refuse_links.0.store(0, AtomicOrdering::Release);
            db.flush().unwrap();
        }
        assert_eq!(live(&db), named(&d, false), "{what}");
        {
            let _op = db.op();
            let empty = db.segs().iter().filter(|s| s.blob.keys() == 0).count();
            let left = usize::from(all || code == libc::EPERM);
            assert_eq!(empty, left, "{what}: {:?}", live(&db));
            let ends = |s: &Seg| (s.lo.clone(), s.hi.clone());
            let segs: Vec<Fence> = db.segs().iter().map(|s| ends(s)).collect();
            assert!(segs[0].0.is_empty() && segs[segs.len() - 1].1.is_none());
            for w in segs.windows(2) {
                assert_eq!(w[0].1.as_ref(), Some(&w[1].0), "{what}: a hole");
            }
        }
        let left = db.scan(b"", 6001, |_, _| ()).unwrap();
        assert_eq!(left, 6000 - gone.len(), "{what}");
        db.append(&key(3009), b"n");
        db.commit().unwrap();
        db.flush().unwrap();
        drop(db);
        let db = Db::open(&d, Options::default()).unwrap();
        let mut got = Vec::new();
        db.read_all(&key(3009), |v| got.push(v.to_vec())).unwrap();
        assert_eq!(got, [b"n"], "{what}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Every file of `from`, copied to `to`.
fn copy_files(from: &Path, to: &Path) {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    for n in vault::names(from).unwrap() {
        // In one file a table's name is a row, and no file of the directory.
        if from.join(&n).exists() {
            std::fs::copy(from.join(&n), to.join(&n)).unwrap();
        }
    }
}

/// The files of `d` and their bytes.
fn files(d: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let read = |e: std::fs::DirEntry| {
        let name = e.file_name().into_string().unwrap();
        (name, std::fs::read(e.path()).unwrap())
    };
    let all = std::fs::read_dir(d).unwrap();
    all.map(|e| read(e.unwrap())).collect()
}

/// A run of ordered ingest that closed with its temp name behind no barrier,
/// and a power cut that kept the later of its two names, its piece's: the open
/// takes the run by it, as it takes one by its temp name, with what stands
/// before the run and after it. An open that refuses the store for something
/// else leaves the names as they were, and one that fell back past a slot it
/// could not read, which may have named the piece, refuses the store.
#[test]
fn a_run_left_only_its_pieces_name_is_taken_by_it() {
    let synced = [SyncPolicy::EveryN(u32::MAX), SyncPolicy::Explicit];
    let shapes = [(false, false), (true, false), (false, true), (true, true)];
    for (i, (below, above)) in shapes.into_iter().enumerate() {
        for one_file in [false, true] {
            let sync = synced[i % 2];
            let what = format!("below {below}, above {above}, one file {one_file}, {sync:?}");
            let d = crate::scratch::path(&format!("promote-lost-{i}-{one_file}"));
            let c = crate::scratch::path(&format!("promote-lost-{i}-{one_file}-cut"));
            let _ = std::fs::remove_dir_all(&d);
            let o = Options {
                one_file,
                sync,
                publish_in_background: false,
                partition_on_flush: false,
                drain_names_partition: false,
                flush_schedules: false,
                ..Options::default()
            };
            let mut db = Db::create(&d, o.clone()).unwrap();
            let mut keys = 0;
            let mut run = |db: &mut Db| {
                for k in keys..keys + 200 {
                    db.append(&key(k), b"v");
                    if k % 100 == 99 {
                        db.commit().unwrap();
                    }
                }
                keys += 200;
            };
            if below {
                run(&mut db);
                db.flush().unwrap();
                db.settle().unwrap();
            }
            let before = named(&d, false);
            run(&mut db);
            db.hold_seal_durable(true);
            db.seal().unwrap();
            let new = || {
                let mut names = named(&d, false);
                names.retain(|n| !before.contains(n));
                names
            };
            crate::bytes::wait_for("the piece's name", || !new().is_empty());
            if above {
                run(&mut db);
            }
            // What a kill leaves of the run above: every commit under a policy
            // that writes each as it returns, and none of a held log's, which
            // are short of a write piece (`Options::held_runs_whole`).
            let held = above && sync == SyncPolicy::Explicit;
            let left = if held { keys - 200 } else { keys };
            assert_eq!(
                db.run_written_and_held().is_some_and(|(_, held)| held > 0),
                held,
                "{what}, premise: what the run holds"
            );
            let piece = new().remove(0);
            // Its ordered index written, so that nothing of the directory
            // moves under the copy, and in the copy as the cut may leave it:
            // half of it, under its temp name.
            let index = Db::ord_name_for(&piece).unwrap();
            if !one_file {
                crate::bytes::wait_for("the piece's index", || d.join(&index).exists());
            }
            copy_files(&d, &c);
            if !one_file {
                let half = std::fs::read(c.join(&index)).unwrap();
                std::fs::write(c.join(format!("{index}.tmp")), &half[..half.len() / 2]).unwrap();
                std::fs::remove_file(c.join(&index)).unwrap();
            }
            db.hold_seal_durable(false);
            db.settle().unwrap();
            let opens = |c: &Path, how: &str| {
                for again in [false, true] {
                    let db = Db::open(c, o.clone())
                        .unwrap_or_else(|e| panic!("{what}, {how}, again {again}: {e}"));
                    let mut got = Vec::new();
                    db.scan(b"", usize::MAX, |k, v| {
                        got.push((k.to_vec(), v.to_vec()));
                    })
                    .unwrap();
                    let want = (0..left).map(|k| (key(k), b"v".to_vec()));
                    let n = got.len();
                    assert!(
                        got.into_iter().eq(want),
                        "{what}, {how}, again {again}: {n}"
                    );
                    db.crash();
                }
            };
            // The power cut's.
            let tmp = Db::direct_tmp(&c, Db::name_id(&piece).unwrap());
            std::fs::remove_file(&tmp).expect("premise: the run has both names");
            assert!(c.join(&piece).exists(), "{what}, premise: {piece} a file");
            let cut = files(&c);
            // Off Linux, where the kernel keeps the pages of every file, the
            // temp names, which are nobody's, go ahead of the last refusals
            // (`vault::remove_temps`).
            let found = || {
                let mut found = files(&c);
                if cfg!(not(target_os = "linux")) {
                    found.retain(|n, _| !n.ends_with(".oidx.tmp"));
                }
                found
            };
            let refused = |words: &str| {
                let was = found();
                let e = Db::open(&c, o.clone()).err().expect(words).to_string();
                assert!(e.contains(words), "{what}: {e}");
                assert!(found() == was, "{what}: a refusal changed the store");
            };
            if below && !one_file {
                // A segment the slot names, cut short.
                let bytes = &cut[&before[0]];
                std::fs::write(c.join(&before[0]), &bytes[..bytes.len() / 2]).unwrap();
                refused("it is truncated");
                std::fs::write(c.join(&before[0]), bytes).unwrap();
            }
            opens(&c, "cut");
            // The piece landed, its run's temp name retired, and the slot
            // that names it damaged.
            db.crash();
            if !one_file {
                copy_files(&d, &c);
                assert!(!tmp.exists(), "{what}, premise: the temp name retired");
                let (slots, _) = manifest_read_all(&c).unwrap();
                assert!(slots[0].names.contains(&piece), "{what}, premise: named");
                let at = c.join(MANIFEST_SLOTS[slots[0].slot]);
                let whole = std::fs::read(&at).unwrap();
                let mut bad = whole.clone();
                bad.iter_mut().take(64).for_each(|b| *b ^= 0x5a);
                std::fs::write(&at, bad).unwrap();
                refused("holds keys nothing the slot names holds");
                std::fs::write(&at, whole).unwrap();
                opens(&c, "slot put back");
            }
            for d in [&d, &c] {
                let _ = std::fs::remove_dir_all(d);
            }
        }
    }
}
