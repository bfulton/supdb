use super::*;

/// A flush's drain is bound by what its rounds drain (`drain_rounds`):
/// handed a round that merges nothing, it answers at once and in its
/// own words, where a drain bound by nothing would ask for ever. The
/// liar counts its turns and gives up at a thousand, so that the loop
/// with its bound taken out ends too, in the liar's words. Then the
/// drain's own round, over the same store, drains it.
#[test]
fn a_drain_whose_round_drains_nothing_answers_at_once() {
    let d = std::env::temp_dir().join(format!("supdb-next-drain-liar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let opts = Options {
        publish_in_background: false,
        l0_trigger: 1000,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for round in 0..3u32 {
        for i in 0..50u32 {
            // Below the keys before them, so no round is a run that a
            // promotion takes whole.
            db.put(format!("k{:02}-{i:03}", 9 - round).as_bytes(), b"v");
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
    }
    let mut asked = 0u32;
    let e = db
        .with_maint(|m| {
            assert!(m.drain_left() >= 2, "premise: pieces to drain");
            m.drain_rounds(&mut |_| {
                asked += 1;
                if asked >= 1000 {
                    return Err(err("the liar was asked a thousand rounds"));
                }
                Ok(())
            })
        })
        .expect_err("a round that drains nothing");
    assert!(
        e.to_string().contains("a merge round drained nothing"),
        "the drain's own answer: {e}"
    );
    assert_eq!(asked, 1, "answered at the first round that drained nothing");
    db.with_maint(|m| {
        m.drain_rounds(&mut Maint::drain_round)?;
        assert_eq!(m.drain_left(), 0, "the drain's own round drains the store");
        Ok(())
    })
    .unwrap();
    db.flush().unwrap();
    assert_eq!(db.count(b"k09-000").unwrap(), 1);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// And a drain whose rounds each drain a little goes on for as many as
/// that takes: a round here merges the first range that holds a piece
/// and no other, over more than a hundred partitions with a piece
/// each, so the drain is a round a partition. The first version
/// answered an error at the sixty-fifth.
#[test]
fn a_drain_whose_rounds_each_drain_a_little_takes_as_many_as_it_needs() {
    let d = std::env::temp_dir().join(format!("supdb-next-drain-slow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let opts = Options {
        publish_in_background: false,
        seal_bytes: 64 << 20,
        partition_bytes: Some(32 << 10),
        l0_trigger: 1000,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for i in 0..60_000u32 {
        db.append(format!("k{i:06}").as_bytes(), &[b'a'; 40]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    // A key in every partition, sealed: a piece over each, aligned.
    for i in (0..60_000u32).step_by(50) {
        db.append(format!("k{i:06}b").as_bytes(), b"b");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    let mut rounds = 0usize;
    db.with_maint(|m| {
        let pieces = m.drain_left();
        assert!(
            pieces > 64 && m.pieces_aligned(),
            "premise: more than sixty-four pieces, each over a partition: {pieces}"
        );
        m.drain_rounds(&mut |m| {
            rounds += 1;
            let one: Vec<Fence> = m
                .merge_due(1, false)
                .into_iter()
                .flatten()
                .take(1)
                .collect();
            m.start_compact(Some(one), false)?;
            m.join_compact()
        })?;
        assert_eq!(m.drain_left(), 0);
        assert_eq!(rounds, pieces, "a round a piece");
        Ok(())
    })
    .unwrap();
    assert_eq!(db.count(b"k000000b").unwrap(), 1);
    assert_eq!(db.count(b"k059950b").unwrap(), 1);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A piece aligned to no range is due with every range it is over: the
/// first such piece's alone where the trigger asks, and every such
/// piece's where a drain does. The ranges are those of a store of the
/// same keys cut finer, over which each piece of this one is wide.
#[test]
fn the_first_wide_pieces_ranges_are_due_and_every_ones_to_a_drain() {
    let made = |name: &str, partition: usize| {
        let name = format!("supdb-next-drain-{name}-{}", std::process::id());
        let d = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&d);
        let opts = Options {
            publish_in_background: false,
            partition_bytes: Some(partition),
            l0_trigger: 1000,
            ..Options::default()
        };
        let mut db = Db::create(&d, opts).unwrap();
        for (from, step) in [(0, 1), (1, 40)] {
            for i in (from..20_000u32).step_by(step) {
                db.append(format!("k{i:06}").as_bytes(), &[b'a'; 40]);
            }
            db.commit().unwrap();
            if from == 0 {
                db.flush().unwrap();
            }
        }
        db.seal().unwrap();
        db.settle().unwrap();
        (db, d)
    };
    let (mut db, d) = made("wide", 128 << 10);
    let (mut fine, fine_d) = made("fine", 16 << 10);
    let segs = |db: &mut Db| db.with_maint(|m| Ok(m.segs().to_vec())).unwrap();
    let (mut parts, mut pieces) = (segs(&mut fine), segs(&mut db));
    parts.retain(|s| s.level > 0);
    pieces.retain(|s| s.level == 0);
    let under = |s: &Seg| -> Vec<Fence> {
        let met = parts
            .iter()
            .filter(|p| fences_overlap(&s.lo, &s.hi, &p.lo, &p.hi));
        met.map(|p| (p.lo.clone(), p.hi.clone())).collect()
    };
    let first = under(&pieces[0]);
    assert!(
        pieces.len() > 2 && first.len() > 1 && first.len() < parts.len(),
        "premise: {} pieces, the first over {} of {}",
        pieces.len(),
        first.len(),
        parts.len()
    );
    db.with_maint(|m| {
        assert_eq!(m.merge_due_in(&parts, 1, false), first);
        assert_eq!(m.merge_due_in(&parts, 1, true).len(), parts.len());
        Ok(())
    })
    .unwrap();
    // A store whose partitions are the finer ones: a piece over several has
    // the landings plan, however few there are, and no piece does not.
    fine.with_maint(|m| {
        assert!(
            !m.range_behind(usize::MAX),
            "premise: every piece is cut at them"
        );
        let stood = m.segs().to_vec();
        m.publish_segs(parts.iter().chain(&pieces[..1]).cloned().collect());
        let behind = m.range_behind(usize::MAX);
        m.publish_segs(stood);
        assert!(behind, "a piece cut at other fences");
        Ok(())
    })
    .unwrap();
    drop((pieces, parts, db, fine));
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&fine_d);
}
