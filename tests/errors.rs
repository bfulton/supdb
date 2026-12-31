//! The kinds a caller is answered with where a step of the store fails:
//! each way the library words an error from a caught one keeps the caught
//! one's kind and carries it as the source, and only bytes the store
//! refuses read as `InvalidData`. One test a class of the sites that word
//! an error (`vault::context`, `vault::damaged`, `vault::reworded`,
//! `vault::copied`), each with the failure made; the class whose failure
//! is the system's own, a step that cannot open a file, has a binary of
//! its own (`tests/nofile.rs`), since what it changes is the process's.

use std::error::Error as _;
use std::path::PathBuf;
use supdb::{Atomicity, Db, ErrorKind, KeyCheck, Options, SyncPolicy};

mod common;
use common::{kv, scratch, vf};

fn k(i: u32) -> Vec<u8> {
    format!("key {i:08}").into_bytes()
}

/// The errors under `e`, by `source()`, outermost first.
fn chain(e: &supdb::Error) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = e.source();
    while let Some(s) = at {
        out.push(s.to_string());
        at = s.source();
    }
    out
}

/// The store's segment files in `dir`, largest first.
fn segments(dir: &std::path::Path) -> Vec<(u64, String)> {
    let mut v: Vec<(u64, String)> = common::store_names(dir)
        .into_iter()
        .filter(|n| n.ends_with(".sup"))
        .map(|n| (common::store_len(dir.join(&n)), n))
        .collect();
    v.sort();
    v.reverse();
    v
}

/// A read of a segment whose bytes the reader refuses: the answer is the
/// refusal's kind, `InvalidData`, in the step's words, with the segment's
/// own refusal as its source. Made by a changed byte in a segment's value
/// blocks, values long enough to lie outside the key section the open
/// checks, so that the read that reaches the block refuses it.
#[test]
fn a_read_of_a_changed_byte_is_damage_with_the_refusal_under_it() {
    let dir = scratch("read");
    let opts = || Options {
        one_file: false,
        ..common::options()
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    for i in 0..2_000u32 {
        db.append(&k(i), &vec![(i % 251) as u8; 5_000]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    let (len, name) = segments(&dir).into_iter().next().expect("a segment");
    let path = dir.join(&name);
    let pristine = std::fs::read(&path).unwrap();
    // A byte the open does not check and a read does: the first, of a
    // walk through the file, whose store opens and refuses a read.
    let mut found = None;
    for at in (64..len as usize).step_by(len as usize / 64) {
        let mut bytes = pristine.clone();
        bytes[at] ^= 0x5a;
        std::fs::write(&path, &bytes).unwrap();
        let Ok(db) = Db::open(&dir, opts()) else {
            continue;
        };
        let mut failed = None;
        for i in 0..2_000u32 {
            if let Err(e) = db.read_all(&k(i), vf(&mut |_| {})) {
                failed = Some(e);
                break;
            }
        }
        if failed.is_none() {
            failed = db.scan(b"", usize::MAX, kv(&mut |_, _| {})).err();
        }
        drop(db);
        if let Some(e) = failed {
            found = Some(e);
            break;
        }
    }
    let e = found.expect("the premise: a changed byte a read refuses and the open does not");
    assert_eq!(e.kind(), supdb::ErrorKind::Damaged, "{e}");
    let words = e.to_string();
    assert!(
        words.starts_with("segment ") || words.starts_with("block cache read"),
        "the step's words: {words}"
    );
    assert!(words.contains(&name), "the segment named: {words}");
    let under = chain(&e);
    assert!(
        under.first().is_some_and(|s| words.ends_with(s.as_str())),
        "the segment's refusal is the source, as the words show it: {words} / {under:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A failed point read names the partition its key lies in, in a store of
/// several: the read finds the segment again by the key once it has failed
/// (`State::part_read_failed`), so a finding that went wrong would name
/// another's file. Each partition's file is damaged in turn, and read with
/// nothing above it and under a live table that holds every key.
#[test]
fn a_failed_point_read_names_the_partition_of_its_key() {
    let dir = scratch("named");
    let opts = || Options {
        partition_bytes: Some(2 << 20),
        zpages: supdb::ZPages::Off,
        ..plain()
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    for i in 0..4_000u32 {
        db.append(&k(i), &vec![(i % 251) as u8; 5_000]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    let parts = segments(&dir);
    assert!(
        parts.len() > 4,
        "the premise: several partitions: {parts:?}"
    );
    let failed = |db: &Db| {
        (0..4_000u32)
            .find_map(|i| db.read_all(&k(i), vf(&mut |_| {})).err())
            .map(|e| e.to_string())
    };
    for (len, name) in &parts {
        let path = dir.join(name);
        let pristine = std::fs::read(&path).unwrap();
        // The first byte, of a walk through the file, that a read refuses
        // and the open does not.
        let mut found = false;
        for at in (*len as usize / 3..*len as usize).step_by(*len as usize / 16) {
            let mut bytes = pristine.clone();
            bytes[at] ^= 0x5a;
            std::fs::write(&path, &bytes).unwrap();
            let Ok(mut db) = Db::open(&dir, opts()) else {
                continue;
            };
            let Some(alone) = failed(&db) else {
                continue;
            };
            assert!(alone.contains(name.as_str()), "{name} damaged: {alone}");
            for i in 0..4_000u32 {
                db.append(&k(i), b"above");
            }
            db.commit().unwrap();
            let under = failed(&db).expect("the same byte, read under a live table");
            assert!(under.contains(name.as_str()), "{name} damaged: {under}");
            found = true;
            break;
        }
        assert!(found, "the premise: a byte of {name} a point read refuses");
        std::fs::write(&path, &pristine).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A failed scan over pieces no merge has taken names the piece whose read
/// failed, where every piece holds every key: the cursor names it, and not
/// the scan (`Reader::scan_merged`). Each piece's file is damaged in turn,
/// its keys checked at the open and as they are read, where it is read by
/// the piece as one under a cipher is and is named whole all the same.
#[test]
fn a_failed_scan_over_pieces_names_the_piece_that_failed() {
    for key_check in [KeyCheck::AtOpen, KeyCheck::AtFirstRead] {
        a_failed_scan_names_its_piece(key_check);
    }
}

fn a_failed_scan_names_its_piece(key_check: KeyCheck) {
    let dir = scratch("pieces");
    let opts = || Options {
        compact: false,
        key_check,
        zpages: supdb::ZPages::Off,
        scan_block_cache: false,
        ..plain()
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    for round in 0..3u32 {
        for i in 0..200u32 {
            db.append(&k(i), &vec![(i + round) as u8; 5_000]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    db.close().unwrap();
    let pieces = segments(&dir);
    assert_eq!(pieces.len(), 3, "the premise: three pieces: {pieces:?}");
    for (len, name) in &pieces {
        let path = dir.join(name);
        let pristine = std::fs::read(&path).unwrap();
        // The first byte, of a walk through the file, that a scan refuses
        // and the open does not.
        let mut found = false;
        for at in (*len as usize / 3..*len as usize).step_by(*len as usize / 16) {
            let mut bytes = pristine.clone();
            bytes[at] ^= 0x5a;
            std::fs::write(&path, &bytes).unwrap();
            let Ok(db) = Db::open(&dir, opts()) else {
                continue;
            };
            let failed = db.scan(b"", usize::MAX, kv(&mut |_, _| {})).err();
            assert_eq!(segments(&dir), pieces, "the premise: no merge took them");
            db.crash();
            let Some(e) = failed.map(|e| e.to_string()) else {
                continue;
            };
            assert!(
                e.starts_with("segment scan read"),
                "the premise: a piece's read: {e}"
            );
            assert!(e.contains(name.as_str()), "{name} damaged: {e}");
            found = true;
            break;
        }
        assert!(found, "the premise: a byte of {name} a scan refuses");
        std::fs::write(&path, &pristine).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A failed scan through the block cache names the file whose read failed:
/// the partition's, or that of a piece laid over it. Each file is damaged in
/// turn, and every value lies in a block, over which no form file is made.
#[test]
fn a_failed_scan_through_the_block_cache_names_the_file_that_failed() {
    let dir = scratch("cached");
    let opts = |compact| Options { compact, ..plain() };
    let fill = |db: &mut Db, by: usize| {
        for i in (0..400u32).step_by(by) {
            db.append(&k(i), &vec![i as u8; 5_000]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    };
    let mut db = Db::create(&dir, opts(true)).unwrap();
    fill(&mut db, 1);
    db.close().unwrap();
    let mut db = Db::open(&dir, opts(false)).unwrap();
    fill(&mut db, 2);
    fill(&mut db, 3);
    db.close().unwrap();
    let files = segments(&dir);
    let pieces = files.iter().filter(|f| !f.1.starts_with("par-")).count();
    assert!(
        pieces == 2 && files.len() > 2,
        "the premise: two pieces over a partition: {files:?}"
    );
    let mut cached = [0; 2];
    for (len, name) in &files {
        let path = dir.join(name);
        let pristine = std::fs::read(&path).unwrap();
        for at in (*len as usize / 3..*len as usize).step_by(*len as usize / 8) {
            let mut bytes = pristine.clone();
            bytes[at] ^= 0x5a;
            std::fs::write(&path, &bytes).unwrap();
            let Ok(db) = Db::open(&dir, opts(false)) else {
                continue;
            };
            for _ in 0..3 {
                let failed = db.scan(b"", usize::MAX, kv(&mut |_, _| {})).err();
                let Some(e) = failed.map(|e| e.to_string()) else {
                    continue;
                };
                assert!(e.contains(name.as_str()), "{name} damaged: {e}");
                let part = usize::from(name.starts_with("par-"));
                cached[part] += u32::from(e.starts_with("block cache read"));
            }
            db.crash();
        }
        std::fs::write(&path, &pristine).unwrap();
    }
    assert!(
        cached.iter().all(|&n| n > 0),
        "the premise: a piece and the partition read by the block cache: {cached:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A settled store of one partition, closed: its directory and the
/// partition's file name.
fn settled(name: &str) -> (PathBuf, String) {
    let dir = scratch(name);
    let mut db = Db::create(&dir, plain()).unwrap();
    for i in 0..2_000u32 {
        db.append(&k(i), &[(i % 251) as u8; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    let (_, seg) = segments(&dir).into_iter().next().expect("a segment");
    (dir, seg)
}

/// A store of files, whatever the tests' switch, since these tests change
/// a file of the directory by its name.
fn plain() -> Options {
    Options {
        one_file: false,
        ..common::options()
    }
}

/// A segment the open cannot map for any reason but its absence -- a
/// directory where the file was, which the system refuses to map -- is
/// that failure, of its own kind and with the system's code under it, in
/// the segment's words, and is not called missing from the store. (A
/// segment the directory does not hold is refused by the open's look at
/// its manifest slot before any segment is mapped.)
#[test]
fn a_segment_the_open_cannot_map_is_that_failure_and_not_a_missing_one() {
    let (dir, seg) = settled("notafile");
    std::fs::remove_file(dir.join(&seg)).unwrap();
    std::fs::create_dir(dir.join(&seg)).unwrap();
    let e = Db::open(&dir, plain())
        .err()
        .expect("an open of a directory for a segment");
    assert_eq!(
        e.kind(),
        supdb::ErrorKind::Io,
        "the system's refusal to map: {e}"
    );
    assert!(!e.to_string().contains("not in the store"), "{e}");
    assert!(e.to_string().contains(&seg), "the segment named: {e}");
    // The system's own code for a mapping of a directory: Linux answers
    // no such device, macOS an invalid argument.
    let refused = if cfg!(target_os = "macos") {
        libc::EINVAL
    } else {
        libc::ENODEV
    };
    assert_eq!(e.raw_os_error(), Some(refused), "{e}");
    assert_eq!(chain(&e).len(), 2, "{e}: {:?}", chain(&e));
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a caller gives that no envelope is made with is its misuse, the
/// same numbers in a stored header are damage, and a version this build
/// does not know is neither.
#[test]
fn an_envelopes_misuse_its_damage_and_its_version_are_told_apart() {
    use supdb::crypt::{Header, MAX_CHUNK_SHIFT};
    let good = Header::new(5000, 12, [1; 16], 0).unwrap().encode();
    for shift in [0u32, MAX_CHUNK_SHIFT + 1] {
        let e = Header::new(1, shift, [0; 16], 0).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Refused, "{e}");
        let mut b = good;
        b[12..16].copy_from_slice(&shift.to_le_bytes());
        let e = Header::parse(&b).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::Damaged, "{e}");
        assert!(e.to_string().contains("chunk shift"), "{e}");
    }
    let e = Header::new(u64::MAX, 12, [0; 16], 0).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Refused, "{e}");
    let mut b = good;
    b[8] = 9;
    let e = Header::parse(&b).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
}

/// A mapping or an open of a caller's file that the system refuses names
/// the file, and a store asked for where a file is, or below one, answers
/// by kind and in words that say so.
#[test]
fn a_path_that_is_no_store_is_named() {
    let dir = scratch("paths");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("file");
    std::fs::write(&file, "not a store").unwrap();
    let absent = dir.join("absent.sup");
    let ask = |r: supdb::Result<()>, kind, words: &[&str]| {
        let e = r.expect_err("a refusal");
        assert_eq!(e.kind(), kind, "{e}");
        for w in words {
            assert!(e.to_string().contains(w), "{w}: {e}");
        }
    };
    let (at, gone) = (file.display().to_string(), absent.display().to_string());
    // SAFETY: nothing is at the path.
    let mapped = unsafe { supdb::MmapBytes::open(&absent) }.map(drop);
    ask(mapped, ErrorKind::Io, &[&gone, "No such file"]);
    let made = supdb::SegmentWriter::create(file.join("s.sup"), &supdb::SegmentOptions::default());
    ask(made.map(drop), ErrorKind::Io, &["making", &at]);
    ask(
        Db::open(&file, plain()).map(drop),
        ErrorKind::NoStore,
        &["no store at", &at, "there is no directory there"],
    );
    ask(
        Db::create(&file, plain()).map(drop),
        ErrorKind::Exists,
        &[&at, "is not a directory"],
    );
    ask(
        Db::create(file.join("under"), plain()).map(drop),
        ErrorKind::Io,
        &["looking for", &at],
    );
    let store = dir.join("store");
    let mut db = Db::create(&store, plain()).unwrap();
    ask(
        db.checkpoint(dir.join("no/where")),
        ErrorKind::Io,
        &["a checkpoint to", "no/where", "needs its directory"],
    );
    drop(db);
    ask(
        Db::create(&store, plain()).map(drop),
        ErrorKind::Exists,
        &["Db::open opens it"],
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// An open that refuses a segment's bytes, its keys checked at the open,
/// answers the refusal's kind in the segment's words, with the refusal under
/// them.
#[test]
fn an_open_refusing_a_segment_carries_the_refusal() {
    let (dir, seg) = settled("refused");
    let path = dir.join(&seg);
    let mut bytes = std::fs::read(&path).unwrap();
    let at = bytes.len() / 2;
    bytes[at] ^= 0x5a;
    std::fs::write(&path, &bytes).unwrap();
    let at_open = Options {
        key_check: supdb::KeyCheck::AtOpen,
        ..plain()
    };
    let e = Db::open(&dir, at_open)
        .err()
        .expect("the premise: the open refuses the byte");
    assert_eq!(e.kind(), supdb::ErrorKind::Damaged, "{e}");
    let words = e.to_string();
    assert!(words.starts_with(&format!("segment {seg}: ")), "{words}");
    let under = chain(&e);
    assert!(
        under.first().is_some_and(|s| words.ends_with(s.as_str())),
        "the refusal under the words: {words} / {under:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Each kind a caller matches on, answered where its failure is made: an
/// open where there is no store, a creation over one, a second open of
/// one, a write the store cannot hold. (`Damaged`, `Io` and `Kept` are the
/// tests above and `tests/nofile.rs`; the cipher's kinds the test below.)
#[test]
fn each_kind_is_answered_where_its_failure_is_made() {
    let dir = scratch("kinds");
    let _ = std::fs::remove_dir_all(&dir);
    let e = Db::open(&dir, plain()).err().expect("no directory");
    assert_eq!(e.kind(), ErrorKind::NoStore, "{e}");
    assert!(
        e.to_string()
            .starts_with(&format!("no store at {}", dir.display())),
        "{e}"
    );
    assert_eq!(
        e.raw_os_error(),
        Some(libc::ENOENT),
        "the missing directory under it: {e}"
    );
    std::fs::create_dir_all(&dir).unwrap();
    let e = Db::open(&dir, plain()).err().expect("an empty directory");
    assert_eq!(e.kind(), ErrorKind::NoStore, "{e}");
    assert!(
        e.to_string()
            .starts_with(&format!("no store at {}", dir.display())),
        "{e}"
    );
    assert!(dir_is_empty(&dir), "nothing made");

    let mut db = Db::create(&dir, plain()).unwrap();
    let e = Db::open(&dir, plain()).err().expect("a second open");
    assert_eq!(
        e.kind(),
        ErrorKind::Locked,
        "the LOCK held under flock: {e}"
    );
    assert!(e.to_string().contains("LOCK"), "{e}");
    let mut tx = db.begin();
    tx.append(&vec![7u8; supdb::MAX_KEY_LEN + 1], b"v");
    let e = tx.commit().expect_err("a key past the longest");
    assert_eq!(e.kind(), ErrorKind::Refused, "{e}");
    db.append(b"k", b"v");
    db.commit().unwrap();
    drop(db);
    let e = Db::create(&dir, plain())
        .err()
        .expect("a creation over a store");
    assert_eq!(e.kind(), ErrorKind::Exists, "{e}");
    assert!(e.to_string().contains("holds a store"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A transaction refused for a size leaves nothing staged, as any commit
/// that fails: what the writer staged before `begin` is dropped with it,
/// out of a run of ordered ingest as out of the hashed table, and neither
/// the next commit nor a reopen finds it.
#[test]
fn a_transaction_refused_for_a_size_drops_what_was_staged_before_it() {
    for direct_ingest in [true, false] {
        let dir = scratch(&format!("txn-size-{direct_ingest}"));
        let opts = Options {
            direct_ingest,
            ..plain()
        };
        let mut db = Db::create(&dir, opts.clone()).unwrap();
        db.append(b"a", b"0");
        db.commit().unwrap();
        for staged in [false, true] {
            if staged {
                db.append(b"k", b"1");
                assert_eq!(db.runs_unsynced().0.is_some(), direct_ingest);
            }
            let mut tx = db.begin();
            tx.append(b"small", b"v");
            tx.append(&vec![7u8; supdb::MAX_KEY_LEN + 1], b"v");
            let e = tx.commit().expect_err("a key past the longest");
            assert_eq!(e.kind(), ErrorKind::Refused, "{e}");
            db.commit().unwrap();
            assert_eq!(db.count(b"k").unwrap(), 0, "{direct_ingest}, {staged}");
            assert_eq!(db.count(b"small").unwrap(), 0);
        }
        db.append(b"k", b"2");
        db.commit().unwrap();
        assert_eq!(value(&db), b"2", "staged again, once");
        drop(db);
        let db = Db::open(&dir, opts).unwrap();
        assert_eq!(value(&db), b"2");
        assert_eq!(db.count(b"a").unwrap(), 1);
        assert_eq!(db.count(b"small").unwrap(), 0);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What `k` holds.
fn value(db: &Db) -> Vec<u8> {
    let mut v = Vec::new();
    db.read_all(b"k", vf(&mut |b| v.extend_from_slice(b)))
        .unwrap();
    v
}

/// A mistake in a call to a `SegmentWriter` is `Refused`, by each of its
/// calls: no byte of a file is wrong for it.
#[test]
fn a_misuse_of_a_segment_writer_is_not_damage() {
    let dir = scratch("segment-misuse");
    let _ = std::fs::create_dir_all(&dir);
    let make = |inline: usize| {
        let mut w =
            supdb::SegmentWriter::create(dir.join("s.sup"), &supdb::SegmentOptions::default())
                .unwrap();
        w.set_inline_max(inline);
        w
    };
    let refused = |r: supdb::Result<()>, words: &str| {
        let e = r.expect_err(words);
        assert_eq!(e.kind(), ErrorKind::Refused, "{e}");
        assert!(e.to_string().contains(words), "{words}: {e}");
    };
    let long = vec![b'k'; supdb::MAX_KEY_LEN + 1];
    let mut w = make(256);
    refused(w.mark(), "a writer not set to mark");
    refused(w.end(), "end without begin");
    refused(w.begin(&long), "longer than 65,535");
    refused(w.put_one(&long, b"v"), "longer than 65,535");
    w.begin(b"b").unwrap();
    refused(w.begin(b"c"), "begin while a key is open");
    refused(w.put_one(b"c", b"v"), "begin while a key is open");
    refused(w.mark(), "mark while a key is open");
    w.end().unwrap();
    refused(w.begin(b"a"), "strictly increasing");
    refused(w.put_one(b"b", b"v"), "strictly increasing");
    w.begin(b"c").unwrap();
    refused(w.finish(1), "a key still open");
    refused(make(0).mark(), "records-first");
    let sorted = supdb::SegmentWriter::write_sorted(
        &dir.join("t.sup"),
        &supdb::SegmentOptions::default(),
        &supdb::SegmentWrite::default(),
        1,
        &[(&long, &[b"v"])],
    );
    refused(sorted.map(drop), "cannot be a segment");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A call the store does not take is `Refused` and a combination of options
/// it does not make `Unsupported`, neither of them damage: a caller who acts
/// on `Damaged` restores a backup, and nothing here is wrong with the store.
#[test]
fn a_misuse_is_not_damage() {
    let dir = scratch("misuse");
    let mut db = Db::create(&dir, plain()).unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    let r = db.reader().unwrap();
    let e = r
        .put(b"k", b"w")
        .expect_err("a handle of one writer's store");
    assert_eq!(e.kind(), ErrorKind::Refused, "{e}");
    assert!(e.to_string().contains("Atomicity::Write"), "{e}");
    drop(r);
    assert_eq!(value(&db), b"v", "and nothing written");
    drop(db);

    // Each refusal of `check_options`, by the options its words name.
    // A number out of its bounds is one of them, whichever it is.
    let mut piece = plain();
    piece.segment.write_piece = 1 << 60;
    let bad: [(&str, Options); 7] = [
        ("segment.write_piece is 1152921504606846976", piece),
        (
            "EveryN(0)",
            Options {
                sync: SyncPolicy::EveryN(0),
                ..plain()
            },
        ),
        (
            "inline_bytes",
            Options {
                inline_bytes: usize::MAX / 2,
                ..plain()
            },
        ),
        // A write by itself is logged by none of the policies that log.
        (
            "SyncPolicy::Unlogged",
            Options {
                sync: SyncPolicy::Always,
                atomicity: Atomicity::Write,
                ..plain()
            },
        ),
        (
            "SyncPolicy::Unlogged",
            Options {
                sync: SyncPolicy::Explicit,
                atomicity: Atomicity::Write,
                ..plain()
            },
        ),
        (
            "adaptive_shape",
            Options {
                sync: SyncPolicy::Unlogged,
                atomicity: Atomicity::Write,
                adaptive_shape: true,
                ..plain()
            },
        ),
        (
            "shared_writers",
            Options {
                shared_writers: true,
                ..plain()
            },
        ),
    ];
    for (names, opts) in bad {
        let e = Db::open(&dir, opts.clone()).err().expect(names);
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{names}: {e}");
        assert!(e.to_string().contains(names), "{names}: {e}");
        let to = scratch("misuse-new");
        let _ = std::fs::remove_dir_all(&to);
        let e = Db::create(&to, opts).err().expect(names);
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{names}: {e}");
        assert!(!to.exists(), "{names}: a refused creation makes nothing");
    }
    let db = Db::open(&dir, plain()).unwrap();
    assert_eq!(value(&db), b"v", "the store as it was");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The segment writer's refusals of a call it was made wrong: none is
/// damage, which no file here has.
#[test]
fn a_segment_writers_misuse_is_not_damage() {
    use supdb::{SegmentOptions, SegmentWriter};
    let dir = scratch("writer-misuse");
    std::fs::create_dir_all(&dir).unwrap();
    let writer = |n: &str| SegmentWriter::create(dir.join(n), &SegmentOptions::default()).unwrap();
    type Wrong = fn(&mut SegmentWriter) -> supdb::Result<()>;
    let wrong: [(&str, Wrong); 7] = [
        ("increasing order", |w| {
            w.put_one(b"k", b"v")?;
            w.put_one(b"k", b"v")
        }),
        ("increasing order", |w| {
            w.put_one(b"k", b"v")?;
            w.begin(b"a")
        }),
        ("begin while", |w| {
            w.begin(b"k")?;
            w.begin(b"l")
        }),
        ("begin while", |w| {
            w.begin(b"k")?;
            w.put_one(b"l", b"v")
        }),
        ("end without begin", |w| w.end()),
        ("65,535", |w| w.begin(&vec![b'k'; 1 << 16])),
        ("65,535", |w| w.put_one(&vec![b'k'; 1 << 16], b"v")),
    ];
    for (i, (words, f)) in wrong.into_iter().enumerate() {
        let e = f(&mut writer(&i.to_string())).expect_err(words);
        assert_eq!(e.kind(), ErrorKind::Refused, "{e}");
        assert!(e.to_string().contains(words), "{words}: {e}");
    }
    let mut w = writer("open");
    w.begin(b"k").unwrap();
    let e = w.finish(1).expect_err("a key still open");
    assert_eq!(e.kind(), ErrorKind::Refused, "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn dir_is_empty(dir: &std::path::Path) -> bool {
    std::fs::read_dir(dir).unwrap().next().is_none()
}

/// A store under a cipher opened with another answers `WrongKey`, a
/// checkpoint of it, which would write it out in the clear, `Unsupported`,
/// and a second open of it in this process `Locked`.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn the_ciphers_kinds_are_answered_where_their_failures_are_made() {
    use supdb::{Encryption, StoreCipher};
    let under = |n: u8| Options {
        encryption: Encryption::Cipher(
            StoreCipher::new(common::Gcm::new(&[n; 32]), common::Gcm::new).key_id(u64::from(n)),
        ),
        ..plain()
    };
    let dir = scratch("cipherkinds");
    let mut db = Db::create(&dir, under(1)).unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    let dest = scratch("cipherkinds-dest");
    let _ = std::fs::remove_dir_all(&dest);
    let e = db
        .checkpoint(&dest)
        .expect_err("a checkpoint under a cipher");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    // Open in this process already: told by the process's own registry,
    // before the open reaches the lock that a store in the clear is told by
    // (`each_kind_is_answered_where_its_failure_is_made`).
    let e = Db::open(&dir, under(1))
        .err()
        .expect("a second open in this process");
    assert_eq!(e.kind(), ErrorKind::Locked, "{e}");
    assert!(
        e.to_string().contains("open in this process already"),
        "{e}"
    );
    drop(db);
    let e = Db::open(&dir, under(2)).err().expect("another cipher");
    assert_eq!(e.kind(), ErrorKind::WrongKey, "{e}");
    let full = scratch("cipherkinds-full");
    std::fs::create_dir_all(&full).unwrap();
    std::fs::write(full.join("file"), "another's").unwrap();
    let e = Db::create(&full, under(1)).err().expect("a full directory");
    assert_eq!(e.kind(), ErrorKind::Exists, "{e}");
    let _ = std::fs::remove_dir_all(&full);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An envelope's writer given an option out of its bounds, and a reader
/// given a later release's envelope, are told so: neither is damage. A
/// header whose own words are out of their bounds is.
#[test]
fn an_envelopes_misuse_and_a_later_version_are_not_damage() {
    use supdb::crypt::{encrypt, EncryptOptions, Header};
    let aead = common::Gcm::new(&[1; 32]);
    let src = supdb::SliceBytes(b"ten bytes.");
    for chunk_shift in [0, 30] {
        let opts = EncryptOptions {
            chunk_shift,
            ..Default::default()
        };
        let e = encrypt(&src, &mut Vec::new(), &aead, &opts).expect_err("a shift out of bounds");
        assert_eq!(e.kind(), ErrorKind::Refused, "{e}");
        assert!(e.to_string().contains("chunk shift"), "{e}");
    }
    let e = Header::new(u64::MAX, 12, [0; 16], 0).expect_err("a length no envelope holds");
    assert_eq!(e.kind(), ErrorKind::Refused, "{e}");
    let good = Header::new(10, 12, [0; 16], 0).unwrap().encode();
    let with = |at: usize, v: &[u8]| {
        let mut b = good;
        b[at..at + v.len()].copy_from_slice(v);
        Header::parse(&b).expect_err("a header changed")
    };
    let e = with(8, &3u32.to_le_bytes());
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    assert!(e.to_string().contains("of version 3"), "{e}");
    for (at, v) in [(12, &30u32.to_le_bytes()[..]), (16, &[0xff; 8])] {
        let e = with(at, v);
        assert_eq!(e.kind(), ErrorKind::Damaged, "{at}: {e}");
    }
}

/// The error is `io::Error`'s size and converts to it and back by a move:
/// a caller on `io::Result` takes it with `?` and keeps its words, its
/// source and, converted back, its kind.
#[test]
fn the_error_is_an_io_error_both_ways() {
    assert_eq!(
        std::mem::size_of::<supdb::Error>(),
        std::mem::size_of::<std::io::Error>()
    );
    let dir = scratch("convert");
    let _ = std::fs::remove_dir_all(&dir);
    fn on_io(dir: &std::path::Path) -> std::io::Result<Db> {
        Ok(Db::open(dir, plain())?)
    }
    let io = on_io(&dir).err().expect("no directory");
    let words = io.to_string();
    assert!(words.starts_with("no store at "), "{words}");
    assert!(
        std::error::Error::source(&io).is_some(),
        "the source kept: {words}"
    );
    let back = supdb::Error::from(io);
    assert_eq!(back.kind(), ErrorKind::NoStore, "the kind kept: {back}");
    assert_eq!(back.to_string(), words);
    assert_eq!(back.raw_os_error(), Some(libc::ENOENT));
}

/// The two limits a store of many partitions meets are named behind the
/// system's words, which name neither; and no other code's error says a
/// word more than the system's.
#[test]
fn an_error_at_a_limit_of_the_process_names_the_limit() {
    let words = |code: i32| {
        let e = supdb::Error::from(std::io::Error::from_raw_os_error(code));
        (e.to_string(), e.as_io().to_string())
    };
    let names = |code: i32, limit: &str| {
        let (said, system) = words(code);
        assert!(!system.contains(limit), "premise: {system}");
        assert!(said.starts_with(&system) && said.contains(limit), "{said}");
    };
    names(libc::EMFILE, "ulimit -n");
    #[cfg(target_os = "linux")]
    for says in ["vm.max_map_count", "Options::partition_bytes"] {
        names(libc::ENOMEM, says);
    }
    let (said, system) = words(libc::EIO);
    assert_eq!(said, system);
}

/// A copy of a running store's directory, and the places of its files,
/// leave out a temporary name that went after it was listed, as its writer
/// renames it, and fail on any other name that did.
#[test]
fn a_copy_passes_over_a_temporary_name_that_went_and_no_other() {
    let from = common::scratch_name("copy-from");
    let to = common::scratch_name("copy-to");
    std::fs::create_dir_all(&from).unwrap();
    let copied = |gone: &str| {
        for n in ["a.sup", "b.z.tmp", "c.sup"] {
            std::fs::write(from.join(n), n).unwrap();
        }
        let mut listed = common::store_paths(&from);
        assert_eq!(listed.len(), 3);
        common::copy_dir_with(&from, &to, |_| {
            let _ = std::fs::remove_file(from.join(gone));
            true
        });
        let places = common::store_places(&listed);
        listed.retain(|p| !p.ends_with(gone));
        assert_eq!(places.len(), 2, "the premise: one went");
        assert!(places.iter().map(|(p, _)| p).eq(&listed));
        common::store_names(&to)
    };
    assert_eq!(copied("b.z.tmp"), ["a.sup", "c.sup"]);
    for (what, r) in [
        (
            "the copy",
            std::panic::catch_unwind(|| copied("c.sup")).err(),
        ),
        (
            "the places",
            std::panic::catch_unwind(|| common::store_places(&[from.join("d.sup")])).err(),
        ),
    ] {
        assert!(
            r.is_some(),
            "{what} passed over a file with a name of its own"
        );
    }
    let _ = std::fs::remove_dir_all(&from);
    let _ = std::fs::remove_dir_all(&to);
}

/// The names and the numbers a caller across an interface is given a kind
/// by: each kind's name is its variant's, in every form it is written in,
/// and its number the place it has held since it was added, which only a new
/// kind's end of the list extends.
#[test]
fn every_kind_keeps_its_name_and_its_number() {
    let kinds = [
        (ErrorKind::Io, "Io"),
        (ErrorKind::Damaged, "Damaged"),
        (ErrorKind::Exists, "Exists"),
        (ErrorKind::NoStore, "NoStore"),
        (ErrorKind::Locked, "Locked"),
        (ErrorKind::Refused, "Refused"),
        (ErrorKind::Unsupported, "Unsupported"),
        (ErrorKind::WrongKey, "WrongKey"),
        (ErrorKind::Kept, "Kept"),
        (ErrorKind::Internal, "Internal"),
    ];
    for (n, (kind, name)) in kinds.into_iter().enumerate() {
        assert_eq!(kind.name(), name);
        assert_eq!(
            (format!("{kind}"), format!("{kind:?}")),
            (name.into(), name.into())
        );
        assert_eq!(kind.code(), n as u32, "{name}");
    }
}

/// A caller's own `io::Error` made the library's, as `?` makes it: the kinds
/// that say the machine had no room or stopped a call are the system's with
/// no code under them, a kind the library makes no error of is the library's
/// own, and the error comes back out as it went in.
#[test]
fn an_error_with_no_code_is_answered_by_the_kind_it_was_made_with() {
    use std::io::ErrorKind as K;
    for (made, kind) in [
        (K::StorageFull, ErrorKind::Io),
        (K::OutOfMemory, ErrorKind::Io),
        (K::WriteZero, ErrorKind::Io),
        (K::Interrupted, ErrorKind::Io),
        (K::DirectoryNotEmpty, ErrorKind::Io),
        (K::Other, ErrorKind::Internal),
        (K::BrokenPipe, ErrorKind::Internal),
    ] {
        let e = supdb::Error::from(std::io::Error::new(made, "the words"));
        assert_eq!((e.kind(), e.raw_os_error()), (kind, None), "{made:?}");
        assert_eq!(
            format!("{e:?}"),
            format!("Error {{ kind: {kind:?}, words: \"the words\" }}")
        );
        let back = e.into_io();
        assert_eq!((back.kind(), back.to_string()), (made, "the words".into()));
    }
}
