use super::*;

/// A refused merge's inputs are kept as refused only while each of
/// them is live: once a later merge retires them, the next plan drops
/// the set, so that the list holds no more than the refusals standing.
#[test]
fn a_refused_set_whose_inputs_retire_is_dropped_at_the_next_plan() {
    let dir =
        std::env::temp_dir().join(format!("supdb-next-refused-pruned-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut opts = Options {
        seal_bytes: 8 << 10,
        partition_bytes: Some(1 << 30),
        l0_trigger: 2,
        publish_in_background: false,
        upkeep: Upkeep::Inline,
        sync: SyncPolicy::Always,
        ..Options::default()
    };
    opts.segment.max_recs = 72 << 10;
    opts.merge_past_recs = true;
    let mut db = Db::create(&dir, opts).unwrap();
    let mut refused = false;
    for round in 0..12u32 {
        for i in 0..400u32 {
            db.append(
                format!("k{i:05}").as_bytes(),
                format!("v{round}-{i:040}").as_bytes(),
            );
        }
        db.commit().unwrap();
        db.seal().unwrap();
        if db.settle().is_err() {
            refused = true;
            break;
        }
    }
    assert!(refused, "premise: a merge was refused");
    let held = db.with_maint(|m| Ok(m.merges_refused.clone())).unwrap();
    assert_eq!(held.len(), 1, "premise: the refusal is kept: {held:?}");
    // Every key deleted: the merge over the refused inputs and the
    // deletes fits, lands, and retires the refused set's inputs.
    for i in 0..400u32 {
        db.delete(format!("k{i:05}").as_bytes());
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    db.flush().unwrap();
    let live: Vec<String> = db
        .with_maint(|m| Ok(m.segs().iter().map(|s| s.name.clone()).collect()))
        .unwrap();
    assert!(
        held[0].iter().all(|n| !live.contains(n)),
        "premise: the refused inputs retired: {held:?} live {live:?}"
    );
    db.append(b"z", b"z");
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    db.flush().unwrap();
    let left = db.with_maint(|m| Ok(m.merges_refused.clone())).unwrap();
    assert!(left.is_empty(), "a set of retired inputs kept: {left:?}");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
