//! The runs of ordered ingest held to the log across a crash.
//!
//! A run keeps its records in a file of its own and the WAL never sees
//! them, so the store's history lies in several files: the log's, and one
//! for each run not yet a named segment. What a process's death leaves is
//! all of them whole, since every commit is written where it goes. What a
//! machine's crash may leave, under a policy that does not sync every
//! commit, is any of them cut back to what a sync had covered, and which
//! ones is the kernel's choice and not the order they were written in. The
//! store that reopens holds a prefix of what was committed all the same:
//! `SyncPolicy`'s words are that an unsynced tail is lost whole and never
//! served in part.
//!
//! No test can pull the plug, so each one builds the state a lost page
//! leaves: the writer is stopped as a crash stops it (`Db::crash`) with its
//! seals held, so that every run is still under its temp name as the
//! writer left it, and then a file is cut or taken away by hand before the
//! store is opened again.

use std::path::{Path, PathBuf};

use supdb::{Db, KeyCheck, Options, SyncPolicy};

mod common;
use common::{scratch, vf, wait_for, wait_for_with};

const BATCH: u64 = 1_000;
const VALUE: [u8; 100] = [0x5a; 100];

fn key(i: u64) -> Vec<u8> {
    format!("{i:016}").into_bytes()
}

/// A store that syncs nothing at a commit and closes a run every megabyte
/// or so, eight batches of these.
fn buffered() -> Options {
    Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        seal_bytes: 1 << 20,
        ..common::options()
    }
}

/// The options of a store whose files a test cuts after its crash: the
/// compact form off, so that under the stride switch (`SUPDB_TEST_STRIDE`)
/// no form file is built over the segments the test cuts. `Db::crash`
/// returns once no thread of the store touches its files, so none reads
/// a file while it is cut.
fn torn(o: Options) -> Options {
    Options {
        zpages: supdb::ZPages::Off,
        ..o
    }
}

/// The options of a store that is read and then stopped as a crash stops
/// it: its segment work inline, on the writer's thread.
fn inline(o: Options) -> Options {
    Options {
        publish_in_background: false,
        ..o
    }
}

fn values(db: &Db, k: &[u8]) -> Vec<Vec<u8>> {
    let mut got = Vec::new();
    db.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
    got
}

/// Batch `b` appended in key order and committed: keys `b * BATCH` on.
fn ordered_batch(db: &mut Db, b: u64) {
    for j in 0..BATCH {
        db.append(&key(b * BATCH + j), &VALUE);
    }
    db.commit().unwrap();
}

/// Whether batch `b` is in the store: every key with its value, or none.
fn holds(db: &Db, b: u64) -> bool {
    let n = (0..BATCH)
        .filter(|&j| {
            let v = values(db, &key(b * BATCH + j));
            assert!(
                v.is_empty() || v == vec![VALUE.to_vec()],
                "batch {b}, key {j}: not the value written"
            );
            !v.is_empty()
        })
        .count() as u64;
    assert!(n == 0 || n == BATCH, "batch {b} is there in part, {n} keys");
    n == BATCH
}

fn run_file(d: &Path, id: u64) -> PathBuf {
    d.join(format!("direct-{id:08}.tmp"))
}

/// The files under a run's temp name, empty or not.
fn run_files(d: &Path) -> Vec<String> {
    names(d, "direct-")
}

/// The runs under their temp names: the files that hold something. An
/// empty one is the next run's, made ahead of it (`Options::run_spare`),
/// and no run.
fn begun_runs(d: &Path) -> Vec<String> {
    run_files(d)
        .into_iter()
        .filter(|n| std::fs::metadata(d.join(n)).is_ok_and(|m| m.len() > 0))
        .collect()
}

/// Whether the run of id `id` has begun: its file holds something. The
/// file alone says nothing, since the next run's is made ahead of it,
/// empty (`Options::run_spare`).
fn run_began(d: &Path, id: u64) -> bool {
    std::fs::metadata(run_file(d, id)).is_ok_and(|m| m.len() > 0)
}

fn names(d: &Path, prefix: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(prefix))
        .collect();
    v.sort();
    v
}

/// Ordered batches committed with every seal held until a second run has
/// `more` batches on its file behind the first run's close; the count of
/// batches committed and the first batch of the second run.
fn two_runs(db: &mut Db, d: &Path, more: u64) -> (u64, u64) {
    db.hold_seal_landing(true);
    let mut b = 0;
    while !run_began(d, 1) {
        assert!(b < 64, "no second run after {b} batches");
        ordered_batch(db, b);
        b += 1;
    }
    let second = b - 1;
    for _ in 0..more {
        ordered_batch(db, b);
        b += 1;
    }
    assert!(run_began(d, 0), "the first run's seal was held");
    (b, second)
}

/// The window the suite's recovery workload could not reach: a run closed
/// with nothing synced, the writer went on into the next, and the machine
/// went down holding the second run's pages and not the first run's last.
/// The open took every run it found, each to its own last commit marker,
/// and served the second run's batches without the ones before them.
#[test]
fn a_run_cut_short_ends_the_history_before_the_run_after_it() {
    let d = scratch("short");
    let mut db = Db::create(&d, torn(buffered())).unwrap();
    let (n, second) = two_runs(&mut db, &d, 3);
    db.crash();
    // The first run's end, lost: a quarter of a megabyte, two batches.
    let first = run_file(&d, 0);
    let len = std::fs::metadata(&first).unwrap().len();
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(&first)
        .unwrap();
    f.set_len(len - (256 << 10)).unwrap();
    drop(f);

    let check = |db: &Db| -> u64 {
        let kept = (0..n).take_while(|&b| holds(db, b)).count() as u64;
        assert!(
            kept > 0 && kept < second,
            "the cut took batches of the first run: {kept} kept of {second}"
        );
        for b in kept..n + 1 {
            assert!(
                !holds(db, b),
                "batch {b} is there and batch {kept}, committed before it, is not"
            );
        }
        kept
    };
    let db = Db::open(&d, inline(buffered())).unwrap();
    let kept = check(&db);
    assert!(
        begun_runs(&d).is_empty(),
        "a run the history never reached is still there: {:?}",
        begun_runs(&d)
    );
    // The store goes on from where its history ends, and what it writes
    // next stands there: the lost batches again, a crash, and all of it.
    let mut db = db;
    for b in kept..n {
        ordered_batch(&mut db, b);
    }
    db.crash();
    let db = Db::open(&d, buffered()).unwrap();
    for b in 0..n {
        assert!(holds(&db, b), "batch {b}, written again, is not there");
    }
    db.close().unwrap();
    let db = Db::open(&d, buffered()).unwrap();
    for b in 0..n {
        assert!(holds(&db, b), "batch {b} is gone after a close");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A run whose commit no sync covered, under a `seal_bytes` that closes it
/// at once, a commit of nothing, and a commit of the log's: a power cut that
/// takes the run and keeps the log leaves a history that ends before the
/// run, whatever the commit of nothing made of the log.
#[test]
fn a_commit_of_nothing_behind_a_loose_run_leaves_a_log_that_ends_there() {
    let d = scratch("empty-commit");
    let opts = Options {
        seal_bytes: 0,
        ..buffered()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    db.append(b"m", b"run");
    db.commit().unwrap();
    assert_eq!(db.runs_unsynced(), (None, 1), "premise: closed, loose");
    db.commit().unwrap();
    db.append(b"a", b"log");
    db.commit().unwrap();
    db.crash();
    std::fs::remove_file(run_file(&d, 0)).unwrap();
    let db = Db::open(&d, opts).unwrap();
    for k in [b"m", b"a"] {
        assert!(
            values(&db, k).is_empty(),
            "{k:?}: past the run that is gone"
        );
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A run that closed unsynced, frames in the log after it, and a crash
/// that kept the frames and not the run's file at all: young enough that
/// its name had not reached the directory. The frames stand past the run's
/// sequence numbers, in a file whose header says a run was left unsynced
/// before it, so the log ends there and the update the frames carry is not
/// served over a store without the keys it updated.
#[test]
fn frames_behind_a_run_that_is_gone_are_not_served() {
    let d = scratch("gone");
    let mut db = Db::create(&d, buffered()).unwrap();
    db.hold_seal_landing(true);
    for b in 0..3 {
        ordered_batch(&mut db, b);
    }
    // A key below the run's greatest: the run closes and the write goes to
    // the log, with two more behind it.
    for i in 0..3u64 {
        db.put(&key(i), b"after the run");
        db.commit().unwrap();
    }
    assert_eq!(
        db.runs_unsynced(),
        (None, 1),
        "the run closed with commits no sync had covered"
    );
    db.crash();
    std::fs::remove_file(run_file(&d, 0)).unwrap();

    let db = Db::open(&d, buffered()).unwrap();
    for i in 0..3 * BATCH {
        assert!(
            values(&db, &key(i)).is_empty(),
            "key {i} is served and the run that held it is gone"
        );
    }
    // And the store takes writes where its history ends.
    let mut db = db;
    ordered_batch(&mut db, 0);
    db.close().unwrap();
    let db = Db::open(&d, buffered()).unwrap();
    assert!(holds(&db, 0));
    assert_eq!(values(&db, &key(BATCH)), Vec::<Vec<u8>>::new());
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The other order: frames in the log, unsynced, then a run, and a crash
/// that kept the run's file and not the log's tail. The run stands past
/// the frames' sequence numbers, the log does not reach its start, and it
/// is not taken.
#[test]
fn a_run_behind_frames_that_are_gone_is_not_served() {
    let d = scratch("tail");
    let mut db = Db::create(&d, buffered()).unwrap();
    db.hold_seal_landing(true);
    // Frames: three keys, greatest first, so none of them opens a run.
    for i in [900u64, 800, 700] {
        db.put(&key(10 * BATCH + i), b"in the log");
        db.commit().unwrap();
    }
    // The table sealed, so the next key above the store's greatest finds
    // it empty and opens a run.
    db.seal().unwrap();
    for b in 11..14 {
        ordered_batch(&mut db, b);
    }
    assert!(run_began(&d, 1) || run_began(&d, 0), "a run opened");
    let (wal, _, written) = db.wal_durable();
    assert!(written > 8, "the log holds the three frames");
    db.crash();
    // The log's unsynced tail, lost: everything behind its own header, page
    // 0's with it.
    let f = std::fs::OpenOptions::new().write(true).open(&wal).unwrap();
    f.set_len(8).unwrap();
    drop(f);

    let mut db = Db::open(&d, buffered()).unwrap();
    for b in 11..14 {
        assert!(
            !holds(&db, b),
            "batch {b} of the run is served and the frames before it are gone"
        );
    }
    for i in [900u64, 800, 700] {
        assert!(values(&db, &key(10 * BATCH + i)).is_empty());
    }
    assert!(begun_runs(&d).is_empty(), "the run is still there");
    // And the log goes on from a header written whole.
    logged_batch(&mut db, 20);
    drop(db);
    let db = Db::open(&d, buffered()).unwrap();
    assert!(!values(&db, &key(980 * BATCH)).is_empty());
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Nothing lost: frames, a run, frames behind it, a second run, and a
/// writer stopped as a kill stops it, under each policy. Everything is
/// there at the open; at the open after a second crash with nothing
/// written between, when the runs are pieces and their numbers a gap in
/// the log that only the store's own note fills; after more writes and a
/// third; and after a close, when the manifest covers all of it and the
/// notes are gone.
#[test]
fn runs_and_frames_come_back_whole_and_stay_so() {
    for sync in [
        SyncPolicy::EveryN(u32::MAX),
        SyncPolicy::Always,
        SyncPolicy::EveryN(3),
    ] {
        let opts = || Options {
            sync,
            seal_bytes: 1 << 20,
            ..common::options()
        };
        let d = scratch(&format!("whole-{sync:?}").replace(['(', ')'], "-"));
        let mut db = Db::create(&d, opts()).unwrap();
        db.hold_seal_landing(true);
        // Frames, sealed; a run of three batches; an update that closes
        // it, in the log; then keys above the store's greatest again.
        for i in [900u64, 800, 700] {
            db.put(&key(i), b"first frames");
            db.commit().unwrap();
        }
        db.seal().unwrap();
        for b in 1..4 {
            ordered_batch(&mut db, b);
        }
        db.put(&key(900), b"second frames");
        db.commit().unwrap();
        db.put(&key(4 * BATCH + 5), b"second frames");
        db.commit().unwrap();
        db.crash();

        let check = |db: &Db, what: &str| {
            for b in 1..4 {
                assert!(holds(db, b), "{sync:?}, {what}: batch {b} of the run");
            }
            assert_eq!(
                values(db, &key(900)),
                vec![b"second frames".to_vec()],
                "{sync:?}, {what}: the update behind the run"
            );
            assert_eq!(values(db, &key(800)), vec![b"first frames".to_vec()]);
            assert_eq!(values(db, &key(700)), vec![b"first frames".to_vec()]);
            assert_eq!(
                values(db, &key(4 * BATCH + 5)),
                vec![b"second frames".to_vec()],
                "{sync:?}, {what}: the last commit"
            );
        };
        let db = Db::open(&d, inline(opts())).unwrap();
        check(&db, "the first open");
        assert!(begun_runs(&d).is_empty(), "{sync:?}: a run was left");
        assert_eq!(
            names(&d, "cov-").len(),
            1,
            "{sync:?}: the run's numbers are noted while the manifest covers less"
        );
        db.crash();
        let mut db = Db::open(&d, inline(opts())).unwrap();
        check(&db, "the second open");
        db.put(&key(5), b"third frames");
        db.commit().unwrap();
        db.crash();
        let db = Db::open(&d, opts()).unwrap();
        check(&db, "the third open");
        assert_eq!(values(&db, &key(5)), vec![b"third frames".to_vec()]);
        db.close().unwrap();
        let db = Db::open(&d, opts()).unwrap();
        check(&db, "after a close");
        assert_eq!(values(&db, &key(5)), vec![b"third frames".to_vec()]);
        assert!(
            names(&d, "cov-").is_empty(),
            "{sync:?}: a note outlived the manifest that covers its range: {:?}",
            names(&d, "cov-")
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// What a range's note holds decides nothing about the log's deletes: with
/// the key in it another of the store's, the keys written over and deleted
/// before the run read as they were left, or the open is refused.
#[test]
fn a_damaged_note_of_a_runs_range_brings_no_deleted_key_back() {
    let opts = || Options {
        seal_bytes: 1 << 20,
        ..common::options()
    };
    let d = scratch("note-damaged");
    let mut db = Db::create(&d, opts()).unwrap();
    for i in [900u64, 800, 700] {
        db.put(&key(i), b"old");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.hold_seal_landing(true);
    db.put(&key(800), b"new");
    db.delete(&key(900));
    db.commit().unwrap();
    db.seal().unwrap();
    ordered_batch(&mut db, 1);
    db.crash();
    let left = |db: &Db, what: &str| {
        assert_eq!(values(db, &key(700)), [b"old".to_vec()], "{what}");
        assert_eq!(values(db, &key(800)), [b"new".to_vec()], "{what}");
        assert!(values(db, &key(900)).is_empty(), "{what}: deleted");
        assert!(holds(db, 1), "{what}: the run");
    };
    let db = Db::open(&d, inline(opts())).unwrap();
    left(&db, "the first open");
    db.crash();
    let notes = names(&d, "cov-");
    assert_eq!(notes.len(), 1, "premise: the range noted");
    let whole = std::fs::read(d.join(&notes[0])).unwrap();
    let first = key(BATCH).to_vec();
    assert!(whole.ends_with(&first), "premise: by the run's first key");
    let head = whole.len() - first.len();
    let other = [&whole[..head], &key(700)[..]].concat();
    let mut opened = 0;
    let mut cases = vec![
        ("whole".to_string(), whole.clone()),
        ("as v0.1.0 wrote it".to_string(), first),
        ("another key".to_string(), other),
        ("zeroes".to_string(), vec![0; whole.len()]),
    ];
    cases.extend((0..whole.len()).map(|n| (format!("cut to {n}"), whole[..n].to_vec())));
    for at in 0..whole.len() {
        let mut b = whole.clone();
        b[at] ^= 1;
        cases.push((format!("byte {at} changed"), b));
    }
    for (what, bytes) in &cases {
        let c = copy_of(&d, &format!("note-{}", what.replace(' ', "-")));
        std::fs::write(c.join(&notes[0]), bytes).unwrap();
        match Db::open(&c, inline(opts())) {
            Ok(db) => {
                opened += 1;
                left(&db, what);
            }
            Err(e) => {
                let e = e.to_string();
                assert!(
                    e.contains(&notes[0]) && e.contains("damaged"),
                    "{what}: {e}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&c);
    }
    assert_eq!(opened, 3, "whole, as v0.1.0 wrote it, and empty");
    let _ = std::fs::remove_dir_all(&d);
}

/// An open that asks a segment for the first key of a noted run reads and
/// checks the pieces that answer it, and leaves the rest to
/// `Options::key_check`: a damaged record of another piece is refused at the
/// open, at its own read, or not at all, as in a store with no note.
#[test]
fn a_runs_note_has_an_open_check_no_more_than_it_is_told_to() {
    let opts = |key_check| {
        inline(torn(Options {
            key_check,
            ..common::options()
        }))
    };
    let d = scratch("note-checks");
    // The piece's facts beside its index, for an open that checks at the
    // first read to take.
    let mut db = Db::create(&d, opts(KeyCheck::AtFirstRead)).unwrap();
    let value = |i: u64| format!("value-{i:08}").into_bytes();
    for i in 0..8 * BATCH {
        db.append(&key(i), &value(i));
    }
    db.commit().unwrap();
    db.crash();
    drop(Db::open(&d, opts(KeyCheck::AtFirstRead)).unwrap());
    assert_eq!(names(&d, "cov-").len(), 1, "premise: the range noted");
    let segs = names(&d, "seg-");
    assert_eq!(segs.len(), 1, "premise: one piece");
    let path = d.join(&segs[0]);
    let mut bytes = std::fs::read(&path).unwrap();
    let sound = value(4 * BATCH);
    let at = |v: &[u8]| bytes.windows(v.len()).position(|w| w == v);
    let (own, other) = (at(&value(0)).unwrap(), at(&sound).unwrap());
    bytes[other] ^= 1;
    std::fs::write(&path, &bytes).unwrap();

    let refused = |e: supdb::Error| {
        let e = e.to_string();
        assert!(e.contains("key index checksum mismatch"), "{e}");
    };
    refused(Db::open(&d, opts(KeyCheck::AtOpen)).err().unwrap());
    let db = Db::open(&d, opts(KeyCheck::AtFirstRead)).unwrap();
    assert_eq!(values(&db, &key(0)), [value(0)]);
    refused(db.read_all(&key(4 * BATCH), |_| {}).unwrap_err());
    db.crash();
    let db = Db::open(&d, opts(KeyCheck::Never)).unwrap();
    assert_eq!(values(&db, &key(0)), [value(0)]);
    assert_ne!(values(&db, &key(4 * BATCH)), [sound], "read unchecked");
    db.crash();
    // A damaged piece the answer is read from is told as that, and never
    // has the run called missing.
    bytes[other] ^= 1;
    let mut told = 0;
    for at in (own..bytes.len()).step_by(1 << 12) {
        bytes[at] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        match Db::open(&d, opts(KeyCheck::AtFirstRead)) {
            Ok(db) => db.crash(),
            Err(e) => {
                refused(e);
                told += 1;
            }
        }
        bytes[at] ^= 1;
    }
    assert!(
        told > 1,
        "the first piece, which every open reads, and the slot's"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// A run every commit of which was synced, frames behind it, and the run's
/// file gone: not a tail a crash may take, since the policy promised every
/// one of those commits, so the open refuses as it refuses a log with a
/// record missing, and serves nothing from behind the hole.
#[test]
fn a_synced_run_that_is_gone_is_a_record_lost() {
    let d = scratch("damage");
    let mut db = Db::create(&d, common::options()).unwrap();
    db.hold_seal_landing(true);
    for b in 0..2 {
        ordered_batch(&mut db, b);
    }
    db.put(&key(7), b"behind the run");
    db.commit().unwrap();
    assert_eq!(db.runs_unsynced(), (None, 0), "every commit was synced");
    db.crash();
    std::fs::remove_file(run_file(&d, 0)).unwrap();
    let e = match Db::open(&d, common::options()) {
        Ok(_) => panic!("a store with a synced run missing opened"),
        Err(e) => e.to_string(),
    };
    assert!(
        e.contains("sequence gap"),
        "refused for another reason: {e}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// What a sync by policy acknowledges is every commit so far, wherever it
/// was written: a run that closed with commits unsynced is synced by the
/// policy's next sync, though that sync is of the log, and `sync` covers
/// the run in progress, which holds none of its records in the log.
#[test]
fn a_sync_covers_the_runs_as_well_as_the_log() {
    let d = scratch("sync");
    let mut db = Db::create(
        &d,
        Options {
            sync: SyncPolicy::EveryN(4),
            // The run in progress stays where it is at a `sync`.
            adaptive_shape: false,
            ..common::options()
        },
    )
    .unwrap();
    db.hold_seal_landing(true);
    // Two commits into a run, a third that closes it into the log: three
    // of the policy's four, none synced.
    ordered_batch(&mut db, 0);
    ordered_batch(&mut db, 1);
    assert_eq!(db.runs_unsynced(), (Some(true), 0));
    db.put(&key(0), b"closes the run");
    db.commit().unwrap();
    assert_eq!(db.runs_unsynced(), (None, 1));
    let before = db.seal_waits().loose_synced;
    // The fourth: the policy's sync, of the log and of the run before it.
    db.put(&key(1), b"the fourth commit");
    db.commit().unwrap();
    assert_eq!(
        db.runs_unsynced(),
        (None, 0),
        "the policy's sync left a run loose"
    );
    assert_eq!(db.seal_waits().loose_synced, before + 1);
    let (_, synced, written) = db.wal_durable();
    assert_eq!(synced, written, "the policy's sync left frames unsynced");

    // The other order: a frame in the log, unsynced, a run behind it, and
    // the policy's fourth commit falling in the run. The sync is of the
    // run's file, and of the log before it.
    db.put(&key(2), b"a frame before the run");
    db.commit().unwrap();
    let (_, synced, written) = db.wal_durable();
    assert!(synced < written, "the frame is unsynced");
    db.seal().unwrap();
    ordered_batch(&mut db, 2);
    ordered_batch(&mut db, 3);
    assert_eq!(db.runs_unsynced().0, Some(true));
    ordered_batch(&mut db, 4);
    assert_eq!(
        db.runs_unsynced().0,
        Some(false),
        "the policy's sync left the run in progress unsynced"
    );
    let (_, synced, written) = db.wal_durable();
    assert_eq!(
        synced, written,
        "the policy's sync, made in a run, left the frames before the run unsynced"
    );

    // A run in progress with a commit unsynced, and a `sync`.
    ordered_batch(&mut db, 5);
    assert_eq!(db.runs_unsynced().0, Some(true));
    db.sync().unwrap();
    assert_eq!(
        db.runs_unsynced().0,
        Some(false),
        "`sync` returned over a run with commits no sync had covered"
    );
    db.crash();
    let _ = std::fs::remove_dir_all(&d);
}

/// A run's temp name is behind a directory barrier before a commit of the
/// run is acknowledged as synced: a sync of the file promises the file and
/// not the entry that names it, and a run whose name a machine's crash took
/// is every commit of it gone. One barrier a run, at the first sync that
/// covers it, on each path that makes one: a commit under a policy that
/// syncs every commit, the policy's sync falling in the run, the policy's
/// sync falling after the run has closed, and `sync`. No test can lose a
/// name, so this one counts what each acknowledgement left unpromised and
/// the barriers the writer made. Of runs that make their own files
/// (`Options::run_spare` off): one begun in a file made ahead has its name
/// behind a sync before its first commit, which the test after this holds.
#[test]
fn a_runs_name_is_behind_a_barrier_before_its_commits_are_acknowledged() {
    // Every commit synced: the run's first commit carries the barrier, and
    // no commit after it.
    let d = scratch("name-always");
    let mut db = Db::create(
        &d,
        Options {
            sync: SyncPolicy::Always,
            adaptive_shape: false,
            run_spare: false,
            ..common::options()
        },
    )
    .unwrap();
    db.hold_seal_landing(true);
    assert_eq!(db.seal_waits().run_names, 0);
    ordered_batch(&mut db, 0);
    assert_eq!(
        db.run_names_unsynced(),
        (Some(false), 0),
        "a synced commit was acknowledged into a run whose name nothing promises"
    );
    assert_eq!(db.seal_waits().run_names, 1);
    ordered_batch(&mut db, 1);
    ordered_batch(&mut db, 2);
    assert_eq!(
        db.seal_waits().run_names,
        1,
        "one barrier a run, not one a commit"
    );
    // The run closes into the log, synced and named: nothing is owed.
    db.put(&key(0), b"closes the run");
    db.commit().unwrap();
    assert_eq!(db.runs_unsynced(), (None, 0));
    assert_eq!(db.run_names_unsynced(), (None, 0));
    assert_eq!(db.seal_waits().run_names, 1);
    // The next run is a new name.
    db.seal().unwrap();
    ordered_batch(&mut db, 3);
    assert_eq!(db.run_names_unsynced(), (Some(false), 0));
    assert_eq!(db.seal_waits().run_names, 2);
    db.crash();
    let _ = std::fs::remove_dir_all(&d);

    // A sync every fourth commit.
    let d = scratch("name-everyn");
    let mut db = Db::create(
        &d,
        Options {
            sync: SyncPolicy::EveryN(4),
            adaptive_shape: false,
            run_spare: false,
            ..common::options()
        },
    )
    .unwrap();
    db.hold_seal_landing(true);
    // The policy's sync falling in the run.
    ordered_batch(&mut db, 0);
    ordered_batch(&mut db, 1);
    ordered_batch(&mut db, 2);
    assert_eq!(
        db.run_names_unsynced(),
        (Some(true), 0),
        "nothing is acknowledged as synced yet, and nothing is owed"
    );
    assert_eq!(db.seal_waits().run_names, 0);
    ordered_batch(&mut db, 3);
    assert_eq!(db.runs_unsynced(), (Some(false), 0));
    assert_eq!(
        db.run_names_unsynced(),
        (Some(false), 0),
        "the policy's sync covered the run's file and not its name"
    );
    assert_eq!(db.seal_waits().run_names, 1);
    // That run closes named, with two commits the policy has not synced:
    // loose for its file, and its name is owed nothing more.
    ordered_batch(&mut db, 4);
    ordered_batch(&mut db, 5);
    db.put(&key(0), b"closes the run");
    db.commit().unwrap();
    assert_eq!(db.runs_unsynced(), (None, 1));
    assert_eq!(db.run_names_unsynced(), (None, 0));
    db.put(&key(1), b"the policy's fourth");
    db.commit().unwrap();
    assert_eq!(db.runs_unsynced(), (None, 0));
    assert_eq!(db.seal_waits().run_names, 1, "a name promised twice");

    // The policy's sync falling after a run closed that no sync had
    // reached, the live log file holding frames: the frames after the run
    // go to a new file (`WAL_LOOSE_RUN`), whose name is owed a barrier of
    // its own, and that one barrier is the run's name's too.
    db.seal().unwrap();
    ordered_batch(&mut db, 6);
    ordered_batch(&mut db, 7);
    let rotations = db.seal_waits().wal_rotations;
    db.put(&key(2), b"closes the run");
    db.commit().unwrap();
    assert_eq!(db.seal_waits().wal_rotations, rotations + 1);
    assert_eq!(db.runs_unsynced(), (None, 1));
    assert_eq!(db.run_names_unsynced(), (None, 1), "the run closed unnamed");
    db.put(&key(3), b"the policy's fourth");
    db.commit().unwrap();
    assert_eq!(db.runs_unsynced(), (None, 0));
    assert_eq!(db.run_names_unsynced(), (None, 0));
    assert_eq!(
        db.seal_waits().run_names,
        1,
        "the rotation's barrier is of the directory, and the run's name was in it"
    );
    db.crash();
    let _ = std::fs::remove_dir_all(&d);

    // The same close where the live log file holds no frame: the file's
    // header is marked in place, no file is begun, and the run's name is
    // the policy's sync's to promise.
    let d = scratch("name-inplace");
    let mut db = Db::create(
        &d,
        Options {
            sync: SyncPolicy::EveryN(4),
            adaptive_shape: false,
            run_spare: false,
            ..common::options()
        },
    )
    .unwrap();
    db.hold_seal_landing(true);
    ordered_batch(&mut db, 0);
    ordered_batch(&mut db, 1);
    let rotations = db.seal_waits().wal_rotations;
    db.put(&key(0), b"closes the run");
    db.commit().unwrap();
    assert_eq!(db.seal_waits().wal_rotations, rotations);
    assert_eq!(db.run_names_unsynced(), (None, 1));
    assert_eq!(db.seal_waits().run_names, 0);
    db.put(&key(1), b"the policy's fourth");
    db.commit().unwrap();
    assert_eq!(db.runs_unsynced(), (None, 0));
    assert_eq!(
        db.seal_waits().run_names,
        1,
        "the policy's sync covered a closed run's file and not its name"
    );
    db.crash();
    let _ = std::fs::remove_dir_all(&d);

    // `sync` over a run the policy has synced nothing of.
    let d = scratch("name-sync");
    let mut db = Db::create(
        &d,
        Options {
            adaptive_shape: false,
            run_spare: false,
            ..buffered()
        },
    )
    .unwrap();
    db.hold_seal_landing(true);
    ordered_batch(&mut db, 0);
    assert_eq!(db.run_names_unsynced(), (Some(true), 0));
    db.sync().unwrap();
    assert_eq!(db.runs_unsynced(), (Some(false), 0));
    assert_eq!(
        db.run_names_unsynced(),
        (Some(false), 0),
        "`sync` returned over a run whose name nothing promises"
    );
    assert_eq!(db.seal_waits().run_names, 1);
    db.sync().unwrap();
    assert_eq!(db.seal_waits().run_names, 1);
    db.crash();
    let _ = std::fs::remove_dir_all(&d);

    // A store whose commits never sync owes the name to its flush, which is
    // answered on the run's own sync and that barrier, before the landing.
    let d = scratch("name-never");
    let mut db = Db::create(
        &d,
        Options {
            run_spare: false,
            ..buffered()
        },
    )
    .unwrap();
    for b in 0..4 {
        ordered_batch(&mut db, b);
    }
    db.flush().unwrap();
    let w = db.seal_waits();
    assert_eq!((w.run_names, w.drains_early), (1, 1));
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

fn guard_of(p: &Path) -> PathBuf {
    let mut g = p.as_os_str().to_os_string();
    g.push(".guard");
    PathBuf::from(g)
}

fn inode(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).unwrap().ino()
}

/// The files of `from` copied to `to`, but `leave`, as a power cut that
/// took `leave`'s directory entry leaves them.
fn copy_without(from: &Path, to: &Path, leave: &Path) {
    common::copy_dir_with(from, to, |p| p != leave);
}

/// A barrier that fails is never retried: Linux may drop what a failed
/// sync was to write and answer a later one `Ok`, so the run's temp name
/// is given a second entry, a guard, and the directory synced again, which
/// makes the barrier, and the commit is acknowledged. The run's own entry
/// is no more trusted for that, so the guard stands until the run's file
/// goes: a power cut that took the entry and kept the guard opens with the
/// name given back and every commit there; one that kept both opens with
/// the run recovered, its temp name gone and its guard first.
#[test]
fn a_barrier_that_fails_is_made_by_a_guard() {
    let d = scratch("name-guard");
    let crash = scratch("name-guard-crash");
    let opts = inline(Options {
        sync: SyncPolicy::Always,
        adaptive_shape: false,
        run_spare: false,
        ..common::options()
    });
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.fail_next_dir_barrier();
    ordered_batch(&mut db, 0);
    let tmp = run_file(&d, 0);
    assert_eq!(db.dir_guards(), 1, "the run's temp name was guarded");
    assert!(Db::is_guarded(&tmp));
    assert_eq!(
        inode(&tmp),
        inode(&guard_of(&tmp)),
        "a second entry for the run"
    );
    assert_eq!(db.run_names_unsynced(), (Some(false), 0));
    ordered_batch(&mut db, 1);
    db.crash();

    // The run's own entry lost, its guard kept.
    copy_without(&d, &crash, &tmp);
    let db = Db::open(&crash, common::options()).unwrap();
    assert!(
        !guard_of(&run_file(&crash, 0)).exists(),
        "the guard gave its name back"
    );
    for b in 0..2 {
        assert!(holds(&db, b), "batch {b} after the run's name was lost");
    }
    drop(db);

    // Both kept: the open recovers the run into a piece, and its temp name
    // goes with its guard before it.
    let db = Db::open(&d, opts).unwrap();
    for b in 0..2 {
        assert!(holds(&db, b), "batch {b} with both entries");
    }
    assert!(!tmp.exists(), "the run's temp name went with its recovery");
    assert!(!guard_of(&tmp).exists(), "and its guard before it");
    assert!(!Db::is_guarded(&tmp));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// Where the guard cannot be made either -- its link refused, or the
/// directory's fsync after the links -- the failure is kept (`Db::lost`):
/// the commit is not acknowledged, every commit, `sync` and `flush` after
/// answers it, the reads go on, and the open after a crash finds each
/// batch whole or not at all.
#[test]
fn a_barrier_whose_guard_fails_is_kept() {
    for link in [true, false] {
        let d = scratch(&format!("name-guard-fails-{link}"));
        let mut db = Db::create(
            &d,
            inline(Options {
                sync: SyncPolicy::Always,
                adaptive_shape: false,
                run_spare: false,
                ..common::options()
            }),
        )
        .unwrap();
        logged_batch(&mut db, 0);
        // A run opens over an empty live table.
        db.flush().unwrap();
        db.fail_next_dir_barrier();
        db.fail_next_dir_guard(link);
        for j in 0..BATCH {
            db.append(&key(2_000 * BATCH + j), &VALUE);
        }
        let e = db
            .commit()
            .expect_err("the barrier and its guard failed and the commit was acknowledged");
        assert!(e.to_string().contains("guarded"), "link {link}: {e}");
        assert_eq!(db.seal_waits().run_names, 0, "no barrier made");
        for j in 0..BATCH {
            db.append(&key(2_001 * BATCH + j), &VALUE);
        }
        assert!(db.commit().is_err(), "link {link}: the kept failure");
        assert!(db.sync().is_err(), "link {link}: a sync answers it");
        assert!(db.flush().is_err(), "link {link}: a flush answers it");
        assert_eq!(
            values(&db, &key(1_000 * BATCH)),
            vec![VALUE.to_vec()],
            "link {link}: the reads go on"
        );
        assert!(
            d.join("dir-lost").exists(),
            "link {link}: the mark for the next open"
        );
        db.crash();
        let db = Db::open(&d, common::options()).unwrap();
        // The open in the same boot makes every log file's own entry anew,
        // which the sync after it covers, so that none is left a guard, and
        // takes the mark away
        // (`a_directory_sync_whose_failure_was_kept_is_made_by_the_next_open`
        // reads the calls).
        assert!(!d.join("dir-lost").exists(), "link {link}: the mark taken");
        let logs = names(&d, "wal-");
        assert!(!logs.is_empty());
        for w in &logs {
            assert!(
                !w.ends_with(".guard") && !Db::is_guarded(&d.join(w)),
                "link {link}: {w} guarded behind the open"
            );
        }
        assert_eq!(values(&db, &key(1_000 * BATCH)), vec![VALUE.to_vec()]);
        for b in 2_000..2_002 {
            let _ = holds(&db, b);
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The manifest's two slots as they stand on disk, byte for byte.
fn slots_named(d: &Path) -> Vec<Vec<u8>> {
    names(d, "manifest")
        .iter()
        .map(|n| std::fs::read(d.join(n)).unwrap())
        .collect()
}

/// The slot of the next run's file (`Db::run_spare_state`): nothing, its
/// id reserved, the file made ahead, the file tried and not made.
const SPARE_OFF: u8 = 0;
const SPARE_WANTED: u8 = 1;
const SPARE_READY: u8 = 2;
const SPARE_FAILED: u8 = 3;
const SPARE_MADE: u8 = 4;

/// Waits for the segment work's thread to have left the next run's file
/// in `state`.
fn wait_for_spare(db: &Db, state: u8) {
    wait_for_with(
        || db.run_spare_state() == state,
        || {
            format!(
                "the next run's file to come to state {state}; it stands at {}",
                db.run_spare_state()
            )
        },
    );
}

/// A failure of the directory's fsync that the segment work meets outside
/// a seal's own step, while a seal is in flight, is kept where it is met:
/// the kernel reports a recorded error once to the segment work's one
/// description, so the seal's own sync after it would answer `Ok` over
/// names the failed one was to cover. Here the sync for a run's file made
/// ahead fails while a run's close is held on its thread: the seals stop,
/// the close never lands, the flush after says so, and the store reopens
/// with every commit it acknowledged. With no seal in flight the same
/// failure is kept the same way (the test below, and
/// `tests/everysync.rs` with the sync itself failed).
#[test]
fn a_directory_sync_failed_beside_a_seal_in_flight_is_kept_and_no_seal_lands() {
    let always = || Options {
        sync: SyncPolicy::Always,
        adaptive_shape: false,
        ..common::options()
    };
    let d = scratch("spare-fails-beside-seal");
    let mut db = Db::create(&d, always()).unwrap();
    ordered_batch(&mut db, 1);
    db.flush().unwrap();
    wait_for_spare(&db, SPARE_READY);
    // The run that takes the file made ahead, so that the next is wanted;
    // and its close held on its thread, so that no landing makes one.
    ordered_batch(&mut db, 4);
    assert_eq!(db.run_spare_state(), SPARE_WANTED);
    db.hold_seal_landing(true);
    db.put(&key(2), b"closes the run");
    db.commit().unwrap();
    assert!(db.in_flight().0, "the premise: the run's close in flight");
    assert_eq!(db.run_spare_state(), SPARE_WANTED);
    db.fail_next_spare_sync();
    db.run_spare_look_again();
    wait_for_spare(&db, SPARE_FAILED);
    wait_for("the directory's failed sync beside a seal kept", || {
        db.seals_wedged()
    });
    let slots = slots_named(&d);
    db.hold_seal_landing(false);
    assert!(
        db.flush().is_err(),
        "the flush after a directory sync failed beside a seal answered Ok"
    );
    assert!(db.settle().is_err(), "a settle answers the kept failure");
    assert_eq!(
        slots_named(&d),
        slots,
        "a slot was written after a directory sync had failed beside a seal"
    );
    drop(db);
    let db = Db::open(&d, always()).unwrap();
    for b in [1, 4] {
        assert!(holds(&db, b), "batch {b} is gone");
    }
    assert_eq!(values(&db, &key(2)), vec![b"closes the run".to_vec()]);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A flush answered with its seal's segments in place leaves their landing
/// to the segment work, and a store dropped before it lands them at its
/// close: not where the seals have stopped meanwhile, from when no manifest
/// is written. The seal held before its syncs, a sync of the directory
/// failed beside it, and the store dropped: its slots are as they were, and
/// the store reopens with every commit it acknowledged.
#[test]
fn a_close_lands_no_answered_flush_behind_a_stop() {
    let always = || Options {
        sync: SyncPolicy::Always,
        adaptive_shape: false,
        ..common::options()
    };
    let d = scratch("stop-behind-flush");
    let mut db = Db::create(&d, always()).unwrap();
    ordered_batch(&mut db, 1);
    db.hold_seal_sync(true);
    db.flush().unwrap();
    assert_eq!(db.seal_waits().drains_early, 1, "premise: answered early");
    // The run that takes the file the seal's names were synced with, so that
    // the next is wanted, by a sync of the directory for it alone.
    wait_for_spare(&db, SPARE_READY);
    ordered_batch(&mut db, 4);
    assert_eq!(db.run_spare_state(), SPARE_WANTED);
    db.fail_next_spare_sync();
    db.run_spare_look_again();
    wait_for_spare(&db, SPARE_FAILED);
    wait_for("the directory's failed sync beside the seal kept", || {
        db.seals_wedged()
    });
    assert!(
        db.in_flight().0,
        "premise: the seal's landing is the close's"
    );
    let slots = slots_named(&d);
    db.hold_seal_sync(false);
    drop(db);
    assert_eq!(slots_named(&d), slots, "a slot written behind the stop");
    let db = Db::open(&d, always()).unwrap();
    for b in [1, 4] {
        assert!(holds(&db, b), "batch {b} is gone");
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A run begun in a file made ahead of it has its name behind a directory
/// sync before its first commit (`Options::run_spare`), so that commit is
/// acknowledged with no barrier of the writer's: the store's first run in
/// the file its creation made, and each run after in the one the segment
/// work made as the run before began, under the id the writer reserved
/// then, at a landing's sync of the directory and never beside the run's
/// commits, or at its first turn in a store opened. A run that finds no
/// file ready makes its own and its own barrier, as every run did: one
/// whose file's sync failed, which leaves no file behind. A store closed
/// keeps none, and without the option none is made.
#[test]
fn a_run_begun_in_a_file_made_ahead_asks_for_no_barrier() {
    let always = || Options {
        sync: SyncPolicy::Always,
        adaptive_shape: false,
        ..common::options()
    };
    // The store's first run, with the segment work on the writer's
    // thread: the file is there as the store is returned, empty, and none
    // is made after it.
    let d = scratch("spare-first");
    let mut db = Db::create(&d, inline(always())).unwrap();
    assert_eq!(db.run_spare_state(), SPARE_READY);
    assert_eq!(std::fs::metadata(run_file(&d, 0)).unwrap().len(), 0);
    // A barrier of the writer's would fail: none is asked for.
    db.fail_next_dir_barrier();
    ordered_batch(&mut db, 1);
    assert_eq!(
        db.run_names_unsynced(),
        (Some(false), 0),
        "the run's name was behind a sync before it began"
    );
    let w = db.seal_waits();
    assert_eq!((w.run_names, w.run_spares, w.run_spares_made), (0, 1, 0));
    assert!(run_began(&d, 0), "the run is in the file made for it");
    assert_eq!(db.run_spare_state(), SPARE_WANTED);
    ordered_batch(&mut db, 2);
    // The run closes and lands, and the landing's sync of the directory
    // has the next run's file behind it, under the id reserved as the
    // first began: the second run begins in it with no barrier either.
    db.put(&key(0), b"closes the run");
    db.commit().unwrap();
    db.seal().unwrap();
    assert_eq!(db.run_spare_state(), SPARE_READY);
    assert_eq!(std::fs::metadata(run_file(&d, 1)).unwrap().len(), 0);
    ordered_batch(&mut db, 3);
    assert!(
        run_began(&d, 1),
        "the second run took the id reserved for it"
    );
    assert_eq!(db.run_names_unsynced(), (Some(false), 0));
    // A file for each landing whose sync found one asked for: the run's,
    // and the log's table's after the second run had reserved the next.
    let w = db.seal_waits();
    assert_eq!((w.run_names, w.run_spares), (0, 2));
    assert!(w.run_spares_made >= 1);
    db.crash();
    // Every batch acknowledged is there, each run's from a file made
    // ahead of it.
    let db = Db::open(&d, inline(always())).unwrap();
    assert_eq!(values(&db, &key(0)), vec![b"closes the run".to_vec()]);
    for b in 1..=3 {
        assert!(holds(&db, b), "batch {b} is gone");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);

    // The segment work on a thread of its own makes the next run's file
    // where it syncs the directory anyway, at a landing, and nowhere
    // before: the run after a landing begins in it.
    let d = scratch("spare-next");
    let mut db = Db::create(&d, always()).unwrap();
    ordered_batch(&mut db, 1);
    // Kept (tests/data/sleeps.txt): an absence over a window: the segment work
    // makes no file beside the run's commits; no count marks a turn that made
    // nothing.
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(
        db.run_spare_state(),
        SPARE_WANTED,
        "a file was made beside the run's commits"
    );
    db.put(&key(0), b"closes the run");
    db.commit().unwrap();
    db.seal().unwrap();
    wait_for_spare(&db, SPARE_READY);
    assert_eq!(std::fs::metadata(run_file(&d, 1)).unwrap().len(), 0);
    assert_eq!(db.seal_waits().run_spares_made, 1);
    ordered_batch(&mut db, 2);
    assert!(run_began(&d, 1));
    assert_eq!(db.run_names_unsynced(), (Some(false), 0));
    let w = db.seal_waits();
    assert_eq!((w.run_names, w.run_spares), (0, 2));
    db.put(&key(1), b"closes the run");
    db.commit().unwrap();
    db.seal().unwrap();
    wait_for_spare(&db, SPARE_READY);
    ordered_batch(&mut db, 3);
    // A file for each landing whose sync found one asked for, which is
    // one a run and the log's table's where it lands after a run began.
    let w = db.seal_waits();
    assert_eq!((w.run_names, w.run_spares), (0, 3));
    assert!(w.run_spares_made >= 2);
    db.close().unwrap();
    assert_eq!(
        run_files(&d),
        Vec::<String>::new(),
        "a closed store keeps no run's file, made ahead or not"
    );

    // A store opened has no landing to make one at: the segment work
    // makes it at its first turn, with a sync of the directory of its own.
    let mut db = Db::open(&d, always()).unwrap();
    wait_for_spare(&db, SPARE_READY);
    assert_eq!(run_files(&d).len(), 1);
    assert!(begun_runs(&d).is_empty());
    let made = db.seal_waits().run_spares_made;
    ordered_batch(&mut db, 4);
    let w = db.seal_waits();
    assert_eq!((w.run_names, w.run_spares), (0, 1));
    assert_eq!(db.run_spare_state(), SPARE_WANTED);
    // That sync failing: the file it made is no spare and is gone, and
    // the store keeps the failure, as it keeps any failed sync of its
    // files: the description that met it will not report it again.
    db.fail_next_spare_sync();
    db.run_spare_look_again();
    wait_for_spare(&db, SPARE_FAILED);
    assert_eq!(
        run_files(&d),
        begun_runs(&d),
        "the file that is no spare was left"
    );
    assert_eq!(db.seal_waits().run_spares_made, made);
    db.put(&key(2), b"refused");
    let e = db
        .commit()
        .expect_err("a commit after the spare's failed sync answered Ok");
    assert!(e.to_string().contains("until it is reopened"), "kept: {e}");
    assert!(db.flush().is_err(), "a flush answers the kept failure");
    drop(db);
    let db = Db::open(&d, always()).unwrap();
    for b in 1..=4 {
        assert!(holds(&db, b), "batch {b} is gone");
    }
    assert!(values(&db, &key(2)).is_empty(), "the refused write");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);

    // A drain of runs whose commits were all synced is answered before
    // its landing's sync of the directory, which the durable landing then
    // makes: the next run's file is behind that one.
    let d = scratch("spare-drain");
    let mut db = Db::create(&d, always()).unwrap();
    ordered_batch(&mut db, 1);
    db.flush().unwrap();
    wait_for_spare(&db, SPARE_READY);
    assert_eq!(db.seal_waits().run_spares_made, 1);
    ordered_batch(&mut db, 2);
    let w = db.seal_waits();
    assert_eq!((w.run_names, w.run_spares), (0, 2));
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);

    // A run that begins while a landing has made the next file and not
    // yet called it ready takes the file as its own, with its own barrier,
    // and the landing's word for it comes to nothing: the run after does
    // not begin in the file of a run in progress.
    let d = scratch("spare-raced");
    let mut db = Db::create(&d, always()).unwrap();
    ordered_batch(&mut db, 1);
    // Held before the run closes: its close is a seal, whose landing is
    // the first to sync the directory.
    db.hold_spare_named(true);
    db.put(&key(0), b"closes the run");
    db.commit().unwrap();
    db.seal().unwrap();
    wait_for_spare(&db, SPARE_MADE);
    ordered_batch(&mut db, 2);
    assert!(run_began(&d, 1), "the run took the id reserved for it");
    assert_eq!(db.run_names_unsynced(), (Some(false), 0));
    let w = db.seal_waits();
    assert_eq!(
        (w.run_names, w.run_spares, w.run_spares_made),
        (1, 1, 0),
        "a file whose name no sync was known to stand behind was begun in as ready"
    );
    db.hold_spare_named(false);
    // The landing goes on; whatever it leaves, the slot is the next
    // run's and never this one's.
    db.settle().unwrap();
    ordered_batch(&mut db, 3);
    db.put(&key(1), b"closes the run");
    db.commit().unwrap();
    db.seal().unwrap();
    ordered_batch(&mut db, 4);
    // Closed and not crashed: a crash leaves this store's segment work
    // running on its thread, under the store that opens next.
    db.close().unwrap();
    let db = Db::open(&d, always()).unwrap();
    for b in 1..=4 {
        assert!(holds(&db, b), "batch {b} is gone");
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);

    // Without the option: nothing made ahead, and the run's own barrier.
    let d = scratch("spare-off");
    let mut db = Db::create(
        &d,
        Options {
            run_spare: false,
            ..always()
        },
    )
    .unwrap();
    assert_eq!(db.run_spare_state(), SPARE_OFF);
    assert_eq!(run_files(&d), Vec::<String>::new());
    db.hold_seal_landing(true);
    ordered_batch(&mut db, 0);
    // Several turns of the segment work, which makes nothing.
    // Kept (tests/data/sleeps.txt): an absence over a window: the segment work
    // makes no file; no count marks a turn that made nothing.
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(run_files(&d), vec!["direct-00000000.tmp".to_string()]);
    assert_eq!(db.run_spare_state(), SPARE_OFF);
    let w = db.seal_waits();
    assert_eq!((w.run_names, w.run_spares, w.run_spares_made), (1, 0, 0));
    db.crash();
    let _ = std::fs::remove_dir_all(&d);
}

/// A file made ahead that no run began in is nothing to the store that
/// opens over it: a crash leaves it under its temp name, empty, and the
/// open removes it as it removes a run with no committed record. The run
/// that begins after the reopen is whole, in a file of its own. A store
/// closed leaves none.
#[test]
fn a_file_made_ahead_that_no_run_took_is_removed() {
    let d = scratch("spare-unused");
    let db = Db::create(&d, buffered()).unwrap();
    assert_eq!(run_files(&d), vec!["direct-00000000.tmp".to_string()]);
    db.close().unwrap();
    assert_eq!(run_files(&d), Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&d);

    let d = scratch("spare-crashed");
    let mut db = Db::create(&d, inline(buffered())).unwrap();
    logged_batch(&mut db, 0);
    db.sync().unwrap();
    db.crash();
    assert_eq!(run_files(&d), vec!["direct-00000000.tmp".to_string()]);
    let mut db = Db::open(&d, inline(buffered())).unwrap();
    assert_eq!(
        run_files(&d),
        Vec::<String>::new(),
        "the open kept a file no run began in"
    );
    assert_eq!(db.run_spare_state(), SPARE_WANTED);
    assert!(holds(&db, 1_000), "the log's batch is gone");
    // The table sealed, so the next key above the store's greatest finds
    // it empty and opens a run.
    db.seal().unwrap();
    for b in 2_000..2_003 {
        ordered_batch(&mut db, b);
    }
    assert_eq!(begun_runs(&d).len(), 1, "the run's own file");
    db.sync().unwrap();
    db.crash();
    let db = Db::open(&d, inline(buffered())).unwrap();
    assert!(holds(&db, 1_000));
    for b in 2_000..2_003 {
        assert!(holds(&db, b), "batch {b} is gone");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Batch `b` of writes into the log: keys in falling order under the
/// store's greatest, so that none of them continues a run.
fn logged_batch(db: &mut Db, b: u64) {
    for j in (0..BATCH).rev() {
        db.put(&key((1_000 - b) * BATCH + j), &VALUE);
    }
    db.commit().unwrap();
}

/// What an open replays from the log is not thereby synced: a killed
/// writer leaves its unsynced frames in the page cache, and the open reads
/// them back from there. The open syncs them, in the live file and in the
/// files before it, under a policy that syncs no commit.
#[test]
fn an_open_syncs_what_it_replayed_whatever_the_policy() {
    // The log files the open says it synced, and `names` reads in order.
    let logs_synced = |db: &Db| -> Vec<String> {
        let mut l = db.open_synced_files();
        l.retain(|n| n.starts_with("wal-"));
        l
    };
    let d = scratch("reopen-sync");
    let mut db = Db::create(&d, inline(buffered())).unwrap();
    logged_batch(&mut db, 0);
    assert_eq!(db.runs_unsynced(), (None, 0), "the batch went to a run");
    let (_, synced, written) = db.wal_durable();
    assert!(synced < written, "the policy synced the batch");
    db.crash();

    let db = Db::open(&d, inline(buffered())).unwrap();
    let (_, synced, written) = db.wal_durable();
    assert_eq!(synced, written, "the open left replayed frames unsynced");
    assert_eq!(logs_synced(&db), names(&d, "wal-"), "by its own sync");
    db.crash();
    let _ = std::fs::remove_dir_all(&d);

    // Two files of the log: the first closed by size with its frames
    // unsynced, the second live. Neither seal lands, so neither retires.
    let d = scratch("reopen-sync-files");
    let mut db = Db::create(&d, buffered()).unwrap();
    db.hold_seal_landing(true);
    let mut b = 0;
    while names(&d, "wal-").len() < 2 {
        logged_batch(&mut db, b);
        b += 1;
        assert!(b < 64, "the log never rotated");
    }
    logged_batch(&mut db, b);
    db.crash();

    let mut db = Db::open(&d, inline(buffered())).unwrap();
    assert!(names(&d, "wal-").len() >= 2, "{:?}", names(&d, "wal-"));
    assert_eq!(
        logs_synced(&db),
        names(&d, "wal-"),
        "every file it replayed"
    );
    db.sync().unwrap();
    assert_eq!(db.seal_waits().loose_synced, 0, "none left to a sync");
    for k in 0..=b {
        assert_eq!(
            values(&db, &key((1_000 - k) * BATCH)),
            vec![VALUE.to_vec()],
            "batch {k}"
        );
    }
    db.crash();
    let _ = std::fs::remove_dir_all(&d);
}

/// A store that writes nothing at a commit and holds its log in the
/// process (`SyncPolicy::Explicit`), sealing every megabyte or so.
fn explicit() -> Options {
    Options {
        sync: SyncPolicy::Explicit,
        seal_bytes: 1 << 20,
        ..common::options()
    }
}

/// Whether `logged_batch(_, b)` is in the store, whole or not at all.
fn logged(db: &Db, b: u64) -> bool {
    holds(db, 1_000 - b)
}

/// The bytes of the store's log files past their headers: the frames a
/// file holds.
fn log_frames(d: &Path) -> u64 {
    // The frames are the log's stream past its header, which in a paged
    // file is the file's bytes less its page headers (`log_stream`).
    names(d, "wal-")
        .iter()
        .map(|n| {
            let (stream, _) = common::log_stream(&std::fs::read(d.join(n)).unwrap());
            (stream.len() as u64).saturating_sub(8)
        })
        .sum()
}

/// Under `SyncPolicy::Explicit` a commit is in no file: the store reads
/// it, a process's death takes it, whole, and the store that reopens is
/// the one the last sync left. A `sync` writes what was held and syncs
/// it, and what is committed after it is held again.
#[test]
fn a_held_commit_is_in_no_file_until_a_sync() {
    let d = scratch("held");
    let mut db = Db::create(&d, inline(explicit())).unwrap();
    for b in 0..3 {
        logged_batch(&mut db, b);
    }
    assert_eq!(db.runs_unsynced(), (None, 0), "the batches went to a run");
    let h = db.wal_held();
    assert!(h.held > 300_000, "three batches of frames are held: {h:?}");
    assert_eq!((h.dropped, h.spilled, h.spills), (0, 0, 0), "{h:?}");
    // And the census of what the process holds names them, by the
    // buffer's capacity.
    let census = db.memory_census();
    let buffer = census.iter().find(|(k, _)| k == "wal_buffer").map(|x| x.1);
    assert!(
        buffer.is_some_and(|b| b >= h.held),
        "the census counts the log's buffer at {buffer:?} with {} held",
        h.held
    );
    assert_eq!(log_frames(&d), 0, "a held commit reached the log's file");
    for b in 0..3 {
        assert!(logged(&db, b), "the store does not read its own batch {b}");
    }
    db.crash();

    let mut db = Db::open(&d, inline(explicit())).unwrap();
    for b in 0..3 {
        assert!(
            !logged(&db, b),
            "batch {b} outlived the process that held it"
        );
    }
    // Again, and synced: on the file, behind a barrier, and nothing held.
    for b in 0..3 {
        logged_batch(&mut db, b);
    }
    let held = db.wal_held().held;
    db.sync().unwrap();
    let h = db.wal_held();
    assert_eq!((h.held, h.spilled, h.spills), (0, held, 1), "{h:?}");
    let (_, synced, written) = db.wal_durable();
    assert!(synced == written && written > held, "{synced} of {written}");
    assert_eq!(log_frames(&d), held);
    // And what follows the sync is held as what preceded it was.
    logged_batch(&mut db, 3);
    logged_batch(&mut db, 4);
    assert_eq!(log_frames(&d), held, "a commit after the sync was written");
    db.crash();

    let db = Db::open(&d, inline(explicit())).unwrap();
    for b in 0..3 {
        assert!(logged(&db, b), "batch {b}, synced, is gone");
    }
    for b in 3..5 {
        assert!(!logged(&db, b), "batch {b} was never synced and is there");
    }
    db.crash();
    let _ = std::fs::remove_dir_all(&d);
}

/// A store that logs nothing (`SyncPolicy::Unlogged`): a commit builds
/// none, so nothing reaches the log's file and nothing is held; the store
/// reads its commits; a process's death takes everything no drain covered,
/// whole; a `sync` is a drain, and the store reopens with everything before
/// it. A run of ordered ingest begun over a commit no drain covered does not
/// say everything before it was synced: a crash takes the commit and the
/// run, and the store opens, where a note that said so would have the open
/// refuse a store with a record lost before the run.
#[test]
fn a_log_with_no_frames_writes_nothing_and_its_sync_drains() {
    let opts = || Options {
        sync: SyncPolicy::Unlogged,
        ..inline(explicit())
    };
    let d = scratch("frameless");
    let mut db = Db::create(&d, opts()).unwrap();
    for b in 0..3 {
        logged_batch(&mut db, b);
    }
    let h = db.wal_held();
    assert_eq!(
        (h.held, h.dropped, h.spilled, h.spills),
        (0, 0, 0, 0),
        "{h:?}"
    );
    assert_eq!(log_frames(&d), 0, "a commit reached the log's file");
    for b in 0..3 {
        assert!(logged(&db, b), "the store does not read its own batch {b}");
    }
    db.crash();

    let mut db = Db::open(&d, opts()).unwrap();
    for b in 0..3 {
        assert!(
            !logged(&db, b),
            "batch {b} outlived the process that held it"
        );
    }
    for b in 0..3 {
        logged_batch(&mut db, b);
    }
    db.sync().unwrap();
    logged_batch(&mut db, 3);
    assert_eq!(log_frames(&d), 0, "a sync or a commit wrote the log");
    db.crash();

    let db = Db::open(&d, opts()).unwrap();
    for b in 0..3 {
        assert!(logged(&db, b), "batch {b}, drained by the sync, is gone");
    }
    assert!(!logged(&db, 3), "batch 3 was never synced and is there");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);

    // A run of ordered ingest over a commit no drain covers, on a fresh
    // store, where nothing else makes a sync owed: a reopened store's
    // older log files wait for one (`Db::owes_sync`), and a run begun after
    // a reopen says nothing of what is before it whatever the log holds.
    // The seal held before its landing empties the table, so the batch
    // above every key opens a run, and leaves batch 4 under no manifest.
    let d = scratch("frameless-run");
    let mut db = Db::create(&d, opts()).unwrap();
    logged_batch(&mut db, 4);
    db.hold_seal_landing(true);
    db.seal().unwrap();
    ordered_batch(&mut db, 2_000);
    assert!(db.runs_unsynced().0.is_some(), "the batch opened no run");
    assert!(holds(&db, 2_000), "the store does not read its run");
    db.crash();
    let db = Db::open(&d, opts()).unwrap_or_else(|e| {
        panic!("a run begun over a commit no drain covered was taken for one behind a sync: {e}")
    });
    assert!(
        !logged(&db, 4),
        "a commit no drain covered outlived the process"
    );
    assert!(
        !holds(&db, 2_000),
        "a run over a lost commit is there without it"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);

    // And behind a drain the run says so, and stands, where its commit is on
    // its file as it returns.
    let opts = || Options {
        held_runs_whole: false,
        ..opts()
    };
    let d = scratch("frameless-chained");
    let mut db = Db::create(&d, opts()).unwrap();
    logged_batch(&mut db, 4);
    db.sync().unwrap();
    ordered_batch(&mut db, 2_000);
    assert!(db.runs_unsynced().0.is_some(), "the batch opened no run");
    db.crash();
    let db = Db::open(&d, opts()).unwrap();
    assert!(logged(&db, 4), "a drained commit is gone");
    assert!(holds(&db, 2_000), "a run behind a drain is gone");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The frames a seal has made durable are dropped from what the log holds
/// and never written, and the log's file is left with a gap where they
/// would have stood: frames a sync wrote before them, and frames a sync
/// wrote after. The store reopens over the gap, since its manifest covers
/// it, with everything a sync or a flush promised and nothing held after
/// the last of them. Then the same with a seal that covers only the
/// oldest of what is held, the rest held on.
#[test]
fn frames_a_durable_seal_covers_are_never_written() {
    let opts = explicit;
    let d = scratch("covered");
    let mut db = Db::create(&d, opts()).unwrap();
    logged_batch(&mut db, 0);
    logged_batch(&mut db, 1);
    db.sync().unwrap();
    let first = db.wal_held();
    assert!(first.spilled > 0 && first.dropped == 0, "{first:?}");
    logged_batch(&mut db, 2);
    let held = db.wal_held().held;
    assert!(held > 0);
    // The drain: every batch so far in a segment the manifest names,
    // on the device before the flush returns, since the log could not
    // have covered the window. A sync straight after it has nothing
    // to write: what the log held is covered, and is dropped.
    db.flush().unwrap();
    db.sync().unwrap();
    let h = db.wal_held();
    assert_eq!(
        (h.held, h.dropped, h.spilled),
        (0, held, first.spilled),
        "the frames the flush covered: {h:?}"
    );
    assert_eq!(log_frames(&d), first.spilled, "a covered frame was written");
    logged_batch(&mut db, 3);
    db.sync().unwrap();
    assert!(db.wal_held().spilled > first.spilled);
    logged_batch(&mut db, 4);
    db.crash();

    let db = Db::open(&d, opts()).unwrap_or_else(|e| {
        panic!("a log with a covered gap in it does not open: {e}");
    });
    for b in 0..4 {
        assert!(logged(&db, b), "batch {b} is gone");
    }
    assert!(!logged(&db, 4), "a batch held at the crash is there");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);

    // A seal of the first table alone, durable while the second table's
    // batch is held: the first's frames go, the second's stay and are
    // what a sync then writes, at the head of a file that begins above
    // sequence zero.
    let d = scratch("covered-part");
    let mut db = Db::create(&d, explicit()).unwrap();
    logged_batch(&mut db, 0);
    let a = db.wal_held().held;
    // The seal held short of durable while the second batch commits: a
    // seal that had landed first would have its frames dropped by that
    // commit, and what is held would be the second table's alone.
    db.hold_seal_durable(true);
    db.seal().unwrap();
    logged_batch(&mut db, 1);
    let ab = db.wal_held().held;
    assert_eq!(ab, 2 * a, "both tables' frames held while the seal is");
    db.hold_seal_durable(false);
    db.settle().unwrap();
    db.commit().unwrap();
    let h = db.wal_held();
    assert_eq!(
        (h.dropped, h.held),
        (a, ab - a),
        "the sealed table's frames and no others: {h:?}"
    );
    db.sync().unwrap();
    assert_eq!(log_frames(&d), ab - a);
    db.crash();
    let db = Db::open(&d, explicit()).unwrap_or_else(|e| {
        panic!("a log that begins above its covered frames does not open: {e}");
    });
    assert!(logged(&db, 0) && logged(&db, 1));
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A seal's readable landing covers nothing a crash keeps: its segments
/// are synced and published and the manifest is still to come.
/// The frames it will cover stay held until that manifest is on the
/// device, so a sync in the window writes them with what followed, and
/// the store a crash leaves there opens with all of it from the log. Had
/// they been dropped at the landing, the file would begin past a gap the
/// open's manifest does not cover, which it refuses as a record lost.
#[test]
fn held_frames_wait_for_the_manifest_that_covers_them() {
    let d = scratch("readable");
    let opts = || Options {
        // A segment torn in the directory by its name: a store of files.
        ..common::files(torn(inline(explicit())))
    };
    let mut db = Db::create(&d, opts()).unwrap();
    db.hold_seal_durable(true);
    logged_batch(&mut db, 0);
    logged_batch(&mut db, 1);
    db.seal().unwrap();
    // The landing is the writer's own, the segment work being inline: at
    // a commit, once the seal's thread has its segments in place.
    wait_for("the seal to land readable", || {
        if db.levels() != (0, 0) {
            return true;
        }
        db.commit().unwrap();
        false
    });
    assert!(
        db.in_flight().0,
        "the seal is durable; the window was not reached"
    );
    logged_batch(&mut db, 2);
    let h = db.wal_held();
    assert_eq!(
        h.dropped, 0,
        "frames dropped behind a landing no manifest names: {h:?}"
    );
    db.sync().unwrap();
    assert_eq!(db.wal_held().dropped, 0);
    db.crash();
    // The seal's segments torn, though synced: no slot names them durable, and
    // so the log has to hold what they do.
    let mut torn = 0;
    for e in std::fs::read_dir(&d).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "sup") {
            let len = std::fs::metadata(&p).unwrap().len();
            let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            f.set_len(len / 2).unwrap();
            torn += 1;
        }
    }
    assert!(torn > 0, "the seal left no segment to tear");

    let db = Db::open(&d, opts()).unwrap_or_else(|e| {
        panic!("the store a crash left between a seal's phases does not open: {e}");
    });
    for b in 0..3 {
        assert!(logged(&db, b), "batch {b}, synced, is gone");
    }
    db.crash();
    let _ = std::fs::remove_dir_all(&d);
}

/// Past its cap the log writes what it holds, unsynced, in one write at
/// the commit that crossed it: those commits outlive the process as a
/// commit under `EveryN` does, the ones held after them do not, and what
/// reopens is a prefix either way.
#[test]
fn a_log_over_its_cap_writes_what_it_holds() {
    let d = scratch("cap");
    let opts = || Options {
        wal_hold_bytes: 400 << 10,
        ..inline(explicit())
    };
    let mut db = Db::create(&d, opts()).unwrap();
    logged_batch(&mut db, 0);
    logged_batch(&mut db, 1);
    let h = db.wal_held();
    assert!(
        h.spills == 0 && h.held <= 400 << 10,
        "two batches are under the cap: {h:?}"
    );
    logged_batch(&mut db, 2);
    let h = db.wal_held();
    assert_eq!((h.spills, h.held), (1, 0), "the third crossed it: {h:?}");
    assert_eq!(log_frames(&d), h.spilled);
    let (_, synced, written) = db.wal_durable();
    assert!(
        synced < written,
        "a spill is no sync: {synced} of {written}"
    );
    logged_batch(&mut db, 3);
    assert!(db.wal_held().held > 0);
    db.crash();

    let db = Db::open(&d, opts()).unwrap();
    for b in 0..3 {
        assert!(logged(&db, b), "batch {b}, written at the cap, is gone");
    }
    assert!(!logged(&db, 3), "the batch held past the spill is there");
    db.crash();
    let _ = std::fs::remove_dir_all(&d);
}

/// A run of ordered ingest that closes with frames held before it: the
/// frames to come stand past the run in a new file, and the held ones go
/// to the file they committed under first -- its seed is in their CRCs,
/// and the next file's would refuse them. A process's death then keeps
/// the held frames' file, the run and nothing after; and a sync keeps the
/// frames after the run as well.
#[test]
fn frames_held_before_a_run_go_to_their_own_file() {
    for synced in [false, true] {
        let d = scratch(&format!("held-run-{synced}"));
        let mut db = Db::create(&d, explicit()).unwrap();
        db.hold_seal_landing(true);
        logged_batch(&mut db, 0);
        // Its table frozen, the seal held: nothing covers the batch, and
        // the live table is empty, so keys above every key open a run.
        db.seal().unwrap();
        for b in 1_001..1_004 {
            ordered_batch(&mut db, b);
        }
        assert_eq!(begun_runs(&d).len(), 1, "no run opened");
        assert_eq!(log_frames(&d), 0, "the first batch is held");
        let files = names(&d, "wal-").len();
        // A key under the run's greatest: the run closes, loose, and the
        // write goes to the log.
        logged_batch(&mut db, 1);
        assert_eq!(
            names(&d, "wal-").len(),
            files + 1,
            "the log did not begin a file behind the run"
        );
        let h = db.wal_held();
        assert!(
            h.spills == 1 && h.held > 0,
            "the first batch written, the last held: {h:?}"
        );
        assert_eq!(log_frames(&d), h.spilled);
        if synced {
            db.sync().unwrap();
        }
        db.crash();

        let db = Db::open(&d, explicit()).unwrap_or_else(|e| {
            panic!("synced {synced}: the store does not open: {e}");
        });
        assert!(
            logged(&db, 0),
            "synced {synced}: the batch held before the run"
        );
        for b in 1_001..1_004 {
            assert!(holds(&db, b), "synced {synced}: the run's batch {b}");
        }
        assert_eq!(
            logged(&db, 1),
            synced,
            "the batch behind the run, held at the crash unless a sync wrote it"
        );
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store dropped without its close is not a store that crashed: what
/// its log held goes to the file as it drops, unsynced, and the store that
/// reopens has it. And a close writes none of it: the flush it is makes
/// every commit durable in a segment, the frames it covers are dropped,
/// and the log's files end as their headers.
#[test]
fn a_dropped_store_writes_what_it_held_and_a_closed_one_nothing() {
    let d = scratch("dropped");
    let mut db = Db::create(&d, explicit()).unwrap();
    logged_batch(&mut db, 0);
    assert_eq!(log_frames(&d), 0);
    let held = db.wal_held().held;
    drop(db);
    assert_eq!(log_frames(&d), held, "the drop wrote what the log held");
    let db = Db::open(&d, explicit()).unwrap();
    assert!(
        logged(&db, 0),
        "a store dropped without its close lost what it held"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);

    let d = scratch("closed");
    let mut db = Db::create(&d, explicit()).unwrap();
    logged_batch(&mut db, 0);
    logged_batch(&mut db, 1);
    db.close().unwrap();
    assert_eq!(
        log_frames(&d),
        0,
        "a close wrote frames its flush had covered"
    );
    let db = Db::open(&d, explicit()).unwrap();
    assert!(logged(&db, 0) && logged(&db, 1));
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A run that began with everything before it behind a sync says so, and
/// an open that finds the history ending before such a run has found a
/// record lost: it refuses, and removes nothing. The same run after one
/// whose commits no sync had covered says nothing of the kind, and goes
/// with the tail a crash took, as the tests above hold.
#[test]
fn a_run_begun_behind_a_sync_refuses_a_gap_before_it() {
    // Every commit synced: the first run closed by a seal, a second run
    // behind it, and the first run's file gone -- which no crash does to a
    // file whose every commit was synced and whose name is behind a
    // barrier.
    let d = scratch("chained-always");
    let always = || Options {
        sync: SyncPolicy::Always,
        seal_bytes: 1 << 20,
        ..common::options()
    };
    let mut db = Db::create(&d, always()).unwrap();
    db.hold_seal_landing(true);
    ordered_batch(&mut db, 0);
    ordered_batch(&mut db, 1);
    db.seal().unwrap();
    ordered_batch(&mut db, 2);
    ordered_batch(&mut db, 3);
    db.crash();
    let runs = begun_runs(&d);
    assert_eq!(runs.len(), 2, "{runs:?}");
    std::fs::remove_file(d.join(&runs[0])).unwrap();
    let e = match Db::open(&d, always()) {
        Ok(_) => panic!("a store missing a synced run opened, without the run after it either"),
        Err(e) => e,
    };
    assert!(e.to_string().contains("a record is lost"), "{e}");
    assert_eq!(
        begun_runs(&d),
        vec![runs[1].clone()],
        "the refusal changed what it refused"
    );
    let _ = std::fs::remove_dir_all(&d);

    // A sync every fourth commit. The first run takes two commits and
    // closes with them unsynced; the second begins over it, loose, and
    // the policy's sync falls in it and covers both; the third begins
    // after that sync, with everything before it synced. With the first
    // run gone the second is past the history's end and says nothing, the
    // third is past it and says a record is lost: the open refuses, and
    // the second run is still there.
    let d = scratch("chained-everyn");
    let everyn = || Options {
        sync: SyncPolicy::EveryN(4),
        seal_bytes: 1 << 20,
        adaptive_shape: false,
        ..common::options()
    };
    let mut db = Db::create(&d, everyn()).unwrap();
    db.hold_seal_landing(true);
    ordered_batch(&mut db, 0);
    ordered_batch(&mut db, 1);
    db.seal().unwrap();
    assert_eq!(db.runs_unsynced(), (None, 1));
    ordered_batch(&mut db, 2);
    ordered_batch(&mut db, 3);
    assert_eq!(db.runs_unsynced(), (Some(false), 0), "the policy's fourth");
    db.seal().unwrap();
    ordered_batch(&mut db, 4);
    db.crash();
    let runs = begun_runs(&d);
    assert_eq!(runs.len(), 3, "{runs:?}");
    std::fs::remove_file(d.join(&runs[0])).unwrap();
    let e = match Db::open(&d, everyn()) {
        Ok(_) => panic!("a store missing a synced run opened"),
        Err(e) => e,
    };
    assert!(
        e.to_string().contains("a durable commit is missing"),
        "said by the log's first page before the third run is asked: {e}"
    );
    assert_eq!(
        begun_runs(&d),
        runs[1..].to_vec(),
        "the refusal removed a run before it refused"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// A run whose note says nothing of what stood before it, since an open's own
/// work was owed a sync as it began, says it from its first sync on, by its
/// word and by every marker after: with the range before it lost, the open
/// refuses, by either alone, names the run and what is gone, and leaves the
/// directory as it found it. The file put back, every commit reads. The same
/// run with no sync of its own goes as the tail of a crash, as does one whose
/// word and markers were taken from it.
#[test]
fn a_run_synced_over_a_range_that_is_gone_is_refused() {
    use std::os::unix::fs::FileExt;
    let always = || torn(common::options());
    for (commits, word, synced) in [
        (1, true, true),
        (3, true, true),
        (3, false, true),
        (1, false, true),
        (3, false, false),
    ] {
        let case = format!("{commits} commits, word {word}, synced {synced}");
        let d = scratch("range-gone");
        let mut db = Db::create(&d, always()).unwrap();
        ordered_batch(&mut db, 0);
        db.crash();
        let life = if synced { always() } else { torn(buffered()) };
        let mut db = Db::open(&d, inline(life)).unwrap();
        for b in 1..=commits {
            ordered_batch(&mut db, b);
        }
        assert_eq!(db.runs_unsynced().0, Some(!synced), "{case}");
        db.crash();
        let runs = begun_runs(&d);
        assert_eq!(runs.len(), 1, "premise: one run stands: {runs:?}");
        let run = std::fs::File::options()
            .read(true)
            .write(true)
            .open(d.join(&runs[0]))
            .unwrap();
        let mut at = [0u8; 8];
        run.read_exact_at(&mut at, 2048).unwrap();
        assert_eq!(&at, b"3NURDPUS", "premise: a note that promises nothing");
        run.read_exact_at(&mut at, 2560).unwrap();
        assert_eq!(at != [0u8; 8], synced, "premise: the word: {case}");
        if !word {
            run.write_all_at(&[0u8; 24], 2560).unwrap();
        }
        drop(run);
        let covs = names(&d, "cov-");
        assert_eq!(covs.len(), 1, "premise: the first run's range: {covs:?}");
        let kept = std::fs::read(d.join(&covs[0])).unwrap();
        std::fs::remove_file(d.join(&covs[0])).unwrap();
        // One commit names no sync in its marker, and without the word
        // nothing in the file says one returned.
        if synced && (word || commits > 1) {
            let found = files_of(&d);
            for _ in 0..2 {
                let e = Db::open(&d, always()).err().expect(&case).to_string();
                let gone = format!("from 0 up to {BATCH} is gone");
                for says in ["a record is lost", &runs[0], &gone] {
                    assert!(e.contains(says), "{case}: {e}");
                }
                assert!(files_of(&d) == found, "{case}: the directory changed");
            }
            std::fs::write(d.join(&covs[0]), &kept).unwrap();
            let db = Db::open(&d, always()).unwrap();
            assert!((0..=commits).all(|b| holds(&db, b)), "{case}");
        } else {
            let db = Db::open(&d, always()).unwrap();
            assert!(holds(&db, 0), "{case}: the first run's piece is named");
            assert!((1..=commits).all(|b| !holds(&db, b)), "{case}");
            assert!(begun_runs(&d).is_empty(), "{case}: the run is still there");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A run of one synced commit has no marker past it to name the sync, and
/// its word says it: with a byte of the commit changed, or the file cut
/// inside it, the open refuses by the run's name and leaves the directory as
/// it found it, and with the bytes back every key reads. With the word gone
/// too, nothing says the commit was synced, and it goes as a torn one does.
#[test]
fn a_run_whose_one_synced_commit_does_not_read_is_refused() {
    let always = || torn(common::options());
    for (cut, word) in [(false, true), (true, true), (false, false)] {
        let case = format!("cut {cut}, word {word}");
        let d = scratch("one-commit");
        let mut db = Db::create(&d, always()).unwrap();
        ordered_batch(&mut db, 0);
        db.crash();
        let runs = begun_runs(&d);
        assert_eq!(runs.len(), 1, "premise: one run stands: {runs:?}");
        let file = d.join(&runs[0]);
        let whole = std::fs::read(&file).unwrap();
        assert_ne!(whole[2560..2568], [0u8; 8], "premise: the word");
        let mut bad = whole.clone();
        if !word {
            bad[2560..2584].fill(0);
        }
        match cut {
            true => bad.truncate(8192),
            false => bad[8192] ^= 1,
        }
        std::fs::write(&file, &bad).unwrap();
        if word {
            let found = files_of(&d);
            for _ in 0..2 {
                let e = Db::open(&d, always()).err().expect(&case).to_string();
                for says in ["no commit of it reads", &runs[0]] {
                    assert!(e.contains(says), "{case}: {e}");
                }
                assert!(files_of(&d) == found, "{case}: the directory changed");
            }
            std::fs::write(&file, &whole).unwrap();
            assert!(holds(&Db::open(&d, always()).unwrap(), 0), "{case}");
        } else {
            assert!(!holds(&Db::open(&d, always()).unwrap(), 0), "{case}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A run begun over commits no sync had covered says nothing of them, and
/// neither does the slot. The sync that covers it covers the run before it
/// too, and the live log file's first page then names both: the history
/// ending inside the first run is refused by that page, where the second
/// run alone would go as the tail of a crash.
#[test]
fn a_run_synced_past_where_the_history_ends_is_refused() {
    let d = scratch("synced-past");
    let everyn = || Options {
        sync: SyncPolicy::EveryN(3),
        seal_bytes: 1 << 20,
        adaptive_shape: false,
        ..common::options()
    };
    let mut db = Db::create(&d, everyn()).unwrap();
    db.hold_seal_landing(true);
    ordered_batch(&mut db, 0);
    ordered_batch(&mut db, 1);
    db.seal().unwrap();
    assert_eq!(
        db.runs_unsynced(),
        (None, 1),
        "premise: begun over a loose run"
    );
    ordered_batch(&mut db, 2);
    ordered_batch(&mut db, 3);
    db.crash();
    let runs = begun_runs(&d);
    assert_eq!(runs.len(), 2, "{runs:?}");
    // A byte of the first run's second batch.
    let first = d.join(&runs[0]);
    let mut bytes = std::fs::read(&first).unwrap();
    let whole = bytes.clone();
    let at = bytes.len() * 3 / 4;
    bytes[at] ^= 1;
    std::fs::write(&first, &bytes).unwrap();
    let before = names(&d, "");
    let e = Db::open(&d, everyn()).err().expect("refused");
    assert!(e.to_string().contains("a durable commit is missing"), "{e}");
    assert_eq!(names(&d, ""), before, "the refusal removed a file");
    // The first run gone whole, which leaves nothing of it to say so.
    std::fs::remove_file(&first).unwrap();
    let before = names(&d, "");
    let e = Db::open(&d, everyn()).err().expect("refused");
    assert!(e.to_string().contains("a durable commit is missing"), "{e}");
    assert_eq!(names(&d, ""), before, "the refusal removed a file");
    std::fs::write(&first, &whole).unwrap();
    let db = Db::open(&d, everyn()).unwrap();
    assert!((0..4).all(|b| holds(&db, b)), "whole again, it reads whole");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Two runs that start at one sequence are a run and its copy under
/// another run's name. The open refused them after it had taken one into a
/// piece, in words that named neither; it names both, the directory as
/// found.
#[test]
fn a_run_copied_under_another_runs_name_is_refused_by_name() {
    let d = scratch("run-copied");
    let mut db = Db::create(&d, inline(buffered())).unwrap();
    ordered_batch(&mut db, 0);
    ordered_batch(&mut db, 1);
    db.crash();
    let runs = begun_runs(&d);
    assert_eq!(runs.len(), 1, "{runs:?}");
    let copy = "direct-00000077.tmp";
    std::fs::copy(d.join(&runs[0]), d.join(copy)).unwrap();
    let before = names(&d, "");
    let e = Db::open(&d, buffered()).err().expect("refused").to_string();
    assert!(e.contains(&runs[0]) && e.contains(copy), "{e}");
    assert_eq!(names(&d, ""), before, "the refusal changed the directory");
    std::fs::remove_file(d.join(copy)).unwrap();
    let db = Db::open(&d, buffered()).unwrap();
    assert!(holds(&db, 0) && holds(&db, 1));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A run says everything before it was synced only where it was. Over
/// frames a reopen replayed, which the open synced, a run says so, and a
/// store that lost them is refused by the run's word. Over a run a failed
/// drain closed, unsynced and in none of the writer's lists, none begins,
/// since the failure is kept and every commit after it
/// refused, and a crash that takes the closed run's tail opens to a prefix
/// of what stood before it.
#[test]
fn a_run_begun_over_something_unsynced_does_not_say_otherwise() {
    // Frames replayed at a reopen; a seal; a run.
    let d = scratch("unchained-reopen");
    let mut db = Db::create(&d, inline(buffered())).unwrap();
    logged_batch(&mut db, 0);
    db.crash();
    let mut db = Db::open(&d, buffered()).unwrap();
    db.hold_seal_landing(true);
    db.seal().unwrap();
    for j in 0..BATCH {
        db.append(&key(2_000 * BATCH + j), &VALUE);
    }
    db.commit().unwrap();
    assert_eq!(db.runs_unsynced().0, Some(true), "the batch opened no run");
    db.crash();
    // The log's frames lost, both of its file's headers kept, the run's
    // file whole.
    for w in names(&d, "wal-") {
        std::fs::OpenOptions::new()
            .write(true)
            .open(d.join(w))
            .unwrap()
            .set_len(8 + 16)
            .unwrap();
    }
    let e = Db::open(&d, inline(buffered()))
        .err()
        .expect("the frames the open synced are gone")
        .to_string();
    assert!(
        e.contains("that began at 2001 says everything before it was synced"),
        "{e}"
    );
    let _ = std::fs::remove_dir_all(&d);

    // A drain that fails at its landing, its run unsynced: one the run's
    // own sync does not answer.
    let d = scratch("unchained-drain");
    let opts = Options {
        drain_syncs_beside: false,
        ..buffered()
    };
    let mut db = Db::create(&d, opts).unwrap();
    ordered_batch(&mut db, 0);
    ordered_batch(&mut db, 1);
    db.fail_next_landing();
    db.flush()
        .expect_err("the landing failed and the flush answered");
    assert_eq!(
        db.runs_unsynced(),
        (None, 1),
        "the run a failed drain closed is nobody's to sync"
    );
    let begun = begun_runs(&d);
    assert_eq!(begun.len(), 1, "premise: one run stands: {begun:?}");
    db.append(&key(2 * BATCH), &VALUE);
    db.commit()
        .expect_err("a commit after a failed drain answered Ok");
    assert_eq!(begun_runs(&d), begun, "a run begun over a failed drain");
    db.crash();
    // The run's unsynced tail lost: its last batch in part.
    let run = d.join(&begun[0]);
    let len = std::fs::metadata(&run).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&run)
        .unwrap()
        .set_len(len - (64 << 10))
        .unwrap();
    let db = Db::open(&d, inline(buffered())).unwrap();
    assert!(holds(&db, 0), "the batch before the cut");
    assert!(!holds(&db, 1), "the cut took the second batch's end");
    assert!(values(&db, &key(2 * BATCH)).is_empty(), "a refused commit");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A landing that fails after its flush was answered on the run's own sync:
/// a settle, which waits for the landing, answers the failure, every call
/// after it does, and the run, whose every commit the flush covered, is
/// there after a crash.
#[test]
fn a_landing_that_fails_after_its_flush_was_answered_is_kept_and_loses_nothing() {
    let d = scratch("answered-landing");
    let mut db = Db::create(&d, buffered()).unwrap();
    ordered_batch(&mut db, 0);
    ordered_batch(&mut db, 1);
    db.fail_next_landing();
    // The segments in place, which the answer waits for, and their landing
    // behind it.
    db.hold_seal_sync(true);
    let _release = db.release_seal_after(std::time::Duration::from_secs(30));
    db.flush().unwrap();
    assert_eq!(db.seal_waits().drains_early, 1, "premise: answered early");
    db.hold_seal_sync(false);
    assert_eq!(db.runs_unsynced(), (None, 0), "the answer covered the run");
    assert!(holds(&db, 0) && holds(&db, 1), "read beside the failure");
    db.settle()
        .expect_err("the landing failed and the settle answered Ok");
    db.flush()
        .expect_err("a flush after the failed landing answered Ok");
    db.append(&key(2 * BATCH), &VALUE);
    db.commit()
        .expect_err("a commit after the failed landing answered Ok");
    db.crash();
    let db = Db::open(&d, inline(buffered())).unwrap();
    assert!(holds(&db, 0) && holds(&db, 1), "the flush was answered Ok");
    assert!(values(&db, &key(2 * BATCH)).is_empty(), "a refused commit");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A run's file from before runs took sequence numbers names no start, and
/// is taken as those were, wherever it stands: a store a release from
/// before was killed over opens with what that release would have found.
/// The note out of a run's superblock page, both its copies (at 2048 and
/// at 3072), as a tear that kept neither sector they are on leaves it.
fn note_lost(d: &Path, id: u64) {
    use std::os::unix::fs::FileExt;
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(run_file(d, id))
        .unwrap();
    f.write_all_at(&[0u8; 512], 2048).unwrap();
    f.write_all_at(&[0u8; 512], 3072).unwrap();
}

/// A run whose note is lost and whose copy stands is placed by the copy:
/// nothing of it is lost.
#[test]
fn a_run_whose_note_is_lost_is_placed_by_its_copy() {
    let d = scratch("note-copy");
    let mut db = Db::create(&d, torn(buffered())).unwrap();
    db.hold_seal_landing(true);
    for b in 0..3 {
        ordered_batch(&mut db, b);
    }
    db.crash();
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(run_file(&d, 0))
            .unwrap();
        f.write_all_at(&[0u8; 512], 2048).unwrap();
    }
    let db = Db::open(&d, inline(buffered())).unwrap();
    for b in 0..3 {
        assert!(holds(&db, b), "batch {b} of a run whose note's copy stands");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A run with no note to read, in a store whose runs take numbers, held
/// nothing a returned sync covered: the note is the file's first bytes,
/// and any sync of the file covered it. Its records stand past where the
/// history ends and are not served, and the file goes; the store goes on
/// from there. (A store from before runs took numbers reads such a run as
/// it stands: `db::store_format`'s
/// `a_run_with_no_note_in_a_version_one_store_is_taken_as_it_stands`.)
#[test]
fn a_run_with_no_note_holds_nothing_a_sync_promised() {
    let d = scratch("noteless");
    let mut db = Db::create(&d, torn(buffered())).unwrap();
    db.hold_seal_landing(true);
    for b in 0..3 {
        ordered_batch(&mut db, b);
    }
    db.crash();
    note_lost(&d, 0);
    let mut db = Db::open(&d, inline(buffered())).unwrap();
    for b in 0..3 {
        assert!(!holds(&db, b), "batch {b} of a run with no note is served");
    }
    assert!(
        begun_runs(&d).is_empty(),
        "the run is still there: {:?}",
        begun_runs(&d)
    );
    for b in 0..3 {
        ordered_batch(&mut db, b);
    }
    db.close().unwrap();
    let db = Db::open(&d, buffered()).unwrap();
    for b in 0..3 {
        assert!(holds(&db, b), "batch {b}, written again, is not there");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The state the tests' file layer found (`tests/power.rs`): the first of
/// two runs cut short, and the second's note torn away with its last
/// commit standing whole. Neither note was synced, so the second run's
/// commit is past a gap in the history, and nothing of it is served
/// beside the first run's prefix.
#[test]
fn a_run_with_no_note_past_a_run_cut_short_is_not_served() {
    let d = scratch("noteless-past");
    let mut db = Db::create(&d, torn(buffered())).unwrap();
    let (n, second) = two_runs(&mut db, &d, 3);
    db.crash();
    let first = run_file(&d, 0);
    let len = std::fs::metadata(&first).unwrap().len();
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(&first)
        .unwrap();
    f.set_len(len - (256 << 10)).unwrap();
    drop(f);
    note_lost(&d, 1);
    let db = Db::open(&d, inline(buffered())).unwrap();
    let kept = (0..n).take_while(|&b| holds(&db, b)).count() as u64;
    assert!(kept > 0 && kept < second, "{kept} kept of {second}");
    for b in kept..n {
        assert!(
            !holds(&db, b),
            "batch {b} is there and batch {kept}, committed before it, is not"
        );
    }
    assert!(begun_runs(&d).is_empty(), "{:?}", begun_runs(&d));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A run with no note that a piece name places is placed by it only where
/// the walk read the run's record section whole: a tear inside the
/// records makes the walk count too few, and a start taken from the name
/// with that count put the run over the next one's sequence, and the open
/// refused two runs at one start where nothing was promised. Such a run is
/// one nothing places, past where the history ends, and the run after it
/// with it.
#[test]
fn a_run_with_no_note_and_its_records_torn_is_not_placed_by_its_name() {
    let d = scratch("noteless-torn");
    let mut db = Db::create(&d, torn(buffered())).unwrap();
    // The first run's seal held between its piece's syncs and its slot,
    // the second run begun behind it.
    db.hold_seal_durable(true);
    let mut n = 0;
    while !run_began(&d, 1) {
        assert!(n < 64, "no second run after {n} batches");
        ordered_batch(&mut db, n);
        n += 1;
    }
    for _ in 0..3 {
        ordered_batch(&mut db, n);
        n += 1;
    }
    wait_for("the first run's piece to link", || {
        names(&d, "")
            .iter()
            .any(|x| x.starts_with("seg-00000000-") || x.starts_with("pcs-00000000-"))
    });
    db.crash();
    let linked: Vec<String> = names(&d, "")
        .into_iter()
        .filter(|x| {
            (x.starts_with("seg-00000000-") || x.starts_with("pcs-00000000-"))
                && x.ends_with(".sup")
        })
        .collect();
    assert!(
        !linked.is_empty(),
        "premise: the first run's close linked its piece: {:?}",
        names(&d, "")
    );
    note_lost(&d, 0);
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(run_file(&d, 0))
            .unwrap();
        f.write_all_at(&[0u8; 512], 64 << 10).unwrap();
    }
    let db = Db::open(&d, inline(buffered())).unwrap();
    let kept = (0..n).take_while(|&b| holds(&db, b)).count() as u64;
    for b in kept..n {
        assert!(
            !holds(&db, b),
            "batch {b} is there and batch {kept}, before it, is not"
        );
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A key of the long batches: its number, then filler past a sector, so
/// that a sector of a run's records can lie wholly inside one key.
fn long_key(i: u64) -> Vec<u8> {
    let mut k = format!("{i:016}").into_bytes();
    k.resize(1500, b'k');
    k
}

const LONG_BATCH: u64 = 100;

/// Long batch `b` appended in key order and committed.
fn long_batch(db: &mut Db, b: u64) {
    for j in 0..LONG_BATCH {
        db.append(&long_key(b * LONG_BATCH + j), &VALUE);
    }
    db.commit().unwrap();
}

/// The state the cipher fuzz set found (seed 19001882): a run closed with
/// nothing of it synced, its piece linked, and a tear that zeroed both
/// sectors its note is on and one sector inside a key, past the synced
/// length, leaving every length the record walk steps by. With no note
/// there is no seed, and so no CRC its markers can be held to: the walk by
/// the records' lengths read the section whole, the piece name placed the
/// run, and the open served a key nobody wrote. A run with no note held
/// nothing a returned sync covered, and is served by nothing.
#[test]
fn a_run_with_no_note_and_a_key_torn_inside_serves_no_key_nobody_wrote() {
    let d = scratch("noteless-key-torn");
    let mut db = Db::create(&d, torn(buffered())).unwrap();
    db.hold_seal_durable(true);
    let mut n = 0;
    while !run_began(&d, 1) {
        assert!(n < 64, "no second run after {n} batches");
        long_batch(&mut db, n);
        n += 1;
    }
    wait_for("the first run's piece to link", || {
        names(&d, "")
            .iter()
            .any(|x| x.starts_with("seg-00000000-") || x.starts_with("pcs-00000000-"))
    });
    db.crash();
    // The piece its close linked is the run's file under a second name, the
    // same inode: whatever the tear did to the one it did to the other.
    let linked: Vec<String> = names(&d, "")
        .into_iter()
        .filter(|x| {
            (x.starts_with("seg-00000000-") || x.starts_with("pcs-00000000-"))
                && x.ends_with(".sup")
        })
        .collect();
    assert!(
        !linked.is_empty(),
        "premise: the run's piece stands linked at the open: {:?}",
        names(&d, "")
    );
    note_lost(&d, 0);
    // A sector of filler alone, inside a key of the run's records.
    let file = std::fs::read(run_file(&d, 0)).unwrap();
    let at = (16usize..file.len() / 512)
        .map(|s| s * 512)
        .find(|&at| file[at..at + 512].iter().all(|&b| b == b'k'))
        .expect("premise: a sector wholly inside a key");
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(run_file(&d, 0))
            .unwrap();
        f.write_all_at(&[0u8; 512], at as u64).unwrap();
    }
    let db = Db::open(&d, inline(buffered())).unwrap();
    let written: std::collections::HashSet<Vec<u8>> = (0..n * LONG_BATCH).map(long_key).collect();
    let mut got: Vec<Vec<u8>> = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        common::kv(&mut |k, v| {
            assert_eq!(v, VALUE, "a value nobody wrote");
            got.push(k.to_vec());
        }),
    )
    .unwrap();
    for k in &got {
        assert!(
            written.contains(k),
            "a key nobody wrote, of {} bytes, {} of them zeros, among {} served",
            k.len(),
            k.iter().filter(|&&b| b == 0).count(),
            got.len()
        );
    }
    // Placed by nothing, the run is not taken under its piece's name
    // either: the name is swept with the file.
    for n in &linked {
        assert!(
            !d.join(n).exists(),
            "{n}: the torn run's piece still stands"
        );
    }
    // What is served is a prefix of whole batches.
    let kept = got.len() as u64 / LONG_BATCH;
    assert_eq!(
        got.len() as u64,
        kept * LONG_BATCH,
        "a batch served in part"
    );
    for (i, k) in got.iter().enumerate() {
        assert_eq!(*k, long_key(i as u64), "served past a batch not served");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The damage beside the power cut of the durable test's run-torn window
/// (`tests/durable.rs`, `the_windows_a_torn_publish_leaves_open_through_the_slot_before`):
/// a run closed and its piece linked, its commits synced, and the whole
/// of its superblock page lost, its note's two sectors with it, which no
/// power cut does to sectors a sync covered. Its markers name the syncs,
/// so the open refuses, by its words, and leaves the directory as it
/// found it, the piece's name included: damage, not absence.
#[test]
fn a_closed_run_whose_synced_note_is_damaged_is_refused() {
    let d = scratch("noteless-closed-synced");
    let mut db = Db::create(&d, torn(buffered())).unwrap();
    db.hold_seal_durable(true);
    let mut n = 0;
    while !run_began(&d, 1) {
        assert!(n < 64, "no second run after {n} batches");
        ordered_batch(&mut db, n);
        db.sync().unwrap();
        n += 1;
    }
    wait_for("the first run's piece to link", || {
        names(&d, "")
            .iter()
            .any(|x| x.starts_with("seg-00000000-") || x.starts_with("pcs-00000000-"))
    });
    db.crash();
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(run_file(&d, 0))
            .unwrap();
        f.write_all_at(&[0u8; 4096], 0).unwrap();
    }
    let before = names(&d, "");
    assert!(
        before
            .iter()
            .any(|x| x.starts_with("seg-00000000-") || x.starts_with("pcs-00000000-")),
        "premise: the piece stands linked: {before:?}"
    );
    let len = std::fs::metadata(run_file(&d, 0)).unwrap().len();
    let e = Db::open(&d, inline(buffered())).err().expect("refused");
    assert!(e.to_string().contains("has no note to read"), "{e}");
    assert_eq!(
        names(&d, ""),
        before,
        "the refused open changed the directory"
    );
    assert_eq!(std::fs::metadata(run_file(&d, 0)).unwrap().len(), len);
    let _ = std::fs::remove_dir_all(&d);
}

/// A run of one commit names no sync in its marker: a sector of its first
/// page says one covered it, written behind the first that returned, and
/// where the run closed before its sync the header of the log file behind it
/// says so. Its note damaged, the open refuses it and leaves the directory
/// as it found it: with the run standing open, closed after the sync,
/// closed before the sync that covered it, and so with the log rotated
/// between the two, past frames behind the run.
#[test]
fn a_run_of_one_synced_commit_whose_note_is_damaged_is_refused() {
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Shape {
        Open,
        Closed,
        Loose,
        Rotated,
    }
    for shape in [Shape::Open, Shape::Closed, Shape::Loose, Shape::Rotated] {
        let loose = matches!(shape, Shape::Loose | Shape::Rotated);
        let d = scratch(&format!("noteless-one-{shape:?}"));
        let mut db = Db::create(&d, torn(buffered())).unwrap();
        db.hold_seal_durable(true);
        ordered_batch(&mut db, 0);
        if !loose {
            db.sync().unwrap();
        }
        if shape != Shape::Open {
            db.seal().unwrap();
            wait_for("the run's piece to link", || {
                names(&d, "")
                    .iter()
                    .any(|x| x.starts_with("seg-00000000-") || x.starts_with("pcs-00000000-"))
            });
        }
        if loose {
            assert_eq!(db.runs_unsynced(), (None, 1), "premise: closed unsynced");
            if shape == Shape::Rotated {
                let log = db.wal_durable().0;
                db.put(b"a", &vec![7u8; 1 << 20]);
                db.commit().unwrap();
                assert_ne!(db.wal_durable().0, log, "premise: the log rotated");
                assert_eq!(db.runs_unsynced(), (None, 1), "premise: unsynced yet");
            }
            db.sync().unwrap();
        }
        db.crash();
        note_lost(&d, 0);
        let before = names(&d, "");
        let len = std::fs::metadata(run_file(&d, 0)).unwrap().len();
        let e = match Db::open(&d, inline(buffered())) {
            Ok(db) => panic!("{shape:?}: opened, the batch held {}", holds(&db, 0)),
            Err(e) => e.to_string(),
        };
        let words = match shape {
            Shape::Loose | Shape::Rotated => "a durable commit is missing",
            _ => "has no note to read",
        };
        assert!(e.contains(words), "{shape:?}: {e}");
        assert_eq!(
            names(&d, ""),
            before,
            "{shape:?}: the refused open changed the directory"
        );
        assert_eq!(std::fs::metadata(run_file(&d, 0)).unwrap().len(), len);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The log's first page, once it says a sync covered a run, says it until
/// the file is done with: the run's note damaged, the open refuses, with
/// the directory as found, where the page's header was laid again after --
/// by a commit no sync covered, whose frames a power cut then took, and by
/// the end of the same `sync` in a store that had been reopened.
#[test]
fn a_synced_run_is_named_by_the_log_past_the_next_write_of_its_header() {
    for committed_after in [true, false] {
        let d = scratch(&format!("noteless-named-{committed_after}"));
        let mut db = Db::create(&d, torn(buffered())).unwrap();
        ordered_batch(&mut db, 0);
        db.close().unwrap();
        let mut db = Db::open(&d, torn(buffered())).unwrap();
        db.hold_seal_durable(true);
        ordered_batch(&mut db, 1);
        let runs = begun_runs(&d);
        assert_eq!(runs.len(), 1, "premise: one run");
        db.seal().unwrap();
        assert_eq!(db.runs_unsynced(), (None, 1), "premise: closed unsynced");
        db.sync().unwrap();
        let log = db.wal_durable().0;
        let headers = std::fs::metadata(&log).unwrap().len();
        if committed_after {
            db.put(b"a", b"unsynced");
            db.commit().unwrap();
            assert!(db.wal_unsynced(), "premise: no sync covered it");
        }
        db.crash();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&log)
            .unwrap()
            .set_len(headers)
            .unwrap();
        let id = runs[0]
            .strip_prefix("direct-")
            .and_then(|n| n.strip_suffix(".tmp"))
            .and_then(|n| n.parse().ok())
            .expect("a run's name");
        note_lost(&d, id);
        let before = files_of(&d);
        let e = match Db::open(&d, inline(buffered())) {
            Ok(db) => panic!(
                "committed after {committed_after}: opened, the synced batch held {}",
                holds(&db, 1)
            ),
            Err(e) => e.to_string(),
        };
        assert!(e.contains("a durable commit is missing"), "{e}");
        assert!(files_of(&d) == before, "the refusal changed the directory");
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A run with no note whose markers name a sync had its note on the
/// device, which has lost it since: the open refuses, and leaves the
/// directory as it found it.
#[test]
fn a_run_whose_note_a_sync_covered_and_is_gone_is_refused() {
    let d = scratch("noteless-synced");
    let mut db = Db::create(&d, torn(buffered())).unwrap();
    db.hold_seal_landing(true);
    ordered_batch(&mut db, 0);
    db.sync().unwrap();
    for b in 1..3 {
        ordered_batch(&mut db, b);
    }
    db.crash();
    note_lost(&d, 0);
    let before = names(&d, "");
    let len = std::fs::metadata(run_file(&d, 0)).unwrap().len();
    let e = Db::open(&d, inline(buffered())).err().expect("refused");
    assert!(e.to_string().contains("has no note to read"), "{e}");
    assert_eq!(
        names(&d, ""),
        before,
        "the refused open changed the directory"
    );
    assert_eq!(std::fs::metadata(run_file(&d, 0)).unwrap().len(), len);
    let _ = std::fs::remove_dir_all(&d);
}

/// The store's greatest key at an open is the greatest the replay
/// applied, kept as the records go by, and a checked build holds it to a
/// walk of the replayed table. A delete makes an entry as a put does, so
/// a replayed delete above every key written is the greatest key: the
/// input on which keeping only the puts' keys and walking the table
/// disagree.
#[test]
fn a_replayed_delete_above_every_put_is_the_greatest_key() {
    let d = scratch("replayed-delete");
    let mut db = Db::create(&d, buffered()).unwrap();
    for i in [40u64, 10, 30] {
        db.put(&key(i), b"put");
    }
    db.commit().unwrap();
    db.delete(&key(90));
    db.delete(&key(20));
    db.commit().unwrap();
    db.crash();
    let mut db = Db::open(&d, inline(buffered())).unwrap();
    assert_eq!(values(&db, &key(40)), vec![b"put".to_vec()]);
    assert!(values(&db, &key(90)).is_empty());
    // A key between the puts' greatest and the delete's is not above the
    // store's greatest, and is written as any other.
    db.append(&key(50), b"after");
    db.commit().unwrap();
    assert_eq!(values(&db, &key(50)), vec![b"after".to_vec()]);
    db.crash();
    let db = Db::open(&d, inline(buffered())).unwrap();
    assert_eq!(values(&db, &key(50)), vec![b"after".to_vec()]);
    assert_eq!(values(&db, &key(40)), vec![b"put".to_vec()]);
    db.crash();
    let _ = std::fs::remove_dir_all(&d);
}

/// The files of the store at `from`, copied to a fresh directory: the
/// same state, for another open to start from.
fn copy_of(from: &Path, name: &str) -> PathBuf {
    let to = scratch(name);
    common::copy_dir(from, &to);
    to
}

/// The store's one segment file: its name and its bytes.
fn one_segment(d: &Path, what: &str) -> (String, Vec<u8>) {
    let segs = common::seg_names(d);
    assert_eq!(segs.len(), 1, "{what}: one segment, of {segs:?}");
    let bytes = std::fs::read(d.join(&segs[0])).unwrap();
    (segs[0].clone(), bytes)
}

/// An open makes a piece of a run where the run lies: the file the killed
/// writer left is finished as its close would have finished it, and
/// linked under the piece's name. So the piece is that file, by its inode,
/// and it is byte for byte the segment the same commits closed cleanly
/// make, but for the second it was finished in. The open used to parse
/// every record out of the run's file and write it into a new one, which
/// was most of the open of a killed store whose load arrived in order.
#[test]
fn a_run_an_open_takes_is_finished_where_it_lies() {
    use std::os::unix::fs::MetadataExt;
    for sync in [SyncPolicy::EveryN(u32::MAX), SyncPolicy::Always] {
        let opts = || Options {
            sync,
            // One seed for the run finished at the open and the one the
            // close finishes, which are compared byte for byte.
            hash_seed: Some([1, 2]),
            ..common::options()
        };
        let tag = format!("{sync:?}").replace(['(', ')'], "-");
        let write = |d: &Path| {
            let mut db = Db::create(d, opts()).unwrap();
            for b in 0..3 {
                ordered_batch(&mut db, b);
            }
            // An empty value and a long key, which the record lays out
            // otherwise than the batches' sixteen bytes and a hundred.
            db.append(&key(3 * BATCH), b"");
            let long = format!("{:016}{:048}", 3 * BATCH + 1, 0);
            db.append(long.as_bytes(), &VALUE[..7]);
            db.commit().unwrap();
            db
        };

        let killed = scratch(&format!("inplace-killed-{tag}"));
        write(&killed).crash();
        let run = run_file(&killed, 0);
        let inode = std::fs::metadata(&run).unwrap().ino();
        let left = std::fs::metadata(&run).unwrap().len();
        let db = Db::open(&killed, inline(opts())).unwrap();
        for b in 0..3 {
            assert!(holds(&db, b), "{sync:?}: batch {b} of the run");
        }
        assert_eq!(values(&db, &key(3 * BATCH)), vec![Vec::<u8>::new()]);
        let long = format!("{:016}{:048}", 3 * BATCH + 1, 0);
        assert_eq!(values(&db, long.as_bytes()), vec![VALUE[..7].to_vec()]);
        db.crash();
        let (name, taken) = one_segment(&killed, "the killed store");
        assert!(begun_runs(&killed).is_empty(), "the run's name stayed");
        assert_eq!(
            std::fs::metadata(killed.join(&name)).unwrap().ino(),
            inode,
            "{sync:?}: the piece is another file than the run's"
        );
        assert!(
            taken.len() as u64 > left,
            "{sync:?}: nothing was written behind the run's records"
        );

        let closed = scratch(&format!("inplace-closed-{tag}"));
        write(&closed).close().unwrap();
        let (_, made) = one_segment(&closed, "the closed store");
        assert_eq!(taken.len(), made.len(), "{sync:?}: the two files' lengths");
        // The same bytes but what each life drew: the clock, the run's
        // seed and the CRCs its markers take from it, and past the records
        // the checksum row's words over those markers.
        let (a, b) = (
            common::without_the_draws(&taken),
            common::without_the_draws(&made),
        );
        assert_eq!(a.len(), b.len(), "{sync:?}: the two files' lengths");
        let recs_end =
            4096 + 192 + u64::from_le_bytes(a[4096 + 96..4096 + 104].try_into().unwrap()) as usize;
        let diffs: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
        assert!(
            diffs.iter().all(|&i| i >= recs_end) && diffs.len() <= 64,
            "{sync:?}: a run finished at an open is not the segment its close makes: {} bytes differ, the first at {:?}, the records ending at {recs_end}",
            diffs.len(),
            diffs.first()
        );
        let _ = std::fs::remove_dir_all(&killed);
        let _ = std::fs::remove_dir_all(&closed);
    }
}

/// The open that finishes a run's file is itself an open a crash may
/// take, and the file is no longer the one the writer left once it has
/// begun: the index half written behind the records, the file whole and
/// under no other name, the file linked under the piece's name with no
/// manifest naming it (which the open sweeps with the orphans before it
/// takes a run), and the piece named with the run's range not yet noted. Each is built from the store a writer left and the store the
/// open made of it, and the open after it finds the same store: every
/// batch of the run, the frames behind it at their numbers, and the same
/// piece, the run's own file cut back to its last commit and finished
/// again -- or, once a manifest names it, not touched at all. And it tells
/// as many bytes of the log as the first, whatever stands behind the
/// run's last commit.
#[test]
fn an_open_cut_short_in_a_runs_finish_is_made_again() {
    let opts = || Options {
        seal_bytes: 1 << 30,
        // One seed for every finish of the run, which are compared byte
        // for byte.
        hash_seed: Some([1, 2]),
        ..buffered()
    };
    let left = scratch("refinish-left");
    {
        let mut db = Db::create(&left, opts()).unwrap();
        db.hold_seal_landing(true);
        for b in 1..4 {
            ordered_batch(&mut db, b);
        }
        // Frames behind the run: an update, which closes it, and a key
        // above the store's greatest in the same log.
        db.put(&key(BATCH + 7), b"behind the run");
        db.commit().unwrap();
        db.put(&key(5), b"the last commit");
        db.commit().unwrap();
        db.crash();
    }
    let raw = std::fs::read(run_file(&left, 0)).unwrap();
    let check = |db: &Db, what: &str| {
        for b in 2..4 {
            assert!(holds(db, b), "{what}: batch {b} of the run");
        }
        assert_eq!(
            values(db, &key(BATCH + 7)),
            vec![b"behind the run".to_vec()],
            "{what}: the update behind the run"
        );
        assert_eq!(
            values(db, &key(BATCH + 8)),
            vec![VALUE.to_vec()],
            "{what}: the key beside the update"
        );
        assert_eq!(
            values(db, &key(5)),
            vec![b"the last commit".to_vec()],
            "{what}: the last commit"
        );
    };

    // The open nothing cut short, for what it makes.
    let made = copy_of(&left, "refinish-made");
    let db = Db::open(&made, inline(opts())).unwrap();
    check(&db, "the open that finished");
    let walked = db.stats().open_replayed_log_bytes;
    assert!(
        walked > raw.len() as u64,
        "the run and the frames behind it"
    );
    db.crash();
    let (name, piece) = one_segment(&made, "the open that finished");
    assert!(piece.len() > raw.len(), "an index behind the records");
    // Where a run's records begin: past the superblock region and the
    // key section's header.
    const RECORDS: usize = 4096 + 192;
    assert!(piece[RECORDS..raw.len()] == raw[RECORDS..], "the records");
    let index = piece.len() - raw.len();

    // The run's file as each crash before the manifest leaves it, and
    // whether the piece's name is linked to it. The last two are a
    // writer's leavings and not an open's: bytes that are no record, more
    // of them than the index is long, and a batch of whole records with
    // no marker behind it -- the first batch's again, which is a third of
    // the stream less its marker.
    let mut junk = raw.clone();
    junk.extend(std::iter::repeat_n(0xa5u8, 3 * index));
    let batch = (raw.len() - RECORDS) / 3 - 24;
    let mut unmarked = raw.clone();
    unmarked.extend_from_slice(&raw[RECORDS..RECORDS + batch]);
    let windows: [(&str, Vec<u8>, bool); 5] = [
        (
            "half an index",
            piece[..raw.len() + index / 2].to_vec(),
            false,
        ),
        ("finished and not linked", piece.clone(), false),
        ("linked and not named", piece.clone(), true),
        ("a tail longer than the index", junk, false),
        ("a batch with no marker", unmarked, false),
    ];
    for (what, file, linked) in windows {
        let d = copy_of(&left, &format!("refinish-{}", what.replace(' ', "-")));
        std::fs::write(run_file(&d, 0), &file).unwrap();
        if linked {
            std::fs::hard_link(run_file(&d, 0), d.join(&name)).unwrap();
        }
        let db = Db::open(&d, inline(opts())).unwrap();
        check(&db, what);
        assert_eq!(
            db.stats().open_replayed_log_bytes,
            walked,
            "{what}: bytes behind the last commit told as the log's"
        );
        db.crash();
        let (again, bytes) = one_segment(&d, what);
        assert_eq!(again, name, "{what}: the piece's name");
        assert!(
            common::without_the_clock(&bytes) == common::without_the_clock(&piece),
            "{what}: the piece made again is not the piece ({} bytes, {})",
            bytes.len(),
            piece.len()
        );
        assert!(begun_runs(&d).is_empty(), "{what}: the run's name");
        assert_eq!(names(&d, "cov-").len(), 1, "{what}: the run's range");
        let _ = std::fs::remove_dir_all(&d);
    }

    // Named, and the range not noted: the temp name is a second name of
    // the piece. The open counts the run's records for the note and
    // writes nothing into a file a manifest names.
    let d = copy_of(&made, "refinish-named");
    for n in names(&d, "cov-") {
        std::fs::remove_file(d.join(n)).unwrap();
    }
    std::fs::hard_link(d.join(&name), run_file(&d, 0)).unwrap();
    let db = Db::open(&d, inline(opts())).unwrap();
    check(&db, "named and not noted");
    db.crash();
    let (again, bytes) = one_segment(&d, "named and not noted");
    assert_eq!(again, name);
    assert!(
        bytes == piece,
        "a file the manifest names was written again"
    );
    assert!(begun_runs(&d).is_empty(), "the run's second name");
    assert_eq!(names(&d, "cov-").len(), 1, "the run's range, noted");
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&made);
    let _ = std::fs::remove_dir_all(&left);
}

// ------------------------------------------------------------- the oracle --

/// The stream the oracle's writer commits: a function of a seed and of the
/// commits before, so that the parent makes the same stream again and asks
/// which prefix of it the reopened store is. Runs of ordered ingest, writes
/// into the log over the keys already there, a batch that begins as a run
/// and ends in the log, and seals between them, so that a store is killed
/// with runs open, runs closed and unsealed, runs landed, and frames on
/// every side of them.
#[cfg(target_os = "linux")]
struct Stream {
    rng: u64,
    /// Keys `0..next` have been written; the next run starts here.
    next: u64,
}

#[cfg(target_os = "linux")]
enum Op {
    Append(Vec<u8>, Vec<u8>),
    Put(Vec<u8>, Vec<u8>),
    Delete(Vec<u8>),
}

#[cfg(target_os = "linux")]
impl Stream {
    fn new(seed: u64) -> Stream {
        Stream {
            rng: seed | 1,
            next: 0,
        }
    }

    fn draw(&mut self, n: u64) -> u64 {
        self.rng = self
            .rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.rng >> 33) % n
    }

    fn value(&mut self, commit: u64, j: u64) -> Vec<u8> {
        let mut v = format!("c{commit}-{j}-").into_bytes();
        let pad = 40 + self.draw(80) as usize;
        v.resize(v.len() + pad, b'.');
        v
    }

    fn ordered(&mut self, commit: u64, ops: &mut Vec<Op>) {
        let n = 1 + self.draw(300);
        for j in 0..n {
            let v = self.value(commit, j);
            ops.push(Op::Append(key(self.next + j), v));
        }
        self.next += n;
    }

    fn logged(&mut self, commit: u64, ops: &mut Vec<Op>) {
        if self.next == 0 {
            return self.ordered(commit, ops);
        }
        for j in 0..1 + self.draw(8) {
            let k = key(self.draw(self.next));
            let v = self.value(commit, 1000 + j);
            ops.push(match self.draw(5) {
                0 => Op::Delete(k),
                1 => Op::Append(k, v),
                _ => Op::Put(k, v),
            });
        }
    }

    /// Commit `commit`'s writes, and whether a seal follows it.
    fn commit(&mut self, commit: u64) -> (Vec<Op>, bool) {
        let mut ops = Vec::new();
        match self.draw(10) {
            0..=4 => self.ordered(commit, &mut ops),
            5..=7 => self.logged(commit, &mut ops),
            8 => {
                // A run's batch that ends in the log: the run's committed
                // records close as a segment and the batch's own go to the
                // log behind them.
                self.ordered(commit, &mut ops);
                self.logged(commit, &mut ops);
            }
            _ => {
                self.logged(commit, &mut ops);
                return (ops, true);
            }
        }
        (ops, false)
    }
}

#[cfg(target_os = "linux")]
type Model = std::collections::BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

#[cfg(target_os = "linux")]
fn apply(m: &mut Model, ops: &[Op]) {
    for op in ops {
        match op {
            Op::Append(k, v) => m.entry(k.clone()).or_default().push(v.clone()),
            Op::Put(k, v) => {
                m.insert(k.clone(), vec![v.clone()]);
            }
            Op::Delete(k) => {
                m.remove(k);
            }
        }
    }
}

#[cfg(target_os = "linux")]
const ORACLE_ENV: &str = "SUPDB_RUNLOG_CHILD";
#[cfg(target_os = "linux")]
const ORACLE_TEST: &str = "a_torn_store_is_a_prefix_of_what_was_committed";

#[cfg(target_os = "linux")]
fn oracle_options(sync: SyncPolicy) -> Options {
    Options {
        sync,
        // Small seals: a run closes, a table seals and a merge starts
        // every few commits.
        seal_bytes: 96 << 10,
        ..common::options()
    }
}

/// The oracle's policy by its name in a child's spec: `explicit` holds the
/// log in the process to the engine's cap, and `explicit-small` to a
/// quarter of a seal's bytes, so that it spills between its seals;
/// `every8` syncs every eighth commit, with no run of ordered ingest.
#[cfg(target_os = "linux")]
fn oracle_policy(name: &str) -> Options {
    match name {
        "always" => oracle_options(SyncPolicy::Always),
        "explicit" => oracle_options(SyncPolicy::Explicit),
        "explicit-small" => Options {
            wal_hold_bytes: 24 << 10,
            ..oracle_options(SyncPolicy::Explicit)
        },
        // Every write through the log, so that the engine's trace of the
        // log's fdatasyncs is a trace of every sync a commit is behind.
        "every8" => Options {
            direct_ingest: false,
            ..oracle_options(SyncPolicy::EveryN(8))
        },
        _ => oracle_options(SyncPolicy::EveryN(u32::MAX)),
    }
}

/// Where nothing of the store's logs is behind a sync -- the live file,
/// a file a rotation left loose, a new file's directory entry, the run in
/// progress, a run that closed loose, a run's name -- the length of every
/// log file, the WAL's and each run's under its temp name: what a machine's
/// crash keeps of each at least, since a sync covered it. The live WAL's
/// is the bytes its last sync covered, past which it may hold pre-written
/// zeros. `None` where anything is unsynced.
#[cfg(target_os = "linux")]
fn floors(db: &Db, d: &Path) -> Option<String> {
    let (run, loose) = db.runs_unsynced();
    let (name, names_) = db.run_names_unsynced();
    // A new file's entry owed alone, with nothing in the file, owes no
    // commit: a crash that takes the name takes an empty log.
    let (frames, loose_logs, entry, empty) = db.wal_owed();
    if frames
        || loose_logs != 0
        || (entry && !empty)
        || run == Some(true)
        || loose != 0
        || name == Some(true)
        || names_ != 0
    {
        return None;
    }
    let (live, synced, _) = db.wal_durable();
    let live = live.file_name()?.to_string_lossy().into_owned();
    let mut out = String::new();
    for n in names(d, "wal-").into_iter().chain(begun_runs(d)) {
        let len = if n == live {
            synced
        } else {
            match std::fs::metadata(d.join(&n)) {
                Ok(m) => m.len(),
                Err(_) => continue,
            }
        };
        out.push_str(&format!(" {n}={len}"));
    }
    Some(out)
}

/// The oracle's writer: the stream committed without end, each commit
/// acknowledged on stdout. Killed from outside; never returns. Where its
/// commits are behind a sync, it says so, with the length of each log file
/// the sync covered (`floors`): after a promise under a holding policy, and
/// under `every8` after every commit that leaves nothing unsynced.
#[cfg(target_os = "linux")]
fn oracle_child(spec: &str) -> ! {
    use std::io::Write;
    let (seed, rest) = spec.split_once(':').unwrap();
    let (sync, rest) = rest.split_once(':').unwrap();
    let (park, d) = rest.split_once(':').unwrap();
    // The commit to stop at, where a round tears to what was synced: the
    // writer waits there to be killed, so that no sync it made goes
    // unsaid. None, it runs until it is killed, wherever it is.
    let park: Option<u64> = park.parse().ok().filter(|&n| n > 0);
    let opts = oracle_policy(sync);
    let sync = opts.sync;
    let mut db = Db::create(Path::new(d), opts).unwrap();
    // The log's fdatasyncs as they were issued and returned, recorded at
    // the call (`Db::traced_log_syncs`), not from the engine's word for
    // them.
    if park.is_some() {
        let _ = Db::trace_dir_io(Path::new(d), true);
    }
    // Whether the record gained an fdatasync of a live file since `seen`:
    // the last step of every sync that covers every commit before it
    // (`Db::sync_wal`).
    let mut seen = 0usize;
    let mut synced_live = |_: &Db, lives: &[PathBuf]| -> bool {
        let t: Vec<(PathBuf, Option<u64>)> = Db::traced_log_syncs(Path::new(d))
            .into_iter()
            .map(|(p, l)| (p, Some(l)))
            .collect();
        let new = t[seen.min(t.len())..]
            .iter()
            .any(|(p, l)| l.is_some() && lives.contains(p));
        seen = t.len();
        new
    };
    let mut s = Stream::new(seed.parse().unwrap());
    // A generator of its own for the syncs a holding policy is given, so
    // that the stream is the one the parent makes again.
    let mut promise = Stream::new(seed.parse::<u64>().unwrap() ^ 0x5CA1_AB1E);
    let out = std::io::stdout();
    for i in 0.. {
        let (ops, seal) = s.commit(i);
        for op in &ops {
            match op {
                Op::Append(k, v) => db.append(k, v),
                Op::Put(k, v) => db.put(k, v),
                Op::Delete(k) => db.delete(k),
            }
        }
        let live = db.wal_durable().0;
        db.commit().unwrap();
        // Only where every write goes through the log: a commit that opens
        // or extends a run syncs the log behind the run, not the run's batch.
        let traced = park.is_some() && matches!(sync, SyncPolicy::EveryN(8));
        let covered = traced && synced_live(&db, &[live.clone(), db.wal_durable().0]);
        let mut synced_now = covered;
        if matches!(sync, SyncPolicy::Always) {
            // What a commit under this policy acknowledges is everything
            // so far, on whatever path the stream took to it: no run's
            // file with a commit unsynced, and no run's temp name that a
            // crash could take.
            let (run, loose) = db.runs_unsynced();
            let (name, names) = db.run_names_unsynced();
            if run == Some(true) || loose != 0 || name == Some(true) || names != 0 {
                let mut o = out.lock();
                writeln!(
                    o,
                    "commit {i} left unsynced: run {run:?}, loose runs {loose}, \
                     the run's name {name:?}, loose runs' names {names}"
                )
                .unwrap();
                o.flush().unwrap();
                std::process::exit(1);
            }
        }
        let mut o = out.lock();
        writeln!(o, "{i}").unwrap();
        o.flush().unwrap();
        drop(o);
        // Commit `i` and every one before it behind a sync, the policy's at
        // the commit or one the seal after it made, read off the trace: said
        // with no file, the files' lengths are the park's to say.
        if covered {
            let mut o = out.lock();
            writeln!(o, "floor {i} end").unwrap();
            o.flush().unwrap();
        }
        if seal {
            let live = db.wal_durable().0;
            db.seal().unwrap();
            if traced && synced_live(&db, &[live, db.wal_durable().0]) {
                synced_now = true;
                let mut o = out.lock();
                writeln!(o, "floor {i} end").unwrap();
                o.flush().unwrap();
            }
        }
        if matches!(sync, SyncPolicy::Explicit) {
            // Nothing is promised at a commit under this policy, and
            // everything so far at a sync or a flush: one commit in six
            // or so, acknowledged once it has returned.
            let pick = promise.draw(12);
            let r_was_sync = pick == 0;
            let asked = match pick {
                0 => Some(db.sync()),
                1 => Some(db.flush()),
                _ => None,
            };
            if let Some(r) = asked {
                r.unwrap();
                // With what the log's holding has come to, for the parent
                // to hold the rounds to having dropped and spilled.
                let h = db.wal_held();
                let mut o = out.lock();
                writeln!(o, "promised {i} {} {}", h.dropped, h.spilled).unwrap();
                // And what of each log file the promise put behind a sync.
                // A flush's promise is its seal's, in segments a manifest on
                // the device names: no log file need hold any of it, and
                // what the log still holds is covered.
                let f = if r_was_sync {
                    floors(&db, Path::new(d))
                } else {
                    Some(String::new())
                };
                match f {
                    Some(f) => writeln!(o, "floor {i}{f} end").unwrap(),
                    None => {
                        writeln!(
                            o,
                            "commit {i} left unsynced by its sync: log {:?} runs {:?} \
                             names {:?}",
                            db.wal_owed(),
                            db.runs_unsynced(),
                            db.run_names_unsynced(),
                        )
                        .unwrap();
                        o.flush().unwrap();
                        std::process::exit(1);
                    }
                }
                o.flush().unwrap();
            }
        }
        // Stopped at the chosen commit, or under a traced policy at the
        // first after it that synced nothing, so that the log holds bytes
        // past its last sync for a tear to take.
        if park.is_some_and(|p| i >= p) && !synced_now {
            // Every log file's length its last fdatasync covered, from the
            // record of the calls, and then a wait for the kill.
            let mut most = std::collections::BTreeMap::<String, u64>::new();
            for (p, l) in Db::traced_log_syncs(Path::new(d)) {
                if let (Some(n), l) = (p.file_name(), l) {
                    let e = most.entry(n.to_string_lossy().into_owned()).or_default();
                    *e = (*e).max(l);
                }
            }
            let mut o = out.lock();
            write!(o, "parked {i}").unwrap();
            for (n, l) in most {
                write!(o, " {n}={l}").unwrap();
            }
            writeln!(o, " end").unwrap();
            o.flush().unwrap();
            drop(o);
            // Parked until the parent's kill ends the process: nothing
            // here waits on a time.
            loop {
                std::thread::park();
            }
        }
    }
    unreachable!()
}

/// What a machine's crash may do to the files of a store whose writer
/// synced nothing at its commits: every log -- the WAL's files, and each
/// run not yet a named segment -- cut back to some length, since nothing
/// promised the device any of it, and a run's file gone altogether, since
/// nothing promised its name either. A run's temp name that shares its
/// file with a finished segment is left alone: that file was synced whole
/// before anything named it. What the choices were comes back for a
/// failure's message.
#[cfg(target_os = "linux")]
fn tear(d: &Path, rng: &mut Stream) -> Vec<String> {
    use std::os::unix::fs::MetadataExt;
    let mut did = Vec::new();
    for name in names(d, "wal-").into_iter().chain(begun_runs(d)) {
        let p = d.join(&name);
        let md = std::fs::metadata(&p).unwrap();
        let run = name.starts_with("direct-");
        if run && md.nlink() > 1 {
            continue;
        }
        match rng.draw(if run { 5 } else { 4 }) {
            0 | 1 => {}
            4 => {
                std::fs::remove_file(&p).unwrap();
                did.push(format!("{name} gone"));
            }
            _ => {
                let to = rng.draw(md.len() + 1);
                let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
                f.set_len(to).unwrap();
                did.push(format!("{name} cut from {} to {to}", md.len()));
            }
        }
    }
    did
}

/// A writer's `<commit> <name>=<len> ...` line, read.
#[cfg(target_os = "linux")]
fn said_files(rest: &str) -> (u64, std::collections::BTreeMap<String, u64>) {
    let mut w = rest.split(' ');
    let at: u64 = w.next().unwrap().parse().unwrap();
    let files = w
        .filter(|x| !x.is_empty())
        .map(|x| {
            let (n, len) = x.split_once('=').unwrap();
            (n.to_string(), len.parse().unwrap())
        })
        .collect();
    (at, files)
}

/// `tear`, held to what a sync covered: a log file the writer last said
/// was synced to `floor[name]` bytes is cut to no fewer, since what a sync
/// covered is on the device, and one it said nothing of is torn as `tear`
/// tears it. With `harsh`, every file is cut to exactly what a sync
/// covered, and one no sync covered to nothing: the most a device that
/// kept its syncs may take. With `below`, the newest log file the floor
/// names is cut under its floor instead: the self-check, a state no device
/// that kept its syncs leaves.
#[cfg(target_os = "linux")]
fn tear_above(
    d: &Path,
    rng: &mut Stream,
    floor: &std::collections::BTreeMap<String, u64>,
    below: bool,
    harsh: bool,
) -> Vec<String> {
    use std::os::unix::fs::MetadataExt;
    let victim = below
        .then(|| {
            floor
                .iter()
                .filter(|(n, &f)| n.starts_with("wal-") && f > 0)
                .map(|(n, _)| n.clone())
                .max()
        })
        .flatten();
    let mut did = Vec::new();
    for name in names(d, "wal-").into_iter().chain(begun_runs(d)) {
        let p = d.join(&name);
        let md = std::fs::metadata(&p).unwrap();
        let run = name.starts_with("direct-");
        if run && md.nlink() > 1 {
            continue;
        }
        let cut = |to: u64| {
            let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            f.set_len(to).unwrap();
        };
        match floor.get(&name).copied() {
            Some(f) if victim.as_ref() == Some(&name) => {
                let to = rng.draw(f);
                cut(to);
                did.push(format!(
                    "{name} cut from {} to {to}, under its floor {f}",
                    md.len()
                ));
            }
            Some(f) if harsh && f < md.len() => {
                cut(f);
                did.push(format!("{name} cut from {} to its floor {f}", md.len()));
            }
            None if harsh => {
                cut(0);
                did.push(format!("{name} cut from {} to its floor 0", md.len()));
            }
            Some(_) if harsh => {}
            Some(f) => {
                assert!(
                    f <= md.len(),
                    "{name} holds {} bytes, fewer than a sync covered, {f}",
                    md.len()
                );
                if rng.draw(3) != 0 {
                    let to = f + rng.draw(md.len() - f + 1);
                    cut(to);
                    did.push(format!("{name} cut from {} to {to}, floor {f}", md.len()));
                }
            }
            None => match rng.draw(if run { 5 } else { 4 }) {
                0 | 1 => {}
                4 => {
                    std::fs::remove_file(&p).unwrap();
                    did.push(format!("{name} gone"));
                }
                _ => {
                    let to = rng.draw(md.len() + 1);
                    cut(to);
                    did.push(format!("{name} cut from {} to {to}", md.len()));
                }
            },
        }
    }
    did
}

/// The property the tests above hold one state at a time, held over
/// whatever states a killed writer leaves: the store that reopens is the
/// stream's first `p` commits for some `p`, every key with its values in
/// their order and no key beyond them. With nothing torn, `p` is every
/// commit acknowledged, under either policy -- a process's death takes
/// nothing. With the logs torn as a machine's crash may tear them under a
/// policy that syncs no commit, `p` is anything, and it is still a prefix.
#[cfg(target_os = "linux")]
#[test]
fn a_torn_store_is_a_prefix_of_what_was_committed() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    if let Ok(spec) = std::env::var(ORACLE_ENV) {
        oracle_child(&spec);
    }
    let exe = std::env::current_exe().unwrap();
    let mut pick = Stream::new(0x0BAD_5EED);
    // Over the rounds that hold their log: the most a writer said it had
    // dropped unwritten and written at a spill, the rounds whose store
    // reopened short of the last commit, and the rounds with a promise.
    let (mut dropped, mut spilled, mut short, mut promises) = (0u64, 0u64, 0, 0);
    // Over the rounds under `every8`: the most commits a store torn above
    // its floors lost, and the self-check rounds that saw a loss.
    let (mut lost_most, mut checks_lost, mut to_floor) = (0u64, 0, 0);
    for round in 0..54u64 {
        let seed = 1000 + round;
        // One round in four under a policy that syncs every commit, and
        // one in four of the others with nothing torn: those lose nothing.
        // Then twelve under the policy that holds its log in the process
        // (`SyncPolicy::Explicit`), killed and not torn: what a kill takes
        // there is what a machine's crash takes, the commits no sync or
        // flush had promised, and what was promised is on the device. Six
        // more of those torn as a machine's crash may tear them, each log
        // file no shorter than the last promise synced it to. Then eight
        // under `EveryN(8)`, torn the same way, whose store is short of
        // its last commit by seven at most; and four of those torn under
        // the floor, the self-check, one of which at least must see a loss.
        let explicit = (24..42).contains(&round);
        let every8 = round >= 42;
        let below = round >= 50;
        let always = round < 24 && round % 4 == 3;
        let torn = (round < 24 && !always && round % 4 != 0) || round >= 36;
        let floored = round >= 36;
        // Half the every8 rounds torn as hard as a device that kept its
        // syncs may tear them.
        let harsh = every8 && !below && round % 2 == 0;
        let d = scratch(&format!("oracle-{round}"));
        let sync = match (explicit, always) {
            _ if every8 => "every8",
            (true, _) if round % 2 == 0 => "explicit",
            (true, _) => "explicit-small",
            (_, true) => "always",
            _ => "never",
        };
        // Spawned beside the other tests' open stores. A child holds a copy
        // of each one's `LOCK` from its fork to its exec, which a store's
        // close gives up for every copy (`tests/lock.rs`); the tests here
        // were kept apart from these spawns by a lock of their own while
        // it did not, and that lock would hide the close's going back.
        let want = 20 + pick.draw(if always { 60 } else { 400 });
        let park = if floored { want } else { 0 };
        let mut c = Command::new(&exe)
            .args(["--exact", ORACLE_TEST, "--nocapture", "--test-threads=1"])
            .env(ORACLE_ENV, format!("{seed}:{sync}:{park}:{}", d.display()))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(c.stdout.take().unwrap()).lines();
        let mut last: Option<u64> = None;
        let mut promised: Option<u64> = None;
        // The last floor the writer said, whole: the commit it is after and
        // each log file's synced length.
        let mut floor: Option<(u64, std::collections::BTreeMap<String, u64>)> = None;
        // What the parked writer said its trace holds: each log file's
        // length its last fdatasync covered.
        let parked = std::cell::RefCell::new(None::<std::collections::BTreeMap<String, u64>>);
        let mut acked = 0;
        let mut said = String::new();
        let mut heard = |l: &str, last: &mut Option<u64>| {
            if let Ok(n) = l.trim().parse::<u64>() {
                *last = Some(n);
                true
            } else if let Some(rest) = l
                .strip_prefix("floor ")
                .and_then(|r| r.strip_suffix(" end"))
            {
                let (at, files) = said_files(rest);
                // A floor that names no file says only how far the syncs
                // reach; the files the last one named stand.
                let files = match (&floor, files.is_empty()) {
                    (Some((_, f)), true) => f.clone(),
                    _ => files,
                };
                floor = Some((at, files));
                false
            } else if let Some(rest) = l
                .strip_prefix("parked ")
                .and_then(|r| r.strip_suffix(" end"))
            {
                *parked.borrow_mut() = Some(said_files(rest).1);
                false
            } else {
                if let Some(rest) = l.strip_prefix("promised ") {
                    let n: Vec<u64> = rest.split(' ').filter_map(|w| w.parse().ok()).collect();
                    if let [at, d, sp] = n[..] {
                        promised = Some(at);
                        dropped = dropped.max(d);
                        spilled = spilled.max(sp);
                    }
                }
                false
            }
        };
        while acked < want || (floored && parked.borrow().is_none()) {
            match lines.next() {
                Some(Ok(l)) => {
                    if heard(&l, &mut last) {
                        acked += 1;
                    } else if l.starts_with("commit ") {
                        said = l;
                    }
                }
                _ => panic!("round {round}: the writer ended before {want} commits: {said}"),
            }
        }
        c.kill().unwrap();
        let _ = c.wait();
        for l in lines.map_while(Result::ok) {
            heard(&l, &mut last);
        }
        let last = last.expect("no commit acknowledged");
        // The files' floors: the last promise's, raised to what the parked
        // writer's trace says each log file's last fdatasync covered.
        let floor_at = floor.as_ref().map(|f| f.0);
        let mut files = floor.map(|f| f.1).unwrap_or_default();
        for (n, l) in parked.take().iter().flatten() {
            let e = files.entry(n.clone()).or_default();
            *e = (*e).max(*l);
        }
        let did = if floored {
            tear_above(&d, &mut pick, &files, below, harsh)
        } else if torn {
            tear(&d, &mut pick)
        } else {
            Vec::new()
        };
        let what = format!(
            "round {round}, seed {seed}, {sync}, last acknowledged {last}, promised \
             {promised:?}, synced through {floor_at:?}, torn: {did:?}, store {}",
            d.display()
        );
        if every8 {
            // The policy's bound: the eighth commit after a sync is a sync
            // itself, so at most seven stand past the last one, which the
            // writer, stopped after a commit's every line, said exactly.
            let at = floor_at.unwrap_or_else(|| panic!("{what}: no commit was synced"));
            assert!(
                last - at <= 7,
                "{what}: {} commits after the last sync, past the policy's seven",
                last - at
            );
        }

        let reopened = if explicit || every8 { sync } else { "never" };
        let db = match Db::open(&d, oracle_policy(reopened)) {
            Ok(db) => db,
            // A store torn under what its syncs covered may be one the
            // open refuses: a loss it saw.
            Err(_) if below => {
                checks_lost += 1;
                let _ = std::fs::remove_dir_all(&d);
                continue;
            }
            Err(e) => panic!("{what}: the store does not open: {e}"),
        };
        let mut got = Model::new();
        db.scan(
            b"",
            usize::MAX,
            common::kv(&mut |k, v| got.entry(k.to_vec()).or_default().push(v.to_vec())),
        )
        .unwrap();
        // The prefix it is: the stream made again, a commit at a time. The
        // writer may have been inside the commit after the last it
        // acknowledged, and that one may be there whole.
        let mut s = Stream::new(seed);
        let mut model = Model::new();
        let mut prefix = None;
        for p in 0..=last + 2 {
            if model == got {
                prefix = Some(p);
            }
            let (ops, _) = s.commit(p);
            apply(&mut model, &ops);
        }
        let Some(p) = prefix else {
            panic!(
                "{what}: the store, {} keys, is no prefix of the commits",
                got.len()
            );
        };
        if below {
            checks_lost += usize::from(floor_at.is_some_and(|at| p <= at));
        } else if every8 {
            // Every commit through the last sync, so short of the last
            // acknowledged commit by eight at most.
            let at = floor_at.unwrap();
            assert!(
                p > at,
                "{what}: the store is the first {p} commits, short of the sync through {at}"
            );
            lost_most = lost_most.max(last + 1 - p.min(last + 1));
            if harsh {
                // Parked past its last sync: the harsh tear took something.
                assert!(
                    did.iter().any(|t| t.contains("to its floor")),
                    "{what}: the harsh tear cut nothing"
                );
                to_floor += 1;
            }
        } else if explicit {
            // A prefix that holds every commit a sync or a flush promised;
            // of the commits after the last of those it may hold any
            // number, the ones a spill wrote or a seal made durable. Torn,
            // the promise is the last one whose floor the writer said: a
            // kill between a promise and its floor leaves the tear held to
            // the promise before.
            let promised = if floored { floor_at } else { promised };
            assert!(
                promised.is_none_or(|s| p > s),
                "{what}: the store is the first {p} commits, short of what was promised"
            );
            short += usize::from(p <= last);
            promises += usize::from(promised.is_some());
        } else if !torn {
            assert!(
                p > last,
                "{what}: nothing was torn and the store is the first {p} commits"
            );
        }
        // The point reads agree with the scan on a sample of it.
        for (k, v) in got.iter().step_by(1 + got.len() / 64) {
            assert_eq!(
                &values(&db, k),
                v,
                "{what}: a point read of a key the scan holds"
            );
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
    // The rounds that held their log did what they are here for: frames
    // dropped behind a seal and frames written at a spill, promises made,
    // and at least one store that a kill left short of its last commit,
    // which under the other policies none is.
    assert!(
        dropped > 0 && spilled > 0 && promises >= 6 && short > 0,
        "the holding rounds: {dropped} bytes dropped, {spilled} spilled, {promises} rounds \
         with a promise, {short} short of their last commit"
    );
    // The rounds torn above their floors lost no commit past the bound,
    // and the four torn hard were torn past what was synced, every file to
    // its floor; whether a cut takes a commit turns on where its seals
    // fell.
    // And a tear under the floor is one the oracle sees in one of the four
    // rounds at least, which is what makes a clean round above it mean
    // anything.
    assert!(
        to_floor == 4 && lost_most <= 7,
        "the every8 rounds: {to_floor} of 4 cut to their floors, the most commits a store \
         lost {lost_most}"
    );
    assert!(
        checks_lost > 0,
        "no self-check round, torn under what its syncs covered, lost a commit it synced"
    );
    println!(
        "every8: {to_floor} of 4 cut to their floors, the most commits lost {lost_most}, \
         self-checks that lost {checks_lost} of 4"
    );
}

/// A store with a run of ordered ingest standing, and log frames behind
/// it whose commits a sync covered, damaged where a page header names
/// them: the open refuses in the headers' words, and leaves the directory
/// byte for byte as it found it. The open takes a run standing into a
/// piece, writes the range it holds and removes its file as its walk of
/// the log reaches it (`Db::fill_runs`), before the replay that holds the
/// headers to where the history ends; so the headers are held first, by
/// the same walk made touching nothing (`Db::log_named_past_runs`). With
/// that order put back, the run is taken, and then the store refused.
#[test]
fn damage_a_header_names_is_refused_before_a_run_standing_is_taken() {
    let d = scratch("named-past-run");
    let opts = Options {
        sync: SyncPolicy::Always,
        seal_bytes: 1 << 20,
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    logged_batch(&mut db, 0);
    // The table frozen, its seal held: nothing covers the batch, and the
    // live table is empty, so keys above every key open a run.
    db.seal().unwrap();
    for b in 1_001..1_004 {
        ordered_batch(&mut db, b);
    }
    assert_eq!(begun_runs(&d).len(), 1, "premise: a run opened");
    // The run closes at a key under its greatest, and the log takes the
    // batches after it, synced, past its first pages: two of a thousand
    // keys, under what the held seal leaves the live table room for.
    for b in 1..3 {
        logged_batch(&mut db, b);
    }
    let live = {
        let (p, _, _) = db.wal_durable();
        p.file_name().unwrap().to_string_lossy().into_owned()
    };
    db.crash();
    let file = std::fs::read(d.join(&live)).unwrap();
    assert!(
        file.len() > 3 * 4096,
        "premise: the log past three pages: {}",
        file.len()
    );
    assert!(
        !run_files(&d).is_empty() && !begun_runs(&d).is_empty(),
        "premise: the run's file stands"
    );
    // A byte of a frame of the first batch behind the run -- the log holds
    // batch 0, the run's numbers past it, then batches 1 and 2, much alike
    // in size, so its middle is batch 1's -- which the headers of batch 2's
    // pages name. The walk reaches the run's start, takes the run, and
    // ends inside batch 1.
    let mut bad = file.clone();
    bad[file.len() / 2] ^= 1;
    std::fs::write(d.join(&live), &bad).unwrap();
    let found: Vec<(String, Vec<u8>)> = {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| e.file_type().unwrap().is_file())
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        v.sort();
        v
    };
    match Db::open(&d, opts) {
        Ok(_) => panic!("damage a page header names opened, behind a run standing"),
        Err(e) => assert!(
            e.to_string()
                .contains("a page of wal-00000000 says every commit below sequence")
                && e.to_string().contains("a durable commit is missing"),
            "refused in the headers' words: {e}"
        ),
    }
    let after: Vec<(String, Vec<u8>)> = {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| e.file_type().unwrap().is_file())
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        v.sort();
        v
    };
    assert!(
        after == found,
        "the refused open changed the directory: {:?} -> {:?}",
        found
            .iter()
            .map(|(n, b)| (n.as_str(), b.len()))
            .collect::<Vec<_>>(),
        after
            .iter()
            .map(|(n, b)| (n.as_str(), b.len()))
            .collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// What the open would refuse is decided before it removes anything: a
/// store left with a seal's segment renamed into place and no slot naming
/// it -- an orphan, which the open sweeps (`Db::hold_seal_durable`, then a
/// kill) -- and damage in its log that a page header names, with no run
/// standing, is refused in the headers' words, the orphan where it lay and
/// every file as found. Its copy with the log whole opens and sweeps it.
#[test]
fn a_refusal_of_the_log_leaves_an_orphan_where_it_lay() {
    // A store of files, whose orphan is a file of the directory's own.
    let opts = common::files(Options {
        sync: SyncPolicy::Always,
        seal_bytes: 1 << 20,
        ..common::options()
    });
    let d = scratch("refused-orphan");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    logged_batch(&mut db, 0);
    db.hold_seal_durable(true);
    db.seal().unwrap();
    wait_for("the seal's publish", || db.levels().1 != 0);
    for b in 1..4 {
        logged_batch(&mut db, b);
    }
    let live = {
        let (p, _, _) = db.wal_durable();
        p.file_name().unwrap().to_string_lossy().into_owned()
    };
    db.crash();
    let found = files_of(&d);
    // The premise: the open of a copy, the log whole, removes a file.
    let copy = scratch("refused-orphan-copy");
    for (n, b) in &found {
        std::fs::write(copy.join(n), b).unwrap();
    }
    drop(Db::open(&copy, opts.clone()).unwrap());
    let kept: Vec<String> = files_of(&copy).into_iter().map(|(n, _)| n).collect();
    let swept: Vec<&String> = found
        .iter()
        .map(|(n, _)| n)
        .filter(|n| !kept.contains(n) && !n.starts_with("wal-") && !n.starts_with("direct-"))
        .collect();
    assert!(
        !swept.is_empty(),
        "premise: the open sweeps an orphan: {kept:?}"
    );
    let _ = std::fs::remove_dir_all(&copy);
    let file = std::fs::read(d.join(&live)).unwrap();
    assert!(file.len() > 3 * 4096, "premise: the log past three pages");
    let mut bad = file.clone();
    bad[file.len() / 2] ^= 1;
    std::fs::write(d.join(&live), &bad).unwrap();
    let found = files_of(&d);
    match Db::open(&d, opts) {
        Ok(_) => panic!("damage a page header names opened"),
        Err(e) => assert!(
            e.to_string()
                .contains("a page of wal-00000000 says every commit below sequence"),
            "refused in the headers' words: {e}"
        ),
    }
    assert!(
        files_of(&d) == found,
        "the refused open changed the directory: {:?}",
        files_of(&d)
            .iter()
            .map(|(n, _)| n.clone())
            .collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Every file of the directory with its bytes, by name.
fn files_of(d: &Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().unwrap().is_file())
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).unwrap(),
            )
        })
        .collect();
    v.sort();
    v
}

/// A store that never took a run, three batches in its log, each synced,
/// and killed: the log past three pages, every byte of it behind a
/// barrier, and of temp names only the empty one made ahead of the first
/// run (`Options::run_spare`). Answers the log's file name.
fn logged_and_killed(d: &Path, opts: &Options) -> String {
    let mut db = Db::create(d, opts.clone()).unwrap();
    for b in 0..3 {
        logged_batch(&mut db, b);
    }
    let (path, synced, written) = db.wal_durable();
    assert!(
        synced == written && written > 3 * 4096,
        "premise: a log past three pages, synced: {synced} of {written}"
    );
    db.crash();
    assert!(
        !run_files(d).is_empty() && begun_runs(d).is_empty(),
        "premise: the file made ahead of the first run stands, and holds nothing: {:?}",
        run_files(d)
    );
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// The walk of the log ahead of the replay (`Db::log_named_past_runs`) is
/// made where the open acts before its replay, and nowhere else. A store
/// that never took a run has the empty file made ahead of its first, which
/// the open leaves as found until it has taken the store: an open over it
/// and a log of synced commits walks the log once, in its replay, where it
/// walked it twice. With a run standing beside such a log, the walk ahead
/// is made.
#[test]
fn an_open_walks_its_log_ahead_only_where_a_run_or_a_range_stands() {
    let opts = Options {
        sync: SyncPolicy::Always,
        seal_bytes: 1 << 20,
        ..common::options()
    };
    let d = scratch("dry-walk-none");
    logged_and_killed(&d, &opts);
    let db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(
        db.seal_waits().log_dry_walks,
        u64::from(!common::PAGES_COUNTED),
        "a log beside an empty temp name alone, walked ahead of its replay"
    );
    for b in 0..3 {
        assert!(logged(&db, b), "batch {b} replayed");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);

    // A run standing, and synced frames behind it, as
    // `damage_a_header_names_is_refused_before_a_run_standing_is_taken`
    // makes them.
    let d = scratch("dry-walk-run");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    logged_batch(&mut db, 0);
    db.seal().unwrap();
    for b in 1_001..1_004 {
        ordered_batch(&mut db, b);
    }
    for b in 1..3 {
        logged_batch(&mut db, b);
    }
    db.crash();
    assert_eq!(begun_runs(&d).len(), 1, "premise: a run stands");
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(
        db.seal_waits().log_dry_walks,
        1,
        "a run standing beside headers that name past the slot"
    );
    for b in 0..3 {
        assert!(logged(&db, b), "batch {b} replayed");
    }
    for b in 1_001..1_004 {
        assert!(holds(&db, b), "the run's batch {b}");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A run of ordered ingest damaged in its last commit, with synced frames
/// of the log behind it and no page header that names past the slot: the
/// open refuses, since the frames begin past where the run now ends and
/// say everything before them was synced, and leaves the directory byte
/// for byte as it found it. The walk that finds it is made touching
/// nothing wherever a run stands (`Db::log_named_past_runs`); found by the
/// replay, the run's whole commits were a piece by then, its file and the
/// damaged commit's bytes gone, and every open after it refused too.
#[test]
fn a_run_damaged_behind_synced_frames_is_refused_and_nothing_touched() {
    let opts = Options {
        sync: SyncPolicy::Always,
        ..common::options()
    };
    // Over nothing, and over a table whose frames the log holds.
    for logged_first in [false, true] {
        let d = scratch(&format!("run-damaged-{logged_first}"));
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.hold_seal_landing(true);
        if logged_first {
            logged_batch(&mut db, 0);
            db.seal().unwrap();
        }
        for b in 1_001..1_004 {
            ordered_batch(&mut db, b);
        }
        let runs = begun_runs(&d);
        assert_eq!(runs.len(), 1, "premise: a run opened");
        db.put(b"a", b"behind the run");
        db.commit().unwrap();
        db.crash();
        let run = d.join(&runs[0]);
        let whole = std::fs::read(&run).unwrap();
        let marks = marks_of(&whole);
        assert_eq!(marks.len(), 3, "premise: a marker a commit");
        let mut bad = whole.clone();
        bad[(marks[1] + marks[2]) / 2] ^= 1;
        std::fs::write(&run, &bad).unwrap();
        let found = files_of(&d);
        for _ in 0..2 {
            let e = Db::open(&d, opts.clone())
                .err()
                .expect("a synced commit of the run is gone")
                .to_string();
            assert!(e.contains("a durable record is missing"), "{e}");
            assert!(files_of(&d) == found, "the refusal changed the directory");
        }
        // The bytes put back, every commit reads.
        std::fs::write(&run, &whole).unwrap();
        let db = Db::open(&d, opts.clone()).unwrap();
        assert!((1_001..1_004).all(|b| holds(&db, b)));
        assert_eq!(values(&db, b"a"), vec![b"behind the run".to_vec()]);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The same with a run behind the damage in place of a frame of the log: it
/// began with everything before it synced and says so, and the open refuses
/// for it before it takes the damaged run's whole commits. The byte put
/// back, every commit reads.
#[test]
fn a_run_damaged_before_a_chained_run_is_refused_and_nothing_touched() {
    let opts = Options {
        sync: SyncPolicy::Always,
        seal_bytes: 1 << 20,
        ..common::options()
    };
    let d = scratch("run-damaged-chained");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    for b in 0..3 {
        ordered_batch(&mut db, b);
    }
    db.seal().unwrap();
    for b in 3..5 {
        ordered_batch(&mut db, b);
    }
    db.crash();
    let runs = begun_runs(&d);
    assert_eq!(runs.len(), 2, "premise: two runs stand: {runs:?}");
    let run = d.join(&runs[0]);
    let whole = std::fs::read(&run).unwrap();
    let marks = marks_of(&whole);
    assert_eq!(marks.len(), 3, "premise: a marker a commit");
    let mut bad = whole.clone();
    bad[(marks[1] + marks[2]) / 2] ^= 1;
    std::fs::write(&run, &bad).unwrap();
    let found = files_of(&d);
    for _ in 0..2 {
        let e = Db::open(&d, opts.clone())
            .err()
            .expect("a synced commit of the run is gone")
            .to_string();
        assert!(e.contains("a record is lost"), "{e}");
        assert!(files_of(&d) == found, "the refusal changed the directory");
    }
    std::fs::write(&run, &whole).unwrap();
    let db = Db::open(&d, opts.clone()).unwrap();
    assert!((0..5).all(|b| holds(&db, b)));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A bit changed at each of forty-eight places of the first of two runs,
/// the second one's marker naming a sync that covered both: the open
/// refuses with the directory as found, or reads every commit.
#[test]
fn a_bit_of_a_run_a_later_runs_marker_names_is_refused_or_harmless() {
    let opts = Options {
        sync: SyncPolicy::EveryN(3),
        ..common::options()
    };
    let d = scratch("run-bits");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    ordered_batch(&mut db, 0);
    ordered_batch(&mut db, 1);
    db.seal().unwrap();
    ordered_batch(&mut db, 2);
    ordered_batch(&mut db, 3);
    db.crash();
    let runs = begun_runs(&d);
    assert_eq!(runs.len(), 2, "premise: two runs stand: {runs:?}");
    let was = files_of(&d);
    let len = std::fs::metadata(d.join(&runs[0])).unwrap().len() as usize;
    let cut = scratch("run-bits-cut");
    let (mut refused, mut whole) = (0, 0);
    for hit in 0..48 {
        let at = len * hit / 48 + 100;
        let _ = std::fs::remove_dir_all(&cut);
        std::fs::create_dir_all(&cut).unwrap();
        for (n, b) in &was {
            std::fs::write(cut.join(n), b).unwrap();
        }
        let mut b = std::fs::read(cut.join(&runs[0])).unwrap();
        if at >= b.len() {
            continue;
        }
        b[at] ^= 1;
        std::fs::write(cut.join(&runs[0]), &b).unwrap();
        let found = files_of(&cut);
        match Db::open(&cut, opts.clone()) {
            Ok(db) => {
                assert!((0..4).all(|b| holds(&db, b)), "byte {at}: opened short");
                whole += 1;
            }
            Err(e) => {
                assert!(files_of(&cut) == found, "byte {at}: changed: {e}");
                refused += 1;
            }
        }
    }
    println!("{refused} refused, {whole} whole");
    assert!(refused > 0 && whole > 0, "premise: damage of both kinds");
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&cut);
}

/// A segment the slot names is damaged in its superblock or its key
/// section, and a run a crash left stands beside it. Checked at the open
/// (`KeyCheck::AtOpen`), the damage is found before the run is taken into a
/// piece, and the refusal leaves the directory byte for byte as it found
/// it. Checked as they are read (`KeyCheck::AtFirstRead`), that holds of the
/// superblock, and a piece of keys is met behind the run's taking: the
/// refusal names the segment. Under both, the segment put back, every
/// commit reads.
#[test]
fn an_open_refused_for_a_damaged_segment_takes_no_run() {
    for key_check in [KeyCheck::AtOpen, KeyCheck::AtFirstRead] {
        let opts = Options {
            sync: SyncPolicy::Always,
            partition_bytes: Some(1 << 30),
            key_check,
            ..common::files(common::options())
        };
        let d = scratch(&format!("refused-damaged-{key_check:?}"));
        let mut db = Db::create(&d, opts.clone()).unwrap();
        ordered_batch(&mut db, 1_000);
        db.flush().unwrap();
        db.settle().unwrap();
        ordered_batch(&mut db, 2_000);
        assert_eq!(db.runs_unsynced().0, Some(false), "premise: the run");
        db.crash();
        assert_eq!(names(&d, "direct-").len(), 1, "premise: the run's file");
        let segs: Vec<String> = names(&d, "")
            .into_iter()
            .filter(|n| n.ends_with(".sup"))
            .collect();
        assert_eq!(segs.len(), 1, "premise: a segment the slot names");
        let file = d.join(&segs[0]);
        let whole = std::fs::read(&file).unwrap();
        let k = key(1_000 * BATCH + 7);
        let in_keys = whole.windows(k.len()).position(|w| w == k).unwrap();
        // The superblock's page lost, and a byte of a key.
        for (at, len) in [(0, 4096), (in_keys, 1)] {
            let mut bad = whole.clone();
            bad[at..at + len].iter_mut().for_each(|b| *b ^= 1);
            std::fs::write(&file, &bad).unwrap();
            let found = files_of(&d);
            let e = Db::open(&d, opts.clone())
                .err()
                .expect("a damaged segment")
                .to_string();
            assert!(e.contains(&segs[0]), "{key_check:?}, {at}: {e}");
            if key_check == KeyCheck::AtOpen || at == 0 {
                assert!(
                    files_of(&d) == found,
                    "{key_check:?}, {at}: the refusal changed files"
                );
            }
        }
        std::fs::write(&file, &whole).unwrap();
        let db = Db::open(&d, opts).unwrap();
        assert!(
            [1_000, 2_000].iter().all(|&b| holds(&db, b)),
            "{key_check:?}"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A sealed segment no slot names yet may be the one whole copy of commits
/// whose log is damaged: an open refused for a run behind them, which says
/// they were synced, leaves the directory byte for byte as it found it, in
/// the clear and under a cipher, the log damaged in a byte, or in the clear
/// cut to its first bytes: under a cipher the frames that say it was synced
/// are in the same file. The log put back, every commit reads.
#[test]
fn an_open_refused_for_a_lost_record_removes_no_segment() {
    let under = |clear: bool| {
        #[allow(unused_mut)]
        let mut o = Options {
            sync: SyncPolicy::Always,
            partition_bytes: Some(1 << 30),
            // The segment is counted by its name in the directory.
            ..common::files(common::options())
        };
        #[cfg(all(feature = "cipher", target_os = "linux"))]
        if !clear {
            use common::Gcm;
            let key = supdb::StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new).key_id(7);
            o.encryption = supdb::Encryption::Cipher(key);
        }
        let _ = clear;
        o
    };
    let ciphers = cfg!(all(feature = "cipher", target_os = "linux"));
    for clear in [true, false].into_iter().filter(|&c| c || ciphers) {
        let opts = under(clear);
        let d = scratch(&format!("refused-lost-{clear}"));
        let mut db = Db::create(&d, opts.clone()).unwrap();
        ordered_batch(&mut db, 1_000);
        db.flush().unwrap();
        db.settle().unwrap();
        let before = names(&d, "");
        logged_batch(&mut db, 100);
        // The kill between the segment's name and the slot that says it: the
        // slots as they stand before the seal, and the log file the seal
        // retires, put back over a life that sealed and went on.
        // Those alone are read: the store is open, and a form's build renames
        // its file beside this.
        let kept: Vec<_> = [names(&d, "manifest"), names(&d, "wal-")]
            .concat()
            .into_iter()
            .map(|n| (n.clone(), std::fs::read(d.join(n)).unwrap()))
            .collect();
        assert!(kept.len() >= 3, "premise: two slots and a log file");
        db.seal().unwrap();
        db.settle().unwrap();
        ordered_batch(&mut db, 2_000);
        // Under a cipher the log holds a run's commits until it closes, and
        // its frames are what stands past the damage.
        assert_eq!(db.runs_unsynced().0, Some(!clear), "premise: the run");
        db.crash();
        for (n, bytes) in &kept {
            // A log file that still stands has gone on.
            if n.starts_with("wal-") && d.join(n).exists() {
                continue;
            }
            std::fs::write(d.join(n), bytes).unwrap();
        }
        let new = names(&d, "").iter().filter(|n| !before.contains(n)).count();
        assert!(
            new > usize::from(clear),
            "premise: a segment no slot names, beside the run in the clear"
        );
        let log = names(&d, "wal-").remove(0);
        let whole = std::fs::read(d.join(&log)).unwrap();
        let mut flipped = whole.clone();
        flipped[whole.len() / 2] ^= 1;
        for bad in [&flipped[..], &whole[..24]]
            .iter()
            .take(1 + usize::from(clear))
        {
            std::fs::write(d.join(&log), bad).unwrap();
            let found = files_of(&d);
            let e = Db::open(&d, opts.clone())
                .err()
                .expect("a store with a record lost")
                .to_string();
            assert!(
                e.contains(if clear {
                    "a record is lost"
                } else {
                    "commit is missing"
                }),
                "{e}"
            );
            assert!(
                files_of(&d) == found,
                "{clear}: the refusal changed the directory"
            );
        }
        std::fs::write(d.join(&log), &whole).unwrap();
        let db = Db::open(&d, opts.clone()).unwrap();
        assert!([900, 1_000, 2_000].iter().all(|&b| holds(&db, b)));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A run copied in from another store, where it does not fit: one that
/// starts inside the log's frames, and one of more records than the frames
/// behind it leave it numbers. Each is refused with the directory as
/// found, a temp name the open would have swept with it.
#[test]
fn a_run_that_does_not_fit_the_log_is_refused_and_nothing_touched() {
    let opts = Options {
        sync: SyncPolicy::Always,
        ..common::options()
    };
    // `logged` keys in one commit of the log, a run of `batches`, and a
    // commit of the log behind it.
    let make = |what: &str, logged: u64, batches: u64, behind: bool| {
        let d = scratch(what);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.hold_seal_landing(true);
        for j in (0..logged).rev() {
            db.put(&key(j), &VALUE);
        }
        db.commit().unwrap();
        db.seal().unwrap();
        for b in 1_000..1_000 + batches {
            ordered_batch(&mut db, b);
        }
        if behind {
            db.put(b"a", b"behind the run");
            db.commit().unwrap();
        }
        db.crash();
        let runs = begun_runs(&d);
        assert_eq!(runs.len(), usize::from(batches > 0), "{what}: {runs:?}");
        (d, runs)
    };
    for (what, to, from, words) in [
        (
            "inside",
            (20, 0, false),
            (10, 2, false),
            "starts inside the sequence the log's frames hold",
        ),
        (
            "too-long",
            (10, 2, true),
            (10, 3, true),
            "more records than the log leaves it numbers",
        ),
    ] {
        let (d, had) = make(&format!("misfit-{what}"), to.0, to.1, to.2);
        let (other, runs) = make(&format!("misfit-{what}-from"), from.0, from.1, from.2);
        assert!(had.iter().all(|n| *n == runs[0]), "premise: one name");
        std::fs::copy(other.join(&runs[0]), d.join(&runs[0])).unwrap();
        std::fs::write(d.join("seal-00009998.tmp"), b"left").unwrap();
        let found = files_of(&d);
        let e = Db::open(&d, opts.clone())
            .err()
            .expect("a run of another store")
            .to_string();
        assert!(e.contains(words), "{what}: {e}");
        assert!(e.contains(&runs[0]), "{what}, by its file: {e}");
        assert!(
            files_of(&d) == found,
            "{what}: the refusal changed the directory"
        );
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&other);
    }
}

/// A run an open took and named in its slot, killed before it noted the
/// run's range, and then the run's one commit damaged: no commit of it
/// reads, and the open says so and returns, the directory as found. Asked
/// on a thread of its own, so that an open that never returns ends the test.
#[test]
fn a_named_run_no_commit_of_which_reads_is_refused() {
    let opts = || inline(buffered());
    let open = |d: &Path| {
        let (d, o) = (d.to_path_buf(), opts());
        let (said, says) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = said.send(match Db::open(&d, o) {
                Ok(db) => Ok(holds(&db, 0)),
                Err(e) => Err(e.to_string()),
            });
        });
        says.recv_timeout(std::time::Duration::from_secs(30))
            .expect("the open returns")
    };
    let d = scratch("named-unread");
    let mut db = Db::create(&d, buffered()).unwrap();
    db.hold_seal_landing(true);
    ordered_batch(&mut db, 0);
    db.crash();
    // The premise: the open that took the run, its range gone, and the
    // run's name back on the piece's file.
    Db::open(&d, opts()).unwrap().crash();
    let covs = names(&d, "cov-");
    assert_eq!(covs.len(), 1, "premise: the run's range");
    std::fs::remove_file(d.join(&covs[0])).unwrap();
    let piece = names(&d, "")
        .into_iter()
        .find(|n| (n.starts_with("pcs-") || n.starts_with("seg-")) && n.ends_with(".sup"))
        .expect("the run's piece");
    std::fs::hard_link(d.join(&piece), run_file(&d, 0)).unwrap();
    let mut bytes = std::fs::read(run_file(&d, 0)).unwrap();
    let mark = marks_of(&bytes)[0];
    bytes[mark - 40] ^= 1;
    std::fs::write(run_file(&d, 0), &bytes).unwrap();
    let found = files_of(&d);
    let e = open(&d).expect_err("the run's one commit does not read");
    assert!(e.contains("no commit of it reads"), "{e}");
    assert!(files_of(&d) == found, "the refusal changed the directory");
    let _ = std::fs::remove_dir_all(&d);
}

/// Damage a page header names, in a store with no run and the empty temp
/// name alone: refused by the replay itself, in the headers' words, with
/// no walk ahead of it, and the directory left byte for byte as found, the
/// empty temp name with the rest.
#[test]
fn damage_a_header_names_is_refused_beside_an_empty_temp_name_and_nothing_touched() {
    let opts = Options {
        sync: SyncPolicy::Always,
        seal_bytes: 1 << 20,
        ..common::options()
    };
    let d = scratch("named-past-spare");
    let live = logged_and_killed(&d, &opts);
    // The middle of three batches much alike in size is the second's,
    // which the headers of the third's pages name.
    let mut bad = std::fs::read(d.join(&live)).unwrap();
    let at = bad.len() / 2;
    bad[at] ^= 1;
    std::fs::write(d.join(&live), &bad).unwrap();
    let found = files_of(&d);
    match Db::open(&d, opts) {
        Ok(_) => panic!("damage a page header names opened, beside an empty temp name"),
        Err(e) => assert!(
            e.to_string()
                .contains("a page of wal-00000000 says every commit below sequence")
                && e.to_string().contains("a durable commit is missing"),
            "refused in the headers' words: {e}"
        ),
    }
    let after = files_of(&d);
    assert!(
        after == found,
        "the refused open changed the directory: {:?} -> {:?}",
        found
            .iter()
            .map(|(n, b)| (n.as_str(), b.len()))
            .collect::<Vec<_>>(),
        after
            .iter()
            .map(|(n, b)| (n.as_str(), b.len()))
            .collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// What an open replays is named by the log's headers as soon as this life
/// has made it durable: damage in a commit synced before a reopen is
/// refused once one commit stands behind the sync that covered it, as it is
/// without the reopen. The open itself is that sync, under every policy.
#[test]
fn damage_in_a_commit_replayed_and_synced_is_refused_past_one_commit() {
    let count = SyncPolicy::EveryN(u32::MAX);
    for (what, reopened) in [
        ("always", SyncPolicy::Always),
        ("by count", count),
        ("torn tail", count),
    ] {
        let d = scratch("named-replayed");
        let opts = |sync| Options {
            sync,
            seal_bytes: 8 << 20,
            direct_ingest: false,
            ..common::options()
        };
        let mut db = Db::create(&d, opts(SyncPolicy::Explicit)).unwrap();
        for i in 0..1_000 {
            db.put(&key(i), &VALUE);
            db.commit().unwrap();
        }
        db.sync().unwrap();
        db.crash();
        let log = d.join(&names(&d, "wal-")[0]);
        if what == "torn tail" {
            // Half a record, past the last.
            let mut torn = std::fs::read(&log).unwrap();
            let end = torn.iter().rposition(|&b| b != 0).unwrap() + 1;
            torn.truncate(end);
            torn.extend([0xab; 40]);
            std::fs::write(&log, &torn).unwrap();
        }
        let was = std::fs::read(&log).unwrap().len();
        let mut db = Db::open(&d, opts(reopened)).unwrap();
        if what == "torn tail" {
            let is = std::fs::read(&log).unwrap().len();
            assert!(is < was, "premise: the open cut the tail");
        }
        db.put(&key(1_000), &VALUE);
        db.commit().unwrap();
        db.crash();
        let wals = names(&d, "wal-");
        assert_eq!(wals.len(), 1, "premise: one log file: {wals:?}");
        let mut bad = std::fs::read(d.join(&wals[0])).unwrap();
        let k = key(5);
        let at = bad.windows(k.len()).position(|w| w == k).unwrap();
        bad[at] ^= 1;
        std::fs::write(d.join(&wals[0]), &bad).unwrap();
        match Db::open(&d, opts(reopened)) {
            Ok(db) => panic!(
                "{what}: opened with {} of 1,001 synced commits",
                (0..=1_000)
                    .filter(|&i| !values(&db, &key(i)).is_empty())
                    .count()
            ),
            Err(e) => assert!(
                e.to_string().contains("a durable commit is missing"),
                "{what}: {e}"
            ),
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A synced commit lost from a log file left loose is refused by the page
/// headers of a file past where the log ends. Three files: the first two
/// closed by rotations that synced nothing, then a sync with the third
/// live, which covers all three, and commits after it whose pages name
/// what the sync covered. With the first file's tail gone the walk ends at
/// the second file, whose first frame leaves a gap behind a loose
/// boundary, and the third is never walked: only its headers say the
/// commits the cut took were on the device. The open reads them, refuses
/// in their words, and leaves the directory as found.
#[test]
fn a_synced_commit_gone_from_a_loose_file_is_refused_by_a_later_files_headers() {
    let d = scratch("named-past-later");
    let opts = Options {
        seal_rotates_wal: false,
        seal_bytes: 1 << 20,
        seal_max_pct: 0,
        sync: SyncPolicy::EveryN(u32::MAX),
        direct_ingest: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // No seal lands: no slot covers a file, and each stays in the log.
    db.hold_seal_landing(true);
    let mut i = 0u64;
    for rotations in 1..=2 {
        while db.seal_waits().wal_rotations < rotations {
            db.put(&key(i), &VALUE);
            i += 1;
            if i.is_multiple_of(100) {
                db.commit().unwrap();
            }
            assert!(i < 60_000, "the log rotated {rotations} times");
        }
    }
    db.commit().unwrap();
    assert!(
        db.seal_waits().rotated_unsynced >= 2,
        "premise: both rotations left their files loose: {:?}",
        db.seal_waits().rotated_unsynced
    );
    // The sync covers the three files; the commits after it begin pages
    // of the third, whose headers name what it covered.
    db.sync().unwrap();
    for _ in 0..300 {
        db.put(&key(i), &VALUE);
        i += 1;
    }
    db.commit().unwrap();
    db.crash();
    let wals = names(&d, "wal-");
    assert_eq!(wals.len(), 3, "premise: three log files: {wals:?}");

    // The first file's tail gone, as no crash leaves it once the sync has
    // answered.
    let first = std::fs::read(d.join(&wals[0])).unwrap();
    std::fs::write(d.join(&wals[0]), &first[..first.len() * 2 / 3]).unwrap();
    let found = files_of(&d);
    match Db::open(&d, opts) {
        Ok(_) => panic!("a store opened without commits a sync had covered"),
        Err(e) => assert!(
            e.to_string()
                .contains("a page of wal-00000002 says every commit below sequence")
                && e.to_string().contains("a durable commit is missing"),
            "refused in the headers' words: {e}"
        ),
    }
    assert!(
        files_of(&d) == found,
        "the refused open changed the directory"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// The head of a run's commit marker as it lies in the file: a record
/// head no key writes, then the tag of a marker that names what a sync
/// had covered.
const NAMED_MARK: [u8; 8] = *b"\0\0\0\0SUPE";
const MARK_LEN: usize = 24;

/// Where each commit marker of a run's file starts. The tests' keys are
/// digits and their values one byte repeated, so nothing but a marker
/// holds its head.
fn marks_of(file: &[u8]) -> Vec<usize> {
    (0..file.len().saturating_sub(MARK_LEN - 1))
        .filter(|&q| file[q..q + 8] == NAMED_MARK)
        .collect()
}

/// `commits` commits of `per` keys in key order, each acknowledged, the
/// run they open left under its temp name by a crash; the run's file and
/// its bytes.
fn a_run_left(d: &Path, opts: &Options, commits: u64, per: u64) -> (PathBuf, Vec<u8>) {
    let mut db = Db::create(d, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    for b in 0..commits {
        for j in 0..per {
            db.append(&key(b * per + j), &VALUE);
        }
        db.commit().expect("acknowledged");
    }
    db.crash();
    let runs = begun_runs(d);
    assert_eq!(runs.len(), 1, "premise: one run under its temp name");
    let p = d.join(&runs[0]);
    let bytes = std::fs::read(&p).unwrap();
    (p, bytes)
}

/// The commits of `per` keys the store holds, each whole or absent, and
/// the ones it holds a prefix: how many.
fn commits_held(db: &Db, commits: u64, per: u64) -> u64 {
    let mut held = Vec::new();
    for b in 0..commits {
        let n = (0..per)
            .filter(|&j| {
                let v = values(db, &key(b * per + j));
                assert!(
                    v.is_empty() || v == vec![VALUE.to_vec()],
                    "commit {b}, key {j}: not the value written"
                );
                !v.is_empty()
            })
            .count() as u64;
        assert!(n == 0 || n == per, "commit {b} is there in part, {n} keys");
        held.push(n == per);
    }
    let p = held.iter().take_while(|&&h| h).count();
    assert!(
        held[p..].iter().all(|&h| !h),
        "the store holds a commit past one it lacks: {held:?}"
    );
    p as u64
}

/// The refusal of a run with a durable commit missing, in the words the
/// log's page headers refuse in.
fn refused_as_named(d: &Path, opts: &Options, what: &str) {
    let found = files_of(d);
    match Db::open(d, opts.clone()) {
        Ok(_) => panic!("{what}: a store opened without commits a sync had covered"),
        Err(e) => assert!(
            e.to_string()
                .contains("the run of ordered ingest in direct-")
                && e.to_string()
                    .contains("a commit marker past it says every byte below")
                && e.to_string()
                    .contains("a durable commit is missing; nothing was removed"),
            "{what}: refused in the markers' words: {e}"
        ),
    }
    assert!(
        files_of(d) == found,
        "{what}: the refused open changed the directory"
    );
}

/// A run of ordered ingest is its own log: under `SyncPolicy::Always`
/// each commit is a marker and a sync of the run's file, and nothing of
/// it is in the WAL. One bit flipped in a commit a sync covered, with
/// nothing logged after the run, was read as the file's end: the open
/// cut the file at the last marker before the damage, made a segment of
/// what was left and removed the temp name, and the store served a
/// fifth of what it had acknowledged with nothing to say the rest had
/// been. Each marker names how far a returned sync had covered the file
/// when it was written, so damage a later marker names is refused, and
/// the directory is left as the open found it.
#[test]
fn damage_a_runs_marker_names_is_refused_and_nothing_touched() {
    let d = scratch("run-named-past");
    let opts = torn(Options {
        sync: SyncPolicy::Always,
        ..common::options()
    });
    let (commits, per) = (40u64, 50u64);
    let (run, file) = a_run_left(&d, &opts, commits, per);
    let marks = marks_of(&file);
    assert_eq!(marks.len() as u64, commits, "premise: a marker a commit");
    // The commits are of one length, so the first record's place is a
    // commit's length before the first marker. Each marker names the end
    // of the one before it, from there: what the commit before it synced.
    let first = marks[0] - (marks[1] - marks[0] - MARK_LEN);
    for (i, &q) in marks.iter().enumerate() {
        let named = u32::from_le_bytes(file[q + 20..q + 24].try_into().unwrap()) as usize;
        let before = if i == 0 {
            0
        } else {
            marks[i - 1] + MARK_LEN - first
        };
        assert_eq!(
            named, before,
            "marker {i} names what the commit before it synced"
        );
    }
    let mut at: Vec<(usize, String)> = Vec::new();
    // A quarter and three fifths of the way in, as the defect was found.
    at.push((file.len() / 4, "a quarter in".into()));
    at.push((file.len() * 3 / 5, "three fifths in".into()));
    // A byte of every commit but the last, and of its marker.
    for (i, &q) in marks.iter().enumerate().take(marks.len() - 1) {
        let from = if i == 0 {
            first
        } else {
            marks[i - 1] + MARK_LEN
        };
        at.push((
            from + (q - from) * (i % 7) / 7,
            format!("commit {i}'s records"),
        ));
        at.push((
            q + 4 * (i % 6),
            format!("commit {i}'s marker, word {}", i % 6),
        ));
    }
    // Every word of one marker: its head, its tag, its CRC, its length,
    // its count and what it names.
    for w in 0..6 {
        at.push((marks[20] + 4 * w + 1, format!("marker 20, word {w}")));
    }
    // Beside a file no manifest names, which an open that has taken the
    // store sweeps: the refusal comes before the sweep.
    std::fs::write(d.join("seg-00000000-0000000000000000.sup"), b"an orphan").unwrap();
    for (p, what) in &at {
        let mut bad = file.clone();
        bad[*p] ^= 0x40;
        std::fs::write(&run, &bad).unwrap();
        refused_as_named(&d, &opts, &format!("{what} (byte {p})"));
    }
    // A commit's worth of zeroes where a commit was, and the file cut
    // inside a commit with the later ones gone: the first is refused by
    // the markers past it, and the second is a tail, which no marker
    // names.
    let mut bad = file.clone();
    bad[marks[9] + MARK_LEN..marks[10] + MARK_LEN].fill(0);
    std::fs::write(&run, &bad).unwrap();
    refused_as_named(&d, &opts, "commit 10 zeroed");

    // The last commit synced is the one nothing names yet: damage to it
    // reads as the file's end, as the log's last page does.
    let last = *marks.last().unwrap();
    for p in [last - 100, last + 9] {
        let mut bad = file.clone();
        bad[p] ^= 0x40;
        let c = copy_of(&d, "last");
        std::fs::write(c.join(run.file_name().unwrap()), &bad).unwrap();
        let db = Db::open(&c, opts.clone()).expect("damage nothing names is the file's end");
        assert_eq!(commits_held(&db, commits, per), commits - 1);
        db.crash();
        let _ = std::fs::remove_dir_all(&c);
    }
    // And the file as the writer left it holds every commit.
    std::fs::write(&run, &file).unwrap();
    let db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(commits_held(&db, commits, per), commits);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Under a policy that does not sync every commit, a marker names what
/// the last sync that returned had covered and no more, so what a
/// machine's crash may do past it is still a tail: a hole where a page
/// never reached the device, before later pages that did, opens as the
/// commits before the hole. Damage before what a sync covered is refused
/// by the markers written after that sync.
#[test]
fn a_hole_past_what_a_sync_covered_is_a_tail_and_damage_before_it_refused() {
    let (commits, per) = (12u64, 200u64);
    // Nothing synced: no marker names anything.
    let d = scratch("run-hole-buffered");
    let opts = torn(buffered());
    let (run, file) = a_run_left(&d, &opts, commits, per);
    let marks = marks_of(&file);
    assert_eq!(marks.len() as u64, commits);
    assert!(
        marks.iter().all(|&q| file[q + 20..q + 24] == [0; 4]),
        "premise: no sync returned, and no marker names one"
    );
    let mut holed = file.clone();
    let hole = (marks[4] + MARK_LEN + 4096) & !4095;
    assert!(hole + 4096 < marks[5], "premise: a page inside commit 5");
    holed[hole..hole + 4096].fill(0);
    std::fs::write(&run, &holed).unwrap();
    let db = Db::open(&d, opts.clone()).expect("a hole no sync covered is a tail");
    assert_eq!(commits_held(&db, commits, per), 5);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);

    // A sync behind the sixth commit, and six more with none, each on the
    // file as it returned.
    let d = scratch("run-hole-explicit");
    let opts = Options {
        held_runs_whole: false,
        ..torn(explicit())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    for b in 0..commits {
        for j in 0..per {
            db.append(&key(b * per + j), &VALUE);
        }
        db.commit().unwrap();
        if b == 5 {
            db.sync().unwrap();
        }
    }
    db.crash();
    let run = d.join(&begun_runs(&d)[0]);
    let file = std::fs::read(&run).unwrap();
    let marks = marks_of(&file);
    assert_eq!(marks.len() as u64, commits);
    let synced = u32::from_le_bytes(file[marks[6] + 20..marks[6] + 24].try_into().unwrap());
    assert!(
        synced != 0
            && marks[6..]
                .iter()
                .all(|&q| file[q + 20..q + 24] == synced.to_le_bytes())
            && marks[..6].iter().all(|&q| file[q + 20..q + 24] == [0; 4]),
        "premise: the markers behind the sync name the sixth commit's end, the ones before nothing"
    );
    // A hole past the sync, in the ninth commit.
    let c = copy_of(&d, "hole");
    let mut holed = file.clone();
    let hole = (marks[7] + MARK_LEN + 4096) & !4095;
    assert!(hole + 4096 < marks[8]);
    holed[hole..hole + 4096].fill(0);
    std::fs::write(c.join(run.file_name().unwrap()), &holed).unwrap();
    let db = Db::open(&c, opts.clone()).expect("a hole past the sync is a tail");
    assert_eq!(commits_held(&db, commits, per), 8);
    drop(db);
    let _ = std::fs::remove_dir_all(&c);
    // The same hole before it, in the third.
    let mut holed = file.clone();
    let hole = (marks[1] + MARK_LEN + 4096) & !4095;
    assert!(hole + 4096 < marks[2]);
    holed[hole..hole + 4096].fill(0);
    std::fs::write(&run, &holed).unwrap();
    refused_as_named(&d, &opts, "a hole in the third commit, behind a sync");
    // And a bit of the commit the sync was made behind.
    let mut bad = file.clone();
    bad[marks[5] - 77] ^= 1;
    std::fs::write(&run, &bad).unwrap();
    refused_as_named(&d, &opts, "a bit of the sixth commit, behind a sync");
    let _ = std::fs::remove_dir_all(&d);
}

#[derive(Clone, Copy)]
enum RunCut {
    Always,
    EveryN(u32),
    Explicit(u32),
}

/// What a machine's crash may leave of a run's file, page by page: the
/// file as the page cache held it after each commit, the bytes a sync
/// that returned had covered as they are, and every page past them any
/// of its versions since that sync or zeroes, with one torn at a sector;
/// and the file cut anywhere past what the sync covered. Every such
/// state opens, holds every commit a sync acknowledged, and holds a
/// prefix of what was committed: a marker names what a returned sync
/// covered and nothing past it, so no state a crash leaves is refused.
fn run_cut_matrix(tag: &str, policy: RunCut, seed: u64) {
    const PAGE: usize = 4096;
    const SECTOR: usize = 512;
    let d = scratch(&format!("run-pages-{tag}"));
    let crash = scratch(&format!("run-pages-{tag}-cut"));
    let opts = torn(Options {
        sync: match policy {
            RunCut::Always => SyncPolicy::Always,
            RunCut::EveryN(n) => SyncPolicy::EveryN(n),
            RunCut::Explicit(_) => SyncPolicy::Explicit,
        },
        ..common::options()
    });
    let steps = 21usize;
    // Commits of three keys to three hundred and sixty: the largest
    // spans ten pages.
    let size = |i: usize| [9u64, 3, 120, 21, 360, 6, 45][i % 7];
    let starts: Vec<u64> = (0..=steps)
        .scan(0u64, |at, i| {
            let s = *at;
            *at += size(i);
            Some(s)
        })
        .collect();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    // Per step: the run's file, how much of it a returned sync covered,
    // the step that sync returned in, and the commits acknowledged.
    let mut snaps: Vec<Vec<u8>> = Vec::new();
    let mut floors: Vec<(usize, usize)> = Vec::new();
    let mut acked: Vec<usize> = Vec::new();
    let (mut floor, mut ack) = ((0usize, 0usize), 0usize);
    let mut name = None;
    for i in 0..steps {
        for k in starts[i]..starts[i + 1] {
            db.append(&key(k), &VALUE);
        }
        db.commit().unwrap();
        let synced = match policy {
            RunCut::Always => true,
            RunCut::EveryN(n) => (i as u32 + 1).is_multiple_of(n),
            RunCut::Explicit(n) => {
                let due = (i as u32 + 1).is_multiple_of(n);
                if due {
                    db.sync().unwrap();
                }
                due
            }
        };
        let runs = begun_runs(&d);
        assert_eq!(
            runs.len(),
            1,
            "{tag}: premise: one run, under its temp name"
        );
        let file = std::fs::read(d.join(&runs[0])).unwrap();
        name = Some(runs[0].clone());
        if synced {
            assert_eq!(db.runs_unsynced().0, Some(false), "{tag}: premise: synced");
            floor = (file.len(), i);
            ack = i + 1;
        }
        if let Some(prev) = snaps.last() {
            assert!(
                file.len() >= prev.len() && file[..floors[i - 1].0] == prev[..floors[i - 1].0],
                "{tag}: premise: what a sync covered is written once"
            );
        }
        snaps.push(file);
        floors.push(floor);
        acked.push(ack);
    }
    db.crash();
    let name = name.unwrap();
    let others: Vec<(String, Vec<u8>)> = files_of(&d)
        .into_iter()
        .filter(|(n, _)| *n != name)
        .collect();
    let mut rng = seed | 1;
    let mut below = |n: usize| {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((rng >> 33) as usize) % n
    };
    let page_of = |s: Option<usize>, p: usize, len: usize| -> Vec<u8> {
        let mut page = vec![0u8; PAGE];
        if let Some(s) = s {
            let f = &snaps[s];
            let (a, b) = (p * PAGE, (p * PAGE + PAGE).min(f.len()));
            if a < b {
                page[..b - a].copy_from_slice(&f[a..b]);
            }
        }
        page.truncate(len.saturating_sub(p * PAGE).min(PAGE));
        page
    };
    let (mut states, mut short, mut holes) = (0u64, 0u64, 0u64);
    for (c, after) in (1..steps).flat_map(|c| [(c, false), (c, true)]) {
        let (durable, s0) = if after { floors[c] } else { floors[c - 1] };
        let acked = if after { acked[c] } else { acked[c - 1] };
        let whole = &snaps[c];
        let pages = whole.len().div_ceil(PAGE);
        for k in 0..24 {
            // A version of every page: the step's own, `s0`'s, any
            // between, or none.
            let mut file = Vec::with_capacity(whole.len());
            let mut holed = false;
            let torn_page = (k % 2 == 1).then(|| below(pages));
            for p in 0..pages {
                let pick = |b: &mut dyn FnMut(usize) -> usize| -> Option<usize> {
                    match b(c - s0 + 2) {
                        0 => None,
                        v => Some(s0 + v - 1),
                    }
                };
                let v = match k {
                    0 => Some(c),
                    1 => Some(s0),
                    _ => pick(&mut below),
                };
                let mut page = page_of(v, p, whole.len());
                if torn_page == Some(p) {
                    let other = page_of(pick(&mut below), p, whole.len());
                    let at = (1 + below(PAGE / SECTOR - 1)) * SECTOR;
                    let at = at.min(page.len());
                    page[at..].copy_from_slice(&other[at..]);
                }
                holed |= v.is_none_or(|v| v < c);
                file.extend_from_slice(&page);
            }
            // The step's file was read behind its sync, and the word the run's
            // first sync leaves is written once it has returned
            // (`Db::sync_run`): a cut before that sync has none.
            if !after && snaps[c - 1][2560..2584] == [0; 24] {
                file[2560..2584].fill(0);
            }
            // What a returned sync covered is on the device.
            file[..durable].copy_from_slice(&whole[..durable]);
            if k % 5 == 4 {
                file.truncate(durable + below(file.len() - durable + 1));
            }
            let _ = std::fs::remove_dir_all(&crash);
            std::fs::create_dir_all(&crash).unwrap();
            for (n, bytes) in &others {
                std::fs::write(crash.join(n), bytes).unwrap();
            }
            std::fs::write(crash.join(&name), &file).unwrap();
            let what = format!(
                "{tag}: cut {} step {c}'s sync, state {k}, seed {seed:#x}",
                if after { "after" } else { "before" }
            );
            let db = match Db::open(&crash, opts.clone()) {
                Ok(db) => db,
                Err(e) => panic!("{what}: a state a crash leaves refused: {e}"),
            };
            // The commits held, each whole, and a prefix.
            let mut held = 0usize;
            for i in 0..steps {
                let n = (starts[i]..starts[i + 1])
                    .filter(|&k| !values(&db, &key(k)).is_empty())
                    .count() as u64;
                assert!(n == 0 || n == size(i), "{what}: commit {i} in part");
                assert!(n == 0 || held == i, "{what}: commit {i} past one missing");
                held += usize::from(n == size(i));
            }
            assert!(
                held >= acked,
                "{what}: {held} commits held of {acked} a sync acknowledged"
            );
            drop(db);
            states += 1;
            short += u64::from(held <= c);
            holes += u64::from(holed && held > acked);
        }
    }
    assert!(
        states > 900 && short > 0,
        "{tag}: the states were built: {states}, {short} short of the cut's commit"
    );
    if !matches!(policy, RunCut::Always) {
        assert!(
            holes > 0,
            "{tag}: no state kept a commit past the sync beside a page that lacked one"
        );
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_runs_file_cut_at_any_page_opens_under_always() {
    run_cut_matrix("always", RunCut::Always, 0x52c7_0001);
}

#[test]
fn a_runs_file_cut_at_any_page_opens_under_every_n() {
    run_cut_matrix("every3", RunCut::EveryN(3), 0x52c7_0003);
}

#[test]
fn a_runs_file_cut_at_any_page_opens_under_explicit() {
    run_cut_matrix("explicit4", RunCut::Explicit(4), 0x52c7_0004);
}

/// A run damaged inside commits a later marker names synced: refused, with
/// the directory as found, where the history reaches it, where the history
/// ends before it -- the run before it cut short -- and where the log's first
/// page, as it was before that sync, does not say the run was synced.
#[test]
fn a_damaged_run_is_refused_where_the_history_reaches_it_and_where_not() {
    for (reached, said) in [(true, true), (false, true), (false, false)] {
        let d = scratch(&format!("damaged-reach-{reached}-{said}"));
        let mut db = Db::create(&d, torn(buffered())).unwrap();
        let (mut n, _) = two_runs(&mut db, &d, 2);
        let log = db.wal_durable().0;
        let unsaid = std::fs::read(&log).unwrap();
        db.sync().unwrap();
        for _ in 0..2 {
            ordered_batch(&mut db, n);
            n += 1;
        }
        db.crash();
        // Damage inside the second run's first commit, which the sync
        // covered and the markers after it name.
        {
            use std::os::unix::fs::FileExt;
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(run_file(&d, 1))
                .unwrap();
            f.write_all_at(&[0xa5u8; 512], 16 << 10).unwrap();
        }
        if !reached {
            let first = run_file(&d, 0);
            let len = std::fs::metadata(&first).unwrap().len();
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&first)
                .unwrap();
            f.set_len(len - (256 << 10)).unwrap();
        }
        if !said {
            std::fs::write(&log, &unsaid).unwrap();
        }
        let before = names(&d, "");
        let r = Db::open(&d, inline(buffered()));
        let e = r
            .err()
            .expect("damage to what a sync covered, and named, is refused")
            .to_string();
        assert!(
            e.contains("a durable commit is missing") && e.contains("direct-00000001.tmp"),
            "{reached} {said}: {e}"
        );
        assert_eq!(
            names(&d, ""),
            before,
            "the refused open changed the directory"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The price of one barrier a sync (`bench/DESIGN.md`, "Acceptable
/// losses"): the commits of the last sync before a crash are named by no
/// marker yet, so damage among them reads as a torn tail and not as a
/// commit lost, and the store opens at the last commit the walk reads
/// whole. Damage to commits a later marker names is refused
/// (`a_damaged_run_is_refused_where_the_history_reaches_it_and_where_not`).
#[test]
fn damage_to_the_last_syncs_commits_reads_as_a_torn_tail() {
    let d = scratch("last-sync-tail");
    let mut db = Db::create(&d, torn(buffered())).unwrap();
    db.hold_seal_landing(true);
    for b in 0..3 {
        ordered_batch(&mut db, b);
    }
    db.sync().unwrap();
    db.crash();
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(run_file(&d, 0))
            .unwrap();
        // Inside the second batch, which the one sync covered.
        f.write_all_at(&[0xa5u8; 512], 4096 + 192 + 160_000)
            .unwrap();
    }
    let db = Db::open(&d, inline(buffered())).expect("a torn tail, not a refusal");
    assert!(holds(&db, 0), "the first batch, before the damage");
    assert!(
        !holds(&db, 1) && !holds(&db, 2),
        "the walk ends at the damage"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What one sector lost from a run's file under `SyncPolicy::Always` may
/// take, held at every sector of its last commits. Each marker names what
/// the sync before it covered, and is believed only where its commit reads
/// whole. So a sector of an acknowledged commit with a whole one behind it
/// is refused, the directory as found; one of the last commit alone reads
/// as the file's end; and the one the last two share takes both, since the
/// marker that names the first of them is in the commit lost with it. The
/// store then opens with every commit before them, and serves no value
/// nobody wrote.
#[test]
fn a_lost_sector_the_last_two_commits_share_takes_both_and_an_earlier_one_is_refused() {
    const SECTOR: usize = 512;
    let d = scratch("run-lost-sector");
    let opts = torn(Options {
        sync: SyncPolicy::Always,
        ..common::options()
    });
    let (commits, per) = (6u64, 20u64);
    let (run, file) = a_run_left(&d, &opts, commits, per);
    // Where each commit ends, its marker's last byte in it.
    let ends: Vec<usize> = marks_of(&file).iter().map(|q| q + MARK_LEN).collect();
    assert_eq!(ends.len() as u64, commits, "premise: a marker a commit");
    let n = ends.len();
    let commit_at = |p: usize| ends.partition_point(|&e| e <= p);
    let (mut seams, mut shared, mut last) = (0, 0, 0);
    for from in (ends[0] / SECTOR * SECTOR..ends[n - 1]).step_by(SECTOR) {
        let to = (from + SECTOR).min(ends[n - 1]);
        let (first, past) = (commit_at(from), commit_at(to - 1));
        assert!(past - first <= 1, "premise: a sector meets two commits");
        let mut bad = file.clone();
        bad[from..to].fill(0);
        assert_ne!(bad, file, "premise: the sector at {from} held something");
        let what = format!("the sector at {from}, of commits {first} to {past}");
        if past < n - 1 {
            seams += u32::from(first < past);
            std::fs::write(&run, &bad).unwrap();
            refused_as_named(&d, &opts, &what);
            continue;
        }
        shared += u32::from(first < past);
        last += u32::from(first == past);
        let c = copy_of(&d, "last");
        std::fs::write(c.join(run.file_name().unwrap()), &bad).unwrap();
        let db = Db::open(&c, opts.clone()).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(commits_held(&db, commits, per), first as u64, "{what}");
        db.crash();
        let _ = std::fs::remove_dir_all(&c);
    }
    assert!(
        seams > 0 && shared == 1 && last > 0,
        "premise: sectors over an earlier seam ({seams}), over the last ({shared}) and in the last commit ({last})"
    );
    // And the file as the writer left it holds every commit.
    std::fs::write(&run, &file).unwrap();
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(commits_held(&db, commits, per), commits);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A batch dropped from a store that logs nothing (`SyncPolicy::Unlogged`)
/// gives back the sequence numbers its records took, as one dropped
/// from a log with frames does (`Wal::unstage`): a run of ordered ingest
/// that begins after it, with nothing owed a sync, says in its note that
/// everything before it was synced, and a number no record holds would
/// stand before the run as a gap. So a process's death that leaves the
/// run's file ahead of every manifest leaves a store the open answers,
/// with every commit of the run.
///
/// The ways a batch of such a log is dropped: a rollback, and a commit
/// with a write refused for its size. A commit writes nothing of it to
/// the log, so no write of the log fails one: the seam for that is held
/// here to standing armed past a commit of a batch. Beside it the same
/// ways under a log that holds frames, which reads the batch's first
/// number back from its first frame.
#[test]
fn a_batch_dropped_from_a_log_with_no_frames_leaves_no_gap_before_a_run() {
    let held = |frames: bool| Options {
        sync: if frames {
            SyncPolicy::Explicit
        } else {
            SyncPolicy::Unlogged
        },
        ..common::options()
    };
    // No write of the log is there to fail under a commit of a batch.
    {
        let d = scratch("runlog-dropped-no-write");
        let mut db = Db::create(&d, held(false)).unwrap();
        db.put(&key(0), &VALUE);
        db.fail_next_wal_write(0);
        db.commit().unwrap();
        assert!(
            db.fail_no_wal_write(),
            "premise: a commit of a log with no frames writes nothing to fail"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
    // Every way, whichever fails.
    let mut fails: Vec<String> = Vec::new();
    for (frames, way) in [false, true]
        .into_iter()
        .flat_map(|f| ["nothing dropped", "a rollback", "a refused write"].map(|w| (f, w)))
    {
        let opts = held(frames);
        let d = scratch(&format!("runlog-dropped-{}", way.replace(' ', "-")));
        let way = format!("{way}, frames {frames}");
        let way = way.as_str();
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let before = db.next_seq();
        match way.split(',').next().unwrap() {
            "a rollback" => {
                for i in 0..3 {
                    db.put(&key(900 + i), &VALUE);
                }
                assert!(db.next_seq() > before, "premise: the batch took numbers");
                db.rollback().unwrap();
            }
            "a refused write" => {
                db.put(&key(900), &VALUE);
                db.put(&vec![b'k'; supdb::MAX_KEY_LEN + 1], &VALUE);
                let e = db
                    .commit()
                    .expect_err("a commit of a batch with a refused write");
                assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{e}");
                assert_eq!(
                    e.to_string(),
                    "a key of 65536 bytes is longer than the 65535 a store holds: nothing \
                     staged with it was committed"
                );
            }
            _ => {}
        }
        let after = db.next_seq();
        // Two commits of ordered ingest, in a run that begins at the
        // log's next number and says everything before it was synced.
        for i in 0..2 {
            db.append(&key(i), &VALUE);
            db.commit().unwrap();
        }
        assert_eq!(begun_runs(&d).len(), 1, "{way}: premise: a run began");
        // A process's death.
        drop(db);
        let db = match Db::open(&d, opts.clone()) {
            Ok(db) => db,
            Err(e) => {
                fails.push(format!(
                    "after {way}, two commits of a run and a death: {e}"
                ));
                continue;
            }
        };
        for i in 0..2 {
            assert_eq!(values(&db, &key(i)).len(), 1, "after {way}: commit {i}");
        }
        for i in 900..903 {
            assert!(
                values(&db, &key(i)).is_empty(),
                "after {way}: a dropped put"
            );
        }
        assert_eq!(
            after, before,
            "after {way}: the numbers the dropped batch's records took, given back"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

/// The piece an open makes of a run in a partitioned store carries the last
/// partition's fence, so that the partitions below it stand untouched when
/// it is merged.
#[test]
fn a_run_an_open_took_is_a_piece_of_the_last_partition() {
    let d = scratch("piece-last");
    let opts = || Options {
        partition_bytes: Some(64 << 10),
        l0_trigger: 1,
        ..common::options()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    for b in 0..4 {
        ordered_batch(&mut db, b);
    }
    db.flush().unwrap();
    db.settle().unwrap();
    let parts = db.levels().0;
    assert!(parts > 1, "premise: {parts} partitions");
    db.hold_seal_landing(true);
    ordered_batch(&mut db, 4);
    db.crash();
    let mut db = Db::open(&d, inline(opts())).unwrap();
    // The segments by their names: in a store of one file the merges' are in
    // its data file, and the piece of a run is the run's file, in the
    // directory.
    let of = |kind: &str| -> Vec<String> {
        let mut of = names(&d, kind);
        of.extend(Db::one_names(&d));
        of.retain(|n| n.starts_with(kind) && n.ends_with(".sup"));
        of.sort();
        of
    };
    let (last, below): (Vec<_>, Vec<_>) =
        of("par-").into_iter().partition(|n| n.ends_with("-.sup"));
    assert_eq!((last.len(), below.len()), (1, parts - 1), "premise");
    let fence = |n: &str| n.split('-').nth(3).unwrap().to_string();
    let pieces = of("pcs-");
    assert_eq!(pieces.len(), 1, "{pieces:?}");
    assert_eq!(fence(&pieces[0]), fence(&last[0]), "{pieces:?}");
    assert!(of("seg-").is_empty());
    db.settle().unwrap();
    let after = of("par-");
    assert!(
        below.iter().all(|n| after.contains(n)),
        "a partition below the last was written again: {below:?}, {after:?}"
    );
    for b in 0..5 {
        assert!(holds(&db, b), "batch {b}");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
