//! The merge's fences hold what it writes.
//!
//! A merge cuts its output into pieces by fence, and refuses a key that
//! would land outside the fence of the piece it is written to, since the
//! read path routes by the fence and would deny the key without raising.
//! The refusal stops the store's segment work for good, so a cut that puts
//! a key outside its own fence is a store that stops. These tests build
//! the key shapes that make such a cut and hold the merge to its fences.

use std::path::PathBuf;
use supdb::{Db, Options};

mod capped;
mod common;
use capped::{capped_store, hold_to, merging, piece_in, until, until_planned, Fences, Held};
use common::{kv, partition_fences, scratch, seg_names, vf, wait_for, wait_for_with, wait_past};

/// A merge planned with fences a landing old. The planner takes the
/// ranges due from the partitions standing, and the merge it starts
/// joins a finished merge first, whose landing replaces the partitions
/// that merge rewrote: a fence of a partition that was gone named a range
/// two of the new partitions tiled, the merge cut its one key list at
/// both, and it refused its own key ("merge slices leave a key
/// unassigned") -- one run in a few hundred of the reader-thread tests,
/// once in an out-of-core sitting. Built here by holding the first merge
/// before its landing and making the planner join it before it plans:
/// the fences resolve to the partitions standing after the landing, the
/// segment work goes on, the partitions tile, and every key reads back.
#[test]
fn a_merge_planned_with_fences_a_landing_old_takes_the_partitions_standing_after_it() {
    let d = scratch("stale-fences");
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 32 << 10,
            partition_bytes: Some(32 << 10),
            l0_trigger: 2,
            // One merge in flight: the planner joins the held merge only
            // where it has no room for a second.
            merge_parallel: 1,
            // No third merge in a write-only stretch: the room is the
            // test's (`Options::merge_parallel_quiet`).
            merge_parallel_quiet: 0,
            ..common::options()
        },
    )
    .unwrap();
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    let mut keys: Vec<Vec<u8>> = (0..3000).map(key).collect();
    for k in &keys {
        db.append(k, b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let fences = partition_fences(&d);
    assert!(fences.len() >= 2, "partitions: {fences:?}");
    let first_hi = fences[0].1.clone().expect("the first partition closes");
    // Three pieces over the first partition, each of four hundred keys new
    // to its range (between its first two keys), so that the merge of the
    // range writes more keys than a piece may hold and splits it. The
    // second piece's landing starts the merge, which is held before its
    // landing; the third's landing finds the range due again, its pieces
    // the merge's inputs, and plans a merge it must wait for.
    // Every hold let go on any way out of the test, a failed assertion's unwind included (`Held`).
    let mut db = Held::new(db);
    db.hold_merge_landing(true);
    let mut joins_from = None;
    for round in 0..3u32 {
        for i in 0..400u32 {
            let k = format!("key-00000-{round}{i:04}").into_bytes();
            assert!(k.as_slice() < first_hi.as_slice());
            db.append(&k, b"n");
            keys.push(k);
        }
        db.commit().unwrap();
        if round == 1 {
            db.plan_joins_merge(true);
        }
        if round == 2 {
            // The join's one way out its wake (`Reader::set_wait_floor`).
            db.set_wait_floor(std::time::Duration::from_secs(30));
            joins_from = Some(db.wake_counts().merge);
        }
        db.seal().unwrap();
    }
    // Lifted once the join has parked: its flag is set before its first
    // look, so a merge let go on the flag alone could end before the
    // join's second look, which then never parked. The parks are counted
    // from before the seal whose landing plans the join.
    let from = joins_from.expect("the third seal's baseline");
    wait_for(
        "the planner never waited to join the merge in flight",
        || db.merge_plan_joining() && db.wake_counts().merge.0 > from.0,
    );
    db.hold_merge_landing(false);
    db.settle().unwrap();
    // The join waited for the held merge's end, and the end woke it, as
    // it wakes whoever waits for it rather than leave the wait to its
    // clock (`Db::wake_counts`).
    let (parks, woken) = db.wake_counts().merge;
    let (parks, woken) = (parks - from.0, woken - from.1);
    assert!(
        parks > 0 && woken >= 1,
        "the merge's end woke the join: {parks} parks, {woken} wakes"
    );
    db.plan_joins_merge(false);
    db.settle().unwrap();
    let after = partition_fences(&d);
    assert!(after.len() > fences.len(), "the range split: {after:?}");
    for w in after.windows(2) {
        assert_eq!(
            w[0].1.as_ref(),
            Some(&w[1].0),
            "the partitions tile: {after:?}"
        );
    }
    hold_to(&db, &keys);
    let _ = std::fs::remove_dir_all(&d);
}

/// The first partitioning derives its bounds from the keys at even ranks,
/// cut to the fence's length, so a run of keys longer than a fence that
/// share their first sixteen bytes gives a bound at or below the run's
/// first key, which cuts nothing. The pieces that follow must still carry
/// the fences of the slices they hold.
#[test]
fn the_first_partitioning_holds_its_fences_when_a_bound_cuts_nothing() {
    let dir = scratch("first-bound-cuts-nothing");
    let mut db = Db::create(
        &dir,
        Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(1024),
            partition_on_flush: true,
            publish_in_background: false,
            ..common::options()
        },
    )
    .unwrap();
    let mut keys: Vec<Vec<u8>> = Vec::new();
    for i in 0..300 {
        keys.push(format!("a-very-long-common-prefix/{i:05}").into_bytes());
    }
    for i in 0..300 {
        keys.push(format!("z{i:05}").into_bytes());
    }
    let value = [b'v'; 100];
    for k in &keys {
        db.put(k, &value);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    hold_to(&db, &keys);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A partition merge splits a fence that holds more keys than a piece
/// should into sub-pieces, and names each join by a key cut to the
/// fence's length. Keys longer than a fence that share their first
/// sixteen bytes cannot be told apart by such a join, so the join must
/// fall where the cut still separates its two sides, or not at all.
#[test]
fn a_partition_rewrite_joins_its_sub_pieces_where_a_fence_can_separate_them() {
    let dir = scratch("sub-pieces-long-prefix");
    let mut db = Db::create(
        &dir,
        Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(1024),
            partition_on_flush: true,
            publish_in_background: false,
            l0_trigger: 2,
            ..common::options()
        },
    )
    .unwrap();
    // More keys than a piece holds (a thousand at least), all sharing
    // sixteen bytes, beside a few that do not.
    let mut keys: Vec<Vec<u8>> = Vec::new();
    for i in 0..1200 {
        keys.push(format!("a-very-long-common-prefix/{i:05}").into_bytes());
    }
    for i in 0..20 {
        keys.push(format!("z{i:05}").into_bytes());
    }
    let value = [b'v'; 100];
    for k in &keys {
        db.put(k, &value);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    hold_to(&db, &keys);
    // Enough pieces over the range to have it rewritten.
    for round in 0..2u8 {
        for k in &keys[..1200] {
            db.put(k, &[round; 100]);
        }
        db.commit().unwrap();
        db.seal().unwrap();
    }
    db.settle().unwrap();
    hold_to(&db, &keys);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A promotion closes the partition at the first piece's first key. An
/// empty partition -- one whose every key was deleted and merged away --
/// has no last key to hold that bound above, and a piece whose first key
/// is the partition's own lower fence closed it at that fence: a partition
/// of no width, which shares its lower fence with the one after it, and a
/// scan across the boundary walked the next range's pieces once for each
/// and listed their values twice.
#[test]
fn a_promotion_never_closes_a_partition_at_its_own_lower_fence() {
    let dir = scratch("promotion-empty-partition");
    let mut db = Db::create(
        &dir,
        Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(1024),
            partition_on_flush: true,
            publish_in_background: false,
            scan_block_cache: false,
            l0_trigger: 2,
            promote: true,
            // The emptied partition kept, which a join gives to a neighbour.
            join_partitions: false,
            ..common::options()
        },
    )
    .unwrap();
    let value = [b'v'; 100];
    let mut keys: Vec<Vec<u8>> = (0..300).map(|i| format!("k{i:05}").into_bytes()).collect();
    for k in &keys {
        db.put(k, &value);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // A partition in the middle, closed at both ends.
    let fences = partition_fences(&dir);
    assert!(fences.len() >= 3, "partitions: {}", fences.len());
    let (lo, hi) = {
        let (lo, hi) = &fences[fences.len() / 2];
        (lo.clone(), hi.clone().expect("a closed partition"))
    };
    // Empty it: every key of its range deleted, in enough pieces to have
    // the range rewritten, which writes the partition back with no key.
    let inside: Vec<Vec<u8>> = keys
        .iter()
        .filter(|k| **k >= lo && **k < hi)
        .cloned()
        .collect();
    assert!(!inside.is_empty());
    for _ in 0..2 {
        for k in &inside {
            db.delete(k);
        }
        db.commit().unwrap();
        db.seal().unwrap();
    }
    db.settle().unwrap();
    keys.retain(|k| !inside.contains(k));
    let empty = partition_fences(&dir)
        .iter()
        .any(|(l, h)| *l == lo && *h == Some(hi.clone()));
    assert!(
        empty,
        "the emptied range is still a partition: {:?}",
        partition_fences(&dir)
    );
    // Pieces over the range, disjoint and ascending as a promotion needs
    // them, the first piece's first key the range's own lower fence.
    let mut fresh: Vec<Vec<u8>> = Vec::new();
    for round in 0..2u8 {
        let mut batch: Vec<Vec<u8>> = Vec::new();
        for i in 0..2u8 {
            let mut k = lo.clone();
            if round + i > 0 {
                k.push(2 * round + i);
            }
            batch.push(k);
        }
        for k in &batch {
            db.put(k, &[round; 100]);
        }
        db.commit().unwrap();
        db.seal().unwrap();
        fresh.extend(batch);
    }
    db.settle().unwrap();
    for (l, h) in partition_fences(&dir) {
        assert!(
            h.as_ref().is_none_or(|h| *h > l),
            "a partition of no width: [{}, {:?})",
            String::from_utf8_lossy(&l),
            h.as_deref().map(String::from_utf8_lossy)
        );
    }
    // One more piece over the range, and a scan across the boundary.
    db.put(&lo, b"last");
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    let mut got: Vec<Vec<u8>> = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| {
            if k == lo.as_slice() {
                got.push(v.to_vec());
            }
        }),
    )
    .unwrap();
    assert_eq!(
        got,
        vec![b"last".to_vec()],
        "the boundary key's values in a scan across it"
    );
    keys.extend(fresh);
    hold_to(&db, &keys);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A merge over a fence no input key lies in wrote nothing for it, and the
/// partition that names the fence is an input, so the set that landed had
/// a hole where it was. The shape: a partition emptied by a merge (every
/// key of its range deleted), then a wide piece -- one sealed while the
/// first partitioning was in flight, so named with no fence -- which
/// selects every range for the next merge, that one included, with no key
/// of its own inside it.
#[test]
fn a_merge_writes_an_empty_partition_for_a_fence_no_input_key_lies_in() {
    let dir = scratch("merge-fence-without-keys");
    let mut db = Db::create(
        &dir,
        Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(1024),
            partition_on_flush: false,
            publish_in_background: true,
            scan_block_cache: false,
            l0_trigger: 2,
            promote: true,
            compact: true,
            ..common::options()
        },
    )
    .unwrap();
    let value = [b'v'; 100];
    let keys: Vec<Vec<u8>> = (0..300).map(|i| format!("k{i:05}").into_bytes()).collect();
    for k in &keys {
        db.put(k, &value);
    }
    db.commit().unwrap();
    db.seal().unwrap();
    // The second piece: the middle hundred deleted, the first hundred
    // written again so the two pieces overlap and are merged, not
    // promoted. Its landing starts the first partitioning, which writes
    // the slices the deleted run covers as empty partitions. Its durable
    // phase is held: no manifest is written while a seal is between its
    // phases, so the partitioning cannot land before the next seal is
    // named, and that one is named with no fence, a wide piece.
    db.hold_seal_durable(true);
    for k in &keys[100..200] {
        db.delete(k);
    }
    for k in &keys[..100] {
        db.put(k, &value);
    }
    db.commit().unwrap();
    db.seal().unwrap();
    // The wide piece, holding one key below the last partition's last so
    // that no promotion takes it: every range is merged, that of an empty
    // partition included, with no key of the piece inside it.
    db.put(&keys[250], b"again");
    db.commit().unwrap();
    db.seal().unwrap();
    // The three seals' files, written off the writer's thread; no
    // partition among them, since none can land under the hold.
    wait_for_with(
        || seg_names(&dir).len() >= 3,
        || format!("the seals' files: {:?}", seg_names(&dir)),
    );
    let before: Vec<String> = seg_names(&dir);
    assert!(
        before.iter().all(|n| n.starts_with("seg-")),
        "no partition before the hold is released: {before:?}"
    );
    db.hold_seal_durable(false);
    db.settle().unwrap();
    db.settle().unwrap();
    let seq_of = |n: &str| n.split('-').nth(2).unwrap().parse::<u64>().unwrap();
    let first: Vec<u64> = seg_names(&dir)
        .iter()
        .filter(|n| n.starts_with("par-"))
        .map(|n| seq_of(n))
        .collect();
    assert!(
        first.len() > 3 && first.iter().all(|s| *s == first[0]),
        "the first partitioning: {first:?}"
    );
    assert!(
        seg_names(&dir).iter().any(|n| n.starts_with("seg-")),
        "the wide piece beside the partitions: {:?}",
        seg_names(&dir)
    );
    // A merge's landing decides nothing; the next seal's does, and its
    // piece is cut at the partitions' fences, so the wide piece is what
    // selects every range.
    db.put(&keys[0], b"later");
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    db.settle().unwrap();
    // The partitions tile: open below, each opening where the last
    // closed, open above.
    let fences = partition_fences(&dir);
    assert!(fences.len() > 3, "partitions: {}", fences.len());
    assert!(fences[0].0.is_empty(), "open below: {:?}", fences[0]);
    for w in fences.windows(2) {
        assert_eq!(
            w[0].1.as_ref(),
            Some(&w[1].0),
            "a hole or an overlap between {:?} and {:?}",
            w[0],
            w[1]
        );
    }
    assert!(fences.last().unwrap().1.is_none(), "open above");
    // Every partition is the second merge's, the one the wide piece
    // selected every range for: one covered sequence over all of them,
    // past the first partitioning's, and the wide piece retired.
    let names = seg_names(&dir);
    assert!(
        !names.iter().any(|n| n.starts_with("seg-")),
        "the wide piece was merged away: {names:?}"
    );
    let seqs: Vec<u64> = names
        .iter()
        .filter(|n| n.starts_with("par-"))
        .map(|n| seq_of(n))
        .collect();
    assert!(
        seqs.iter().all(|s| *s == seqs[0]) && seqs[0] > first[0],
        "partitions not all from the merge over the wide piece: first {} now {seqs:?}",
        first[0]
    );
    let mut live: Vec<Vec<u8>> = keys[..100].to_vec();
    live.extend(keys[200..].iter().cloned());
    hold_to(&db, &live);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A merge's first pass reads its inputs' keys off their ordered indexes'
/// heads where a head is a whole key, and off the records otherwise: a
/// store whose keys are of one length reads every input's keys off its
/// heads, and a store whose keys are of two reads every input's off the
/// records; either way the merge writes every key with its values in
/// order, which a scan and a reopen read back against the model.
#[test]
fn a_merges_first_pass_over_the_heads_writes_what_the_records_write() {
    for mixed in [false, true] {
        let d = scratch(&format!("merge-heads-{mixed}"));
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 32 << 10,
                partition_bytes: Some(32 << 10),
                l0_trigger: 2,
                ..common::options()
            },
        )
        .unwrap();
        // One length of key, so a head is a whole key; or two, with a
        // third of them a suffix longer, so the heads cannot say.
        let key = |k: u32| {
            if mixed && k.is_multiple_of(3) {
                format!("key-{k:05}-x").into_bytes()
            } else {
                format!("key-{k:05}").into_bytes()
            }
        };
        let mut model: std::collections::BTreeMap<Vec<u8>, Vec<Vec<u8>>> =
            std::collections::BTreeMap::new();
        for k in 0..3000u32 {
            db.append(&key(k), b"0");
            model.entry(key(k)).or_default().push(b"0".to_vec());
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(partition_fences(&d).len() >= 2, "partitions");
        // Two pieces of updates and of new keys over every partition:
        // the second's landing starts the merge of every range.
        for round in 0..2u32 {
            for k in (round..3000u32).step_by(7) {
                db.append(&key(k), b"n");
                model.entry(key(k)).or_default().push(b"n".to_vec());
            }
            for k in 0..300u32 {
                db.append(&key(90000 + k * 10 + round), b"m");
                model
                    .entry(key(90000 + k * 10 + round))
                    .or_default()
                    .push(b"m".to_vec());
            }
            db.commit().unwrap();
            db.seal().unwrap();
        }
        db.settle().unwrap();
        let read_back = |db: &Db, when: &str| {
            let mut got: std::collections::BTreeMap<Vec<u8>, Vec<Vec<u8>>> =
                std::collections::BTreeMap::new();
            db.scan(
                b"",
                usize::MAX,
                kv(&mut |k, v| got.entry(k.to_vec()).or_default().push(v.to_vec())),
            )
            .unwrap();
            assert!(got == model, "mixed {mixed}: the merge's answers {when}");
        };
        read_back(&db, "after the merge");
        let (by_heads, by_records) = db.merge_key_sources();
        assert!(by_heads + by_records > 0, "a merge ran");
        if mixed {
            assert_eq!(
                by_heads, 0,
                "the records' pass: {by_heads} inputs off their heads"
            );
        } else {
            assert_eq!(
                by_records, 0,
                "every input's keys off its heads: {by_records} inputs off the records"
            );
        }
        db.close().unwrap();
        let db = Db::open(&d, common::options()).unwrap();
        read_back(&db, "after a reopen");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The segment work's loop plans a merge when none is in flight and a scan
/// has come since its last look (`Options::merge_plan_idle`): the chain
/// plans only at a landing, so a range left due when the last merge landed
/// with no scan before it -- the shape a burst's end leaves when no merge is
/// in flight -- stood for as long as the store was only read. Here the first
/// merge is held while two ranges become due, released with no scan, and
/// lands alone; then one scan, and with the option the loop merges the
/// range left, where without it the pieces stay.
#[test]
fn a_store_read_with_no_merge_in_flight_plans_one_in_its_loop() {
    for idle in [true, false] {
        let d = scratch(&format!("merge-idle-{idle}"));
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 32 << 10,
                partition_bytes: Some(32 << 10),
                l0_trigger: 2,
                merge_chains: true,
                merge_bytes_cap: 0,
                merge_plan_idle: idle,
                // One merge in flight, so the second range waits for the
                // held one's landing as the shape this is about does.
                merge_parallel: 1,
                // No third merge in a write-only stretch: the room is the
                // test's (`Options::merge_parallel_quiet`).
                merge_parallel_quiet: 0,
                // The in-core shape: a landing chains without a scan where
                // the gate is away from the raw form
                // (`Options::merge_chains_writes`), as it is under the
                // forced form, and the held merge's landing would plan
                // the range this leaves to the loop.
                merge_chains_writes: false,
                ..common::options()
            },
        )
        .unwrap();
        let key = |k: u32| format!("key-{k:05}").into_bytes();
        let mut keys: Vec<Vec<u8>> = (0..3000).map(key).collect();
        for k in &keys {
            db.append(k, b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let fences = partition_fences(&d);
        assert!(fences.len() >= 3, "partitions: {fences:?}");
        let (merges0, plans0) = (db.seal_waits().merges, db.seal_waits().plans);
        let in_range = |r: usize, round: u32, i: u32| -> Vec<u8> {
            let (lo, _) = &fences[r];
            [lo.as_slice(), format!("-{round}{i:03}").as_bytes()].concat()
        };
        // Every hold let go on any way out of the test, a failed assertion's unwind included (`Held`).
        let mut db = Held::new(db);
        db.hold_merge_landing(true);
        let rounds = [1usize, 1, 2, 2];
        for (round, &r) in rounds.iter().enumerate() {
            for i in 0..200u32 {
                let k = in_range(r, round as u32, i);
                db.append(&k, b"n");
                keys.push(k);
            }
            db.commit().unwrap();
            db.seal().unwrap();
        }
        wait_for("the seals' landings never planned", || {
            db.seal_waits().plans >= plans0 + rounds.len() as u64
        });
        // Released with no scan: the held merge lands and plans nothing.
        db.hold_merge_landing(false);
        wait_past("the held merge's landing", merges0, || {
            db.seal_waits().merges
        });
        // Kept (tests/data/sleeps.txt): an absence over a window: no further
        // merge before a scan; the loop's only mark of a look that planned
        // nothing is its once-a-second quiet look.
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(
            db.seal_waits().merges,
            merges0 + 1,
            "idle {idle}: nothing more merged before a scan"
        );
        let mut seen = 0usize;
        db.scan(b"", 5, kv(&mut |_, _| seen += 1)).unwrap();
        assert_eq!(seen, 5);
        let want = if idle { 2 } else { 1 };
        wait_for_with(
            || db.seal_waits().merges >= merges0 + want,
            || {
                format!(
                    "idle {idle}: {} merges landed, {want} expected",
                    db.seal_waits().merges - merges0
                )
            },
        );
        // Kept (tests/data/sleeps.txt): an absence over a window: no merge past
        // the ones counted; the loop's only mark of a look that planned nothing
        // is its once-a-second quiet look.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let pieces = seg_names(&d)
            .iter()
            .filter(|n| !n.starts_with("par-"))
            .count();
        assert_eq!(
            (db.seal_waits().merges - merges0, pieces),
            (want, if idle { 0 } else { 2 }),
            "idle {idle}: merges landed and pieces left"
        );
        hold_to(&db, &keys);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A merge's landing plans the next (`Options::merge_chains`). The planner
/// ran at a seal's durable landing alone, so a store that was only read
/// after a burst kept the burst's pieces for as long as it was read: under
/// a bound the full rewrite's pass met seventeen pieces a range with one
/// merge in flight and nothing to start the next. A range made due while a
/// held merge runs is merged by the landing's plan with no write after the
/// hold is lifted, and stays as it is with the chain off; and the cap on a
/// merge's bytes (`Options::merge_bytes_cap`) takes two ranges due at once
/// as two merges, one after the other, where no cap takes them as one. The
/// chain waits for reads -- a scan since the last landing -- and a store
/// that has only been written plans nothing at the landing, unless the
/// store is out of core under `Options::merge_chains_writes`, where the
/// chain runs through the write-only stretch too; in core that option
/// changes nothing.
#[test]
fn a_merges_landing_plans_the_next_and_a_cap_lands_a_range_at_a_time() {
    // (chain, cap, both ranges due at once, a scan before the landing,
    // chained through writes, the controller's gate) -> (pieces left,
    // merges landed).
    for (chain, cap, at_once, scan, writes, gate, left, merges) in [
        (true, 0u64, false, true, false, 0u8, 0usize, 2u64),
        (false, 0, false, true, false, 0, 2, 1),
        (true, 1, true, true, false, 0, 0, 2),
        (true, 0, true, true, false, 0, 0, 1),
        (true, 0, false, false, false, 0, 2, 1),
        (true, 0, false, false, true, 1, 0, 2),
        (true, 0, false, false, true, 0, 2, 1),
        (true, 0, false, false, false, 1, 2, 1),
    ] {
        let d = scratch(&format!(
            "merge-chain-{chain}-{cap}-{at_once}-{scan}-{writes}-{gate}"
        ));
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 32 << 10,
                partition_bytes: Some(32 << 10),
                l0_trigger: 2,
                merge_chains: chain,
                merge_bytes_cap: cap,
                merge_chains_writes: writes,
                // One merge in flight, which the counts below are of: with
                // two, the landing that finds the held merge running plans
                // a second over the other range.
                merge_parallel: 1,
                // No third merge in a write-only stretch: the room is the
                // test's (`Options::merge_parallel_quiet`).
                merge_parallel_quiet: 0,
                // The gate is the test's to set where it is not raw.
                zpages: if gate == 0 {
                    supdb::ZPages::default()
                } else {
                    supdb::ZPages::Off
                },
                ..common::options()
            },
        )
        .unwrap();
        if gate != 0 {
            db.zgate_set(gate);
        }
        let key = |k: u32| format!("key-{k:05}").into_bytes();
        let mut keys: Vec<Vec<u8>> = (0..3000).map(key).collect();
        for k in &keys {
            db.append(k, b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let fences = partition_fences(&d);
        assert!(fences.len() >= 3, "partitions: {fences:?}");
        let (merges0, plans0) = (db.seal_waits().merges, db.seal_waits().plans);
        // Keys new to a range, between its first two keys: its lower fence
        // and a suffix sorts above the fence and below every other key.
        let in_range = |r: usize, round: u32, i: u32| -> Vec<u8> {
            let (lo, hi) = &fences[r];
            let k = [lo.as_slice(), format!("-{round}{i:03}").as_bytes()].concat();
            assert!(k.as_slice() > lo.as_slice(), "{k:?} above {lo:?}");
            if let Some(h) = hi {
                assert!(k.as_slice() < h.as_slice(), "{k:?} below {h:?}");
            }
            k
        };
        // The merge's thread waits before returning while held, so the merge
        // the second seal's landing plans is in flight through the seals
        // after it, whose landings find it running and plan nothing.
        // Every hold let go on any way out of the test, a failed assertion's unwind included (`Held`).
        let mut db = Held::new(db);
        db.hold_merge_landing(true);
        let rounds: Vec<Vec<usize>> = if at_once {
            vec![vec![1, 2], vec![1, 2]]
        } else {
            vec![vec![1], vec![1], vec![2], vec![2]]
        };
        for (round, ranges) in rounds.iter().enumerate() {
            for &r in ranges {
                for i in 0..200u32 {
                    let k = in_range(r, round as u32, i);
                    db.append(&k, b"n");
                    keys.push(k);
                }
            }
            db.commit().unwrap();
            db.seal().unwrap();
        }
        // Every seal landed durable and made its plan: the planner's count,
        // never the clock.
        wait_for("the seals' landings never planned", || {
            db.seal_waits().plans >= plans0 + rounds.len() as u64
        });
        assert_eq!(db.seal_waits().merges, merges0, "nothing landed while held");
        // Reads around: a landing plans the next merge only where the
        // store's scan life moved since the last landing.
        if scan {
            let mut seen = 0usize;
            db.scan(b"", 5, kv(&mut |_, _| seen += 1)).unwrap();
            assert_eq!(seen, 5);
        }
        db.hold_merge_landing(false);
        // The segment work's own loop lands the merge and, with the chain,
        // plans and lands the next; a settle would join the merge itself and
        // plan nothing, so the loop is waited for by the merges it lands.
        wait_for_with(
            || db.seal_waits().merges >= merges0 + merges,
            || {
                format!("chain {chain} cap {cap} at once {at_once} scan {scan} writes {writes} gate {gate}: {} merges landed, {merges} expected", db.seal_waits().merges - merges0)
            },
        );
        db.settle().unwrap();
        let pieces = seg_names(&d)
            .iter()
            .filter(|n| !n.starts_with("par-"))
            .count();
        assert_eq!(
            pieces, left,
            "chain {chain} cap {cap} at once {at_once} scan {scan} writes {writes} gate {gate}: pieces left after the landings"
        );
        assert_eq!(
            db.seal_waits().merges - merges0,
            merges,
            "chain {chain} cap {cap} at once {at_once} scan {scan} writes {writes} gate {gate}: merges landed"
        );
        hold_to(&db, &keys);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Those of `names` that are pieces cut at the fences `lo` and `hi`.
fn pieces_at(names: &[String], (lo, hi): &(Vec<u8>, Option<Vec<u8>>)) -> Vec<String> {
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let hi = hi.as_deref().map(hex).unwrap_or_default();
    let tail = format!("-{}-{hi}.sup", hex(lo));
    let cut = |n: &&String| n.starts_with("pcs-") && n.ends_with(&tail);
    names.iter().filter(cut).cloned().collect()
}

/// The pieces on disk cut at range `r`'s fences, by their names.
fn pieces_of(d: &std::path::Path, fences: &Fences, r: usize) -> usize {
    pieces_at(&seg_names(d), &fences[r]).len()
}

/// The pieces of the range that holds the most, by one listing.
fn deepest_pieces(d: &std::path::Path, fences: &Fences) -> Vec<String> {
    let names = seg_names(d);
    let each = fences.iter().map(|f| pieces_at(&names, f));
    each.max_by_key(Vec::len).unwrap()
}

/// A store that nobody scans holds its ranges to a bounded depth. A seal
/// leaves a piece in every range and its landing starts one merge, here of
/// one range, so that twenty ranges would come to about twenty pieces each
/// if a merge's landing planned nothing. The landing plans the next merge while a range holds twice
/// the trigger's, scans or none.
#[test]
fn a_store_only_written_holds_every_range_to_a_bounded_depth() {
    let d = scratch("depth-bound");
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 32 << 10,
            partition_bytes: Some(32 << 10),
            l0_trigger: 4,
            merge_bytes_cap: 1,
            merge_parallel: 1,
            merge_parallel_quiet: 0,
            ..common::options()
        },
    )
    .unwrap();
    let keys: Vec<Vec<u8>> = (0..30_000u32)
        .map(|k| format!("key-{k:05}").into_bytes())
        .collect();
    for k in &keys {
        db.append(k, b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let fences = partition_fences(&d);
    assert!(fences.len() >= 20, "partitions: {}", fences.len());
    let first: Vec<&Vec<u8>> = fences
        .iter()
        .map(|(lo, _)| keys.iter().find(|k| *k >= lo).expect("a key"))
        .collect();
    let merges0 = db.seal_waits().merges;
    let mut most = 0;
    for round in 0..3 * fences.len() {
        for k in &first {
            db.put(k, b"n");
        }
        db.commit().unwrap();
        let plans = db.seal_waits().plans;
        db.seal().unwrap();
        // This round's own seal landed: a merge's landing plans too, after
        // it is counted out of flight, and a round that took that plan for
        // its seal's could end with the seal still to land its pieces in
        // the next.
        until_planned(&db, plans, 1);
        // Every range comes back under twice the trigger with no further
        // write, by the merges the seal's plan and their landings start.
        let deep = deepest_pieces(&d, &fences);
        assert!(
            deep.len() <= 8,
            "round {round}: a range held {} pieces: {deep:?}; the store's own {} in all, of {} names; a seal and a merge in flight {:?}; plans {} since {plans}",
            deep.len(),
            db.levels().1,
            seg_names(&d).iter().filter(|n| n.starts_with("pcs-")).count(),
            db.in_flight(),
            db.seal_waits().plans,
        );
        most = most.max(deep.len());
        until("every range merged to under eight pieces", &|| {
            deepest_pieces(&d, &fences).len() < 8 && db.stats().merges_in_flight == 0
        });
    }
    assert!(db.seal_waits().merges > merges0, "merges ran");
    assert!(most >= 4, "premise: the deepest range held {most} pieces");
    hold_to(&db, &keys);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The bytes of a store's segment files.
fn seg_bytes(db: &Db) -> u64 {
    db.partition_ranges().iter().map(|p| p.bytes).sum()
}

/// A range whose keys were deleted is merged without a flush, though its
/// deletes came in one seal and leave it one piece: a range is due once the
/// deletes over it are a quarter of its keys. A lone delete in a range rewrites nothing.
#[test]
fn a_range_of_deleted_keys_is_merged_without_a_flush() {
    let d = scratch("dead-ranges");
    let (mut db, _, full, n) = store_of_ranges(&d);
    let key = |i: u32| format!("key-{i:06}").into_bytes();
    let parts = db.partition_ranges();
    let merges0 = db.seal_waits().merges;
    let seal = |db: &mut Db| {
        db.commit().unwrap();
        let plans = db.seal_waits().plans;
        db.seal().unwrap();
        wait_past("the seal's plan", plans, || db.seal_waits().plans);
    };
    // The control: one delete a range.
    for p in &parts {
        let k = (0..n).map(key).find(|k| *k >= p.lo).expect("a key");
        db.delete(&k);
    }
    seal(&mut db);
    // Joins a merge the plan started, had it started one.
    db.settle().unwrap();
    assert_eq!(db.seal_waits().merges, merges0, "a lone delete a range");
    assert_eq!(db.levels().1, parts.len(), "its pieces stand");
    assert!(seg_bytes(&db) * 10 > full * 9);
    // Nine tenths of the store, in one batch.
    for i in 0..n / 10 * 9 {
        db.delete(&key(i));
    }
    seal(&mut db);
    wait_for_with(
        || seg_bytes(&db) * 4 < full,
        || {
            format!(
                "{} bytes of partitions stand of {full}, nine tenths deleted",
                seg_bytes(&db)
            )
        },
    );
    let mut left = 0;
    db.scan(b"", usize::MAX, kv(&mut |_, _| left += 1)).unwrap();
    let lone = parts.iter().filter(|p| p.lo >= key(n / 10 * 9)).count() as u32;
    assert_eq!(left, n / 10 - lone);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The store of `a_range_of_deleted_keys_is_merged_without_a_flush`, each
/// range a merge of its own, before a key of it is deleted: its options, its
/// partitions' bytes and its count of keys.
fn store_of_ranges(d: &std::path::Path) -> (Db, Options, u64, u32) {
    store_of_ranges_capped(d, 1, true)
}

/// The same, a merge taking ranges up to `cap` bytes, and the segment work
/// on a thread of its own where `thread`.
fn store_of_ranges_capped(d: &std::path::Path, cap: u64, thread: bool) -> (Db, Options, u64, u32) {
    const N: u32 = 20_000;
    let o = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(1 << 20),
        l0_trigger: 4,
        merge_bytes_cap: cap,
        publish_in_background: thread,
        merge_parallel: 1,
        merge_parallel_quiet: 0,
        ..common::options()
    };
    let mut db = Db::create(d, o.clone()).unwrap();
    let mut x = 1u64;
    let mut value = [0u8; 400];
    for i in 0..N {
        for b in value.as_chunks_mut::<8>().0 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x.to_le_bytes();
        }
        db.append(format!("key-{i:06}").as_bytes(), &value);
        if i % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels().1, 0, "no piece to begin with");
    assert!(db.partition_ranges().len() >= 5);
    let full = seg_bytes(&db);
    (db, o, full, N)
}

/// The store's keys below `to` deleted in one batch and sealed.
fn delete_below(db: &mut Db, to: u32) {
    for i in 0..to {
        db.delete(format!("key-{i:06}").as_bytes());
    }
    db.commit().unwrap();
    db.seal().unwrap();
}

/// A settle merges every range due by its deletes, and not the one in
/// flight alone: the chain of the landings (`collect`) ended with it, and a
/// store that stood still after it kept the dead values of every other range.
#[test]
fn a_settle_leaves_no_range_due_by_its_deletes() {
    let d = scratch("dead-settled");
    let (mut db, _, full, n) = store_of_ranges(&d);
    let merges = db.seal_waits().merges;
    db.hold_merge_start(true);
    delete_below(&mut db, n / 10 * 9);
    wait_for("a merge held at its start", || {
        db.stats().merges_in_flight == 1
    });
    db.hold_merge_start(false);
    db.settle().unwrap();
    let (parts, pieces) = db.levels();
    assert!(
        pieces <= 1 && seg_bytes(&db) * 4 < full,
        "{pieces} pieces over {parts} partitions, {} bytes of {full}, nine tenths deleted",
        seg_bytes(&db)
    );
    // The ranges it emptied are one, beside the last two.
    assert!(parts <= 3, "{:?}", db.partition_ranges());
    // Nothing more to do: a second settle merges nothing.
    let after = db.seal_waits().merges;
    assert!(after >= merges + 4, "a merge a range: {}", after - merges);
    db.settle().unwrap();
    assert_eq!(db.seal_waits().merges, after);
    let mut left = 0;
    db.scan(b"", usize::MAX, kv(&mut |_, _| left += 1)).unwrap();
    assert_eq!(left, n / 10);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The ranges the deletes emptied are given to their neighbours by a settle
/// whose first join lands the last merge that was due, as by one that merges
/// more: here one merge takes every range.
#[test]
fn a_settle_folds_what_the_merge_it_lands_emptied() {
    let d = scratch("dead-one-merge");
    let cap = Options::default().merge_bytes_cap;
    // The segment work on this thread, so that the settle lands the merge and
    // no look of the segment work's own, which joins what it emptied
    // (`Maint::collect`).
    let (mut db, _, _, n) = store_of_ranges_capped(&d, cap, false);
    let (merges, before) = (db.seal_waits().merges, db.levels().0);
    delete_below(&mut db, n / 10 * 9);
    db.settle().unwrap();
    assert_eq!(db.seal_waits().merges, merges + 1, "premise: one merge");
    let parts = db.levels().0;
    assert!(
        before >= 5 && parts <= 3,
        "{before}, then {:?}",
        db.partition_ranges()
    );
    let mut left = 0;
    db.scan(b"", usize::MAX, kv(&mut |_, _| left += 1)).unwrap();
    assert_eq!(left, n / 10);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Without the chain (`Options::merge_chains`) a settle joins what runs and
/// merges nothing more.
#[test]
fn a_settle_without_the_chain_merges_nothing_more() {
    let d = scratch("dead-unchained");
    let (db, o, _, n) = store_of_ranges(&d);
    db.close().unwrap();
    let o = Options {
        merge_chains: false,
        merge_plan_idle: false,
        ..o
    };
    let mut db = Db::open(&d, o).unwrap();
    db.hold_merge_start(true);
    delete_below(&mut db, n / 10 * 9);
    wait_for("a merge held at its start", || {
        db.stats().merges_in_flight == 1
    });
    // Its plan takes every range due, so these are due after it: held at
    // its start it has taken the pieces it takes.
    for i in 0..n / 10 * 9 {
        db.put(format!("key-{i:06}").as_bytes(), b"v");
        db.delete(format!("key-{i:06}").as_bytes());
    }
    db.commit().unwrap();
    let plans = db.seal_waits().plans;
    db.seal().unwrap();
    wait_past("the seal's plan", plans, || db.seal_waits().plans);
    db.hold_merge_start(false);
    db.settle().unwrap();
    assert!(db.levels().1 >= 4, "{:?}", db.levels());
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// `n` keys of four hundred bytes that do not compress, `seals` times over,
/// each a piece over every key.
fn whole_pieces(db: &mut Db, n: u32, seals: u32) {
    let mut x = 1u64;
    let mut value = [0u8; 400];
    for _ in 0..seals {
        for i in 0..n {
            for b in value.as_chunks_mut::<8>().0 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = x.to_le_bytes();
            }
            db.put(format!("key-{i:06}").as_bytes(), &value);
        }
        db.commit().unwrap();
        db.seal().unwrap();
    }
}

/// A settle merges deletes that were sealed at fences the live ranges do not
/// have: over a store with no partition, whose first partitioning landed
/// behind them or never came.
#[test]
fn a_settle_merges_deletes_sealed_at_no_live_range() {
    const N: u32 = 4_000;
    for seals in [4, 1] {
        let d = scratch(&format!("dead-wide-{seals}"));
        let o = Options {
            seal_bytes: 64 << 20,
            partition_bytes: Some(1 << 20),
            l0_trigger: 4,
            partition_on_flush: false,
            ..common::options()
        };
        let mut db = Db::create(&d, o).unwrap();
        db.hold_merge_landing(true);
        whole_pieces(&mut db, N, seals);
        let begun = usize::from(seals == 4);
        wait_for_with(
            || db.stats().merges_in_flight == begun && db.levels().1 == seals as usize,
            || format!("{:?}, {:?}", db.stats().merges_in_flight, db.levels()),
        );
        let full = u64::from(N) * 400;
        delete_below(&mut db, N);
        wait_for_with(
            || db.levels().1 == seals as usize + 1,
            || format!("{:?}", db.levels()),
        );
        assert_eq!(db.levels().0, 0, "premise: no partition yet");
        db.hold_merge_landing(false);
        db.settle().unwrap();
        assert_eq!(db.levels().1, 0, "{seals} seals: a piece left due");
        let left = seg_bytes(&db);
        assert!(left * 4 < full, "{seals} seals: {left} bytes of {full}");
        assert_eq!(db.scan(b"", usize::MAX, kv(&mut |_, _| ())).unwrap(), 0);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store whose lives are shorter than a second begins no merge of the
/// ranges it was opened with: the drop would throw it away, and the next
/// life would make it again.
#[test]
fn a_store_opened_for_a_moment_begins_no_merge() {
    let d = scratch("dead-moment");
    let (db, o, _, n) = store_of_ranges(&d);
    db.close().unwrap();
    let none = Options {
        compact: false,
        ..o.clone()
    };
    let mut db = Db::open(&d, none).unwrap();
    delete_below(&mut db, n / 10 * 9);
    db.settle().unwrap();
    let pieces = db.levels();
    drop(db);
    let began = std::time::Instant::now();
    let mut short = 0;
    while short < 5 {
        assert!(began.elapsed().as_secs() < 60, "premise: a short life");
        let life = std::time::Instant::now();
        let db = Db::open(&d, o.clone()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let (levels, begun) = (db.levels(), db.stats().merges_in_flight);
        if life.elapsed().as_millis() < 1_000 {
            assert_eq!((levels, begun), (pieces, 0), "life {short}");
            short += 1;
        }
        drop(db);
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A store opened with ranges due by their deletes merges them with nobody
/// reading or writing.
#[test]
fn a_store_opened_with_ranges_due_by_their_deletes_merges_them() {
    let d = scratch("dead-opened");
    let (db, o, full, n) = store_of_ranges(&d);
    db.close().unwrap();
    let none = Options {
        compact: false,
        ..o.clone()
    };
    let mut db = Db::open(&d, none).unwrap();
    delete_below(&mut db, n / 10 * 9);
    db.settle().unwrap();
    assert!(db.levels().1 >= 4, "pieces to open with: {:?}", db.levels());
    assert!(seg_bytes(&db) * 10 > full * 9, "nothing merged them");
    drop(db);
    let db = Db::open(&d, o).unwrap();
    wait_for_with(
        || seg_bytes(&db) * 4 < full,
        || format!("{} bytes of {full}, {:?}", seg_bytes(&db), db.levels()),
    );
    let mut left = 0;
    db.scan(b"", usize::MAX, kv(&mut |_, _| left += 1)).unwrap();
    assert_eq!(left, n / 10);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store appended to in small batches, each flushed, holds the few
/// partitions its bytes call for and not one a flush: small neighbours are
/// joined, each join leaving its bytes in a partition four times the size,
/// and neighbours that hold no key are made one.
#[test]
fn small_flushes_leave_few_partitions_and_a_store_emptied_one() {
    let d = scratch("join-small");
    let opts = || Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(1 << 20),
        ..common::options()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    let mut keys: Vec<Vec<u8>> = Vec::new();
    let mut most = 0;
    for round in 0..300u32 {
        for i in 0..10u32 {
            let k = format!("key-{round:04}-{i:02}").into_bytes();
            db.append(&k, b"twenty bytes of data");
            keys.push(k);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert_eq!(db.levels().1, 0, "round {round}: a piece left");
        most = most.max(db.levels().0);
    }
    assert!(db.promotions().0 >= 290, "each batch was promoted first");
    assert!(most <= 16, "{most} partitions of 300 flushes");
    hold_to(&db, &keys);
    drop(db);
    let mut db = Db::open(&d, opts()).unwrap();
    assert!(db.levels().0 <= 16);
    hold_to(&db, &keys);
    for k in &keys {
        db.delete(k);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "an emptied store");
    hold_to(&db, &[]);
    // The range it left takes keys anywhere.
    let keys = vec![b"a".to_vec(), b"key-0100".to_vec(), b"z".to_vec()];
    for k in &keys {
        db.append(k, b"n");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    hold_to(&db, &keys);
    drop(db);
    let db = Db::open(&d, opts()).unwrap();
    hold_to(&db, &keys);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A queue -- ascending keys, each deleted a window behind -- keeps the
/// window's bytes and partitions with no flush, whatever has passed
/// through it: the ranges behind the window are merged by their deletes,
/// and the empty partitions that leaves are made one.
#[test]
fn a_queue_never_flushed_holds_its_window() {
    let d = scratch("queue");
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 256 << 10,
            seal_max_pct: 0,
            partition_bytes: Some(256 << 10),
            ..common::options()
        },
    )
    .unwrap();
    const WINDOW: u32 = 10_000;
    const TURNS: u32 = 12;
    let key = |i: u32| format!("job-{i:08}").into_bytes();
    let value = [b'v'; 200];
    for i in 0..TURNS * WINDOW {
        db.append(&key(i), &value);
        if i >= WINDOW {
            db.delete(&key(i - WINDOW));
        }
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    let window = u64::from(WINDOW) * 212;
    // The merges its last landings chain have what they are due to do.
    wait_for_with(
        || seg_bytes(&db) < 3 * window && db.levels().0 < 40,
        || {
            format!(
                "{} bytes in {:?} partitions and pieces, a window of {window}",
                seg_bytes(&db),
                db.levels()
            )
        },
    );
    let mut first = Vec::new();
    db.scan(b"", 1, kv(&mut |k, _| first = k.to_vec())).unwrap();
    assert_eq!(first, key((TURNS - 1) * WINDOW));
    db.flush().unwrap();
    hold_to(
        &db,
        &((TURNS - 1) * WINDOW..TURNS * WINDOW)
            .map(key)
            .collect::<Vec<_>>(),
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// An ascending load whose batches near a table's size is promoted and
/// joined with nothing, however far a partition's target is above them: no
/// merge rewrites it.
#[test]
fn an_ordered_load_of_whole_tables_is_joined_by_no_merge() {
    let d = scratch("join-none");
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 128 << 10,
            partition_bytes: Some(1 << 20),
            ..common::options()
        },
    )
    .unwrap();
    let value = [b'v'; 1000];
    let mut keys = Vec::new();
    for round in 0..16u32 {
        for i in 0..64u32 {
            let k = format!("key-{round:04}-{i:03}").into_bytes();
            db.append(&k, &value);
            keys.push(k);
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    assert_eq!((db.seal_waits().merges, db.levels()), (0, (16, 0)));
    assert_eq!(db.ranges_given(), 0);
    hold_to(&db, &keys);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store of files' partitions' files' bytes, in key order.
fn partition_files(d: &std::path::Path) -> Vec<u64> {
    let mut of: Vec<(String, u64)> = std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().into_string().unwrap();
            let fence = n.strip_prefix("par-")?.strip_suffix(".sup")?;
            let lo = fence.split('-').nth(2)?.to_string();
            Some((lo, e.metadata().unwrap().len()))
        })
        .collect();
    of.sort();
    of.into_iter().map(|f| f.1).collect()
}

/// The partitions of the flushed store at `d` held to its live bytes, where
/// `small` is the file under which neighbours are joined
/// (`Maint::join_ranges`): none empty but the only one, and at most sixteen
/// small ones between two that are not.
fn hold_partitions(what: &str, db: &Db, d: &std::path::Path, small: u64) {
    let parts = db.partition_ranges();
    let bytes = partition_files(d);
    assert_eq!(bytes.len(), parts.len(), "{what}: a file each");
    let empty = parts.iter().filter(|p| p.keys == 0).count();
    assert!(
        empty == 0 || parts.len() == 1,
        "{what}: {empty} of {} partitions hold no key",
        parts.len()
    );
    let run = bytes
        .split(|b| *b >= small)
        .map(<[u64]>::len)
        .max()
        .unwrap_or(0);
    assert!(run <= 16, "{what}: {run} small of {bytes:?}");
}

/// Whatever pattern the deletes take, a flushed store's partitions are held
/// to its live bytes: a window over ascending keys, with every key behind
/// it deleted, all but one in a thousand and all but one in six; every
/// other stretch of the keys; and nine keys in ten drawn at random.
#[test]
fn a_flushed_stores_partitions_are_held_to_its_live_bytes() {
    const SHARE: u64 = (64 << 10) / 8;
    let key = |i: u32| format!("{i:016}").into_bytes();
    let value = [b'v'; 100];
    let mut held = 0;
    for (what, turns, step, gone) in [
        (
            "a window",
            12u32,
            1500u32,
            (|_, _| true) as fn(u32, u32) -> bool,
        ),
        ("a window, one in a thousand left", 12, 1500, |i, _| {
            i % 1000 != 0
        }),
        ("a window, one in six left", 12, 1500, |i, _| i % 6 != 0),
        ("every other stretch", 1, 18_000, |i, _| (i / 1500) % 2 == 1),
        ("nine in ten", 1, 18_000, |_, r| r % 10 != 0),
    ] {
        let d = scratch("held-to-live");
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 64 << 10,
                partition_bytes: Some(64 << 10),
                // Partitions are measured by their files (`partition_files`).
                ..common::files(common::options())
            },
        )
        .unwrap();
        let live = 4500;
        let mut keys = std::collections::BTreeSet::new();
        let mut draw = 7u32;
        let mut most = 0;
        for i in 0..live.max(step) {
            db.append(&key(i), &value);
            keys.insert(i);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        for t in 0..turns {
            for i in t * step..(t + 1) * step {
                if turns > 1 {
                    db.append(&key(live + i), &value);
                    keys.insert(live + i);
                }
                draw = draw.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                if gone(i, draw >> 16) {
                    db.delete(&key(i));
                    keys.remove(&i);
                }
            }
            db.commit().unwrap();
            db.flush().unwrap();
            hold_partitions(what, &db, &d, SHARE);
            most = most.max(db.partition_ranges().len());
        }
        held += most;
        let keys: Vec<Vec<u8>> = keys.into_iter().map(key).collect();
        hold_to(&db, &keys);
        drop(db);
        let db = Db::open(&d, common::options()).unwrap();
        hold_to(&db, &keys);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
    assert!(held > 20, "premise: the stores held partitions: {held}");
}

/// What stands over the partitions as an empty one's range is given away
/// reads what it read: a snapshot of before the deletes, a cursor in the
/// middle of the range, a handle, and a checkpoint made after it, opened
/// by itself; and a key written into the range is read from it.
#[test]
fn a_range_given_to_a_neighbour_moves_nothing_a_reader_holds() {
    for middle in [true, false] {
        let d = scratch("fold-readers");
        let copy = d.with_extension("copy");
        let _ = std::fs::remove_dir_all(&copy);
        let opts = || Options {
            seal_bytes: 32 << 10,
            partition_bytes: Some(32 << 10),
            ..common::options()
        };
        let mut db = Db::create(&d, opts()).unwrap();
        let keys: Vec<Vec<u8>> = (0..6000u32)
            .map(|k| format!("key-{k:05}").into_bytes())
            .collect();
        for k in &keys {
            db.append(k, b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        let fences = partition_fences(&d);
        let n = fences.len();
        assert!(n >= 6, "premise: {n} partitions");
        // Two ranges in the middle, which go up, or the last two, which
        // have none above and go down.
        let (a, b) = if middle { (2, 4) } else { (n - 2, n) };
        let lo = fences[a].0.clone();
        let hi = fences.get(b).map(|f| f.0.clone());
        let gone = |k: &Vec<u8>| *k >= lo && hi.as_ref().is_none_or(|h| k < h);
        let r = db.reader().unwrap();
        let before = db.reader().unwrap();
        before.snapshot();
        let mut from = lo.clone();
        from.extend(b"!");
        let walks = db.reader().unwrap();
        let mut cursor = walks.cursor(&from, usize::MAX);
        let first = cursor.next_value().unwrap().map(|(k, _)| k.to_vec());
        assert_eq!(first.as_ref(), keys.iter().find(|k| **k >= from), "premise");
        for k in keys.iter().filter(|k| gone(k)) {
            db.delete(k);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        let now = partition_fences(&d);
        assert_eq!(now.len(), n - 2, "middle {middle}: {now:?}");
        let wide = if middle {
            (fences[2].0.clone(), fences[4].1.clone())
        } else {
            (fences[n - 3].0.clone(), None)
        };
        assert!(now.contains(&wide), "middle {middle}: {now:?}");
        let mut seen = Vec::new();
        before
            .scan(b"", usize::MAX, kv(&mut |k, _| seen.push(k.to_vec())))
            .unwrap();
        assert!(seen == keys, "the snapshot: {} keys", seen.len());
        let mut rest = 1;
        while cursor.next_value().unwrap().is_some() {
            rest += 1;
        }
        let over = keys.iter().filter(|k| **k >= from).count();
        assert_eq!(rest, over, "the cursor");
        drop(cursor);
        drop(walks);
        drop(before);
        let left: Vec<Vec<u8>> = keys.iter().filter(|k| !gone(k)).cloned().collect();
        hold_to(&db, &left);
        let mut seen = Vec::new();
        r.scan(b"", usize::MAX, kv(&mut |k, _| seen.push(k.to_vec())))
            .unwrap();
        assert!(seen == left, "the handle: {} keys", seen.len());
        db.checkpoint(&copy).unwrap();
        db.append(&from, b"0");
        db.commit().unwrap();
        db.flush().unwrap();
        let mut with = left.clone();
        with.push(from);
        with.sort();
        hold_to(&db, &with);
        drop(r);
        drop(db);
        for (at, want) in [(&copy, &left), (&d, &with)] {
            let db = Db::open(at, opts()).unwrap();
            hold_to(&db, want);
            drop(db);
            let _ = std::fs::remove_dir_all(at);
        }
    }
}

/// Empty partitions are made one only where no piece lies over them, which
/// a fence taken away would leave aligned to none: with a piece over the
/// middle of five, the two below it are joined, the two above it go to the
/// partition above them, and it stays.
#[test]
fn an_empty_partition_under_a_piece_is_not_joined() {
    let d = scratch("join-under-piece");
    let opts = |join| Options {
        seal_bytes: 32 << 10,
        partition_bytes: Some(32 << 10),
        l0_trigger: 4,
        join_partitions: join,
        ..common::options()
    };
    let mut db = Db::create(&d, opts(false)).unwrap();
    let keys: Vec<Vec<u8>> = (0..6000u32)
        .map(|k| format!("key-{k:05}").into_bytes())
        .collect();
    for k in &keys {
        db.append(k, b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let fences = partition_fences(&d);
    assert!(fences.len() >= 7, "partitions: {}", fences.len());
    let end = &fences[5].0;
    for k in keys.iter().filter(|k| *k < end) {
        db.delete(k);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(partition_fences(&d), fences, "the premise: none joined");
    let empty = db.partition_ranges().iter().filter(|p| p.keys == 0).count();
    assert_eq!(empty, 5, "the premise: the first five hold no key");
    drop(db);
    let mut db = Db::open(&d, opts(true)).unwrap();
    let plans = db.seal_waits().plans;
    let k = [fences[2].0.as_slice(), b"-new"].concat();
    db.append(&k, b"n");
    db.commit().unwrap();
    db.seal().unwrap();
    wait_past("the seal's plan", plans, || db.seal_waits().plans);
    let now = partition_fences(&d);
    assert_eq!(now.len(), fences.len() - 3);
    assert_eq!(now[1], fences[2], "the range under the piece");
    assert_eq!(now[2], (fences[3].0.clone(), fences[5].1.clone()));
    assert_eq!(pieces_of(&d, &now, 1), 1, "the piece is aligned");
    let mut keys: Vec<_> = keys.into_iter().filter(|k| k >= end).collect();
    keys.push(k);
    hold_to(&db, &keys);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The capped run of due ranges a merge takes starts at the range that
/// holds the most pieces (`Maint::cap_due`), not at the lowest key: of two
/// ranges due at one plan, the higher, with four pieces, is merged before
/// the lower, with two. A third range's merge is held in flight while the
/// two are made due, and its landing's plan is the one read.
#[test]
fn a_capped_merge_takes_the_range_that_holds_the_most_pieces() {
    let (d, db, keys, fences) = capped_store("cap-most");
    let merges0 = db.seal_waits().merges;
    // Every hold let go on any way out of the test, a failed assertion's unwind included (`Held`).
    let mut db = Held::new(db);
    db.hold_merge_landing(true);
    let piece = |db: &mut Db, ranges: &[usize], keys: &[Vec<u8>]| {
        let plans = db.seal_waits().plans;
        piece_in(db, &fences, ranges, keys);
        until_planned(db, plans, 1);
    };
    for _ in 0..2 {
        piece(&mut db, &[1], &keys);
    }
    until("the first range's merge", &|| {
        db.stats().merges_in_flight == 1
    });
    for _ in 0..2 {
        piece(&mut db, &[2, 3], &keys);
    }
    for _ in 0..2 {
        piece(&mut db, &[3], &keys);
    }
    assert_eq!(
        (pieces_of(&d, &fences, 2), pieces_of(&d, &fences, 3)),
        (2, 4),
        "the premise: both due, the higher holding more"
    );
    // A scan, so the landing plans the next merge (`merge_chains`); the
    // merge it plans held before its landing, and nothing plans after it.
    let mut seen = 0usize;
    db.scan(b"", 5, kv(&mut |_, _| seen += 1)).unwrap();
    db.hold_merge_plan(true);
    db.hold_merge_landing(false);
    until("the plan after the first merge", &|| db.merge_plan_waits());
    assert_eq!(db.seal_waits().merges, merges0 + 1);
    db.hold_merge_landing(true);
    db.hold_merge_plan(false);
    until("the second merge", &|| db.stats().merges_in_flight == 1);
    db.hold_merge_plan(true);
    db.hold_merge_landing(false);
    until("the second merge's landing", &|| {
        db.seal_waits().merges == merges0 + 2
    });
    until("its inputs gone", &|| {
        pieces_of(&d, &fences, 2) == 0 || pieces_of(&d, &fences, 3) == 0
    });
    let left = (pieces_of(&d, &fences, 2), pieces_of(&d, &fences, 3));
    // The segment work let go before the verdict, so that a test that
    // fails ends.
    db.hold_merge_plan(false);
    assert_eq!(
        left,
        (2, 0),
        "the range of four pieces was merged, the range of two left for the next plan"
    );
    db.flush().unwrap();
    db.settle().unwrap();
    hold_to(&db, &keys);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A writer that outruns the merges does not starve a range: three ranges
/// take a piece each from every seal, merges land one at a time and slower
/// than the seals, and each of the three is merged once before any is
/// merged twice. Taken from the lowest key, the run merged the first
/// range each time it reached the trigger and never reached the others.
#[test]
fn due_ranges_are_each_merged_once_before_any_is_merged_twice() {
    let (d, db, keys, fences) = capped_store("cap-starve");
    let all = [1usize, 2, 3];
    let merges0 = db.seal_waits().merges;
    let mut seen: std::collections::HashSet<String> = seg_names(&d).into_iter().collect();
    // Every hold let go on any way out of the test, a failed assertion's unwind included (`Held`).
    let mut db = Held::new(db);
    db.hold_merge_landing(true);
    let piece = |db: &mut Db, keys: &[Vec<u8>]| piece_in(db, &fences, &all, keys);
    // Two seals make all three due, and the first merge is held in flight
    // through two more.
    for _ in 0..4 {
        let plans = db.seal_waits().plans;
        piece(&mut db, &keys);
        until_planned(&db, plans, 1);
    }
    assert_eq!(db.stats().merges_in_flight, 1);
    let mut merged: Vec<usize> = Vec::new();
    for step in 0..4u64 {
        // The merge in flight, held before its landing with its
        // partition written: which range it took.
        merged.push(merging(&d, &fences, &all, &mut seen));
        // It lands, and the plan after it waits (a scan since the last
        // landing, so that there is one: `merge_chains`).
        let mut n = 0usize;
        db.scan(b"", 5, kv(&mut |_, _| n += 1)).unwrap();
        db.hold_merge_plan(true);
        db.hold_merge_landing(false);
        until("the plan after a merge", &|| db.merge_plan_waits());
        assert_eq!(db.seal_waits().merges, merges0 + step + 1);
        // The writer goes on: a piece more in every range, handed while
        // the plan waits and landed beside the merge the plan starts: the
        // plan that waits is made, and the seal's own.
        let plans = db.seal_waits().plans;
        piece(&mut db, &keys);
        db.hold_merge_landing(true);
        db.hold_merge_plan(false);
        until("the next merge", &|| db.stats().merges_in_flight == 1);
        until_planned(&db, plans, 2);
    }
    let mut first = merged[..3].to_vec();
    first.sort_unstable();
    assert_eq!(
        first,
        all.to_vec(),
        "merged in turn {merged:?}: a range merged twice before another once"
    );
    db.hold_merge_landing(false);
    db.flush().unwrap();
    db.settle().unwrap();
    hold_to(&db, &keys);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The chain through a write-only stretch runs only where the writer's
/// block forms do not cover the store (`Maint::forms_uncovered`). The
/// store is out of core by
/// the test's gate and chains through writes; two ranges are made due in
/// turn with the first merge held before its landing, and nothing reads
/// between the last seal's landing and the merge's, so the landing plans
/// the second range's merge only through the chain. A writer that has
/// scanned and holds a form for every block its pieces overlay leaves the
/// second range to the seals' plans; one whose store was never scanned, has
/// no block cache or files none at its commits, has a budget given or its
/// own bound, has given its forms up for the merge path, or has made as many
/// point reads as the burst makes writes, chains as before; one that has made
/// a single point read does not.
#[test]
fn a_burst_the_writers_forms_cover_is_not_chained_through() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Store {
        Covered,
        NeverScanned,
        NoCache,
        NoCommitForms,
        BudgetGiven,
        BudgetBound,
        FormsOff,
        /// Covered, and as many point reads made before the burst as it
        /// makes writes.
        PointReads,
        /// Covered, and one, which the burst's writes soon outnumber.
        PointRead,
        /// A shared live table (`Atomicity::Write`), a handle that
        /// writes alive through the burst: no form is kept over one, so no
        /// block the pieces overlay is covered.
        Shared,
    }
    for (store, left, merges) in [
        (Store::Covered, 2usize, 1u64),
        (Store::NeverScanned, 0, 2),
        (Store::NoCache, 0, 2),
        (Store::NoCommitForms, 0, 2),
        (Store::BudgetGiven, 0, 2),
        (Store::BudgetBound, 0, 2),
        (Store::FormsOff, 0, 2),
        (Store::PointReads, 0, 2),
        (Store::PointRead, 2, 1),
        (Store::Shared, 0, 2),
    ] {
        let d = scratch(&format!("chain-covered-true-{store:?}"));
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 32 << 10,
                partition_bytes: Some(32 << 10),
                l0_trigger: 2,
                merge_chains: true,
                merge_chains_writes: true,
                // The planners here are the seals' landings and the chain.
                // The scans below would have the segment work's loop plan
                // as well (`Options::merge_plan_idle`), and its plan is
                // counted with the landings': where it was counted after
                // `plans0` was read, the wait for four plans ended with
                // three seals landed, the hold came off, and the last
                // seal's landing found the first merge finished and planned
                // the second range itself -- three runs in a hundred of the
                // covered store alone, and every run with
                // the last landing held back.
                merge_plan_idle: false,
                merge_parallel: 1,
                merge_parallel_quiet: 0,
                zpages: supdb::ZPages::Off,
                scan_block_cache: store != Store::NoCache,
                scan_cache_ahead: false,
                commit_forms: store != Store::NoCommitForms,
                scan_cache_bytes: if store == Store::BudgetGiven {
                    1 << 20
                } else {
                    0
                },
                // A kilobyte the first forms pass, and no room to grow into.
                scan_cache_auto_bytes: if store == Store::BudgetBound {
                    1 << 10
                } else {
                    0
                },
                scan_cache_auto_room: store != Store::BudgetBound,
                // Two scans a window, and the regime flips at its end.
                scan_forms_off_window: 2,
                scan_forms_off_flip: store == Store::FormsOff,
                scan_forms_off_stale_writes: 0,
                sync: if store == Store::Shared {
                    supdb::SyncPolicy::Unlogged
                } else {
                    common::options().sync
                },
                atomicity: if store == Store::Shared {
                    supdb::Atomicity::Write
                } else {
                    supdb::Atomicity::Batch
                },
                ..common::options()
            },
        )
        .unwrap();
        // Out of core by the census, or by the compact form's gate where
        // the writer is to give its forms up, which it does only there.
        db.zgate_set(if store == Store::FormsOff { 2 } else { 1 });
        let key = |k: u32| format!("key-{k:05}").into_bytes();
        let mut keys: Vec<Vec<u8>> = (0..3000).map(key).collect();
        for k in &keys {
            db.append(k, b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let fences = partition_fences(&d);
        assert!(fences.len() >= 3, "partitions: {fences:?}");
        let scan = |db: &Db| {
            let mut seen = 0usize;
            db.scan(b"", 3000, kv(&mut |_, _| seen += 1)).unwrap();
            assert!(seen >= 3000);
        };
        if store != Store::NeverScanned {
            scan(&db);
        }
        // A point read probes every piece over its key, forms or none.
        let points = match store {
            Store::PointReads => 1000,
            Store::PointRead => 1,
            _ => 0,
        };
        for k in 0..points {
            assert_eq!(db.count(&key(k)).unwrap(), 1);
        }
        // The handle whose write shares the table, held to the test's end
        // and writing through the burst.
        let writing = if store == Store::Shared {
            let h = db.reader().unwrap();
            // In a range the burst makes due, so that its piece is merged
            // with the burst's.
            let k = [fences[1].0.as_slice(), b"-handle"].concat();
            assert!(!h.put(&k, b"h").unwrap());
            db.commit().unwrap();
            assert!(h.put(&k, b"h").unwrap());
            assert!(db.live_shared());
            keys.push(k.clone());
            Some((h, k))
        } else {
            None
        };
        let (merges0, plans0) = (db.seal_waits().merges, db.seal_waits().plans);
        let in_range = |r: usize, round: u32, i: u32| -> Vec<u8> {
            let (lo, hi) = &fences[r];
            let k = [lo.as_slice(), format!("-{round}{i:03}").as_bytes()].concat();
            assert!(k.as_slice() > lo.as_slice(), "{k:?} above {lo:?}");
            if let Some(h) = hi {
                assert!(k.as_slice() < h.as_slice(), "{k:?} below {h:?}");
            }
            k
        };
        // Every hold let go on any way out of the test, a failed assertion's unwind included (`Held`).
        let mut db = Held::new(db);
        db.hold_merge_landing(true);
        let rounds = [1usize, 1, 2, 2];
        for (round, &r) in rounds.iter().enumerate() {
            for i in 0..200u32 {
                let k = in_range(r, round as u32, i);
                db.append(&k, b"n");
                keys.push(k);
            }
            // The handle writes in every round, in the round's range: one
            // alive and idle would hold no table shared, and the seals
            // would make the writer's.
            if let Some((h, _)) = &writing {
                let k = [fences[r].0.as_slice(), b"-handle"].concat();
                assert!(
                    h.put(&k, b"h").unwrap(),
                    "round {round}: the handle's write"
                );
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
            db.commit().unwrap();
            // A scan over the first round's writes, before its seal: the
            // writer's forms for the blocks they fall in, and the second
            // scan of the window that puts the forms off where it flips.
            // Every seal's landing after it finds the scan life it left.
            if round == 0 && store != Store::NeverScanned {
                scan(&db);
            }
            db.seal().unwrap();
        }
        wait_for("the seals' landings never planned", || {
            db.seal_waits().plans >= plans0 + rounds.len() as u64
        });
        assert_eq!(db.seal_waits().merges, merges0, "nothing landed while held");
        // The premise of the cases a state of the cache makes.
        match store {
            Store::BudgetBound => assert!(
                db.stats().reader.cache_bindings > 0,
                "{store:?}: the writer's budget bound"
            ),
            Store::FormsOff => assert!(
                db.forms_off_counts()[0] > 0,
                "{store:?}: the writer gave its forms up: {:?}",
                db.forms_off_counts()
            ),
            Store::Covered => assert_eq!(
                (db.stats().reader.cache_bindings, db.forms_off_counts()[0]),
                (0, 0),
                "{store:?}: nothing bound and no forms given up"
            ),
            _ => {}
        }
        db.hold_merge_landing(false);
        wait_for_with(
            || db.seal_waits().merges >= merges0 + merges,
            || {
                format!(
                    "{store:?}: {} merges landed, {merges} expected",
                    db.seal_waits().merges - merges0
                )
            },
        );
        db.settle().unwrap();
        let pieces = seg_names(&d)
            .iter()
            .filter(|n| !n.starts_with("par-"))
            .count();
        assert_eq!(pieces, left, "{store:?}: pieces left after the landings");
        assert_eq!(
            db.seal_waits().merges - merges0,
            merges,
            "{store:?}: merges landed"
        );
        hold_to(&db, &keys);
        if store == Store::Shared {
            assert!(db.live_shared(), "the handle's table was left under it");
        }
        drop(writing);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A third merge in flight only while the writer's commits see no read
/// and the compact form is installed (`Options::merge_parallel_quiet` at
/// three over `merge_parallel` at two). Three ranges are made due in turn
/// with every merge held before its landing: with the commits of a
/// write-only stretch under the forced form the third starts beside the
/// two, and it does not where the option is off, where a point read comes
/// before every commit, where a read through the writer or a handle comes
/// after the last commit and before the seal whose landing would plan it,
/// or where the store reads the raw form. Released, every merge
/// lands, the partitions tile, and every key reads back.
#[test]
fn a_third_merge_runs_only_in_a_stretch_of_writes_nobody_reads() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Reads {
        Off,
        None,
        BeforeEachCommit,
        WriterAfterLastCommit,
        HandleAfterLastCommit,
        RawForm,
    }
    for case in [
        Reads::Off,
        Reads::None,
        Reads::BeforeEachCommit,
        Reads::WriterAfterLastCommit,
        Reads::HandleAfterLastCommit,
        Reads::RawForm,
    ] {
        let raw = case == Reads::RawForm;
        let d = scratch(&format!("merge-quiet-{case:?}"));
        let opts = || Options {
            seal_bytes: 32 << 10,
            partition_bytes: Some(32 << 10),
            l0_trigger: 2,
            merge_parallel: 2,
            merge_parallel_quiet: if case == Reads::Off { 0 } else { 3 },
            zpages: if raw {
                supdb::ZPages::Off
            } else {
                supdb::ZPages::Always
            },
            zpages_min_bytes: 0,
            ..common::options()
        };
        let mut db = Db::create(&d, opts()).unwrap();
        let key = |k: u32| format!("key-{k:05}").into_bytes();
        let mut keys: Vec<Vec<u8>> = (0..4000).map(key).collect();
        for k in &keys {
            db.append(k, b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let fences = partition_fences(&d);
        assert!(fences.len() >= 4, "partitions: {fences:?}");
        let (merges0, plans0) = (db.seal_waits().merges, db.seal_waits().plans);
        let quiet0 = db.seal_waits().merges_quiet;
        let in_range = |r: usize, round: u32, i: u32| -> Vec<u8> {
            let (lo, hi) = &fences[r];
            let k = [lo.as_slice(), format!("-{round}{i:03}").as_bytes()].concat();
            if let Some(h) = hi {
                assert!(k.as_slice() < h.as_slice(), "{k:?} below {h:?}");
            }
            k
        };
        let handle = db.reader().unwrap();
        // Every hold let go on any way out of the test, a failed assertion's unwind included (`Held`).
        let mut db = Held::new(db);
        db.hold_merge_landing(true);
        // Ranges 1, 2 and 3 twice each: each second seal makes one due.
        let rounds = [1usize, 1, 2, 2, 3, 3];
        for (round, &r) in rounds.iter().enumerate() {
            for i in 0..200u32 {
                let k = in_range(r, round as u32, i);
                db.append(&k, b"n");
                keys.push(k);
            }
            if case == Reads::BeforeEachCommit {
                let mut n = 0;
                db.read_all(&keys[0], vf(&mut |_| n += 1)).unwrap();
                assert_eq!(n, 1);
            }
            db.commit().unwrap();
            if round == rounds.len() - 1 {
                let mut n = 0;
                match case {
                    Reads::WriterAfterLastCommit => {
                        db.read_all(&keys[1], vf(&mut |_| n += 1)).unwrap();
                        assert_eq!(n, 1);
                    }
                    Reads::HandleAfterLastCommit => {
                        handle.read_all(&keys[1], vf(&mut |_| n += 1)).unwrap();
                        assert_eq!(n, 1);
                    }
                    _ => {}
                }
            }
            db.seal().unwrap();
        }
        wait_for_with(
            || db.seal_waits().plans >= plans0 + rounds.len() as u64,
            || format!("{case:?}: the seals' landings never planned"),
        );
        let want = if case == Reads::None { 3 } else { 2 };
        assert_eq!(
            db.stats().merges_in_flight,
            want,
            "{case:?}: merges in flight while held"
        );
        assert_eq!(
            db.seal_waits().merges_quiet - quiet0,
            want as u64 - 2,
            "{case:?}: merges started past the two"
        );
        assert_eq!(
            db.seal_waits().merges,
            merges0,
            "{case:?}: nothing landed while held"
        );
        db.hold_merge_landing(false);
        drop(handle);
        db.settle().unwrap();
        assert_eq!(db.stats().merges_in_flight, 0, "{case:?}: settled");
        db.flush().unwrap();
        db.settle().unwrap();
        let after = partition_fences(&d);
        for w in after.windows(2) {
            assert_eq!(
                w[0].1.as_ref(),
                Some(&w[1].0),
                "{case:?}: the partitions tile: {after:?}"
            );
        }
        hold_to(&db, &keys);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Merges in flight beside each other (`Options::merge_parallel`). A
/// merge held before its landing over one range, and a second range made
/// due while it runs: at one the second waits, at two it starts beside the
/// first, and at three a range the first holds made due again by pieces
/// sealed after it started is not merged a second time beside it. Nothing
/// lands while held; released, both land, the partitions tile, every key
/// reads back, and the store reopens to the same keys.
#[test]
fn a_second_merge_runs_beside_the_first_over_ranges_it_does_not_hold() {
    for par in [1usize, 2, 3] {
        let d = scratch(&format!("merge-parallel-{par}"));
        let opts = || Options {
            seal_bytes: 32 << 10,
            partition_bytes: Some(32 << 10),
            l0_trigger: 2,
            merge_parallel: par,
            // No third merge in a write-only stretch: the room is the
            // test's (`Options::merge_parallel_quiet`).
            merge_parallel_quiet: 0,
            // The in-core shape: under the forced form the gate is away
            // from the raw form from the start, and a landing there chains
            // without a scan (`Options::merge_chains_writes`). Where the
            // segment work's loop landed the released merge before the
            // settle asked for it, the chain planned the ranges the test
            // counts as left, and three merges landed where it counts one;
            // where the settle landed it, nothing chained.
            merge_chains_writes: false,
            ..common::options()
        };
        let mut db = Db::create(&d, opts()).unwrap();
        let key = |k: u32| format!("key-{k:05}").into_bytes();
        let mut keys: Vec<Vec<u8>> = (0..3000).map(key).collect();
        for k in &keys {
            db.append(k, b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let fences = partition_fences(&d);
        assert!(fences.len() >= 3, "partitions: {fences:?}");
        let (merges0, plans0) = (db.seal_waits().merges, db.seal_waits().plans);
        let beside0 = db.seal_waits().merges_beside;
        let in_range = |r: usize, round: u32, i: u32| -> Vec<u8> {
            let (lo, hi) = &fences[r];
            let k = [lo.as_slice(), format!("-{round}{i:03}").as_bytes()].concat();
            if let Some(h) = hi {
                assert!(k.as_slice() < h.as_slice(), "{k:?} below {h:?}");
            }
            k
        };
        // Range 1 twice, which starts the first merge, held; range 2 twice,
        // due beside it; range 1 twice more, due again under the first.
        // Every hold let go on any way out of the test, a failed assertion's unwind included (`Held`).
        let mut db = Held::new(db);
        db.hold_merge_landing(true);
        let rounds = [1usize, 1, 2, 2, 1, 1];
        for (round, &r) in rounds.iter().enumerate() {
            for i in 0..200u32 {
                let k = in_range(r, round as u32, i);
                db.append(&k, b"n");
                keys.push(k);
            }
            db.commit().unwrap();
            db.seal().unwrap();
        }
        wait_for_with(
            || db.seal_waits().plans >= plans0 + rounds.len() as u64,
            || format!("par {par}: the seals' landings never planned"),
        );
        let want = par.min(2);
        assert_eq!(
            db.stats().merges_in_flight,
            want,
            "par {par}: merges in flight while held"
        );
        assert_eq!(
            db.seal_waits().merges,
            merges0,
            "par {par}: nothing landed while held"
        );
        assert_eq!(
            db.seal_waits().merges_beside - beside0,
            want as u64 - 1,
            "par {par}: merges started beside another"
        );
        db.hold_merge_landing(false);
        db.settle().unwrap();
        assert_eq!(db.stats().merges_in_flight, 0, "par {par}: settled");
        assert_eq!(
            db.seal_waits().merges - merges0,
            want as u64,
            "par {par}: the merges in flight landed"
        );
        db.flush().unwrap();
        db.settle().unwrap();
        let after = partition_fences(&d);
        for w in after.windows(2) {
            assert_eq!(
                w[0].1.as_ref(),
                Some(&w[1].0),
                "par {par}: the partitions tile: {after:?}"
            );
        }
        hold_to(&db, &keys);
        drop(db);
        let db = Db::open(&d, opts()).unwrap();
        hold_to(&db, &keys);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Every value a key holds, read through the writer.
fn values_of(db: &Db, k: &[u8]) -> Vec<Vec<u8>> {
    let mut got: Vec<Vec<u8>> = Vec::new();
    db.read_all(k, vf(&mut |v| got.push(v.to_vec())))
        .unwrap_or_else(|e| panic!("read of {:?}: {e}", String::from_utf8_lossy(k)));
    got
}

/// A piece cut at fences a re-cut replaced, beside a newer piece cut at
/// the new ones. The first partitioning is planned against an
/// unpartitioned store, and the merge it starts joins a merge in flight
/// first, whose landing is a first partitioning of its own: the plan goes
/// on with no fences, and cuts the store again from every key at fences
/// that are no refinement of the ones standing. A piece sealed while it
/// runs is cut at the old fences; a piece sealed after its landing, at the
/// new; and a new range opens below the old piece's fence, so the two
/// sorted by fence put the newer piece ahead of the older one, a read took
/// the older piece's tombstone as the newest source and answered the value
/// before the last put, and the merge that folded the two wrote it, which
/// is the wrong answer the differential fuzz found under load. Built here by
/// holding the first merge before its landing, making the planner join it,
/// and holding the re-cut before it reads anything while the old piece is
/// sealed: every key reads its last put through the writer, a handle and
/// a scan, before the merge that folds the pieces, after it and after a
/// reopen.
#[test]
fn a_piece_cut_at_fences_a_re_cut_replaced_reads_older_than_the_pieces_after_it() {
    let d = scratch("re-cut");
    let opts = || Options {
        // Seals where the test asks for them, and partitions of a few
        // dozen kilobytes, so that a merge from every key cuts by its
        // inputs' bytes and the re-cut, whose inputs are one copy of the
        // keys where the first partitioning's are two, cuts coarser.
        seal_bytes: 64 << 20,
        partition_bytes: Some(64 << 10),
        l0_trigger: 2,
        // One merge in flight, a merge where the store has none, and no
        // merge planned at a merge's landing: what plans is the seal the
        // test asks for.
        merge_parallel: 1,
        // No third merge in a write-only stretch: the room is the
        // test's (`Options::merge_parallel_quiet`).
        merge_parallel_quiet: 0,
        promote: false,
        merge_chains: false,
        // The keys go to the memtable, not to a run of ordered ingest.
        direct_ingest: false,
        ..common::options()
    };
    let db = Db::create(&d, opts()).unwrap();
    let n = 4000u32;
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    let val = |tag: &str| format!("{tag:-<64}").into_bytes();
    // Two pieces of every key, a scrambled order, and the second piece's
    // landing starts the first partitioning, held before its landing.
    // Every hold let go on any way out of the test, a failed assertion's unwind included (`Held`).
    let mut db = Held::new(db);
    db.hold_merge_landing(true);
    for tag in ["a", "b"] {
        for i in 0..n {
            db.put(&key((i * 7919) % n), &val(tag));
        }
        db.commit().unwrap();
        db.seal().unwrap();
    }
    // At its landing's hold, and so past the hold at its start that the
    // re-cut sets below: counted in flight, a merge's thread may not yet
    // have reached that hold, and one that had not was held at its start
    // for good, the planner's join waiting on it.
    wait_for("the first partitioning, at its landing", || {
        db.stats().merges_in_flight == 1 && db.merge_waits_at_landing()
    });
    // A third piece, sealed with the store unpartitioned: its landing plans
    // the first partitioning again and joins the one in flight first.
    for i in (0..n).step_by(97) {
        db.put(&key(i), &val("c"));
    }
    db.commit().unwrap();
    db.plan_joins_merge(true);
    db.seal().unwrap();
    wait_for("the planner's join", || db.merge_plan_joining());
    db.hold_merge_start(true);
    db.hold_merge_landing(false);
    wait_for("the re-cut started after the first landed", || {
        !db.merge_plan_joining() && db.stats().merges_in_flight == 1
    });
    db.plan_joins_merge(false);
    let old = partition_fences(&d);
    assert!(old.len() >= 4, "the first partitioning: {old:?}");
    assert_eq!(
        db.levels(),
        (old.len(), 1),
        "the partitions and the third piece"
    );
    // A key at each old partition's lower fence, put while the re-cut holds,
    // in a piece cut at the old fences.
    let probes: Vec<Vec<u8>> = old.iter().skip(1).map(|f| f.0.clone()).collect();
    let plans = db.seal_waits().plans;
    for k in &probes {
        db.put(k, &val("old"));
    }
    db.commit().unwrap();
    db.seal().unwrap();
    wait_past("the old piece's landing", plans, || db.seal_waits().plans);
    // Counted once the landing has published and retired its inputs.
    let merges = db.seal_waits().merges;
    db.hold_merge_start(false);
    wait_past("the re-cut's landing", merges, || db.seal_waits().merges);
    let new = partition_fences(&d);
    let straddled: Vec<&Vec<u8>> = probes
        .iter()
        .filter(|k| !new.iter().any(|f| &f.0 == *k))
        .collect();
    assert!(
        !straddled.is_empty(),
        "a new partition opens below an old fence: old {old:?}, new {new:?}"
    );
    // The same keys put again, in a piece cut at the new fences; its landing
    // plans the merge that folds the two, held before it reads anything.
    db.hold_merge_start(true);
    let plans = db.seal_waits().plans;
    for k in &probes {
        db.put(k, &val("new"));
    }
    db.commit().unwrap();
    db.seal().unwrap();
    wait_past("the new piece's landing", plans, || db.seal_waits().plans);
    let want = vec![val("new")];
    let read_back = |db: &Db, when: &str| {
        let h = db.reader().unwrap();
        for k in &probes {
            let name = String::from_utf8_lossy(k).into_owned();
            assert_eq!(
                values_of(db, k),
                want,
                "{when}: the writer's read of {name}"
            );
            let mut got: Vec<Vec<u8>> = Vec::new();
            h.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
            assert_eq!(got, want, "{when}: a handle's read of {name}");
            let mut scanned: Vec<Vec<u8>> = Vec::new();
            db.scan(
                k,
                1,
                kv(&mut |sk, v| {
                    assert_eq!(sk, k.as_slice(), "{when}: the scan from {name}");
                    scanned.push(v.to_vec());
                }),
            )
            .unwrap();
            assert_eq!(scanned, want, "{when}: the scan from {name}");
        }
    };
    read_back(&db, "beside the old piece");
    db.hold_merge_start(false);
    db.settle().unwrap();
    read_back(&db, "the pieces folded");
    db.flush().unwrap();
    read_back(&db, "flushed");
    drop(db);
    let db = Db::open(&d, opts()).unwrap();
    read_back(&db, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Keys that agree in their first sixteen bytes are cut between as keys
/// that part within them are. A fence was a key's first sixteen bytes, so
/// a store of URLs, of paths or of ids behind a tenant's prefix had no
/// fence its cuts could land on and stayed one partition whatever it
/// grew to: every merge rewrote the store, and nothing merged beside
/// another. Four hundred thousand keys of each shape, loaded, flushed and
/// settled, come to a dozen partitions or more, none past twice
/// `partition_bytes`; the numbered keys are the control, which partitioned
/// before a fence could be longer than a word.
#[test]
fn keys_sharing_a_long_prefix_partition_as_keys_that_part_early_do() {
    type Shape = (&'static str, fn(u32) -> String);
    let shapes: [Shape; 3] = [
        ("numbered", |i| format!("{i:016}")),
        ("urls", |i| format!("https://example.com/u/{i:016}")),
        ("tenant", |i| format!("tenant-00000042/{i:016}")),
    ];
    const PARTITION: usize = 4 << 20;
    for (name, key) in shapes {
        let d = scratch(&format!("long-prefix-{name}"));
        let mut db = Db::create(
            &d,
            Options {
                sync: supdb::SyncPolicy::EveryN(1_000_000),
                seal_bytes: 2 << 20,
                partition_bytes: Some(PARTITION),
                ..common::options()
            },
        )
        .unwrap();
        let n = 400_000u32;
        let value = [b'v'; 100];
        // In an order that is not the keys', so that the load seals
        // pieces over every range and the merges cut them.
        for j in 0..n {
            let i = (j as u64 * 2_654_435_761 % n as u64) as u32;
            db.put(key(i).as_bytes(), &value);
            if j % 1000 == 999 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let parts = db.partition_ranges();
        let largest = parts.iter().map(|p| p.bytes).max().unwrap_or(0);
        assert!(
            parts.len() >= 12 && largest <= 2 * PARTITION as u64,
            "{name}: {} partitions, the largest of {largest} bytes",
            parts.len()
        );
        assert_eq!(
            parts.iter().map(|p| p.keys).sum::<usize>(),
            n as usize,
            "{name}: the partitions' keys"
        );
        // The partitions tile the key space, each fence above the last.
        assert!(parts[0].lo.is_empty() && parts[parts.len() - 1].hi.is_none());
        for w in parts.windows(2) {
            assert_eq!(
                w[0].hi.as_ref(),
                Some(&w[1].lo),
                "{name}: a boundary is one value"
            );
            assert!(w[0].lo < w[1].lo, "{name}: fences in order");
        }
        // Every key reads at its partition, and a scan crosses every
        // boundary once.
        for i in (0..n).step_by(997) {
            let mut seen = 0;
            db.read_all(key(i).as_bytes(), vf(&mut |_| seen += 1))
                .unwrap();
            assert_eq!(seen, 1, "{name}: key {i}");
        }
        let mut count = 0u32;
        let mut last: Vec<u8> = Vec::new();
        db.scan(
            b"",
            usize::MAX,
            kv(&mut |k, _| {
                assert!(last.as_slice() < k, "{name}: the scan's order");
                last = k.to_vec();
                count += 1;
            }),
        )
        .unwrap();
        assert_eq!(count, n, "{name}: the scan's keys");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A partition of large values is split by its bytes. The cut has a floor
/// in keys, so that small partitions are not cut to slivers, and the floor
/// is itself held to 4 MiB: a thousand keys of 64 KiB values are 64 MiB,
/// which the merge that writes them holds in memory until its output's
/// finish.
/// The store is partitioned on a few keys first, since the first
/// partitioning is cut by bytes alone.
#[test]
fn a_partition_of_large_values_is_split_by_its_bytes() {
    const PARTITION: u64 = 4 << 20;
    let d = scratch("large-values-split");
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 4 << 20,
            partition_bytes: Some(PARTITION as usize),
            l0_trigger: 2,
            ..common::options()
        },
    )
    .unwrap();
    let key = |i: usize| format!("k{i:05}").into_bytes();
    // Bytes no form can shrink, and no two values alike.
    let value = |i: usize| -> Vec<u8> {
        let mut x = (i as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (0..8192)
            .flat_map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()
            })
            .collect()
    };
    const N: usize = 1331;
    for i in (0..N).step_by(11) {
        db.put(&key(i), &value(i));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let first = db.partition_ranges().len();
    assert!((2..=4).contains(&first), "{first} partitions to begin with");
    let rest: Vec<usize> = (0..N)
        .map(|j| j * 577 % N)
        .filter(|i| i % 11 != 0)
        .collect();
    assert_eq!(rest.len(), N - 121);
    for batch in rest.chunks(16) {
        for &i in batch {
            db.put(&key(i), &value(i));
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    db.settle().unwrap();
    let parts = db.partition_ranges();
    let largest = parts.iter().map(|p| p.bytes).max().unwrap_or(0);
    assert!(
        parts.len() >= 10 && largest <= 2 * PARTITION,
        "{} partitions, the largest of {largest} bytes",
        parts.len()
    );
    assert_eq!(parts.iter().map(|p| p.keys).sum::<usize>(), N);
    for i in 0..N {
        assert!(values_of(&db, &key(i)) == [value(i)], "key {i}");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Keys that agree for more than two kilobytes, past the 1,024 bytes a
/// fence was once held to, are cut into partitions as any keys are: the
/// fences are as long as the keys need, each boundary one value, every key
/// read at its partition and the scan crossing each boundary once, and all
/// of it again after a reopen, whose manifest carries those fences.
#[test]
fn keys_that_agree_past_two_kilobytes_partition_and_reopen() {
    let prefix = "k".repeat(2100);
    let key = |i: u32| format!("{prefix}/{i:08}");
    let d = scratch("past-two-kib");
    let opts = || Options {
        sync: supdb::SyncPolicy::EveryN(1_000_000),
        seal_bytes: 1 << 20,
        partition_bytes: Some(1 << 20),
        ..common::options()
    };
    let n = 4_000u32;
    let value = [b'v'; 100];
    let mut db = Db::create(&d, opts()).unwrap();
    for j in 0..n {
        let i = (j as u64 * 2_654_435_761 % n as u64) as u32;
        db.put(key(i).as_bytes(), &value);
        if j % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let hold = |db: &Db, when: &str| {
        let parts = db.partition_ranges();
        assert!(parts.len() >= 3, "{when}: {} partitions", parts.len());
        assert!(
            parts[1..].iter().all(|p| p.lo.len() > 2100),
            "{when}: fences past the shared bytes"
        );
        for w in parts.windows(2) {
            assert_eq!(
                w[0].hi.as_ref(),
                Some(&w[1].lo),
                "{when}: a boundary is one value"
            );
        }
        assert_eq!(
            parts.iter().map(|p| p.keys).sum::<usize>(),
            n as usize,
            "{when}"
        );
        for i in (0..n).step_by(37) {
            let mut seen = 0;
            db.read_all(key(i).as_bytes(), vf(&mut |_| seen += 1))
                .unwrap();
            assert_eq!(seen, 1, "{when}: key {i}");
        }
        let mut count = 0u32;
        db.scan(b"", usize::MAX, kv(&mut |_, _| count += 1))
            .unwrap();
        assert_eq!(count, n, "{when}: the scan's keys");
        parts
    };
    let before = hold(&db, "loaded");
    drop(db);
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(
        hold(&db, "reopened"),
        before,
        "the partitions the manifest names"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

type Model = std::collections::BTreeMap<Vec<u8>, Vec<u8>>;

/// Keys with their values, as a scan hands them over.
type Entries = Vec<(Vec<u8>, Vec<u8>)>;

/// A store's answers held to `model` around every fence in `fences` and
/// over the whole: `read` a key's values, `count` its count, and `scan`
/// the keys and values from a key on, up to a limit. Around a fence the
/// keys asked are the fence, the fence cut one byte short and cut to a
/// word, the fence with a zero and with `0xff` after it, and the keys of
/// the model on either side of it; each is read and counted, and scanned
/// from across the boundary.
fn hold_around(
    what: &str,
    model: &Model,
    fences: &[Vec<u8>],
    read: &dyn Fn(&[u8]) -> Vec<Vec<u8>>,
    count: &dyn Fn(&[u8]) -> u64,
    scan: &dyn Fn(&[u8], usize) -> Entries,
) {
    let want_scan = |from: &[u8], limit: usize| -> Entries {
        model
            .range(from.to_vec()..)
            .take(limit)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    let show = |k: &[u8]| {
        format!(
            "{} bytes ending {:?}",
            k.len(),
            &k[k.len().saturating_sub(8)..]
        )
    };
    assert_eq!(
        scan(b"", usize::MAX),
        want_scan(b"", usize::MAX),
        "{what}: the whole scan"
    );
    let ask = |k: &[u8]| {
        let want: Vec<Vec<u8>> = model.get(k).into_iter().cloned().collect();
        assert_eq!(read(k), want, "{what}: key of {}", show(k));
        assert_eq!(count(k), want.len() as u64, "{what}: count of {}", show(k));
        assert_eq!(scan(k, 5), want_scan(k, 5), "{what}: scan from {}", show(k));
    };
    for (i, k) in model.keys().enumerate() {
        if i % 13 == 0 {
            ask(k);
        }
    }
    for f in fences {
        let mut probes: Vec<Vec<u8>> = vec![
            f.clone(),
            f[..f.len() - 1].to_vec(),
            f[..f.len().min(16)].to_vec(),
            [f.as_slice(), &[0]].concat(),
            [f.as_slice(), &[0xff]].concat(),
        ];
        probes.extend(
            model
                .range(..f.clone())
                .rev()
                .take(2)
                .map(|(k, _)| k.clone()),
        );
        probes.extend(model.range(f.clone()..).take(2).map(|(k, _)| k.clone()));
        for p in &probes {
            ask(p);
        }
    }
}

/// `hold_around` through the writer and through a handle of its own.
fn hold_store(what: &str, db: &Db, model: &Model) {
    let fences: Vec<Vec<u8>> = db
        .partition_ranges()
        .into_iter()
        .filter(|p| !p.lo.is_empty())
        .map(|p| p.lo)
        .collect();
    hold_around(
        &format!("{what}, the writer"),
        model,
        &fences,
        &|k| values_of(db, k),
        &|k| db.count(k).unwrap(),
        &|from, limit| {
            let mut out = Vec::new();
            db.scan(
                from,
                limit,
                kv(&mut |k, v| out.push((k.to_vec(), v.to_vec()))),
            )
            .unwrap();
            out
        },
    );
    let r = db.reader().unwrap();
    hold_reader(&format!("{what}, a handle"), &r, model, &fences);
}

fn hold_reader(what: &str, r: &supdb::Reader, model: &Model, fences: &[Vec<u8>]) {
    hold_around(
        what,
        model,
        fences,
        &|k| {
            let mut out = Vec::new();
            r.read_all(k, vf(&mut |v| out.push(v.to_vec()))).unwrap();
            out
        },
        &|k| r.count(k).unwrap(),
        &|from, limit| {
            let mut out = Vec::new();
            r.scan(
                from,
                limit,
                kv(&mut |k, v| out.push((k.to_vec(), v.to_vec()))),
            )
            .unwrap();
            out
        },
    );
}

/// The key sets whose every cut falls between two keys that tie in their
/// first sixteen bytes: keys behind one prefix of sixteen bytes, of
/// seventeen, of sixty-four and of three hundred; keys each a prefix of
/// the next, for longer than a fence may be; and the ends of the key
/// space, the empty key and runs of `0xff` among keys behind `0xff`
/// prefixes of a word and of forty bytes.
fn tied_shapes() -> Vec<(&'static str, Vec<Vec<u8>>)> {
    let behind = |prefix: &[u8], n: u32| -> Vec<Vec<u8>> {
        (0..n)
            .map(|i| [prefix, format!("{i:05}").as_bytes()].concat())
            .collect()
    };
    let p300 = b"tenant-00000042/".repeat(19)[..300].to_vec();
    let mut ends: Vec<Vec<u8>> = vec![Vec::new()];
    ends.extend((1..=60).map(|n| vec![0xffu8; n]));
    ends.extend(behind(&[0xff; 16], 2500));
    ends.extend(behind(&[0xff; 40], 2500));
    ends.extend((0..500u32).map(|i| format!("{i:03}").into_bytes()));
    let mut mixed: Vec<Vec<u8>> = vec![Vec::new()];
    mixed.extend(behind(b"sixteen bytes../", 1500));
    mixed.extend(behind(b"seventeen bytes./", 1500));
    mixed.extend(behind(&p300, 1500));
    mixed.extend((0..1100usize).map(|i| [&b"chain/"[..], &vec![0u8; i]].concat()));
    mixed.extend((0..700u32).map(|i| format!("short{i:04}").into_bytes()));
    vec![
        ("tie-16", behind(b"sixteen bytes../", 5000)),
        ("tie-17", behind(b"seventeen bytes./", 5000)),
        (
            "tie-64",
            behind(
                b"https://example.com/a/path/of/sixty-four/bytes/shared/by/all/of/",
                5000,
            ),
        ),
        ("tie-300", behind(&p300, 5000)),
        (
            "prefix-of-next",
            (0..2500usize)
                .map(|i| [&b"chain/"[..], &vec![0u8; i]].concat())
                .collect(),
        ),
        ("ends", ends),
        ("mixed", mixed),
    ]
}

/// A store of one of `tied_shapes`' key sets through its life, held to a
/// model at each stage: loaded out of order and merged into partitions;
/// overwritten and deleted at its boundaries, sealed into pieces cut at
/// the fences and merged again, with a handle's snapshot from before
/// held to the store as it was; closed and opened; written to again and
/// killed with the writes in its log, and opened.
fn tied_keys_through_a_stores_life(arm: &str, opts: &dyn Fn() -> Options, expect_fitted: bool) {
    let mut any_fitted = false;
    for (shape, keys) in tied_shapes() {
        let what = format!("{arm} {shape}");
        let d = scratch(&format!("tied-{arm}-{shape}"));
        let mut db = Db::create(&d, opts()).unwrap();
        let mut model = Model::new();
        let n = keys.len();
        for j in 0..n {
            let k = &keys[(j * 7919) % n];
            let v = format!("v0-{j}").into_bytes();
            db.put(k, &v);
            model.insert(k.clone(), v);
            if j % 500 == 499 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        // The premise: the store is cut, and where the shape is one prefix
        // every cut is a fence longer than a word; where each key is a
        // prefix of the next, to past the 1,024 bytes a fence was once
        // held to.
        let parts = db.partition_ranges();
        assert!(parts.len() >= 3, "{what}: {} partitions", parts.len());
        let long = parts.iter().filter(|p| p.lo.len() > 16).count();
        if shape.starts_with("tie-") {
            assert_eq!(long, parts.len() - 1, "{what}: fences past a word");
        }
        assert!(long > 0, "{what}: no fence past a word");
        if shape == "prefix-of-next" {
            assert!(
                parts.iter().any(|p| p.lo.len() > 1024),
                "{what}: no fence past a kibibyte"
            );
        }
        any_fitted |= !short_names(&d).is_empty();
        hold_store(&format!("{what}, loaded"), &db, &model);

        // A snapshot of the store as it stands, then writes on either
        // side of every boundary: the key that opens each partition
        // deleted, the key before it overwritten, a key new to the store
        // put just above and just below each fence, and a third of the
        // rest overwritten, sealed and merged.
        let snap = db.reader().unwrap();
        snap.snapshot();
        let before = model.clone();
        let fences: Vec<Vec<u8>> = parts.iter().skip(1).map(|p| p.lo.clone()).collect();
        for (i, f) in fences.iter().enumerate() {
            if let Some(first) = model.range(f.clone()..).next().map(|(k, _)| k.clone()) {
                db.delete(&first);
                model.remove(&first);
            }
            if let Some(last) = model.range(..f.clone()).next_back().map(|(k, _)| k.clone()) {
                db.put(&last, b"below-a-fence");
                model.insert(last, b"below-a-fence".to_vec());
            }
            for k in [[f.as_slice(), &[0]].concat(), f[..f.len() - 1].to_vec()] {
                let v = format!("new-{i}").into_bytes();
                db.put(&k, &v);
                model.insert(k, v);
            }
        }
        for j in (0..n).step_by(3) {
            let k = &keys[j];
            if model.contains_key(k) {
                let v = format!("v1-{j}").into_bytes();
                db.put(k, &v);
                model.insert(k.clone(), v);
            }
            if j % 900 == 0 {
                db.commit().unwrap();
                db.seal().unwrap();
            }
        }
        db.commit().unwrap();
        db.seal().unwrap();
        hold_store(&format!("{what}, pieces over the partitions"), &db, &model);
        hold_reader(
            &format!("{what}, the snapshot before the pieces"),
            &snap,
            &before,
            &fences,
        );
        db.settle().unwrap();
        hold_store(&format!("{what}, merged again"), &db, &model);
        hold_reader(
            &format!("{what}, the snapshot after the merges"),
            &snap,
            &before,
            &fences,
        );
        snap.release();
        drop(snap);
        let parts = db.partition_ranges();
        any_fitted |= !short_names(&d).is_empty();
        assert!(parts[0].lo.is_empty() && parts[parts.len() - 1].hi.is_none());
        for w in parts.windows(2) {
            assert_eq!(
                w[0].hi.as_ref(),
                Some(&w[1].lo),
                "{what}: the partitions tile"
            );
        }

        db.close().unwrap();
        let mut db = Db::open(&d, opts()).unwrap();
        // The close may have merged; what the open finds tiles, with
        // fences past a word, as what the store held did.
        let parts = db.partition_ranges();
        assert!(parts.iter().any(|p| p.lo.len() > 16), "{what}: reopened");
        for w in parts.windows(2) {
            assert_eq!(
                w[0].hi.as_ref(),
                Some(&w[1].lo),
                "{what}: the partitions tile, reopened"
            );
        }
        any_fitted |= !short_names(&d).is_empty();
        hold_store(&format!("{what}, opened"), &db, &model);

        // Writes the log alone holds, over every boundary, and a kill.
        for (i, f) in parts.iter().skip(1).map(|p| &p.lo).enumerate() {
            let k = [f.as_slice(), &[1]].concat();
            let v = format!("logged-{i}").into_bytes();
            db.put(&k, &v);
            model.insert(k, v);
        }
        db.commit().unwrap();
        db.sync().unwrap();
        // A store under a cipher is dropped, with its log as the sync left
        // it: its registration in the process outlives a kill of it.
        if arm == "cipher" {
            drop(db);
        } else {
            db.crash();
        }
        let mut db = Db::open(&d, opts()).unwrap();
        hold_store(&format!("{what}, opened after a kill"), &db, &model);
        db.flush().unwrap();
        db.settle().unwrap();
        hold_store(&format!("{what}, settled after a kill"), &db, &model);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
    assert_eq!(
        any_fitted, expect_fitted,
        "{arm}: whether a directory held a partition under a name shorter than its own"
    );
}

fn tied_options() -> Options {
    Options {
        seal_bytes: 64 << 10,
        partition_bytes: Some(1024),
        l0_trigger: 2,
        ..common::options()
    }
}

/// Keys that tie in their first sixteen bytes on either side of a
/// partition's boundary read, count and scan as the model says, through
/// the store's life (`tied_keys_through_a_stores_life`), in a store in
/// the clear: of files, where the directory holds the partitions whose
/// names are past its length under shorter ones, or in one file under
/// that switch.
#[test]
fn keys_that_tie_past_a_word_read_right_on_either_side_of_a_fence() {
    tied_keys_through_a_stores_life("clear", &tied_options, !common::one_file_switch());
}

/// The same under a cipher, where the store's names are the manifest's
/// alone and no directory holds one.
#[test]
#[cfg(target_os = "linux")]
#[cfg(feature = "cipher")]
fn keys_that_tie_past_a_word_read_right_under_a_cipher() {
    let opts = || Options {
        encryption: supdb::Encryption::Cipher(
            supdb::StoreCipher::new(common::Gcm::new(&[7; 32]), common::Gcm::new).key_id(7),
        ),
        ..tied_options()
    };
    tied_keys_through_a_stores_life("cipher", &opts, false);
}

/// The files of a store's directory copied as they stand, the store's
/// segment work paused for the copy: what a kill there leaves.
fn copy_as_killed(db: &Db, from: &std::path::Path, to: &std::path::Path) {
    let paused = db.pause_segment_work();
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        if e.file_type().is_ok_and(|t| t.is_file()) {
            // A form file's builder, which the pause does not hold, may
            // remove a file between the listing and its copy: one the kill
            // would not have left.
            match std::fs::copy(e.path(), to.join(e.file_name())) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                r => {
                    r.unwrap();
                }
            }
        }
    }
    drop(paused);
}

/// The names a directory holds partitions under that are shorter than the
/// partitions' own: `par-<id>-<sequence>-=<hash>.sup`.
fn short_names(d: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("par-") && n.contains("-="))
        .collect();
    v.sort();
    v
}

/// A store of files whose partitions' names are past what a directory
/// takes, at each state a kill leaves that the short names are part of.
///
/// Its keys agree for three hundred bytes, so every fence is longer than
/// that and every partition but the first and the last stands in the
/// directory under a short name, the whole one in the slot.
///
/// - A merge held at its landing: its outputs stand under short names no
///   slot knows, beside the inputs the slot names. The open sweeps them
///   by the names the directory gives them, and the store reads as the
///   model says.
/// - A promotion's two windows, made by hand as a link leaves them: a
///   second short name on a partition's file that the slot does not name,
///   which is the new name before its publish and the old one after. The
///   open removes it and keeps the file under the name the slot holds.
/// - A partition the slot names gone from the directory: refused, by its
///   words, with every file left as it was found.
#[test]
fn a_kill_leaves_partitions_under_short_names_that_the_open_sweeps_or_keeps_by_the_slot() {
    let d = scratch("short-names");
    let c = scratch("short-names-kill");
    let opts = || Options {
        seal_bytes: 64 << 10,
        partition_bytes: Some(1024),
        l0_trigger: 2,
        ..common::files(common::options())
    };
    let prefix = b"tenant-00000042/".repeat(19)[..300].to_vec();
    let key = |i: u32| [prefix.as_slice(), format!("{i:05}").as_bytes()].concat();
    let mut db = Db::create(&d, opts()).unwrap();
    let mut model = Model::new();
    for j in 0..3000u32 {
        let k = key(j * 7 % 3000);
        db.put(&k, b"v0");
        model.insert(k, b"v0".to_vec());
        if j % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let parts = db.partition_ranges();
    assert!(
        parts.len() >= 4 && parts.iter().skip(1).all(|p| p.lo.len() > 300),
        "premise: {} partitions fenced past the keys' prefix",
        parts.len()
    );
    let standing = short_names(&d);
    assert!(standing.len() >= parts.len() - 2, "premise: {standing:?}");
    assert!(standing.iter().all(|n| n.len() < 64), "{standing:?}");

    // A merge over every range, held at its landing, and the kill there.
    // Every hold let go on any way out of the test, a failed assertion's unwind included (`Held`).
    let mut db = Held::new(db);
    db.hold_merge_landing(true);
    for j in (0..3000u32).step_by(2) {
        let k = key(j);
        db.put(&k, b"v1");
        model.insert(k, b"v1".to_vec());
    }
    db.commit().unwrap();
    db.seal().unwrap();
    for j in (1..3000u32).step_by(2) {
        let k = key(j);
        db.put(&k, b"v2");
        model.insert(k, b"v2".to_vec());
    }
    db.commit().unwrap();
    db.seal().unwrap();
    wait_for("a merge at its landing hold", || {
        db.merge_waits_at_landing()
    });
    copy_as_killed(&db, &d, &c);
    db.hold_merge_landing(false);
    db.settle().unwrap();
    hold_store("the store that went on", &db, &model);
    drop(db);
    let unnamed: Vec<String> = short_names(&c)
        .into_iter()
        .filter(|n| !standing.contains(n))
        .collect();
    assert!(
        !unnamed.is_empty(),
        "premise: the merge's outputs stand under short names no slot holds"
    );
    let db = Db::open(&c, opts()).expect("the kill at a merge's landing opens");
    hold_store("opened at a merge's landing", &db, &model);
    let left = short_names(&c);
    assert!(
        unnamed.iter().all(|n| !left.contains(n)),
        "the open left a merge's unnamed outputs: {unnamed:?} in {left:?}"
    );
    drop(db);

    // A second short name on a partition's file, as a promotion's link
    // leaves one on either side of its publish.
    let db = Db::open(&c, opts()).unwrap();
    db.close().unwrap();
    let named = short_names(&c);
    let victim = named
        .first()
        .expect("premise: a partition under a short name")
        .clone();
    let (stem, _) = victim.split_once("-=").unwrap();
    let other = format!("{stem}-=00000000deadbeef.sup");
    assert!(!named.contains(&other));
    std::fs::hard_link(c.join(&victim), c.join(&other)).unwrap();
    let db = Db::open(&c, opts()).expect("a store with a promotion's second link opens");
    hold_store("opened with a second link", &db, &model);
    assert!(
        !c.join(&other).exists(),
        "the open left the link no slot names"
    );
    assert!(
        c.join(&victim).exists(),
        "the open removed the name the slot holds"
    );
    db.close().unwrap();

    // A partition the slot names, gone: refused, and nothing touched.
    let listing = |d: &std::path::Path| -> Vec<(String, u64)> {
        let mut v: Vec<(String, u64)> = std::fs::read_dir(d)
            .unwrap()
            .flatten()
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    e.metadata().unwrap().len(),
                )
            })
            .filter(|(n, _)| n != "LOCK")
            .collect();
        v.sort();
        v
    };
    let victim = short_names(&c)[0].clone();
    std::fs::remove_file(c.join(&victim)).unwrap();
    let before = listing(&c);
    let e = Db::open(&c, opts())
        .err()
        .expect("a store missing a partition is refused");
    assert!(
        e.to_string()
            .contains("which is missing from the directory"),
        "refused otherwise: {e}"
    );
    assert_eq!(listing(&c), before, "the refusal changed the directory");
    let _ = std::fs::remove_dir_all(&c);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store a build from before a fence could pass a word left: keys that
/// agree past sixteen bytes in one partition under the open fences,
/// whatever its size. It opens and reads as it did, and its next merge
/// cuts it. Made here by a partition size no store of the test's reaches,
/// which leaves what that build's cuts left, one partition named `--`.
#[test]
fn one_partition_of_tied_keys_from_before_opens_and_is_cut_at_its_next_merge() {
    let d = scratch("from-before");
    let wide = || Options {
        seal_bytes: 64 << 10,
        partition_bytes: Some(1 << 30),
        l0_trigger: 2,
        ..common::options()
    };
    let key = |i: u32| format!("https://example.com/u/{i:016}").into_bytes();
    let mut db = Db::create(&d, wide()).unwrap();
    let mut model = Model::new();
    for j in 0..6000u32 {
        let k = key(j * 11 % 6000);
        db.put(&k, b"v0");
        model.insert(k, b"v0".to_vec());
    }
    db.commit().unwrap();
    db.close().unwrap();
    let db = Db::open(&d, wide()).unwrap();
    let parts = db.partition_ranges();
    assert!(
        parts.len() == 1 && parts[0].lo.is_empty() && parts[0].hi.is_none(),
        "premise: one partition under the open fences: {parts:?}"
    );
    hold_store("as it was left", &db, &model);
    db.close().unwrap();
    let mut db = Db::open(
        &d,
        Options {
            partition_bytes: Some(1024),
            ..wide()
        },
    )
    .unwrap();
    hold_store("opened", &db, &model);
    for round in 0..2u8 {
        for j in (0..6000u32).step_by(5) {
            let k = key(j);
            db.put(&k, &[b'a' + round]);
            model.insert(k, vec![b'a' + round]);
        }
        db.commit().unwrap();
        db.seal().unwrap();
    }
    db.flush().unwrap();
    db.settle().unwrap();
    let parts = db.partition_ranges();
    assert!(
        parts.len() >= 4 && parts.iter().skip(1).all(|p| p.lo.len() > 16),
        "the next merge left {} partitions",
        parts.len()
    );
    hold_store("cut by its next merge", &db, &model);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// An ordered load of keys that agree for three hundred bytes is promoted
/// piece by piece, as one of keys that part early is: each piece's first
/// key is above the last key before it, and the fence between them is the
/// first key cut one byte past what the two share. Cut to its first
/// sixteen bytes it was at or below the key before, every promotion was
/// refused, and each seal's landing merged the range it fell in.
#[test]
fn an_ordered_load_of_keys_tied_past_a_word_is_promoted_by_link() {
    let d = scratch("promote-tied");
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 64 << 10,
            partition_bytes: Some(64 << 10),
            l0_trigger: 2,
            promote: true,
            ..common::options()
        },
    )
    .unwrap();
    let prefix = b"tenant-00000042/".repeat(19)[..300].to_vec();
    let mut model = Model::new();
    for round in 0..6u32 {
        for i in 0..400u32 {
            let k = [
                prefix.as_slice(),
                format!("{:08}", round * 400 + i).as_bytes(),
            ]
            .concat();
            db.put(&k, b"v");
            model.insert(k, b"v".to_vec());
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
    }
    db.flush().unwrap();
    db.settle().unwrap();
    let promoted = db.promotions().0;
    let parts = db.partition_ranges();
    assert!(
        promoted >= 3 && parts.iter().skip(1).all(|p| p.lo.len() > 300),
        "{promoted} pieces promoted into {} partitions",
        parts.len()
    );
    hold_store("promoted", &db, &model);
    // And through a close and an open, which finds each promoted segment
    // by the name the slot holds, wherever the store keeps it.
    db.close().unwrap();
    let db = Db::open(
        &d,
        Options {
            promote: true,
            ..common::options()
        },
    )
    .unwrap();
    assert!(
        db.partition_ranges()
            .iter()
            .skip(1)
            .all(|p| p.lo.len() > 300),
        "reopened"
    );
    hold_store("promoted, reopened", &db, &model);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store kept in one file holds a run of ordered ingest's segment in
/// its directory, not in its data file's table, and under the name the
/// engine gives it: one past what a directory takes stands there under
/// its short form, as a store of files' does, and the slot's name finds
/// it at the open. Whole, the name went to the directory as it was and
/// the run's landing failed with "File name too long", which the fuzz's
/// range in one file found. Keys that agree for three hundred bytes,
/// appended in order so that they go to runs, then read through a
/// reopen.
#[test]
fn a_run_of_tied_keys_in_a_store_kept_in_one_file_lands_under_a_short_name() {
    let d = scratch("one-file-run");
    let opts = || Options {
        seal_bytes: 64 << 10,
        partition_bytes: Some(64 << 10),
        l0_trigger: 2,
        one_file: true,
        ..common::options()
    };
    let prefix = b"tenant-00000042/".repeat(19)[..300].to_vec();
    let mut db = Db::create(&d, opts()).unwrap();
    assert!(
        db.stats().one.is_some(),
        "premise: a store kept in one file"
    );
    let mut model = Model::new();
    for round in 0..6u32 {
        for i in 0..400u32 {
            let k = [
                prefix.as_slice(),
                format!("{:08}", round * 400 + i).as_bytes(),
            ]
            .concat();
            db.append(&k, b"v");
            model.insert(k, b"v".to_vec());
            if i % 50 == 49 {
                db.commit().unwrap();
            }
        }
        db.flush().unwrap();
        db.settle().unwrap();
    }
    assert!(
        !short_names(&d).is_empty(),
        "premise: a partition the directory holds, under a short name"
    );
    hold_store("runs landed", &db, &model);
    db.close().unwrap();
    let db = Db::open(&d, opts()).unwrap();
    hold_store("opened", &db, &model);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What a build from before a fence could pass a word finds of a store
/// this one wrote, which is why the store's format did not move: it reads
/// such a store's fences whole or refuses the store, and never routes by
/// a fence cut short. That build takes a partition's fences from its name
/// by the hex of the two fields (`common::partition_fences` reads a name
/// as it did) and holds every name its slot lists to the directory.
///
/// - Keys behind a prefix of twenty-two bytes: the names fit a directory,
///   stand there as the slot has them, and read by that build's parse as
///   the fences the store routes by, every byte.
/// - Keys behind a prefix of three hundred: every partition past the
///   first stands under a short form, which is not a name of two fences
///   to that build's parse, and the slot's own name for it is in no
///   directory entry -- a name no directory can hold -- so that build
///   refuses the store where it holds the slot to the directory ("names
///   …, which is missing from the directory; nothing was removed").
#[test]
fn a_build_from_before_reads_a_long_fence_whole_or_finds_its_name_missing() {
    type Fences = Vec<(Vec<u8>, Option<Vec<u8>>)>;
    let load = |name: &str, prefix: &[u8]| -> (PathBuf, Fences) {
        let d = scratch(name);
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 64 << 10,
                partition_bytes: Some(1024),
                l0_trigger: 2,
                ..common::files(common::options())
            },
        )
        .unwrap();
        for j in 0..3000u32 {
            let k = [prefix, format!("{:05}", j * 7 % 3000).as_bytes()].concat();
            db.put(&k, b"v");
            if j % 500 == 499 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.close().unwrap();
        let db = Db::open(&d, common::files(common::options())).unwrap();
        let fences = db
            .partition_ranges()
            .into_iter()
            .map(|p| (p.lo, p.hi))
            .collect();
        drop(db);
        (d, fences)
    };
    let (d, fences) = load("before-reads-whole", b"https://example.com/u/");
    assert!(
        fences.len() >= 3 && fences.iter().skip(1).all(|f| f.0.len() > 22),
        "premise: fences past the keys' prefix"
    );
    assert!(
        short_names(&d).is_empty(),
        "premise: every name fits the directory"
    );
    assert_eq!(
        partition_fences(&d),
        fences,
        "the names' fences, read as hex"
    );
    let _ = std::fs::remove_dir_all(&d);

    let (d, fences) = load(
        "before-finds-missing",
        &b"tenant-00000042/".repeat(19)[..300],
    );
    let short = short_names(&d);
    assert!(
        fences.len() >= 3 && short.len() >= fences.len() - 2,
        "premise: partitions under short names: {} of {}",
        short.len(),
        fences.len()
    );
    for n in &short {
        let fields: Vec<&str> = n.trim_end_matches(".sup").split('-').collect();
        assert!(
            fields.len() != 5,
            "{n} reads as a name of two fences to a build from before"
        );
    }
    // The slot's names for them are past what any directory entry is.
    let longest = seg_names(&d).iter().map(String::len).max().unwrap_or(0);
    assert!(longest < 255, "a directory entry of {longest} bytes");
    assert!(
        fences.iter().skip(1).all(|f| 35 + 2 * f.0.len() > 255),
        "premise: the names the slot holds fit no directory"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// How the store's greatest key comes to be counted again from what it
/// holds, below the last partition's low fence: a reopen, or a dropped
/// batch (`Db::rollback`) in the same life.
#[derive(Clone, Copy, Debug)]
enum CountedAgain {
    Reopen,
    Rollback,
}

fn emptied_options() -> Options {
    Options {
        join_partitions: false,
        seal_bytes: 32 << 10,
        partition_bytes: Some(32 << 10),
        l0_trigger: 2,
        ..common::options()
    }
}

/// A store whose last partition holds none of its keys: keys written in
/// order and flushed into partitions, every key of the last partition
/// deleted and merged out, and the store's greatest key counted again
/// from what it holds (`how`), so that it stands below the last
/// partition's low fence. The store, its directory, the greatest key it
/// holds and that fence, the premise asserted here.
fn emptied_last_partition(name: &str, how: CountedAgain) -> (Db, PathBuf, Vec<u8>, Vec<u8>) {
    let d = scratch(name);
    let mut db = Db::create(&d, emptied_options()).unwrap();
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    for k in 0..6000 {
        db.append(&key(k), b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let fences = partition_fences(&d);
    assert!(fences.len() >= 2, "premise: partitions {}", fences.len());
    let fence = fences[fences.len() - 1].0.clone();
    let top: Vec<Vec<u8>> = (0..6000).map(key).filter(|k| *k >= fence).collect();
    assert!(
        !top.is_empty() && top.len() < 6000,
        "premise: keys in the last partition"
    );
    for k in &top {
        db.delete(k);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let db = match how {
        CountedAgain::Reopen => {
            drop(db);
            Db::open(&d, emptied_options()).unwrap()
        }
        CountedAgain::Rollback => {
            db.append(&key(0), b"dropped");
            db.rollback().unwrap();
            db
        }
    };
    let mut held: Vec<Vec<u8>> = Vec::new();
    db.scan(b"", usize::MAX, kv(&mut |k, _| held.push(k.to_vec())))
        .unwrap();
    let greatest = held.last().cloned().expect("premise: keys held");
    let fences = partition_fences(&d);
    assert_eq!(
        fences.last().map(|f| &f.0),
        Some(&fence),
        "premise: the last partition stands with its fence"
    );
    assert!(
        greatest < fence && top.iter().all(|k| values_of(&db, k).is_empty()),
        "premise: the last partition holds no key, its fence {:?} above the greatest {:?}",
        String::from_utf8_lossy(&fence),
        String::from_utf8_lossy(&greatest)
    );
    (db, d, greatest, fence)
}

/// A key above the store's greatest and below the last partition's low
/// fence, appended where a run of ordered ingest could open, then a lower
/// key: the key is in the store whichever way it went, and reads back
/// once whatever it went to has landed (`Db::run_opens_at`). Returns the
/// key.
fn append_between(db: &mut Db, greatest: &[u8], fence: &[u8]) -> Vec<u8> {
    let mut k = greatest.to_vec();
    k.push(b'x');
    assert!(
        greatest < k.as_slice() && k.as_slice() < fence,
        "premise: the key between"
    );
    db.append(&k, b"between");
    db.commit().unwrap();
    db.append(greatest, b"lower");
    db.commit().unwrap();
    db.settle().unwrap();
    k
}

/// The read's end: the key reads its value once its seal has landed, and
/// after a reopen.
fn a_key_below_the_last_fence_reads_after_its_seal(how: CountedAgain) {
    let (mut db, d, greatest, fence) =
        emptied_last_partition(&format!("below-fence-read-{how:?}"), how);
    let k = append_between(&mut db, &greatest, &fence);
    assert_eq!(
        values_of(&db, &k),
        vec![b"between".to_vec()],
        "{how:?}: after the seal"
    );
    drop(db);
    let db = Db::open(&d, emptied_options()).unwrap();
    assert_eq!(
        values_of(&db, &k),
        vec![b"between".to_vec()],
        "{how:?}: reopened"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The merge's end: keys written into the last partition again, then a
/// flush, which merges what the key went to beside them into the
/// partitions without a refusal, and the key reads its value.
fn a_key_below_the_last_fence_merges_into_its_partition(how: CountedAgain) {
    let (mut db, d, greatest, fence) =
        emptied_last_partition(&format!("below-fence-merge-{how:?}"), how);
    let k = append_between(&mut db, &greatest, &fence);
    for i in 0..7 {
        let mut t = fence.clone();
        t.extend_from_slice(format!("-{i}").as_bytes());
        db.append(&t, b"above");
    }
    db.commit().unwrap();
    db.flush()
        .unwrap_or_else(|e| panic!("{how:?}: the flush: {e}"));
    assert_eq!(
        values_of(&db, &k),
        vec![b"between".to_vec()],
        "{how:?}: merged"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_key_below_the_last_fence_after_a_reopen_reads_after_its_seal() {
    a_key_below_the_last_fence_reads_after_its_seal(CountedAgain::Reopen);
}

#[test]
fn a_key_below_the_last_fence_after_a_rollback_reads_after_its_seal() {
    a_key_below_the_last_fence_reads_after_its_seal(CountedAgain::Rollback);
}

#[test]
fn a_key_below_the_last_fence_after_a_reopen_merges_into_its_partition() {
    a_key_below_the_last_fence_merges_into_its_partition(CountedAgain::Reopen);
}

#[test]
fn a_key_below_the_last_fence_after_a_rollback_merges_into_its_partition() {
    a_key_below_the_last_fence_merges_into_its_partition(CountedAgain::Rollback);
}

/// A store a writer before `Db::run_opens_at` left: a run of ordered
/// ingest opened at a key above the store's greatest and below the last
/// partition's low fence, and its piece laid over that partition, made
/// through the seam that passes the check over
/// (`Options::run_opens_below_fence`). The last `emptied` partitions hold
/// none of the store's keys, so the run's first key lies below each of
/// their fences, and the run takes a key in each of their ranges after it:
/// one piece over the partitions from the one that holds its first key to
/// the last. What the store holds, its directory, its options, the piece's
/// name and the run's keys, the premise asserted here.
struct BelowFence {
    d: PathBuf,
    opts: fn() -> Options,
    model: Model,
    piece: String,
    run: Vec<Vec<u8>>,
}

fn a_piece_below_its_fence(name: &str, emptied: usize, opts: fn() -> Options) -> BelowFence {
    a_piece_below_its_fence_at(name, emptied, opts, b"x")
}

/// `a_piece_below_its_fence` with the run's first key the store's
/// greatest and `tag` after it: two stores built alike but for the
/// run's first key.
fn a_piece_below_its_fence_at(
    name: &str,
    emptied: usize,
    opts: fn() -> Options,
    tag: &[u8],
) -> BelowFence {
    let d = scratch(name);
    let mut db = Db::create(&d, opts()).unwrap();
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    let mut model = Model::new();
    for k in 0..6000 {
        db.append(&key(k), b"0");
        model.insert(key(k), b"0".to_vec());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let fences =
        |db: &Db| -> Vec<Vec<u8>> { db.partition_ranges().into_iter().map(|p| p.lo).collect() };
    let standing = fences(&db);
    assert!(
        standing.len() > emptied + 1,
        "premise: partitions {}",
        standing.len()
    );
    let low = standing[standing.len() - emptied].clone();
    let top: Vec<Vec<u8>> = model.range(low.clone()..).map(|(k, _)| k.clone()).collect();
    for k in &top {
        db.delete(k);
        model.remove(k);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(
        fences(&db),
        standing,
        "premise: the emptied partitions stand with their fences"
    );
    let before = db.piece_names();
    drop(db);
    let greatest = model.keys().next_back().unwrap().clone();
    assert!(greatest < low, "premise: the greatest key below the fences");
    // Counted again at the open from what the store holds, the greatest
    // key stands below the emptied partitions' fences.
    let mut db = Db::open(
        &d,
        Options {
            run_opens_below_fence: true,
            ..opts()
        },
    )
    .unwrap();
    let mut run = vec![[greatest.as_slice(), tag].concat()];
    for f in &standing[standing.len() - emptied..] {
        run.push([f.as_slice(), b"-run"].concat());
    }
    for k in &run {
        db.append(k, b"run");
        model.insert(k.clone(), b"run".to_vec());
    }
    db.commit().unwrap();
    // A key below the run's first closes it, the run's piece laid.
    let closing = [greatest.as_slice(), b"w"].concat();
    db.append(&closing, b"closes");
    model.insert(closing, b"closes".to_vec());
    db.commit().unwrap();
    // Sealed, so that the next open replays nothing into its live table.
    db.seal().unwrap();
    db.settle().unwrap();
    let last_fence = standing.last().unwrap();
    let hex: String = last_fence.iter().map(|b| format!("{b:02x}")).collect();
    let laid: Vec<String> = db
        .piece_names()
        .into_iter()
        .filter(|n| !before.contains(n) && n.contains(&format!("-{hex}-.sup")))
        .collect();
    assert_eq!(
        laid.len(),
        1,
        "premise: one piece named over the last fence {:?}: {:?}",
        String::from_utf8_lossy(last_fence),
        db.piece_names()
    );
    drop(db);
    assert!(
        run[0] < low,
        "premise: the run's first key below the fences"
    );
    BelowFence {
        d,
        opts,
        model,
        piece: laid[0].clone(),
        run,
    }
}

/// Every key of the model reads its value through the writer and a
/// handle, by point, count and scan, around every fence (`hold_store`),
/// the run's keys among them.
fn hold_below(what: &str, db: &Db, s: &BelowFence) {
    for k in &s.run {
        assert_eq!(values_of(db, k), vec![b"run".to_vec()], "{what}: {k:?}");
    }
    hold_store(what, db, &s.model);
}

/// Writes above every key, in the last partition's range, a merge over the
/// last range has beside the piece: keys `tag`ged so each call's are new.
fn above(db: &mut Db, s: &mut BelowFence, tag: &str, n: usize) {
    let top = s.run.last().unwrap().clone();
    for i in 0..n {
        let k = [top.as_slice(), format!("-{tag}-{i:05}").as_bytes()].concat();
        db.append(&k, b"above");
        s.model.insert(k, b"above".to_vec());
    }
    db.commit().unwrap();
}

/// The store a writer before the check left, opened by today's, with the
/// piece `emptied` partitions below its fence: the open widens the piece
/// (`Db::pieces_widened`), and the pieces are read unaligned; every key
/// reads its value by point, by a handle and by scan; the merges the
/// settles and a flush start lay the keys over the partitions that hold
/// them and retire the piece; and the open after that finds nothing to
/// widen.
fn a_piece_below_its_fence_reads_and_merges(name: &str, emptied: usize, opts: fn() -> Options) {
    let mut s = a_piece_below_its_fence(name, emptied, opts);
    // The merge the widened piece makes due is held before it reads, while
    // the store is read with the piece standing.
    let mut db = Db::open(
        &s.d,
        Options {
            merge_hold_start: true,
            ..(s.opts)()
        },
    )
    .unwrap();
    assert_eq!(db.pieces_widened(), 1, "the open widened the piece");
    assert!(
        db.piece_names().contains(&s.piece) && !db.pieces_aligned(),
        "the widened piece stands unaligned"
    );
    // Checked as they are read, the segments are read once each has been
    // returned to the plain mapping. Under a cipher the check is the read's
    // own and there is nothing to return.
    if (s.opts)().key_check == supdb::KeyCheck::AtFirstRead
        && matches!((s.opts)().encryption, supdb::Encryption::None)
    {
        // By the count too, which is added to after the state without checks
        // is published: at none, the open left no check to the reads.
        common::wait_for("every segment returned to the plain mapping", || {
            db.segments_checked_as_read() == 0 && db.key_check_counts()[0] > 0
        });
    }
    hold_below("opened", &db, &s);
    assert!(
        db.piece_names().contains(&s.piece),
        "premise: the piece stood through the reads"
    );
    db.hold_merge_start(false);
    // A checkpoint, of a store in the clear: its flush lays the piece's
    // keys first, so the copy holds no piece to widen, and reads the same.
    if matches!((s.opts)().encryption, supdb::Encryption::None) {
        let cp = scratch(&format!("{name}-checkpoint"));
        let _ = std::fs::remove_dir_all(&cp);
        db.checkpoint(&cp).unwrap();
        assert!(
            !db.piece_names().contains(&s.piece),
            "the checkpoint's flush left the piece"
        );
        let copy = Db::open(&cp, (s.opts)()).unwrap();
        assert_eq!(
            copy.pieces_widened(),
            0,
            "the checkpoint holds a piece to widen"
        );
        hold_below("the checkpoint", &copy, &s);
        drop(copy);
        let _ = std::fs::remove_dir_all(&cp);
    }
    for round in 0..3 {
        above(&mut db, &mut s, &format!("r{round}"), 2000);
        db.settle()
            .unwrap_or_else(|e| panic!("round {round}: the settle: {e}"));
        hold_below(&format!("round {round}"), &db, &s);
    }
    db.flush().unwrap_or_else(|e| panic!("the flush: {e}"));
    hold_below("flushed", &db, &s);
    assert!(
        !db.piece_names().contains(&s.piece),
        "the merge retired the piece {}",
        s.piece
    );
    // Each switch held to its mechanism: a form file built, and segments
    // kept in the store's one file.
    let clear = matches!((s.opts)().encryption, supdb::Encryption::None);
    if common::stride_switch() && clear {
        assert!(
            common::store_names(&s.d)
                .iter()
                .any(|n| n.starts_with("zpg-")),
            "the stride switch built no form file"
        );
    }
    if common::one_file_switch() {
        assert!(
            !supdb::Db::one_names(&s.d).is_empty(),
            "the one-file switch kept nothing in the store's one file"
        );
    }
    drop(db);
    let db = Db::open(&s.d, (s.opts)()).unwrap();
    assert_eq!(db.pieces_widened(), 0, "nothing to widen once merged");
    hold_below("reopened", &db, &s);
    drop(db);
    let _ = std::fs::remove_dir_all(&s.d);
}

#[test]
fn a_piece_laid_below_its_fence_reads_and_merges_after_the_open() {
    a_piece_below_its_fence_reads_and_merges("below-fence-1", 1, emptied_options);
}

#[test]
fn a_piece_laid_below_its_fence_by_three_partitions_reads_and_merges() {
    a_piece_below_its_fence_reads_and_merges("below-fence-3", 3, emptied_options);
}

/// The same where the keys are checked as they are read: the piece, opened
/// again by its name once its keys are verified, keeps the fences the open
/// widened it to.
#[test]
fn a_piece_laid_below_its_fence_and_checked_as_it_is_read_reads_and_merges() {
    fn opts() -> Options {
        Options {
            key_check: supdb::KeyCheck::AtFirstRead,
            // The return is the segment work's, on a thread of its own.
            publish_in_background: true,
            ..emptied_options()
        }
    }
    a_piece_below_its_fence_reads_and_merges("below-fence-first-read", 1, opts);
}

/// The same under a cipher, whose runs a writer before the check laid the
/// same way.
#[test]
#[cfg(target_os = "linux")]
#[cfg(feature = "cipher")]
fn a_piece_laid_below_its_fence_under_a_cipher_reads_and_merges() {
    fn opts() -> Options {
        Options {
            encryption: supdb::Encryption::Cipher(
                supdb::StoreCipher::new(common::Gcm::new(&[7; 32]), common::Gcm::new).key_id(7),
            ),
            ..emptied_options()
        }
    }
    a_piece_below_its_fence_reads_and_merges("below-fence-cipher", 2, opts);
}

/// The open that widens the piece writes nothing: the directory as it
/// was, every file's bytes included, but the empty spare every open draws;
/// and a crash before any merge has
/// landed leaves a store the next open widens the same way and reads the
/// same.
#[test]
fn a_piece_laid_below_its_fence_is_widened_again_after_a_crash_before_its_merge() {
    let s = a_piece_below_its_fence("below-fence-crash", 1, emptied_options);
    let files = |d: &std::path::Path| -> Vec<(String, Vec<u8>)> {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(d)
            .unwrap()
            .flatten()
            .filter(|e| e.file_type().unwrap().is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "LOCK")
            .map(|n| {
                let b = std::fs::read(d.join(&n)).unwrap();
                (n, b)
            })
            // The empty spare a run opens on, which every open draws
            // afresh (`Options::run_spare`).
            .filter(|(n, b)| !(n.starts_with("direct-") && b.is_empty()))
            .collect();
        v.sort();
        v
    };
    let before = files(&s.d);
    // The merge the widened piece makes due is held before it reads its
    // inputs: nothing is written that the open did not write.
    let opts = || Options {
        merge_hold_start: true,
        // And a form file's build, which the stride switch makes at the
        // open of any store.
        zpages_hold_build: true,
        ..emptied_options()
    };
    let db = Db::open(&s.d, opts()).unwrap();
    assert_eq!(db.pieces_widened(), 1, "the open widened the piece");
    hold_below("opened", &db, &s);
    // The merge over the widened piece's ranges is due at the first plan
    // after the open, and the crash comes while it is in flight, before it
    // reads.
    wait_for("the merge over the piece in flight", || db.in_flight().1);
    db.crash();
    let after = files(&s.d);
    let changed: Vec<String> = before
        .iter()
        .filter(|f| !after.contains(f))
        .map(|f| format!("-{} {}", f.0, f.1.len()))
        .chain(
            after
                .iter()
                .filter(|f| !before.contains(f))
                .map(|f| format!("+{} {}", f.0, f.1.len())),
        )
        .collect();
    assert!(
        changed.is_empty(),
        "the open that widened the piece changed the directory: {changed:?}"
    );
    let db = Db::open(&s.d, opts()).unwrap();
    assert_eq!(db.pieces_widened(), 1, "widened again");
    hold_below("opened again", &db, &s);
    drop(db);
    let _ = std::fs::remove_dir_all(&s.d);
}

/// The greatest key the writer counts at the open takes in the piece's
/// keys: a key at or below the piece's greatest, above every key the
/// partitions hold, goes to the hashed table, and a key above the
/// piece's opens a run.
#[test]
fn a_piece_laid_below_its_fence_counts_in_the_greatest_key() {
    let s = a_piece_below_its_fence("below-fence-greatest", 1, emptied_options);
    let mut db = Db::open(&s.d, emptied_options()).unwrap();
    assert_eq!(db.pieces_widened(), 1, "the open widened the piece");
    let last = s.run.last().unwrap().clone();
    // Between the piece's first key and its last, and its last itself.
    for k in [[s.run[0].as_slice(), b"y"].concat(), last.clone()] {
        assert!(k > s.run[0] && k <= last, "premise: within the piece");
        db.append(&k, b"hashed");
        assert!(!db.live_ordered(), "a run opened at {k:?}");
        db.rollback().unwrap();
    }
    // Above the piece's last key: a run opens, so the probe can say so.
    let k = [last.as_slice(), b"z"].concat();
    db.append(&k, b"run");
    assert!(db.live_ordered(), "no run opened above the piece at {k:?}");
    db.rollback().unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&s.d);
}

fn emptied_files() -> Options {
    common::files(emptied_options())
}

/// The check for segments the slot does not name still sees one beside a
/// piece below its fence. A piece's name no longer fences out the keys
/// below its low fence (`Db::name_takes`), so a real merge's output left
/// unnamed in the range the name used to fence, whose last key nothing
/// the slot names holds, is put beside such a piece: the open refuses it
/// in the check's words and leaves the directory as it found it. The
/// output is a twin store's, built alike but for the run's first key, at
/// its merge's sync hold.
#[test]
fn a_segment_unnamed_beside_a_piece_below_its_fence_is_refused() {
    let s = a_piece_below_its_fence_at("below-fence-unnamed", 1, emptied_files, b"x");
    let mut t = a_piece_below_its_fence_at("below-fence-unnamed-twin", 1, emptied_files, b"y");
    assert!(
        !s.model.contains_key(&t.run[0]),
        "premise: the twin's first key is not the store's"
    );
    let low = t.run[1].strip_suffix(b"-run".as_slice()).unwrap().to_vec();
    let hex: String = low.iter().map(|b| format!("{b:02x}")).collect();
    let before = seg_names(&t.d);
    let db = Db::open(&t.d, emptied_files()).unwrap();
    assert_eq!(db.pieces_widened(), 1, "the twin's open widened the piece");
    let mut db = Held::new(db);
    db.hold_merge_sync(true);
    above(&mut db, &mut t, "w", 2000);
    db.seal().unwrap();
    wait_for("a merge at its sync hold", || db.merge_waits_at_sync());
    let held = scratch("below-fence-unnamed-held");
    copy_as_killed(&db, &t.d, &held);
    db.hold_merge_sync(false);
    drop(db);
    // The twin's merge output over the range below the piece's named low
    // fence: its last key is the twin's run's first.
    let outputs: Vec<String> = seg_names(&held)
        .into_iter()
        .filter(|n| {
            !before.contains(n) && n.starts_with("par-") && n.ends_with(&format!("-{hex}.sup"))
        })
        .collect();
    assert_eq!(
        outputs.len(),
        1,
        "premise: one output below the fence {:?}: {:?}",
        String::from_utf8_lossy(&low),
        seg_names(&held)
    );
    let stray = &outputs[0];
    assert!(
        !seg_names(&s.d).contains(stray),
        "premise: the store has no file named {stray}"
    );
    std::fs::copy(held.join(stray), s.d.join(stray)).unwrap();
    let found = common::store_names(&s.d);
    let e = Db::open(&s.d, emptied_files())
        .err()
        .unwrap_or_else(|| panic!("the open took {stray} beside the piece"));
    let words = e.to_string();
    assert!(
        words.contains(&format!(
            "{stray} holds keys nothing the slot names holds, and neither does a run's temp name"
        )),
        "the refusal's words: {words}"
    );
    assert_eq!(
        common::store_names(&s.d),
        found,
        "the refusal changed the directory"
    );
    // Without it the store opens and reads, the piece widened.
    std::fs::remove_file(s.d.join(stray)).unwrap();
    let db = Db::open(&s.d, emptied_files()).unwrap();
    assert_eq!(db.pieces_widened(), 1, "the open widened the piece");
    hold_below("without the stray output", &db, &s);
    drop(db);
    for d in [&s.d, &t.d, &held] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// The merge that lays the piece's keys over their partitions, killed at
/// each of its windows -- its outputs written and named, their names not
/// yet synced; its outputs synced and not landed; landed with its slot
/// written -- and the store opened from what the kill left: every key
/// reads its values, the merges after the open lay the keys, and the
/// piece is retired.
#[test]
fn the_merge_over_a_piece_below_its_fence_holds_at_each_crash_window() {
    let mut s = a_piece_below_its_fence("below-fence-windows", 1, emptied_options);
    let db = Db::open(&s.d, emptied_options()).unwrap();
    assert_eq!(db.pieces_widened(), 1, "the open widened the piece");
    let mut db = Held::new(db);
    db.hold_merge_sync(true);
    above(&mut db, &mut s, "w", 2000);
    db.seal().unwrap();
    wait_for("a merge at its sync hold", || db.merge_waits_at_sync());
    let at_sync = scratch("below-fence-at-sync");
    copy_as_killed(&db, &s.d, &at_sync);
    db.hold_merge_landing(true);
    db.hold_merge_sync(false);
    wait_for("a merge at its landing hold", || {
        db.merge_waits_at_landing()
    });
    let at_landing = scratch("below-fence-at-landing");
    copy_as_killed(&db, &s.d, &at_landing);
    db.hold_merge_landing(false);
    db.flush().unwrap();
    let landed = scratch("below-fence-landed");
    copy_as_killed(&db, &s.d, &landed);
    hold_below("the store that went on", &db, &s);
    drop(db);
    for (what, c) in [
        ("killed before the merge's sync", &at_sync),
        ("killed at the merge's landing", &at_landing),
        ("killed after the merge landed", &landed),
    ] {
        let mut db = Db::open(c, emptied_options()).unwrap_or_else(|e| panic!("{what}: {e}"));
        let widened = db.pieces_widened();
        assert_eq!(
            widened,
            usize::from(seg_names(c).contains(&s.piece)),
            "{what}: widened where the piece stands"
        );
        hold_below(what, &db, &s);
        db.flush()
            .unwrap_or_else(|e| panic!("{what}: the flush: {e}"));
        hold_below(&format!("{what}, flushed"), &db, &s);
        assert!(!seg_names(c).contains(&s.piece), "{what}: the piece stands");
        drop(db);
        let _ = std::fs::remove_dir_all(c);
    }
    let _ = std::fs::remove_dir_all(&s.d);
}

/// A store at rest merges nothing, whatever its files weigh beside its keys
/// and values: a join leaves fewer partitions than it takes, so the joins
/// a landing starts end.
#[test]
fn a_store_at_rest_is_joined_by_nothing() {
    for (key, value, n, pb) in [
        (4usize, 0usize, 400_000u64, 1usize << 20),
        (4, 1, 400_000, 1 << 20),
        (8, 0, 200_000, 1 << 20),
        (60, 0, 60_000, 1 << 20),
        (16, 8, 100_000, 256 << 10),
        (4, 900, 6_000, 256 << 10),
    ] {
        let what = format!("keys of {key}, values of {value}");
        let d = scratch(&format!("join-rest-{key}-{value}"));
        let opts = Options {
            partition_bytes: Some(pb),
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let v = vec![b'v'; value];
        let name = |i: u64| {
            let mut k = ((i * 7_919 % n) as u32 * 7).to_be_bytes().to_vec();
            k.resize(key, b'k');
            k
        };
        for i in 0..n {
            db.append(&name(i), &v);
            if i % 1_000 == 999 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        let parts = db.levels().0;
        assert!(parts >= 4, "premise, {what}: {parts} partitions");
        // A flush of one key merges the range it is of.
        let before = db.seal_waits().merges;
        db.append(&name(0), &v);
        db.commit().unwrap();
        db.flush().unwrap();
        let merged = db.seal_waits().merges - before;
        assert!(merged <= 1, "{what}: {merged} merges of a flush of a key");
        // And a seal, whose landing and every landing after it plan for
        // themselves: a settle would land what is in flight and plan
        // nothing. A chain that never ends is the wait's failure.
        db.append(&name(1), &v);
        db.commit().unwrap();
        let before = db.seal_waits();
        db.seal().unwrap();
        let mut quiet = 0;
        common::wait_for(&format!("{what}: the landings' end"), || {
            let done = db.seal_waits().plans > before.plans && db.in_flight() == (false, false);
            quiet = if done { quiet + 1 } else { 0 };
            quiet >= 20
        });
        let merged = db.seal_waits().merges - before.merges;
        assert!(merged <= 1, "{what}: {merged} merges after a seal of a key");
        assert!(db.levels().0 <= parts, "{what}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Partitions whose files together hold more records than one key section
/// takes are joined as far as one does.
#[test]
fn a_join_is_of_what_one_key_section_holds() {
    let d = scratch("join-recs");
    let mut opts = Options {
        partition_bytes: Some(4 << 20),
        join_partitions: false,
        ..common::options()
    };
    opts.segment.max_recs = 320 << 10;
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for r in 0..100u32 {
        for i in 0..20 {
            db.append(format!("key-{r:06}-{i:02}").as_bytes(), &[b'v'; 200]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    assert_eq!(db.levels(), (100, 0), "premise");
    drop(db);
    opts.join_partitions = true;
    let mut db = Db::open(&d, opts).unwrap();
    db.append(b"key-999999", b"");
    db.commit().unwrap();
    db.flush().unwrap();
    let (parts, l0) = db.levels();
    assert!((2..=12).contains(&parts) && l0 == 0, "{parts}, {l0}");
    let mut n = 0;
    db.scan(b"", 1 << 20, kv(&mut |_, _| n += 1)).unwrap();
    assert_eq!(n, 2001);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Where a test cuts a merge's outputs lower than the key section's limit
/// (`Db::set_merge_cut_bytes`), partitions are joined as far as one such
/// output holds, and none where it holds no two of them.
#[test]
fn a_join_is_of_what_an_output_a_test_cuts_holds() {
    for (cut, least, most) in [(2 << 10, 40, 41), (40 << 10, 4, 20)] {
        let d = scratch("join-cut");
        let mut opts = Options {
            partition_bytes: Some(4 << 20),
            join_partitions: false,
            ..common::options()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for r in 0..40u32 {
            for i in 0..20 {
                db.append(format!("key-{r:06}-{i:02}").as_bytes(), &[b'v'; 200]);
            }
            db.commit().unwrap();
            db.flush().unwrap();
        }
        assert_eq!(db.levels(), (40, 0), "premise");
        drop(db);
        opts.join_partitions = true;
        let mut db = Db::open(&d, opts).unwrap();
        db.set_merge_cut_bytes(Some(cut));
        db.append(b"key-999999", b"");
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let (parts, l0) = db.levels();
        assert!(
            (least..=most).contains(&parts) && l0 == 0,
            "{cut}: {parts}, {l0}"
        );
        let mut n = 0;
        db.scan(b"", 1 << 20, kv(&mut |_, _| n += 1)).unwrap();
        assert_eq!(n, 801);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Small flushes of short keys with no value, whose files are many times
/// their keys, are joined up to what one output holds, whether as they come
/// or all together in a store that did not join them.
#[test]
fn small_flushes_of_short_keys_are_joined_as_far_as_their_files_say() {
    for late in [false, true] {
        let d = scratch(&format!("join-short-{late}"));
        let opts = |join| Options {
            partition_bytes: Some(1 << 20),
            join_partitions: join,
            ..common::options()
        };
        let mut db = Db::create(&d, opts(!late)).unwrap();
        let mut most = 0;
        for r in 0..150u32 {
            for i in 0..500u32 {
                db.append(&(r * 500 + i).to_be_bytes(), b"");
            }
            db.commit().unwrap();
            db.flush().unwrap();
            most = most.max(db.levels().0);
        }
        if late {
            assert_eq!(db.levels(), (150, 0), "premise");
            drop(db);
            db = Db::open(&d, opts(true)).unwrap();
            db.append(&[0xff; 4], b"");
            db.commit().unwrap();
            db.flush().unwrap();
            most = db.levels().0;
        }
        assert!(most <= 24, "{most} partitions of 150 flushes, late {late}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// More than sixteen small partitions are joined though no stretch of them
/// holds four times its largest, once, and in a store of short keys with
/// empty values too, whose files are many times their keys: what the joins
/// leave is joined by nothing more.
#[test]
fn a_long_run_of_small_partitions_is_joined_once() {
    let d = scratch("join-long");
    let opts = |join| Options {
        partition_bytes: Some(1 << 20),
        join_partitions: join,
        ..common::options()
    };
    let mut db = Db::create(&d, opts(false)).unwrap();
    let mut n = 0u32;
    // The keys of each: a stretch before a larger one adds up to less than
    // it does.
    let side = [100, 500, 100, 1500, 100, 500, 100];
    let of: Vec<u32> = [&side[..], &[3000], &side, &side[..2]].concat();
    for &keys in &of {
        for _ in 0..keys {
            db.append(&n.to_be_bytes(), b"");
            n += 1;
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    assert_eq!(db.levels(), (17, 0), "premise");
    drop(db);
    let sizes = partition_files(&d);
    for i in 0..sizes.len() {
        for j in i + 1..sizes.len() {
            let w = &sizes[i..=j];
            assert!(
                w.iter().sum::<u64>() < 4 * w.iter().max().unwrap(),
                "premise: {w:?} of {sizes:?}"
            );
        }
    }
    let mut db = Db::open(&d, opts(true)).unwrap();
    db.flush().unwrap();
    let left = db.levels().0;
    assert!(left <= 2, "{left} partitions of {sizes:?}");
    let merges = db.seal_waits().merges;
    assert!((1..=2).contains(&merges), "{merges} merges");
    for _ in 0..10 {
        db.flush().unwrap();
        db.settle().unwrap();
    }
    assert_eq!(db.seal_waits().merges, merges, "joined again");
    assert_eq!(
        db.scan(b"", usize::MAX, kv(&mut |_, _| ())).unwrap(),
        n as usize
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// An ascending load over a small store is promoted alone, whichever way
/// its tables reach their files: the seals of a young store are of a tenth
/// of it, and no join takes what they land beside, nor the last partition,
/// whose lower fence the pieces of the load are cut at. How many partitions
/// it leaves is the landings' timing (`Reader::seal_threshold`) and is not
/// held.
#[test]
fn an_ordered_load_over_a_small_store_is_joined_by_no_merge() {
    for direct in [true, false] {
        let d = scratch(&format!("join-young-{direct}"));
        let opts = Options {
            direct_ingest: direct,
            memory_budget: Some(4 << 30),
            ..Options::default()
        };
        assert!(opts.join_partitions, "premise: the store joins");
        let mut db = Db::create(&d, opts).unwrap();
        for i in 0..2_000_000u32 {
            db.append(format!("key-{i:012}").as_bytes(), &[b'v'; 100]);
            if i % 1_000 == 999 {
                db.commit().unwrap();
            }
            if i == 39_999 {
                db.flush().unwrap();
            }
        }
        db.flush().unwrap();
        db.settle().unwrap();
        let (parts, pieces) = db.levels();
        assert!(parts > 10, "premise, direct {direct}: {parts} partitions");
        assert_eq!((db.seal_waits().merges, pieces), (0, 0), "direct {direct}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}
