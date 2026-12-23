use super::*;

/// The key a cut is ahead of is written to the new output, and a mark
/// the walk put on it before the cut (`Emitter::fresh`) goes with it:
/// the new output is never taken for a partition's keys
/// (`kept_keys`), whatever the output the cut finished took.
#[test]
fn the_output_a_cut_opens_keeps_the_mark_of_the_key_it_is_cut_ahead_of() {
    let dir = std::env::temp_dir().join(format!("supdb-next-cut-fresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = Db::create(&dir, Options::default()).unwrap();
    let opts = Db::segment_opts(&Options::default());
    let taken = std::sync::Mutex::new(Vec::new());
    let mut em = Emitter {
        rest: NoRest,
        dir: &dir,
        opts: &opts,
        sync_every: Options::default().seal_sync_every,
        inline_max: 256,
        ord_durable: true,
        index_first: false,
        pieces: vec![Piece {
            from: 0,
            to: 2,
            lo: Vec::new(),
            hi: None,
            id: None,
            bytes: 0,
        }],
        pi: 0,
        r: 0,
        w: None,
        end_seq: 1,
        ids: &db.shared,
        taken: Some(&taken),
        cuts: 0,
        cut_on: true,
        cut_at: Some(1),
        unrested: Vec::new(),
        out: Vec::new(),
        fresh: 0,
        kept_keys: Vec::new(),
        zfinish: None,
        syncs: 0,
        helpers: 0,
    };
    let value = |w: &mut PieceWriter| {
        w.value(b"v");
        Ok(())
    };
    em.key(b"a", value).unwrap();
    // `b` is one no partition among the inputs held, marked before the
    // emitter is asked for it, as both walks mark it.
    em.fresh();
    em.key(b"b", value).unwrap();
    assert_eq!(em.cuts, 1, "premise: the output was cut ahead of b");
    let out = em.finish(2).unwrap();
    assert_eq!(out.names.len(), 2, "premise: two outputs");
    assert!(
        !out.kept_keys.contains(&out.names[1]),
        "the output holding b, a fresh key, was taken for a partition's keys: {:?}",
        out.kept_keys
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
