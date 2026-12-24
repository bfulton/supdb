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
        let d = std::env::temp_dir().join(format!(
            "supdb-next-promote-{tag}-{parts}-{pieces}-{fails:?}-{}",
            std::process::id()
        ));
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
        let d = std::env::temp_dir().join(format!(
            "supdb-next-promote-slot-{newest}-{}",
            std::process::id()
        ));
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

/// The scans that make a plan of the segment work's, and a commit after
/// each.
fn scans_and_commits(db: &mut Db, what: &str) {
    for i in 0..3 {
        let plans = |db: &Db| db.shared.seal_counts.plans.load(AtomicOrdering::Relaxed);
        let made = plans(db);
        db.scan(b"", 10, |_, _| ()).unwrap();
        // And what a point read of a store of pieces leaves for the look
        // that shapes it (`count_unshaped`).
        SealCounts::add(&db.shared.seal_counts.unshaped, 1);
        db.shared.unshaped_wake.store(true, AtomicOrdering::Release);
        if db.opts.publish_in_background {
            crate::bytes::wait_for("the plan a scan makes", || plans(db) > made);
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
            let d = std::env::temp_dir().join(format!(
                "supdb-next-promote-alone-{fails:?}-{background}-{}",
                std::process::id()
            ));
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
            let d = std::env::temp_dir().join(format!(
                "supdb-next-promote-first-{fails:?}-{partitions}-{}",
                std::process::id()
            ));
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
            let d = std::env::temp_dir().join(format!(
                "supdb-next-promote-room-{partitioned}-{code}-{}",
                std::process::id()
            ));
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
    let d = std::env::temp_dir().join(format!("supdb-next-copy-name-{}", std::process::id()));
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
        let d = std::env::temp_dir().join(format!(
            "supdb-next-promote-nolinks-{background}-{}",
            std::process::id()
        ));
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
    let d = std::env::temp_dir().join(format!("supdb-next-promote-flying-{}", std::process::id()));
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

/// A partition given back a range it had takes the name it had: with that
/// name still standing, its unlink having failed, the range is given back
/// all the same, and with a live segment's name at it nothing is removed.
#[test]
fn a_partition_takes_a_former_name_that_still_stands() {
    let d = std::env::temp_dir().join(format!("supdb-next-promote-former-{}", std::process::id()));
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
        let d = std::env::temp_dir().join(format!(
            "supdb-next-promote-last-{}-{}",
            emptied.start,
            std::process::id()
        ));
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
        let d = std::env::temp_dir().join(format!(
            "supdb-next-promote-empties-{code}-{all}-{}",
            std::process::id()
        ));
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
