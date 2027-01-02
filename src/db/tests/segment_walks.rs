use super::*;
use crate::blob::KEYS_ASKED;
use reader_forms::{BLOCKS_TABLED, DIRTY_ASKED};
use std::collections::BTreeMap;

/// The blobs `f` asked for their keys on this thread.
fn keys_asked(f: impl FnOnce()) -> u64 {
    let before = KEYS_ASKED.with(|n| n.get());
    f();
    KEYS_ASKED.with(|n| n.get()) - before
}

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:07}").into_bytes()
}

/// `f` of the state, inside an operation of the writer's.
fn in_op<T>(db: &Db, f: impl FnOnce(&State) -> T) -> T {
    let op = db.op();
    let out = f(db.r.state());
    drop(op);
    out
}

/// A store flushed into partitions, `least` of them or more, and its keys.
fn partitioned(name: &str, least: usize, opts: Options) -> (Db, std::path::PathBuf, u32) {
    let (mut db, d) = empty(name, opts);
    let keys = fill(&mut db, least);
    (db, d, keys)
}

fn empty(name: &str, opts: Options) -> (Db, std::path::PathBuf) {
    let d = crate::scratch::path(&format!("walks-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    crate::db::vault::leave_unsynced(&d);
    let opts = Options {
        partition_bytes: Some(4 << 10),
        ..opts
    };
    (Db::create(&d, opts).unwrap(), d)
}

/// What `partitioned` puts in its store.
fn fill(db: &mut Db, least: usize) -> u32 {
    let keys = least as u32 * 1100;
    for k in 0..keys {
        db.put(&key(k), b"value-of-a-few-bytes");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let parts = in_op(db, |st| st.parts);
    assert!(parts >= least, "premise: {parts} partitions of {least}");
    keys
}

/// A commit, a scan through a handle and the writer's own ask no more
/// segments for their keys in a store of many partitions than in one of
/// few: what the partitions come to is the state's (`State::part_totals`).
#[test]
fn a_commit_and_a_scan_do_not_add_up_the_partitions() {
    let asked = |parts: usize, upkeep: Upkeep, zpages: ZPages| {
        let opts = Options {
            upkeep,
            zpages,
            ..Options::default()
        };
        let (mut db, d, keys) = partitioned(&format!("commit-{parts}"), parts, opts);
        in_op(&db, |st| {
            assert_eq!(st.part_totals.keys, keys as usize);
            let blocks: usize = st.segs[..st.parts].iter().map(|s| s.blocks()).sum();
            assert_eq!(st.part_totals.blocks, blocks);
        });
        let h = db.reader().unwrap();
        let scan = |r: &Reader, at: u32| {
            let mut n = 0;
            r.scan(&key(at), 10, |_, _| n += 1).unwrap();
            assert_eq!(n, 10);
        };
        // Once unmeasured: a first commit and a first scan make what the
        // later ones find made.
        db.put(&key(3), b"again");
        db.commit().unwrap();
        scan(&h, 5);
        scan(&db, 5);
        let pruned = keys_asked(|| in_op(&db, |_| db.prune_settle_built()));
        assert_eq!(pruned, 0, "a prune of the forms' list");
        // The least of several: a state's tables are made once, by some of
        // the commits after it, a partition each.
        let mut least = [u64::MAX; 3];
        for i in 0..32 {
            let commit = keys_asked(|| {
                db.put(&key(3 + i), b"again");
                db.commit().unwrap();
            });
            let handle = keys_asked(|| scan(&h, 5));
            let own = keys_asked(|| scan(&db, 5));
            for (m, n) in least.iter_mut().zip([commit, handle, own]) {
                *m = n.min(*m);
            }
        }
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        least
    };
    // The upkeep on its own thread, and on this one, whose pass is counted.
    for upkeep in [Upkeep::Background(1), Upkeep::Inline] {
        for zpages in [Options::default().zpages, ZPages::Always] {
            let (few, many) = (asked(4, upkeep, zpages), asked(64, upkeep, zpages));
            for (few, many) in few.into_iter().zip(many) {
                assert!(
                    many <= few + 8,
                    "{upkeep:?}, {zpages:?}: {many} segments, {few} of few"
                );
            }
        }
    }
}

/// A freeze, the undo of one and a live table replaced walk the partitions
/// once each, for the empty table of forms their state is made with
/// (`Reader::forms_for`): what the partitions come to is the state's before.
#[test]
fn a_state_with_another_live_table_does_not_add_up_the_partitions() {
    let opts = Options {
        upkeep: Upkeep::Inline,
        // Short of memory, a freeze reads the tables' room, which asks the
        // partitions what the next merge holds of them.
        seal_room: false,
        ..Options::default()
    };
    let (mut db, d, keys) = partitioned("tables", 16, opts);
    let op = db.op();
    let mut table = None;
    let freeze = keys_asked(|| table = Some(db.freeze().unwrap()));
    let table = table.unwrap();
    assert_eq!(in_op(&db, |st| st.frozen.len()), 1, "premise: a freeze");
    let undone = keys_asked(|| db.unfreeze(&table));
    assert_eq!(in_op(&db, |st| st.frozen.len()), 0, "premise: undone");
    let fresh = std::sync::Arc::new(db.fresh_table().unwrap());
    let replaced = keys_asked(|| db.set_mem_with(fresh.clone(), false));
    drop(op);
    let once = in_op(&db, |st| {
        assert!(std::sync::Arc::ptr_eq(&st.mem, &fresh), "premise: replaced");
        assert_eq!(st.part_totals.keys, keys as usize);
        let once = keys_asked(|| drop(Reader::forms_for(&st.segs)));
        assert!(once >= st.parts as u64, "premise: a walk asks each");
        once
    });
    assert_eq!([freeze, undone, replaced], [once; 3]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What the state says of its partitions and their pieces, and the walks
/// that find a partition's pieces, against every pair of the two asked.
pub(super) fn found_right(st: &State) {
    let (parts, l0) = st.segs.split_at(st.parts);
    assert!(!l0.is_empty(), "premise: pieces");
    assert_eq!(
        st.part_totals.keys,
        parts.iter().map(|p| p.blob.keys()).sum::<usize>()
    );
    assert_eq!(
        st.part_totals.blocks,
        parts.iter().map(|p| p.blocks()).sum::<usize>()
    );
    let met: Vec<Vec<usize>> = pieces_met(parts, l0)
        .iter()
        .map(Iterator::collect)
        .collect();
    assert_eq!(met.len(), parts.len());
    for (at, p) in parts.iter().enumerate() {
        let over: Vec<usize> = (0..l0.len())
            .filter(|&j| fences_overlap(&l0[j].lo, &l0[j].hi, &p.lo, &p.hi))
            .collect();
        assert_eq!(met[at], over);
        assert_eq!(st.pieces_met_at(at).collect::<Vec<_>>(), over);
        let names = |of: Vec<&std::sync::Arc<Seg>>| -> Vec<String> {
            of.into_iter().map(|s| s.name.clone()).collect()
        };
        let over = names(over.iter().map(|&j| &l0[j]).collect());
        assert_eq!(names(st.pieces_placed(at).iter().collect()), over);
        assert_eq!(names(st.pieces_over(st.parts, at).iter().collect()), over);
        assert_eq!(st.place_of(p), Some(at));
    }
    assert_eq!(st.place_of(&l0[0]), None, "a piece is no partition");
}

/// The fences this thread's searches of segments read while `f` runs.
fn fences_read(f: impl FnOnce()) -> u64 {
    let before = FENCES_READ.with(|n| n.get());
    f();
    FENCES_READ.with(|n| n.get()) - before
}

/// What a landing takes of the pieces' bounds, what the writer's tables
/// take at the first scan after it, and what a merge would reserve read
/// fences by the partitions and the pieces, and not by the one times the
/// other: a store four times as large reads four times the fences and
/// the depth of a search more, where the product is sixteen times.
#[test]
fn the_pieces_of_every_partition_are_found_in_one_walk() {
    let read = |least: usize| {
        let opts = Options {
            publish_in_background: false,
            upkeep: Upkeep::Inline,
            l0_trigger: 1000,
            zpages: ZPages::Off,
            ..Options::default()
        };
        let (mut db, d, keys) = partitioned(&format!("pieces-{least}"), least, opts);
        let scan = |db: &Db| {
            let mut n = 0;
            db.scan(b"", usize::MAX, |_, _| n += 1).unwrap();
            assert_eq!(n, keys);
        };
        scan(&db);
        let mut rebase = 0;
        for round in 0..4u32 {
            for k in (round..keys).step_by(30) {
                db.put(&key(k), b"again");
            }
            db.commit().unwrap();
            scan(&db);
            db.seal().unwrap();
            db.settle().unwrap();
            rebase = fences_read(|| scan(&db));
        }
        let (parts, pieces) = in_op(&db, |st| (st.parts, st.segs.len() - st.parts));
        assert!(pieces >= 3 * parts, "premise: {pieces} over {parts}");
        in_op(&db, found_right);
        let (bounds, reserve) = in_op(&db, |st| {
            let walks = AtomicU64::new(0);
            let asks = &db.shared.asks;
            let bounds = fences_read(|| {
                let all = bound_pieces_of(&st.segs, None, (false, asks), &walks, &db.r, &|| false);
                assert!(all.unwrap());
            });
            let mut most = 0;
            for p in &st.segs[..parts] {
                let over = st.segs[parts..]
                    .iter()
                    .filter(|q| fences_overlap(&q.lo, &q.hi, &p.lo, &p.hi));
                let met: usize = over.map(|q| q.blob.keys()).sum();
                most = most.max(p.blob.keys() + met);
            }
            let mut reserved = 0;
            let reserve = fences_read(|| reserved = merge_reserve(&st.segs, 0, 1));
            let each = (FENCE_MAX + std::mem::size_of::<usize>()) as u64;
            assert_eq!(reserved, most as u64 * each);
            (bounds, reserve)
        });
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        ((parts + pieces) as u64, [rebase, bounds, reserve])
    };
    let ((few_n, few), (many_n, many)) = (read(16), read(64));
    for (few, many) in few.into_iter().zip(many) {
        assert!(few > 0, "premise: the fences are read");
        assert!(many * few_n < 2 * few * many_n, "{many} fences, {few}");
    }
}

/// A landing's walks of its pieces' bounds end where nobody is left to read
/// them, asked ahead of each (`Maint::bounds_unread`): what one waited for may
/// have had the forms given up that the rest were for.
#[test]
fn a_landings_walks_end_where_nobody_is_left_to_read_them() {
    let opts = Options {
        publish_in_background: false,
        l0_trigger: 1000,
        zpages: ZPages::Off,
        ..Options::default()
    };
    let (mut db, d, keys) = partitioned("bounds-unread", 3, opts);
    for k in (0..keys).step_by(30) {
        db.put(&key(k), b"again");
    }
    db.commit().unwrap();
    // No scan has come, so its landing leaves the piece with no bounds.
    db.seal().unwrap();
    db.settle().unwrap();
    in_op(&db, |st| {
        let (parts, pieces) = st.segs.split_at(st.parts);
        let met = || {
            let over = |p: &Seg, q: &Seg| fences_overlap(&q.lo, &q.hi, &p.lo, &p.hi);
            let pairs = parts
                .iter()
                .flat_map(|p| pieces.iter().map(move |q| (p, q)));
            pairs.filter(move |(p, q)| over(p, q))
        };
        let bounded = || {
            met()
                .filter(|(p, q)| q.bounds.get(p.blob.id()).is_some())
                .count()
        };
        assert!(met().count() > 2 && bounded() == 0, "premise");
        let (walks, asked) = (AtomicU64::new(0), std::cell::Cell::new(0));
        let walked = |unread: &dyn Fn() -> bool| {
            bound_pieces_of(
                &st.segs,
                None,
                db.r.bounds_by_heads(),
                &walks,
                &db.r,
                unread,
            )
            .unwrap()
        };
        let one = || asked.replace(asked.get() + 1) > 0;
        assert!(!walked(&one), "the rest are left");
        let made = || walks.load(AtomicOrdering::Relaxed) as usize;
        assert_eq!((made(), bounded(), asked.get()), (1, 1, 2));
        assert!(walked(&|| false));
        assert_eq!((made(), bounded()), (met().count(), met().count()));
    });
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A merge's landing binds each piece to the partitions it meets and to no
/// other, whichever range the merge rewrote: a piece that landed while it ran
/// has its bounds against the output before a reader comes, and one over
/// another range is given none that no reader asks for, however many merges
/// land beside it.
#[test]
fn a_merges_landing_binds_a_piece_to_the_partitions_it_meets_alone() {
    let opts = Options {
        publish_in_background: false,
        l0_trigger: 2,
        zpages: ZPages::Off,
        ..Options::default()
    };
    let (mut db, d, _) = partitioned("merge-binds", 4, opts);
    let h = db.reader().unwrap();
    // A piece of one key, landed near a scan, which a landing's bounds are for.
    let piece = |db: &mut Db, k: &[u8]| {
        h.scan(b"", 1, |_, _| ()).unwrap();
        db.put(k, b"again");
        db.commit().unwrap();
        db.seal().unwrap();
        crate::bytes::wait_for("the seal's landing", || {
            db.commit().unwrap();
            !db.in_flight().0
        });
    };
    let bound = |db: &Db, after: &str| {
        in_op(db, |st| {
            let (parts, pieces) = st.segs.split_at(st.parts);
            for p in parts {
                for q in pieces {
                    let met = fences_overlap(&q.lo, &q.hi, &p.lo, &p.hi);
                    let has = q.bounds.get(p.blob.id()).is_some();
                    assert_eq!(has, met, "after {after}: {} against {}", q.name, p.name);
                }
            }
            pieces.len()
        })
    };
    piece(&mut db, &key(0));
    assert_eq!(bound(&db, "a seal"), 1, "premise: one piece");
    let ranges = in_op(&db, |st| {
        [st.parts - 1, st.parts / 2, 1].map(|at| st.segs[at].lo.clone())
    });
    let merges = |db: &Db| {
        let merges = &db.shared.seal_counts.merges;
        merges.load(AtomicOrdering::Relaxed)
    };
    for (i, k) in ranges.iter().enumerate() {
        let before = merges(&db);
        db.hold_merge_landing(true);
        piece(&mut db, k);
        piece(&mut db, k);
        crate::bytes::wait_for("the merge", || db.merge_waits_at_landing());
        // One the merge has no part in, which stands past its landing.
        piece(&mut db, k);
        db.hold_merge_landing(false);
        db.settle().unwrap();
        assert_eq!(merges(&db), before + 1, "premise: a merge landed");
        assert_eq!(bound(&db, "a merge"), 2 + i, "premise: its piece stands");
    }
    in_op(&db, |st| {
        let first = &st.segs[st.parts];
        assert!(first.lo.is_empty(), "premise: the first range's piece");
        let mut held = 0;
        first.bounds.each(|_| held += 1);
        assert_eq!(held, 1, "the bounds it holds");
    });
    drop((h, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// Whether the look after a scan planned.
fn planned(db: &mut Db) -> bool {
    db.scan(b"", 10, |_, _| ()).unwrap();
    let made = |db: &Db| db.shared.seal_counts.plans.load(AtomicOrdering::Relaxed);
    let kept = |db: &Db| {
        db.shared
            .seal_counts
            .plans_kept
            .load(AtomicOrdering::Relaxed)
    };
    let (m, k) = (made(db), kept(db));
    db.with_maint(|m| {
        m.idle_plan();
        Ok(())
    })
    .unwrap();
    let (m, k) = (made(db) - m, kept(db) - k);
    assert_eq!(m + k, 1, "one look, planned or not");
    m == 1
}

/// A scan over a store whose last idle plan started nothing makes no
/// other, until a publish changes the store or a failed merge's inputs are
/// due again.
#[test]
fn an_idle_plan_that_found_nothing_is_not_made_again() {
    let opts = Options {
        publish_in_background: false,
        l0_trigger: 1000,
        ..Options::default()
    };
    let (mut db, d, _) = partitioned("idle", 4, opts);
    assert!(planned(&mut db), "the first look plans");
    assert!(!planned(&mut db), "and the next has nothing new to find");
    assert!(!planned(&mut db));
    db.put(&key(1), b"again");
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(planned(&mut db), "a landing is a store not looked at");
    assert!(!planned(&mut db));
    // A failed merge's inputs, kept out for a while and then due.
    db.with_maint(|m| {
        let inputs = vec![m.segs()[0].name.clone()];
        m.not_yet_again(inputs, false);
        m.failing[0].until = std::time::Instant::now() + std::time::Duration::from_secs(3600);
        Ok(())
    })
    .unwrap();
    assert!(!planned(&mut db), "kept out still");
    db.with_maint(|m| {
        m.failing[0].until = std::time::Instant::now();
        Ok(())
    })
    .unwrap();
    assert!(planned(&mut db), "due again");
    assert!(!planned(&mut db), "and looked at");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Nor is a plan that started a merge, or was refused a thread for one,
/// taken for one that found nothing, and a merge that is joined and fails,
/// which publishes nothing, leaves its ranges to the next.
#[test]
fn an_idle_plan_is_made_again_past_a_refused_thread_and_a_failed_merge() {
    let opts = Options {
        publish_in_background: false,
        l0_trigger: 2,
        ..Options::default()
    };
    let (mut db, d, _) = partitioned("idle-refused", 4, opts);
    let refuse = |db: &Db| {
        db.shared
            .refuse_threads
            .fetch_or(REFUSE_MERGE, AtomicOrdering::Release)
    };
    for _ in 0..2 {
        db.put(&key(1), b"again");
        db.commit().unwrap();
        refuse(&db);
        db.seal().unwrap();
        crate::bytes::wait_for("the seal's landing", || {
            db.commit().unwrap();
            !db.in_flight().0
        });
    }
    let flying = |db: &mut Db| db.with_maint(|m| Ok(m.compacting.len())).unwrap();
    assert_eq!(db.levels().1, 2, "premise: a range due");
    assert_eq!(flying(&mut db), 0, "premise: its merge refused a thread");
    refuse(&db);
    assert!(planned(&mut db));
    assert_eq!(flying(&mut db), 0, "premise: refused again");
    // In flight until it is failed: the plan that starts a merge looks again,
    // and joins one that has ended.
    db.hold_merge_landing(true);
    assert!(planned(&mut db), "due still");
    assert_eq!(flying(&mut db), 1, "and started");
    assert!(planned(&mut db), "the store with a merge in flight");
    assert!(!planned(&mut db), "looked at");
    db.hold_merge_landing(false);
    let failed = db.with_maint(|m| {
        let fails = thread_named("supdb-merge")
            .spawn(|| Err(err("the merge failed (injected)")))
            .unwrap();
        let made = std::mem::replace(&mut m.compacting[0].handle, fails);
        made.join().unwrap()?;
        let gen = m.state().gen;
        let failed = m.join_merge(0);
        assert_eq!(m.state().gen, gen, "premise: nothing published");
        Ok(failed)
    });
    assert!(failed.unwrap().is_err(), "premise: the merge failed");
    assert!(planned(&mut db), "its ranges are in no merge");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// `n` read on this thread over `f`.
fn over(n: &'static std::thread::LocalKey<std::cell::Cell<u64>>, f: impl FnOnce()) -> u64 {
    let before = n.with(|n| n.get());
    f();
    n.with(|n| n.get()) - before
}

/// A commit of one write publishes the form it changed by the blocks that
/// were marked, and asks no other block of the store for its mark.
#[test]
fn a_publish_of_the_forms_goes_over_the_blocks_marked() {
    let asked = |parts: usize| {
        let opts = Options {
            upkeep: Upkeep::Inline,
            zpages: ZPages::Off,
            ..Options::default()
        };
        let (mut db, d, keys) = partitioned(&format!("marks-{parts}"), parts, opts);
        let h = db.reader().unwrap();
        for r in [&h, &*db] {
            let mut n = 0;
            r.scan(b"", usize::MAX, |_, _| n += 1).unwrap();
            assert_eq!(n, keys);
        }
        let mut most = 0;
        for i in 0..16 {
            most = most.max(over(&DIRTY_ASKED, || {
                db.put(&key(3 + i), b"again");
                db.commit().unwrap();
            }));
        }
        let mut n = 0;
        h.scan(&key(0), 30, |_, v| n += (v == b"again") as u32)
            .unwrap();
        assert_eq!(n, 16, "the handle reads what was published");
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        most
    };
    let (few, many) = (asked(4), asked(64));
    assert!(few > 0, "premise: a commit publishes a form");
    assert!(many <= few + 4, "{many} blocks asked, {few} of few");
}

/// An operation's end beside a scan that goes on reads none of what was
/// replaced since the scan began: there is nothing there to free. What a
/// cursor holds is what stood when it was made, and no more waits for it.
#[test]
fn an_operation_beside_a_long_scan_reads_none_of_the_replaced_states() {
    let opts = Options {
        upkeep: Upkeep::Inline,
        publish_in_background: false,
        l0_trigger: 1000,
        zpages: ZPages::Off,
        ..Options::default()
    };
    let publish = |db: &mut Db| {
        for i in 0..20 {
            db.put(&key(i), b"again");
            db.commit().unwrap();
            db.seal().unwrap();
            db.settle().unwrap();
        }
        // The first end after a publish may look for the pin once.
        db.put(&key(3), b"again");
        db.shared.retired.len()
    };
    let ops = |db: &mut Db| {
        over(&SWEPT_READ, || {
            for i in 0..50 {
                db.put(&key(i), b"again");
            }
            assert!(db.count(&key(3)).unwrap() > 0);
        })
    };
    let (mut db, d, _) = partitioned("standing", 2, opts);
    let h = db.reader().unwrap();
    let mut held = Vec::new();
    let mut n = 0;
    h.scan(b"", 100, |_, _| {
        n += 1;
        if n == 10 || n == 20 {
            held.push(publish(&mut db));
            assert_eq!(ops(&mut db), 0, "over {held:?} replaced");
        }
    })
    .unwrap();
    assert_eq!(n, 100, "the scan reads on");
    assert!(
        held[0] >= 10 && held[1] >= held[0] + 10,
        "premise: {held:?}"
    );
    db.put(&key(3), b"again");
    db.commit().unwrap();
    db.put(&key(3), b"again");
    assert_eq!(db.shared.retired.len(), 0, "freed once the scan is over");
    let mut c = h.cursor(b"", usize::MAX);
    for _ in 0..2 {
        assert!(publish(&mut db) <= 1, "held by a cursor");
        assert!(ops(&mut db) <= 51, "one item an operation");
    }
    assert!(c.next_value().unwrap().is_some(), "the cursor reads on");
    drop(c);
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Handles claimed one after another beside a writer that creates keys
/// carry the snapshot forward by a few entries for each key created, and
/// in a store nothing scans by none.
#[test]
fn a_claim_carries_a_snapshot_by_the_keys_created() {
    let opts = Options {
        upkeep: Upkeep::Inline,
        zpages: ZPages::Off,
        ..Options::default()
    };
    let (mut db, d, keys) = partitioned("claims", 4, opts);
    let made = |db: &Db| db.snapshot_builds() + db.snapshot_extends();
    let fresh = |k: u32| format!("key-{:07}-{k}", k % keys).into_bytes();
    let mut next = 0;
    let mut claims = |db: &mut Db, n: u32| {
        for _ in 0..n {
            db.put(&fresh(next), b"new");
            next += 1;
            db.commit().unwrap();
            drop(db.reader().unwrap());
        }
    };
    claims(&mut db, 100);
    assert_eq!(made(&db), 0, "nothing scans");
    let scan = |r: &Reader| {
        let mut n = 0;
        r.scan(b"", usize::MAX, |_, _| n += 1).unwrap();
        n
    };
    assert_eq!(scan(&db), keys + 100);
    let before = made(&db);
    let carried = over(&ENTRIES_CARRIED, || claims(&mut db, 4000));
    assert!(made(&db) > before, "premise: a claim carries it");
    assert!(carried <= 10 * 4000, "{carried} entries for 4000 keys");
    let h = db.reader().unwrap();
    assert_eq!(scan(&h), keys + 4100);
    // A key beside a long run carries nothing.
    assert_eq!(over(&ENTRIES_CARRIED, || claims(&mut db, 20)), 0);
    drop(h);
    // Nor does one beside no run, where a refresh would look at every
    // block of the partitions.
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(scan(&db), keys + 4120);
    let before = made(&db);
    claims(&mut db, 1);
    assert_eq!(made(&db), before, "one key over many blocks");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A landing leaves a handle its tables: a scan after it, in a partition
/// the landing's keys fall in or in one they do not, makes none.
#[test]
fn a_landing_leaves_a_handle_its_tables() {
    for forms in [true, false] {
        let opts = Options {
            upkeep: Upkeep::Inline,
            publish_in_background: false,
            l0_trigger: 1000,
            zpages: ZPages::Off,
            commit_forms: forms,
            ..Options::default()
        };
        let (mut db, d, keys) = partitioned(&format!("tables-{forms}"), 16, opts);
        let h = db.reader().unwrap();
        let at = [5, keys / 2, keys - 50];
        let scan = |r: &Reader, want: u32| {
            for from in at {
                let mut n = 0;
                r.scan(&key(from), 10, |_, v| n += u32::from(v == b"again"))
                    .unwrap();
                assert_eq!(n, want, "from {from}");
            }
        };
        // A write in each of the three, so that each has a table.
        for from in at {
            db.put(&key(from), b"again");
        }
        db.commit().unwrap();
        let first = over(&BLOCKS_TABLED, || scan(&h, 1));
        assert!(first > 0, "premise: a scan makes tables");
        for round in 2..6 {
            for from in at {
                db.put(&key(from + round), b"again");
            }
            db.commit().unwrap();
            // The freeze gives the handle's tables up, and the landing
            // comes after a scan has made them again.
            db.hold_seal_landing(true);
            db.seal().unwrap();
            scan(&h, round);
            db.hold_seal_landing(false);
            db.settle().unwrap();
            let made = over(&BLOCKS_TABLED, || scan(&h, round));
            assert_eq!(made, 0, "blocks tabled after a landing");
        }
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The blobs of the partitions this handle holds a table over, with each
/// table held to its place: the forms' list and the tables name each other,
/// a form that holds bytes is on the list and counted, and a table holds
/// nothing of a base its snapshot has not.
fn tabled(h: &Reader) -> Vec<u64> {
    let fs = h.fs();
    let tables = fs.tables.borrow();
    let built = fs.built.borrow();
    for (i, &(p, b)) in built.iter().enumerate() {
        let held = tables[p as usize].borrow();
        let t = held.as_ref().expect("a table for each form listed");
        assert_eq!(t.listed[b as usize], i as u32, "form {i} of the list");
        assert!(t.slots[b as usize].is_some(), "a form listed");
    }
    let held = tables.iter().map(|c| {
        let t = c.borrow();
        let forms = t.iter().flat_map(|t| t.slots.iter().zip(&t.listed));
        let bytes = forms.map(|(f, &at)| {
            let bytes = f.as_ref().map_or(0, |f| h.fbytes(f));
            assert!(bytes == 0 || at != u32::MAX, "{bytes} bytes on no list");
            bytes
        });
        bytes.sum::<usize>()
    });
    assert_eq!(fs.cache_bytes.get(), held.sum::<usize>(), "the bytes held");
    let bases = fs.scan_keys.borrow().as_ref().unwrap().1.bases.len();
    let tables = tables.iter().filter_map(|c| {
        c.borrow().as_ref().map(|t| {
            assert!(t.fsnap_span[bases..].iter().all(|s| *s == (0, 0)));
            t.blob
        })
    });
    tables.collect()
}

/// The next of `x`'s draws below `n`.
fn draw(x: &mut u64, n: u32) -> u32 {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    (*x % u64::from(n)) as u32
}

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

/// `n` writes to the keys from `at` and between them, committed.
fn crowd(db: &mut Db, model: &mut Model, x: &mut u64, (at, round, n): (u32, u32, u32)) {
    for _ in 0..n {
        let k = at + draw(x, 90);
        let mut name = key(k);
        if draw(x, 3) == 0 {
            name.extend_from_slice(format!("-{}", draw(x, 200)).as_bytes());
        }
        if draw(x, 8) == 0 {
            db.delete(&name);
            model.remove(&name);
        } else {
            let v = format!("{round}-{k}").into_bytes();
            db.put(&name, &v);
            model.insert(name, v);
        }
    }
    db.commit().unwrap();
}

/// Scans of `h` from the crowded range and from anywhere, held to `model`.
fn scans(h: &Reader, model: &Model, x: &mut u64, (at, keys): (u32, u32), what: &str) {
    for i in 0..12 {
        let from = key(if i < 4 {
            at + draw(x, 90)
        } else {
            draw(x, keys)
        });
        let mut got = Vec::new();
        h.scan(&from, 90, |k, v| got.push((k.to_vec(), v.to_vec())))
            .unwrap();
        let want = model.range(from..).take(90);
        let want: Vec<_> = want.map(|(k, v)| (k.clone(), v.clone())).collect();
        assert_eq!(got, want, "{what}, from {at}");
    }
}

/// A handle's scans across landings and merges, which move the partitions
/// and the pieces under the tables it carries, answer what the store holds.
#[test]
fn a_handles_carried_tables_answer_what_the_store_holds() {
    // One kilobyte, which another handle holds forms in, leaves a handle
    // no room, and it holds its blocks wide.
    for (forms, cache) in [
        (false, 0),
        (false, 64 << 10),
        (true, 0),
        (false, 1 << 10),
        (true, 1 << 10),
    ] {
        let opts = Options {
            upkeep: Upkeep::Inline,
            publish_in_background: false,
            l0_trigger: 3,
            zpages: ZPages::Off,
            commit_forms: forms,
            scan_cache_bytes: cache,
            ..Options::default()
        };
        let (mut db, d) = empty(&format!("carried-{forms}-{cache}"), opts);
        // Claimed before there are partitions, whose tables the least
        // budget would refuse them.
        let beside = db.reader().unwrap();
        let h = db.reader().unwrap();
        let keys = fill(&mut db, 8);
        let mut model: Model = (0..keys)
            .map(|k| (key(k), b"value-of-a-few-bytes".to_vec()))
            .collect();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let (mut stood, mut rewritten, mut shifted) = (0, 0, 0);
        let parts = |db: &Db| {
            in_op(db, |st| {
                let of = |s: &std::sync::Arc<Seg>| s.blob.id();
                st.segs[..st.parts].iter().map(of).collect::<Vec<_>>()
            })
        };
        let mut were = parts(&db);
        for round in 0..60 {
            // The writes crowd one range a round, and add keys to it, so
            // that its partition is rewritten and split and others stand.
            // Some come between a freeze and its landing, and are filed in
            // the forms the scans before them made: a wide one is made
            // with nothing filed, on no list, and holds bytes from there.
            let at = draw(&mut x, 2) * keys / 2;
            crowd(&mut db, &mut model, &mut x, (at, round, 400));
            scans(&h, &model, &mut x, (at, keys), "after a commit");
            db.hold_seal_landing(true);
            db.seal().unwrap();
            if cache == 1 << 10 {
                scans(&beside, &model, &mut x, (at, keys), "beside");
            }
            scans(&h, &model, &mut x, (at, keys), "after a freeze");
            crowd(&mut db, &mut model, &mut x, (at, round, 40));
            scans(&h, &model, &mut x, (at, keys), "after the writes between");
            let held = tabled(&h);
            let before = db.shared.snap_stood.load(AtomicOrdering::Relaxed);
            db.hold_seal_landing(false);
            db.settle().unwrap();
            scans(&h, &model, &mut x, (at, keys), "after a landing");
            let carried = db.shared.snap_stood.load(AtomicOrdering::Relaxed) - before;
            stood += carried;
            let now = parts(&db);
            // A table stands as long as its partition, wherever that is.
            let after = tabled(&h);
            if carried > 0 {
                let gone = |b: &&u64| now.contains(b) && !after.contains(b);
                assert_eq!(held.iter().find(gone), None, "round {round}");
                shifted += held
                    .iter()
                    .filter(|b| {
                        let at = |of: &[u64]| of.iter().position(|x| x == *b);
                        at(&now).is_some() && at(&now) != at(&were)
                    })
                    .count();
            }
            rewritten += u32::from(now != were);
            were = now;
        }
        assert!(stood > 20, "premise: tables carried, {stood}");
        assert!(
            rewritten > 5 && (shifted > 0 || cache == 1 << 10),
            "premise: merges, {rewritten}, and tables moved, {shifted}"
        );
        drop((beside, h));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A wide form made with no key filed holds no bytes and is on no list. The
/// first key filed in it puts it there: it counts, it can be let go, and a
/// carry of the tables finds it.
#[test]
fn a_wide_form_is_listed_once_a_key_is_filed_in_it() {
    let opts = Options {
        upkeep: Upkeep::Inline,
        publish_in_background: false,
        l0_trigger: 1000,
        zpages: ZPages::Off,
        commit_forms: false,
        scan_cache_bytes: 1 << 10,
        ..Options::default()
    };
    let (mut db, d) = empty("wide-listed", opts);
    // Claimed before there are partitions, whose tables a budget this small
    // would refuse them. The forms of the one leave the other no room, and
    // it holds its blocks wide.
    let first = db.reader().unwrap();
    let h = db.reader().unwrap();
    let keys = fill(&mut db, 8);
    let at = [5, keys / 2, keys - 50];
    let scan = |r: &Reader, want: u32| {
        for from in at {
            let mut n = 0;
            r.scan(&key(from), 10, |_, v| n += u32::from(v == b"again"))
                .unwrap();
            assert_eq!(n, want, "from {from}");
        }
    };
    let wides = || {
        let mut n = (0, 0);
        for c in h.fs().tables.borrow().iter() {
            for f in c.borrow().iter().flat_map(|t| t.slots.iter().flatten()) {
                if matches!(**f, Cached::Wide(_)) {
                    n = (n.0 + 1, n.1 + usize::from(h.fbytes(f) > 0));
                }
            }
        }
        n
    };
    let write = |db: &mut Db, more: &[u8]| {
        for from in at {
            db.put(&[&key(from)[..], more].concat(), b"again");
        }
        db.commit().unwrap();
    };
    write(&mut db, b"");
    db.hold_seal_landing(true);
    db.seal().unwrap();
    scan(&first, 1);
    scan(&h, 1);
    assert_eq!(wides(), (3, 0), "premise: wide forms with nothing filed");
    write(&mut db, b"-new");
    scan(&h, 2);
    assert_eq!(wides(), (3, 3), "premise: a key filed in each");
    tabled(&h);
    let before = db.shared.snap_stood.load(AtomicOrdering::Relaxed);
    db.hold_seal_landing(false);
    db.settle().unwrap();
    scan(&h, 2);
    let stood = db.shared.snap_stood.load(AtomicOrdering::Relaxed);
    assert!(stood > before, "premise: the tables were carried");
    tabled(&h);
    drop((first, h));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Every form the writer's list names holds bytes, and is named once, whatever
/// a landing carried. A carry listed the blocks no key was over too
/// (`Cached::Clean`): the first write into one listed it again, and once that
/// form was shed the older entry named a block that holds none. A shed left
/// with such entries and one form larger than the budget, the one it keeps,
/// never ended.
#[test]
fn a_landing_lists_no_block_without_a_form() {
    let opts = Options {
        upkeep: Upkeep::Inline,
        publish_in_background: false,
        scan_cache_bytes: 16 << 10,
        ..Options::default()
    };
    let (mut db, d) = empty("clean-listed", opts);
    fill(&mut db, 4);
    let listed = |db: &Db| {
        let fs = db.r.fs();
        let tables = fs.tables.borrow();
        let built = fs.built.borrow();
        for (i, &(p, b)) in built.iter().enumerate() {
            let held = tables[p as usize].borrow();
            let t = held.as_ref().expect("a table for each form listed");
            assert_eq!(t.listed[b as usize], i as u32, "form {i} of the list");
            let form = t.slots[b as usize].as_ref();
            assert!(form.is_some_and(|f| db.r.fbytes(f) > 0), "form {i}");
        }
        let clean = |t: &BlockTable| {
            let slots = t.slots.iter().flatten();
            slots.filter(|f| matches!(***f, Cached::Clean)).count()
        };
        let tables = tables.iter();
        tables
            .map(|t| t.borrow().as_ref().map_or(0, clean))
            .sum::<usize>()
    };
    let (mut x, mut clean) = (1, 0);
    let keys = 4400;
    for round in 1..=60u8 {
        for _ in 0..1 + draw(&mut x, 60) {
            let long = draw(&mut x, 8) == 0;
            let len = draw(&mut x, if long { 64 << 10 } else { 200 });
            db.put(&key(draw(&mut x, keys)), &vec![round; len as usize]);
        }
        db.commit().unwrap();
        listed(&db);
        let n = 1 + draw(&mut x, 2000) as usize;
        db.scan(&key(draw(&mut x, keys)), n, |_, _| {}).unwrap();
        listed(&db);
        if round % 3 == 0 {
            db.seal().unwrap();
            db.scan(b"", 1, |_, _| {}).unwrap();
            clean += listed(&db);
        }
    }
    assert!(clean > 0, "premise: blocks no key is over, carried");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The bounds of a piece with a record that does not read are none: a landing
/// goes on without them, and a walk for a table answers the damage, in the
/// clear and with a cipher's rests.
#[test]
fn bounds_over_a_lost_record_are_not_kept() {
    use std::os::unix::fs::FileExt;
    const LOST: usize = 300;
    let opts = Options {
        publish_in_background: false,
        upkeep: Upkeep::Inline,
        l0_trigger: 1000,
        zpages: ZPages::Off,
        one_file: false,
        ..Options::default()
    };
    let d = crate::scratch::path("lost-bounds");
    let _ = std::fs::remove_dir_all(&d);
    let mut db = Db::create(&d, opts).unwrap();
    // No head tells two of the keys apart, and one is of a length of its own.
    let mut keys: Vec<Vec<u8>> = (0..1000).map(|i| format!("a/{i:012}").into()).collect();
    keys[LOST].extend([b'x'; 500]);
    keys.push(b"b".to_vec());
    for sealed in [false, true] {
        for k in &keys {
            db.append(k, b"v");
        }
        db.commit().unwrap();
        if sealed {
            db.seal().unwrap();
        } else {
            db.flush().unwrap();
        }
        db.settle().unwrap();
    }
    let piece = std::fs::read_dir(&d)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            let n = p.file_name().unwrap().to_string_lossy().into_owned();
            let held = std::fs::read(p).unwrap();
            let key = &keys[LOST][..];
            n.ends_with(".sup")
                && !n.starts_with("par-")
                && held.windows(key.len()).any(|w| w == key)
        })
        .expect("premise: a piece");
    // The lost record's word of the directory, found by its neighbours'.
    let bytes = std::fs::read(&piece).unwrap();
    let place = |k: &Vec<u8>| bytes.windows(k.len()).position(|w| w == k).unwrap() as u32;
    let word = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    let [a, b, c] = [LOST - 1, LOST, LOST + 1].map(|r| place(&keys[r]));
    let slot = (4..bytes.len() - 8)
        .step_by(4)
        .find(|&i| {
            word(i).wrapping_sub(word(i - 4)) == b - a && word(i + 4).wrapping_sub(word(i)) == c - b
        })
        .expect("premise: the directory");
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(&piece)
        .unwrap();
    f.write_all_at(&0xffff_fff0u32.to_le_bytes(), slot as u64)
        .unwrap();
    in_op(&db, |st| {
        let [seg, p] = &st.segs[..] else {
            panic!("premise: a piece over a partition")
        };
        assert!(
            p.raw().key_at(LOST).is_none(),
            "premise: the record is lost"
        );
        assert!(p.bounds.get(seg.blob.id()).is_none(), "premise");
        let (walks, by_heads) = (AtomicU64::new(0), db.r.bounds_by_heads());
        assert!(bound_pieces_of(&st.segs, None, by_heads, &walks, &db.r, &|| false).unwrap());
        assert_eq!(walks.load(AtomicOrdering::Relaxed), 1, "premise");
        assert!(p.bounds.get(seg.blob.id()).is_none(), "kept");
        let rested =
            piece_bounds_rested(seg, p, by_heads, &db.r, &|r, out| raw_key_into(seg, r, out));
        assert!(rested.is_err(), "{rested:?}");
    });
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store in partitions whose fills build the forms they file into and keep
/// a budget, with the seam that sets whether there is room for them.
fn filled(name: &str, freeze_settles: bool) -> (Db, std::path::PathBuf, std::sync::Arc<ZInject>) {
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_refault_rate(0.0);
    let opts = Options {
        publish_in_background: false,
        upkeep: Upkeep::Inline,
        l0_trigger: 1,
        zpages: ZPages::Off,
        scan_cache_bytes: 1 << 30,
        freeze_settles,
        zpages_inject: Some(inject.clone()),
        ..Options::default()
    };
    let (db, d, keys) = partitioned(name, 8, opts);
    assert_eq!(keys, FILLED, "premise");
    db.scan(b"", keys as usize, |_, _| ()).unwrap();
    (db, d, inject)
}

const FILLED: u32 = 8 * 1100;

/// `key` written and filed at its commit, which builds the form of its block.
fn write_one(db: &mut Db, key: &[u8]) {
    db.append(key, b"again");
    db.commit().unwrap();
}

/// The partitions the list of the fills' forms names, and how many the
/// writer's tables are of.
fn listed(db: &Db) -> (Vec<u32>, usize) {
    in_op(db, |_| {
        let list = db.fs().settle_built_at.borrow();
        let tables = db.fs().tables.borrow().len();
        (list.iter().map(|e| e.0).collect(), tables)
    })
}

/// The first partition rewritten into several, or those into fewer, which
/// moves every partition after them, by a merge that lands over the live table
/// `key_after` was written into: how many partitions
/// there are then. The writer's tables are carried at its next look at the log
/// and not before.
fn split_or_join(db: &mut Db, split: bool, key_after: &[u8]) -> usize {
    let before = in_op(db, |st| st.parts);
    for k in 0..12_000u32 {
        let k = [&key(1)[..], &k.to_be_bytes()].concat();
        match split {
            true => db.put(&k, b"new"),
            false => db.delete(&k),
        }
    }
    db.commit().unwrap();
    db.hold_seal_landing(true);
    db.seal().unwrap();
    write_one(db, key_after);
    db.hold_seal_landing(false);
    let gen = db.fs().log_gen.get();
    db.settle().unwrap();
    let now = in_op(db, |st| st.parts);
    assert_eq!(now > before, split, "premise: {before} partitions, {now}");
    assert_eq!(db.fs().log_gen.get(), gen, "premise: tables not carried");
    now
}

/// The list of the forms the fills built moves with the tables its places are
/// of: a form no scan has walked is listed where its partition stands after a
/// landing has moved it, one a scan had walked before is listed no more, and
/// the room gone sheds the first and not the second. A drop of the tables
/// leaves no list of them.
#[test]
fn the_list_of_the_fills_forms_moves_with_their_tables() {
    for freeze_settles in [false, true] {
        let (mut db, d, inject) = filled("fills-list", freeze_settles);
        let (walked, last) = (key(FILLED / 2), key(FILLED - 1));
        write_one(&mut db, &walked);
        write_one(&mut db, &last);
        let parts = in_op(&db, |st| st.parts as u32);
        assert_eq!(listed(&db).0.len(), 2, "premise: two forms built");
        assert_eq!(listed(&db).0[1], parts - 1, "premise: one in the last");
        db.scan(&walked, 1, |_, _| ()).unwrap();
        for split in [true, false] {
            let now = split_or_join(&mut db, split, &last);
            db.scan(b"", 1, |_, _| ()).unwrap();
            let segs = in_op(&db, |st| st.segs.len());
            assert_eq!(listed(&db).1, segs, "premise: the tables were carried");
            let of = listed(&db).0;
            assert_eq!(of.last(), Some(&(now as u32 - 1)), "{split}: {of:?}");
            let middle = in_op(&db, |st| {
                st.segs[..st.parts].partition_point(|s| !s.below_lo(&walked)) as u32 - 1
            });
            assert!(!of.contains(&middle), "{split}: {of:?}, a walked form");
        }
        let form = |key: &[u8]| db.block_state(key).map(|s| s.4);
        assert_eq!(listed(&db).0.len(), 1, "premise: the walked one is not");
        assert_eq!(form(&walked), Some("sparse"), "premise");
        assert_eq!(form(&last), Some("sparse"), "premise");
        inject.set_refault_rate(1000.0);
        in_op(&db, |_| assert!(!db.settle_room()));
        assert_eq!(
            (form(&walked), form(&last)),
            (Some("sparse"), Some("unbuilt"))
        );
        assert_eq!((db.settle_shed(), listed(&db).0), (1, vec![]));
        // Again with room, and the tables dropped.
        inject.set_refault_rate(0.0);
        write_one(&mut db, &last);
        assert_eq!(listed(&db).0.len(), 1, "premise: built again");
        in_op(&db, |_| db.drop_blocks());
        assert_eq!(listed(&db).0, []);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The room gone and asked for, over a state the writer's tables are not
/// carried to: the forms listed are shed.
fn no_room(db: &Db, inject: &ZInject) {
    let (gen, shed) = (db.fs().log_gen.get(), db.settle_shed());
    inject.set_refault_rate(1000.0);
    in_op(db, |st| {
        assert_ne!(st.gen, gen, "premise: the tables are not carried");
        assert!(!db.settle_room());
    });
    inject.set_refault_rate(0.0);
    assert!(db.settle_shed() > shed, "nothing shed");
    assert_eq!(listed(db).0, []);
}

/// The room gone at the first ask after a landing, before a look at the log
/// has carried the tables: what is published of a form shed is withdrawn where
/// its partition stands now, and nothing at the place its table has.
#[test]
fn a_shed_before_the_tables_are_carried_withdraws_the_forms_own_copy() {
    let (mut db, d, inject) = filled("fills-uncarried", false);
    let h = db.reader().unwrap();
    h.scan(b"", 1, |_, _| ()).unwrap();
    let last = key(FILLED - 1);
    let published = |db: &Db| {
        in_op(db, |st| {
            let slots = st.forms.iter().flat_map(|f| f.iter());
            slots
                .filter(|s| !s.load(AtomicOrdering::Relaxed).is_null())
                .count()
        })
    };
    split_or_join(&mut db, true, &last);
    assert_eq!(db.published_kind(&last), Some("sparse"), "premise");
    assert_eq!(published(&db), 1, "premise");
    no_room(&db, &inject);
    assert_eq!(db.published_kind(&last), Some("wide"), "not withdrawn");
    assert_eq!(published(&db), 1, "a mark at another's place");
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// As above in a store whose partitions were more when the form was listed,
/// fewer when the tables were last carried and are more again: the shed goes
/// by where the form's table stands, and the store answers every write.
#[test]
fn a_shed_goes_by_the_tables_there_are_and_not_by_the_partitions() {
    let (mut db, d, inject) = filled("fills-fewer", false);
    let h = db.reader().unwrap();
    h.scan(b"", 1, |_, _| ()).unwrap();
    let last = key(FILLED - 1);
    let more = split_or_join(&mut db, true, &last);
    // A block near the end that held no form, listed at its partition's place
    // among the more.
    write_one(&mut db, &key(FILLED - 40));
    let place = listed(&db).0.pop().expect("premise: a form built") as usize;
    let fewer = split_or_join(&mut db, false, &last);
    write_one(&mut db, &last);
    let again = split_or_join(&mut db, true, &last);
    let tables = listed(&db).1;
    assert!(
        tables <= place && place < more && more <= again,
        "premise: {more} {fewer} {again}, {tables} tables, a form at {place}"
    );
    no_room(&db, &inject);
    write_one(&mut db, &last);
    let mut want: BTreeMap<_, _> = (0..FILLED).map(|k| (key(k), 1)).collect();
    *want.get_mut(&last).unwrap() += 5;
    *want.get_mut(&key(FILLED - 40)).unwrap() += 1;
    for r in [&*db, &h] {
        let mut seen = BTreeMap::new();
        r.scan(b"", usize::MAX, |k, _| {
            *seen.entry(k.to_vec()).or_insert(0) += 1
        })
        .unwrap();
        seen.retain(|k, _| want.contains_key(k));
        assert!(seen == want, "a scan answers other values");
    }
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

type Values = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

/// A scan of the whole store through `r`, held to `model`.
fn scan_holds(r: &Reader, model: &Values, what: &str) {
    let mut got = Vec::new();
    r.scan(b"", usize::MAX, |k, v| got.push((k.to_vec(), v.to_vec())))
        .unwrap();
    let want = model
        .iter()
        .flat_map(|(k, vs)| vs.iter().map(|v| (k.clone(), v.clone())));
    let at = got
        .iter()
        .cloned()
        .zip(want.clone())
        .position(|(g, w)| g != w);
    assert_eq!(at, None, "{what}: the first value that differs");
    assert_eq!(got.len(), want.count(), "{what}: the values");
}

/// A value appended and committed to the first `n` of every eleven keys from
/// `at`, half of them keys the partitions hold and half between those.
fn append_some(db: &mut Db, model: &mut Values, (at, n, keys): (u32, u32, u32)) {
    for k in (0..keys).step_by(11).flat_map(|k| k + at..k + at + n) {
        let mut name = key(k);
        if k % 2 == 0 {
            name.push(b'+');
        }
        let v = format!("{at}-{k}").into_bytes();
        db.append(&name, &v);
        model.entry(name).or_default().push(v);
    }
    db.commit().unwrap();
}

/// A store of partitions under two frozen tables and a live one, no key in
/// two of the three, and what it holds. The older table is the larger, so
/// that a place in the other's keys is one in its own. It lands for readers
/// alone once `hold_seal_landing` lifts, and the seal behind it no sooner
/// than it is durable, which `hold_seal_durable` keeps it from.
fn over_two_frozen(
    name: &str,
    (forms, carry): (bool, bool),
    cache: usize,
) -> (Db, std::path::PathBuf, Values, u32) {
    let opts = Options {
        upkeep: Upkeep::Background(1),
        l0_trigger: 1000,
        zpages: ZPages::Off,
        commit_forms: forms,
        scan_cache_bytes: cache,
        snapshot_carry: carry,
        // Told little memory, the store waits for a landing before a second
        // table freezes, and this one is held.
        memory_budget: Some(table_ends::ROOM),
        ..Options::default()
    };
    let (mut db, d, keys) = partitioned(&format!("{name}-{forms}-{cache}"), 4, opts);
    let mut model: Values = (0..keys)
        .map(|k| (key(k), vec![b"value-of-a-few-bytes".to_vec()]))
        .collect();
    db.hold_seal_landing(true);
    db.hold_seal_durable(true);
    append_some(&mut db, &mut model, (0, 3, keys));
    db.seal().unwrap();
    append_some(&mut db, &mut model, (3, 2, keys));
    db.seal().unwrap();
    append_some(&mut db, &mut model, (7, 1, keys));
    assert_eq!(frozen(&db), 2, "premise: two frozen");
    (db, d, model, keys)
}

/// The frozen tables of the state.
fn frozen(db: &Db) -> usize {
    in_op(db, |st| st.frozen.len())
}

/// The older of `over_two_frozen`'s tables landed for readers, the other not.
fn older_lands(db: &Db) {
    db.hold_seal_landing(false);
    crate::bytes::wait_for("the older table's landing", || frozen(db) < 2);
    assert_eq!(frozen(db), 1, "premise: one landed");
}

/// A handle that scanned over two frozen tables of different keys answers
/// what the store holds once the older one landed: its snapshot goes on
/// without the landed table's keys, and with those of the one that stands.
#[test]
fn a_handles_snapshot_loses_the_table_that_landed_and_no_other() {
    for (forms, cache) in [(false, 0), (false, 64 << 10), (true, 0), (true, 1 << 10)] {
        let what = format!("forms {forms}, cache {cache}");
        let (mut db, d, mut model, keys) = over_two_frozen("landed", (forms, false), cache);
        let h = db.reader().unwrap();
        scan_holds(&h, &model, &format!("{what}, over both"));
        let stood = db.shared.snap_stood.load(AtomicOrdering::Relaxed);
        older_lands(&db);
        scan_holds(&h, &model, &format!("{what}, the older landed"));
        let now = db.shared.snap_stood.load(AtomicOrdering::Relaxed);
        assert!(now > stood, "premise: {what}: the snapshot was carried");
        append_some(&mut db, &mut model, (9, 1, keys));
        scan_holds(&h, &model, &format!("{what}, after a commit"));
        assert_eq!(frozen(&db), 1, "premise: one stands");
        db.hold_seal_durable(false);
        db.settle().unwrap();
        scan_holds(&h, &model, &format!("{what}, both landed"));
        drop(h);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The writer's snapshot likewise, where its live table was frozen too since
/// the writer last looked: the landed table's keys go from it, and the live
/// ones become the newest frozen table's (`Options::snapshot_carry`).
#[test]
fn a_writers_snapshot_loses_the_table_that_landed_across_a_freeze() {
    for cache in [0, 1 << 10, 64 << 10] {
        let what = format!("cache {cache}");
        let (mut db, d, mut model, keys) = over_two_frozen("froze", (true, true), cache);
        // One partition's blocks: the others' are made from the snapshot as
        // it is carried.
        assert_eq!(db.scan(b"", 10, |_, _| ()).unwrap(), 10);
        older_lands(&db);
        let op = db.op();
        db.freeze().unwrap();
        drop(op);
        in_op(&db, |st| {
            let over = db.r.fs().over.borrow();
            let over = over.as_ref().expect("premise: the writer has looked");
            assert_eq!((over.frozen.len(), st.frozen.len()), (2, 2), "premise");
            assert_eq!(st.lives, over.lives + 1, "premise: one freeze since");
            assert!(
                std::ptr::eq(
                    over.frozen[1].as_ptr(),
                    std::sync::Arc::as_ptr(&st.frozen[0])
                ),
                "premise: and one landing"
            );
        });
        let built = db.shared.snap_builds.load(AtomicOrdering::Relaxed);
        scan_holds(&db, &model, &format!("{what}, a landing and a freeze"));
        let now = db.shared.snap_builds.load(AtomicOrdering::Relaxed);
        assert_eq!(now, built, "premise: {what}: the snapshot was carried");
        append_some(&mut db, &mut model, (9, 1, keys));
        scan_holds(&db, &model, &format!("{what}, after a commit"));
        db.hold_seal_durable(false);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The walk of a block's deltas where every record is rewritten, sixteen of
/// them and more, against the values the deltas were made of: keys of no
/// value, of one, of two and of eight, in turn and at random, from any key
/// and to any limit, a key of no value counted in none.
#[test]
fn a_walk_of_a_full_block_of_deltas_hands_out_every_value() {
    // `empty` cuts partitions of fewer keys than a block.
    let (db, d) = empty("full-deltas", Options::default());
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let mut db = Db::create(&d, Options::default()).unwrap();
    (0..CACHE_BLOCK as u32).for_each(|k| db.put(&key(k), b"replaced"));
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    let mut draw = |n: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng >> 32) as usize % n
    };
    let _op = db.op();
    let seg = db.segs()[0].clone();
    assert_eq!(seg.raw().keys(), CACHE_BLOCK, "premise: a whole block");
    for round in 0..40 {
        let n = [16, 17, 33, CACHE_BLOCK][round % 4];
        let mut blk = SparseBlock::default();
        let mut model: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
        for r in 0..n {
            let count = [0, 1, 2, 8][if round < 8 { r % 4 } else { draw(4) }];
            let values: Vec<Vec<u8>> = (0..count)
                .map(|v| vec![(r * 8 + v) as u8; [0, 1, 4, 100, 300][draw(5)]])
                .collect();
            let k = seg.raw().key_at(r).unwrap().to_vec();
            let (kat, vat) = (blk.keys.len() as u32, blk.vals.len() as u32);
            blk.keys.extend_from_slice(&k);
            for v in &values {
                blk.vals.extend_from_slice(&(v.len() as u32).to_le_bytes());
                blk.vals.extend_from_slice(v);
            }
            blk.ents.push(DeltaEnt {
                key: (kat, k.len() as u32),
                cut: r as u32,
                same: true,
                run: (vat, blk.vals.len() as u32 - vat),
            });
            model.push((k, values));
        }
        for (from, limit) in [(0, usize::MAX), (0, 1 + draw(n)), (draw(n), 1 + draw(n))] {
            let cursor = if from == 0 {
                &[][..]
            } else {
                &model[from].0[..]
            };
            let want: Vec<_> = (model[from..].iter())
                .filter(|(_, vs)| !vs.is_empty())
                .take(limit)
                .collect();
            let want_out: Vec<(Vec<u8>, Vec<u8>)> = (want.iter())
                .flat_map(|(k, vs)| vs.iter().map(|v| (k.clone(), v.clone())))
                .collect();
            let mut out = Vec::new();
            let mut pr = PartReader::new(&db.r, &seg);
            let seen = db
                .build_ctx()
                .walk_deltas(&mut pr, from..n, &blk, cursor, limit, |k, v| {
                    out.push((k.to_vec(), v.to_vec()))
                })
                .unwrap();
            assert_eq!(seen, want.len(), "round {round}, from {from} to {limit}");
            assert!(out == want_out, "round {round}, from {from} to {limit}");
        }
    }
    drop((_op, seg));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
