use super::segment_open::KeysWithin;
use super::*;

/// A form build verifies through the segment's checks while pieces
/// are left to them, through checks the segment keeps for its builds
/// where nothing else checks it -- the same ones at every build -- and
/// not at all where the open verified it or the checks verified every
/// piece (`Seg::build_verify`).
#[test]
fn a_builds_verify_is_the_segments() {
    let dir = std::env::temp_dir().join(format!("supdb-next-build-verify-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for k in 0..3000u32 {
        db.append(
            format!("key-{k:05}").as_bytes(),
            format!("value-{k:05}").as_bytes(),
        );
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.close().unwrap();
    // The close promotes the piece: the store's one segment, whichever
    // level holds it.
    let piece = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|n| n.ends_with(".sup"))
        .expect("a segment");
    let store = std::sync::Arc::new(crate::flatindex::StoreChecks::default());
    let open = |k: KeyCheck| Seg::open(&dir, &piece, false, false, true, k, &store).unwrap();

    let seg = open(KeyCheck::AtOpen);
    assert!(matches!(seg.build_verify(&store), zfile::KeyVerify::No));

    let seg = open(KeyCheck::AtFirstRead);
    let own = seg
        .lazy
        .as_ref()
        .and_then(|l| l.keys.clone())
        .expect("checks");
    assert!(!own.all(), "premise: pieces left to the reads");
    let zfile::KeyVerify::Through(c) = seg.build_verify(&store) else {
        panic!("pieces left: through the segment's checks");
    };
    assert!(std::sync::Arc::ptr_eq(&c, &own), "the segment's own checks");
    seg.blob.for_zfile().verify_through(&c).unwrap();
    assert!(own.all());
    assert!(matches!(seg.build_verify(&store), zfile::KeyVerify::No));

    let seg = open(KeyCheck::Never);
    let (zfile::KeyVerify::Through(a), zfile::KeyVerify::Through(b)) =
        (seg.build_verify(&store), seg.build_verify(&store))
    else {
        panic!("unchecked: through the segment's build checks");
    };
    assert!(
        std::sync::Arc::ptr_eq(&a, &b),
        "the same checks at every build"
    );
    let before = store.hashed();
    seg.blob.for_zfile().verify_through(&a).unwrap();
    assert!(store.hashed() > before, "kept for the store");
    drop(seg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The ordered index's builder takes what its segment's records can hold
/// and refuses a key past it, as damage, with none kept past it: a walk
/// that hands one long key over and over, as a section forged to point
/// every rank at one record would, holds no more than the records' bytes.
#[test]
fn an_index_is_not_composed_of_more_than_its_records() {
    let long = [b'k'; 60_000];
    let walked = |times: usize, records: usize| {
        Seg::keys_within(times, long.len(), records, |push| {
            (0..times).for_each(|_| push(&long));
            Ok(())
        })
    };
    assert_eq!(walked(3, 180_000).unwrap().len(), 3);
    let mut keys = KeysWithin::new(130_000);
    (0..9).for_each(|_| keys.push(&long));
    assert_eq!(keys.b.len(), 2, "a key past the room is kept");
    assert_eq!(KeysWithin::new(usize::MAX).room, u32::MAX as usize);
    for (times, records) in [(4, 180_000), (2, 119_999)] {
        let e = walked(times, records).err().expect("more than the records");
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{e}");
        assert!(e.to_string().contains("records that overlap"), "{e}");
    }
}

/// A walk is counted under random advice where its reader was advised
/// random last (`Walk::note`, `Blob::advised_random`), and not after
/// the reader was advised normal again: what `tests/walks.rs` holds at
/// none is a count that fires.
#[test]
fn a_walk_under_random_advice_is_counted() {
    let dir = std::env::temp_dir().join(format!("supdb-next-walk-count-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opts = Options::default();
    let tmp = dir.join("seal-00000003.tmp");
    let mut w = PieceWriter::create(&tmp, &Db::segment_opts(&opts), 0, opts.inline_bytes).unwrap();
    for i in 0..100u32 {
        w.begin(format!("key-{i:04}").as_bytes()).unwrap();
        w.value(b"v");
        w.end_with(false).unwrap();
    }
    drop(w.finish_unsynced().unwrap());
    let blob = Blob::open_with(vault::map(&tmp).unwrap(), Default::default()).unwrap();
    let random = |w: Walk| Db::in_order_walks()[w as usize][1];
    let before = random(Walk::Bare);
    Seg::for_each_key(&blob, Walk::Bare, |_| {}).unwrap();
    assert_eq!(random(Walk::Bare), before, "a walk unadvised");
    blob.advise_random();
    Seg::for_each_key(&blob, Walk::Bare, |_| {}).unwrap();
    assert_eq!(random(Walk::Bare), before + 1, "a walk advised random");
    blob.advise_normal();
    Seg::for_each_key(&blob, Walk::Bare, |_| {}).unwrap();
    assert_eq!(
        random(Walk::Bare),
        before + 1,
        "a walk advised normal again"
    );
    drop(blob);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A long scan walked with rests, as one under a cipher is, answers an
/// error at a page of counted keys that hands over nothing, as the other
/// walks taken a page at a time do (`tests/db.rs`,
/// `a_page_of_counted_keys_with_no_value_is_an_error_and_not_a_loop`):
/// it began the same page again until its count was the limit.
#[cfg(feature = "cipher")]
#[test]
fn a_rested_scan_ends_at_a_page_that_hands_nothing() {
    let dir = std::env::temp_dir().join(format!("supdb-next-rested-bare-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        zpages: ZPages::Off,
        ..Options::default()
    };
    let key = |k: usize| format!("key-{k:05}").into_bytes();
    let keys = 2 * SCAN_REST + 100;
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    for k in 0..keys {
        db.append(&key(k), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "premise: one partition");
    let mut handed = 0;
    {
        let e = db.enter();
        assert_eq!(
            e.r.scan_rested(b"", keys, |_, _| handed += 1).unwrap(),
            keys,
            "a partition as this engine writes it, page after page"
        );
    }
    assert_eq!(handed, keys);
    db.close().unwrap();
    for f in std::fs::read_dir(&dir).unwrap().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        if name.starts_with("par-") && name.ends_with(".sup") {
            let mut w = SegmentWriter::create(&f.path(), &SegmentOptions::default()).unwrap();
            for k in 0..keys {
                w.begin(&key(k)).unwrap();
                w.end().unwrap();
            }
            w.finish(1).unwrap();
        } else if name.starts_with("ord-") {
            std::fs::remove_file(f.path()).unwrap();
        }
    }
    let db = Db::open(&dir, opts).unwrap();
    assert_eq!(db.bare_walks(), (0, 0), "the slot says it holds none");
    let e = db.enter();
    let mut handed = 0;
    let said =
        e.r.scan_rested(b"", keys, |_, _| handed += 1)
            .expect_err("a page that hands nothing");
    assert!(said.to_string().contains("keys with no value"), "{said}");
    assert_eq!(handed, 0);
    drop(e);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
