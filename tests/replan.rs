//! A plan that collects a landing before it acts plans again from the
//! landed store. A binary of its own: it waits for a merge's thread to end
//! by the kernel's list of the process's threads, which every merge of
//! every test in one binary would share. Linux's, where that list is.
#![cfg(target_os = "linux")]

mod capped;
mod common;
use capped::{capped_store, hold_to, merging, piece_in, until, until_planned, Held};
use common::seg_names;
use supdb::Db;

/// Whether a merge's thread is alive in this process: by its name in the
/// kernel's list of the process's threads, where a thread that has ended
/// is no longer.
fn merge_threads() -> bool {
    std::fs::read_dir("/proc/self/task")
        .map(|tasks| {
            tasks.flatten().any(|t| {
                std::fs::read_to_string(t.path().join("comm"))
                    .is_ok_and(|c| c.trim() == "supdb-merge")
            })
        })
        .unwrap_or(false)
}

/// A plan that collects a landing before it acts plans again, from the
/// store that landing left (`Maint::replan_owed`). The race made wide by
/// the holds: the merge in flight held at its landing, the segment work's
/// plan held at its start, which comes after its last look for a landing
/// to collect; the merge let go and its thread ended, uncollected; then
/// the plan let go. It reads its due ranges from the store as it stood
/// before the landing, and collects the landing as it starts a merge.
/// Acting on what it read, it merged the range the landing had just
/// rewritten, ahead of two that held more pieces; given up and planned
/// again, the next merge takes one of those.
#[test]
fn a_plan_that_collects_a_landing_plans_again_from_the_landed_store() {
    let (d, db, keys, fences) = capped_store("cap-replan");
    let all = [1usize, 2, 3];
    let merges0 = db.seal_waits().merges;
    let mut seen: std::collections::HashSet<String> = seg_names(&d).into_iter().collect();
    let mut db = Held::new(db);
    db.hold_merge_landing(true);
    let piece = |db: &mut Db, keys: &[Vec<u8>]| piece_in(db, &fences, &all, keys);
    for _ in 0..4 {
        let plans = db.seal_waits().plans;
        piece(&mut db, &keys);
        until_planned(&db, plans, 1);
    }
    assert_eq!(db.stats().merges_in_flight, 1);
    let first = merging(&d, &fences, &all, &mut seen);
    // The plan held; a seal's landing brings the segment work to it with
    // the merge still held at its own landing.
    db.hold_merge_plan(true);
    piece(&mut db, &keys);
    until("the plan, the merge held", &|| db.merge_plan_waits());
    // The merge let land: its thread ends, and nothing collects it, the
    // one collector waiting at the plan's hold.
    db.hold_merge_landing(false);
    until("the merge's thread ended", &|| !merge_threads());
    assert_eq!(
        db.seal_waits().merges,
        merges0,
        "premise: the landing not yet collected"
    );
    // The next merge held at its landing, and the plan let go.
    db.hold_merge_landing(true);
    db.hold_merge_plan(false);
    until("the first merge collected", &|| {
        db.seal_waits().merges == merges0 + 1
    });
    // The plan owed is made: a merge starts, over a range that holds more
    // pieces than the one just rewritten.
    let next = merging(&d, &fences, &all, &mut seen);
    assert_ne!(
        next, first,
        "the merge after the landing took the range the landing had just rewritten"
    );
    assert_eq!(db.stats().merges_in_flight, 1);
    db.hold_merge_landing(false);
    db.flush().unwrap();
    db.settle().unwrap();
    hold_to(&db, &keys);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
