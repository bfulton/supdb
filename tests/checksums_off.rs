//! Block checksums are each writer's, and each file says whether it has them.
//!
//! `SegmentOptions::checksums` used to go through a process-wide switch that
//! every segment writer set as it opened, so one store written with
//! checksums off made any other store's seal or merge in flight write zero
//! checksums, and then refuse its own blocks, or, under the other
//! interleaving, store them unchecked. The tests here hold that each writer
//! keeps its own setting, side by side in one process, and that a file
//! written without checksums is read as such by any reader, whatever options
//! that reader was opened with (`Blob::block_checksums`). They run in a
//! binary of their own: they are about what one process's writers do to
//! each other, and the stores beside them in another binary would be part
//! of the experiment.

use std::path::{Path, PathBuf};
use supdb::bytes::{MmapBytes, VecBytes};
use supdb::{Blob, Db, Options, SegmentOptions, SegmentWriter};

mod common;
use common::{kv, vf};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn read_vec(db: &Db, key: &[u8]) -> std::io::Result<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    db.read_all(key, vf(&mut |v| out.push(v.to_vec())))?;
    Ok(out)
}

fn unchecked() -> Options {
    common::files(Options {
        segment: SegmentOptions {
            checksums: false,
            ..Default::default()
        },
        ..common::options()
    })
}

/// A value long enough that a key's run of eight never fits its index
/// record: the run lives in a block, and a read has a checksum to agree or
/// disagree with.
fn value(k: u32, v: u32) -> Vec<u8> {
    format!("value-{k:08}-{v}-{}", "p".repeat(64)).into_bytes()
}

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:08}").into_bytes()
}

/// The segment files of the store in `d`.
fn segments(d: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "sup"))
        .collect();
    out.sort();
    out
}

/// The byte at which `key`'s run starts in its block, in a segment's bytes:
/// inside the key's own extent, so a read of the key verifies the chunk that
/// holds it (`tests/blob.rs`, `a_corrupted_block_byte_fails_the_read_rather_than_under_returning`).
fn a_byte_of_the_run(bytes: &[u8], key: &[u8]) -> Option<usize> {
    let blob = Blob::open(VecBytes(bytes.to_vec())).ok()?;
    let exts = blob.lookup(key)?;
    let e = exts[0];
    let ranges = blob.ranges_for(key).ok()?;
    let r = *ranges.first()?;
    Some((r.0 + e.off as u64 % 4096 + 1) as usize)
}

/// A store written with checksums off reads back in a process that did not
/// write it, opened with checksums off or with the default: the file says
/// its blocks carry none, so no reader verifies the zeroes stored on purpose.
/// A run under `inline_bytes` lives in the index record and reads no block
/// at all, which is why short values once hid the refusal this holds
/// against; the runs here all spill.
#[test]
fn a_store_written_without_checksums_reads_back_under_any_setting() {
    let quiet = dir("ck-off");
    let mut db = Db::create(&quiet, unchecked()).unwrap();
    for k in 0u32..4_000 {
        for v in 0u32..8 {
            db.append(&key(k), &value(k, v));
        }
        if k % 500 == 0 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    drop(db);
    // The premise: the store's values are in blocks of files that say they
    // carry no checksums.
    let segs = segments(&quiet);
    assert!(!segs.is_empty(), "the store sealed nothing");
    let mut in_blocks = 0;
    for s in &segs {
        let b = Blob::open(unsafe { MmapBytes::open(s) }.unwrap()).unwrap();
        assert!(
            !b.block_checksums(),
            "{} says it carries checksums",
            s.display()
        );
        if b.lookup(&key(1)).is_some() && !b.ranges_for(&key(1)).unwrap().is_empty() {
            in_blocks += 1;
        }
    }
    assert!(in_blocks > 0, "key 1's run is in no block");

    for opts in [unchecked(), common::files(common::options())] {
        let db = Db::open(&quiet, opts).unwrap();
        for k in 0u32..4_000 {
            assert_eq!(read_vec(&db, &key(k)).unwrap().len(), 8, "values for {k}");
        }
        let mut seen = 0usize;
        db.scan(b"", usize::MAX, common::kv(&mut |_k, _v| seen += 1))
            .unwrap();
        assert_eq!(seen, 4_000 * 8, "every value scans");
        drop(db);
    }
    let _ = std::fs::remove_dir_all(&quiet);
}

/// Two writers open at once, one with checksums and one without, each
/// finished after the other opened: the order in which the process-wide
/// switch left the first writer's blocks with zero checksums and a reader
/// that skipped their checks. Each file is its writer's: the checksummed one
/// says so, verifies, and refuses a flipped byte; the other says it carries
/// none and reads.
#[test]
fn a_writer_without_checksums_leaves_another_writers_blocks_checksummed() {
    let d = dir("ck-writers");
    let (on_path, off_path) = (d.join("on.sup"), d.join("off.sup"));
    let mut on = SegmentWriter::create(&on_path, &SegmentOptions::default()).unwrap();
    let mut off = SegmentWriter::create(
        &off_path,
        &SegmentOptions {
            checksums: false,
            ..Default::default()
        },
    )
    .unwrap();
    for w in [&mut on, &mut off] {
        for k in 0u32..400 {
            w.begin(&key(k)).unwrap();
            for v in 0u32..8 {
                w.value(&value(k, v));
            }
            w.end().unwrap();
        }
    }
    on.finish(1).unwrap();
    off.finish(1).unwrap();

    let clean = std::fs::read(&on_path).unwrap();
    let b = Blob::open(VecBytes(clean.clone())).unwrap();
    assert!(
        b.block_checksums(),
        "the checksummed writer's file says it has none"
    );
    let mut n = 0usize;
    b.scan(b"", usize::MAX, kv(&mut |_, _| n += 1)).unwrap();
    assert_eq!(n, 400 * 8);
    drop(b);
    let at = a_byte_of_the_run(&clean, &key(200)).expect("key 200's run is in a block");
    let mut bytes = clean;
    bytes[at] ^= 0xff;
    let b = Blob::open(VecBytes(bytes)).expect("damage in a block does not stop the open");
    let e = b
        .read_all(&key(200), vf(&mut |_| {}))
        .expect_err("a flipped byte in a checksummed block must fail the read");
    assert!(e.to_string().contains("checksum"), "unhelpful error: {e}");

    let b = Blob::open(unsafe { MmapBytes::open(&off_path) }.unwrap()).unwrap();
    assert!(
        !b.block_checksums(),
        "the unchecked writer's file says it has checksums"
    );
    let mut n = 0usize;
    b.scan(b"", usize::MAX, kv(&mut |_, _| n += 1)).unwrap();
    assert_eq!(n, 400 * 8);
    let _ = std::fs::remove_dir_all(&d);
}

/// A flag the reader does not know, under a forged superblock checksum, is
/// a newer writer's and refused, never read past; and a file whose flag says
/// "no checksums" and whose superblock checksum was not forged to match is
/// no valid file at all.
#[test]
fn a_superblock_flag_this_reader_does_not_know_is_refused() {
    let d = dir("ck-flags");
    let p = d.join("s.sup");
    let mut w = SegmentWriter::create(&p, &SegmentOptions::default()).unwrap();
    for k in 0u32..50 {
        w.begin(&key(k)).unwrap();
        w.value(&value(k, 0));
        w.end().unwrap();
    }
    w.finish(1).unwrap();
    let clean = std::fs::read(&p).unwrap();
    // Field 9 of both slots.
    let set = |b: &mut [u8], flags: u64, forge: bool| {
        for slot in [0usize, 512] {
            b[slot + 72..slot + 80].copy_from_slice(&flags.to_le_bytes());
            if forge {
                let mut h: u64 = 0xcbf2_9ce4_8422_2325;
                for &x in &b[slot..slot + 136] {
                    h ^= x as u64;
                    h = h.wrapping_mul(0x1000_0000_01b3);
                }
                b[slot + 136..slot + 144].copy_from_slice(&h.to_le_bytes());
            }
        }
    };
    assert_eq!(
        u64::from_le_bytes(clean[72..80].try_into().unwrap()),
        0,
        "a checksummed file carries no flag"
    );
    for flags in [2u64, 1 << 63, 3] {
        let mut b = clean.clone();
        set(&mut b, flags, true);
        let e = Blob::open(VecBytes(b))
            .err()
            .expect("an unknown flag must be refused");
        assert_eq!(e.kind(), std::io::ErrorKind::Unsupported, "{e}");
        assert!(e.to_string().contains("flags"), "unhelpful error: {e}");
    }
    let mut b = clean.clone();
    set(&mut b, 1, false);
    assert!(
        Blob::open(VecBytes(b)).is_err(),
        "a flag not under the FNV was taken"
    );
    // The known flag, forged in: the file reads its blocks unverified.
    let mut b = clean;
    set(&mut b, 1, true);
    let blob = Blob::open(VecBytes(b)).unwrap();
    assert!(!blob.block_checksums());
    let _ = std::fs::remove_dir_all(&d);
}

/// Two stores in one process, one with block checksums off, sealing and
/// merging side by side. Every segment of the checksummed store says it has
/// checksums and verifies whole, and a byte flipped in one of its blocks
/// still fails the store's read of that key; every segment of the other
/// says it has none.
#[test]
fn two_stores_one_without_checksums_seal_and_merge_side_by_side() {
    let (loud, quiet) = (dir("ck-side-on"), dir("ck-side-off"));
    const ROUNDS: u32 = 40;
    const KEYS: u32 = 200;
    // Each store's writer says it is at work, so each counts the rounds the
    // other was at work beside it, and those its own merge was in flight.
    let busy = std::sync::Arc::new([
        std::sync::atomic::AtomicBool::new(false),
        std::sync::atomic::AtomicBool::new(false),
    ]);
    let start = std::sync::Arc::new(std::sync::Barrier::new(2));
    let run = |d: PathBuf, opts: Options, me: usize| {
        let (busy, start) = (busy.clone(), start.clone());
        std::thread::spawn(move || {
            use std::sync::atomic::Ordering::SeqCst;
            let mut db = Db::create(&d, opts).unwrap();
            busy[me].store(true, SeqCst);
            start.wait();
            let (mut beside, mut merging_beside) = (0u32, 0u32);
            for r in 0..ROUNDS {
                // Each round's keys across the whole space, so its piece
                // overlaps the partitions and merges: keys above the store's
                // greatest would be promoted by rename and merge nothing.
                for i in 0..KEYS {
                    let k = r + i * ROUNDS;
                    for v in 0u32..8 {
                        db.append(&key(k), &value(k, v));
                    }
                }
                db.commit().unwrap();
                // A seal a round; the level-0 pieces they leave merge.
                let merges = db.seal_waits().merges;
                db.seal().unwrap();
                db.flush().unwrap();
                // The merges this round finished, each of whose writers ran
                // while the other store was at work.
                if busy[1 - me].load(SeqCst) {
                    beside += 1;
                    merging_beside += (db.seal_waits().merges - merges) as u32;
                }
            }
            busy[me].store(false, SeqCst);
            db.settle().unwrap();
            let levels = db.levels();
            db.close().unwrap();
            (levels, beside, merging_beside)
        })
    };
    let a = run(loud.clone(), common::files(common::options()), 0);
    let b = run(quiet.clone(), unchecked(), 1);
    let ((la, a_beside, a_merging), (lb, b_beside, b_merging)) =
        (a.join().unwrap(), b.join().unwrap());
    // The premise: each store has partitions, the two were at work
    // together, and merges of one finished while the other was sealing.
    assert!(la.0 > 0, "the checksummed store has no partition: {la:?}");
    assert!(lb.0 > 0, "the unchecked store has no partition: {lb:?}");
    assert!(
        a_beside > 0 && b_beside > 0,
        "the stores never ran together: {a_beside} and {b_beside} rounds beside the other"
    );
    assert!(
        a_merging + b_merging > 0,
        "no merge ran beside the other store's seals"
    );
    eprintln!("rounds beside: {a_beside}, {b_beside}; merging beside: {a_merging}, {b_merging}");

    let mut damaged = None;
    for s in segments(&loud) {
        let bytes = std::fs::read(&s).unwrap();
        let b = Blob::open(VecBytes(bytes.clone())).unwrap();
        assert!(
            b.block_checksums(),
            "{} says it has no checksums",
            s.display()
        );
        b.scan(b"", usize::MAX, kv(&mut |_, _| {}))
            .unwrap_or_else(|e| panic!("{} does not verify: {e}", s.display()));
        if damaged.is_none() {
            let k = (0..ROUNDS * KEYS)
                .find(|&k| b.lookup(&key(k)).is_some())
                .unwrap();
            if let Some(at) = a_byte_of_the_run(&bytes, &key(k)) {
                damaged = Some((s.clone(), at, k));
            }
        }
    }
    for s in segments(&quiet) {
        let b = Blob::open(unsafe { MmapBytes::open(&s) }.unwrap()).unwrap();
        assert!(
            !b.block_checksums(),
            "{} says it has checksums",
            s.display()
        );
    }

    let db = Db::open(&loud, common::files(common::options())).unwrap();
    for k in 0..ROUNDS * KEYS {
        assert_eq!(read_vec(&db, &key(k)).unwrap().len(), 8, "values for {k}");
    }
    drop(db);
    let (s, at, k) = damaged.expect("no segment of the checksummed store holds a run in a block");
    let mut bytes = std::fs::read(&s).unwrap();
    bytes[at] ^= 0xff;
    std::fs::write(&s, &bytes).unwrap();
    let db = Db::open(&loud, common::files(common::options())).unwrap();
    let e = read_vec(&db, &key(k)).expect_err("a flipped block byte must fail the read");
    assert!(e.to_string().contains("checksum"), "unhelpful error: {e}");
    drop(db);
    let _ = std::fs::remove_dir_all(&loud);
    let _ = std::fs::remove_dir_all(&quiet);
}
