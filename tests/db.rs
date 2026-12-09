//! The engine's contract: multivalue order across seals, a
//! model-checked read path, and the crash windows the module doc enumerates.
//! Every crash here is emulated the way `tests/known_bugs.rs` emulates them:
//! by constructing the exact on-disk state the window leaves behind, because
//! a clean result on a path a test never took proves nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use supdb::{Db, Isolation, Options, ReadAdvice, Reader};

mod common;
#[cfg(target_os = "linux")]
use common::cached_pages;
use common::{kv, manifest_v2_of, vf, without_the_clock, Watchdog};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The first byte at which two files a store left differ, `None` when they
/// are the same file. A segment (`.sup`) is compared without its clock; the
/// ordered index beside it, and everything else, byte for byte, since none
/// of it carries one.
fn first_difference(name: &str, a: &[u8], b: &[u8]) -> Option<usize> {
    if a.len() != b.len() {
        return Some(a.len().min(b.len()));
    }
    let (x, y) = if name.ends_with(".sup") {
        (without_the_clock(a), without_the_clock(b))
    } else {
        (a.to_vec(), b.to_vec())
    };
    x.iter().zip(&y).position(|(p, q)| p != q)
}

/// The manifest's two slots: the file names a
/// publish alternates between.
const MANIFEST_SLOTS: [&str; 2] = ["manifest", "manifest.alt"];

/// The publish sequence a manifest file carries: zero for a file from
/// before the slots, `None` for a missing, empty or unrecognised one.
fn manifest_seq_of(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < 17 || &bytes[..8] != b"SUPDBMAN" {
        return None;
    }
    match bytes[8] {
        1 => Some(0),
        2..=4 if bytes.len() >= 25 => Some(u64::from_le_bytes(bytes[9..17].try_into().unwrap())),
        _ => None,
    }
}

/// A manifest's names of this version, each with its pending flag
/// (`Options::manifest_pending`), read by `common::plain_slot`.
fn manifest_names_v4(bytes: &[u8]) -> Vec<(String, bool)> {
    assert_eq!(bytes[8], 4, "a version-4 manifest");
    common::plain_slot(bytes).expect("a whole slot").names
}

/// The newest manifest in `d`, by its publish sequence, with the slot it
/// is in: what an open reads.
fn newest_manifest(d: &std::path::Path) -> (PathBuf, Vec<u8>) {
    let mut best: Option<(u64, PathBuf, Vec<u8>)> = None;
    for slot in MANIFEST_SLOTS {
        let path = d.join(slot);
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if let Some(seq) = manifest_seq_of(&bytes) {
            if best.as_ref().is_none_or(|b| seq > b.0) {
                best = Some((seq, path, bytes));
            }
        }
    }
    let (_, path, bytes) = best.expect("a manifest");
    (path, bytes)
}

/// The newest manifest's bytes.
fn manifest_bytes(d: &std::path::Path) -> Vec<u8> {
    newest_manifest(d).1
}

/// The store's manifest put back to `bytes`, as a crash before the
/// publishes since would have left it: the other slot, which may hold a
/// newer one, is emptied, since an open takes the newest valid slot.
fn restore_manifest(d: &std::path::Path, bytes: &[u8]) {
    std::fs::write(d.join(MANIFEST_SLOTS[0]), bytes).unwrap();
    let alt = d.join(MANIFEST_SLOTS[1]);
    if alt.exists() {
        std::fs::write(&alt, b"").unwrap();
    }
}

/// Every manifest slot removed: a store from before manifests.
fn remove_manifests(d: &std::path::Path) {
    for slot in MANIFEST_SLOTS {
        let _ = std::fs::remove_file(d.join(slot));
    }
}

fn read_vec(db: &Reader, key: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let n = db.read_all(key, vf(&mut |v| out.push(v.to_vec()))).unwrap();
    // The number `read_all` returns is how many values it handed over. A
    // path that works the number out by another route than the one that
    // delivers the values (the point read through the ordered index asks
    // the segment for the values of a rank) is held to it by every read
    // in this file, and not only by the values compared.
    assert_eq!(
        n,
        out.len() as u64,
        "read_all's count against the values it delivered, key {:?}",
        String::from_utf8_lossy(key)
    );
    out
}

#[test]
fn values_come_back_in_append_order_across_seals() {
    let d = dir("order");
    let mut db = Db::create(&d, common::options()).unwrap();
    let mut model: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
    for round in 0u32..3 {
        for k in 0u32..50 {
            let key = format!("key-{k:04}").into_bytes();
            let val = format!("v{round}-{k}").into_bytes();
            db.append(&key, &val);
            model.entry(key).or_default().push(val);
        }
        db.commit().unwrap();
        db.seal().unwrap();
    }
    assert_eq!(db.segments(), 3);
    for (key, want) in &model {
        assert_eq!(
            &read_vec(&db, key),
            want,
            "key {}",
            String::from_utf8_lossy(key)
        );
    }
    db.close().unwrap();
}

#[test]
fn reads_see_uncommitted_and_unsealed_state() {
    let d = dir("ryw");
    let mut db = Db::create(&d, common::options()).unwrap();
    db.append(b"k", b"one");
    assert_eq!(
        read_vec(&db, b"k"),
        vec![b"one".to_vec()],
        "pre-commit read"
    );
    db.commit().unwrap();
    db.append(b"k", b"two");
    assert_eq!(read_vec(&db, b"k"), vec![b"one".to_vec(), b"two".to_vec()]);
}

#[test]
fn killed_before_first_seal_opens_from_the_wal_alone() {
    // P-E: no segment exists, only a WAL.
    let d = dir("preseal");
    let mut db = Db::create(&d, common::options()).unwrap();
    for i in 0u32..500 {
        db.append(format!("k{i}").as_bytes(), &i.to_le_bytes());
    }
    db.commit().unwrap();
    drop(db); // no close, no seal: the crash

    let db = Db::open(&d, common::options()).unwrap();
    assert_eq!(db.segments(), 0, "nothing was sealed");
    for i in 0u32..500 {
        assert_eq!(
            read_vec(&db, format!("k{i}").as_bytes()),
            vec![i.to_le_bytes().to_vec()]
        );
    }
}

#[test]
fn uncommitted_tail_is_lost_whole_and_committed_state_survives() {
    let d = dir("tail");
    let mut db = Db::create(&d, common::options()).unwrap();
    db.append(b"durable", b"yes");
    db.commit().unwrap();
    db.append(b"volatile", b"never-synced");
    drop(db); // pending buffer never reached the file

    let db = Db::open(&d, common::options()).unwrap();
    assert_eq!(read_vec(&db, b"durable"), vec![b"yes".to_vec()]);
    assert_eq!(read_vec(&db, b"volatile"), Vec::<Vec<u8>>::new());
}

#[test]
fn a_torn_tail_loses_its_batch_whole_and_earlier_batches_survive() {
    let d = dir("torn");
    // The WAL's own window: these keys arrive in order and would go
    // straight into a segment, so the WAL path is held on its arm.
    let mut db = Db::create(&d, wal_arm()).unwrap();
    db.append(b"a", b"1");
    db.commit().unwrap();
    db.append(b"b", b"2");
    db.append(b"c", b"3");
    db.commit().unwrap();
    let (_, _, tail) = db.wal_durable();
    drop(db);

    // Tear the tail: chop bytes off the WAL, the state a crash mid-write
    // leaves. The cut lands in the second batch's commit frame, so `b` is an
    // intact frame -- and it must NOT be served, because its batch never
    // committed. Before the commit frame existed this test expected the
    // intact frame back; that was a partial batch replayed as whole. The
    // cut is from the log's tail and not the file's end, which runs on in
    // the zeros a pre-write leaves (`Options::wal_ahead_bytes`).
    let wal = d.join("wal-00000000");
    let f = std::fs::OpenOptions::new().write(true).open(&wal).unwrap();
    f.set_len(tail - 3).unwrap();
    drop(f);

    let db = Db::open(&d, common::options()).unwrap();
    assert_eq!(
        read_vec(&db, b"a"),
        vec![b"1".to_vec()],
        "a committed batch survives"
    );
    assert_eq!(
        read_vec(&db, b"b"),
        Vec::<Vec<u8>>::new(),
        "the torn batch is gone whole"
    );
    assert_eq!(
        read_vec(&db, b"c"),
        Vec::<Vec<u8>>::new(),
        "the torn batch is gone whole"
    );
}

#[test]
fn a_transaction_is_all_or_nothing_and_sees_its_own_writes() {
    let d = dir("txn");
    let mut db = Db::create(&d, common::options()).unwrap();
    db.append(b"z", b"old");
    db.commit().unwrap();
    {
        let mut tx = db.begin();
        tx.append(b"x", b"1");
        tx.append(b"x", b"2");
        tx.delete(b"z");
        tx.append(b"z", b"new");
        let mut got = Vec::new();
        tx.read_all(b"x", vf(&mut |v| got.push(v.to_vec())))
            .unwrap();
        assert_eq!(
            got,
            vec![b"1".to_vec(), b"2".to_vec()],
            "read-your-writes inside"
        );
        let mut got = Vec::new();
        tx.read_all(b"z", vf(&mut |v| got.push(v.to_vec())))
            .unwrap();
        assert_eq!(
            got,
            vec![b"new".to_vec()],
            "a staged delete masks the store's values"
        );
        assert_eq!(tx.count(b"z").unwrap(), 1);
        assert_eq!(tx.count(b"x").unwrap(), 2);
        tx.abort();
    }
    assert!(
        read_vec(&db, b"x").is_empty(),
        "an aborted transaction leaves nothing"
    );
    assert_eq!(read_vec(&db, b"z"), vec![b"old".to_vec()]);
    {
        let mut tx = db.begin();
        tx.append(b"x", b"1");
        tx.append(b"x", b"2");
        tx.delete(b"z");
        tx.append(b"z", b"new");
        tx.commit().unwrap();
    }
    assert_eq!(read_vec(&db, b"x"), vec![b"1".to_vec(), b"2".to_vec()]);
    assert_eq!(read_vec(&db, b"z"), vec![b"new".to_vec()]);
    {
        let mut tx = db.begin();
        tx.append(b"y", b"gone");
        drop(tx);
    }
    assert!(
        read_vec(&db, b"y").is_empty(),
        "dropped without commit is abort"
    );
    drop(db);
    let db = Db::open(&d, common::options()).unwrap();
    assert_eq!(
        read_vec(&db, b"x"),
        vec![b"1".to_vec(), b"2".to_vec()],
        "committed, durably"
    );
    assert_eq!(read_vec(&db, b"z"), vec![b"new".to_vec()]);
    assert!(read_vec(&db, b"y").is_empty());
}

#[test]
fn crash_between_rename_and_wal_reset_does_not_duplicate() {
    // The window the segment file name exists for: the seal's segment is
    // in place and the manifest names it, then the process died before
    // the WAL reset. The WAL still holds every sealed record. (Before the
    // manifest from birth this staged the state one step earlier, the
    // segment renamed and named by nothing, and the open found it by
    // scanning the directory; that state is now the swept one, and
    // `a_segment_the_manifest_does_not_name_is_swept_and_its_wal_replayed`
    // has it.)
    let d = dir("renamewin");
    let mut db = Db::create(&d, common::options()).unwrap();
    for i in 0u32..40 {
        db.append(b"dup-window", &i.to_le_bytes());
    }
    db.commit().unwrap();

    // Emulate: copy the WAL aside, seal and land it (which resets the
    // WAL), then put the pre-seal WAL back. Disk state is now exactly
    // manifest-done, reset-lost.
    let wal = d.join("wal-00000000");
    let saved = std::fs::read(&wal).unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    drop(db);
    std::fs::write(&wal, &saved).unwrap();

    let db = Db::open(&d, common::options()).unwrap();
    assert_eq!(db.segments(), 1);
    let got = read_vec(&db, b"dup-window");
    assert_eq!(
        got.len(),
        40,
        "sealed records must not replay into duplicates"
    );
    for (i, v) in got.iter().enumerate() {
        assert_eq!(v, &(i as u32).to_le_bytes().to_vec());
    }
}

#[test]
fn reopen_after_seal_serves_both_old_and_new_writes() {
    let d = dir("reopen");
    let mut db = Db::create(&d, common::options()).unwrap();
    db.append(b"k", b"sealed");
    db.commit().unwrap();
    db.seal().unwrap();
    db.append(b"k", b"walled");
    db.commit().unwrap();
    drop(db); // crash with one segment and one live WAL record

    let mut db = Db::open(&d, common::options()).unwrap();
    assert_eq!(
        read_vec(&db, b"k"),
        vec![b"sealed".to_vec(), b"walled".to_vec()]
    );
    db.append(b"k", b"after");
    db.commit().unwrap();
    db.seal().unwrap();
    drop(db);

    let db = Db::open(&d, common::options()).unwrap();
    assert_eq!(
        read_vec(&db, b"k"),
        vec![b"sealed".to_vec(), b"walled".to_vec(), b"after".to_vec()],
        "order survives a second generation of seals"
    );
}

fn oracle(cursors: bool, upkeep: supdb::Upkeep) {
    let _ = oracle_in(
        &format!(
            "oracle-{}-{upkeep:?}",
            if cursors { "cursors" } else { "probes" }
        ),
        Options {
            cursor_merge: cursors,
            upkeep,
            ..common::options()
        },
    );
}

fn oracle_in(name: &str, opts: Options) -> supdb::db::SealWaits {
    // The differential model oracle: random appends, commits, seals, and
    // crash-reopens, checked against a HashMap after every reopen.
    // Uncommitted writes are trimmed from the model at a crash, which is the
    // durability contract.
    let d = dir(name);
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // What the seals did, summed over the reopens, for a wrapper to hold
    // its option to having been taken.
    let mut total = supdb::db::SealWaits::default();
    let add = |t: &mut supdb::db::SealWaits, w: supdb::db::SealWaits| {
        t.wal_rotations += w.wal_rotations;
        t.rotated_unsynced += w.rotated_unsynced;
        t.publishes += w.publishes;
    };
    let mut model: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
    let mut uncommitted: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    let mut state = 0x5eedu64;
    let mut rng = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for step in 0..2_000u32 {
        let key = format!("k{}", rng() % 97).into_bytes();
        // One op in twenty is a delete.
        if rng() % 20 == 0 {
            db.delete(&key);
            uncommitted.push((key, None));
        } else {
            let val = format!("v{step}").into_bytes();
            db.append(&key, &val);
            uncommitted.push((key, Some(val)));
        }
        match rng() % 100 {
            0..=9 => {
                db.commit().unwrap();
                apply(&mut model, &mut uncommitted);
            }
            10..=12 => {
                db.commit().unwrap();
                apply(&mut model, &mut uncommitted);
                db.seal().unwrap();
            }
            13 => {
                add(&mut total, db.seal_waits());
                drop(db); // crash: uncommitted appends vanish
                uncommitted.clear();
                db = match Db::open(&d, opts.clone()) {
                    Ok(db) => db,
                    Err(e) => {
                        let mut files: Vec<String> = std::fs::read_dir(&d)
                            .unwrap()
                            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                            .collect();
                        files.sort();
                        panic!("open failed at step {step}: {e}; dir = {files:?}");
                    }
                };
                for (k, want) in &model {
                    assert_eq!(&read_vec(&db, k), want, "after crash at step {step}");
                }
            }
            _ => {}
        }
    }
    db.commit().unwrap();
    apply(&mut model, &mut uncommitted);
    for (k, want) in &model {
        assert_eq!(&read_vec(&db, k), want);
    }
    // The scan agrees with the point reads: every live key, every live
    // value, and no key whose values were all deleted.
    let mut scanned: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| scanned.entry(k.to_vec()).or_default().push(v.to_vec())),
    )
    .unwrap();
    let live: HashMap<Vec<u8>, Vec<Vec<u8>>> = model
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(scanned, live, "the scan must agree with the model");
    add(&mut total, db.seal_waits());
    total
}

/// Apply a committed batch to the model: an append pushes, a delete clears.
fn apply(model: &mut HashMap<Vec<u8>, Vec<Vec<u8>>>, batch: &mut Vec<(Vec<u8>, Option<Vec<u8>>)>) {
    for (k, v) in batch.drain(..) {
        let e = model.entry(k).or_default();
        match v {
            Some(v) => e.push(v),
            None => e.clear(),
        }
    }
}

#[test]
fn model_oracle_over_random_ops_and_crashes() {
    oracle(true, supdb::Upkeep::Inline);
}

/// The same oracle with the writer's upkeep on a thread: every reopen is
/// a drop, which stops the thread with the upkeep lent or home.
#[test]
fn the_oracle_holds_with_the_upkeep_on_a_thread() {
    oracle(true, supdb::Upkeep::Background(3));
}

/// And at the level that ships, where no commit holds: the thread's
/// passes run beside the writer's commits rather than between them.
#[test]
fn the_oracle_holds_with_the_upkeep_never_held_for() {
    oracle(true, supdb::Upkeep::Background(1));
}

/// And with the freeze that swaps the tables and leaves their carry to
/// the next look at the log (`Options::freeze_settles` off).
#[test]
fn the_oracle_holds_with_the_carry_left_to_the_next_look() {
    let _ = oracle_in(
        "oracle-lazyfreeze",
        Options {
            freeze_settles: false,
            upkeep: supdb::Upkeep::Background(1),
            ..common::options()
        },
    );
}

/// And on a buffered store, whose commits near reads file a burst's
/// batch themselves (`Options::upkeep_inline_bursts`) and lend the thread
/// only the batches too small to wake it for.
#[test]
fn the_oracle_holds_on_a_buffered_store_filing_its_bursts() {
    let _ = oracle_in(
        "oracle-inlinebursts",
        Options {
            upkeep_inline_bursts: true,
            sync: supdb::SyncPolicy::EveryN(u32::MAX),
            upkeep: supdb::Upkeep::Background(1),
            ..common::options()
        },
    );
}

/// And the same store lending every batch, the shape before it.
#[test]
fn the_oracle_holds_on_a_buffered_store_that_lends_every_batch() {
    let _ = oracle_in(
        "oracle-lendbursts",
        Options {
            upkeep_inline_bursts: false,
            sync: supdb::SyncPolicy::EveryN(u32::MAX),
            upkeep: supdb::Upkeep::Background(1),
            ..common::options()
        },
    );
}

/// A look that passes a table drops it from `State::replaced` where the
/// state stands, with the seal's snapshot copy it holds, and not at the
/// next publish: a store only read after its writes may publish nothing
/// for seconds, and a replaced memtable and its copy, a hundred megabytes
/// each at ten million keys, stood through a pass of scans for a look that
/// had come. The thread is held before its pass while a table freezes and
/// lands, so the table is kept for a look that has not come; the look --
/// the thread's pass, or the scan that takes the upkeep home -- then
/// leaves nothing kept, with no publish between.
#[test]
fn a_look_drops_the_tables_it_passed_before_any_publish() {
    let d = dir("look-drops-replaced");
    let mut db = Db::create(
        &d,
        Options {
            upkeep: supdb::Upkeep::Background(1),
            seal_bytes: 64 << 10,
            ..common::options()
        },
    )
    .unwrap();
    let put = |db: &mut Db, i: u32, v: &str| {
        db.append(format!("k{:08}", i).as_bytes(), v.as_bytes());
    };
    for i in 0..20_000 {
        put(&mut db, i, "a");
    }
    db.commit().unwrap();
    db.sync().unwrap();
    // A scan makes the forms and the look the tables are kept for.
    let mut n = 0;
    db.scan(b"", 100, kv(&mut |_, _| n += 1)).unwrap();
    assert!(n > 0);
    db.hold_upkeep_pass(true);
    let (_, _, lives0, _) = db.upkeep_abandon_state();
    let landed0 = db.tables_landed();
    let t = std::time::Instant::now();
    let mut i = 0u32;
    while db.upkeep_abandon_state().2 == lives0 {
        assert!(t.elapsed().as_secs() < 60, "no freeze");
        for _ in 0..100 {
            put(&mut db, (i * 37) % 20_000, "b");
            i += 1;
        }
        db.commit().unwrap();
    }
    // The table the loop froze, and not the load's, whose landing may come
    // inside the loop: the count of landings moved for the load's table in
    // every run of this test and for the frozen one in none, until the
    // frozen one landed under the look it was written to precede.
    while db.frozen_tables() > 0 || db.tables_landed() == landed0 {
        assert!(t.elapsed().as_secs() < 60, "the frozen table never landed");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let (_, kept, lives, look) = db.upkeep_abandon_state();
    assert!(
        kept >= 1 && look < lives,
        "a table kept for the look that has not come: kept {kept}, lives {lives}, look {look}"
    );
    let landed = db.tables_landed();
    db.hold_upkeep_pass(false);
    let mut n = 0;
    db.scan(b"", 100, kv(&mut |_, _| n += 1)).unwrap();
    assert!(n > 0);
    let (_, kept, lives_now, look) = db.upkeep_abandon_state();
    assert_eq!(
        (kept, look, lives_now, db.tables_landed()),
        (0, lives, lives, landed),
        "the look dropped the tables it passed, with no publish between"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The store the two tests below start from: loaded, drained and scanned,
/// with nothing of the load's in flight, the upkeep thread held before its
/// pass, and writes made until a table froze. Answers the store, `lives`
/// at the freeze and the landings counted before it.
fn frozen_under_a_held_look(
    name: &str,
    before: impl Fn(&Db),
) -> (Db, std::path::PathBuf, u64, u64) {
    let d = dir(name);
    let mut db = Db::create(
        &d,
        Options {
            upkeep: supdb::Upkeep::Background(1),
            seal_bytes: 64 << 10,
            ..common::options()
        },
    )
    .unwrap();
    let put = |db: &mut Db, i: u32, v: &str| {
        db.append(format!("k{:08}", i).as_bytes(), v.as_bytes());
    };
    for i in 0..20_000 {
        put(&mut db, i, "a");
    }
    db.commit().unwrap();
    db.sync().unwrap();
    let mut n = 0;
    db.scan(b"", 100, kv(&mut |_, _| n += 1)).unwrap();
    assert!(n > 0);
    // Every landing of the load's behind it, so that the next table a
    // landing retires is the one frozen below.
    db.settle().unwrap();
    db.hold_upkeep_pass(true);
    before(&db);
    let (_, _, lives0, _) = db.upkeep_abandon_state();
    let landed0 = db.tables_landed();
    let t = std::time::Instant::now();
    let mut i = 0u32;
    while db.upkeep_abandon_state().2 == lives0 {
        assert!(t.elapsed().as_secs() < 60, "no freeze");
        for _ in 0..100 {
            put(&mut db, (i * 37) % 20_000, "b");
            i += 1;
        }
        db.commit().unwrap();
    }
    let (_, kept, lives, look) = db.upkeep_abandon_state();
    assert!(
        kept >= 1 && look < lives,
        "a table kept for the look that has not come: kept {kept}, lives {lives}, look {look}"
    );
    (db, d, lives, landed0)
}

/// A landing that read where the look stood, copied the kept tables into
/// the state it made, and swapped that state in after a look had passed
/// them brings none of them back. The look drops its tables from the
/// state it holds, which is the one the landing replaces; the landing's
/// copy was made before, and without its trim after the swap the table
/// and the seal's snapshot copy of it stood in the new state until the
/// next look, whenever that came. The landing is held between its copy
/// and its swap, the look made, and the landing let go.
#[test]
fn a_landing_that_swaps_after_a_look_keeps_none_of_the_tables_the_look_passed() {
    let (db, d, lives, landed0) =
        frozen_under_a_held_look("look-then-swap", |db| db.hold_landing_swap(true));
    let t = std::time::Instant::now();
    while !db.landing_holding() {
        assert!(t.elapsed().as_secs() < 60, "no landing reached its swap");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(db.tables_landed(), landed0, "the landing has not swapped");
    db.hold_upkeep_pass(false);
    let mut n = 0;
    db.scan(b"", 100, kv(&mut |_, _| n += 1)).unwrap();
    assert!(n > 0);
    let (_, kept, _, look) = db.upkeep_abandon_state();
    assert_eq!(
        (kept, look),
        (0, lives),
        "the look dropped the tables it passed"
    );
    db.hold_landing_swap(false);
    while db.tables_landed() == landed0 {
        assert!(t.elapsed().as_secs() < 60, "the held landing never swapped");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let (_, kept, lives_now, look) = db.upkeep_abandon_state();
    assert_eq!(
        (kept, look, lives_now),
        (0, lives, lives),
        "the landing's state keeps nothing the look had passed"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The other order: a look that took its state, and stores where it stands
/// after a landing has replaced that state, drops its tables from the
/// state that stands as well as from its own. The landing read the look's
/// old position and trimmed by it after its swap, both before the look
/// stored the new one, so only the look can drop them. The seal is held
/// before it writes, the look held before its store, the seal let go, and
/// the look let go once the landing has published.
#[test]
fn a_look_over_a_state_a_landing_replaced_drops_its_tables_from_the_state_that_stands() {
    let (db, d, lives, landed0) =
        frozen_under_a_held_look("swap-then-look", |db| db.hold_seal_landing(true));
    assert_eq!(
        db.tables_landed(),
        landed0,
        "the frozen table's seal is held"
    );
    let landing = db.look_after_a_landing();
    db.hold_upkeep_pass(false);
    let mut n = 0;
    db.scan(b"", 100, kv(&mut |_, _| n += 1)).unwrap();
    assert!(n > 0);
    assert!(
        landing.join().unwrap(),
        "a look waited and a landing published under it"
    );
    let (_, kept, lives_now, look) = db.upkeep_abandon_state();
    assert_eq!(
        (kept, look, lives_now, db.tables_landed()),
        (0, lives, lives, landed0 + 1),
        "the state the landing published keeps nothing the look passed"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A thread the writes have outrun gives its forms up until the next scan:
/// with one table kept for its look and the
/// thread held before its pass while the writer freezes tables past it, the
/// publish asks, the thread gives the forms up as its pass begins, the store
/// is far from reads until it is scanned, and the scan reads every key's
/// values as written. The thread is held through the seam rather than bet
/// to fall behind, which it does out of core and not here.
#[test]
fn an_upkeep_thread_the_writes_outran_gives_its_forms_up_until_a_scan() {
    let d = dir("upkeep-abandon");
    let mut db = Db::create(
        &d,
        Options {
            upkeep: supdb::Upkeep::Background(1),
            upkeep_keep_bytes: 1,
            seal_bytes: 64 << 10,
            ..common::options()
        },
    )
    .unwrap();
    type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;
    fn put(db: &mut Db, model: &mut Model, i: u32, v: &str) {
        let k = format!("k{:08}", i).into_bytes();
        db.append(&k, v.as_bytes());
        model.entry(k).or_default().push(v.as_bytes().to_vec());
    }
    let mut model = Model::new();
    for i in 0..20_000 {
        put(&mut db, &mut model, i, "a");
    }
    db.commit().unwrap();
    db.sync().unwrap();
    // A scan makes the forms and the look the tables are kept for.
    let mut n = 0;
    db.scan(b"", 100, kv(&mut |_, _| n += 1)).unwrap();
    assert!(n > 0);
    for i in (0..20_000).step_by(7) {
        put(&mut db, &mut model, i, "b");
    }
    db.commit().unwrap();
    db.hold_upkeep_pass(true);
    let mut asked = false;
    for round in 0..400u32 {
        for j in 0..100 {
            put(&mut db, &mut model, (round * 131 + j * 17) % 20_000, "c");
        }
        db.commit().unwrap();
        if db.upkeep_abandon_state().0 {
            asked = true;
            break;
        }
    }
    let (_, kept, lives, look) = db.upkeep_abandon_state();
    assert!(
        asked,
        "a publish keeping fewer tables than the look is behind asks: kept {kept}, lives {lives}, look {look}"
    );
    assert_eq!(kept, 1, "one table kept for the look");
    db.hold_upkeep_pass(false);
    let t = std::time::Instant::now();
    while db.upkeep_abandons() == 0 {
        assert!(
            t.elapsed().as_secs() < 60,
            "the thread never gave its forms up"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(db.upkeep_outran(), "outrun until a scan");
    let mut scanned: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| scanned.entry(k.to_vec()).or_default().push(v.to_vec())),
    )
    .unwrap();
    assert!(
        scanned == model,
        "the scan after the forms were given up reads every write"
    );
    assert!(!db.upkeep_outran(), "a scan ends the outrun");
    // Filed again from here: writes after the scan read back through it.
    for i in (0..20_000).step_by(11) {
        put(&mut db, &mut model, i, "d");
    }
    db.commit().unwrap();
    let mut again: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| again.entry(k.to_vec()).or_default().push(v.to_vec())),
    )
    .unwrap();
    assert!(again == model, "and the scans after it");
    assert!(db.upkeep_abandons() >= 1);
}

/// And the pass's own pin asks: a pass held pinned while a table the writer
/// froze lands holds that table, and nobody else does, so with one table's
/// worth allowed the pass gives its forms up as it goes on, though its look
/// is current and the writer asked nothing. Out of core that pass is the one
/// that resolves a key a major fault for seconds.
#[test]
fn an_upkeep_pass_that_pins_a_landed_table_gives_its_forms_up() {
    let d = dir("upkeep-abandon-pinned");
    let mut db = Db::create(
        &d,
        Options {
            upkeep: supdb::Upkeep::Background(1),
            upkeep_keep_bytes: 1,
            seal_bytes: 64 << 10,
            ..common::options()
        },
    )
    .unwrap();
    type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;
    fn put(db: &mut Db, model: &mut Model, i: u32, v: &str) {
        let k = format!("k{:08}", i).into_bytes();
        db.append(&k, v.as_bytes());
        model.entry(k).or_default().push(v.as_bytes().to_vec());
    }
    let mut model = Model::new();
    for i in 0..20_000 {
        put(&mut db, &mut model, i, "a");
    }
    db.commit().unwrap();
    db.sync().unwrap();
    let mut n = 0;
    db.scan(b"", 100, kv(&mut |_, _| n += 1)).unwrap();
    assert!(n > 0);
    db.hold_upkeep_pinned(true);
    // A commit lends a pass, which the thread begins and holds pinned.
    let t = std::time::Instant::now();
    let mut i = 0u32;
    while !db.upkeep_holding() {
        assert!(t.elapsed().as_secs() < 60, "the thread never began a pass");
        put(&mut db, &mut model, i % 20_000, "b");
        i += 1;
        db.commit().unwrap();
    }
    // One freeze past the pin, and its landing: the look is a table behind,
    // which one table kept covers, so the writer asks nothing.
    let (_, _, lives0, _) = db.upkeep_abandon_state();
    let landed0 = db.tables_landed();
    while db.upkeep_abandon_state().2 == lives0 {
        assert!(t.elapsed().as_secs() < 60, "no freeze");
        for _ in 0..100 {
            put(&mut db, &mut model, (i * 37) % 20_000, "c");
            i += 1;
        }
        db.commit().unwrap();
    }
    while db.tables_landed() == landed0 {
        assert!(t.elapsed().as_secs() < 60, "the frozen table never landed");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let (asked, kept, lives, look) = db.upkeep_abandon_state();
    assert!(
        !asked,
        "the writer asks nothing: kept {kept}, lives {lives}, look {look}"
    );
    assert_eq!(db.upkeep_abandons(), 0);
    db.hold_upkeep_pinned(false);
    while db.upkeep_abandons() == 0 {
        assert!(
            t.elapsed().as_secs() < 60,
            "the pass never gave its forms up"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(db.upkeep_abandons_pinned(), 1, "the pin's own ask");
    assert!(db.upkeep_outran());
    let mut scanned = Model::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| scanned.entry(k.to_vec()).or_default().push(v.to_vec())),
    )
    .unwrap();
    assert!(scanned == model, "the scan after reads every write");
    assert!(!db.upkeep_outran());
}

/// And a settle hears the ask between the writes it applies
/// (`Options::settle_apply_looks`): a pass held inside its apply, pinned,
/// as an apply that faults on every write is, while a table the writer
/// froze lands behind the pin, gives its forms up at its next look there,
/// before the batch is done; with the look off the same hold ends in the
/// batch's end, nothing heard inside it.
/// The batch is a burst's under the held log, lent to the thread with
/// reads around and filed by it (the commit's own filing off, as in the
/// test above). Both halves run, and the scan after each reads every
/// write.
#[test]
fn a_settle_hears_the_ask_between_the_writes_it_applies() {
    for looks in [true, false] {
        let d = dir(&format!("apply-looks-{looks}"));
        let mut db = Db::create(
            &d,
            Options {
                upkeep: supdb::Upkeep::Background(1),
                upkeep_keep_bytes: 1,
                seal_bytes: 64 << 10,
                partition_bytes: Some(256 << 10),
                seal_max_pct: 0,
                forms_settle_every: false,
                forms_settle_builds: false,
                // The held log, whose bursts are lent and never waited
                // for (`Options::held_bursts_lend`): a store that syncs
                // paces its writer behind the thread, which the hold
                // would hold too.
                sync: supdb::SyncPolicy::Explicit,
                settle_apply_looks: looks,
                ..common::options()
            },
        )
        .unwrap();
        let keys = 20_000u32;
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        let mut want: HashMap<u32, String> = HashMap::new();
        for k in 0..keys {
            db.append(&key(k), b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(db.levels().0 > 0, "partitions for the forms to hang on");
        let check = |db: &Reader, want: &HashMap<u32, String>, when: &str| {
            let mut seen = 0u32;
            db.scan(
                &key(0),
                keys as usize,
                kv(&mut |k, v| {
                    let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                    let expect = want.get(&kn).map_or("0", |s| s.as_str());
                    assert_eq!(std::str::from_utf8(v).unwrap(), expect, "key {kn} {when}");
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, keys, "every key {when}");
        };
        check(&db, &want, "before the burst");
        // The first commit after a scan files its batch at the commit.
        db.put(&key(0), b"w");
        want.insert(0, "w".to_string());
        db.commit().unwrap();
        db.settle().unwrap();
        let settled0 = db.settle_density()[1];
        // A burst's batches, lent to the thread, which files them and
        // holds at its apply's first look.
        db.hold_upkeep_applying(true);
        let t = std::time::Instant::now();
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let mut round = 0u32;
        while !db.upkeep_holding() {
            assert!(
                t.elapsed().as_secs() < 60,
                "looks {looks}: the thread never held inside an apply"
            );
            for _ in 0..1000 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                db.put(&key(k), format!("b{round}").as_bytes());
                want.insert(k, format!("b{round}"));
            }
            db.commit().unwrap();
            round += 1;
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(db.upkeep_abandons(), 0, "looks {looks}");
        // One freeze past the pin, and its landing: what the pass's own
        // pin holds and nobody else does.
        let (_, _, lives0, _) = db.upkeep_abandon_state();
        let landed0 = db.tables_landed();
        while db.upkeep_abandon_state().2 == lives0 {
            assert!(t.elapsed().as_secs() < 60, "looks {looks}: no freeze");
            for _ in 0..100 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                db.put(&key(k), b"c");
                want.insert(k, "c".to_string());
            }
            db.commit().unwrap();
        }
        while db.tables_landed() == landed0 {
            assert!(
                t.elapsed().as_secs() < 60,
                "looks {looks}: the frozen table never landed"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(
            db.upkeep_abandons(),
            0,
            "looks {looks}: held, nothing heard yet"
        );
        db.hold_upkeep_applying(false);
        if looks {
            while db.upkeep_abandons() == 0 {
                assert!(
                    t.elapsed().as_secs() < 60,
                    "the pass never gave its forms up"
                );
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert_eq!(db.settle_apply_abandons(), 1, "heard inside the apply");
            assert!(db.upkeep_outran());
        }
        // The thread's pass joined: off, the batch ran to its end with the
        // ask unheard inside it, whatever a look after it made of the ask.
        db.settle().unwrap();
        assert_eq!(
            db.settle_apply_abandons(),
            u64::from(looks),
            "looks {looks}: heard inside the apply where it looks, and only there"
        );
        // And the apply stopped there: the keys settled are the groups it
        // entered before its look, short of the thousand-write batch it
        // held in, where the apply that hears nothing settles that batch.
        let settled = db.settle_density()[1] - settled0;
        if looks {
            assert!(settled < 256, "stopped at its look: {settled} keys settled");
        } else {
            assert!(
                settled >= 900,
                "the batch applied whole: {settled} keys settled"
            );
        }
        check(&db, &want, "after the pass");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A burst's batch lent to the upkeep thread while reads are around is
/// filed by the thread at once, and not left to the first scan after it as
/// the backlog bound would leave it: the bound is set past the burst here,
/// so the bound alone would file nothing. A mix's commits of a hundred, as
/// many of them, are no burst, since the measure is the commit's own size
/// and not the sum lent. The scans after each read every key as the model
/// has it.
#[test]
fn a_burst_lent_to_the_upkeep_thread_is_filed_before_the_first_scan() {
    let run = |name: &str| {
        let d = dir(name);
        let mut db = Db::create(
            &d,
            Options {
                upkeep: supdb::Upkeep::Background(1),
                // The bound unreachable by the burst below: 50% of 20,000.
                forms_settle_backlog_pct: 50,
                partition_bytes: Some(256 << 10),
                seal_max_pct: 0,
                // The burst's filing left to the backlog bound and the first scan, the shape before a commit near reads filed its own
                // (`Options::forms_settle_every` and `forms_settle_builds` off).
                forms_settle_every: false,
                forms_settle_builds: false,
                ..common::options()
            },
        )
        .unwrap();
        let keys = 20_000u32;
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        let mut want: HashMap<u32, String> = HashMap::new();
        for k in 0..keys {
            db.append(&key(k), b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(db.levels().0 > 0, "partitions for the forms to hang on");
        let check = |db: &Reader, want: &HashMap<u32, String>, when: &str| {
            let mut seen = 0u32;
            db.scan(
                &key(0),
                keys as usize,
                kv(&mut |k, v| {
                    let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                    let expect = want.get(&kn).map_or("0", |s| s.as_str());
                    assert_eq!(std::str::from_utf8(v).unwrap(), expect, "key {kn} {when}");
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, keys, "every key {when}");
        };
        // Reads around: a scan over the store, and the forms it leaves.
        check(&db, &want, "before the burst");
        // The first commit after a scan files its batch whatever the bound
        // (the blocks touched since the scan are published by the first
        // commit a scan precedes), so one write spends that before the
        // burst and the burst meets the bound alone.
        db.put(&key(0), b"w");
        want.insert(0, "w".to_string());
        db.commit().unwrap();
        db.settle().unwrap();
        let settled = |db: &mut Db| db.settle_density()[1];
        let before = settled(&mut db);
        // The burst: three batches of a thousand, each past the wake and
        // all of them under the bound.
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        for round in 0..3u32 {
            for _ in 0..1000 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                db.put(&key(k), format!("b{round}").as_bytes());
                want.insert(k, format!("b{round}"));
            }
            db.commit().unwrap();
        }
        // The thread's passes joined and the upkeep home, nothing of the
        // backlog settled by this call.
        db.settle().unwrap();
        let by_thread = settled(&mut db) - before;
        check(&db, &want, "after the burst");
        let by_scan = settled(&mut db) - before - by_thread;
        let h = db.reader().unwrap();
        check(&h, &want, "through a handle after the burst");
        // A mix's commits: the scan's term spent as above, then five
        // commits of a hundred, lent one after another and never a burst.
        db.put(&key(1), b"w");
        want.insert(1, "w".to_string());
        db.commit().unwrap();
        db.settle().unwrap();
        let before = settled(&mut db);
        for round in 0..5u32 {
            for _ in 0..100 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                db.put(&key(k), format!("m{round}").as_bytes());
                want.insert(k, format!("m{round}"));
            }
            db.commit().unwrap();
        }
        db.settle().unwrap();
        let small_by_thread = settled(&mut db) - before;
        check(&db, &want, "after the small commits");
        (by_thread, by_scan, small_by_thread)
    };
    // A settle counts a key once, so three thousand writes drawn at random
    // from twenty thousand keys are two to three hundred short of three
    // thousand, and fewer settled in one than in three.
    let (thread, scan, small) = run("burst-filed");
    assert!(
        thread > 2_500 && scan == 0,
        "the thread filed the burst before the scan: thread {thread}, scan {scan}"
    );
    assert_eq!(
        small, 0,
        "five commits of a hundred are a mix's, not filed by the thread"
    );
}

/// A pass the writer wants its upkeep back from gives it back at the pass's
/// next step (`Options::upkeep_yields`), the rest of the commit's writes the
/// writer's own to file at its look. The thread's pass is held inside until
/// a burst of sixty thousand writes is lent and the pass has begun, released
/// as the scan asks for the upkeep, and the scan reads every key as written:
/// with the yield the pass is cut, and without it -- the default -- the scan
/// waits the whole pass out and no pass is cut.
#[test]
fn a_pass_the_writer_wants_its_upkeep_back_from_yields_at_its_next_step() {
    let run = |name: &str, yields: bool| {
        let d = dir(name);
        let mut db = Db::create(
            &d,
            Options {
                upkeep: supdb::Upkeep::Background(1),
                upkeep_yields: yields,
                partition_bytes: Some(256 << 10),
                seal_max_pct: 0,
                ..common::options()
            },
        )
        .unwrap();
        let keys = 100_000u32;
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        let mut want: HashMap<u32, &str> = HashMap::new();
        for k in 0..keys {
            db.append(&key(k), b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(db.levels().0 > 0, "partitions for the forms to hang on");
        let check = |db: &Reader, want: &HashMap<u32, &str>, when: &str| {
            let mut seen = 0u32;
            db.scan(
                &key(0),
                keys as usize,
                kv(&mut |k, v| {
                    let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                    let expect = want.get(&kn).copied().unwrap_or("0");
                    assert_eq!(std::str::from_utf8(v).unwrap(), expect, "key {kn} {when}");
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, keys, "every key {when}");
        };
        // Reads around, and the forms a scan leaves.
        check(&db, &want, "before the burst");
        // The thread's next pass holds inside, pinned, until released.
        db.hold_upkeep_pinned(true);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..60_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let k = (x % keys as u64) as u32;
            db.put(&key(k), b"b");
            want.insert(k, "b");
        }
        db.commit().unwrap();
        let t = std::time::Instant::now();
        while !db.upkeep_holding() {
            assert!(
                t.elapsed() < std::time::Duration::from_secs(20),
                "the pass began"
            );
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
        // Released as the scan asks for the upkeep: the pass runs on into
        // the burst's sixty thousand writes with the writer wanting it.
        db.hold_upkeep_pinned(false);
        check(&db, &want, "after the burst");
        let c = db.upkeep_counts();
        let h = db.reader().unwrap();
        check(&h, &want, "through a handle after the burst");
        // Passes cut short, and the microseconds the writer waited.
        (c[8], c[3])
    };
    let (cut_on, wait_on) = run("pass-yield-on", true);
    let (cut_off, wait_off) = run("pass-yield-off", false);
    eprintln!("yield: cut {cut_on} waited {wait_on} us; whole: cut {cut_off} waited {wait_off} us");
    assert!(
        cut_on >= 1,
        "the pass gave the upkeep back at a step: cut {cut_on}, waited {wait_on} us"
    );
    assert_eq!(
        cut_off, 0,
        "without the yield no pass is cut: waited {wait_off} us"
    );
}

/// The builder ahead builds a partition's blocks only where the page cache
/// holds at least nine tenths of the pages a build reads
/// (the kernel's answer, or the test's seam `ZInject::set_records_resident`):
/// out of core a partition the bound has pushed out is read from the
/// device, a round trip a page, for scans that read a few of its blocks.
/// Every partition read as half resident, the builder skips them all,
/// counted, builds nothing, and the scans build their own blocks; read as
/// resident whole, it builds every partition, as it does in core. The keys
/// read right either way.
#[test]
fn the_builder_ahead_leaves_the_partitions_whose_pages_are_not_in_memory() {
    let run = |name: &str, share: f64| {
        let d = dir(name);
        let inject = std::sync::Arc::new(supdb::ZInject::new());
        inject.set_records_resident(share);
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 1 << 20,
                partition_bytes: Some(2 << 10),
                l0_trigger: 64,
                scan_block_cache: true,
                scan_cache_ahead: true,
                scan_cache_ahead_min_blocks: 0,
                // The builder at the state's first scan, the one this
                // test makes.
                ahead_in_core_scans_div: 0,
                zpages_inject: Some(inject),
                // In memory, as `a_builder_ahead_of_the_reader_fills_the_cache`.
                zpages: supdb::ZPages::Auto,
                ..common::options()
            },
        )
        .unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in (0..1200).step_by(3) {
            m.append(&mut db, &key(k), &format!("p{k}"));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        let parts = db.levels().0;
        assert!(parts > 1);
        for k in (0..1200).step_by(3) {
            m.append(&mut db, &key(k), "r1");
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        // The first scan over the published state starts the builder;
        // `settle` waits for it.
        let mut sink = 0usize;
        db.scan(key(0).as_bytes(), 3, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        db.settle().unwrap();
        let cold = db.ahead_cold();
        let built = db.forms_events()[10];
        m.check(&db, "every key right whatever the builder left");
        (parts as u64, cold, built)
    };
    let (parts, cold_skipped, cold_built) = run("ahead-cold", 0.5);
    let (_, warm_skipped, warm_built) = run("ahead-warm", 1.0);
    assert_eq!(
        (cold_skipped, cold_built),
        (parts, 0),
        "every partition read as half resident is left to the scans"
    );
    assert_eq!(warm_skipped, 0, "none left where the pages are in memory");
    assert!(
        warm_built > 0,
        "the builder built where the pages are in memory"
    );
}

/// The complete-table fill of a pass on the upkeep thread gives the writer
/// its upkeep back at the fill's next block once the writer wants it, the
/// settle before it standing and the pass published. The store: reads
/// around from one short scan, so no block holds a form but the one it
/// walked; a burst over every block is lent, and the thread's pass holds
/// inside until the scan asks for the upkeep, so the pass settles the
/// burst whole and begins its fill -- a form for every block of the store
/// -- with the writer wanting it, and the scan reads every key as written.
/// The fill stops at a block and the pass is whole, since the fill's yield
/// is not the pass's (`upkeep_yields`).
#[test]
fn a_fill_the_writer_wants_its_upkeep_back_from_stops_at_its_next_block() {
    const KEYS: u32 = 300_000;
    let run = |name: &str| {
        let d = dir(name);
        let mut db = Db::create(
            &d,
            Options {
                upkeep: supdb::Upkeep::Background(1),
                // The fill is the commit's where no builder ahead runs.
                scan_cache_ahead: false,
                partition_bytes: Some(256 << 10),
                seal_max_pct: 0,
                ..common::options()
            },
        )
        .unwrap();
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        let mut want: HashMap<u32, &str> = HashMap::new();
        for k in 0..KEYS {
            db.append(&key(k), b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(db.levels().0 > 0, "partitions for the forms to hang on");
        let check = |db: &Reader, want: &HashMap<u32, &str>, when: &str| {
            let mut seen = 0u32;
            db.scan(
                &key(0),
                KEYS as usize,
                kv(&mut |k, v| {
                    let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                    let expect = want.get(&kn).copied().unwrap_or("0");
                    assert_eq!(std::str::from_utf8(v).unwrap(), expect, "key {kn} {when}");
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, KEYS, "every key {when}");
        };
        // Reads around: one short scan by the writer, which forms the one
        // block it walks and no other.
        let mut n = 0usize;
        db.scan(&key(0), 8, kv(&mut |_, _| n += 1)).unwrap();
        assert_eq!(n, 8);
        // The thread's next pass holds inside, pinned, until released: a
        // burst over every block lent to it, every block of the store the
        // fill's to form after the settle.
        db.hold_upkeep_pinned(true);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..200_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let k = (x % KEYS as u64) as u32;
            db.put(&key(k), b"b");
            want.insert(k, "b");
        }
        db.commit().unwrap();
        let t = std::time::Instant::now();
        while !db.upkeep_holding() {
            assert!(
                t.elapsed() < std::time::Duration::from_secs(20),
                "the pass began"
            );
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
        // Released as the scan asks for the upkeep: the pass settles the
        // burst whole and begins its fill with the writer wanting it.
        db.hold_upkeep_pinned(false);
        check(&db, &want, "after the burst");
        let (steps, walked, _passes, cuts) = db.pass_steps();
        let c = db.upkeep_counts();
        let h = db.reader().unwrap();
        check(&h, &want, "through a handle after the burst");
        // Fills cut for the writer, the blocks the fill walked, its builds'
        // microseconds, and the passes cut short.
        (cuts, walked, steps[3], c[8])
    };
    let (cuts, walked, build, short) = run("fill-yield");
    eprintln!("fill yield: cut {cuts} walked {walked} built {build} us");
    assert!(
        cuts >= 1,
        "the fill stopped at a block for the writer: cut {cuts}, walked {walked}"
    );
    assert_eq!(
        short, 0,
        "the pass is not cut short: the fill's yield is not the pass's"
    );
}

/// The upkeep thread's fill is left for a later pass while the writer has
/// posted a newer commit: a burst over every block is lent and the
/// thread's pass holds inside, a second burst is posted behind it, and the
/// held pass, released, settles the first burst and leaves its fill
/// (`Db::fill_deferred`); the pass after, caught up with nothing posted,
/// fills the store, every block walked. The scans read every key as the
/// second burst wrote it, through the writer and through a handle. The
/// syncing pace is off here, so that the second commit posts and returns
/// where the paced one would wait for the held thread.
#[test]
fn a_fill_with_a_newer_commit_posted_is_left_for_the_pass_caught_up() {
    const KEYS: u32 = 300_000;
    let run = |name: &str| {
        let d = dir(name);
        let mut db = Db::create(
            &d,
            Options {
                upkeep: supdb::Upkeep::Background(1),
                upkeep_pace_syncs_bp: 0,
                scan_cache_ahead: false,
                partition_bytes: Some(256 << 10),
                seal_max_pct: 0,
                ..common::options()
            },
        )
        .unwrap();
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        let mut want: HashMap<u32, &str> = HashMap::new();
        for k in 0..KEYS {
            db.append(&key(k), b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(db.levels().0 > 0, "partitions for the forms to hang on");
        let check = |db: &Reader, want: &HashMap<u32, &str>, when: &str| {
            let mut seen = 0u32;
            db.scan(
                &key(0),
                KEYS as usize,
                kv(&mut |k, v| {
                    let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                    let expect = want.get(&kn).copied().unwrap_or("0");
                    assert_eq!(std::str::from_utf8(v).unwrap(), expect, "key {kn} {when}");
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, KEYS, "every key {when}");
        };
        let mut n = 0usize;
        db.scan(&key(0), 8, kv(&mut |_, _| n += 1)).unwrap();
        assert_eq!(n, 8);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut burst = |db: &mut Db, want: &mut HashMap<u32, &str>, v: &'static str| {
            for _ in 0..100_000 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % KEYS as u64) as u32;
                db.put(&key(k), v.as_bytes());
                want.insert(k, v);
            }
            db.commit().unwrap();
        };
        db.hold_upkeep_pinned(true);
        burst(&mut db, &mut want, "b");
        let t = std::time::Instant::now();
        while !db.upkeep_holding() {
            assert!(
                t.elapsed() < std::time::Duration::from_secs(20),
                "the pass began"
            );
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
        // The second burst posted behind the held pass.
        burst(&mut db, &mut want, "c");
        db.hold_upkeep_pinned(false);
        // The thread's passes run out with no reader asking: the fill of
        // the pass caught up walks the store.
        let blocks = u64::from(KEYS / 64);
        let t = std::time::Instant::now();
        while db.pass_steps().1 < blocks {
            assert!(
                t.elapsed() < std::time::Duration::from_secs(60),
                "a fill walked the store: {:?}",
                db.pass_steps()
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let deferred = db.fill_deferred();
        check(&db, &want, "after the bursts");
        let h = db.reader().unwrap();
        check(&h, &want, "through a handle after the bursts");
        deferred
    };
    let deferred = run("fill-skip");
    assert!(
        deferred >= 1,
        "the held pass left its fill with a newer commit posted: {deferred}"
    );
}

/// A fill the upkeep thread leaves for a later pass
/// (`Reader::fill_deferred`) is that pass's to make whatever
/// it has to file. A commit's writes are lent and the thread's pass holds
/// inside it; a commit with nothing staged, which adds nothing to the
/// log, is posted behind the held pass; released, the pass settles the
/// writes and leaves its fill, and the pass for the empty commit has no
/// backlog to be due by. It fills the store all the same, every block
/// walked, since the fill is owed (`Db::fill_owed_due`). Before the fill
/// was kept as owed, the later pass was due by its own backlog or by a
/// burst's batch near reads and by nothing else, so a fill left before a
/// commit that filed nothing was made by no pass and the store's forms
/// waited for a scan to build them. The shape that reaches it as the
/// store ships: a mix's small commit near reads.
#[test]
fn a_fill_left_for_a_later_pass_is_made_by_a_pass_with_nothing_to_file() {
    const KEYS: u32 = 40_000;
    let run = |name: &str, batch: u32| {
        let d = dir(name);
        let mut db = Db::create(
            &d,
            Options {
                upkeep: supdb::Upkeep::Background(1),
                // Unpaced, so that a commit posts and returns where a
                // paced one would wait for the held thread.
                upkeep_pace_syncs_bp: 0,
                scan_cache_ahead: false,
                partition_bytes: Some(256 << 10),
                seal_max_pct: 0,
                ..common::options()
            },
        )
        .unwrap();
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        for k in 0..KEYS {
            db.append(&key(k), b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        assert!(db.levels().0 > 0, "{name}: partitions for the forms");
        // Reads around: a scan over the store before the writes.
        let mut n = 0usize;
        db.scan(&key(0), 8, kv(&mut |_, _| n += 1)).unwrap();
        assert_eq!(n, 8);
        let built0 = db.blocks_built().1;
        let walked0 = db.pass_steps().1;
        let _held = Watchdog::arm("the held pass or a commit behind it never returned");
        db.hold_upkeep_pinned(true);
        let mut want: HashMap<u32, &str> = HashMap::new();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..batch {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let k = (x % KEYS as u64) as u32;
            db.put(&key(k), b"b");
            want.insert(k, "b");
        }
        db.commit().unwrap();
        // The thread takes the commit at its next poll and holds inside
        // the pass; no commit is made while it is awaited, since one with
        // writes behind the pass would be due by them.
        let t = std::time::Instant::now();
        while !db.upkeep_holding() {
            assert!(
                t.elapsed() < std::time::Duration::from_secs(20),
                "{name}: the pass began"
            );
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
        // Nothing staged: a commit that adds nothing to the log, posted
        // behind the pass in flight.
        db.commit().unwrap();
        db.hold_upkeep_pinned(false);
        // The thread brought to the last commit named, no reader asking.
        db.settle().unwrap();
        let did = format!(
            "steps {:?}, upkeep {:?}, refusals {:?}",
            db.pass_steps(),
            db.upkeep_counts(),
            db.settle_refusals()
        );
        assert!(
            db.fill_deferred() >= 1,
            "{name}: the held pass left its fill with the empty commit behind it: {did}"
        );
        assert!(
            db.fill_owed_due() >= 1,
            "{name}: the empty commit's pass was due by the fill owed alone: {did}"
        );
        assert!(
            db.pass_steps().1 - walked0 >= u64::from(KEYS / 64),
            "{name}: the fill the held pass left was made by no pass: {did}"
        );
        assert!(
            db.blocks_built().1 > built0,
            "{name}: no form was built over the writes: {did}"
        );
        let check = |db: &Reader, when: &str| {
            let mut seen = 0u32;
            db.scan(
                &key(0),
                KEYS as usize,
                kv(&mut |k, v| {
                    let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                    let expect = want.get(&kn).copied().unwrap_or("0");
                    assert_eq!(
                        std::str::from_utf8(v).unwrap(),
                        expect,
                        "{name}: key {kn} {when}"
                    );
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, KEYS, "{name}: every key {when}");
        };
        check(&db, "after the writes");
        let h = db.reader().unwrap();
        check(&h, "through a handle after the writes");
    };
    run("fill-owed-near", 100);
}

/// The probe merge stays behind `cursor_merge` as the comparison arm -- and
/// a path only one arm exercises is a path nothing tests.
#[test]
fn the_probe_merge_arm_passes_the_same_oracle() {
    oracle(false, supdb::Upkeep::Inline);
}

/// The oracle with seals that take their end from the live WAL
/// (`seal_rotates_wal` off) and a log small enough to rotate by size
/// every few commits: files that span landed seals, files closed and
/// retired by the next seal's landing, and crash-reopens between every
/// one of those, each replaying from the manifest's covered sequence.
#[test]
fn the_oracle_holds_with_seals_that_keep_the_wal() {
    let w = oracle_in(
        "oracle-walseq",
        Options {
            seal_rotates_wal: false,
            seal_bytes: 2 << 10,
            ..common::options()
        },
    );
    assert!(w.wal_rotations > 0, "the log rotated by size: {w:?}");
    assert_eq!(w.rotated_unsynced, 0, "{w:?}");
}

/// And under the shape (`adaptive_shape`), whose landings promote and
/// shape: seals that keep the WAL beside the shaping's merges, under
/// random writes and crashes. Deferral is not here: at this cadence the
/// seals are too small to hold the slot at a threshold commit, and an
/// oracle that sets the option without reaching it would claim a path
/// it never took; `a_commit_past_the_threshold_keeps_writing_while_a_seal_holds_the_slot`
/// holds a seal to take it.
#[test]
fn the_oracle_holds_under_the_shape_with_seals_that_keep_the_wal() {
    let w = oracle_in(
        "oracle-shape-walseq",
        Options {
            seal_rotates_wal: false,
            adaptive_shape: true,
            seal_bytes: 2 << 10,
            ..common::options()
        },
    );
    assert!(w.wal_rotations > 0 && w.publishes > 0, "{w:?}");
}

/// The names of the live segment files, sorted. A promoted piece keeps the
/// id the seal gave it; a merge writes a fresh one, so the id in the name is
/// what tells the two apart on disk.
fn seg_names(d: &std::path::Path) -> Vec<String> {
    common::seg_names(d)
}

/// A flush that leaves one full-range piece promotes it instead of merging.
///
/// The merge it used to fall through to read that piece back and wrote it out
/// again as one partition over the same range -- a quarter of the load window
/// at 100k keys, and half the device bytes the store wrote. The store this
/// leaves has to be the one the merge would have left, so this checks the
/// shape and every value, not just that it was fast.
#[test]
fn a_lone_piece_is_promoted_rather_than_rewritten() {
    let d = dir("promote-one");
    let mut db = Db::create(&d, common::options()).unwrap();
    let mut model: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
    for k in 0u32..2_000 {
        let key = format!("key-{k:05}").into_bytes();
        let val = format!("v-{k}").into_bytes();
        db.append(&key, &val);
        model.insert(key, vec![val]);
    }
    db.commit().unwrap();
    db.flush().unwrap();

    let names = seg_names(&d);
    assert_eq!(names.len(), 1, "one piece in, one partition out: {names:?}");
    assert!(names[0].starts_with("par-"), "left unrouted: {names:?}");
    // Id 0 is the one the seal allocated. A merge would have taken the next.
    assert!(
        names[0].starts_with("par-00000000-"),
        "rewritten by a merge rather than promoted: {names:?}"
    );
    assert_eq!(db.segments(), 1);
    for (key, want) in &model {
        assert_eq!(
            &read_vec(&db, key),
            want,
            "key {}",
            String::from_utf8_lossy(key)
        );
    }
    let mut seen = Vec::new();
    db.scan(b"", model.len(), kv(&mut |k, _| seen.push(k.to_vec())))
        .unwrap();
    let mut want: Vec<Vec<u8>> = model.keys().cloned().collect();
    want.sort();
    assert_eq!(
        seen, want,
        "the promoted partition does not scan in key order"
    );
    db.close().unwrap();
}

/// The same flush, with a tombstone in the piece: promotion keeps the file as
/// it is and a tombstone has to be collected, so this one must still merge.
#[test]
fn a_lone_piece_holding_a_tombstone_still_merges() {
    let d = dir("promote-tomb");
    let mut db = Db::create(&d, common::options()).unwrap();
    for k in 0u32..2_000 {
        db.append(
            format!("key-{k:05}").as_bytes(),
            format!("v-{k}").as_bytes(),
        );
    }
    db.commit().unwrap();
    db.delete(b"key-00042");
    db.commit().unwrap();
    db.flush().unwrap();

    let names = seg_names(&d);
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(
        !names[0].starts_with("par-00000000-"),
        "promoted a piece carrying a tombstone: {names:?}"
    );
    assert!(
        read_vec(&db, b"key-00042").is_empty(),
        "the delete came back"
    );
    assert_eq!(read_vec(&db, b"key-00041"), vec![b"v-41".to_vec()]);
    assert_eq!(read_vec(&db, b"key-00043"), vec![b"v-43".to_vec()]);
    db.close().unwrap();
}

/// A point read over a store with tombstones in every kind of source --
/// level-0 pieces carrying puts, a frozen table held short of its landing
/// with deletes and appends, and the live table over both -- answers the
/// model with the tombstone pass's probes kept for the reads after it:
/// through the writer, whose reads honour no watermark, and
/// through a handle, whose live table is bounded by its mark; `read_all`
/// and `count` both, every key the model has touched and one no source
/// holds.
#[test]
fn a_point_read_over_tombstones_in_every_source_answers_from_one_probe_of_each() {
    let name = "probes-once";
    let d = dir(name);
    let mut db = Db::create(&d, common::options()).unwrap();
    let mut m = ScanModel::default();
    for k in 0u32..3000 {
        m.append(&mut db, &format!("key-{k:05}"), &format!("v0-{k}"));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    // Two pieces of puts, each a delete and an append.
    for round in 1..=2u32 {
        for k in (round..3000u32).step_by(7) {
            let key = format!("key-{k:05}");
            m.delete(&mut db, &key);
            m.append(&mut db, &key, &format!("v{round}-{k}"));
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
    }
    let pieces = seg_names(&d)
        .iter()
        .filter(|n| !n.starts_with("par-"))
        .count();
    assert!(pieces >= 2, "{name}: the pieces: {:?}", seg_names(&d));
    // A frozen table with deletes and appends, its landing held.
    db.hold_seal_landing(true);
    for k in (0..3000u32).step_by(11) {
        m.delete(&mut db, &format!("key-{k:05}"));
    }
    for k in (5..3000u32).step_by(13) {
        m.append(&mut db, &format!("key-{k:05}"), &format!("v3-{k}"));
    }
    db.commit().unwrap();
    db.seal().unwrap();
    assert_eq!(db.frozen_tables(), 1, "{name}: the frozen table");
    // The live table over it: puts, second values and a key nothing
    // older holds.
    for k in (3..3000u32).step_by(5) {
        let key = format!("key-{k:05}");
        m.delete(&mut db, &key);
        m.append(&mut db, &key, &format!("v4-{k}"));
    }
    for k in (1..3000u32).step_by(17) {
        m.append(&mut db, &format!("key-{k:05}"), &format!("v5-{k}"));
    }
    m.append(&mut db, "key-99999", "past-the-end");
    db.commit().unwrap();
    let h = db.reader().unwrap();
    let mut keys: Vec<Vec<u8>> = m.vals.keys().cloned().collect();
    keys.push(b"key-77777x".to_vec());
    for k in &keys {
        let want = m.vals.get(k).cloned().unwrap_or_default();
        let lossy = String::from_utf8_lossy(k);
        assert_eq!(read_vec(&db, k), want, "{name}: the writer reads {lossy}");
        assert_eq!(read_vec(&h, k), want, "{name}: the handle reads {lossy}");
        assert_eq!(
            db.count(k).unwrap(),
            want.len() as u64,
            "{name}: the writer counts {lossy}"
        );
        assert_eq!(
            h.count(k).unwrap(),
            want.len() as u64,
            "{name}: the handle counts {lossy}"
        );
    }
    drop(h);
    db.hold_seal_landing(false);
    db.settle().unwrap();
    db.close().unwrap();
}

fn ord_names(d: &std::path::Path) -> Vec<String> {
    common::ord_names(d)
}

/// Checked as it is read (`KeyCheck::AtFirstRead`), an open takes a
/// level-0 piece's Bloom and tombstone flags from the facts its ordered
/// index carries rather than walking the piece, whose keys it does not
/// verify (`Db::level0_facts_walked`). An index damaged on the device -- a
/// flipped byte, in its heads or in its facts, as a power cut leaves an
/// index a merge wrote unsynced -- or missing is no refusal: the piece is
/// opened verifying its keys, as an open that checks at the open does, and
/// walked for its facts, the index is rebuilt and counted
/// (`Db::ord_rebuilt`), written again with its facts as the writer wrote
/// it, and every key and every deletion reads as written.
#[test]
fn a_store_checked_at_first_read_takes_its_pieces_facts_from_their_indexes() {
    let opts = |check: supdb::KeyCheck| Options {
        compact: false,
        key_check: check,
        ..common::files(common::options())
    };
    let d = dir("ord-first-use");
    // Written under the check at first read: its pieces' indexes carry
    // their facts (`KeyCheck::AtFirstRead`).
    let mut db = Db::create(&d, opts(supdb::KeyCheck::AtFirstRead)).unwrap();
    for k in 0u32..2_000 {
        db.append(
            format!("key-{k:05}").as_bytes(),
            format!("v-{k}").as_bytes(),
        );
    }
    db.commit().unwrap();
    for k in (0u32..2_000).step_by(7) {
        db.delete(format!("key-{k:05}").as_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let pieces = db.levels().1;
    assert!(pieces >= 2, "pieces in the fan: {:?}", db.levels());
    db.close().unwrap();
    let ords = ord_names(&d);
    let written: Vec<Vec<u8>> = ords
        .iter()
        .map(|n| std::fs::read(d.join(n)).unwrap())
        .collect();
    let reads_whole = |db: &Db| {
        let mut n = 0usize;
        db.scan(
            b"",
            usize::MAX,
            kv(&mut |k, val| {
                n += 1;
                let i: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                assert!(
                    !i.is_multiple_of(7),
                    "deleted key {} read back",
                    String::from_utf8_lossy(k)
                );
                assert_eq!(val, format!("v-{i}").as_bytes());
            }),
        )
        .unwrap();
        assert_eq!(n, 2_000 - 2_000usize.div_ceil(7));
        assert_eq!(read_vec(db, b"key-00500"), vec![b"v-500".to_vec()]);
        assert!(read_vec(db, b"key-00497").is_empty());
        // A scan from inside the keys' range: a seek of every index past the
        // prefix check, which a scan from the empty key is answered by.
        let mut got = Vec::new();
        db.scan(b"key-01000", 3, kv(&mut |k, _| got.push(k.to_vec())))
            .unwrap();
        assert_eq!(
            got,
            [
                b"key-01000".to_vec(),
                b"key-01002".to_vec(),
                b"key-01003".to_vec()
            ]
        );
    };

    // Whole: every piece's facts from its index, and nothing rebuilt.
    let db = Db::open(&d, opts(supdb::KeyCheck::AtFirstRead)).unwrap();
    assert_eq!(
        db.level0_facts_walked(),
        (0, pieces as u64),
        "the facts from the indexes"
    );
    reads_whole(&db);
    assert_eq!(db.ord_rebuilt(), 0);
    drop(db);

    // Damaged, in the heads and in the facts: opened, the pieces walked,
    // every index rebuilt and counted, and read right.
    for (n, bytes) in ords.iter().zip(&written) {
        let mut damaged = bytes.clone();
        // A byte of the heads, and the last byte before the checksum,
        // which in a piece's index is its facts' own checksum.
        let heads = 64 + 8 * 3;
        damaged[heads] ^= 0x40;
        let last = damaged.len() - 5;
        damaged[last] ^= 0x40;
        std::fs::write(d.join(n), &damaged).unwrap();
    }
    let db = Db::open(&d, opts(supdb::KeyCheck::AtFirstRead)).unwrap();
    assert_eq!(
        db.level0_facts_walked(),
        (pieces as u64, pieces as u64),
        "facts that do not check out are walked for"
    );
    assert_eq!(db.ord_rebuilt(), ords.len() as u64, "every index rebuilt");
    reads_whole(&db);
    drop(db);
    for (n, bytes) in ords.iter().zip(&written) {
        assert_eq!(
            &std::fs::read(d.join(n)).unwrap(),
            bytes,
            "{n} written again otherwise than its writer wrote it"
        );
    }
    let db = Db::open(&d, opts(supdb::KeyCheck::AtFirstRead)).unwrap();
    assert_eq!(db.level0_facts_walked(), (0, pieces as u64), "facts again");
    assert_eq!(db.ord_rebuilt(), 0);
    drop(db);

    // Missing: the same, the indexes written as the writer wrote them.
    for n in &ords {
        std::fs::remove_file(d.join(n)).unwrap();
    }
    let db = Db::open(&d, opts(supdb::KeyCheck::AtFirstRead)).unwrap();
    assert_eq!(db.ord_rebuilt(), ords.len() as u64);
    reads_whole(&db);
    drop(db);
    for (n, bytes) in ords.iter().zip(&written) {
        assert_eq!(
            &std::fs::read(d.join(n)).unwrap(),
            bytes,
            "{n} rebuilt differently"
        );
    }
    let db = Db::open(&d, opts(supdb::KeyCheck::AtOpen)).unwrap();
    reads_whole(&db);
    assert_eq!(db.ord_rebuilt(), 0, "the rebuilt files read whole");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A level-0 piece's facts are bound to the piece by the CRC of its key
/// section's checksum row (`piece_facts`): an index is otherwise bound by
/// its key count alone, and an index another piece of that count wrote --
/// here two pieces' indexes swapped, each whole and checking out -- carries
/// a Bloom of the other's keys, which would answer this piece's keys
/// absent. Checked at first read, the open walks each piece for its own
/// facts (`Db::level0_facts_walked`), writes its index again from its keys,
/// as its writer wrote it, takes that one and counts it rebuilt
/// (`Db::ord_rebuilt`); every key reads, and the next open takes the
/// facts.
#[test]
fn a_pieces_facts_in_another_pieces_index_are_not_taken() {
    let opts = Options {
        compact: false,
        key_check: supdb::KeyCheck::AtFirstRead,
        ..common::files(common::options())
    };
    let d = dir("ord-facts-misplaced");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Two pieces of one key count: each batch a delete of a key nothing
    // holds, so neither is named a partition.
    for batch in ["a", "b"] {
        for k in 0u32..1_000 {
            db.append(
                format!("key-{batch}-{k:05}").as_bytes(),
                format!("v-{batch}-{k}").as_bytes(),
            );
        }
        db.delete(format!("gone-{batch}").as_bytes());
        db.commit().unwrap();
        db.flush().unwrap();
    }
    assert_eq!(db.levels().1, 2, "two pieces: {:?}", db.levels());
    db.close().unwrap();
    let ords = ord_names(&d);
    assert_eq!(ords.len(), 2, "two indexes: {ords:?}");
    let written: Vec<Vec<u8>> = ords
        .iter()
        .map(|n| std::fs::read(d.join(n)).unwrap())
        .collect();
    assert_ne!(written[0], written[1]);
    let reads_whole = |db: &Db| {
        for batch in ["a", "b"] {
            for k in (0u32..1_000).step_by(37) {
                assert_eq!(
                    read_vec(db, format!("key-{batch}-{k:05}").as_bytes()),
                    vec![format!("v-{batch}-{k}").into_bytes()],
                    "key-{batch}-{k:05}"
                );
            }
            assert!(read_vec(db, format!("gone-{batch}").as_bytes()).is_empty());
        }
        let mut n = 0usize;
        db.scan(b"", usize::MAX, kv(&mut |_, _| n += 1)).unwrap();
        assert_eq!(n, 2_000);
        let mut got = Vec::new();
        db.scan(b"key-b-00500", 2, kv(&mut |k, _| got.push(k.to_vec())))
            .unwrap();
        assert_eq!(got, [b"key-b-00500".to_vec(), b"key-b-00501".to_vec()]);
    };

    // Whole and in place: the facts taken, nothing walked.
    let db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(
        db.level0_facts_walked(),
        (0, 2),
        "the facts from the indexes"
    );
    reads_whole(&db);
    drop(db);

    // Swapped: each index whole, its key count the piece's, its facts
    // another piece's.
    std::fs::write(d.join(&ords[0]), &written[1]).unwrap();
    std::fs::write(d.join(&ords[1]), &written[0]).unwrap();
    let db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(
        db.level0_facts_walked(),
        (2, 2),
        "another piece's facts are walked for"
    );
    assert_eq!(db.ord_rebuilt(), 2, "another piece's index is rebuilt");
    reads_whole(&db);
    drop(db);
    for (n, bytes) in ords.iter().zip(&written) {
        assert_eq!(
            &std::fs::read(d.join(n)).unwrap(),
            bytes,
            "{n} written again otherwise than its writer wrote it"
        );
    }
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(db.level0_facts_walked(), (0, 2), "facts again");
    assert_eq!(db.ord_rebuilt(), 0);
    reads_whole(&db);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A level-0 piece's facts hold a Bloom keyed by the piece's own hash
/// (`BLOOM_SIG` 2): facts written under another signature -- a release
/// whose filter was filled by FNV-1a, signature 1, and so answers this
/// engine's keys by words it never set -- are refused though their
/// checksums hold, and the piece is walked for its own (`Db::level0_facts_walked`),
/// its index written again with them; every key reads.
#[test]
fn a_pieces_facts_under_another_blooms_signature_are_walked_for() {
    let opts = Options {
        compact: false,
        key_check: supdb::KeyCheck::AtFirstRead,
        ..common::files(common::options())
    };
    let d = dir("ord-facts-sig");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0u32..1_000 {
        db.append(format!("key-{k:05}").as_bytes(), b"v");
    }
    db.delete(b"gone");
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels().1, 1, "a piece: {:?}", db.levels());
    db.close().unwrap();
    let ords = ord_names(&d);
    assert_eq!(ords.len(), 1);
    let path = d.join(&ords[0]);
    let written = std::fs::read(&path).unwrap();
    let word = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let (at, len) = (word(&written, 40) as usize, word(&written, 48) as usize);
    assert!(len > 0, "premise: the index carries facts");
    assert_eq!(word(&written, at), 2, "premise: the facts' signature is 2");
    // Signature 1, with both checksums made to hold over it.
    let mut forged = written.clone();
    forged[at..at + 8].copy_from_slice(&1u64.to_le_bytes());
    let facts_crc = common::crc32c_from(0, &forged[at..at + len - 4]);
    forged[at + len - 4..at + len].copy_from_slice(&facts_crc.to_le_bytes());
    let body = forged.len() - 4;
    let file_crc = common::crc32c_from(0, &forged[..body]);
    forged[body..].copy_from_slice(&file_crc.to_le_bytes());
    std::fs::write(&path, &forged).unwrap();
    let db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(db.ord_rebuilt(), 0, "premise: the forged index opens whole");
    assert_eq!(
        db.level0_facts_walked(),
        (1, 1),
        "facts under another signature walked for"
    );
    for k in (0u32..1_000).step_by(13) {
        assert_eq!(
            read_vec(&db, format!("key-{k:05}").as_bytes()),
            vec![b"v".to_vec()],
            "key {k}"
        );
    }
    drop(db);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        written,
        "the index written again as its writer wrote it"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Checked at first read, a piece made of a run of ordered ingest carries
/// its facts in its index wherever its finish runs -- an open's finish of
/// a run a crash left and a drain's close on the writer
/// (`Options::close_readable_inline`), as a seal's own finish does -- so
/// the next open takes them and walks none of its pieces
/// (`Db::level0_facts_walked`).
#[test]
fn a_runs_piece_carries_its_facts_wherever_it_is_finished() {
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    let opts = Options {
        key_check: supdb::KeyCheck::AtFirstRead,
        ..common::files(common::options())
    };
    let reopened = |d: &std::path::Path, n: u32, what: &str| {
        let db = Db::open(d, opts.clone()).unwrap();
        let (walked, pieces) = db.level0_facts_walked();
        assert!(pieces >= 1, "{what}: a piece: {:?}", db.levels());
        assert_eq!(walked, 0, "{what}: the facts from the indexes");
        assert_eq!(db.ord_rebuilt(), 0, "{what}");
        for k in 0..n {
            assert_eq!(
                read_vec(&db, &key(k)),
                vec![drain_value(&key(k))],
                "{what}: {k}"
            );
        }
        db.close().unwrap();
    };

    // A run a crash left, finished by the open.
    let d = dir("run-facts-recovered");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let keys: Vec<Vec<u8>> = (0..300).map(key).collect();
    drain_load(&mut db, &keys);
    db.crash();
    assert!(!direct_temps(&d).is_empty(), "a run left open");
    let db = Db::open(&d, opts.clone()).unwrap();
    assert!(direct_temps(&d).is_empty(), "the run finished");
    assert_eq!(db.levels().1, 1, "the run a piece: {:?}", db.levels());
    // Crashed again, so that nothing after the open moves the piece.
    db.crash();
    reopened(&d, 300, "recovered");
    let _ = std::fs::remove_dir_all(&d);

    // A drain closed on the writer, over a partition the run is above, the
    // flush leaving its piece a piece (`Options::partition_on_flush`,
    // `Options::promote`).
    let d = dir("run-facts-inline");
    let mut db = Db::create(
        &d,
        Options {
            partition_on_flush: false,
            promote: false,
            ..opts.clone()
        },
    )
    .unwrap();
    let keys: Vec<Vec<u8>> = (0..3000).map(key).collect();
    drain_load(&mut db, &keys[..1500]);
    db.flush().unwrap();
    db.settle().unwrap();
    let inline = db.seal_waits().closes_inline;
    drain_load(&mut db, &keys[1500..]);
    db.flush().unwrap();
    assert_eq!(
        db.seal_waits().closes_inline,
        inline + 1,
        "{:?}",
        db.seal_waits()
    );
    assert!(db.levels().1 >= 1, "the run a piece: {:?}", db.levels());
    // Crashed once the piece is named durably, so that no close's work
    // moves it.
    wait_for("the seal's durable landing", || !db.in_flight().0);
    db.crash();
    reopened(&d, 3000, "closed inline");
    let _ = std::fs::remove_dir_all(&d);
}

/// A frozen table is probed by its own hash, whatever table is live over
/// it. A hashed table folds a sixteen-byte key's two words where every
/// other key takes its FNV word, and an ordered
/// table, the live one while a run of ordered ingest is open, folds none:
/// the general read hashed the key once by the live table and probed the
/// frozen tables with it, so beside an open run a frozen table's sixteen-
/// byte keys were absent to every read and count -- an append read as the
/// values before it, a delete as not made. Here: a partition, a hashed
/// table of appends and deletes frozen with its seal's landing held, and
/// a run opened above the store's greatest key, read through the writer
/// and through a handle, at sixteen bytes and a byte either side.
#[test]
fn a_frozen_tables_sixteen_byte_key_is_read_beside_an_open_run() {
    for width in [15usize, 16, 17] {
        let d = dir(&format!("frozen-fold-beside-run-{width}"));
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 1 << 20,
                ..common::options()
            },
        )
        .unwrap();
        let key = |k: u32| format!("k{k:0w$}", w = width - 1).into_bytes();
        assert_eq!(key(0).len(), width);
        let n = 300u32;
        for k in 0..n {
            db.append(&key(k), b"old");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        // The hashed table: a second value for some keys and a delete of
        // others, frozen, its seal's landing held so it stays a table.
        db.hold_seal_landing(true);
        for k in (0..n).step_by(7) {
            db.append(&key(k), b"new");
        }
        for k in (3..n).step_by(7) {
            db.delete(&key(k));
        }
        db.commit().unwrap();
        db.seal().unwrap();
        assert_eq!(
            db.frozen_tables(),
            1,
            "{width}: the table is frozen, its landing held"
        );
        // The run: keys above every key of the store, into an ordered
        // table that is the live one from here.
        for k in n..n + 20 {
            db.append(&key(k), b"run");
        }
        db.commit().unwrap();
        assert!(
            db.run_synced_bytes().is_some(),
            "{width}: a run of ordered ingest is open over the frozen table"
        );
        let h = db.reader().unwrap();
        for (what, r) in [("the writer", &*db), ("a handle", &h)] {
            for k in 0..n + 20 {
                let want: Vec<Vec<u8>> = if k >= n {
                    vec![b"run".to_vec()]
                } else if k % 7 == 0 {
                    vec![b"old".to_vec(), b"new".to_vec()]
                } else if k % 7 == 3 {
                    Vec::new()
                } else {
                    vec![b"old".to_vec()]
                };
                assert_eq!(read_vec(r, &key(k)), want, "{width}: {what}: key {k}");
                assert_eq!(
                    r.count(&key(k)).unwrap(),
                    want.len() as u64,
                    "{width}: {what}: the count of key {k}"
                );
            }
        }
        drop(h);
        db.hold_seal_landing(false);
        db.settle().unwrap();
    }
}

/// A damaged key index fails the open: a byte flipped anywhere in a named
/// segment's key section -- here at a spread of places through it -- and
/// the store is refused, in words that name the segment, with every file of
/// its directory as it was found; put back, the store opens as itself. The
/// section is verified against its checksum row at every open of a store
/// in the clear (`Blob::open_with`), and nothing else stands in for it: an
/// ordered index or a form file is rebuilt, a key section is not.
#[test]
fn a_flipped_byte_in_a_named_segments_key_section_refuses_the_open() {
    let d = dir("key-section-damaged");
    // A store of files: the test cuts a segment by its name.
    let opts = common::files(common::options());
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    for k in 0..3000u32 {
        let key = format!("key-{k:06}").into_bytes();
        let v = format!("v{k}").into_bytes();
        db.put(&key, &v);
        model.insert(key, v);
        if k % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    let seg = common::seg_names(&d)
        .into_iter()
        .max_by_key(|n| std::fs::metadata(d.join(n)).unwrap().len())
        .expect("a named segment");
    let path = d.join(&seg);
    let clean = std::fs::read(&path).unwrap();
    let (off, len) = {
        let b = supdb::Blob::open(supdb::bytes::VecBytes(clean.clone())).unwrap();
        assert!(b.index_checksummed(), "the premise: a checksum row");
        (b.index_offset() as usize, b.index_bytes())
    };
    let files = || {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                let b = std::fs::read(e.path()).unwrap_or_default();
                (n, b)
            })
            .collect();
        v.sort();
        v
    };
    let mut tried = 0;
    for at in (off..off + len).step_by((len / 13).max(1)) {
        let mut bytes = clean.clone();
        bytes[at] ^= 0x10;
        std::fs::write(&path, &bytes).unwrap();
        let before = files();
        let e = Db::open(&d, opts.clone())
            .err()
            .unwrap_or_else(|| panic!("a flip at {} of the key section opened", at - off));
        assert!(
            e.to_string().contains(&seg),
            "the refusal names the damaged segment {seg}: {e}"
        );
        assert!(files() == before, "a refused open changed the directory");
        tried += 1;
    }
    assert!(tried >= 10, "the flips tried: {tried}");
    std::fs::write(&path, &clean).unwrap();
    let db = Db::open(&d, opts).unwrap();
    let mut got = BTreeMap::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| {
            got.insert(k.to_vec(), v.to_vec());
        }),
    )
    .unwrap();
    assert_eq!(got, model, "put back, the store opens as itself");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Every live segment has an ordered index, and one the open finds
/// missing, damaged or describing another segment is rebuilt from the
/// segment's keys, byte for byte, and counted.
///
/// There is deliberately no fallback to `Blob::seek`. A reader that quietly
/// took the slow path when the index was missing would answer correctly
/// forever and never say so -- the shape of every gate this repository has
/// broken. The index is a function of the segment's keys and nothing else,
/// so the open composes it again as the writer did and `ord_rebuilt` says
/// it happened; that is what lets the writer leave its fsync out
/// (`Options::ord_durable`), since a crash can then leave the index
/// missing or torn beside a segment the manifest names. The store here
/// has a piece with tombstones, whose keys the rebuild must take as the
/// writer did, flagged or not.
#[test]
fn a_segment_whose_ordered_index_is_missing_or_damaged_rebuilds_it_at_open() {
    // No merge, so the tombstones' piece stays a piece beside the run's
    // partition instead of folding into it.
    let no_merge = || Options {
        compact: false,
        ..common::files(common::options())
    };
    let d = dir("ord-required");
    let mut db = Db::create(&d, no_merge()).unwrap();
    for k in 0u32..2_000 {
        db.append(
            format!("key-{k:05}").as_bytes(),
            format!("v-{k}").as_bytes(),
        );
    }
    db.commit().unwrap();
    for k in (0u32..2_000).step_by(7) {
        db.delete(format!("key-{k:05}").as_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let segs = seg_names(&d);
    let ords = ord_names(&d);
    assert_eq!(
        ords.len(),
        segs.len(),
        "one index a segment: {segs:?} {ords:?}"
    );
    assert!(ords.len() >= 2, "a piece beside the run: {segs:?}");
    assert_eq!(read_vec(&db, b"key-00500"), vec![b"v-500".to_vec()]);
    assert!(read_vec(&db, b"key-00497").is_empty());
    assert_eq!(db.ord_rebuilt(), 0);
    db.close().unwrap();
    let written: Vec<Vec<u8>> = ords
        .iter()
        .map(|n| std::fs::read(d.join(n)).unwrap())
        .collect();

    // Reopens cleanly as it stands, rebuilding nothing.
    let db = Db::open(&d, no_merge()).unwrap();
    assert_eq!(read_vec(&db, b"key-00500"), vec![b"v-500".to_vec()]);
    assert_eq!(db.ord_rebuilt(), 0);
    db.close().unwrap();

    let reads_whole = |db: &Db| {
        let mut n = 0usize;
        db.scan(
            b"",
            usize::MAX,
            kv(&mut |k, val| {
                n += 1;
                let i: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                assert!(
                    !i.is_multiple_of(7),
                    "deleted key {} read back",
                    String::from_utf8_lossy(k)
                );
                assert_eq!(val, format!("v-{i}").as_bytes());
            }),
        )
        .unwrap();
        assert_eq!(n, 2_000 - 2_000usize.div_ceil(7));
    };

    // Damaged: a flipped byte in every index. The open rebuilds each,
    // identical to what the writer wrote, and says how many.
    for (n, bytes) in ords.iter().zip(&written) {
        let mut damaged = bytes.clone();
        let at = damaged.len() / 2;
        damaged[at] ^= 0x40;
        std::fs::write(d.join(n), &damaged).unwrap();
    }
    let db = Db::open(&d, no_merge()).unwrap();
    assert_eq!(
        db.ord_rebuilt(),
        ords.len() as u64,
        "every damaged index rebuilt"
    );
    reads_whole(&db);
    db.close().unwrap();
    for (n, bytes) in ords.iter().zip(&written) {
        assert_eq!(
            &std::fs::read(d.join(n)).unwrap(),
            bytes,
            "{n} rebuilt differently"
        );
    }

    // Absent: the same answer.
    std::fs::remove_file(d.join(&ords[0])).unwrap();
    let db = Db::open(&d, no_merge()).unwrap();
    assert_eq!(db.ord_rebuilt(), 1);
    reads_whole(&db);
    db.close().unwrap();
    assert_eq!(&std::fs::read(d.join(&ords[0])).unwrap(), &written[0]);

    // Rebuilt, it is a durable one: the next open finds it as it stands.
    let db = Db::open(&d, no_merge()).unwrap();
    assert_eq!(db.ord_rebuilt(), 0);
    db.close().unwrap();
}

/// The blocks-first layout (`inline_bytes` 0) binds its segments' ordered
/// indexes to the checksum row the writer took from the section it
/// encoded at the finish: each index the seal wrote installs as it stands,
/// and neither the install nor the open rebuilds one.
#[test]
fn a_blocks_first_segments_ordered_index_is_bound_to_the_row_it_wrote() {
    let opts = || Options {
        compact: false,
        inline_bytes: 0,
        ..common::files(common::options())
    };
    let d = dir("ord-blocks-first");
    let mut db = Db::create(&d, opts()).unwrap();
    for k in 0u32..2_000 {
        db.append(
            format!("key-{k:05}").as_bytes(),
            format!("v-{k}").as_bytes(),
        );
    }
    db.commit().unwrap();
    db.flush().unwrap();
    // A piece beside the run, sealed by the piece writer: the deletes'
    // tombstones, kept apart with no merge.
    for k in (0u32..2_000).step_by(7) {
        db.delete(format!("key-{k:05}").as_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let (segs, ords) = (seg_names(&d), ord_names(&d));
    assert!(ords.len() >= 2, "premise: a piece beside the run: {segs:?}");
    assert!(
        !ords.is_empty(),
        "premise: a segment with its index: {segs:?}"
    );
    assert_eq!(
        ords.len(),
        segs.len(),
        "one index a segment: {segs:?} {ords:?}"
    );
    // The seal's install opens each index against its segment's row: one
    // its writer bound to another row is rebuilt there, and counted.
    assert!(
        db.ord_rebuilt_at_install() == 0,
        "the seal's indexes bound as written"
    );
    db.close().unwrap();

    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(read_vec(&db, b"key-00500"), vec![b"v-500".to_vec()]);
    assert_eq!(
        db.ord_rebuilt(),
        0,
        "every index bound to its segment's row"
    );
    db.close().unwrap();
}

// ------------------------------------- point reads through the ordered index --
//
// `Options::point_via_ord` changes the path of a point read of a partition
// and nothing it returns, so what these hold it to is the model, the same
// files read without the option, and a count that says the path was taken
// where it can be and was not where it cannot or was not asked for: "a
// path only one arm exercises is a path nothing tests". The path is the
// raw form's, which a partition's form file takes the read from, so the
// stores here name the controller (`ZPages::Auto`), raw in memory, where
// the stride switch (`common::stride_switch`) would force the form.

/// How a fixture's keys are cut, which is what `OrdIndex::uniform` asks of
/// a partition.
#[derive(Clone, Copy, Debug)]
enum OrdShape {
    /// One short length: a head is a whole key.
    Short,
    /// Two lengths, which can share a head.
    Mixed,
    /// One length past the common prefix and a head.
    Wide,
    /// One length that fills the prefix and a head exactly, in bytes of
    /// zero, 0x7f and 0xff: a key that ends in a zero byte is the key a
    /// head cannot tell from its own proper prefix, which pads with zeros.
    Binary,
}

fn ord_key(shape: OrdShape, k: u32) -> Vec<u8> {
    match shape {
        OrdShape::Short => format!("key-{k:05}").into_bytes(),
        OrdShape::Mixed if k.is_multiple_of(7) => format!("key-{k:05}x").into_bytes(),
        OrdShape::Mixed => format!("key-{k:05}").into_bytes(),
        OrdShape::Wide => {
            format!("{:08x}-{k:05}-a-wide-key", k.wrapping_mul(2_654_435_761)).into_bytes()
        }
        // Eight base-three digits of `k`, the most significant first and
        // each one of three bytes in the order of the digits, behind two
        // bytes of prefix: keys sort as `k` does, and a third of them end
        // in a zero byte and a third in 0xff. Four thousand keys put the
        // top digit at zero in some and one in others, so the prefix the
        // first and last keys share is the two bytes and the keys fill it
        // and a head to the byte.
        OrdShape::Binary => {
            let mut key = b"bn".to_vec();
            for i in (0..8u32).rev() {
                key.push([0x00, 0x7f, 0xff][(k / 3u32.pow(i) % 3) as usize]);
            }
            key
        }
    }
}

/// A store built by one fixed run of operations, and what it holds: a
/// partition of the even keys, a level-0 piece beside it with tombstones,
/// and a memtable over both, so that a read consults all three.
struct OrdFixture {
    db: Db,
    model: BTreeMap<Vec<u8>, Vec<Vec<u8>>>,
    /// The keys a tombstone newer than the partition covers: a read of
    /// one does not ask the partition.
    masked: BTreeSet<Vec<u8>>,
}

fn ord_fixture(name: &str, shape: OrdShape, via_ord: bool) -> OrdFixture {
    ord_fixture_with(
        name,
        shape,
        Options {
            point_via_ord: via_ord,
            zpages: supdb::ZPages::Auto,
            ..common::options()
        },
    )
}

fn ord_fixture_with(name: &str, shape: OrdShape, opts: Options) -> OrdFixture {
    // The first flush makes the store's partition, whole, under its own
    // name. The second step is a seal and not a flush: a flush drains, and
    // a drain merges every piece into its partition, tombstones with them,
    // where a lone seal leaves its piece beside the partition until
    // `l0_trigger` of them pile up.
    let mut db = Db::create(&dir(name), opts).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    let mut masked = BTreeSet::new();
    let key = |k: u32| ord_key(shape, k);
    // The partition: the even keys, three values at every tenth, one
    // empty value at some, and at others one past the inline limit, which
    // lives in a block.
    for k in (0u32..4_000).step_by(2) {
        let mut vals = vec![format!("v1-{k}").into_bytes()];
        if k.is_multiple_of(10) {
            vals.push(format!("v1b-{k}").into_bytes());
            vals.push(format!("v1c-{k}").into_bytes());
        }
        if k % 100 == 50 {
            vals = vec![Vec::new()];
        }
        if k % 500 == 100 {
            vals.push(vec![b'x'; 3_000]);
        }
        for v in vals {
            db.append(&key(k), &v);
            model.entry(key(k)).or_default().push(v);
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "{shape:?}: a partition, no piece");
    // The piece: tombstones, a value after some, a second value on some
    // partition keys, and keys the partition lacks.
    for k in 0u32..4_000 {
        if k.is_multiple_of(12) {
            db.delete(&key(k));
            masked.insert(key(k));
            model.insert(key(k), Vec::new());
            if k.is_multiple_of(24) {
                let v = format!("v2-{k}").into_bytes();
                db.append(&key(k), &v);
                model.get_mut(&key(k)).unwrap().push(v);
            }
        } else if k % 12 == 6 || k % 12 == 3 {
            let v = format!("v2-{k}").into_bytes();
            db.append(&key(k), &v);
            model.entry(key(k)).or_default().push(v);
        }
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels(), (1, 1), "{shape:?}: a piece beside it");
    // The memtable: tombstones over both, a value after some, a value more
    // on some keys, and keys nothing else holds, among them two outside
    // every other key's range and ten above the partition's last.
    for k in 0u32..4_010 {
        if k % 16 == 4 {
            db.delete(&key(k));
            masked.insert(key(k));
            model.insert(key(k), Vec::new());
            if k % 32 == 4 {
                let v = format!("v3-{k}").into_bytes();
                db.append(&key(k), &v);
                model.get_mut(&key(k)).unwrap().push(v);
            }
        } else if k % 16 == 8 || k % 16 == 5 {
            let v = format!("v3-{k}").into_bytes();
            db.append(&key(k), &v);
            model.entry(key(k)).or_default().push(v);
        }
    }
    for k in [&b"aaa-1"[..], b"zzz-1"] {
        db.append(k, b"edge");
        model.entry(k.to_vec()).or_default().push(b"edge".to_vec());
    }
    db.commit().unwrap();
    OrdFixture { db, model, masked }
}

/// Every key the fixture touched, and what is not a key beside them: a
/// proper prefix, a key a byte longer, the bytes either side, and the
/// extremes.
fn ord_probes(shape: OrdShape) -> Vec<Vec<u8>> {
    let mut v: Vec<Vec<u8>> = (0u32..4_010).map(|k| ord_key(shape, k)).collect();
    // Every key of the binary shape: the ones that end in a zero byte are a
    // third of them, and the key a byte shorter ties the head of each.
    let step = if matches!(shape, OrdShape::Binary) {
        1
    } else {
        37
    };
    for k in (0u32..4_010).step_by(step) {
        let key = ord_key(shape, k);
        v.push(key[..key.len() - 1].to_vec());
        for tail in [0u8, 0xff, b'x'] {
            let mut longer = key.clone();
            longer.push(tail);
            v.push(longer);
        }
        let mut down = key.clone();
        let last = down.last_mut().unwrap();
        *last = last.wrapping_sub(1);
        v.push(down);
        let mut up = key.clone();
        let last = up.last_mut().unwrap();
        *last = last.wrapping_add(1);
        v.push(up);
    }
    for k in [
        &b""[..],
        b"a",
        b"aaa-1",
        b"key",
        b"key-",
        b"key-0",
        b"key-99999",
        b"zzz-1",
        b"zzzz",
        &[0u8],
        &[0xff; 8],
    ] {
        v.push(k.to_vec());
    }
    v
}

/// A point read asks for a segment's record's lines past its header as the
/// slot names it, and the ask changes nothing it returns: the fixture's
/// store -- a partition, a piece with tombstones and a live table over
/// both -- read through the writer and through a handle answers every
/// probe as the model does over the piece, with a table
/// frozen in a held seal, after the seal lands, folded into the partition
/// and under a live table after that, the states that send it to the reads
/// that read a segment's record where it lies. The asks this
/// thread made say the ask was made in each state
/// (`flatindex::records_asked`, which counts in a build with debug
/// assertions alone), since a read that never asked and one that always
/// did answer the same; and a total over the states would not see one
/// read that stopped asking beside another that still did.
#[test]
fn a_point_read_that_asks_for_its_record_answers_as_the_model() {
    for shape in [
        OrdShape::Short,
        OrdShape::Mixed,
        OrdShape::Wide,
        OrdShape::Binary,
    ] {
        let name = format!("recordahead-{shape:?}");
        let mut fx = ord_fixture_with(&name, shape, common::options());
        let key = |k: u32| ord_key(shape, k);
        let show = |p: &[u8]| String::from_utf8_lossy(p).into_owned();
        let probes = ord_probes(shape);
        // Every probe through the writer and through a handle, the
        // asks they made, and that the reads asked: not where the compact form is forced, as the stride
        // switch forces it, whose partitions the general read
        // dispatches to their form files.
        let check = |fx: &OrdFixture, when: &str| {
            let h = fx.db.reader().unwrap();
            let before = supdb::flatindex::records_asked();
            for p in &probes {
                let want = fx.model.get(p).cloned().unwrap_or_default();
                assert_eq!(read_vec(&fx.db, p), want, "{name} {when}: {}", show(p));
                assert_eq!(
                    read_vec(&h, p),
                    want,
                    "{name} {when}, a handle: {}",
                    show(p)
                );
            }
            let asked = supdb::flatindex::records_asked() - before;
            if cfg!(debug_assertions) && !common::stride_switch() {
                assert!(asked > 0, "{name} {when}: the reads asked for no record");
            }
        };
        check(&fx, "over a piece");
        // The layered reads ask at two sites, a piece's record and
        // the partition's, and a total over the probes sees one
        // site stop asking beside the other: so keys the partition
        // alone holds (even, no piece's and no table's, by the
        // fixture's moduli), whose reads only the partition's site
        // can ask for, and keys whose newest source is the piece's
        // tombstone and a value, whose reads only the piece's site
        // can, each read through the writer and a handle.
        if cfg!(debug_assertions) && !common::stride_switch() {
            let h = fx.db.reader().unwrap();
            let only_part: Vec<u32> = (0u32..4_000)
                .step_by(2)
                .filter(|k| [2, 4, 8, 10].contains(&(k % 12)) && ![4, 8].contains(&(k % 16)))
                .take(40)
                .collect();
            // A tombstone and a value after it: a tombstone alone
            // is no fixed record, which the placed read declines
            // to the read after it, whose site would ask for it.
            let piece_tomb: Vec<u32> = (0u32..4_000)
                .step_by(24)
                .filter(|k| ![4, 8].contains(&(k % 16)))
                .take(40)
                .collect();
            for (what, keys) in [
                ("the partition's", &only_part),
                ("the piece's", &piece_tomb),
            ] {
                let before = supdb::flatindex::records_asked();
                for &k in keys.iter() {
                    let want = fx.model.get(&key(k)).cloned().unwrap_or_default();
                    assert_eq!(read_vec(&fx.db, &key(k)), want, "{name}: {k}");
                    assert_eq!(read_vec(&h, &key(k)), want, "{name}, a handle: {k}");
                }
                let asked = supdb::flatindex::records_asked() - before;
                let reads = 2 * keys.len() as u64;
                assert!(
                    asked >= reads,
                    "{name}: {asked} asks at {what} site over {reads} reads"
                );
            }
        }
        fx.db.hold_seal_landing(true);
        fx.db.seal().unwrap();
        assert!(fx.db.frozen_tables() >= 1, "{name}: a frozen table");
        for k in (3u32..4_010).step_by(11) {
            if k.is_multiple_of(3) {
                fx.db.delete(&key(k));
                fx.model.insert(key(k), Vec::new());
            } else {
                let v = format!("v5-{k}").into_bytes();
                fx.db.append(&key(k), &v);
                fx.model.entry(key(k)).or_default().push(v);
            }
        }
        fx.db.commit().unwrap();
        check(&fx, "with the seal held");
        fx.db.hold_seal_landing(false);
        fx.db.settle().unwrap();
        check(&fx, "after the landing");
        fx.db.flush().unwrap();
        fx.db.settle().unwrap();
        assert_eq!(fx.db.levels().1, 0, "{name}: no piece after the flush");
        check(&fx, "over the partitions alone");
        for k in (0u32..4_020).step_by(7) {
            if k.is_multiple_of(2) {
                let v = format!("v6-{k}").into_bytes();
                fx.db.put(&key(k), &v);
                fx.model.insert(key(k), vec![v]);
            } else {
                fx.db.delete(&key(k));
                fx.model.insert(key(k), Vec::new());
            }
        }
        fx.db.commit().unwrap();
        check(&fx, "under a live table");
        fx.db.close().unwrap();
    }
}

/// A point read hashes its key once for every source and asks for their
/// first lines ahead, and nothing it returns moves: the fixture's store --
/// a partition, a piece with tombstones and a live table over both -- with
/// a table frozen in a held seal between the piece and the live table,
/// read through the writer and through a handle, answers every probe as
/// the model does, held and after the seal lands; and the count with it.
#[test]
fn a_point_read_hashed_once_answers_as_the_model() {
    for shape in [
        OrdShape::Short,
        OrdShape::Mixed,
        OrdShape::Wide,
        OrdShape::Binary,
    ] {
        let name = format!("hashonce-{shape:?}");
        let mut fx = ord_fixture_with(&name, shape, common::options());
        let key = |k: u32| ord_key(shape, k);
        // The table the fixture left live, frozen in a seal that does
        // not land, and a live table over it with tombstones over all
        // four sources and values after some.
        fx.db.hold_seal_landing(true);
        fx.db.seal().unwrap();
        assert!(fx.db.frozen_tables() >= 1, "{name}: a frozen table");
        for k in (1u32..4_010).step_by(9) {
            if k.is_multiple_of(2) {
                fx.db.delete(&key(k));
                fx.model.insert(key(k), Vec::new());
            } else {
                let v = format!("v4-{k}").into_bytes();
                fx.db.append(&key(k), &v);
                fx.model.entry(key(k)).or_default().push(v);
            }
        }
        fx.db.commit().unwrap();
        let show = |p: &[u8]| String::from_utf8_lossy(p).into_owned();
        let probes = ord_probes(shape);
        let check = |fx: &OrdFixture, when: &str| {
            let h = fx.db.reader().unwrap();
            for p in &probes {
                let want = fx.model.get(p).cloned().unwrap_or_default();
                assert_eq!(read_vec(&fx.db, p), want, "{name} {when}: {}", show(p));
                assert_eq!(
                    read_vec(&h, p),
                    want,
                    "{name} {when}, a handle: {}",
                    show(p)
                );
                assert_eq!(
                    fx.db.count(p).unwrap(),
                    want.len() as u64,
                    "{name} {when}: the count of {}",
                    show(p)
                );
            }
        };
        check(&fx, "with the seal held");
        fx.db.hold_seal_landing(false);
        fx.db.settle().unwrap();
        check(&fx, "after the landing");
        fx.db.close().unwrap();
    }
}

/// A store's tables take back the blocks the tables before them gave: the
/// live table made at a freeze maps its
/// blocks while the frozen one is in flight, and the tables after the first
/// two take theirs from the pool. A store of many seals takes blocks from
/// its pool and answers every key as the model does, with the store
/// reopened over what it wrote; with the gate away from the raw form the
/// pool holds nothing and takes nothing. The controller is off, since its every step stores its own gate
/// over the one a test sets (`Db::zgate_set`).
#[test]
fn a_store_takes_back_the_blocks_its_tables_gave() {
    // The controller's gate at the raw form, and at its census.
    const RAW: u8 = 0;
    const CENSUS: u8 = 1;
    for (name, gate) in [("blockpool", RAW), ("blockpool-census", CENSUS)] {
        let d = dir(name);
        // The controller off, so the gate stays where the test sets it:
        // its step stores its own gate, and the pool's state with it.
        let opts = Options {
            seal_bytes: 1 << 20,
            zpages: supdb::ZPages::Off,
            ..common::options()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.zgate_set(gate);
        assert_eq!(
            db.block_pool_on(),
            gate == RAW,
            "{name}: the pool on with the raw form alone"
        );
        let mut want: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        let key = |k: u32| format!("pool-{:08}", (k as u64 * 2_654_435_761) % 200_000).into_bytes();
        for round in 0..12u32 {
            for k in 0..20_000u32 {
                let v = format!("r{round}-{k}").into_bytes();
                db.put(&key(k), &v);
                want.insert(key(k), v);
            }
            db.commit().unwrap();
            db.settle().unwrap();
        }
        // A table goes to the pool when the state that held it is freed,
        // past every pin, at the end of an operation of the writer's; a
        // pin of the segment work's standing at the settle's end leaves
        // that to a later one. The pool is read once nothing waits.
        let quiet = |db: &Db| {
            let t = std::time::Instant::now();
            while db.retired_states() > 0 {
                assert!(t.elapsed().as_secs() < 60, "{name}: a state never freed");
                let _ = read_vec(db, &key(0));
                std::thread::sleep(std::time::Duration::from_micros(100));
            }
        };
        quiet(&db);
        let (held, takes, gives) = db.block_pool_counts();
        if gate == RAW {
            assert!(
                takes > 0 && gives > 0,
                "{name}: no block taken back: held {held} takes {takes} gives {gives}"
            );
            assert!(held <= 64 << 20, "{name}: the pool past its cap: {held}");
        } else {
            assert_eq!(
                (held, takes),
                (0, 0),
                "{name}: a pool that keeps nothing: gives {gives}"
            );
        }
        let check = |db: &Db, when: &str| {
            for (k, v) in want.iter().step_by(7) {
                assert_eq!(read_vec(db, k), vec![v.clone()], "{name} {when}");
            }
        };
        check(&db, "after the seals");
        quiet(&db);
        assert_eq!(
            db.block_pool_counts(),
            (held, takes, gives),
            "{name}: the pool moved with nothing freed"
        );
        let census = db.memory_census();
        let pooled = census
            .iter()
            .find(|(k, _)| k == "block_pool")
            .map(|(_, v)| *v);
        assert_eq!(
            pooled,
            Some(held as u64),
            "{name}: the census counts the pool"
        );
        db.close().unwrap();
        let db = Db::open(&d, opts).unwrap();
        check(&db, "reopened");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
    // A store whose form is forced is read out of core from its open: its
    // pool keeps nothing from the start, before any step of the
    // controller's could turn it off.
    let d = dir("blockpool-forced");
    let db = Db::create(
        &d,
        Options {
            zpages: supdb::ZPages::Always,
            ..common::options()
        },
    )
    .unwrap();
    assert!(!db.block_pool_on(), "a forced form's store pools nothing");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The placed read takes a range under more pieces than its frame keeps the
/// records of: twelve pieces of puts stand
/// over the partition, kept by a merge trigger above them and no promotion,
/// and every key's read is
/// the placed one, through the writer and through a handle, and answers as
/// the model does; a key appended to in every piece has more records above
/// its newest tombstone than the frame keeps and is the general read's, as
/// it answers right too. Under the stride switch, whose forced form sends a partition's
/// reads to the general read, the answers alone are held.
#[test]
fn a_placed_read_takes_a_range_under_more_pieces_than_its_frame_keeps() {
    let d = dir("placed-runs");
    let opts = Options {
        l0_trigger: 1000,
        promote: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let key = |i: u32| format!("{i:016}").into_bytes();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for i in 0..2000u32 {
        let v = format!("base-{i}").into_bytes();
        db.put(&key(i), &v);
        model.insert(key(i), vec![v]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let many = key(1999);
    for p in 0..12u32 {
        for i in (p * 7..1990).step_by(97) {
            let v = format!("p{p}-{i}").into_bytes();
            db.put(&key(i), &v);
            model.insert(key(i), vec![v]);
        }
        let v = format!("appended-{p}").into_bytes();
        db.append(&many, &v);
        model.get_mut(&many).unwrap().push(v);
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
    }
    assert!(
        db.levels().1 >= 12,
        "twelve pieces stand: {:?}",
        db.levels()
    );
    let h = db.reader().unwrap();
    let placed = (db.point_placed_reads(), h.point_placed_reads());
    for (k, want) in &model {
        assert_eq!(&read_vec(&db, k), want, "the writer");
        assert_eq!(&read_vec(&h, k), want, "a handle");
    }
    let n = model.len() as u64;
    let placed = (
        db.point_placed_reads() - placed.0,
        h.point_placed_reads() - placed.1,
    );
    // A partition a form file may serve is the general read's, as the
    // stride switch forces it (`common::stride_switch`): there the reads
    // are held to the model alone.
    if common::stride_switch() {
        assert_eq!(placed, (0, 0), "the forced form's reads are general");
    } else {
        assert_eq!(
            placed,
            (n - 1, n - 1),
            "every read placed but the appended key's"
        );
    }
    drop(h);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The lean point reads change the path a point read takes and nothing it
/// returns: the fixture's store -- a partition, a piece with tombstones and
/// a live table over both -- read through the writer and through a handle
/// answers every
/// probe as the model does, with a table frozen in a held seal between the
/// piece and the live table, after the seal lands, and after a flush has
/// folded everything into the partition, with nothing unsealed and then
/// with puts and deletes over it. The counts say which read answered: the
/// layered one while a piece or a frozen table stands, the two-source one
/// over the partition alone -- a store read by the general path alone
/// would pass every comparison here. Every layered read is the one that
/// places its sources first (`Reader::point_placed_reads`), over a piece,
/// with one frozen table and with two. A key of more live values than
/// the read keeps on its frame, in the live table and in a frozen one, is
/// the general read's, and a key of exactly as many is not.
#[test]
fn a_lean_point_read_answers_as_the_general_one() {
    for shape in [
        OrdShape::Short,
        OrdShape::Mixed,
        OrdShape::Wide,
        OrdShape::Binary,
    ] {
        let name = format!("leanread-{shape:?}");
        let mut fx = ord_fixture_with(&name, shape, common::options());
        let key = |k: u32| ord_key(shape, k);
        let show = |p: &[u8]| String::from_utf8_lossy(p).into_owned();
        let probes = ord_probes(shape);
        // Every probe through the writer and through a handle, and what
        // the two made of them: (two-source, layered) reads, and of
        // the layered ones those the read that places its sources
        // first answered, which is all of them.
        let check = |fx: &OrdFixture, when: &str| -> (u64, u64) {
            let h = fx.db.reader().unwrap();
            let before = fx.db.point_lean_reads();
            let placed_before = fx.db.point_placed_reads();
            for p in &probes {
                let want = fx.model.get(p).cloned().unwrap_or_default();
                assert_eq!(read_vec(&fx.db, p), want, "{name} {when}: {}", show(p));
                assert_eq!(
                    read_vec(&h, p),
                    want,
                    "{name} {when}, a handle: {}",
                    show(p)
                );
            }
            let after = fx.db.point_lean_reads();
            assert_eq!(
                h.point_lean_reads(),
                (after.0 - before.0, after.1 - before.1),
                "{name} {when}: a handle takes the path the writer takes"
            );
            let placed = fx.db.point_placed_reads() - placed_before;
            assert_eq!(
                h.point_placed_reads(),
                placed,
                "{name} {when}: a handle's layered reads are the writer's kind"
            );
            assert_eq!(
                placed,
                after.1 - before.1,
                "{name} {when}: which layered read answered"
            );
            (after.0 - before.0, after.1 - before.1)
        };
        let reads = probes.len() as u64;
        // Which read a store may take: with the option, and with it
        // off neither path. And neither where the compact form is forced, as the stride
        // switch forces it (`common::stride_switch`): a partition a
        // form file may serve is dispatched by the general read, so
        // there the settings are held to the model alone.
        let lean = !common::stride_switch();
        // A partition, a piece and the live table: the layered read,
        // for every key whose records are the common shape.
        let (two, layered) = check(&fx, "over a piece");
        assert_eq!(two, 0, "{name}: a piece stands");
        if lean {
            assert!(
                layered * 2 > reads,
                "{name}: {layered} of {reads} reads layered"
            );
        } else {
            assert_eq!(layered, 0, "{name}: the forced form's reads are general");
        }
        // A table frozen in a seal that does not land, and a live table
        // over it with tombstones over all four sources and values
        // after some. Three values on some keys of the table about to
        // freeze and three on some keys of the live one after it, since
        // a chain is read newest first and handed over oldest first,
        // and a chain of one value reads the same either way.
        for k in (2u32..4_010).step_by(11) {
            for i in 0..3 {
                let v = format!("v3{i}-{k}").into_bytes();
                fx.db.append(&key(k), &v);
                fx.model.entry(key(k)).or_default().push(v);
            }
        }
        // Chains as long as a lean read's frame holds and one value
        // longer, in the table about to freeze and then in the live
        // one: under a put, so that the chain is the key's whole
        // answer and its length the count.
        let long = |fx: &mut OrdFixture, tag: &str, k: u32, n: usize| {
            fx.db.put(&key(k), format!("{tag}0-{k}").as_bytes());
            fx.model
                .insert(key(k), vec![format!("{tag}0-{k}").into_bytes()]);
            for i in 1..n {
                let v = format!("{tag}{i}-{k}").into_bytes();
                fx.db.append(&key(k), &v);
                fx.model.entry(key(k)).or_default().push(v);
            }
        };
        long(&mut fx, "f8", 600, 8);
        long(&mut fx, "f9", 601, 9);
        fx.db.commit().unwrap();
        fx.db.hold_seal_landing(true);
        fx.db.seal().unwrap();
        assert!(fx.db.frozen_tables() >= 1, "{name}: a frozen table");
        long(&mut fx, "l8", 602, 8);
        long(&mut fx, "l9", 603, 9);
        fx.db.commit().unwrap();
        for (k, n, lean_reads) in [(600, 8, 1), (601, 9, 0), (602, 8, 1), (603, 9, 0)] {
            let before = fx.db.point_lean_reads().1;
            let got = read_vec(&fx.db, &key(k));
            assert_eq!(got.len(), n, "{name}: the chain of key {k}");
            assert_eq!(
                &got,
                fx.model.get(&key(k)).unwrap(),
                "{name}: the chain of key {k}"
            );
            assert_eq!(
                fx.db.point_lean_reads().1 - before,
                if lean { lean_reads } else { 0 },
                "{name}: a chain of {n} values and the layered reads"
            );
        }
        for k in (1u32..4_010).step_by(9) {
            if k.is_multiple_of(2) {
                fx.db.delete(&key(k));
                fx.model.insert(key(k), Vec::new());
            } else {
                let v = format!("v4-{k}").into_bytes();
                fx.db.append(&key(k), &v);
                fx.model.entry(key(k)).or_default().push(v);
            }
        }
        for k in (3u32..4_010).step_by(13) {
            for i in 0..3 {
                let v = format!("v4{i}-{k}").into_bytes();
                fx.db.append(&key(k), &v);
                fx.model.entry(key(k)).or_default().push(v);
            }
        }
        fx.db.commit().unwrap();
        let (two, layered) = check(&fx, "with the seal held");
        assert_eq!(two, 0, "{name}: a frozen table stands");
        assert_eq!(layered > 0, lean, "{name}: with the seal held");
        // A second table frozen behind the first, with a value on keys
        // the first holds three of: the frozen tables are read newest
        // first and their values handed over oldest table first.
        for k in (2u32..4_010).step_by(11) {
            let v = format!("v6-{k}").into_bytes();
            fx.db.append(&key(k), &v);
            fx.model.entry(key(k)).or_default().push(v);
        }
        fx.db.commit().unwrap();
        fx.db.seal().unwrap();
        assert!(fx.db.frozen_tables() >= 2, "{name}: two frozen tables");
        let (two, layered) = check(&fx, "with two seals held");
        assert_eq!(two, 0, "{name}: two frozen tables stand");
        assert_eq!(layered > 0, lean, "{name}: with two seals held");
        // Writes staged and not committed: the writer reads its own,
        // and a handle reads the store as the last commit left it. On
        // keys the live table holds a committed value of, so that the
        // staged one is a chunk past the handle's watermark on a chain
        // it reads, and on keys it does not, whose entry is one past
        // the handle's count.
        {
            let staged: Vec<u32> = (5u32..4_010).step_by(17).collect();
            for &k in staged.iter().step_by(2) {
                let v = format!("v7a-{k}").into_bytes();
                fx.db.append(&key(k), &v);
                fx.model.entry(key(k)).or_default().push(v);
            }
            fx.db.commit().unwrap();
            let h = fx.db.reader().unwrap();
            for &k in &staged {
                fx.db.append(&key(k), format!("v7-{k}").as_bytes());
            }
            for &k in &staged {
                let before = fx.model.get(&key(k)).cloned().unwrap_or_default();
                assert_eq!(
                    read_vec(&h, &key(k)),
                    before,
                    "{name}: a handle beside a staged write of {k}"
                );
                let mut own = before;
                own.push(format!("v7-{k}").into_bytes());
                assert_eq!(
                    read_vec(&fx.db, &key(k)),
                    own,
                    "{name}: the writer's own staged write of {k}"
                );
            }
            fx.db.commit().unwrap();
            for &k in &staged {
                fx.model
                    .entry(key(k))
                    .or_default()
                    .push(format!("v7-{k}").into_bytes());
            }
        }
        fx.db.hold_seal_landing(false);
        fx.db.settle().unwrap();
        let (_, layered) = check(&fx, "after the landing");
        assert_eq!(layered > 0, lean, "{name}: after the landing");
        // Everything folded into the partition: one source.
        fx.db.flush().unwrap();
        fx.db.settle().unwrap();
        assert_eq!(fx.db.levels().1, 0, "{name}: no piece after the flush");
        let (two, layered) = check(&fx, "over the partitions alone");
        assert_eq!(layered, 0, "{name}: no piece and no frozen table");
        if lean {
            assert!(two * 2 > reads, "{name}: {two} of {reads} reads two-source");
        } else {
            assert_eq!(two, 0, "{name}: the forced form's reads are general");
        }
        // And the live table over it: a put, a delete, an append and a
        // key nothing held.
        for k in (0u32..4_020).step_by(7) {
            match k % 4 {
                0 => {
                    let v = format!("v5-{k}").into_bytes();
                    fx.db.put(&key(k), &v);
                    fx.model.insert(key(k), vec![v]);
                }
                1 => {
                    fx.db.delete(&key(k));
                    fx.model.insert(key(k), Vec::new());
                }
                _ => {
                    // Two values, for the order a chain is handed
                    // over in.
                    for i in 0..2 {
                        let v = format!("v5{i}-{k}").into_bytes();
                        fx.db.append(&key(k), &v);
                        fx.model.entry(key(k)).or_default().push(v);
                    }
                }
            }
        }
        fx.db.commit().unwrap();
        let (two, layered) = check(&fx, "under a live table");
        assert_eq!(layered, 0, "{name}: no piece under the live table");
        assert_eq!(two > 0, lean, "{name}: under a live table");
        fx.db.close().unwrap();
    }
}

/// The same store read with the option and without answers every key as
/// the model does -- the partition's values, the piece's, the memtable's,
/// tombstones over each, keys of several values, empty values and values
/// in blocks, keys no source holds, a prefix of a key, a longer one -- and
/// the count says the ordered path was taken where the partition's keys
/// are whole heads, for every read a tombstone does not turn away from the
/// partition, and was not taken where they are not, or where the option is
/// off. The count is exact, so a read the heads answered wrongly and the
/// record check turned back to the hash shows as a decline: the binary
/// shape's keys end in zero bytes, where a key a byte shorter pads to the
/// same head and the flag has to say it is not the key.
#[test]
fn a_point_read_through_the_ordered_index_answers_as_the_hash_does() {
    assert!(!Options::default().point_via_ord, "an arm, not the default");
    for shape in [
        OrdShape::Short,
        OrdShape::Mixed,
        OrdShape::Wide,
        OrdShape::Binary,
    ] {
        let on = ord_fixture(&format!("ordread-on-{shape:?}"), shape, true);
        let off = ord_fixture(&format!("ordread-off-{shape:?}"), shape, false);
        assert_eq!(on.model, off.model, "{shape:?}: one store written twice");
        let probes = ord_probes(shape);
        let show = |p: &[u8]| String::from_utf8_lossy(p).into_owned();
        let want = |p: &[u8]| on.model.get(p).cloned().unwrap_or_default();
        for p in &probes {
            assert_eq!(read_vec(&on.db, p), want(p), "{shape:?}, on: {}", show(p));
            assert_eq!(read_vec(&off.db, p), want(p), "{shape:?}, off: {}", show(p));
            assert_eq!(
                on.db.count(p).unwrap(),
                want(p).len() as u64,
                "{shape:?}: the count of {}",
                show(p)
            );
        }
        let reads = probes.len() as u64;
        let masked_reads = probes.iter().filter(|p| on.masked.contains(*p)).count() as u64;
        assert!(masked_reads > 100, "{shape:?}: tombstones turn reads away");
        match shape {
            // Every read a tombstone does not turn away asks the partition,
            // and its heads answer.
            OrdShape::Short | OrdShape::Binary => assert_eq!(
                on.db.ord_point_reads(),
                (reads - masked_reads, 0),
                "{shape:?}"
            ),
            // Two lengths, or keys longer than a head: the hash answers.
            _ => assert_eq!(on.db.ord_point_reads(), (0, 0), "{shape:?}"),
        }
        assert_eq!(off.db.ord_point_reads(), (0, 0), "{shape:?}: off");
        // A handle answers the same and counts apart.
        let before = on.db.ord_point_reads();
        let r = on.db.reader().unwrap();
        assert_eq!(r.ord_point_reads(), (0, 0), "{shape:?}: a fresh handle");
        for p in &probes {
            assert_eq!(read_vec(&r, p), want(p), "{shape:?}, handle: {}", show(p));
        }
        assert_eq!(r.ord_point_reads(), before, "{shape:?}: the handle's own");
        assert_eq!(on.db.ord_point_reads(), before, "{shape:?}: the writer's");
    }
}

/// Several partitions, each with an index of its own and a fence: every
/// key reads through the index of the partition its fence names.
#[test]
fn each_partition_of_a_store_reads_through_its_own_ordered_index() {
    let keys = 3_000u32;
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    // A hundred bytes a value, so that 64 KB of partition is a few hundred
    // keys.
    let value = |k: u32| format!("v-{k:090}").into_bytes();
    let build = |name: &str, via_ord: bool| {
        let mut db = Db::create(
            &dir(name),
            Options {
                partition_bytes: Some(64 << 10),
                l0_trigger: 2,
                point_via_ord: via_ord,
                zpages: supdb::ZPages::Auto,
                ..common::options()
            },
        )
        .unwrap();
        for k in 0..keys {
            db.append(&key(k), &value(k));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        db
    };
    let on = build("ordread-parts-on", true);
    let off = build("ordread-parts-off", false);
    assert!(on.levels().0 > 2, "several partitions: {:?}", on.levels());
    // The fences' edges are where a read could ask the wrong partition.
    for k in (0..keys).chain([keys, keys + 1]) {
        let want: Vec<Vec<u8>> = if k < keys { vec![value(k)] } else { Vec::new() };
        assert_eq!(read_vec(&on, &key(k)), want, "key {k}, on");
        assert_eq!(read_vec(&off, &key(k)), want, "key {k}, off");
    }
    let reads = u64::from(keys) + 2;
    assert_eq!(
        on.ord_point_reads(),
        (reads, 0),
        "every read, one partition"
    );
    assert_eq!(off.ord_point_reads(), (0, 0));
}

/// A segment whose ordered index the open found missing or damaged has
/// it rebuilt from the segment's keys, and the point read through the
/// rebuilt one answers as the one it replaced.
#[test]
fn a_rebuilt_ordered_index_serves_point_reads_as_the_one_it_replaced() {
    let opts = || Options {
        point_via_ord: true,
        zpages: supdb::ZPages::Auto,
        ..common::files(common::options())
    };
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    let d = dir("ordread-rebuild");
    let mut db = Db::create(&d, opts()).unwrap();
    for k in 0u32..2_000 {
        db.append(&key(k), format!("v-{k}").as_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    // The tombstones in a piece of their own, beside the partition: a
    // drain would merge them into it.
    for k in (0u32..2_000).step_by(7) {
        db.delete(&key(k));
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels(), (1, 1), "a partition and a piece");
    let ords = ord_names(&d);
    assert_eq!(ords.len(), 2, "one index each: {:?}", seg_names(&d));
    // Dropped and not closed: a close flushes, and a flush merges the piece
    // into its partition. Here and at each reopen below.
    drop(db);
    let written: Vec<Vec<u8>> = ords
        .iter()
        .map(|n| std::fs::read(d.join(n)).unwrap())
        .collect();
    // Every key, and the keys past the last, through whatever the options
    // say; the deleted ones read empty.
    let reads = |db: &Db| {
        for k in 0u32..2_100 {
            let want: Vec<Vec<u8>> = if k < 2_000 && k % 7 != 0 {
                vec![format!("v-{k}").into_bytes()]
            } else {
                Vec::new()
            };
            assert_eq!(read_vec(db, &key(k)), want, "key {k}");
        }
    };
    let taken = |db: &Db, what: &str| {
        let c = db.ord_point_reads();
        assert!(c.0 > 0 && c.1 == 0, "{what}: the ordered path: {c:?}");
    };

    // As written.
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(db.ord_rebuilt(), 0);
    reads(&db);
    taken(&db, "as written");
    drop(db);

    // Damaged: a flipped byte in every index, rebuilt at the open.
    for (n, bytes) in ords.iter().zip(&written) {
        let mut damaged = bytes.clone();
        let at = damaged.len() / 2;
        damaged[at] ^= 0x40;
        std::fs::write(d.join(n), &damaged).unwrap();
    }
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(db.ord_rebuilt(), ords.len() as u64, "every one rebuilt");
    reads(&db);
    taken(&db, "damaged");
    drop(db);

    // Missing: one removed.
    std::fs::remove_file(d.join(&ords[0])).unwrap();
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(db.ord_rebuilt(), 1);
    reads(&db);
    taken(&db, "missing");
    drop(db);

    // And the same files without the option: the hash answers the same.
    let db = Db::open(
        &d,
        Options {
            point_via_ord: false,
            ..opts()
        },
    )
    .unwrap();
    reads(&db);
    assert_eq!(db.ord_point_reads(), (0, 0));
}

/// The open checks an ordered index against its segment by the key count
/// and by the identity of the segment's key section it is bound to
/// (`ordindex::SOURCE_AT`), so only an index forged with the segment's own
/// identity and describing other keys, the same number of them, opens: a
/// liar no writer makes, held here so the point read's own check is seen
/// to fire. A head that ties the query names a rank whose record holds
/// another key; the point read checks the record, leaves for the hash and
/// answers as the model does, and never returns another key's values. A
/// key such an index places nowhere is believed absent, as every scan's
/// seek believes the index, and the reads of a key the segment holds that
/// the index lacks are held here to "right or empty".
#[test]
fn an_ordered_index_naming_the_wrong_keys_never_returns_another_keys_values() {
    let opts = || Options {
        point_via_ord: true,
        zpages: supdb::ZPages::Auto,
        ..common::files(common::options())
    };
    let n = 1_000u32;
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    let value = |k: u32| format!("v-{k}").into_bytes();
    let d = dir("ordread-foreign");
    let mut db = Db::create(&d, opts()).unwrap();
    for k in 0..n {
        db.append(&key(k), &value(k));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.close().unwrap();
    let ords = ord_names(&d);
    assert_eq!(ords.len(), 1, "one segment: {:?}", seg_names(&d));
    let row = key_row_crc(&d);
    // The keys one place on: the same count, the same lengths, the same
    // prefix, bound to the segment's own key section, so the file is valid
    // and uniform and describes nothing here.
    let mut b = supdb::ordindex::Builder::new();
    for k in 1..=n {
        b.push(&key(k));
    }
    std::fs::write(d.join(&ords[0]), b.finish_bound(row)).unwrap();
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(
        db.ord_rebuilt(),
        0,
        "the open took it: the count and the binding agree"
    );
    for k in 0..=n + 1 {
        let want = if k < n { vec![value(k)] } else { Vec::new() };
        let got = read_vec(&db, &key(k));
        assert!(
            got.is_empty() || got == want,
            "key {k} read {got:?}, which is not its own"
        );
        if k >= 1 {
            // The index names it, at the wrong rank: the record says so.
            assert_eq!(got, want, "key {k}");
        }
    }
    let (_, declined) = db.ord_point_reads();
    assert_eq!(declined, u64::from(n), "every key the index names wrongly");
    db.close().unwrap();

    // The segment's own keys in an order no segment has: a file as valid
    // and as uniform as the last, whose heads are not sorted, so that the
    // search lands where it lands. What it answers is right or empty, and
    // it panics nowhere.
    let mut b = supdb::ordindex::Builder::new();
    for k in (0..n).rev() {
        b.push(&key(k));
    }
    std::fs::write(d.join(&ords[0]), b.finish_bound(row)).unwrap();
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(db.ord_rebuilt(), 0, "the open took this one too");
    for k in 0..=n + 1 {
        let want = if k < n { vec![value(k)] } else { Vec::new() };
        let got = read_vec(&db, &key(k));
        assert!(
            got.is_empty() || got == want,
            "key {k} read {got:?} through unsorted heads, which is not its own"
        );
    }
    let (served, declined) = db.ord_point_reads();
    assert_eq!(served + declined, u64::from(n) + 2, "every read asked it");
    db.close().unwrap();

    // The same files without the option read every key.
    let db = Db::open(
        &d,
        Options {
            point_via_ord: false,
            ..opts()
        },
    )
    .unwrap();
    for k in 0..=n + 1 {
        let want = if k < n { vec![value(k)] } else { Vec::new() };
        assert_eq!(read_vec(&db, &key(k)), want, "key {k}, off");
    }
}

/// The CRC-32C of the key-section checksum row of the one segment in `d`,
/// which its ordered index is bound to (`ordindex::SOURCE_AT`).
fn key_row_crc(d: &std::path::Path) -> u32 {
    let segs = seg_names(d);
    assert_eq!(segs.len(), 1, "one segment: {segs:?}");
    let bytes = std::fs::read(d.join(&segs[0])).unwrap();
    supdb::Blob::open(supdb::SliceBytes(&bytes))
        .unwrap()
        .z_source_facts()
        .expect("a key section with a checksum row")
        .row_crc
}

/// An ordered index is bound to its segment's content, not its name: the
/// engine hands segment ids out again after a crash, and an index a swept
/// orphan left can stand under the name a later segment takes. A whole,
/// checksum-valid index of another segment of the same key count, put
/// under a segment's index name, is refused at the open and rebuilt, and
/// so are an index bound to nothing and one of the old version, which
/// bound itself to nothing either. Every key reads its own values by the
/// point read through the index and by a scan, and the open after reads
/// the rebuilt index as its own.
#[test]
fn an_ordered_index_of_another_segment_with_the_same_key_count_is_rebuilt() {
    let opts = || Options {
        point_via_ord: true,
        ..common::files(common::options())
    };
    let n = 1_000u32;
    let make = |name: &str, tag: &str| {
        let d = dir(name);
        let mut db = Db::create(&d, opts()).unwrap();
        for k in 0..n {
            db.append(
                format!("{tag}-{k:05}").as_bytes(),
                format!("v-{tag}-{k}").as_bytes(),
            );
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.close().unwrap();
        d
    };
    let here = make("ordbind-here", "key");
    let there = make("ordbind-there", "other");
    let ords = ord_names(&here);
    assert_eq!(ords.len(), 1, "one segment: {:?}", seg_names(&here));
    let theirs = std::fs::read(there.join(&ord_names(&there)[0])).unwrap();
    // The premise: the other index is whole, of the same count, and its
    // own segment's.
    {
        let db = Db::open(&there, opts()).unwrap();
        assert_eq!(
            db.ord_rebuilt(),
            0,
            "premise: the other index is its own segment's"
        );
    }
    let own: Vec<Vec<u8>> = (0..n).map(|k| format!("key-{k:05}").into_bytes()).collect();
    let unbound = {
        let mut b = supdb::ordindex::Builder::new();
        for k in &own {
            b.push(k);
        }
        b.finish()
    };
    // The version before the binding: its magic, no word of a source, and
    // the checksum over what it holds.
    let old = {
        let mut v = unbound.clone();
        v[..8].copy_from_slice(b"SUPDORD1");
        let body = v.len() - 4;
        let crc = common::crc32c_from(0, &v[..body]);
        v[body..].copy_from_slice(&crc.to_le_bytes());
        v
    };
    for (what, bytes) in [
        ("another segment's index", theirs),
        ("an index bound to nothing", unbound),
        ("an index of the old version", old),
    ] {
        std::fs::write(here.join(&ords[0]), &bytes).unwrap();
        let db = Db::open(&here, opts()).unwrap();
        assert_eq!(db.ord_rebuilt(), 1, "{what}: refused and rebuilt");
        for k in 0..n {
            let key = format!("key-{k:05}").into_bytes();
            assert_eq!(
                read_vec(&db, &key),
                vec![format!("v-key-{k}").into_bytes()],
                "{what}: key {k}"
            );
        }
        let mut seen = 0u32;
        db.scan(
            b"",
            n as usize + 1,
            kv(&mut |k, _| {
                assert_eq!(
                    k,
                    format!("key-{seen:05}").as_bytes(),
                    "{what}: the scan's order"
                );
                seen += 1;
            }),
        )
        .unwrap();
        assert_eq!(seen, n, "{what}: the scan");
        db.close().unwrap();
        let db = Db::open(&here, opts()).unwrap();
        assert_eq!(db.ord_rebuilt(), 0, "{what}: the rebuilt index is its own");
        db.close().unwrap();
    }
    let _ = std::fs::remove_dir_all(&here);
    let _ = std::fs::remove_dir_all(&there);
}

/// The model oracle with the option on and keys of one length, which the
/// existing oracle's are not: random appends, deletes, commits, seals and
/// crash-reopens, every key checked against a model after each reopen and
/// at the end, through the writer and through a handle, with the count
/// saying the ordered path read the partitions the seals and merges made.
#[test]
fn the_oracle_holds_with_point_reads_through_the_ordered_index() {
    let opts = Options {
        point_via_ord: true,
        zpages: supdb::ZPages::Auto,
        ..common::options()
    };
    let d = dir("oracle-ordread");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
    let mut uncommitted: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    let mut state = 0x5eedu64;
    let mut rng = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut served = 0u64;
    for step in 0..2_000u32 {
        let key = format!("k{:03}", rng() % 97).into_bytes();
        if rng() % 20 == 0 {
            db.delete(&key);
            uncommitted.push((key, None));
        } else {
            let val = format!("v{step}").into_bytes();
            db.append(&key, &val);
            uncommitted.push((key, Some(val)));
        }
        match rng() % 100 {
            0..=9 => {
                db.commit().unwrap();
                apply(&mut model, &mut uncommitted);
            }
            10..=12 => {
                db.commit().unwrap();
                apply(&mut model, &mut uncommitted);
                db.seal().unwrap();
            }
            13 => {
                served += db.ord_point_reads().0;
                drop(db);
                uncommitted.clear();
                db = Db::open(&d, opts.clone()).unwrap();
                for (k, want) in &model {
                    assert_eq!(&read_vec(&db, k), want, "after crash at step {step}");
                }
            }
            _ => {}
        }
    }
    db.commit().unwrap();
    apply(&mut model, &mut uncommitted);
    db.flush().unwrap();
    let r = db.reader().unwrap();
    for (k, want) in &model {
        assert_eq!(&read_vec(&db, k), want, "the writer");
        assert_eq!(&read_vec(&r, k), want, "a handle");
    }
    // Keys the model never held, in the range and past it.
    for k in ["k097", "k100", "k", "k00", "j", "l"] {
        assert!(read_vec(&db, k.as_bytes()).is_empty(), "{k}");
        assert!(read_vec(&r, k.as_bytes()).is_empty(), "{k}");
    }
    let (writer, handle) = (db.ord_point_reads(), r.ord_point_reads());
    served += writer.0;
    assert!(served > 0 && writer.1 == 0, "the ordered path: {writer:?}");
    assert!(handle.0 > 0 && handle.1 == 0, "the handle's: {handle:?}");
}

/// Reader handles on threads read through the ordered index while the
/// writer puts, seals, promotes and merges under them: every value is one
/// the writer wrote, a key's version never goes backwards for one reader,
/// and each handle's own count says the index answered.
#[test]
fn readers_on_threads_keep_answering_through_the_ordered_index() {
    let d = dir("readers-threads-ordread");
    let opts = Options {
        seal_bytes: 32 << 10,
        partition_bytes: Some(64 << 10),
        l0_trigger: 2,
        point_via_ord: true,
        zpages: supdb::ZPages::Auto,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let keys = 3000u32;
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    for k in 0..keys {
        db.append(&key(k), b"0");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut threads = Vec::new();
    for t in 0..3u64 {
        let r = db.reader().unwrap();
        let stop = stop.clone();
        threads.push(std::thread::spawn(move || {
            let mut seen: HashMap<u32, u64> = HashMap::new();
            let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ t;
            let mut reads = 0usize;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                let got = read_vec(&r, &key(k));
                assert!(got.len() <= 1, "a put key with two values");
                let v = got.first().expect("a key put at the start is never absent");
                let ver: u64 = std::str::from_utf8(v).unwrap().parse().unwrap();
                let prev = seen.entry(k).or_insert(0);
                assert!(
                    ver >= *prev,
                    "a version that went backwards: key {k} read {ver} after {prev}"
                );
                *prev = ver;
                reads += 1;
            }
            (reads, r.ord_point_reads())
        }));
    }
    let mut x = 42u64;
    for round in 1..=300u64 {
        for _ in 0..50 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let k = (x % keys as u64) as u32;
            db.put(&key(k), round.to_string().as_bytes());
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut reads = 0usize;
    let (mut served, mut declined) = (0u64, 0u64);
    for t in threads {
        let (n, (s, d)) = t.join().unwrap();
        reads += n;
        served += s;
        declined += d;
    }
    assert!(reads > 1000, "the readers read: {reads}");
    assert_eq!(declined, 0, "no rank the record disowned");
    assert!(
        served > 0 && served <= reads as u64,
        "the ordered path answered: {served} of {reads}"
    );
    assert!(
        db.levels().0 > 1,
        "the writer partitioned under them: {:?}",
        db.levels()
    );
}

/// A streamed run whose arena's blocks are recycled once the file holds
/// them: a handle reads every committed key
/// through the run's mapping where its block is gone and through the
/// arena where it is not, on its own thread while the writer commits and
/// recycles, the writer's own reads the same, and the blocks do go -- the
/// pieces small, so the file takes the records within a commit or two,
/// and enough records that the stream crosses its block more than once.
#[test]
fn a_streamed_runs_recycled_blocks_read_through_the_runs_segment() {
    let d = dir("direct-recycle");
    let opts = Options {
        direct_map_bytes: 16 << 10,
        seal_bytes: 64 << 20,
        segment: supdb::SegmentOptions {
            write_piece: 4096,
            ..Default::default()
        },
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    let val = |k: u32| format!("value-{k}-{}", "x".repeat(200)).into_bytes();
    // Eight committed batches of a thousand: some two megabytes of
    // stream, so the first blocks are given up while the run is open.
    for b in 0u32..8 {
        for k in b * 1000..(b + 1) * 1000 {
            db.append(&key(k), &val(k));
        }
        db.commit().unwrap();
    }
    assert!(db.stream_recycled() >= 1, "a block was given up");
    assert!(db.run_remaps() >= 1, "the mapping grew with the file");
    for k in [0u32, 1, 999, 1000, 4000, 7999] {
        assert_eq!(read_vec(&db, &key(k)), vec![val(k)], "the writer reads {k}");
    }
    let r = db.reader().unwrap();
    for k in [0u32, 2500, 7999] {
        assert_eq!(read_vec(&r, &key(k)), vec![val(k)], "a handle reads {k}");
    }
    // The handle reads committed keys on its own thread while the writer
    // commits eight more batches and gives up their blocks: a key answers
    // its value or, not yet committed when the handle looked, nothing.
    std::thread::scope(|s| {
        let reader = s.spawn(move || {
            let mut rounds = 0usize;
            loop {
                rounds += 1;
                let mut last = false;
                for k in (0u32..16000).step_by(13).chain(std::iter::once(15999)) {
                    let got = read_vec(&r, &key(k));
                    if k < 8000 {
                        assert_eq!(got, vec![val(k)], "committed key {k} in round {rounds}");
                    } else if !got.is_empty() {
                        assert_eq!(got, vec![val(k)], "key {k} read with another's value");
                        last |= k == 15999;
                    }
                }
                if last {
                    return rounds;
                }
                assert!(rounds < 1_000_000, "the last commit never became visible");
            }
        });
        for b in 8u32..16 {
            for k in b * 1000..(b + 1) * 1000 {
                db.append(&key(k), &val(k));
            }
            db.commit().unwrap();
        }
        let rounds = reader.join().unwrap();
        assert!(rounds >= 1);
    });
    assert!(db.stream_recycled() >= 3, "blocks went as the run grew");
    // A scan through a fresh handle walks the run in order, through the
    // mapping and the arena alike.
    let r = db.reader().unwrap();
    let mut n = 0u32;
    r.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| {
            assert_eq!(k, key(n).as_slice());
            assert_eq!(v, val(n).as_slice());
            n += 1;
        }),
    )
    .unwrap();
    assert_eq!(n, 16000);
    // The run closed by a key below its greatest, flushed, reopened.
    db.append(b"aaa", b"below");
    db.commit().unwrap();
    assert_eq!(read_vec(&db, &key(12345)), vec![val(12345)]);
    db.flush().unwrap();
    db.settle().unwrap();
    let r = db.reader().unwrap();
    assert_eq!(read_vec(&r, &key(100)), vec![val(100)]);
    assert_eq!(read_vec(&r, &key(15999)), vec![val(15999)]);
    db.close().unwrap();
    let db = Db::open(&d, opts).unwrap();
    let mut n = 0u32;
    db.scan(
        &key(0),
        usize::MAX,
        kv(&mut |k, v| {
            assert_eq!(k, key(n).as_slice());
            assert_eq!(v, val(n).as_slice());
            n += 1;
        }),
    )
    .unwrap();
    assert_eq!(n, 16000);
    assert_eq!(read_vec(&db, b"aaa"), vec![b"below".to_vec()]);
    db.close().unwrap();
}

/// The same run under the shipping shape, the copies.
#[test]
fn a_direct_runs_table_that_copies_its_values_reads_the_same() {
    let d = dir("direct-copies");
    let opts = common::options();
    let mut db = Db::create(&d, opts).unwrap();
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    let val = |k: u32| format!("value-{k}").into_bytes();
    for b in 0u32..3 {
        for k in b * 1000..(b + 1) * 1000 {
            db.append(&key(k), &val(k));
        }
        db.commit().unwrap();
    }
    for k in 3000u32..3500 {
        db.append(&key(k), &val(k));
    }
    assert_eq!(db.run_remaps(), 0);
    let r = db.reader().unwrap();
    assert!(read_vec(&r, &key(3100)).is_empty());
    assert_eq!(read_vec(&db, &key(3100)), vec![val(3100)]);
    assert_eq!(read_vec(&r, &key(2500)), vec![val(2500)]);
    db.commit().unwrap();
    assert_eq!(read_vec(&r, &key(3100)), vec![val(3100)]);
    db.flush().unwrap();
    assert_eq!(read_vec(&db, &key(3499)), vec![val(3499)]);
    db.close().unwrap();
}

/// The index has to survive a promotion, which renames the segment. It is
/// named by the id and covered end-sequence, which a promotion keeps, so
/// there is nothing to rename -- and this is what says so.
#[test]
fn an_ordered_index_survives_promotion_and_reopen() {
    let d = dir("ord-promote");
    let mut db = Db::create(&d, small_opts(3)).unwrap();
    let mut model: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
    for k in 0u32..4_000 {
        let key = format!("key-{k:06}").into_bytes();
        let val = format!("v-{k}").into_bytes();
        db.append(&key, &val);
        model.insert(key, vec![val]);
        if k % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.close().unwrap();

    let db = Db::open(&d, small_opts(3)).unwrap();
    assert_eq!(ord_names(&d).len(), seg_names(&d).len());
    for (key, want) in &model {
        assert_eq!(
            &read_vec(&db, key),
            want,
            "key {}",
            String::from_utf8_lossy(key)
        );
    }
    let mut seen = Vec::new();
    db.scan(b"", model.len(), kv(&mut |k, _| seen.push(k.to_vec())))
        .unwrap();
    let mut want: Vec<Vec<u8>> = model.keys().cloned().collect();
    want.sort();
    assert_eq!(seen, want, "ordered scan after promotion and reopen");
    db.close().unwrap();
}

/// The write path before direct ingest: every batch through the WAL and
/// the seal. What a test of the WAL's own crash windows, or of the shape a
/// seal leaves, has to ask for, since ordered writes otherwise never reach
/// either.
fn wal_arm() -> Options {
    Options {
        direct_ingest: false,
        ..common::options()
    }
}

fn small_opts(l0_trigger: usize) -> Options {
    // Small enough that a few hundred records seal and compact, so the
    // level machinery is exercised at test scale rather than described.
    // Partitions follow the seal here (`partition_bytes: None`): these tests
    // want many small partitions, where the shipping default holds them at
    // 64 MB whatever the seal size.
    Options {
        seal_bytes: 4 << 10,
        l0_trigger,
        partition_bytes: None,
        ..common::options()
    }
}

#[test]
fn compaction_partitions_the_key_space_and_keeps_every_value() {
    let d = dir("compact");
    let mut db = Db::create(&d, small_opts(3)).unwrap();
    let mut model: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
    for round in 0u32..12 {
        for k in 0u32..200 {
            let key = format!("key-{k:05}").into_bytes();
            let val = format!("r{round}-{k}").into_bytes();
            db.append(&key, &val);
            model.entry(key).or_default().push(val);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    let (partitioned, l0) = db.levels();
    assert!(
        partitioned > 1,
        "the merge should have split the key space, got {partitioned}"
    );
    assert!(l0 <= 3, "the tail stays bounded by l0_trigger, got {l0}");
    for (key, want) in &model {
        assert_eq!(
            &read_vec(&db, key),
            want,
            "key {}",
            String::from_utf8_lossy(key)
        );
    }
    // Ordered scan over a compacted store: keys ascending, no duplicates.
    let mut seen: Vec<Vec<u8>> = Vec::new();
    db.scan(
        b"",
        1000,
        kv(&mut |k, _| {
            if seen.last().map(|l| l.as_slice()) != Some(k) {
                seen.push(k.to_vec());
            }
        }),
    )
    .unwrap();
    let mut sorted = seen.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(seen, sorted, "scan must be ordered and duplicate-free");
    assert_eq!(seen.len(), 200);
}

#[test]
fn a_compacted_store_reopens_with_the_same_answers() {
    let d = dir("compactreopen");
    let mut db = Db::create(&d, small_opts(2)).unwrap();
    let mut model: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
    for round in 0u32..10 {
        for k in 0u32..150 {
            let key = format!("k{k:04}").into_bytes();
            let val = format!("v{round}-{k}").into_bytes();
            db.append(&key, &val);
            model.entry(key).or_default().push(val);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    drop(db);

    let db = Db::open(&d, small_opts(2)).unwrap();
    for (key, want) in &model {
        assert_eq!(
            &read_vec(&db, key),
            want,
            "after reopen: {}",
            String::from_utf8_lossy(key)
        );
    }
}

#[test]
fn a_crash_before_the_manifest_lands_keeps_the_pre_merge_store() {
    // The window the manifest exists for: a merge wrote its outputs and
    // renamed them into place, then the process died before the manifest
    // named them. Those files are unreachable and open must sweep them
    // rather than read them alongside the inputs they duplicate.
    //
    // Staged by building the post-merge files in a COPY and moving them
    // into the pre-merge store, because a merge legitimately deletes its
    // inputs -- an earlier version of this test restored an old manifest
    // over a merged store and was really testing whether open survives a
    // manifest naming deleted files, which is a different question (it
    // now answers it with a diagnosis rather than an ENOENT).
    let d = dir("mergewin");
    let mut db = Db::create(&d, common::files(small_opts(2))).unwrap();
    let mut model: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
    for round in 0u32..6 {
        for k in 0u32..100 {
            let key = format!("k{k:04}").into_bytes();
            let val = format!("v{round}-{k}").into_bytes();
            db.append(&key, &val);
            model.entry(key).or_default().push(val);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    drop(db);

    let pre: Vec<String> = std::fs::read_dir(&d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".sup"))
        .collect();

    // A copy of the store carries on and merges; its outputs are the
    // files a crash would have left behind unnamed.
    let d2 = dir("mergewin2");
    for name in std::fs::read_dir(&d).unwrap() {
        let name = name.unwrap().file_name();
        std::fs::copy(d.join(&name), d2.join(&name)).unwrap();
    }
    let mut db2 = Db::open(&d2, common::files(small_opts(2))).unwrap();
    for k in 0u32..100 {
        db2.append(format!("k{k:04}").as_bytes(), b"extra");
    }
    db2.commit().unwrap();
    db2.flush().unwrap();
    drop(db2);
    let post: Vec<String> = std::fs::read_dir(&d2)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".sup") && !pre.contains(&n.to_string()))
        .collect();
    assert!(
        !post.is_empty(),
        "the copy produced no new segments; the window was not staged"
    );
    for name in &post {
        std::fs::copy(d2.join(name), d.join(name)).unwrap();
    }

    let db = Db::open(&d, common::files(small_opts(2))).unwrap();
    let after: Vec<String> = std::fs::read_dir(&d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".sup"))
        .collect();
    assert_eq!(
        after.len(),
        pre.len(),
        "every unnamed segment must be swept: kept {after:?} against a manifest naming {pre:?}"
    );
    for (key, want) in &model {
        assert_eq!(
            &read_vec(&db, key),
            want,
            "the manifest's store, with no trace of the unnamed merge: {}",
            String::from_utf8_lossy(key)
        );
    }
}

#[test]
fn every_key_survives_partitioning_and_range_merges_at_scale() {
    scale()
}

fn scale() {
    // The contract tests above use stores too small to make a partition
    // boundary interesting. This one loads enough to force the initial
    // partitioning AND several per-range merges, then demands every key
    // back. A fence that does not tile the key space loses keys silently
    // here and nowhere smaller.
    let d = dir("scale");
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 512 << 10,
            l0_trigger: 3,
            partition_bytes: None,
            ..common::options()
        },
    )
    .unwrap();
    let n = 60_000u32;
    let filler = vec![b'x'; 100];
    for i in 0..n {
        let key = format!("k{i:08}").into_bytes();
        let mut val = i.to_le_bytes().to_vec();
        val.extend_from_slice(&filler);
        db.append(&key, &val);
        if i % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    let (par, l0) = db.levels();
    assert!(
        par > 1,
        "expected several partitions, got {par} with {l0} in the tail"
    );

    let mut missing = Vec::new();
    for i in 0..n {
        let key = format!("k{i:08}").into_bytes();
        let mut want = i.to_le_bytes().to_vec();
        want.extend_from_slice(&filler);
        let got = read_vec(&db, &key);
        if got != vec![want] {
            missing.push((i, got.len()));
        }
    }
    assert!(
        missing.is_empty(),
        "{} keys wrong, first ten {:?} ({par} partitions, {l0} tail)",
        missing.len(),
        &missing[..missing.len().min(10)]
    );
}

#[test]
fn count_is_exact_for_variable_width_values_through_seals_and_merges() {
    // The case `count_fixed` cannot serve: every key holds a different
    // number of values and every value is a different length, so the only
    // other way to answer is to walk the length prefixes.
    let d = dir("counts");
    let mut db = Db::create(&d, small_opts(2)).unwrap();
    let mut model: HashMap<Vec<u8>, u64> = HashMap::new();
    for round in 0u32..8 {
        for k in 0u32..120 {
            let key = format!("k{k:04}").into_bytes();
            // A varying number of values per key per round, each of a
            // varying length.
            for j in 0..(k % 5) + 1 {
                let val = vec![b'v'; ((k + j + round) % 37 + 1) as usize];
                db.append(&key, &val);
                *model.entry(key.clone()).or_default() += 1;
            }
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    let (par, l0) = db.levels();
    assert!(par + l0 > 1, "expected several segments, got {par}+{l0}");

    for (key, want) in &model {
        assert_eq!(
            db.count(key).unwrap(),
            *want,
            "key {}",
            String::from_utf8_lossy(key)
        );
        // And it agrees with actually reading them, which is the only
        // definition of correct that matters.
        assert_eq!(read_vec(&db, key).len() as u64, *want);
    }
    drop(db);

    let db = Db::open(&d, small_opts(2)).unwrap();
    for (key, want) in &model {
        assert_eq!(
            db.count(key).unwrap(),
            *want,
            "after reopen: {}",
            String::from_utf8_lossy(key)
        );
    }
}

#[test]
fn every_n_loses_the_unsynced_tail_whole_and_never_in_part() {
    // SyncPolicy::EveryN's contract: the WAL is written every commit and
    // synced every nth, so a crash loses at most n batches -- and what it
    // loses it loses WHOLE. Emulated the only honest way in one process:
    // tear the file inside the unsynced tail, since a same-process reopen
    // would otherwise find the page cache still holding what the device
    // never got.
    use supdb::SyncPolicy;
    let d = dir("everyn");
    // The WAL's own window, on its arm; see `wal_arm`.
    let opts = Options {
        sync: SyncPolicy::EveryN(16),
        ..wal_arm()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // 16 commits reach a barrier; the next 7 do not.
    for c in 0u32..23 {
        db.append(format!("k{c:03}").as_bytes(), &c.to_le_bytes());
        db.commit().unwrap();
    }
    drop(db);
    let wal = d.join("wal-00000000");
    let len = std::fs::metadata(&wal).unwrap().len();
    // Tear a few bytes off the end: the last unsynced frame is torn, the
    // ones before it are intact-but-unsynced, and the sixteen before those
    // were behind a barrier.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&wal)
        .unwrap()
        .set_len(len - 5)
        .unwrap();

    let db = Db::open(&d, opts).unwrap();
    for c in 0u32..16 {
        assert_eq!(
            read_vec(&db, format!("k{c:03}").as_bytes()),
            vec![c.to_le_bytes().to_vec()],
            "a synced record must survive"
        );
    }
    // Everything after the tear is gone; everything intact before it is
    // served (this emulation tore only the last frame), and no record is
    // ever duplicated or served out of order.
    assert_eq!(
        read_vec(&db, b"k022"),
        Vec::<Vec<u8>>::new(),
        "the torn frame is the crash point"
    );
    for c in 16u32..22 {
        assert_eq!(read_vec(&db, format!("k{c:03}").as_bytes()).len(), 1);
    }
}

/// A buffered flush is answered once its segment and the slot naming it
/// are durable, and needs nothing of its log: the log's frames since the
/// last sync were never fsynced -- a flush under `EveryN` commits under
/// the policy, as a commit does -- so a crash after the answer may lose
/// them whole, and the store is the slot's segment.
#[test]
fn a_buffered_flush_is_answered_by_its_slot_and_needs_nothing_of_its_log() {
    use supdb::SyncPolicy;
    let d = dir("flushnolog");
    let opts = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        ..wal_arm()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for c in 0u32..500 {
        db.append(format!("k{c:04}").as_bytes(), &c.to_le_bytes());
        if c % 50 == 49 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    drop(db);
    // The crash's shape: every frame the log took since its header is
    // gone, as unsynced frames may be.
    for e in std::fs::read_dir(&d).unwrap() {
        let p = e.unwrap().path();
        let is_wal = p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("wal-"));
        if is_wal {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&p)
                .unwrap()
                .set_len(8)
                .unwrap();
        }
    }
    let db = Db::open(&d, opts).unwrap();
    for c in 0u32..500 {
        assert_eq!(
            read_vec(&db, format!("k{c:04}").as_bytes()),
            vec![c.to_le_bytes().to_vec()],
            "a flushed record survives the loss of its log"
        );
    }
}

/// A seal's batched lay (`Options::seal_lays_runs`) writes the files the
/// record at a time does, byte for byte, its ordered indexes too: a drain
/// of a shuffled load whose keys run from the empty key through `0xff`
/// keys, of every length either side of the records' four-byte pad, with
/// values of every length up to and past the lay's batch; then seals cut at
/// the partitions' fences into several pieces, the upper ones fresh keys
/// alone and laid, the lower ones holding deletes, second values and puts
/// over older values -- a tombstone and a value each -- which the lay
/// leaves to the record at a time. The count says which pieces were laid.
#[test]
fn a_seal_laid_a_batch_at_a_time_writes_the_record_at_a_times_bytes() {
    let mut keys: Vec<Vec<u8>> = vec![Vec::new(), vec![0xff; 1], vec![0xff; 16], vec![0xff; 40]];
    for i in 0u32..6000 {
        let klen = (i % 37) as usize;
        let mut k = format!("{:05}", (i * 7919) % 6000).into_bytes();
        k.resize(5 + klen, b'k' + (i % 3) as u8);
        keys.push(k);
    }
    let value = |i: usize, round: u32| -> Vec<u8> {
        let vlen = match i % 211 {
            0 => 70_000,
            1 => 1,
            n => 1 + (n * 13) % 400,
        };
        (0..vlen)
            .map(|j| (j as u32 ^ i as u32 ^ round) as u8)
            .collect()
    };
    let mut files: Vec<std::collections::BTreeMap<String, Vec<u8>>> = Vec::new();
    let mut laid = Vec::new();
    let mut pieces = 0u64;
    for lays in [true, false] {
        let d = dir(if lays { "seallays" } else { "seallaysoff" });
        let opts = Options {
            seal_lays_runs: lays,
            inline_bytes: 128 << 10,
            partition_bytes: Some(256 << 10),
            // Every seal builds the copy the lay reads, and no merge but
            // the drain's rewrites what the seals wrote before the files
            // are read.
            seal_snapshot_far: true,
            l0_trigger: usize::MAX,
            // One seed for both stores, whose files are compared byte for
            // byte.
            hash_seed: Some([1, 2]),
            ..common::files(wal_arm())
        };
        let mut db = Db::create(&d, opts).unwrap();
        for (i, k) in keys.iter().enumerate() {
            db.append(k, &value(i, 0));
            if i % 300 == 299 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let first = db.seal_waits().seal_laid;
        let merges = db.seal_waits().merges;
        let partitions = db.segments() as u64;
        // Then rounds over every range, some keys of the first half deleted
        // or given a second value, the second half's written once.
        for round in 1u32..3 {
            for (i, k) in keys.iter().enumerate().skip(round as usize).step_by(5) {
                let low = k.get(1).is_some_and(|b| *b < b'3');
                if low && i % 7 == 0 {
                    db.delete(k);
                } else if low && i % 7 == 1 {
                    db.append(k, &value(i, round + 10));
                    db.append(k, &value(i, round + 20));
                } else if low {
                    db.put(k, &value(i, round));
                } else {
                    // A key of its own, so its chain is the one value.
                    let mut fresh = k.clone();
                    fresh.push(b'0' + round as u8);
                    db.append(&fresh, &value(i, round));
                }
            }
            db.commit().unwrap();
            db.seal().unwrap();
            db.settle().unwrap();
        }
        let after = db.seal_waits().seal_laid;
        pieces = db.segments() as u64 - partitions;
        assert_eq!(
            db.seal_waits().merges,
            merges,
            "lays {lays}: no merge past the drain's"
        );
        laid.push((first, after));
        for (i, k) in keys.iter().enumerate().take(50) {
            assert!(
                !read_vec(&db, k).is_empty() || i % 7 == 0,
                "lays {lays}: key {i} reads"
            );
        }
        drop(db);
        let mut m = std::collections::BTreeMap::new();
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_str().unwrap().to_string();
            if name.ends_with(".sup") || name.ends_with(".oidx") {
                m.insert(name, std::fs::read(&p).unwrap());
            }
        }
        assert!(
            m.len() > 2,
            "lays {lays}: the seals left several files: {:?}",
            m.keys()
        );
        files.push(m);
    }
    // The premise: the first drain's one piece laid; the rounds' seals laid
    // their clean pieces and left the others; the record at a time laid none.
    assert_eq!(laid[0].0, 1, "the drain's piece was laid");
    assert!(
        laid[0].1 > laid[0].0,
        "a round laid a clean piece: {laid:?}"
    );
    assert!(
        laid[0].1 - laid[0].0 < pieces,
        "a round left a piece with a delete to the record at a time: {laid:?} of {pieces}"
    );
    assert_eq!(laid[1], (0, 0), "nothing laid with the option off");
    let (a, b) = (&files[0], &files[1]);
    assert_eq!(
        a.keys().collect::<Vec<_>>(),
        b.keys().collect::<Vec<_>>(),
        "the same files"
    );
    for (name, bytes) in a {
        let first = first_difference(name, bytes, &b[name]);
        assert!(
            first.is_none(),
            "{name} differs between the lay and the record at a time, first at {first:?}"
        );
    }
}

/// The bytes of a store's files but its log's: the live WAL and its spare
/// are pre-written and recycled at sizes of their own
/// (`Options::recycle_wal`), and say nothing of what the store holds.
fn dir_bytes(d: &std::path::Path) -> u64 {
    std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            !n.starts_with("wal-") && !n.starts_with("spare-")
        })
        .map(|e| e.metadata().unwrap().len())
        .sum()
}

/// The empty key, and the empty value, as the first write into a memtable:
/// a reservation of no bytes at the tail of an arena that had no block yet
/// answered offset 0 without making one, and the write of nothing at that
/// offset asked for a block nobody had published, so the first write of a
/// fresh store, and the first after every seal, panicked ("an offset past
/// what was published") if its key was empty.
#[test]
fn an_empty_key_may_be_the_first_write_into_a_memtable() {
    let d = dir("emptykey-first");
    let mut db = Db::create(&d, common::options()).unwrap();
    db.append(b"", b"first");
    db.append(b"after", b"");
    db.commit().unwrap();
    assert_eq!(read_vec(&db, b""), vec![b"first".to_vec()]);
    assert_eq!(read_vec(&db, b"after"), vec![Vec::<u8>::new()]);
    // After a seal the live table is fresh again: an empty key first, then
    // an empty value first of a key that follows.
    db.seal().unwrap();
    db.settle().unwrap();
    db.append(b"", b"second");
    db.commit().unwrap();
    assert_eq!(
        read_vec(&db, b""),
        vec![b"first".to_vec(), b"second".to_vec()]
    );
    db.seal().unwrap();
    db.settle().unwrap();
    db.append(b"k", b"");
    db.commit().unwrap();
    assert_eq!(read_vec(&db, b"k"), vec![Vec::<u8>::new()]);
    // And through a reopen, whose replay writes the same way.
    drop(db);
    let db = Db::open(&d, common::options()).unwrap();
    assert_eq!(
        read_vec(&db, b""),
        vec![b"first".to_vec(), b"second".to_vec()]
    );
    assert_eq!(read_vec(&db, b"k"), vec![Vec::<u8>::new()]);
    assert_eq!(read_vec(&db, b"after"), vec![Vec::<u8>::new()]);
}

#[test]
fn a_delete_ends_older_values_and_later_appends_start_fresh() {
    let d = dir("delete");
    let mut db = Db::create(&d, common::options()).unwrap();
    db.append(b"k", b"v1");
    db.append(b"k", b"v2");
    db.commit().unwrap();
    db.seal().unwrap();
    db.append(b"k", b"v3");
    db.commit().unwrap();
    assert_eq!(
        read_vec(&db, b"k"),
        vec![b"v1".to_vec(), b"v2".to_vec(), b"v3".to_vec()]
    );
    db.delete(b"k");
    assert_eq!(
        read_vec(&db, b"k"),
        Vec::<Vec<u8>>::new(),
        "a delete ends everything before it, sealed or not"
    );
    assert_eq!(db.count(b"k").unwrap(), 0);
    db.append(b"k", b"v4");
    db.commit().unwrap();
    assert_eq!(read_vec(&db, b"k"), vec![b"v4".to_vec()]);
    assert_eq!(db.count(b"k").unwrap(), 1);
    db.seal().unwrap();
    assert_eq!(
        read_vec(&db, b"k"),
        vec![b"v4".to_vec()],
        "through a sealed tombstone"
    );
    drop(db);
    let mut db = Db::open(&d, common::options()).unwrap();
    assert_eq!(read_vec(&db, b"k"), vec![b"v4".to_vec()], "after reopen");
    db.flush().unwrap();
    assert_eq!(read_vec(&db, b"k"), vec![b"v4".to_vec()], "after the merge");
    assert_eq!(db.count(b"k").unwrap(), 1);
    let mut scanned = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| scanned.push((k.to_vec(), v.to_vec()))),
    )
    .unwrap();
    assert_eq!(scanned, vec![(b"k".to_vec(), b"v4".to_vec())]);
    // A delete of a key never written is a tombstone too; it masks nothing.
    db.delete(b"never");
    db.commit().unwrap();
    assert_eq!(read_vec(&db, b"never"), Vec::<Vec<u8>>::new());
    // A delete with no later append: empty through seal and merge, and the
    // key leaves the scan once the merge has dropped it.
    db.delete(b"k");
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(read_vec(&db, b"k"), Vec::<Vec<u8>>::new());
    assert_eq!(db.count(b"k").unwrap(), 0);
    let mut scanned = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| scanned.push((k.to_vec(), v.to_vec()))),
    )
    .unwrap();
    assert!(
        scanned.is_empty(),
        "a merged-away key does not scan: {scanned:?}"
    );
}

#[test]
fn deleted_values_do_not_survive_the_merge() {
    let d = dir("delete-merge");
    let opts = Options {
        seal_bytes: 256 << 10,
        l0_trigger: 3,
        ..common::files(common::options())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let filler = vec![b'x'; 200];
    for i in 0..4_000u32 {
        let k = format!("key-{i:06}");
        db.append(k.as_bytes(), &filler);
        db.append(k.as_bytes(), &filler);
        if i % 100 == 99 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    let before = dir_bytes(&d);
    for i in (0..4_000u32).step_by(2) {
        db.delete(format!("key-{i:06}").as_bytes());
        if i % 200 == 198 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let after = dir_bytes(&d);
    assert!(
        (after as f64) <= (before as f64) * 0.7,
        "the merge must reclaim the deleted half: {before} -> {after} bytes"
    );
    for i in 0..4_000u32 {
        let k = format!("key-{i:06}");
        let got = read_vec(&db, k.as_bytes());
        if i % 2 == 0 {
            assert!(got.is_empty(), "{k} was deleted");
            assert_eq!(db.count(k.as_bytes()).unwrap(), 0);
        } else {
            assert_eq!(got.len(), 2, "{k} must keep both values");
            assert_eq!(db.count(k.as_bytes()).unwrap(), 2);
        }
    }
    let mut keys: Vec<Vec<u8>> = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, _| {
            if keys.last().map(|l| l.as_slice()) != Some(k) {
                keys.push(k.to_vec());
            }
        }),
    )
    .unwrap();
    assert_eq!(keys.len(), 2_000, "only the live half scans");
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    assert!(read_vec(&db, b"key-000000").is_empty());
    assert_eq!(read_vec(&db, b"key-000001").len(), 2);
}

#[test]
fn a_batch_without_its_commit_frame_is_lost_whole() {
    // A batch is the frames between commit frames. If the crash lands
    // anywhere inside the second batch -- inside its commit frame, exactly
    // at it, or inside its last record -- the whole batch is gone, and it
    // stays gone after the next commit rather than being adopted by it.
    let d = dir("torn-batch");
    // The WAL's own window, on its arm; see `wal_arm`.
    let mut db = Db::create(&d, wal_arm()).unwrap();
    for i in 0..3u32 {
        db.append(format!("a{i}").as_bytes(), b"A");
    }
    db.commit().unwrap();
    for i in 0..3u32 {
        db.append(format!("b{i}").as_bytes(), b"B");
    }
    db.commit().unwrap();
    let tail = db.wal_durable().2 as usize;
    drop(db);
    // Cut from the log's tail, not the file's end: the file runs on in the
    // zeros its pre-write left (`Options::wal_ahead_bytes`).
    let wal = d.join("wal-00000000");
    let full = std::fs::read(&wal).unwrap()[..tail].to_vec();
    for cut in [3usize, 17, 17 + 12] {
        let dd = dir(&format!("torn-batch-{cut}"));
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            if e.file_name() != "wal-00000000" {
                std::fs::copy(e.path(), dd.join(e.file_name())).unwrap();
            }
        }
        std::fs::write(dd.join("wal-00000000"), &full[..full.len() - cut]).unwrap();
        let mut db = Db::open(&dd, wal_arm()).unwrap();
        for i in 0..3u32 {
            assert_eq!(
                read_vec(&db, format!("a{i}").as_bytes()),
                vec![b"A".to_vec()],
                "cut {cut}: the committed batch survives"
            );
            assert!(
                read_vec(&db, format!("b{i}").as_bytes()).is_empty(),
                "cut {cut}: a batch without its commit frame is gone whole"
            );
        }
        db.append(b"c0", b"C");
        db.commit().unwrap();
        drop(db);
        let db = Db::open(&dd, wal_arm()).unwrap();
        assert_eq!(read_vec(&db, b"c0"), vec![b"C".to_vec()]);
        for i in 0..3u32 {
            assert!(
                read_vec(&db, format!("b{i}").as_bytes()).is_empty(),
                "cut {cut}: still gone after another commit"
            );
        }
    }
}

#[test]
fn idle_io_priority_and_sync_spreading_change_nothing_observable() {
    // These two knobs move where the seal's and merge's bytes go and when;
    // neither may change what a reader sees, through seals, merges and a
    // reopen. The idle class may be ignored by the host's scheduler and
    // the syscall may fail -- both are silent by design, and the store
    // must be identical either way.
    use supdb::BackgroundIo;
    let d = dir("ioprio");
    let opts = Options {
        seal_bytes: 256 << 10,
        l0_trigger: 3,
        background_io: BackgroundIo::Idle,
        seal_sync_every: 64 << 10,
        partition_bytes: Some(512 << 10),
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let filler = vec![b'y'; 120];
    for i in 0..20_000u32 {
        db.append(format!("k{i:06}").as_bytes(), &filler);
        db.append(format!("k{i:06}").as_bytes(), &i.to_le_bytes());
        if i % 250 == 249 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    for i in (0..20_000u32).step_by(997) {
        let got = read_vec(&db, format!("k{i:06}").as_bytes());
        assert_eq!(got.len(), 2, "k{i:06}");
        assert_eq!(got[1], i.to_le_bytes().to_vec());
    }
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    let mut n = 0usize;
    db.scan(b"", usize::MAX, kv(&mut |_, _| n += 1)).unwrap();
    assert_eq!(n, 40_000, "every value survives the knobs and a reopen");
}

#[test]
fn ordered_pieces_are_promoted_to_partitions_without_a_merge() {
    // A log's shape: every seal's keys lie above everything sealed before,
    // so nothing overlaps and nothing needs merging. With promotion each
    // piece becomes a partition by rename; the merge phase stays near
    // zero and every key reads back through the fences.
    let d = dir("promote");
    let opts = Options {
        seal_bytes: 256 << 10,
        l0_trigger: 3,
        partition_bytes: None,
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let filler = vec![b'p'; 100];
    for i in 0..12_000u32 {
        let k = format!("log-{i:08}");
        db.append(k.as_bytes(), &filler);
        db.append(k.as_bytes(), &i.to_le_bytes());
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    let (parts, l0) = db.levels();
    assert!(
        parts >= 4,
        "ordered pieces should have become partitions: {parts} partitions, {l0} pieces"
    );
    assert_eq!(l0, 0);
    let (_, _, merge_ns) = db.phase_ns();
    assert!(
        merge_ns < 50_000_000,
        "promotion should not spend a merge's time: {merge_ns} ns"
    );
    for i in (0..12_000u32).step_by(997) {
        let got = read_vec(&db, format!("log-{i:08}").as_bytes());
        assert_eq!(got.len(), 2, "log-{i:08}");
        assert_eq!(got[1], i.to_le_bytes().to_vec());
    }
    let mut n = 0usize;
    let mut last: Vec<u8> = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, _| {
            assert!(k >= last.as_slice(), "scan order");
            last = k.to_vec();
            n += 1;
        }),
    )
    .unwrap();
    assert_eq!(n, 24_000);
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(read_vec(&db, b"log-00011999").len(), 2, "after reopen");
    assert_eq!(read_vec(&db, b"log-00000000").len(), 2);
    let mut names: Vec<String> = std::fs::read_dir(&d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".sup"))
        .collect();
    names.sort();
    assert!(
        names.iter().all(|n| n.starts_with("par-")),
        "every segment is a partition: {names:?}"
    );
}

#[test]
fn a_wal_header_torn_by_power_loss_opens_and_is_rewritten() {
    // A seal rotates to a fresh WAL whose eight-byte header has been
    // written and not synced -- nothing in it has, until the first commit
    // into it. A power loss there leaves a prefix of the header, and the
    // store must open on its segments alone, then write a whole header
    // before appending. The crash experiment tears exactly this in a third
    // of its trials; this is the one-shot version.
    let d = dir("torn-header");
    let opts = Options {
        seal_bytes: 1 << 10,
        // The seal's rotation; a rotation by size has its own test.
        seal_rotates_wal: true,
        // A fresh file's header, which a power loss can leave a prefix of.
        // A recycled file is whole, and its header is rewritten in place
        // within its first page, so a lost write leaves the old header over
        // frames whose CRCs fail under the new file's id
        // (`a_recycled_wal_never_adopts_a_frame_from_its_previous_life`).
        recycle_wal: false,
        ..common::options()
    };
    let newest_wal = |d: &std::path::Path| -> std::path::PathBuf {
        let mut wals: Vec<std::path::PathBuf> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("wal-"))
            .collect();
        wals.sort();
        wals.last().unwrap().clone()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for i in 0u32..64 {
        db.append(format!("k{i:03}").as_bytes(), &[7u8; 64]);
        db.commit().unwrap();
    }
    db.flush().unwrap();
    drop(db);
    for (round, cut) in [0u64, 1, 3, 7].into_iter().enumerate() {
        let live = newest_wal(&d);
        assert_eq!(
            std::fs::metadata(&live).unwrap().len(),
            8 + 16,
            "a rotated WAL holds only its header"
        );
        std::fs::OpenOptions::new()
            .write(true)
            .open(&live)
            .unwrap()
            .set_len(cut)
            .unwrap();
        let mut db = Db::open(&d, opts.clone()).unwrap();
        for i in 0u32..64 {
            assert_eq!(
                read_vec(&db, format!("k{i:03}").as_bytes()),
                vec![vec![7u8; 64]]
            );
        }
        let key = format!("after{round}");
        db.append(key.as_bytes(), b"x");
        db.commit().unwrap();
        drop(db);
        let mut db = Db::open(&d, opts.clone()).unwrap();
        assert_eq!(
            read_vec(&db, key.as_bytes()),
            vec![b"x".to_vec()],
            "cut {cut}: the header was rewritten whole"
        );
        // Seal so the next round starts from a header-only live WAL again.
        db.flush().unwrap();
        drop(db);
    }
}

#[test]
fn a_recycled_wal_never_adopts_a_frame_from_its_previous_life() {
    // With `recycle_wal`, a rotation renames a retired WAL into place and
    // writes over its old frames. If the new life commits less than the
    // old one did, the old life's frames sit past the new tail -- intact,
    // CRC-correct under the old id -- and replay must stop at the new tail
    // rather than read them. Their keys are already in a segment, so
    // adopting one would show as a duplicated value.
    let d = dir("recycle-stale");
    let opts = Options {
        recycle_wal: true,
        seal_bytes: 64 << 10,
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Life 1 of wal-00000000: about 3 seals' worth, so the file is long.
    // Out of order, so the writes go through the log: keys in order above
    // the store's greatest go to a segment directly and leave the log
    // empty, and a test of them under a file pre-written whole found a
    // long live file without one stale frame in it.
    for n in 0u32..3000 {
        let i = n * 7919 % 3000;
        db.append(format!("k{i:05}").as_bytes(), &[1u8; 64]);
        if n % 50 == 49 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // The flush's landing retired the files it covers and kept one as the
    // spare; the next rotation takes it, and the live WAL is then a
    // recycled file with a long stale tail behind an eight-byte header.
    assert!(
        std::fs::read_dir(&d).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("spare-")),
        "a retired WAL is kept as the spare"
    );
    let (before, _, _) = db.wal_durable();
    let mut fills = 0u32;
    while db.wal_durable().0 == before {
        db.append(format!("f{fills:05}").as_bytes(), &[2u8; 64]);
        db.commit().unwrap();
        fills += 1;
        assert!(fills < 10_000, "the log never rotated");
    }
    let (live, _, _) = db.wal_durable();
    let bytes = std::fs::read(&live).unwrap();
    assert!(
        bytes.len() > 4096 && bytes[8..].iter().any(|&b| b != 0),
        "the live WAL should be a recycled file with old frames behind the header"
    );
    // Life 2: two small batches, then a crash.
    db.append(b"new-a", b"A");
    db.commit().unwrap();
    db.append(b"new-b", b"B");
    db.commit().unwrap();
    drop(db);

    let db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(read_vec(&db, b"new-a"), vec![b"A".to_vec()]);
    assert_eq!(read_vec(&db, b"new-b"), vec![b"B".to_vec()]);
    for i in 0u32..3000 {
        let got = read_vec(&db, format!("k{i:05}").as_bytes());
        assert_eq!(
            got.len(),
            1,
            "k{i:05} came back {} times: a stale frame was adopted",
            got.len()
        );
    }
    for i in 0..fills {
        assert_eq!(read_vec(&db, format!("f{i:05}").as_bytes()).len(), 1);
    }
    drop(db);
    // And again after another commit and reopen: the truncation at open
    // must have cut the stale tail so nothing behind the new frames is
    // ever read.
    let mut db = Db::open(&d, opts.clone()).unwrap();
    db.append(b"new-c", b"C");
    db.commit().unwrap();
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(read_vec(&db, b"new-c"), vec![b"C".to_vec()]);
    for i in (0u32..3000).step_by(97) {
        assert_eq!(read_vec(&db, format!("k{i:05}").as_bytes()).len(), 1);
    }
}

#[test]
fn a_syncing_store_pre_writes_its_wal_ahead_of_the_tail_and_not_whole() {
    // `wal_ahead_bytes`: nothing pre-written whole and no spare at create,
    // the live file pre-written a reach past a commit's end and no further
    // than the rotation's size and a reach, the frames after a reopen
    // landing at the tail and not past the zeros, and a store whose commits
    // do not sync pre-writing nothing. Only a run of small commits: a commit of
    // at most thirty-two kibibytes counts toward a run, and one that does
    // not fit what is pre-written pre-writes a reach once the run has
    // written a reach itself, so the run's first commits append; a commit
    // over thirty-two kibibytes appends, pre-writes nothing and ends the
    // run; a reopened store begins a run; and a run goes on across a
    // rotation. Without the option, the whole reach past every commit from
    // a file's first.
    let spares = |d: &std::path::Path| {
        std::fs::read_dir(d)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("spare-")
            })
            .count()
    };
    let page = |n: u64| (n + 4095) & !4095;
    let ahead = 256u64 << 10;
    let opts = Options {
        wal_ahead_bytes: ahead as usize,
        ..common::options()
    };
    assert!(opts.recycle_wal && matches!(opts.sync, supdb::SyncPolicy::Always));
    let d = dir("wal-ahead");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let (live, _, _) = db.wal_durable();
    assert!(
        std::fs::metadata(&live).unwrap().len() < 4096,
        "nothing is pre-written at create"
    );
    assert_eq!(spares(&d), 0, "no spare is made at create");
    let mut model: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
    // Sixty writes, about five kilobytes of frames: a small commit.
    let write = |db: &mut Db, round: u32, model: &mut HashMap<Vec<u8>, Vec<Vec<u8>>>| {
        for i in 0u32..60 {
            let k = format!("k{:04}", (i * 13 + round) % 400).into_bytes();
            let v = format!("r{round}i{i}").repeat(8).into_bytes();
            db.append(&k, &v);
            model.entry(k).or_default().push(v);
        }
        db.commit().unwrap();
    };
    // Forty writes of a kilobyte: a large commit.
    let big = |db: &mut Db, round: u32, model: &mut HashMap<Vec<u8>, Vec<Vec<u8>>>| {
        for i in 0u32..40 {
            let k = format!("b{round:02}{i:03}").into_bytes();
            let v = vec![b'a' + (i % 26) as u8; 1024];
            db.append(&k, &v);
            model.entry(k).or_default().push(v);
        }
        db.commit().unwrap();
    };
    // Small commits until the file has been pre-written `reaches` times,
    // each commit's file held to the rule: `run` is what the run has
    // written and `extent` what is pre-written. Answers how many commits
    // appended before the first pre-write.
    let small_run = |db: &mut Db,
                     round: &mut u32,
                     run: &mut u64,
                     extent: &mut u64,
                     reaches: u32,
                     model: &mut HashMap<Vec<u8>, Vec<Vec<u8>>>| {
        let (mut reached, mut appended, mut into) = (0u32, 0u32, 0u32);
        while into < 5 {
            assert!(
                *round < 2000,
                "{reaches} reaches in two thousand small commits"
            );
            let before = db.wal_durable().2;
            write(db, *round, model);
            let (live, synced, written) = db.wal_durable();
            let len = std::fs::metadata(&live).unwrap().len();
            assert_eq!(synced, written, "round {round}: the commit synced");
            assert!(written - before < 32 << 10, "round {round}: a small commit");
            *run += written - before;
            if written > *extent && *run >= ahead {
                *extent = page(written + ahead);
                reached += 1;
            }
            assert_eq!(
                len,
                (*extent).max(written),
                "round {round}: {len} bytes for a tail at {written}, a run of {run} and {extent} pre-written"
            );
            appended += (reached == 0) as u32;
            into += (reached >= reaches) as u32;
            *round += 1;
        }
        appended
    };
    let (mut round, mut run, mut extent) = (0u32, 0u64, 0u64);
    let appended = small_run(&mut db, &mut round, &mut run, &mut extent, 3, &mut model);
    assert!(
        appended >= 40,
        "a run's first commits append until they have written a reach: {appended}"
    );
    // Large commits, into what is pre-written and past it: nothing more is
    // pre-written, and the run ends.
    let mut past = 0;
    for r in 0u32..12 {
        let before = db.wal_durable().2;
        big(&mut db, r, &mut model);
        let (live, _, written) = db.wal_durable();
        assert!(written - before > 32 << 10, "a large commit");
        let len = std::fs::metadata(&live).unwrap().len();
        assert_eq!(
            len,
            extent.max(written),
            "large round {r}: {len} bytes for a tail at {written} with {extent} pre-written"
        );
        past += (written > extent) as u32;
    }
    assert!(past >= 2, "the large commits ran past what was pre-written");
    run = 0;
    let appended = small_run(&mut db, &mut round, &mut run, &mut extent, 1, &mut model);
    assert!(
        appended >= 40,
        "a run after a large commit starts again from nothing: {appended}"
    );
    drop(db); // crash, zeros past the tail
    let mut db = Db::open(&d, opts.clone()).unwrap();
    for (k, want) in &model {
        assert_eq!(&read_vec(&db, k), want, "after the first crash");
    }
    // The replay cut the file at its tail, and a reopened store's run
    // starts from nothing.
    let (live, _, written) = db.wal_durable();
    assert_eq!(std::fs::metadata(&live).unwrap().len(), written);
    (run, extent) = (0, written);
    let appended = small_run(&mut db, &mut round, &mut run, &mut extent, 1, &mut model);
    assert!(
        appended >= 40,
        "a reopened store's run appends first: {appended}"
    );
    drop(db); // crash again: the frames after the reopen are at the tail
    let db = Db::open(&d, opts.clone()).unwrap();
    for (k, want) in &model {
        assert_eq!(&read_vec(&db, k), want, "after the second crash");
    }
    drop(db);

    // A run goes on across a rotation: the first rotation finds no spare,
    // and the fresh file's first commit, which does not fit, pre-writes.
    let d = dir("wal-ahead-rotate");
    let small = 64u64 << 10;
    let rot = Options {
        wal_ahead_bytes: small as usize,
        seal_bytes: 256 << 10,
        ..common::options()
    };
    let mut db = Db::create(&d, rot).unwrap();
    let first = db.wal_durable().0;
    let mut rotated = false;
    for round in 0u32..400 {
        write(&mut db, round, &mut HashMap::new());
        if db.wal_durable().0 != first {
            // The commit that crossed the size rotated the log behind
            // itself; the next is the fresh file's first.
            write(&mut db, 1000 + round, &mut HashMap::new());
            let (live, _, written) = db.wal_durable();
            assert_eq!(
                std::fs::metadata(&live).unwrap().len(),
                page(written + small),
                "the first commit after a rotation in a run pre-writes a reach"
            );
            rotated = true;
            break;
        }
    }
    assert!(
        rotated,
        "four hundred small commits rotate a log of 256 KiB"
    );
    drop(db);

    let d = dir("wal-ahead-buffered");
    let opts = Options {
        sync: supdb::SyncPolicy::EveryN(u32::MAX),
        wal_ahead_bytes: ahead as usize,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for round in 0u32..10 {
        write(&mut db, round, &mut HashMap::new());
    }
    let (live, _, written) = db.wal_durable();
    assert_eq!(
        std::fs::metadata(&live).unwrap().len(),
        written,
        "a store whose commits do not sync pre-writes nothing"
    );
    assert_eq!(spares(&d), 0);
}

#[test]
fn recycling_survives_crashes_and_leaves_no_spare_after_close() {
    let d = dir("recycle-crash");
    let opts = Options {
        recycle_wal: true,
        seal_bytes: 32 << 10,
        l0_trigger: 2,
        ..common::options()
    };
    let mut model: HashMap<Vec<u8>, Vec<Vec<u8>>> = HashMap::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for round in 0u32..12 {
        for i in 0u32..400 {
            let k = format!("k{:04}", (i * 7 + round) % 500).into_bytes();
            let v = format!("r{round}i{i}").into_bytes();
            db.append(&k, &v);
            model.entry(k).or_default().push(v);
        }
        db.commit().unwrap();
        if round % 4 == 3 {
            drop(db); // crash
            db = Db::open(&d, opts.clone()).unwrap();
            for (k, want) in &model {
                assert_eq!(&read_vec(&db, k), want, "after the crash in round {round}");
            }
        }
    }
    db.close().unwrap();
    let spares = std::fs::read_dir(&d)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("spare-")
        })
        .count();
    assert_eq!(spares, 0, "close leaves no spare behind");
    let db = Db::open(&d, opts).unwrap();
    for (k, want) in &model {
        assert_eq!(&read_vec(&db, k), want);
    }
}

#[test]
fn a_flipped_byte_anywhere_in_a_batch_loses_that_batch_and_the_ones_after() {
    // The CRC is per batch. The contract it must keep is the one a
    // CRC per frame gave: damage anywhere inside a batch -- a record
    // frame's header, its key, its value, the commit frame -- loses that
    // batch and every batch after it, and nothing before it. Every byte
    // offset of a three-batch WAL is flipped in turn.
    let d = dir("flip");
    let mut db = Db::create(&d, common::options()).unwrap();
    let mut ends = Vec::new();
    for b in 0u32..3 {
        for i in 0..4u32 {
            db.append(
                format!("b{b}k{i}").as_bytes(),
                format!("v{b}{i}").as_bytes(),
            );
        }
        if b == 1 {
            db.delete(b"b0k0");
        }
        db.commit().unwrap();
        ends.push(db.wal_durable().2 as usize);
    }
    drop(db);
    let wal = d.join("wal-00000000");
    // The file runs on past the last batch in the zeros its pre-write
    // left (`Options::wal_ahead_bytes`); every byte of the batches is
    // flipped, with the zeros behind them as the log leaves them.
    let full = std::fs::read(&wal).unwrap();
    let tail = *ends.last().unwrap();
    assert!(full.len() >= tail && full[tail..].iter().all(|&b| b == 0));
    // Past the file's header and page 0's: the batches, all in that page.
    assert!(
        tail < 4096,
        "premise: the three batches in the log's first page"
    );
    for off in 8 + 16..tail {
        let dd = dir(&format!("flip-{off}"));
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            if e.file_name() != "wal-00000000" {
                std::fs::copy(e.path(), dd.join(e.file_name())).unwrap();
            }
        }
        let mut damaged = full.clone();
        damaged[off] ^= 0x5a;
        std::fs::write(dd.join("wal-00000000"), &damaged).unwrap();
        // The batch that holds this byte, and so the number that survive.
        let survive = ends.iter().position(|&e| off < e).unwrap();
        // A batch a later commit's page header names, changed, is refused:
        // a sync covered it. The last batch, which no header names yet,
        // reads as the log's end.
        let db = match Db::open(&dd, common::options()) {
            Ok(db) => db,
            Err(e) if survive < 2 && e.to_string().contains("a durable commit is missing") => {
                let _ = std::fs::remove_dir_all(&dd);
                continue;
            }
            Err(e) => panic!("offset {off} (batch {survive} damaged): open refused the store: {e}"),
        };
        assert_eq!(
            survive, 2,
            "offset {off}: batch {survive}, which a header names, opened"
        );
        for b in 0u32..3 {
            for i in 0..4u32 {
                let key = format!("b{b}k{i}");
                let got = read_vec(&db, key.as_bytes());
                let deleted = b == 0 && i == 0 && survive >= 2;
                let want: Vec<Vec<u8>> = if (b as usize) < survive && !deleted {
                    vec![format!("v{b}{i}").into_bytes()]
                } else {
                    Vec::new()
                };
                assert_eq!(
                    got, want,
                    "offset {off} (batch {survive} damaged): key {key}"
                );
            }
        }
    }
}

#[test]
fn put_replaces_and_append_accumulates() {
    // The two write verbs. YCSB's update is a put; the load is appends; the
    // external harness confused them once and every Zipfian rewrite piled
    // onto its key until reads walked the pile.
    let d = dir("put");
    let mut db = Db::create(&d, common::options()).unwrap();
    db.append(b"k", b"1");
    db.append(b"k", b"2");
    db.commit().unwrap();
    assert_eq!(read_vec(&db, b"k"), vec![b"1".to_vec(), b"2".to_vec()]);
    db.put(b"k", b"3");
    db.commit().unwrap();
    assert_eq!(read_vec(&db, b"k"), vec![b"3".to_vec()], "a put replaces");
    assert_eq!(db.count(b"k").unwrap(), 1);
    db.append(b"k", b"4");
    db.commit().unwrap();
    assert_eq!(
        read_vec(&db, b"k"),
        vec![b"3".to_vec(), b"4".to_vec()],
        "appends after a put accumulate again"
    );
    drop(db);
    let db = Db::open(&d, common::options()).unwrap();
    assert_eq!(
        read_vec(&db, b"k"),
        vec![b"3".to_vec(), b"4".to_vec()],
        "and the WAL replays the same"
    );
}

/// A store that merges does not accumulate ordered indexes whose segments
/// are gone. The sweep at open would collect them, but a process that
/// merges for hours never reaches it: the leak was found as 53,596 files in
/// one store directory on a run at a hundred million keys, and it is
/// counted here without reopening, because reopening is what hid it.
#[test]
fn a_merge_takes_the_ordered_index_with_the_segment_it_retires() {
    let d = dir("ord-leak");
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 64 << 10,
            partition_bytes: Some(128 << 10),
            ..Default::default()
        },
    )
    .unwrap();
    for round in 0u32..12 {
        for k in 0u32..2_000 {
            let key = format!("key-{k:06}").into_bytes();
            db.append(
                &key,
                format!("value-{round}-{k}-{}", "z".repeat(40)).as_bytes(),
            );
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    db.settle().unwrap();
    let count = |suffix: &str| {
        std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(suffix))
            .count()
    };
    let (segs, ords) = (count(".sup"), count(".oidx"));
    assert!(segs > 0, "the store sealed nothing, so this proves nothing");
    assert_eq!(
        ords, segs,
        "{ords} ordered indexes for {segs} segments: the retired ones leaked"
    );
}

#[test]
fn an_advising_store_advises_the_ordered_companions_too() {
    // `Db::advise` walks the segments, and a segment's ordered companion is
    // not one of them, so the companion was left on the kernel's default
    // readahead under every policy. It is reached only by `seek`'s binary
    // search -- the most random access the engine makes -- and out of core
    // the default's readahead fetched a window per probe to consume eight
    // bytes, costing 12% of scan throughput on a store past the page cache.
    // Nothing failed and no check could see it.
    let build = |name: &str, advice: ReadAdvice| {
        let d = dir(name);
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 64 << 10,
                partition_bytes: Some(128 << 10),
                read_advice: advice,
                ..Default::default()
            },
        )
        .unwrap();
        for round in 0u32..6 {
            for k in 0u32..2_000 {
                let key = format!("key-{k:06}").into_bytes();
                db.append(&key, format!("v-{round}-{k}-{}", "z".repeat(40)).as_bytes());
            }
            db.commit().unwrap();
            db.flush().unwrap();
        }
        db.settle().unwrap();
        db
    };

    let db = build("ord-advice-adaptive", ReadAdvice::Adaptive);
    let (advised, total) = db.ords_advised();
    assert!(total > 1, "{total} segments: this proves nothing");
    assert_eq!(advised, total, "{advised} of {total} companions advised");

    // A scan long enough to want readahead puts the segments on the kernel's
    // default -- the companion must not follow them there, because a binary
    // search is random in either phase. It has to be a long one: a scan is
    // advised by the span it will walk, and a short scan now keeps
    // MADV_RANDOM for the segments too.
    db.scan(b"key-000000", 100_000, kv(&mut |_, _| {})).unwrap();
    assert!(!db.advice_random(), "the scan did not switch the segments");
    let (advised, total) = db.ords_advised();
    assert_eq!(
        advised,
        total,
        "a scan un-advised {} companions",
        total - advised
    );

    // And the arm that prices the advice still gets none of it, or it is
    // measuring the same thing twice.
    let db = build("ord-advice-normal", ReadAdvice::Normal);
    let (advised, total) = db.ords_advised();
    assert!(total > 1, "{total} segments: this proves nothing");
    assert_eq!(advised, 0, "{advised} of {total} advised under Normal");
}

#[test]
fn a_short_scan_keeps_the_random_advice_and_a_long_one_gives_it_up() {
    // `Adaptive` put the segments on the kernel's default for every scan,
    // because a scan walks values in order and wants the pages ahead of it.
    // That is right for a long scan and wrong for a short one: out of core a
    // hundred-entry scan ran 9.4x faster under MADV_RANDOM, each of its seeks
    // paying for a readahead it never read, while a hundred-thousand-entry
    // scan ran 3.6x slower under it. The limit says which is which before a
    // page is touched, so the store does not have to guess.
    let d = dir("scan-span-advice");
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 64 << 10,
            partition_bytes: Some(128 << 10),
            scan_readahead_bytes: 256 << 10,
            ..Default::default()
        },
    )
    .unwrap();
    for round in 0u32..6 {
        for k in 0u32..3_000 {
            let key = format!("key-{k:06}").into_bytes();
            db.append(&key, format!("v-{round}-{k}-{}", "z".repeat(60)).as_bytes());
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    db.settle().unwrap();

    // A point read leaves the store advised random; that much was already so.
    let _ = db.read_all(b"key-000001", vf(&mut |_| {})).unwrap();
    assert!(db.advice_random(), "a point read should advise random");

    // A scan of one entry cannot span the threshold, so it must NOT give the
    // advice up. This is the case that was 9.4x slow.
    db.scan(b"key-000000", 1, kv(&mut |_, _| {})).unwrap();
    assert!(
        db.advice_random(),
        "a one-entry scan dropped MADV_RANDOM: it cannot span {} bytes",
        256 << 10
    );

    // A scan long enough to cover the threshold several times over wants the
    // readahead, and has to be able to ask for it.
    db.scan(b"key-000000", 100_000, kv(&mut |_, _| {})).unwrap();
    assert!(
        !db.advice_random(),
        "a 100,000-entry scan kept MADV_RANDOM: readahead is what it is for"
    );

    // And back, because the span is asked per scan rather than latched once.
    db.scan(b"key-000000", 1, kv(&mut |_, _| {})).unwrap();
    assert!(
        db.advice_random(),
        "the advice did not come back for a short scan"
    );

    // Reopened, not created. `open` sorts its own segments instead of going
    // through `sort_segs`, so the mean a scan compares against was seeded to
    // zero there and every scan took the short path however long it was. The
    // create path above cannot see that, which is the whole reason this is
    // here.
    drop(db);
    let db = Db::open(
        &d,
        Options {
            seal_bytes: 64 << 10,
            partition_bytes: Some(128 << 10),
            scan_readahead_bytes: 256 << 10,
            ..Default::default()
        },
    )
    .unwrap();
    db.scan(b"key-000000", 100_000, kv(&mut |_, _| {})).unwrap();
    assert!(
        !db.advice_random(),
        "after reopen a 100,000-entry scan kept MADV_RANDOM: the mean was never seeded"
    );
    db.scan(b"key-000000", 1, kv(&mut |_, _| {})).unwrap();
    assert!(
        db.advice_random(),
        "after reopen the advice did not come back"
    );
}

/// What a scan over the store must answer, kept beside it: each key's live
/// values in append order, and the keys any unsealed source has touched
/// since the last flush, which the point reads of `check` sample. A scan
/// visits a key and counts it toward its limit only where the key holds a
/// value: a key whose values a delete took is no key of a scan's, wherever
/// the delete and the values lie.
#[derive(Default)]
struct ScanModel {
    vals: BTreeMap<Vec<u8>, Vec<Vec<u8>>>,
    touched: BTreeSet<Vec<u8>>,
}

impl ScanModel {
    fn append(&mut self, db: &mut Db, key: &str, val: &str) {
        db.append(key.as_bytes(), val.as_bytes());
        self.vals
            .entry(key.as_bytes().to_vec())
            .or_default()
            .push(val.as_bytes().to_vec());
        self.touched.insert(key.as_bytes().to_vec());
    }
    fn delete(&mut self, db: &mut Db, key: &str) {
        db.delete(key.as_bytes());
        self.vals
            .entry(key.as_bytes().to_vec())
            .or_default()
            .clear();
        self.touched.insert(key.as_bytes().to_vec());
    }
    /// A flush merges every unsealed source into the partitions and drops
    /// the keys with nothing left.
    fn flushed(&mut self) {
        self.vals.retain(|_, v| !v.is_empty());
        self.touched.clear();
    }
    /// The keys a scan visits, in order: those that hold a value.
    fn visited(&self) -> Vec<&[u8]> {
        self.vals
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, _)| k.as_slice())
            .collect()
    }
    /// One scan against the model, stream and count.
    fn check_one(&self, db: &Reader, from: &[u8], limit: usize, state: &str) {
        self.compare_scan(db, &self.visited(), from, limit, state);
    }
    /// One scan of `db` from `from` at `limit` held to the model as it
    /// streams: every entry the scan hands over against the model's next, in
    /// order, none missing at the end, and the count it returns against the
    /// keys the model visits. The model's entries are found by a binary
    /// search over `visited` (sorted, as `visited` makes it) and walked beside
    /// the scan, and nothing is collected: comparing two vectors of cloned
    /// entries, the unbounded scans from every start allocated millions of
    /// pairs a check, which was most of the time of the tests that check
    /// after every step. The first divergence is what a failure names.
    fn compare_scan(&self, db: &Reader, visited: &[&[u8]], from: &[u8], limit: usize, state: &str) {
        let lossy = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let i = visited.partition_point(|k| *k < from);
        let keys = &visited[i..visited.len().min(i.saturating_add(limit))];
        let mut want = keys
            .iter()
            .flat_map(|k| self.vals[*k].iter().map(move |v| (*k, v.as_slice())));
        let mut at = 0usize;
        let mut bad: Option<String> = None;
        let n = db
            .scan(
                from,
                limit,
                kv(&mut |k, v| {
                    if bad.is_none() {
                        match want.next() {
                            Some((wk, wv)) if wk == k && wv == v => {}
                            w => {
                                bad = Some(format!(
                                    "entry {at}: got ({:?}, {:?}), want {:?}",
                                    lossy(k),
                                    lossy(v),
                                    w.map(|(a, b)| (lossy(a), lossy(b)))
                                ))
                            }
                        }
                    }
                    at += 1;
                }),
            )
            .unwrap();
        if bad.is_none() {
            if let Some((wk, wv)) = want.next() {
                bad = Some(format!(
                    "entry {at}: the scan ended, want ({:?}, {:?})",
                    lossy(wk),
                    lossy(wv)
                ));
            }
        }
        if let Some(bad) = bad {
            panic!("{state}: scan from {:?} limit {limit}: {bad}", lossy(from));
        }
        assert_eq!(
            n,
            keys.len(),
            "{state}: count from {:?} limit {limit}",
            lossy(from)
        );
    }
    /// Every scan the store can be asked for, against the model: from every
    /// visited key, from between them, from below and from past the end,
    /// at limits from one to unbounded. Both the stream and the count.
    fn check(&self, db: &Reader, state: &str) {
        // Point reads and counts of a sample of every key ever written,
        // deleted ones included: a scan and a read take different paths
        // into the memtables, and a lookup that answered nothing while the
        // scans stayed right went unseen until this was added.
        for k in self.touched.iter().step_by(7) {
            let want = self.vals.get(k).cloned().unwrap_or_default();
            assert_eq!(
                read_vec(db, k),
                want,
                "{state}: read {:?}",
                String::from_utf8_lossy(k)
            );
            assert_eq!(
                db.count(k).unwrap(),
                want.len() as u64,
                "{state}: count {:?}",
                String::from_utf8_lossy(k)
            );
        }
        self.check_scans(db, state);
    }

    /// The store walked end to end a page at a time (`Reader::scan_page`),
    /// `page` keys a page, against the model: each page hands over the
    /// model's next `page` keys with their values and names where the next
    /// starts, but the last, which hands over what is left and names none.
    fn check_pages(&self, db: &Reader, page: usize, state: &str) {
        let visited = self.visited();
        let lossy = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let mut from: Vec<u8> = Vec::new();
        let mut at = 0usize;
        for turn in 0..=visited.len() {
            let want = &visited[at..visited.len().min(at + page)];
            let mut got: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
            let p = db
                .scan_page(
                    &from,
                    page,
                    kv(&mut |k, v| match got.last_mut() {
                        Some((lk, vs)) if lk.as_slice() == k => vs.push(v.to_vec()),
                        _ => got.push((k.to_vec(), vec![v.to_vec()])),
                    }),
                )
                .unwrap();
            let wanted: Vec<(Vec<u8>, Vec<Vec<u8>>)> = want
                .iter()
                .map(|k| (k.to_vec(), self.vals[*k].clone()))
                .collect();
            assert_eq!(
                (p.keys, &got),
                (want.len(), &wanted),
                "{state}: page {turn} of {page} from {:?}",
                lossy(&from)
            );
            at += want.len();
            match p.next {
                Some(next) => {
                    assert_eq!(p.keys, page, "{state}: page {turn} names a next page");
                    let last = &got.last().expect("a full page").0;
                    assert_eq!(
                        next,
                        [last.as_slice(), &[0]].concat(),
                        "{state}: page {turn}'s next starts just above its last key"
                    );
                    from = next;
                }
                None => {
                    assert!(p.keys < page, "{state}: page {turn} short of its limit");
                    assert_eq!(at, visited.len(), "{state}: the pages reached the end");
                    return;
                }
            }
        }
        panic!("{state}: the pages of {page} never ended");
    }

    /// The scans of `check` alone, for a store that must stay far from
    /// point reads (`Options::scan_cache_copies_fit`).
    fn check_scans(&self, db: &Reader, state: &str) {
        let visited = self.visited();
        // Every visited key is a start while there are few; past a few
        // hundred, every scan still streams every key but the starts are
        // sampled, or a check over a burst of thousands takes minutes in
        // the debug build.
        let step = visited.len().div_ceil(400).max(1);
        let sample = visited.iter().step_by(step);
        let mut starts: Vec<Vec<u8>> = sample.clone().map(|k| k.to_vec()).collect();
        starts.extend(sample.map(|k| [k, &b"+"[..]].concat()));
        starts.push(Vec::new());
        starts.push(b"a".to_vec());
        starts.push(b"zzz".to_vec());
        for from in &starts {
            for &limit in &[1usize, 2, 3, 5, 17, usize::MAX] {
                self.compare_scan(db, &visited, from, limit, state);
            }
        }
    }
}

/// Where a scan-limit fixture leaves its deletes and the values they take.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DelShape {
    /// The keys and their deletes in the live table.
    Unsealed,
    /// The keys and their deletes sealed into one piece, before any
    /// partition: the piece holds a record with no value for each.
    Piece,
    /// The keys in a piece, their deletes unsealed over it.
    OverAPiece,
    /// The keys in the partitions, their deletes unsealed over them.
    OverPartitions,
    /// The keys in the partitions, their deletes in a piece over them.
    PieceOverPartitions,
    /// The keys written and deleted past the partitions' last key, sealed
    /// and flushed: a run of pieces the flush would promote by rename.
    PastThePartitions,
}

/// A store whose first keys are deleted every other one, left in `shape`,
/// with its model: forty keys `key-00000` on, two values on every third,
/// and eight of the sixteen from `first` deleted, `first` being four in
/// the shape past the partitions, whose first four keys are the partition
/// the rest are past, and zero in every other.
fn deleted_every_other(d: &std::path::Path, o: Options, shape: DelShape) -> (Db, ScanModel) {
    let key = |k: u32| format!("key-{k:05}");
    let mut db = Db::create(
        d,
        Options {
            seal_bytes: 1 << 30,
            direct_ingest: false,
            ..o
        },
    )
    .unwrap();
    let mut m = ScanModel::default();
    let first = if shape == DelShape::PastThePartitions {
        4
    } else {
        0
    };
    let write = |db: &mut Db, m: &mut ScanModel, keys: std::ops::Range<u32>| {
        for k in keys {
            m.append(db, &key(k), &format!("v{k}"));
            if k % 3 == 0 {
                m.append(db, &key(k), &format!("w{k}"));
            }
        }
    };
    let delete = |db: &mut Db, m: &mut ScanModel| {
        for k in (first..first + 16).step_by(2) {
            m.delete(db, &key(k));
        }
    };
    match shape {
        DelShape::Unsealed => {
            write(&mut db, &mut m, 0..40);
            db.commit().unwrap();
            delete(&mut db, &mut m);
            db.commit().unwrap();
        }
        DelShape::Piece => {
            write(&mut db, &mut m, 0..40);
            delete(&mut db, &mut m);
            db.commit().unwrap();
            db.seal().unwrap();
            db.settle().unwrap();
        }
        DelShape::OverAPiece => {
            write(&mut db, &mut m, 0..40);
            db.commit().unwrap();
            db.seal().unwrap();
            db.settle().unwrap();
            delete(&mut db, &mut m);
            db.commit().unwrap();
        }
        DelShape::OverPartitions | DelShape::PieceOverPartitions => {
            write(&mut db, &mut m, 0..40);
            db.commit().unwrap();
            db.flush().unwrap();
            m.flushed();
            delete(&mut db, &mut m);
            db.commit().unwrap();
            if shape == DelShape::PieceOverPartitions {
                db.seal().unwrap();
                db.settle().unwrap();
            }
        }
        DelShape::PastThePartitions => {
            write(&mut db, &mut m, 0..first);
            db.commit().unwrap();
            db.flush().unwrap();
            m.flushed();
            write(&mut db, &mut m, first..40);
            delete(&mut db, &mut m);
            db.commit().unwrap();
            db.flush().unwrap();
            m.flushed();
        }
    }
    (db, m)
}

/// A scan's limit counts the keys it answers, wherever the deletes and the
/// values they took lie: with eight of the first sixteen keys deleted, a
/// scan of ten hands over ten keys' values, through every scan path
/// (`scan_path_arms`), on the writer and on a handle, and with the deletes
/// in each place a store keeps them (`DelShape`). Every other start and
/// limit is held to the model beside it (`ScanModel::check`).
#[test]
fn a_scans_limit_counts_the_keys_that_hold_a_value() {
    use DelShape::*;
    let shapes = [
        Unsealed,
        Piece,
        OverAPiece,
        OverPartitions,
        PieceOverPartitions,
        PastThePartitions,
    ];
    for (arm, o) in scan_path_arms() {
        for shape in shapes {
            let name = format!("{arm} {shape:?}");
            let d = dir(&format!("limit-counts-{arm}-{shape:?}"));
            let (db, m) = deleted_every_other(&d, o.clone(), shape);
            // The fixture is the shape it names.
            let (parts, pieces) = db.levels();
            let want = match shape {
                Unsealed => (0, 0),
                Piece | OverAPiece => (0, 1),
                OverPartitions | PastThePartitions => (parts.max(1), 0),
                PieceOverPartitions => (parts.max(1), 1),
            };
            assert_eq!((parts, pieces), want, "{name}: partitions and pieces");
            let r = db.reader().unwrap();
            for (who, src) in [("writer", &*db), ("handle", &r)] {
                let mut keys: Vec<Vec<u8>> = Vec::new();
                let n = src
                    .scan(
                        b"",
                        10,
                        kv(&mut |k, _| {
                            if keys.last().map(Vec::as_slice) != Some(k) {
                                keys.push(k.to_vec());
                            }
                        }),
                    )
                    .unwrap();
                assert_eq!(
                    (n, keys.len()),
                    (10, 10),
                    "{name}: the {who}'s scan of ten counts and hands over ten keys"
                );
                m.check(src, &format!("{name}, the {who}"));
                for page in [1, 2, 3, 7, 10, 64] {
                    m.check_pages(src, page, &format!("{name}, the {who}"));
                }
            }
            drop(r);
            db.close().unwrap();
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A page of no keys names its own start as the next, and a page that ends
/// at the store's last key names a next page that hands over nothing and
/// names none, whatever the keys: the empty key, keys of `0xff` bytes, and
/// a key of the longest length, whose next page starts at a key one byte
/// longer than a key may be.
#[test]
fn a_page_names_where_the_next_starts_at_the_edges_of_the_key_space() {
    let d = dir("page-edges");
    let mut db = Db::create(&d, common::options()).unwrap();
    let long = vec![0xffu8; u16::MAX as usize];
    let keys: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0],
        vec![0xff],
        vec![0xff, 0xff],
        long.clone(),
    ];
    for k in &keys {
        db.append(k, b"v");
    }
    db.commit().unwrap();
    let none =
        |db: &Db, from: &[u8], limit: usize| db.scan_page(from, limit, kv(&mut |_, _| {})).unwrap();
    for sealed in [false, true] {
        let state = if sealed { "flushed" } else { "unsealed" };
        assert_eq!(
            none(&db, b"\x01", 0),
            supdb::Page {
                keys: 0,
                next: Some(b"\x01".to_vec())
            },
            "{state}: a page of no keys"
        );
        // Every key a page of one, each naming the next just above it.
        let mut from = Vec::new();
        for k in &keys {
            let p = none(&db, &from, 1);
            let next = [k.as_slice(), &[0]].concat();
            assert_eq!(
                p,
                supdb::Page {
                    keys: 1,
                    next: Some(next.clone())
                },
                "{state}: the page of key {:?}",
                &k[..k.len().min(4)]
            );
            from = next;
        }
        assert_eq!(
            from.len(),
            u16::MAX as usize + 1,
            "{state}: past the longest key"
        );
        assert_eq!(
            none(&db, &from, 1),
            supdb::Page {
                keys: 0,
                next: None
            },
            "{state}: the page after the last key"
        );
        // The whole store in one page that ends at its last key.
        assert_eq!(
            none(&db, b"", keys.len()).next,
            Some([long.as_slice(), &[0]].concat()),
            "{state}: a page ending at the last key"
        );
        assert_eq!(
            none(&db, b"", keys.len() + 1),
            supdb::Page {
                keys: keys.len(),
                next: None
            },
            "{state}: a page past the last key"
        );
        db.flush().unwrap();
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A flush promotes a piece past the partitions' last key by rename, and
/// takes none that holds a record with no value -- a delete of a key
/// nothing was written to after it -- which it merges instead, so that no
/// partition holds one and a partition's walk counts its records as the
/// keys a scan answers. The same piece with puts in the deletes' place,
/// each a tombstone with a value after it, or with appends alone, is
/// promoted. Each is asked with the piece's facts from its writer and, the
/// store reopened between the seal and the flush, from the open's walk of
/// its records.
#[test]
fn a_promotion_takes_no_piece_that_holds_a_key_with_no_value() {
    let key = |k: u32| format!("key-{k:05}");
    for (what, write) in [("deletes", 0u8), ("puts", 1), ("appends", 2)] {
        for reopened in [false, true] {
            let name = format!("{what}{}", if reopened { ", reopened" } else { "" });
            let d = dir(&format!("promote-bare-{what}-{reopened}"));
            let o = Options {
                seal_bytes: 1 << 30,
                direct_ingest: false,
                ..common::options()
            };
            let mut db = Db::create(&d, o.clone()).unwrap();
            let mut m = ScanModel::default();
            for k in 0..4 {
                m.append(&mut db, &key(k), &format!("v{k}"));
            }
            db.commit().unwrap();
            db.flush().unwrap();
            m.flushed();
            assert_eq!(db.levels(), (1, 0), "{name}: one partition below the piece");
            for k in 4..40 {
                m.append(&mut db, &key(k), &format!("v{k}"));
            }
            for k in (4..20).step_by(2) {
                match write {
                    0 => m.delete(&mut db, &key(k)),
                    1 => {
                        m.delete(&mut db, &key(k));
                        m.append(&mut db, &key(k), &format!("p{k}"));
                    }
                    _ => {}
                }
            }
            db.commit().unwrap();
            db.seal().unwrap();
            db.settle().unwrap();
            assert_eq!(db.levels(), (1, 1), "{name}: a piece past the partition");
            if reopened {
                db.crash();
                db = Db::open(&d, o.clone()).unwrap();
                assert_eq!(db.levels(), (1, 1), "{name}: the piece reopened");
            }
            let before = db.promotions().0;
            db.flush().unwrap();
            m.flushed();
            let promoted = db.promotions().0 - before;
            let (parts, pieces) = db.levels();
            if write == 0 {
                assert_eq!(
                    (promoted, parts, pieces),
                    (0, 1, 0),
                    "{name}: the piece merged, not promoted"
                );
            } else {
                assert_eq!(
                    (promoted, parts, pieces),
                    (1, 2, 0),
                    "{name}: the piece promoted"
                );
            }
            m.check(&db, &name);
            db.close().unwrap();
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A store a release from before the rule that no partition holds a
/// record with no value left -- a piece holding deletes with nothing after
/// them promoted to a partition, and slots that say nothing of the
/// partitions (`Db::write_as_older_release`) -- scans by the keys that
/// hold a value once reopened: the open walks every partition the slot
/// says nothing of and finds the one, the scans take the merge paths while
/// it stands, and the flush merges it out, after which the slots say the
/// partitions hold none and the open after walks nothing. Through every
/// scan path.
#[test]
fn a_store_an_older_release_promoted_into_scans_by_the_keys_that_hold_a_value() {
    let key = |k: u32| format!("key-{k:05}");
    for (arm, o) in scan_path_arms() {
        let name = format!("older-promoted {arm}");
        let d = dir(&format!("older-promoted-{arm}"));
        let o = Options {
            seal_bytes: 1 << 30,
            direct_ingest: false,
            ..o
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        db.write_as_older_release(true);
        let mut m = ScanModel::default();
        for k in 0..4 {
            m.append(&mut db, &key(k), &format!("v{k}"));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        for k in 4..40 {
            m.append(&mut db, &key(k), &format!("v{k}"));
        }
        for k in (4..20).step_by(2) {
            m.delete(&mut db, &key(k));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        // The older release's store: the piece holding the deletes
        // promoted, and slots saying nothing of the partitions.
        assert_eq!(
            (db.promotions().0, db.levels()),
            (1, (2, 0)),
            "{name}: the piece promoted"
        );
        db.close().unwrap();
        let mut db = Db::open(&d, o.clone()).unwrap();
        assert_eq!(
            db.bare_walks(),
            (2, 1),
            "{name}: both partitions walked, one bare"
        );
        m.check(&db, &format!("{name}, reopened"));
        for page in [1, 3, 10] {
            m.check_pages(&db, page, &format!("{name}, reopened"));
        }
        let r = db.reader().unwrap();
        m.check(&r, &format!("{name}, reopened, a handle"));
        drop(r);
        // The store written again: its next landing merges the partition
        // that holds them, due whatever stands over it.
        m.append(&mut db, &key(40), "after");
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        assert_eq!(db.levels().1, 0, "{name}: nothing above the partitions");
        m.check(&db, &format!("{name}, merged"));
        db.close().unwrap();
        let db = Db::open(&d, o.clone()).unwrap();
        assert_eq!(
            db.bare_walks(),
            (0, 0),
            "{name}: the slot says the partitions clean"
        );
        m.check(&db, &format!("{name}, merged and reopened"));
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The flush merges such a partition out where nothing stands over it. The
/// piece a flush sealed may be a partition by the time its drain looks,
/// promoted by link at its landing, and the partition that holds a record
/// with no value is due by itself. Held here in that order -- the seal
/// handed and landed, its piece promoted, then the flush -- with the
/// background's own plan off (`Options::merge_plan_idle`), which merges the
/// partition at an idle turn after a scan and so before most flushes. The
/// drain looked for what was due only where a piece stood: a store flushed,
/// settled and closed in this order kept the partition, its slot said
/// nothing of the partitions, and the open after walked all three -- the
/// test above, twice in 240 runs six at a time beside four busy loops.
/// Where the flush partitions, and where it schedules the merge and the
/// settle joins it (`Options::partition_on_flush`).
#[test]
fn a_flush_merges_out_a_partition_holding_no_value_whose_piece_a_landing_promoted() {
    let key = |k: u32| format!("key-{k:05}");
    for (arm, partition_on_flush) in [("partitioning", true), ("scheduling", false)] {
        let name = format!("older-promoted-landed {arm}");
        let d = dir(&format!("older-promoted-landed-{arm}"));
        let o = Options {
            seal_bytes: 1 << 30,
            direct_ingest: false,
            merge_plan_idle: false,
            partition_on_flush,
            ..common::options()
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        db.write_as_older_release(true);
        let mut m = ScanModel::default();
        for k in 0..4 {
            m.append(&mut db, &key(k), &format!("v{k}"));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        m.flushed();
        for k in 4..40 {
            m.append(&mut db, &key(k), &format!("v{k}"));
        }
        for k in (4..20).step_by(2) {
            m.delete(&mut db, &key(k));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        m.flushed();
        assert_eq!(
            db.levels(),
            (2, 0),
            "{name}: the piece that holds the deletes promoted"
        );
        db.close().unwrap();
        let mut db = Db::open(&d, o.clone()).unwrap();
        assert_eq!(
            db.bare_walks(),
            (2, 1),
            "{name}: both partitions walked, one bare"
        );
        // The seal handed with no flush behind it, and landed: its piece,
        // of a key above the last partition's, is a partition by link.
        m.append(&mut db, &key(40), "after");
        db.commit().unwrap();
        db.seal().unwrap();
        let since = std::time::Instant::now();
        while db.in_flight().0 || db.levels() != (3, 0) {
            assert!(
                since.elapsed() < std::time::Duration::from_secs(60),
                "{name}: the seal's piece promoted at its landing: {:?} {:?}",
                db.in_flight(),
                db.levels()
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            (db.promotions().0, db.in_flight().1),
            (1, false),
            "{name}: premise: the piece promoted, and no merge begun of the partition under it"
        );
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        m.check(&db, &format!("{name}, merged"));
        db.close().unwrap();
        let db = Db::open(&d, o.clone()).unwrap();
        assert_eq!(
            db.bare_walks(),
            (0, 0),
            "{name}: the slot says the partitions clean"
        );
        m.check(&db, &format!("{name}, merged and reopened"));
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store this release wrote is walked at no open, and one an older
/// release wrote over after it is walked at the next: a slot such a
/// release writes says nothing of the partitions (`MANIFEST_CLEAN`), and
/// one of its promotions may have made a partition that holds a record
/// with no value.
#[test]
fn a_slot_an_older_release_writes_has_the_partitions_walked() {
    let d = dir("older-slot-walks");
    let mut db = Db::create(&d, common::options()).unwrap();
    for k in 0..300u32 {
        db.append(format!("key-{k:05}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.close().unwrap();
    let mut db = Db::open(&d, common::options()).unwrap();
    assert_eq!(
        db.bare_walks(),
        (0, 0),
        "this release's store is walked at no open"
    );
    let parts = db.levels().0 as u64;
    assert!(parts > 0, "a store with partitions");
    db.write_as_older_release(true);
    for k in 300..320u32 {
        db.append(format!("key-{k:05}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let parts = db.levels().0 as u64;
    db.close().unwrap();
    let db = Db::open(&d, common::options()).unwrap();
    assert_eq!(
        db.bare_walks(),
        (parts, 0),
        "every partition walked after an older release's slot, none bare"
    );
    db.close().unwrap();
    let db = Db::open(&d, common::options()).unwrap();
    assert_eq!(
        db.bare_walks(),
        (0, 0),
        "and at no open after this release's slot"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A store of one partition of two thousand keys whose record of
/// `key-01000` has a byte of its inline value changed on the device, made
/// in a store of files with the compact form off, so that the raw record
/// is what the key reads; and the options it was made with.
fn damaged_partition_store(name: &str) -> (std::path::PathBuf, Options) {
    let d = dir(name);
    let o = common::files(Options {
        zpages: supdb::ZPages::Off,
        ..common::options()
    });
    let mut db = Db::create(&d, o.clone()).unwrap();
    for k in 0..2000u32 {
        db.append(
            format!("key-{k:05}").as_bytes(),
            format!("value-{k:05}").as_bytes(),
        );
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "one partition");
    db.close().unwrap();
    let seg = common::store_names(&d)
        .into_iter()
        .find(|n| n.starts_with("par-") && n.ends_with(".sup"))
        .expect("the partition's file");
    let path = d.join(&seg);
    let mut bytes = std::fs::read(&path).unwrap();
    let at = bytes
        .windows(11)
        .position(|w| w == b"value-01000")
        .expect("the value inline in its record");
    bytes[at] = b'w';
    std::fs::write(&path, &bytes).unwrap();
    (d, o)
}

/// The open verifies each segment's key section against its checksum row
/// at the default (`KeyCheck::AtOpen`): a byte of a value held inline in a
/// partition's record changed on the device is refused at the open, in the
/// checksum's words and with the directory left as found; with the check
/// off (`KeyCheck::Never`) the same store opens, the section unchecked,
/// and the key answers the value its damaged record holds. Through the raw
/// form, a store of files whose segment is changed by its path.
#[test]
fn an_open_verifies_the_key_sections_unless_told_not_to() {
    let (d, o) = damaged_partition_store("verify-at-open");
    assert_eq!(
        o.key_check,
        supdb::KeyCheck::AtOpen,
        "the default checks at the open"
    );
    let before = common::store_names(&d);
    let e = Db::open(&d, o.clone()).err().expect("the damage refused");
    assert!(
        e.to_string().contains("key index checksum mismatch"),
        "the refusal names the checksum: {e}"
    );
    assert_eq!(
        common::store_names(&d),
        before,
        "the directory left as found"
    );
    let db = Db::open(
        &d,
        Options {
            key_check: supdb::KeyCheck::Never,
            ..o
        },
    )
    .unwrap();
    assert_eq!(
        read_vec(&db, b"key-01000"),
        vec![b"walue-01000".to_vec()],
        "the damaged record read unchecked"
    );
    assert_eq!(read_vec(&db, b"key-01001"), vec![b"value-01001".to_vec()]);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// Checked at a piece's first read (`KeyCheck::AtFirstRead`), the store
/// with a damaged record opens, the open having read the section's header
/// alone; a key whose record lies in a sound piece answers its value; the
/// read of the damaged key is refused in the checksum's words, neither
/// answered from the damaged bytes nor taken for an absent key; and every
/// read after it is refused the same way, the sound key's and a scan's
/// included, until the store is opened again, every file it held kept.
#[test]
fn a_store_checked_at_first_read_refuses_the_read_that_meets_damage() {
    let (d, o) = damaged_partition_store("check-at-first-read");
    let before = common::store_names(&d);
    // The segment work run by the writer's calls alone, so that nothing
    // verifies the damaged piece before the reads below
    // (`Options::publish_in_background`): run on its own thread, its verify
    // met the damage first in one run of the gate, and the store answered
    // it to the sound key's read.
    let lazy = Options {
        key_check: supdb::KeyCheck::AtFirstRead,
        publish_in_background: false,
        ..o
    };
    let db = Db::open(&d, lazy.clone()).expect("the open reads no damaged piece");
    assert_eq!(
        read_vec(&db, b"key-00010"),
        vec![b"value-00010".to_vec()],
        "a record in a sound piece reads"
    );
    let refused = |what: &str, r: std::io::Result<u64>| {
        let e = r
            .err()
            .unwrap_or_else(|| panic!("{what}: the damage was answered"));
        assert!(
            e.to_string().contains("key index checksum mismatch"),
            "{what}: the refusal names the checksum: {e}"
        );
    };
    refused("the damaged key", db.read_all(b"key-01000", |_| {}));
    refused("the sound key after it", db.read_all(b"key-00010", |_| {}));
    refused("a count", db.count(b"key-00010"));
    let scanned = db.scan(b"key-00000", 10, |_, _| {});
    assert!(scanned.is_err(), "a scan after the damage is refused");
    drop(db);
    let after = common::store_names(&d);
    assert!(
        before.iter().all(|n| after.contains(n)),
        "nothing the store held went with the damage: {before:?} against {after:?}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Checked as it is read (`KeyCheck::AtFirstRead`), an open that rebuilds a
/// segment's ordered index read every key to do it, unverified: the
/// segment is opened again verifying its keys, as an open that checks at
/// the open opens it, and a damaged piece is refused there, in the
/// checksum's words, where the segment would otherwise stand on an index
/// built from bytes nobody wrote.
#[test]
fn a_store_checked_at_first_read_verifies_a_segment_whose_index_it_rebuilt() {
    let (d, o) = damaged_partition_store("check-at-first-read-rebuilt");
    let ords = ord_names(&d);
    assert!(!ords.is_empty(), "the partition's index");
    for n in &ords {
        std::fs::remove_file(d.join(n)).unwrap();
    }
    let e = Db::open(
        &d,
        Options {
            key_check: supdb::KeyCheck::AtFirstRead,
            ..o
        },
    )
    .err()
    .expect("the damage refused at the open that rebuilt the index");
    assert!(
        e.to_string().contains("key index checksum mismatch"),
        "the refusal names the checksum: {e}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Checked as it is read (`KeyCheck::AtFirstRead`), the open still reads a
/// segment's first key, for the prefix every seek of its ordered index
/// tests against: a byte of that key changed on the device is refused at
/// the open, in the checksum's words, where a prefix learned from it would
/// answer seeks from bytes nobody wrote. The first key here is longer than
/// a piece, so the byte lies past the piece the open's parse reads.
#[test]
fn a_store_checked_at_first_read_refuses_an_open_whose_first_key_is_damaged() {
    let d = dir("check-at-first-read-key0");
    let o = common::files(Options {
        zpages: supdb::ZPages::Off,
        ..common::options()
    });
    let mut first = b"a".to_vec();
    first.extend(std::iter::repeat_n(b'k', 20_000));
    let mut db = Db::create(&d, o.clone()).unwrap();
    db.append(&first, b"the first value");
    for k in 0..2000u32 {
        db.append(
            format!("key-{k:05}").as_bytes(),
            format!("value-{k:05}").as_bytes(),
        );
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "one partition");
    db.close().unwrap();
    let seg = common::store_names(&d)
        .into_iter()
        .find(|n| n.starts_with("par-") && n.ends_with(".sup"))
        .expect("the partition's file");
    let path = d.join(&seg);
    let mut bytes = std::fs::read(&path).unwrap();
    // The first record's key: past its first sixteen KiB, a piece on.
    let key = bytes
        .windows(64)
        .position(|w| w[0] == b'a' && w[1..].iter().all(|&b| b == b'k'))
        .expect("the first key in its record");
    let at = key + 18_000;
    assert_eq!(bytes[at], b'k', "inside the first key");
    bytes[at] ^= 0x01;
    std::fs::write(&path, &bytes).unwrap();
    let e = Db::open(
        &d,
        Options {
            key_check: supdb::KeyCheck::AtFirstRead,
            ..o
        },
    )
    .err()
    .expect("the first key's damage refused at the open");
    assert!(
        e.to_string().contains("key index checksum mismatch"),
        "the refusal names the checksum: {e}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// A store of a partition and level-0 pieces, closed: written under
/// `AtFirstRead`, so that its pieces' indexes carry their facts, for the
/// tests of a store reopened checked at first read.
fn first_read_store(name: &str) -> (std::path::PathBuf, Options) {
    let d = dir(name);
    let o = Options {
        key_check: supdb::KeyCheck::AtFirstRead,
        compact: false,
        ..common::options()
    };
    let mut db = Db::create(&d, o.clone()).unwrap();
    for k in 0..3000u32 {
        db.append(
            format!("key-{k:05}").as_bytes(),
            format!("value-{k:05}").as_bytes(),
        );
    }
    db.commit().unwrap();
    db.flush().unwrap();
    for k in (0..3000u32).step_by(5) {
        db.put(
            format!("key-{k:05}").as_bytes(),
            format!("again-{k:05}").as_bytes(),
        );
    }
    db.commit().unwrap();
    db.close().unwrap();
    (d, o)
}

fn first_read_value(k: u32) -> Vec<u8> {
    if k.is_multiple_of(5) {
        format!("again-{k:05}").into_bytes()
    } else {
        format!("value-{k:05}").into_bytes()
    }
}

/// The route a store checked at first read keeps while it keeps damage,
/// whatever became of the segments: damage kept with no piece failed
/// (`Db::keep_damage`, a liar, since a real failure keeps its segment on
/// its checks), the settle verifies and returns every segment, and the
/// route stays, every read's end answering the damage, until the store is
/// opened again.
#[test]
fn the_route_stays_over_kept_damage_once_every_segment_is_returned() {
    let (d, o) = first_read_store("first-read-kept-damage");
    let mut db = Db::open(
        &d,
        Options {
            publish_in_background: false,
            ..o
        },
    )
    .unwrap();
    let lazy = db.segments_checked_as_read();
    assert!(lazy > 0, "premise: segments left to their reads");
    db.keep_damage("segment liar: key index checksum mismatch in piece 0");
    let e = db.settle().expect_err("the settle answers the damage kept");
    assert!(e.to_string().contains("segment liar"), "{e}");
    let [returned, _, _, _] = db.key_check_counts();
    assert_eq!(
        (returned, db.segments_checked_as_read()),
        (lazy, 0),
        "premise: every segment returned"
    );
    assert!(db.key_checks_routed(), "the store keeps its route");
    let e = db
        .read_all(b"key-00010", vf(&mut |_| {}))
        .expect_err("a read answers the damage kept");
    assert!(e.to_string().contains("segment liar"), "{e}");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Checked at first read (`KeyCheck::AtFirstRead`), a store's segments
/// return to the plain mapping once every piece of each is verified: the
/// segment work verifies the pieces no read touched (`Db::settle` waits for
/// it), each segment is opened again on its file's mapping and published,
/// and a handle -- the writer's and one claimed before the return alike --
/// drops the route its reads ended through at its next read, so its reads
/// are a store's that verified at its open. Every key reads as written
/// before, during the checks and after.
#[test]
fn a_store_checked_at_first_read_returns_to_the_plain_mapping_once_verified() {
    let (d, o) = first_read_store("first-read-return");
    // The segment work run by the writer's calls alone, so that nothing
    // returns a segment before the settle (`Options::publish_in_background`):
    // on its own thread the upkeep returns a store this size a millisecond
    // after its open.
    let o = Options {
        publish_in_background: false,
        ..o
    };
    let db = Db::open(&d, o).unwrap();
    let lazy = db.segments_checked_as_read();
    assert!(lazy > 0, "segments left to their reads");
    assert!(db.key_checks_routed() && db.reads_end_through_checks());
    let h = db.reader().unwrap();
    assert!(h.reads_end_through_checks(), "a handle claimed before it");
    assert_eq!(read_vec(&db, b"key-00010"), vec![first_read_value(10)]);
    let mut db = db;
    db.settle().unwrap();
    let [returned, verified, _, _] = db.key_check_counts();
    assert_eq!(returned, lazy, "every segment returned");
    assert!(
        verified > 0,
        "the segment work verified what no read touched"
    );
    assert_eq!(db.segments_checked_as_read(), 0);
    assert!(!db.key_checks_routed(), "the store's route gone");
    for k in 0..3000u32 {
        let key = format!("key-{k:05}");
        assert_eq!(read_vec(&db, key.as_bytes()), vec![first_read_value(k)]);
        assert_eq!(read_vec(&h, key.as_bytes()), vec![first_read_value(k)]);
    }
    assert!(
        !db.reads_end_through_checks(),
        "the writer's reads are the plain path's"
    );
    assert!(!h.reads_end_through_checks(), "and the handle's");
    drop(h);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The return ranks the returned segments before it publishes them, and
/// the rank asks whether the store shares its live table, which the
/// upkeep reads inside an operation: a store that shares on demand,
/// checked at first read, has every segment returned by the upkeep's own
/// turns on its thread, and reads as written after.
#[test]
fn a_store_that_shares_its_live_table_returns_its_segments_to_the_plain_mapping() {
    let (d, o) = first_read_store("first-read-shares");
    let o = Options {
        share_on_write: true,
        // Sharing is a held log's with no frames.
        sync: supdb::SyncPolicy::Explicit,
        held_frames: false,
        adaptive_shape: false,
        scan_block_cache: true,
        // The upkeep on a thread of its own, outside the writer's calls.
        publish_in_background: true,
        ..o
    };
    let mut db = Db::open(&d, o).unwrap();
    assert!(db.shares(), "the premise: the store shares on demand");
    // The segments the open left to their reads: those still checked and
    // those the upkeep's turns have returned since, read with no return
    // between, since a return a millisecond after the open is one of them.
    let lazy = loop {
        let returned = db.key_check_counts()[0];
        let checked = db.segments_checked_as_read();
        if db.key_check_counts()[0] == returned {
            break checked + returned;
        }
    };
    assert!(lazy > 0);
    // The return made by the upkeep's own turns, not inside the settle.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while db.key_check_counts()[0] < lazy && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        db.key_check_counts()[0],
        lazy,
        "the upkeep's turns returned every segment"
    );
    db.settle().unwrap();
    assert_eq!(db.key_check_counts()[0], lazy, "every segment returned");
    assert_eq!(db.segments_checked_as_read(), 0);
    for k in (0..3000u32).step_by(7) {
        let key = format!("key-{k:05}");
        assert_eq!(read_vec(&db, key.as_bytes()), vec![first_read_value(k)]);
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A read across a segment's return to the plain mapping answers as
/// written: a handle pins the store while its segments are on their checks
/// (`Reader::snapshot`), the writer's settle verifies the pieces and
/// publishes the returned segments, and the handle's reads and scans after
/// the publish go through the state it pinned -- the old segments, read
/// through their checks -- until it lets the pin go and reads the new.
#[test]
fn a_read_across_the_return_to_the_plain_mapping_answers_as_written() {
    let (d, o) = first_read_store("first-read-across");
    // The return the settle's, on the writer: on its own thread the upkeep
    // returns segments whenever it runs (`Options::publish_in_background`).
    let o = Options {
        publish_in_background: false,
        ..o
    };
    let mut db = Db::open(&d, o).unwrap();
    let lazy = db.segments_checked_as_read();
    assert!(lazy > 0, "premise: segments on their checks");
    let h = db.reader().unwrap();
    h.snapshot();
    db.settle().unwrap();
    assert_eq!(
        (db.segments_checked_as_read(), db.key_check_counts()[0]),
        (0, lazy),
        "premise: every segment returned under the pin"
    );
    // Written after the pin: what tells the pinned state's reads from the
    // published state's.
    db.put(b"key-99999", b"after");
    db.commit().unwrap();
    let whole = |h: &Reader| {
        let mut n = 0u32;
        h.scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| {
                if n < 3000 {
                    assert_eq!(k, format!("key-{n:05}").as_bytes());
                    assert_eq!(v, first_read_value(n).as_slice());
                } else {
                    assert_eq!((k, v), (&b"key-99999"[..], &b"after"[..]));
                }
                n += 1;
            }),
        )
        .unwrap();
        n
    };
    for k in (0..3000u32).step_by(7) {
        let key = format!("key-{k:05}");
        assert_eq!(read_vec(&h, key.as_bytes()), vec![first_read_value(k)]);
    }
    assert_eq!(whole(&h), 3000, "the pinned state's scan");
    assert!(
        read_vec(&h, b"key-99999").is_empty(),
        "premise: the pinned state"
    );
    h.release();
    assert_eq!(whole(&h), 3001, "the published state's scan");
    assert_eq!(read_vec(&h, b"key-99999"), vec![b"after".to_vec()]);
    drop(h);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// After its return to the plain mapping a segment's key section is read
/// as a store that verified at its open reads it: a byte of a value held
/// in a record, changed on the device after the pieces were verified, is
/// read as the change, by the store opened at first read and by one
/// opened checking at the open alike, and no check refuses it.
#[test]
fn damage_after_the_return_is_read_as_a_store_checked_at_its_open_reads_it() {
    let (d, o) = first_read_store("first-read-after");
    // The raw records read, as the damaged partition store reads them.
    let o = Options {
        zpages: supdb::ZPages::Off,
        ..o
    };
    let mut lazy = Db::open(&d, o.clone()).unwrap();
    lazy.settle().unwrap();
    assert_eq!(lazy.segments_checked_as_read(), 0);
    assert!(!lazy.key_checks_routed());
    let at_open = d.with_extension("at-open");
    let _ = std::fs::remove_dir_all(&at_open);
    let _ = std::process::Command::new("cp")
        .arg("-a")
        .arg(&d)
        .arg(&at_open)
        .status();
    let checked = Db::open(
        &at_open,
        Options {
            key_check: supdb::KeyCheck::AtOpen,
            ..o
        },
    )
    .unwrap();
    let damage = |dir: &std::path::Path| {
        // A segment's file, or the one file under `SUPDB_TEST_ONEFILE`.
        for n in common::store_names(dir) {
            if n.starts_with("wal") || n.starts_with("manifest") || n == "LOCK" {
                continue;
            }
            // A name the one file holds is no file of the directory's.
            let path = dir.join(&n);
            if !path.is_file() {
                continue;
            }
            let mut bytes = std::fs::read(&path).unwrap();
            if let Some(at) = bytes.windows(11).position(|w| w == b"value-01001") {
                bytes[at] = b'w';
                // In place, as the device changes under a mapping.
                use std::io::{Seek, Write};
                let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                f.seek(std::io::SeekFrom::Start(at as u64)).unwrap();
                f.write_all(&bytes[at..at + 1]).unwrap();
            }
        }
    };
    damage(&d);
    damage(&at_open);
    let a = read_vec(&lazy, b"key-01001");
    let b = read_vec(&checked, b"key-01001");
    assert_eq!(a, b, "read as a store checked at its open reads it");
    assert_eq!(
        a,
        vec![b"walue-01001".to_vec()],
        "the change is what both read"
    );
    drop(checked);
    lazy.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&at_open);
}

/// A store of a partition and a level-0 piece of several pieces of keys
/// over it, written under `AtFirstRead`, with a byte of a key in a piece of
/// the level-0 piece's key section changed on the device after its close,
/// and opened with its segment work run by the writer's calls alone, so
/// that nothing verifies a piece before a test's reads but the reads.
fn damaged_first_read_store(name: &str) -> (std::path::PathBuf, Db) {
    // A partition, and a level-0 piece of several pieces of keys over it:
    // a store's level-0 pieces are what its open leaves to their reads.
    let d = dir(name);
    let o = Options {
        key_check: supdb::KeyCheck::AtFirstRead,
        compact: false,
        zpages: supdb::ZPages::Off,
        ..common::options()
    };
    let mut db = Db::create(&d, o.clone()).unwrap();
    for k in 0..3000u32 {
        db.append(format!("key-{k:05}").as_bytes(), b"first");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    for k in 0..3000u32 {
        db.put(
            format!("key-{k:05}").as_bytes(),
            format!("again-{k:05}").as_bytes(),
        );
    }
    db.commit().unwrap();
    db.close().unwrap();
    // A key of the piece, in a piece of keys between its first and its
    // last, which the open reads.
    let mut damaged = 0;
    // The record of the level-0 piece's is the key beside its value, in a
    // segment's file or in the one file under `SUPDB_TEST_ONEFILE`.
    for n in common::store_names(&d) {
        if n.starts_with("wal") || n.starts_with("manifest") || n == "LOCK" {
            continue;
        }
        // A name the one file holds is no file of the directory's.
        let path = d.join(&n);
        if !path.is_file() {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        let Some(value) = bytes.windows(11).position(|w| w == b"again-01501") else {
            continue;
        };
        let near = &bytes[value.saturating_sub(64)..value];
        if let Some(at) = near
            .windows(9)
            .rposition(|w| w == b"key-01501")
            .map(|i| value.saturating_sub(64) + i)
        {
            use std::io::{Seek, Write};
            let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.seek(std::io::SeekFrom::Start(at as u64 + 4)).unwrap();
            f.write_all(b"1").unwrap();
            damaged += 1;
        }
    }
    assert_eq!(damaged, 1, "the piece's key found and changed");
    // The premise: the change is in a key piece, which the open refuses
    // when it checks.
    let refused = Db::open(
        &d,
        Options {
            key_check: supdb::KeyCheck::AtOpen,
            ..o.clone()
        },
    )
    .err()
    .expect("an open checking its key sections refuses the store");
    assert!(
        refused.to_string().contains("checksum"),
        "refused by the check: {refused}"
    );
    let db = Db::open(
        &d,
        Options {
            publish_in_background: false,
            ..o
        },
    )
    .unwrap();
    (d, db)
}

/// Damage a store checked at first read meets in a read, before its pieces
/// are all verified, keeps the damaged segment off the plain mapping: a
/// clean piece reads, the damaged piece's first read is refused by its
/// words, and from it every read of the store answers the damage until the
/// store is opened again; the settle's verify does not return the segment,
/// and the store, the handle and a handle claimed after keep the route.
#[test]
fn damage_met_before_the_return_keeps_the_segment_checked_and_its_reads_refused() {
    let (d, mut db) = damaged_first_read_store("first-read-before");
    let lazy = db.segments_checked_as_read();
    assert!(lazy > 0);
    let h = db.reader().unwrap();
    // A clean piece reads; the damaged piece's first read is refused by
    // its words; and from it every read of the store answers the damage,
    // a clean piece's too, until the store is opened again.
    assert_eq!(read_vec(&h, b"key-00011"), vec![b"again-00011".to_vec()]);
    let refused = |r: &Reader, k: &[u8]| {
        let e = r
            .read_all(k, vf(&mut |_| {}))
            .expect_err("a read of the store is refused");
        assert!(e.to_string().contains("key index checksum mismatch"), "{e}");
    };
    refused(&h, b"key-01501");
    refused(&h, b"key-00011");
    // The settle's `Ok` is every piece verified: it answers the damage.
    let e = db
        .settle()
        .expect_err("a settle over a failed piece answers it");
    assert!(e.to_string().contains("key index checksum mismatch"), "{e}");
    let [returned, _, _, _] = db.key_check_counts();
    assert_eq!(
        db.segments_checked_as_read(),
        lazy - returned,
        "what was not returned is still checked"
    );
    assert!(
        db.segments_checked_as_read() >= 1,
        "the damaged segment is not returned"
    );
    assert!(db.key_checks_routed(), "the store keeps its route");
    assert!(h.reads_end_through_checks(), "and the handle its");
    let h2 = db.reader().unwrap();
    assert!(h2.reads_end_through_checks(), "a handle claimed after it");
    refused(&h2, b"key-01501");
    refused(&h, b"key-01501");
    drop(h2);
    drop(h);
    let _ = db.close();
    let _ = std::fs::remove_dir_all(&d);
}

/// A store whose one segment is a level-0 piece, written under
/// `AtFirstRead` and dropped unclosed after its seal (a close flushes, and
/// a flush would promote it): the next flush of a store reopened over it
/// promotes the piece, the same file opened again under its new name. With
/// `damage`, a byte of a key in a piece of keys between its first and its
/// last changed on the device.
fn lone_piece_options() -> Options {
    Options {
        key_check: supdb::KeyCheck::AtFirstRead,
        zpages: supdb::ZPages::Off,
        ..common::options()
    }
}

fn lone_piece_store(name: &str, damage: bool) -> (std::path::PathBuf, Options) {
    let d = dir(name);
    let o = lone_piece_options();
    let mut db = Db::create(&d, o.clone()).unwrap();
    for k in 0..3000u32 {
        db.append(
            format!("key-{k:05}").as_bytes(),
            format!("value-{k:05}").as_bytes(),
        );
        if k % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels(), (0, 1), "premise: a seal leaves a piece");
    drop(db);
    if damage {
        let mut damaged = 0;
        for n in common::store_names(&d) {
            if n.starts_with("wal") || n.starts_with("manifest") || n == "LOCK" {
                continue;
            }
            let path = d.join(&n);
            if !path.is_file() {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            let Some(value) = bytes.windows(11).position(|w| w == b"value-01501") else {
                continue;
            };
            let near = &bytes[value.saturating_sub(64)..value];
            if let Some(at) = near
                .windows(9)
                .rposition(|w| w == b"key-01501")
                .map(|i| value.saturating_sub(64) + i)
            {
                use std::io::{Seek, Write};
                let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                f.seek(std::io::SeekFrom::Start(at as u64 + 4)).unwrap();
                f.write_all(b"1").unwrap();
                damaged += 1;
            }
        }
        assert_eq!(damaged, 1, "the piece's key found and changed");
    }
    (d, o)
}

/// A failed piece is the store's to answer, whatever becomes of the
/// segment's reader: a level-0 piece whose damaged piece a read met is
/// promoted by a flush -- the same file opened again under its new name --
/// and every read of the store answers the damage after it as before, a
/// sound key's and a handle's claimed after it included, until the store is
/// opened again.
#[test]
fn damage_met_before_a_promotion_is_answered_after_it() {
    let (d, o) = lone_piece_store("first-read-promoted-damage", true);
    let mut db = Db::open(
        &d,
        Options {
            publish_in_background: false,
            ..o
        },
    )
    .unwrap();
    let refused = |r: &Reader, k: &[u8], what: &str| {
        let e = r.read_all(k, vf(&mut |_| {})).expect_err(what);
        assert!(
            e.to_string().contains("key index checksum mismatch"),
            "{what}: {e}"
        );
    };
    refused(&db, b"key-01501", "the damaged key");
    // A failed piece is refused at its next touch by a bit, not hashed
    // again (`Db::pieces_hashed`).
    let hashed = db.pieces_hashed();
    refused(&db, b"key-01501", "the damaged key again");
    assert_eq!(db.pieces_hashed(), hashed, "the failed piece hashed again");
    refused(&db, b"key-00011", "a sound key after it");
    assert_eq!(db.levels(), (0, 1), "premise: a piece");
    let _ = db.flush();
    assert_eq!(db.levels(), (1, 0), "premise: the flush promoted the piece");
    assert!(
        common::seg_names(&d).iter().all(|n| n.starts_with("par-")),
        "premise: promoted by a link, not merged: {:?}",
        common::seg_names(&d)
    );
    refused(&db, b"key-00011", "a sound key after the promotion");
    let h = db.reader().unwrap();
    refused(&h, b"key-00011", "a handle claimed after the promotion");
    drop(h);
    let _ = db.close();
    let _ = std::fs::remove_dir_all(&d);
}

/// A promotion opens the same file again under its new name with the checks
/// its old name's reader made, so a piece verified under the old name is not
/// hashed again under the new one: a store whose piece is read, promoted and
/// settled hashes each piece once (`Db::pieces_hashed`), as many as a store
/// opened over the promoted file and settled hashes.
#[test]
fn a_promotion_keeps_the_pieces_its_segment_verified() {
    let (d, o) = lone_piece_store("first-read-promoted-verified", false);
    let writer = Options {
        publish_in_background: false,
        ..o
    };
    let mut db = Db::open(&d, writer.clone()).unwrap();
    // Keys of the first records alone: the pieces of the last are left
    // whatever pieces of the hash region the reads touch, which turn on
    // the store's hash seed.
    for k in (0..300u32).step_by(30) {
        assert_eq!(
            read_vec(&db, format!("key-{k:05}").as_bytes()),
            vec![format!("value-{k:05}").into_bytes()]
        );
    }
    let read = db.pieces_hashed();
    assert!(read > 0, "premise: the reads hashed pieces");
    assert_eq!(db.levels(), (0, 1), "premise: a piece");
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "premise: the flush promoted the piece");
    // Nothing hashed between the reads and the promotion: the segment
    // work verified nothing ahead of it, so the promotion met the pieces
    // the reads left.
    assert_eq!(
        (db.pieces_hashed(), db.key_check_counts()[1]),
        (read, 0),
        "premise: the promotion met pieces left to verify"
    );
    db.settle().unwrap();
    let across = db.pieces_hashed();
    db.close().unwrap();
    let mut db = Db::open(&d, writer).unwrap();
    db.settle().unwrap();
    assert_eq!(
        across,
        db.pieces_hashed(),
        "pieces hashed across the promotion against every piece once"
    );
    assert!(read < across, "premise: the reads left pieces to verify");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A return to the plain mapping whose rank before its publish fails is
/// kept, never tried again: the segment stays on its checks for the open's
/// life, and its reads answer through them.
#[test]
fn a_return_whose_rank_fails_is_not_tried_again() {
    let (d, o) = lone_piece_store("first-read-return-rank", false);
    let mut db = Db::open(
        &d,
        Options {
            publish_in_background: false,
            ..o
        },
    )
    .unwrap();
    assert_eq!(db.segments_checked_as_read(), 1, "premise: on its checks");
    db.fail_next_return_rank();
    db.settle().unwrap();
    assert!(
        db.key_check_counts()[1] > 0,
        "premise: the settle verified pieces"
    );
    assert_eq!(
        (db.segments_checked_as_read(), db.key_check_counts()[0]),
        (1, 0),
        "the return refused"
    );
    // The seam fails one rank: a return tried again would land.
    db.settle().unwrap();
    assert_eq!(
        (db.segments_checked_as_read(), db.key_check_counts()[0]),
        (1, 0),
        "the return not tried again"
    );
    assert!(db.key_checks_routed(), "the reads through the checks");
    for k in (0..3000u32).step_by(97) {
        assert_eq!(
            read_vec(&db, format!("key-{k:05}").as_bytes()),
            vec![format!("value-{k:05}").into_bytes()]
        );
    }
    drop(db);
    // A new open returns it as any other.
    let mut db = Db::open(
        &d,
        Options {
            publish_in_background: false,
            ..lone_piece_options()
        },
    )
    .unwrap();
    db.settle().unwrap();
    assert_eq!(
        db.segments_checked_as_read(),
        0,
        "returned at the next open"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Checked at first read, a partition's form file stands across the
/// segment's return to the plain mapping: the returned segment, opened
/// again with an empty cell, has its file attached before the settle that
/// returned it ends, and its reads go to the form.
#[test]
fn a_partitions_form_file_stands_across_its_return() {
    let (d, o) = lone_piece_store("first-read-return-form", false);
    let o = form_build_options(o, supdb::KeyCheck::AtFirstRead);
    let mut db = Db::open(&d, o.clone()).unwrap();
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    assert_eq!(db.zpage_form_files().len(), 1, "premise: a form file");
    drop(db);
    let mut db = Db::open(&d, o).unwrap();
    let before = db.zpage_form_files();
    assert_eq!(
        (before.len(), db.segments_checked_as_read()),
        (1, 1),
        "premise: the file attached to a segment on its checks"
    );
    db.settle().unwrap();
    assert_eq!(
        (db.segments_checked_as_read(), db.key_check_counts()[0]),
        (0, 1),
        "premise: the segment returned"
    );
    let after = db.zpage_form_files();
    assert_eq!(after.len(), 1, "the file attached across the return");
    assert_ne!(after[0].1, before[0].1, "attached to the returned segment");
    let reads = db.zpage_counts().reads;
    for k in (0..3000u32).step_by(97) {
        assert_eq!(
            read_vec(&db, format!("key-{k:05}").as_bytes()),
            vec![format!("value-{k:05}").into_bytes()]
        );
    }
    assert!(db.zpage_counts().reads > reads, "the reads go to the form");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The options of a lone piece's store reopened to build its partition's
/// form file at the settle, under `key_check`.
fn form_build_options(o: Options, key_check: supdb::KeyCheck) -> Options {
    Options {
        key_check,
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        scan_block_cache: false,
        publish_in_background: false,
        ..o
    }
}

/// Checked never (`KeyCheck::Never`), a form file's build verifies the key
/// section it copies, each piece once: a partition whose key a byte
/// changed is refused its build, the damage the store's to answer, and a
/// build again hashes no piece; a sound one is built, every piece hashed
/// once.
#[test]
fn a_form_build_unchecked_by_the_open_verifies_what_it_copies() {
    for damage in [false, true] {
        let name = format!("never-build-{damage}");
        let (d, o) = lone_piece_store(&name, damage);
        let mut db = Db::open(&d, form_build_options(o, supdb::KeyCheck::Never)).unwrap();
        assert_eq!(db.pieces_hashed(), 0, "premise: the open verified nothing");
        db.flush().unwrap();
        assert_eq!(db.levels(), (1, 0), "premise: a partition");
        let made = db.zpages_settle();
        let z = db.zpage_counts();
        let hashed = db.pieces_hashed();
        assert!(
            hashed > 0,
            "{damage}: the build hashed pieces: {made:?} {:?}",
            (z.builds, z.build_failed, z.build_starts, z.build_retries)
        );
        if damage {
            let e = made.expect_err("the damage answered");
            assert!(e.to_string().contains("key index checksum mismatch"), "{e}");
            assert_eq!(
                (z.builds, z.build_failed),
                (0, 1),
                "{damage}: the build refused"
            );
            let e = db.settle().expect_err("the damage answered again");
            assert!(e.to_string().contains("key index checksum mismatch"), "{e}");
        } else {
            made.unwrap();
            assert_eq!(
                (z.builds, z.build_failed),
                (1, 0),
                "{damage}: the build made"
            );
        }
        // A build again -- the form file retired as a check would retire
        // it, or the failed build's retry -- hashes no piece.
        let _ = db.zpages_settle();
        assert_eq!(db.pieces_hashed(), hashed, "{damage}: a build again hashed");
        drop(db);
        if !damage {
            // Every piece, against the pieces the partition's file holds.
            let par: Vec<String> = common::store_names(&d)
                .into_iter()
                .filter(|n| n.starts_with("par-") && n.ends_with(".sup"))
                .collect();
            assert_eq!(
                par.len(),
                1,
                "premise: one partition: {:?}",
                common::store_names(&d)
            );
            let bytes = common::store_file(d.join(&par[0]));
            let b = supdb::Blob::open(supdb::bytes::VecBytes(bytes.clone())).unwrap();
            let off = b.index_offset() as usize;
            let sec = &bytes[off..off + b.index_bytes()];
            let hdr = supdb::flatindex::Header::parse(sec).expect("the section's header");
            let pieces =
                supdb::flatindex::PieceChecks::new(hdr.crc_off, hdr.piece_shift, off as u64)
                    .pieces();
            assert_eq!(hashed as usize, pieces, "every piece hashed once");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Checked never, a conversion of a partition's form file asked where the
/// segment work is inline, and taken by the settle of the form, verifies
/// through the checks the partition's first build filled: it hashes no
/// piece again (`Seg::build_verify`, `Db::zpages_convert_ask`).
#[test]
fn a_conversion_under_never_hashes_no_piece_its_first_build_did() {
    let (d, o) = lone_piece_store("never-convert", false);
    let o = Options {
        zpages_stride: supdb::ZStride::Forced,
        ..form_build_options(o, supdb::KeyCheck::Never)
    };
    let mut db = Db::open(&d, o).unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "premise: a partition");
    db.zpages_settle().unwrap();
    let built = db.pieces_hashed();
    assert!(built > 0, "premise: the first build hashed the pieces");
    let c0 = db.zpage_counts();
    db.zpages_convert_ask(0);
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (
            c.stride_converts + c.stride_converts_back
                - c0.stride_converts
                - c0.stride_converts_back,
            c.recode_failed
        ),
        (1, 0),
        "premise: the conversion made: {c:?}"
    );
    assert_eq!(
        db.pieces_hashed(),
        built,
        "the conversion hashed pieces again"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Checked at its open, a promoted segment's form build verifies nothing:
/// the promotion opens the same file again under its new name with no
/// check, and the build takes the old segment's word that it was verified.
#[test]
fn a_form_build_of_a_promotion_of_a_verified_segment_hashes_none() {
    let (d, o) = lone_piece_store("at-open-promoted-build", false);
    let mut db = Db::open(&d, form_build_options(o, supdb::KeyCheck::AtOpen)).unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "premise: the piece promoted");
    db.zpages_settle().unwrap();
    assert_eq!(db.zpage_counts().builds, 1, "premise: a build");
    assert_eq!(
        db.pieces_hashed(),
        0,
        "the build hashed what the open verified"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Checked at first read, a form file's build after the segment work
/// verified every piece hashes none again.
#[test]
fn a_form_build_after_the_pieces_are_verified_hashes_none() {
    let (d, o) = lone_piece_store("first-read-build", false);
    let mut db = Db::open(&d, form_build_options(o, supdb::KeyCheck::AtFirstRead)).unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "premise: a partition");
    db.settle().unwrap();
    let hashed = db.pieces_hashed();
    assert!(hashed > 0, "premise: the settle verified the pieces");
    db.zpages_settle().unwrap();
    assert_eq!(db.zpage_counts().builds, 1, "premise: a build");
    assert_eq!(db.pieces_hashed(), hashed, "the build hashed none again");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Damage one store met is answered by that store alone: a store opened
/// beside it in the same process, checked at first read, reads as written.
#[test]
fn one_stores_damage_is_not_another_stores() {
    let (d, db) = damaged_first_read_store("first-read-damage-own");
    let e = db
        .read_all(b"key-01501", vf(&mut |_| {}))
        .expect_err("the damage answered");
    assert!(e.to_string().contains("key index checksum mismatch"), "{e}");
    let (d2, o2) = first_read_store("first-read-damage-other");
    let other = Db::open(&d2, o2).unwrap();
    assert_eq!(read_vec(&other, b"key-00010"), vec![first_read_value(10)]);
    other.close().unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&d2);
}

/// Damage the segment work's verify meets first, with no read before it,
/// keeps the damaged segment off the plain mapping as a read's meeting it
/// does: the settle returns what verified and not the damaged segment, and
/// answers the damage, and the store's reads end through the checks and are
/// refused.
#[test]
fn damage_the_verify_meets_first_keeps_the_segment_checked() {
    let (d, mut db) = damaged_first_read_store("first-read-verify");
    let lazy = db.segments_checked_as_read();
    let e = db
        .settle()
        .expect_err("a settle whose verify met damage answers it");
    assert!(e.to_string().contains("key index checksum mismatch"), "{e}");
    let [returned, verified, _, _] = db.key_check_counts();
    assert!(verified > 0, "the verify ran");
    assert_eq!(db.segments_checked_as_read(), lazy - returned);
    assert!(
        db.segments_checked_as_read() >= 1,
        "the damaged segment is not returned"
    );
    assert!(db.key_checks_routed());
    let h = db.reader().unwrap();
    let e = h
        .read_all(b"key-01501", vf(&mut |_| {}))
        .expect_err("the damaged piece's read is refused");
    assert!(e.to_string().contains("key index checksum mismatch"), "{e}");
    drop(h);
    let _ = db.close();
    let _ = std::fs::remove_dir_all(&d);
}

/// A conditional write applies only where the key's newest value is the
/// one expected (`Db::put_if`, `Db::delete_if`, and a transaction's): the
/// writer's check reads its staged writes, a transaction's its own staged
/// operations, a key with no value is expected as none and a deleted key
/// reads as one, and wherever the key's values lie -- unsealed, in a piece,
/// in a partition. A refused write leaves the store and the staged batch as
/// they were: the writer reads what it read before, the batch commits
/// what was staged, and the store a crash and a reopen leave holds every
/// applied write and no refused one.
#[test]
fn a_conditional_write_applies_only_where_the_key_is_as_it_was_read() {
    let d = dir("put-if");
    let o = common::options();
    let mut db = Db::create(&d, o.clone()).unwrap();
    for (state, step) in ["unsealed", "in a piece", "in a partition"].iter().zip(0..) {
        let k = |s: &str| format!("{step}-{s}").into_bytes();
        db.put(&k("a"), b"1");
        db.commit().unwrap();
        match step {
            1 => {
                db.seal().unwrap();
                db.settle().unwrap();
            }
            2 => db.flush().unwrap(),
            _ => {}
        }
        assert!(
            db.put_if(&k("a"), Some(b"1"), b"2").unwrap(),
            "{state}: as read"
        );
        assert_eq!(
            read_vec(&db, &k("a")),
            vec![b"2".to_vec()],
            "{state}: the staged put read"
        );
        let staged = db.unsealed_keys();
        assert!(
            !db.put_if(&k("a"), Some(b"1"), b"3").unwrap(),
            "{state}: read before the put"
        );
        assert!(
            !db.delete_if(&k("a"), Some(b"1")).unwrap(),
            "{state}: a stale delete"
        );
        assert!(
            !db.put_if(&k("a"), None, b"3").unwrap(),
            "{state}: a key with a value"
        );
        assert!(
            !db.put_if(&k("new"), Some(b"x"), b"3").unwrap(),
            "{state}: a key with none"
        );
        assert_eq!(
            db.unsealed_keys(),
            staged,
            "{state}: nothing staged by a refusal"
        );
        assert_eq!(
            read_vec(&db, &k("a")),
            vec![b"2".to_vec()],
            "{state}: refused, unchanged"
        );
        assert!(
            db.put_if(&k("new"), None, b"1").unwrap(),
            "{state}: a key with no value"
        );
        assert!(
            db.delete_if(&k("a"), Some(b"2")).unwrap(),
            "{state}: a delete as read"
        );
        assert!(
            db.put_if(&k("a"), None, b"4").unwrap(),
            "{state}: a deleted key reads none"
        );
        db.commit().unwrap();
        // A transaction's: its own staged operations are what it reads.
        let mut tx = db.begin();
        assert!(
            tx.put_if(&k("tx"), None, b"1").unwrap(),
            "{state}: a transaction's first"
        );
        let n = tx.len();
        assert!(
            !tx.put_if(&k("tx"), None, b"x").unwrap(),
            "{state}: its own put read"
        );
        assert!(
            !tx.delete_if(&k("a"), Some(b"2")).unwrap(),
            "{state}: the store's value read"
        );
        assert_eq!(tx.len(), n, "{state}: nothing staged by a refusal");
        assert!(
            tx.put_if(&k("tx"), Some(b"1"), b"2").unwrap(),
            "{state}: over its own"
        );
        assert!(
            tx.delete_if(&k("new"), Some(b"1")).unwrap(),
            "{state}: the store's, deleted"
        );
        tx.commit().unwrap();
        assert_eq!(read_vec(&db, &k("tx")), vec![b"2".to_vec()]);
        assert_eq!(read_vec(&db, &k("new")), Vec::<Vec<u8>>::new());
        assert_eq!(read_vec(&db, &k("a")), vec![b"4".to_vec()]);
    }
    db.crash();
    let db = Db::open(&d, o).unwrap();
    for step in 0..3 {
        let k = |s: &str| format!("{step}-{s}").into_bytes();
        assert_eq!(
            read_vec(&db, &k("a")),
            vec![b"4".to_vec()],
            "step {step} reopened"
        );
        assert_eq!(
            read_vec(&db, &k("tx")),
            vec![b"2".to_vec()],
            "step {step} reopened"
        );
        assert_eq!(
            read_vec(&db, &k("new")),
            Vec::<Vec<u8>>::new(),
            "step {step} reopened"
        );
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The bulk walk over partitions with unsealed keys laid over it, held to
/// the merge it stands in for, in every state the store passes through.
///
/// The walk used to run only when no unsealed key was at or after the
/// scan's start. YCSB's inserts land past the end of the loaded range, so
/// one insert sent every later scan through the merge for keys it never
/// reached. Now the walk runs whenever there is no level-0 piece, and this
/// holds it to a model through every source an unsealed key can come from:
/// the live memtable alone (the YCSB shape, inserts past the end), then the
/// frozen memtable under a seal held short of its landing
/// (`hold_seal_landing`, since the segment work lands one on its own) with
/// the live table written over it: a key in all three sources, tombstones in each memtable cutting the
/// older ones, a delete followed by an append in one table and across the
/// two, keys below the first partition key, between existing keys, and past
/// the last. The same model then checks the merge after `settle` publishes
/// the level-0 pieces, and the walk alone after a flush.
#[test]
fn the_bulk_walk_lays_unsealed_keys_over_the_partitions_exactly_as_the_merge_does() {
    overlay_model("overlay", false, 0);
}

/// The same model against the block cache: a scan walks cached copies of
/// the blocks it crosses, and every write between the checks must drop
/// the copy of the block it lands in.
#[test]
fn the_block_cache_answers_the_same_model() {
    overlay_model("overlay-cache", true, 0);
}

/// The same model with the writer's upkeep on a thread: every check reads
/// through the writer, which takes the upkeep back from wherever the
/// thread has brought it.
#[test]
fn the_block_cache_answers_the_same_model_with_the_upkeep_on_a_thread() {
    overlay_model_with("overlay-upkeep", true, 0, supdb::Upkeep::Background(3));
}

/// Under a budget of a couple of blocks, every build sheds another, and
/// a scan finds blocks dropped since its last visit; the answers must not
/// change, and the bytes the cache counts must be the bytes it holds.
#[test]
fn the_block_cache_answers_the_same_model_under_a_budget() {
    overlay_model("overlay-budget", true, 2048);
}

/// The same budget with the forms counted by what their buffers cost and
/// kept where they grow (`Options::forms_to_fit`): the answers do not
/// change, and the bytes the cache counts are the bytes its buffers
/// allocate, which `held` walks by capacity.
#[test]
fn the_block_cache_answers_the_same_model_under_a_budget_kept_to_fit() {
    overlay_model_opts(
        "overlay-budget-fit",
        true,
        2048,
        supdb::Upkeep::Inline,
        true,
    );
}

/// The budget kept to fit with the upkeep on a thread, which files a
/// burst's patches and sheds for them on a thread of its own.
#[test]
fn the_block_cache_answers_the_same_model_under_a_budget_kept_to_fit_on_a_thread() {
    overlay_model_opts(
        "overlay-budget-fit-upkeep",
        true,
        2048,
        supdb::Upkeep::Background(3),
        true,
    );
}

/// The overlay model under the cache's own budget, small enough to bind
/// part way, inline and on the upkeep thread: every answer as without it,
/// and the cache held to the budget at every step once bound.
#[test]
fn the_block_cache_answers_the_same_model_under_its_own_budget() {
    for (name, upkeep) in [
        ("overlay-auto", supdb::Upkeep::Inline),
        ("overlay-auto-upkeep", supdb::Upkeep::Background(3)),
    ] {
        let (_, bound) = overlay_model_z(name, true, 0, upkeep, false, false, Some(2048));
        assert!(bound > 0, "{name}: the budget bound");
    }
}

/// A table called complete under the cache's own budget and then grown past
/// it by a burst's patches: the binding's shed leaves a block that has
/// unsealed keys without a form, and the writer and a handle read every
/// key through it. What keeps a handle right is the mark the shed publishes
/// in the block's slot, and the writer builds any empty block an overlay
/// lands in; the binding also drops the table's claim to be complete, as a
/// budget given never makes it, but no read here depends on the drop --
/// the burst's writes into blocks with no form drop the claim too. The
/// budget is set from a run with none, just above what the complete table
/// holds, so that the fill completes under it and the patches cross it.
#[test]
fn a_cache_bound_after_its_tables_were_complete_reads_no_shed_block_as_clean() {
    let run = |name: &str, auto: usize| {
        let d = dir(name);
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 1 << 20,
                partition_bytes: Some(2 << 10),
                l0_trigger: 64,
                scan_block_cache: true,
                scan_cache_ahead: false,
                commit_forms: true,
                forms_settle_backlog_pct: 0,
                scan_cache_auto_bytes: auto,
                upkeep: supdb::Upkeep::Inline,
                ..common::options()
            },
        )
        .unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in 0..3000u32 {
            m.append(&mut db, &key(k), "v0-0123456789");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        // One key in each of twenty blocks, a scan, and a commit near it
        // that fills a form for every overlaid block.
        for b in 0..20u32 {
            m.append(&mut db, &key(b * 64 + 1), "v1");
        }
        db.commit().unwrap();
        m.check(&db, &format!("{name}: overlaid"));
        m.append(&mut db, &key(5), "v1b");
        db.commit().unwrap();
        let filled = (db.block_cache_bytes(), db.forms_tables_complete());
        // The burst: the same blocks patched, each form grown.
        for round in 0..6u32 {
            for b in 0..20u32 {
                m.append(
                    &mut db,
                    &key(b * 64 + 2 + round),
                    "v2-patched-into-the-form",
                );
            }
            db.commit().unwrap();
        }
        m.check(&db, &format!("{name}: after the burst"));
        let h = db.reader().unwrap();
        m.check(&h, &format!("{name}: a handle after the burst"));
        (filled, db.cache_bindings())
    };
    let ((bytes, complete), _) = run("bound-after-complete-dry", 1 << 40);
    assert!(
        complete && bytes > 0,
        "the dry run fills and calls its table complete: {bytes} B, {complete}"
    );
    let ((under, complete), bound) = run("bound-after-complete", bytes + 256);
    assert!(complete, "the fill completed under the budget ({under} B)");
    assert!(
        bound > 0,
        "the burst's patches crossed the budget and it bound"
    );
}

/// The store's own budget, crossed, grows into the room the partitions
/// leave of the page cache's budget instead of binding
/// (`Options::scan_cache_auto_room`): with a page-cache budget past the
/// partitions it grows and nothing binds, with one the partitions fill it
/// binds as it did, and with the option off it binds whatever the room.
/// The budget is a kilobyte, which the first forms pass, and the page
/// cache's budget is the test's seam; the scans answer the model in all
/// three, the bound one shedding as it goes.
#[test]
fn the_caches_own_budget_grows_into_the_room_the_partitions_leave() {
    let run = |name: &str, page_cache: u64, room: bool| {
        let d = dir(name);
        let inject = std::sync::Arc::new(supdb::ZInject::new());
        inject.set_budget(page_cache);
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 1 << 20,
                partition_bytes: Some(2 << 10),
                l0_trigger: 64,
                scan_block_cache: true,
                scan_cache_ahead: false,
                commit_forms: true,
                forms_settle_backlog_pct: 0,
                scan_cache_auto_bytes: 1 << 10,
                scan_cache_auto_room: room,
                zpages_inject: Some(inject),
                upkeep: supdb::Upkeep::Inline,
                ..common::options()
            },
        )
        .unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in 0..3000u32 {
            m.append(&mut db, &key(k), "v0-0123456789");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        for round in 0..4u32 {
            for b in 0..40u32 {
                m.append(&mut db, &key(b * 64 + 1 + round), &format!("v{round}"));
            }
            db.commit().unwrap();
            m.check(&db, &format!("{name}: round {round}"));
        }
        let h = db.reader().unwrap();
        m.check(&h, &format!("{name}: a handle"));
        (
            db.cache_growths(),
            db.cache_bindings(),
            db.block_cache_bytes(),
        )
    };
    let (grew, bound, bytes) = run("auto-room-grows", 1 << 30, true);
    assert!(
        grew > 0 && bound == 0 && bytes > 1 << 10,
        "with room the budget grew past its kilobyte and nothing bound: \
         {grew} growths, {bound} bindings, {bytes} B held"
    );
    let (grew, bound, _) = run("auto-room-none", 1, true);
    assert!(
        grew == 0 && bound > 0,
        "with no room past the partitions the budget bound: {grew} growths, {bound} bindings"
    );
    let (grew, bound, _) = run("auto-room-off", 1 << 30, false);
    assert!(
        grew == 0 && bound > 0,
        "with the option off the budget bound whatever the room: {grew} growths, {bound} bindings"
    );
}

/// Where the store's own budget would bind for want of room beside the raw
/// form, a store no point read is near holds its cache in the raw records'
/// place (`Options::scan_cache_copies_fit`): the budget becomes what the
/// bound leaves once the key sections are given up, where a copy of every
/// block fits in it, and nothing binds. The page cache's budget is the
/// test's seam and falls by what the cache takes, as the platform's does:
/// the first crossing grows into the little room beside the raw form, and
/// at the second there is none. There the option grants the place; without
/// it the budget binds, and it binds with it where a point read has come
/// near, through the writer or through a handle, and where a copy of every
/// block does not fit the place. A point read after the grant takes it
/// back: the budget returns to what it was, binds there, and the cache
/// sheds to it. And a place that the process's other memory has taken
/// since the grant is given up the same way, with no read at all. The
/// scans answer the model in every case.
#[test]
fn a_scanned_stores_cache_takes_the_raw_records_place() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        /// No point read.
        Far,
        WriterBefore,
        HandleBefore,
        WriterAfter,
        /// No point read, and the process's other memory grown past the
        /// place.
        Squeezed,
        /// No point read, and a place short of a copy of every block.
        TooBig,
        /// No point read, and the place gone the moment it was granted,
        /// while the cache is still about the budget before it.
        SqueezedEarly,
        /// No point read, and every partition served by a form file, so
        /// that there is no record to hold a copy in the place of.
        Served,
    }
    // What the bound leaves beside the raw form, to begin with.
    const SLACK: u64 = 64 << 10;
    let run = |name: &str, fit: bool, case: Case| {
        let d = dir(name);
        let inject = std::sync::Arc::new(supdb::ZInject::new());
        inject.set_budget(1 << 30);
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 4 << 20,
                partition_bytes: Some(64 << 10),
                l0_trigger: 64,
                scan_block_cache: true,
                scan_cache_ahead: false,
                commit_forms: true,
                forms_settle_backlog_pct: 0,
                scan_cache_auto_bytes: 1 << 10,
                scan_cache_auto_room: true,
                scan_cache_copies_fit: fit,
                zpages: if case == Case::Served {
                    supdb::ZPages::Always
                } else {
                    supdb::ZPages::Off
                },
                zpages_min_bytes: 0,
                zpages_inject: Some(inject.clone()),
                upkeep: supdb::Upkeep::Inline,
                ..common::options()
            },
        )
        .unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        // Values of a hundred bytes, whose records are most of a key
        // section; of one, where a copy's entries outweigh the hash slots
        // it would stand in for and no place holds a copy of every block.
        let pad = if case == Case::TooBig { 0 } else { 96 };
        let val = |round: u32| format!("{}{}", round % 10, "x".repeat(pad));
        for k in 0..3000u32 {
            m.append(&mut db, &key(k), &val(0));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        m.check_scans(&db, &format!("{name}: loaded"));
        assert!(
            db.points_far() || !fit,
            "{name}: a store only scanned is far from point reads"
        );
        // The raw form's bytes, from the room under a budget past them,
        // and its key sections', from the place under the same.
        if case == Case::Served {
            // The forced form's files attach at the segment work's turn.
            let t = std::time::Instant::now();
            while db.cache_place(1 << 30).1 > 0 {
                assert!(
                    t.elapsed().as_secs() < 30,
                    "{name}: the form files attached"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
                db.settle().unwrap();
            }
        }
        let (place, copies, room, _) = db.cache_place(1 << 30);
        let raw = (1u64 << 30) - room as u64;
        let sections = raw - ((1u64 << 30) + db.block_cache_bytes() as u64 - place);
        assert!(
            (copies > 0 && sections > 0) || case == Case::Served,
            "{name}: raw {raw} copies {copies}"
        );
        let slack = if case == Case::Served {
            // Room beside the form files, and under the eighth of the
            // budget a growth into it asks: the budget binds at its first
            // crossing unless something else grants it.
            100
        } else if case == Case::TooBig {
            assert!(
                copies > sections + (8 << 10),
                "{name}: copies of {copies} B outweigh key sections of {sections}"
            );
            (copies - sections) / 2
        } else {
            assert!(
                copies < sections + SLACK,
                "{name}: copies of {copies} B fit the key sections' {sections} and the slack"
            );
            SLACK
        };
        let point = |db: &mut Db| {
            if case == Case::HandleBefore {
                let h = db.reader().unwrap();
                assert_eq!(h.count(b"key-02999").unwrap(), 1);
            } else {
                assert_eq!(db.count(b"key-02999").unwrap(), 1);
            }
            assert!(!db.points_far(), "{name}: a point read is near at once");
        };
        if matches!(case, Case::WriterBefore | Case::HandleBefore) {
            point(&mut db);
        }
        // Twenty blocks, a key of each a round, until every one is dense
        // and a copy: the page cache's budget before each commit is the
        // bound less what the cache holds.
        let budget = |db: &Db| {
            if case == Case::Served {
                raw + slack
            } else {
                (raw + slack).saturating_sub(db.block_cache_bytes() as u64)
            }
        };
        // A block a round where the squeeze is to come at the grant, so
        // that the cache is then little past the budget it crossed.
        let (rounds, blocks) = if case == Case::SqueezedEarly {
            (480u32, 1u32)
        } else {
            (24, 20)
        };
        for round in 1..=rounds {
            for b in 0..blocks {
                m.append(&mut db, &key(b * 64 + 1 + round % 24), &val(round));
            }
            inject.set_budget(budget(&db));
            db.commit().unwrap();
            if blocks > 1 || round % 16 == 0 {
                m.check_scans(&db, &format!("{name}: round {round}"));
            }
            if case == Case::SqueezedEarly && db.cache_copies_grants().0 > 0 {
                break;
            }
        }
        let before = db.block_cache_bytes();
        match case {
            Case::WriterAfter => {
                point(&mut db);
                m.append(&mut db, &key(2), &val(99));
                inject.set_budget(budget(&db));
                db.commit().unwrap();
                m.check_scans(&db, &format!("{name}: after the point read"));
            }
            Case::Squeezed | Case::SqueezedEarly => {
                // The page cache's budget read again finds the place gone
                // to the process's other memory: the cache holds to what
                // is left. The look reads the budget once a period.
                std::thread::sleep(std::time::Duration::from_millis(300));
                for round in 0..2u32 {
                    m.append(&mut db, &key(2 + round), &val(98));
                    inject.set_budget(1);
                    db.commit().unwrap();
                    m.check_scans(&db, &format!("{name}: squeezed, round {round}"));
                }
            }
            _ => {}
        }
        if case == Case::SqueezedEarly {
            // The place under the squeezed budget is below the budget
            // from before the grant, which is what the cache is left.
            let (place, _, _, budget) = db.cache_place(1);
            assert!(
                budget as u64 > place,
                "{name}: a budget of {budget} B stands over a place of {place}"
            );
        }
        let (grants, revokes) = db.cache_copies_grants();
        let out = (
            db.cache_growths(),
            grants,
            revokes,
            db.cache_bindings(),
            before,
            db.block_cache_bytes(),
        );
        let h = db.reader().unwrap();
        m.check_scans(&h, &format!("{name}: a handle"));
        out
    };
    let (grew, grants, revokes, bound, held, _) = run("copies-fit", true, Case::Far);
    assert!(
        grew > 0 && grants > 0 && revokes == 0 && bound == 0 && held as u64 > SLACK,
        "far from point reads the cache took the records' place and nothing bound: \
         {grew} growths, {grants} grants, {revokes} taken back, {bound} bindings, {held} B held"
    );
    let (grew, grants, _, bound, off, _) = run("copies-fit-off", false, Case::Far);
    assert!(
        grew > 0 && grants == 0 && bound > 0 && off < held,
        "without the option the budget bound beside the raw form: \
         {grew} growths, {grants} grants, {bound} bindings, {off} B held against {held}"
    );
    for (name, case) in [
        ("copies-fit-writer-read", Case::WriterBefore),
        ("copies-fit-handle-read", Case::HandleBefore),
    ] {
        let (_, grants, _, bound, _, _) = run(name, true, case);
        assert!(
            grants == 0 && bound > 0,
            "{case:?}: a point read near, the records are wanted and the budget bound: \
             {grants} grants, {bound} bindings"
        );
    }
    let (_, grants, _, bound, _, _) = run("copies-fit-too-big", true, Case::TooBig);
    assert!(
        grants == 0 && bound > 0,
        "a place short of a copy of every block is not granted: {grants} grants, {bound} bindings"
    );
    let (_, grants, revokes, bound, before, after) =
        run("copies-fit-taken-back", true, Case::WriterAfter);
    assert!(
        grants > 0 && revokes == 1 && bound == 1 && after < before && after as u64 > SLACK / 2,
        "a point read after the grant took it back, and the cache shed to the budget before it: \
         {grants} grants, {revokes} taken back, {bound} bindings, {before} B then {after}"
    );
    let (_, grants, _, bound, _, _) = run("copies-fit-served", true, Case::Served);
    assert!(
        grants == 0 && bound > 0,
        "no partition's records to stand in for, nothing is granted: {grants} grants, {bound} bindings"
    );
    let (_, grants, revokes, bound, before, after) =
        run("copies-fit-squeezed-early", true, Case::SqueezedEarly);
    assert!(
        grants > 0 && revokes == 0 && bound <= 1 && after <= before,
        "a place under the budget before the grant leaves the cache that budget: \
         {grants} grants, {revokes} taken back, {bound} bindings, {before} B then {after}"
    );
    let (_, grants, revokes, bound, before, after) =
        run("copies-fit-squeezed", true, Case::Squeezed);
    assert!(
        grants > 0 && revokes == 0 && bound == 1 && after < before,
        "the place gone to other memory, the cache held to what was left of it: \
         {grants} grants, {revokes} taken back, {bound} bindings, {before} B then {after}"
    );
}

/// The records' place counts a copy for the blocks of the partitions the
/// raw form serves and none for a partition a form file serves, whose file
/// is what its reads need whatever the cache holds
/// (`Reader::copies_place`).
#[test]
fn the_records_place_holds_no_copy_of_a_served_partition() {
    let run = |name: &str, zpages: supdb::ZPages| {
        let d = dir(name);
        let mut db = Db::create(
            &d,
            Options {
                partition_bytes: Some(64 << 10),
                zpages,
                zpages_min_bytes: 0,
                ..common::options()
            },
        )
        .unwrap();
        for k in 0..3000u32 {
            db.append(format!("key-{k:05}").as_bytes(), &[b'x'; 100]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        // A forced form's builds are joined by the settle; its attach is
        // the segment work's next turn.
        let t = std::time::Instant::now();
        let want_none = zpages == supdb::ZPages::Always;
        loop {
            let (place, copies, _, _) = db.cache_place(1 << 30);
            if (copies == 0) == want_none {
                break (place, copies);
            }
            assert!(
                t.elapsed().as_secs() < 30,
                "{name}: copies of {copies} B, served {want_none}"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
            db.settle().unwrap();
        }
    };
    let (place, copies) = run("place-raw", supdb::ZPages::Off);
    assert!(
        copies > 3000 * 100 && place < 1 << 30,
        "the raw form's blocks each have a copy to hold, and its ordered indexes are taken \
         from the place: place {place}, copies {copies} B"
    );
    let (place, copies) = run("place-served", supdb::ZPages::Always);
    assert!(
        copies == 0 && place < 1 << 30,
        "a served partition has no copy in the place, and its file is taken from it: \
         place {place}, copies {copies}"
    );
}

/// Point reads are near from the first, the writer's or a handle's, until
/// two stores' worth of writes have come since the last
/// (`Db::points_far`), as scans are read; a scan brings none near.
#[test]
fn point_reads_are_near_until_two_stores_of_writes_since_the_last() {
    for handle in [false, true] {
        let d = dir(&format!("points-far-{handle}"));
        let mut db = Db::create(
            &d,
            Options {
                scan_cache_copies_fit: true,
                ..common::options()
            },
        )
        .unwrap();
        let key = |k: u32| format!("key-{k:05}").into_bytes();
        for k in 0..1000u32 {
            db.append(&key(k), b"v");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        assert!(db.points_far(), "a store nobody has read");
        let mut seen = 0usize;
        db.scan(b"", 5, kv(&mut |_, _| seen += 1)).unwrap();
        db.append(&key(1), b"w");
        db.commit().unwrap();
        assert!(db.points_far(), "a scan is no point read");
        if handle {
            let h = db.reader().unwrap();
            assert_eq!(h.count(&key(3)).unwrap(), 1);
        } else {
            assert_eq!(db.count(&key(3)).unwrap(), 1);
        }
        assert!(
            !db.points_far(),
            "handle {handle}: near at the read, before any commit"
        );
        // The commit that finds the read, and two stores' worth of writes
        // after it and no more: still near.
        for round in 0..3u32 {
            for k in 0..1000u32 {
                db.append(&key(k), format!("r{round}").as_bytes());
            }
            db.commit().unwrap();
            assert!(
                !db.points_far(),
                "handle {handle}: near {} writes past the commit that found the read",
                round * 1000
            );
        }
        db.append(&key(0), b"over");
        db.commit().unwrap();
        assert!(
            db.points_far(),
            "handle {handle}: far past two stores' worth of writes"
        );
        // And near again at the next.
        assert!(db.count(&key(4)).unwrap() > 0);
        assert!(!db.points_far(), "handle {handle}: near again");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A covered partition's settle files a written key under the block the
/// ordered index's samples name, its cut left for the build: over a store
/// whose partitions are all served by their form files, scattered writes,
/// deletes and inserts read back as the model has them through every
/// window and every handle, with keys filed so.
#[test]
fn a_covered_partitions_settle_files_a_key_under_the_block_its_samples_name() {
    {
        let name = "settle-covered-samples-true".to_string();
        let d = dir(&name);
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 1 << 20,
                partition_bytes: Some(32 << 10),
                l0_trigger: 64,
                scan_block_cache: true,
                scan_cache_ahead: false,
                commit_forms: true,
                forms_settle_backlog_pct: 0,
                zpages: supdb::ZPages::Always,
                zpages_min_bytes: 0,
                // The block form's span: a group that straddles a block's
                // edge is what the samples are for, and the stride form,
                // which these keys and values would take, names a key's
                // block by its rank and files every one by its span.
                zpages_stride: supdb::ZStride::Off,
                upkeep: supdb::Upkeep::Inline,
                ..common::options()
            },
        )
        .unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in 0..6000u32 {
            m.append(&mut db, &key(k), "v0-0123456789");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        db.zpages_settle().unwrap();
        let c = db.zpage_counts();
        assert!(
            c.form_files > 1 && c.form_files == c.partitions,
            "{name}: every partition served by its form file: {c:?}"
        );
        m.check_one(&db, key(0).as_bytes(), 10, &format!("{name}: before"));
        let before = db.lazy_cuts();
        let mut x = 0x5E77_1A2Bu64;
        let mut rng = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for round in 0..3u32 {
            for i in 0..150u32 {
                let k = (rng() % 6000) as u32;
                match rng() % 4 {
                    0 => m.delete(&mut db, &key(k)),
                    1 => m.append(&mut db, &format!("{}x{round}-{i}", key(k)), "n"),
                    _ => m.append(&mut db, &key(k), &format!("s{round}-{i}")),
                }
            }
            db.commit().unwrap();
            for w in 0..20u32 {
                let from = key((rng() % 6100) as u32);
                let limit = 1 + (w as usize * 7) % 150;
                m.check_one(
                    &db,
                    from.as_bytes(),
                    limit,
                    &format!("{name}: round {round} window {w}"),
                );
            }
        }
        m.check(&db, &format!("{name}: the writer at the end"));
        let h = db.reader().unwrap();
        m.check(&h, &format!("{name}: a handle at the end"));
        let [filed, _] = db.lazy_cuts();
        assert!(
            filed > before[0],
            "keys filed with their cuts left: {filed} from {}",
            before[0]
        );
    }
}

/// A raw partition's settle files a written key under the block the
/// ordered index's samples name, its cut left for the build that reads
/// the block (`Options::settle_lazy_raw`), and the scans answer the model:
/// updates, keys between records and deletes over every partition after a
/// short scan has stood the tables with most of their blocks unbuilt, with
/// the option on and off. On, the settle filed keys with their cuts left
/// and the builds resolved them, each to the block it was filed under,
/// which a debug assertion in the build holds; off, it filed none so.
#[test]
fn a_raw_partitions_settle_files_a_key_under_the_block_its_samples_name() {
    for lazy in [true, false] {
        let name = format!("settle-lazy-raw-{lazy}");
        let d = dir(&name);
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 1 << 20,
                partition_bytes: Some(32 << 10),
                l0_trigger: 64,
                scan_block_cache: true,
                scan_cache_ahead: false,
                commit_forms: true,
                forms_settle_backlog_pct: 0,
                settle_lazy_raw: lazy,
                upkeep: supdb::Upkeep::Inline,
                // Raw partitions, in memory: a partition a form file serves
                // files its keys with their cuts left by the covered
                // settle's samples,
                // which the forced form's builds give it once they land.
                zpages: supdb::ZPages::Auto,
                ..common::options()
            },
        )
        .unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in 0..6000u32 {
            m.append(&mut db, &key(k), "v0-0123456789");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        m.check_one(
            &db,
            key(0).as_bytes(),
            10,
            &format!("{name}: before the writes"),
        );
        let before = db.lazy_cuts();
        let mut x = 0x5E77_1A2Bu64;
        let mut rng = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for round in 0..3u32 {
            for i in 0..150u32 {
                let k = (rng() % 6000) as u32;
                match rng() % 4 {
                    0 => m.delete(&mut db, &key(k)),
                    1 => m.append(&mut db, &format!("{}x{round}-{i}", key(k)), "n"),
                    _ => m.append(&mut db, &key(k), &format!("s{round}-{i}")),
                }
            }
            db.commit().unwrap();
            for w in 0..20u32 {
                let from = key((rng() % 6100) as u32);
                let limit = 1 + (w as usize * 7) % 150;
                m.check_one(
                    &db,
                    from.as_bytes(),
                    limit,
                    &format!("{name}: round {round} window {w}"),
                );
            }
        }
        m.check(&db, &format!("{name}: the writer at the end"));
        let h = db.reader().unwrap();
        m.check(&h, &format!("{name}: a handle at the end"));
        let [filed, resolved] = db.lazy_cuts();
        let (filed, resolved) = (filed - before[0], resolved - before[1]);
        if lazy {
            assert!(
                filed > 0 && resolved > 0,
                "{name}: keys filed by the samples ({filed}) and resolved by the builds ({resolved})"
            );
        } else {
            assert_eq!(filed, 0, "{name}: no key filed with its cut left");
        }
    }
}

/// And a budget the cache never reaches keeps the unbounded shape: the
/// same blocks built over the same model as the store with none.
#[test]
fn a_budget_the_cache_never_reaches_keeps_the_unbounded_shape() {
    let run = |name: &str, auto: Option<usize>| {
        overlay_model_z(name, true, 0, supdb::Upkeep::Inline, false, false, auto)
    };
    let (built, bound) = run("overlay-auto-unreached", Some(1 << 40));
    let (built_off, _) = run("overlay-auto-off", None);
    assert_eq!(bound, 0, "never bound");
    assert_eq!(built, built_off, "the same blocks built as with no budget");
    assert!(
        built_off.0 + built_off.1 > 0,
        "blocks were built to compare"
    );
}

/// The memory census of a store as a map, by name.
fn census_of(db: &Db) -> BTreeMap<String, u64> {
    db.memory_census().into_iter().collect()
}

/// The bytes the census counts the writer's forms as, by what they hold
/// (`len`) or by what their buffers allocate (`cap`), the tables' and the
/// ones a published form shares.
fn forms_bytes_of(c: &BTreeMap<String, u64>, what: &str) -> u64 {
    ["tab", "tabshared", "dense"]
        .iter()
        .flat_map(|t| ["sparse", "copy", "wide"].map(|k| format!("{t}_{k}_{what}")))
        .map(|k| c.get(&k).copied().unwrap_or(0))
        .sum()
}

/// A store scanned over a burst: three thousand keys flushed into several
/// partitions, every eighth rewritten and scanned across, which forms the
/// blocks the budget has room for, then five of every eight rewritten, a
/// commit, and a scan of one entry from a block that holds a form, which
/// files the whole burst into the forms and builds none. What the cache
/// holds then is what the patches left it: the budget was kept only
/// where a scan built a block.
fn burst_into_forms(name: &str, budget: usize, fit: bool) -> (Db, ScanModel) {
    burst_into_forms_with(name, budget, fit, |_| {})
}

fn burst_into_forms_with(
    name: &str,
    budget: usize,
    fit: bool,
    tune: impl FnOnce(&mut Options),
) -> (Db, ScanModel) {
    burst_into_forms_prepared(name, budget, fit, tune, |_| {})
}

/// `burst_into_forms_with`, and `prep` run on the store as it is made,
/// before a key is written: a test's hold on a thread of the store's, for
/// the burst to meet.
fn burst_into_forms_prepared(
    name: &str,
    budget: usize,
    fit: bool,
    tune: impl FnOnce(&mut Options),
    prep: impl FnOnce(&Db),
) -> (Db, ScanModel) {
    let d = dir(name);
    let mut opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        scan_cache_bytes: budget,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        // The commit's own maintenance, step by step.
        upkeep: supdb::Upkeep::Inline,
        forms_to_fit: fit,
        ..common::options()
    };
    tune(&mut opts);
    let mut db = Db::create(&d, opts).unwrap();
    prep(&db);
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..3000u32 {
        m.append(&mut db, &key(k), "v0-0123456789");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let mut sink = 0usize;
    for k in (0..3000u32).step_by(8) {
        m.delete(&mut db, &key(k));
        m.append(&mut db, &key(k), "v1-0123456789");
    }
    db.commit().unwrap();
    db.scan(
        key(0).as_bytes(),
        usize::MAX,
        kv(&mut |_k, v| sink += v.len()),
    )
    .unwrap();
    for k in (0..3000u32).filter(|k| k % 8 < 5) {
        m.delete(&mut db, &key(k));
        m.append(&mut db, &key(k), "v2-0123456789");
    }
    db.commit().unwrap();
    // A block that holds a form, for the scan that files the burst to
    // read one entry from: it builds nothing, so nothing sheds but a patch.
    let held = (0..3000u32)
        .step_by(64)
        .find(|&k| {
            db.block_state(key(k).as_bytes())
                .is_some_and(|s| s.4 != "unbuilt")
        })
        .expect("a block holds a form");
    db.scan(key(held).as_bytes(), 1, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    std::hint::black_box(sink);
    (db, m)
}

/// A patch is what grows a form in a burst, and the budget was kept
/// where a scan built a block and nowhere else: a burst filed into the
/// forms built the cache past it, to the size of the store, and the first
/// scan after shed the difference, so a process under a bound met the
/// whole of the burst's forms. Kept to fit, the patch sheds for itself;
/// the cache never holds more than the budget and the one block in hand.
/// The answers are the model's either way.
#[test]
fn a_burst_filed_into_the_forms_is_kept_to_the_budget_when_they_are_kept_to_fit() {
    let budget = 8 << 10;
    let (db, m) = burst_into_forms("burst-fit", budget, true);
    let counted = db.block_cache_bytes();
    let largest = db.block_cache_largest();
    assert!(
        counted <= budget + largest,
        "kept to fit: the cache holds {counted} B against {budget} and a largest block of {largest}"
    );
    assert!(
        counted > 0,
        "the cache holds the blocks the budget has room for"
    );
    // Counted by capacity, and the census walks the same buffers.
    held(&db, 0);
    let c = census_of(&db);
    assert_eq!(counted as u64, forms_bytes_of(&c, "cap"), "{c:?}");
    m.check(&db, "a burst filed into forms kept to fit");

    // The patches of a burst the scans' builds formed, the shape before a
    // commit near reads built its own forms under the budget
    // (`Options::forms_settle_every` and `forms_settle_builds` off).
    let (db, m) = burst_into_forms_with("burst-unfit", budget, false, |o| {
        o.forms_settle_every = false;
        o.forms_settle_builds = false;
    });
    let counted = db.block_cache_bytes();
    assert!(
        counted > 2 * budget,
        "not kept to fit, the patches built the cache to {counted} B against a budget of {budget}"
    );
    held(&db, 0);
    let c = census_of(&db);
    assert_eq!(counted as u64, forms_bytes_of(&c, "len"), "{c:?}");
    m.check(&db, "a burst filed into forms not kept to fit");

    // The patch's shed is a part of the flag of its own: with it off the
    // forms are counted by their buffers and the burst builds the cache
    // past the budget, as it does not kept to fit at all.
    let (db, m) = burst_into_forms_with("burst-noshed", budget, true, |o| {
        o.forms_fit_shed = false;
        // The same shape: the patches are of forms the scans built.
        o.forms_settle_every = false;
        o.forms_settle_builds = false;
    });
    let counted = db.block_cache_bytes();
    assert!(
        counted > 2 * budget,
        "kept to fit without the shed, the patches built the cache to {counted} B against {budget}"
    );
    held(&db, 0);
    let c = census_of(&db);
    assert_eq!(counted as u64, forms_bytes_of(&c, "cap"), "{c:?}");
    m.check(&db, "a burst filed into forms kept to fit without the shed");
}

/// The room a patched form keeps: grown by doubling, a sparse form that a
/// burst patched to forty deltas holds them in the capacity of sixty-four,
/// and a budget counts what the buffers hold; grown by a quarter it holds
/// them in a fifth more at most. The same burst, the same contents, a
/// smaller bill: the census counts the bytes by what the forms hold and by
/// what their buffers cost. (Keys and values of ten bytes make the
/// doubling cheaper than the suite's.)
#[test]
fn a_patched_form_kept_to_fit_costs_little_more_than_it_holds() {
    // No budget to shed for and none to convert for: a budget out of
    // reach keeps the dense forms sparse, so the burst's growth is all
    // that is measured.
    let budget = 1 << 30;
    let (fit_db, fit_m) = burst_into_forms("slack-fit", budget, true);
    let (plain_db, plain_m) = burst_into_forms("slack-plain", budget, false);
    let (fit, plain) = (census_of(&fit_db), census_of(&plain_db));
    let (fit_len, fit_cap) = (forms_bytes_of(&fit, "len"), forms_bytes_of(&fit, "cap"));
    let (plain_len, plain_cap) = (forms_bytes_of(&plain, "len"), forms_bytes_of(&plain, "cap"));
    assert_eq!(fit_len, plain_len, "the same burst holds the same bytes");
    assert!(fit_len > 0);
    assert!(
        fit_cap * 10 <= plain_cap * 9,
        "kept to fit {fit_cap} B of buffers for {fit_len}, not {plain_cap}"
    );
    assert!(
        fit_cap * 5 <= fit_len * 6,
        "kept to fit, the forms cost {fit_cap} B for {fit_len} B they hold"
    );
    assert!(
        plain_cap * 4 >= plain_len * 5,
        "grown by doubling, the forms cost {plain_cap} B for {plain_len} B they hold"
    );
    held(&fit_db, 0);
    held(&plain_db, 0);
    fit_m.check(&fit_db, "forms grown to fit");
    plain_m.check(&plain_db, "forms grown by doubling");
}

/// Taken by every test that makes a trim or counts what one would return:
/// a trim is of every arena of the process, and these tests share one, so a
/// test's dead arena can be returned by another test's trim between the
/// test's two readings. Through `into_inner`, so that a failure holds nobody.
static TRIM_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn trim_lock() -> std::sync::MutexGuard<'static, ()> {
    TRIM_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a cache that frees forms asks of the allocator
/// (`Options::forms_trim_bytes`): the trim thread gives back the free
/// pages once the handles have freed a stride's worth of forms and the
/// allocator holds that much more free than it did after the last trim.
/// Kept to fit it trims. Nothing asks with a stride of zero, with a
/// stride beyond what the burst frees, or when the forms are not kept to
/// fit: the thread takes up no request in any of those, which is counted
/// and not waited out. (The allocator's own half of the stride is
/// `trim_due`'s unit test, since what an allocator holds free is the
/// whole process's and these tests share one.) Only where the allocator
/// can say what it holds free.
#[test]
fn a_cache_kept_to_fit_gives_the_allocator_back_the_pages_its_sheds_freed() {
    if !Db::trim_supported() {
        return;
    }
    let _trims = trim_lock();
    // The requests the trim thread took up and the trims it made.
    let run = |fit: bool, stride: usize| -> (u64, u64) {
        let name = format!("trim-{fit}-{stride}");
        let (db, m) = burst_into_forms_with(&name, 8 << 10, fit, |o| o.forms_trim_bytes = stride);
        // Asked at a shed, made at the thread's next turn.
        for _ in 0..400 {
            if db.forms_trims() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        m.check(&db, &name);
        (db.forms_trims_begun(), db.forms_trims())
    };
    let (begun, trims) = run(true, 1);
    assert!(
        begun > 0 && trims > 0,
        "the frees asked for a trim: {begun} asked, {trims} made"
    );
    assert_eq!(run(true, 0), (0, 0), "a stride of zero never trims");
    assert_eq!(
        run(true, 1 << 30),
        (0, 0),
        "a stride past what is freed asks for nothing"
    );
    assert_eq!(run(false, 1), (0, 0), "not kept to fit, nothing asks");
}

/// A trim in progress holds nothing of the segment work: the trim is a
/// thread's of its own, and a seal's landing and a flush's answer, which
/// wait on the segment work's thread, do not wait for it. The trim thread
/// is held where a trim would begin, as one of tens of milliseconds
/// keeps it, and for longer; a flush made meanwhile is answered, and the
/// trim is made once the hold is lifted. (Run on the segment work's
/// thread, as it was, the flush waits for the hold: the release below
/// comes after twenty seconds, and the test fails on the time the flush
/// took.)
#[test]
fn the_segment_work_goes_on_while_a_trim_is_in_progress() {
    if !Db::trim_supported() {
        return;
    }
    let _trims = trim_lock();
    let (mut db, mut m) = burst_into_forms_prepared(
        "trim-held",
        8 << 10,
        true,
        |o| o.forms_trim_bytes = 1,
        |db| db.hold_trim(true),
    );
    // The burst's first shed asked for a trim, and the thread is at the
    // hold with it.
    let t = std::time::Instant::now();
    while db.forms_trims_begun() == 0 {
        assert!(
            t.elapsed() < std::time::Duration::from_secs(10),
            "no request reached the trim thread"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(db.forms_trims(), 0, "held where the trim would begin");
    let release = db.release_trim_after(std::time::Duration::from_secs(20));
    let t = std::time::Instant::now();
    m.append(&mut db, "key-99999", "v9-after-the-hold");
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    let took = t.elapsed();
    assert!(
        took < std::time::Duration::from_secs(10),
        "a flush waited {took:?} on a trim in progress"
    );
    assert_eq!(
        db.forms_trims(),
        0,
        "the trim is held still when the flush has been answered"
    );
    m.check(&db, "after a flush beside a trim in progress");
    // Let go, the thread makes the trim it holds.
    db.hold_trim(false);
    let t = std::time::Instant::now();
    while db.forms_trims() == 0 {
        assert!(
            t.elapsed() < std::time::Duration::from_secs(10),
            "the trim was not made once the hold was lifted"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    release.join().unwrap();
}

/// A store a handle is live on, whose writer holds a form for as many
/// blocks as a small budget has room for and has published them, then
/// scanned from elsewhere until the blocks it holds have been shed and
/// built again, several times over. A block shed from the partition the
/// scan is in is retracted -- a marker published in its place -- and one
/// shed from another partition was not, for as long as that branch of the
/// shed took the slot and the bytes and nothing else: its form stayed in
/// the state, a reader's handle free to take it as the block, current to
/// nothing the writer files from there (the writer files into no block it
/// holds no form for) and held by the state against a budget that no
/// longer counted it.
fn shed_over_published_forms(name: &str, fit: bool) -> (Db, Reader, ScanModel) {
    shed_over_published_forms_with(name, fit, |_| {})
}

fn shed_over_published_forms_with(
    name: &str,
    fit: bool,
    tune: impl FnOnce(&mut Options),
) -> (Db, Reader, ScanModel) {
    let d = dir(name);
    let mut opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        scan_cache_bytes: 6 << 10,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        upkeep: supdb::Upkeep::Inline,
        forms_to_fit: fit,
        ..common::options()
    };
    tune(&mut opts);
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..3000u32 {
        m.append(&mut db, &key(k), "v0-0123456789");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 2, "several partitions");
    let mut sink = 0usize;
    for k in (0..3000u32).step_by(4) {
        m.delete(&mut db, &key(k));
        m.append(&mut db, &key(k), "v1-0123456789");
    }
    db.commit().unwrap();
    db.scan(
        key(0).as_bytes(),
        usize::MAX,
        kv(&mut |_k, v| sink += v.len()),
    )
    .unwrap();
    // The claim publishes the forms the writer holds.
    let r = db.reader().unwrap();
    assert!(db.canonical_forms().0 > 0, "published at the claim");
    for round in 0..8u32 {
        for start in (0..3000u32).step_by(250) {
            db.scan(
                key(start + round * 7).as_bytes(),
                120,
                kv(&mut |_k, v| sink += v.len()),
            )
            .unwrap();
        }
    }
    std::hint::black_box(sink);
    (db, r, m)
}

/// A block shed takes the form it published with it, from whichever
/// partition's table it is shed: the state holds a form only for a block
/// the writer holds it for, or a marker that says to build. A budget
/// alone does it, kept to fit or not: a form left standing is one the
/// writer files nothing into from the shed on, so the first write into
/// the block trips the engine's own assertion in a checked build, and in
/// one without it a handle's scans take the form as the block and answer
/// the values from before the write. The census counts the forms only
/// the state holds; the rounds of writes after the sheds, each read
/// through the handle and the writer against the model, are what a form
/// left standing fails.
#[test]
fn a_block_shed_from_any_partition_takes_its_published_form_with_it() {
    let only = |c: &BTreeMap<String, u64>| {
        ["sparse", "copy"]
            .iter()
            .map(|k| c.get(&format!("pub_{k}_n")).copied().unwrap_or(0))
            .sum::<u64>()
    };
    let key = |k: u32| format!("key-{k:05}");
    for fit in [true, false] {
        let name = format!("shed-published-fit-{fit}");
        let (mut db, r, mut m) = shed_over_published_forms(&name, fit);
        let c = census_of(&db);
        assert_eq!(
            only(&c),
            0,
            "{name}: forms published for blocks the writer shed: {c:?}"
        );
        m.check(&r, &format!("{name}: a handle over a cache shed"));
        m.check(&db, &format!("{name}: the writer"));
        for round in 0..3u32 {
            for k in (0..3000u32).filter(|k| k % 3 == round) {
                m.delete(&mut db, &key(k));
                m.append(&mut db, &key(k), &format!("v3-{round}-0123456789"));
            }
            db.commit().unwrap();
            m.check(&r, &format!("{name}: the handle after round {round}"));
            m.check(&db, &format!("{name}: the writer after round {round}"));
        }
    }
}

/// The sweep at an operation's end that a handle's pin holds remembers
/// the pin (`Readers::oldest_for`): under a snapshot held, a
/// flush's landing retires the state before it and the writer's scans
/// after a commit retire snapshots, and each waits for that pin, so the
/// sweep at every operation's end finds it. The first finds it by a walk
/// of the reader table and remembers the slot; the ends after read that
/// slot and walk no more -- the shortcut count moves by about one an
/// operation and the walk count by a few. The pin released, the next
/// commit's and scan's sweeps free what waited, so what the shortcut
/// skipped was a walk and not a free.
#[test]
fn a_sweep_a_pin_holds_remembers_the_pin() {
    {
        let name = "sweep-remembers".to_string();
        let (mut db, r, mut m) = shed_over_published_forms_with(&name, false, |o| {
            // The commits leave their batches to the reads, so the pin
            // this test releases is the one thing a sweep waits behind
            // (`Options::forms_settle_every` and `forms_settle_builds` off).
            o.forms_settle_every = false;
            o.forms_settle_builds = false;
            // Room for the forms the rounds below make: nothing sheds.
            o.scan_cache_bytes = 1 << 30;
        });
        let key = |k: u32| format!("key-{k:05}");
        let mut sink = 0usize;
        r.snapshot();
        // A state retired under the pin: the flush's landing replaces the
        // one the handle holds.
        for k in (0..3000u32).step_by(40) {
            m.delete(&mut db, &key(k));
            m.append(&mut db, &key(k), "v5-0123456789");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        let (hits0, walks0) = (db.sweep_shortcuts(), db.sweep_walks());
        let ops = 40u64;
        for i in 0..ops as u32 {
            if i % 10 == 0 {
                m.append(&mut db, &key(3000 + i), "v6-0123456789");
                db.commit().unwrap();
            }
            db.scan(
                key(i * 70 % 3000).as_bytes(),
                120,
                kv(&mut |_k, v| sink += v.len()),
            )
            .unwrap();
        }
        let hits = db.sweep_shortcuts() - hits0;
        let walks = db.sweep_walks() - walks0;
        assert!(
            hits >= ops / 2 && walks <= ops / 4,
            "{name}: the ends read the remembered pin: {hits} shortcuts, {walks} walks over {ops} operations"
        );
        let held = db.retired_waiting();
        assert!(
            held.0 + held.1 > 0,
            "{name}: the pin held nothing back, so nothing tested the sweep"
        );
        r.release();
        // The forms a commit's sweep frees, the snapshots a scan's
        // publish sweeps: one of each after the pin, and nothing waits.
        m.append(&mut db, &key(3100), "v7-0123456789");
        db.commit().unwrap();
        db.scan(key(0).as_bytes(), 120, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        let after = db.retired_waiting();
        assert_eq!(
            after,
            (0, 0),
            "{name}: the pin released, the ends after free what waited: {after:?}"
        );
        std::hint::black_box(sink);
        m.check(&r, &format!("{name}: the handle"));
        m.check(&db, &format!("{name}: the writer"));
        drop(r);
        db.close().unwrap();
    }
}

/// A handle's snapshot pins the epoch it is at, the writer's commits and
/// scans publish under it, and what they replace -- forms, snapshots --
/// waits for the pin; the writer's operations end and sweep, and find
/// those held. Returns what waited under the pin and what waits after
/// the pin is lifted and the writer has made four hundred point reads,
/// which publish and retire nothing: the sweep at each of their ends has
/// the same number waiting as the last sweep of the pinned stretch left.
fn waiting_after_a_pin(name: &str, sweep: bool) -> ((usize, usize), (usize, usize)) {
    let (mut db, r, mut m) = shed_over_published_forms_with(name, true, |o| {
        o.forms_fit_sweep = sweep;
        // Room for the forms the rounds below make: nothing sheds.
        o.scan_cache_bytes = 1 << 30;
        // The segment work inside the writer's operations, so the handle's
        // is the one pin a sweep below can find: on a thread of its own it
        // pins for each of its operations, and under the compact form
        // forced (`SUPDB_TEST_STRIDE`) a look at the heads or a build's
        // collection ran beside the rounds, its thread off its core on a
        // loaded runner for as long as the rounds and the reads after
        // them -- the last round's forms held by that pin, rightly, one
        // run in a hundred beside five others and once on a hosted macOS
        // runner.
        o.publish_in_background = false;
    });
    let key = |k: u32| format!("key-{k:05}");
    let mut sink = 0usize;
    r.snapshot();
    for round in 0..4u32 {
        for k in (round..3000u32).step_by(40) {
            m.delete(&mut db, &key(k));
            m.append(&mut db, &key(k), &format!("v4-{round}-0123456789"));
        }
        db.commit().unwrap();
        for start in (0..3000u32).step_by(500) {
            db.scan(
                key(start + round).as_bytes(),
                120,
                kv(&mut |_k, v| sink += v.len()),
            )
            .unwrap();
        }
    }
    let held = db.retired_waiting();
    assert!(
        held.0 + held.1 > 0,
        "{name}: the pin held nothing back, so nothing below tested the sweep"
    );
    r.release();
    for i in 0..400u32 {
        db.read_all(key(i * 7 % 3000).as_bytes(), vf(&mut |v| sink += v.len()))
            .unwrap();
    }
    let after = db.retired_waiting();
    std::hint::black_box(sink);
    m.check(&r, &format!("{name}: the handle"));
    m.check(&db, &format!("{name}: the writer"));
    (held, after)
}

/// The sweep at the end of the writer's operation finds a pin gone
/// (`Options::forms_fit_sweep`). An operation end that finds as many
/// waiting as the last sweep left skips the sweep, and was to skip it for
/// good: the same number said a pin held them then and nothing of whether
/// it is there now, so the retired lists waited for a publish that a
/// writer reading and not writing never makes. Retried every so many
/// operation ends, they are freed. Without the sweep they wait for the
/// commit's, which no point read is.
#[test]
fn the_sweep_at_an_operations_end_finds_the_pin_gone() {
    let (held, after) = waiting_after_a_pin("sweep-on", true);
    assert_eq!(
        after,
        (0, 0),
        "swept once the pin was lifted: {held:?} waited under it"
    );
    let (held, after) = waiting_after_a_pin("sweep-off", false);
    assert!(
        after.0 + after.1 > 0,
        "without the sweep nothing frees them before a commit: {held:?} waited, {after:?} wait"
    );
}

/// A store whose blocks have each been built clean, and then each had one
/// key rewritten and filed: a sparse form of a single delta in each, born
/// of a patch, but for the few blocks that the first writes were in.
/// Partitions of many blocks, with a key written in each: a partition
/// with nothing over it is walked in bulk and forms no block, so a scan
/// builds the clean blocks of the partitions that have a key over some
/// block, and no others.
fn one_delta_a_block(name: &str, fit: bool) -> (Db, ScanModel) {
    let d = dir(name);
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(48 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        scan_cache_bytes: 1 << 30,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        upkeep: supdb::Upkeep::Inline,
        forms_to_fit: fit,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..3000u32 {
        m.append(&mut db, &key(k), "v0-0123456789");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let mut sink = 0usize;
    // A key written every three hundred, so that every partition has an
    // unsealed key over it and the scan walks it by block: each block it
    // crosses is built, clean but for the few the keys are in.
    for k in (10..3000u32).step_by(300) {
        m.delete(&mut db, &key(k));
        m.append(&mut db, &key(k), "v1-0123456789");
    }
    db.commit().unwrap();
    db.scan(
        key(0).as_bytes(),
        usize::MAX,
        kv(&mut |_k, v| sink += v.len()),
    )
    .unwrap();
    for k in (5..3000u32).step_by(64) {
        m.delete(&mut db, &key(k));
        m.append(&mut db, &key(k), "v1-0123456789");
    }
    db.commit().unwrap();
    // Filed into the forms by a scan that builds nothing.
    db.scan(key(1000).as_bytes(), 1, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    std::hint::black_box(sink);
    (db, m)
}

/// A sparse form made by a patch is born with room: four deltas', or kept
/// to fit the delta it is born with and one more (`ROOM_AT_BIRTH_FIT`),
/// since it then grows by a quarter and most forms a mix leaves hold one
/// or two. A form of one delta costs a few times what it holds either way
/// -- the room is of three buffers, of which the key and the run are the
/// delta's own -- and the difference between the two is the point: five
/// times what it holds, and under three.
#[test]
fn a_sparse_form_born_of_a_patch_kept_to_fit_has_room_for_one_delta_more() {
    let sparse = |c: &BTreeMap<String, u64>, what: &str| -> u64 {
        ["tab", "tabshared", "dense"]
            .iter()
            .map(|t| c.get(&format!("{t}_sparse_{what}")).copied().unwrap_or(0))
            .sum()
    };
    let (fit_db, fit_m) = one_delta_a_block("birth-fit", true);
    let (plain_db, plain_m) = one_delta_a_block("birth-plain", false);
    let (fit, plain) = (census_of(&fit_db), census_of(&plain_db));
    let (n, plain_n) = (sparse(&fit, "n"), sparse(&plain, "n"));
    assert!(
        n >= 35,
        "a sparse form in each block the burst touched: {fit:?}"
    );
    assert_eq!(n, plain_n, "the same burst patches the same blocks");
    let (len, cap) = (sparse(&fit, "len"), sparse(&fit, "cap"));
    let (plain_len, plain_cap) = (sparse(&plain, "len"), sparse(&plain, "cap"));
    assert_eq!(len, plain_len, "the same burst holds the same bytes");
    assert!(
        cap * 10 <= len * 30,
        "kept to fit, a form of one delta costs {cap} B for {len} B it holds"
    );
    assert!(
        plain_cap * 10 >= plain_len * 40,
        "not kept to fit, a form of one delta costs {plain_cap} B for {plain_len} B it holds"
    );
    fit_m.check(&fit_db, "forms born to fit");
    plain_m.check(&plain_db, "forms born with room");
}

/// A published form is recorded at the bytes the budget counts it as, and
/// a seal's landing carries the published forms into the state it makes
/// by recording them the same way: by their buffers kept to fit, by
/// their contents otherwise. The walk is of the forms themselves
/// (`Reader::published_form_bytes`), and the forms are patched ones,
/// whose buffers hold more than their contents, so a record made by the
/// other count is a different number.
#[test]
fn the_published_forms_are_recorded_as_the_budget_counts_them_across_a_landing() {
    for fit in [true, false] {
        let name = format!("carry-bytes-{fit}");
        let (mut db, r, mut m) = shed_over_published_forms_with(&name, fit, |o| {
            o.scan_cache_bytes = 1 << 30;
        });
        // A burst patched into the forms the scans built, which grows
        // them past their contents and publishes them (the handle is
        // live).
        for k in (1..3000u32).step_by(9) {
            m.delete(&mut db, &format!("key-{k:05}"));
            m.append(&mut db, &format!("key-{k:05}"), "v5-0123456789-patched");
        }
        db.commit().unwrap();
        let recorded_as_counted = |db: &Db, when: &str| {
            let [counter, recorded, len, cap] = db.published_form_bytes();
            assert!(recorded > 0, "{name}: forms are published {when}");
            assert!(
                cap > len,
                "{name}: the forms hold slack {when}: {cap} for {len}"
            );
            assert_eq!(counter, recorded, "{name}: the counter {when}");
            assert_eq!(
                recorded,
                if fit { cap } else { len },
                "{name}: the record {when}: contents {len}, buffers {cap}"
            );
        };
        recorded_as_counted(&db, "at the claim");
        // The freeze leaves the state it makes with no form, the writer's
        // next look at the log carries its tables across and publishes the
        // patched ones into it, and the seal's landing carries what is
        // published there into the state after it.
        db.hold_seal_landing(true);
        db.seal().unwrap();
        for k in (2..3000u32).step_by(11) {
            m.delete(&mut db, &format!("key-{k:05}"));
            m.append(&mut db, &format!("key-{k:05}"), "v6-0123456789-patched");
        }
        db.commit().unwrap();
        let mut sink = 0usize;
        db.scan(b"key-00000", 400, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        std::hint::black_box(sink);
        recorded_as_counted(&db, "in the frozen state");
        db.hold_seal_landing(false);
        db.settle().unwrap();
        recorded_as_counted(&db, "across the landing");
        m.check(&r, &format!("{name}: the handle after the seal"));
        m.check(&db, &format!("{name}: the writer after the seal"));
    }
}

/// A seeded differential run of a budgeted cache with a handle claimed,
/// against the model: rewrites and inserts between existing keys, scans
/// through the writer and through the handle from random keys at random
/// limits, a flush or a seal now and then. Under a budget a few blocks
/// large the writer sheds all the time, from whichever partition's table,
/// and what it published for a block it no longer holds is what the
/// handle's scans answer from; kept to fit the cache is also held to its
/// budget and its counter to a walk of what it holds, at every third
/// step. The runs are the reproducers of the stale form and are cheap
/// enough to be many.
fn differential_under_a_budget(
    name: &str,
    fit: bool,
    seed: u64,
    upkeep: supdb::Upkeep,
    budget: usize,
) -> u64 {
    differential_budgeted(name, fit, seed, upkeep, budget, 0)
}

/// `differential_under_a_budget` with the cache's own budget
/// (`Options::scan_cache_auto_bytes`) at `auto` beside the one given:
/// whichever is set is the one held. The bindings it made come back.
fn differential_budgeted(
    name: &str,
    fit: bool,
    seed: u64,
    upkeep: supdb::Upkeep,
    budget: usize,
    auto: usize,
) -> u64 {
    let d = dir(name);
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        scan_cache_bytes: budget,
        scan_cache_auto_bytes: auto,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        upkeep,
        forms_to_fit: fit,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..3000u32 {
        m.append(&mut db, &key(k), "v0-0123456789");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    let r = db.reader().unwrap();
    let mut x = seed | 1;
    let mut rng = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for step in 0..120u32 {
        if fit && step % 3 == 0 {
            held(&db, budget.max(auto));
        }
        match rng() % 10 {
            0..=3 => {
                let n = 1 + rng() % 80;
                for i in 0..n {
                    let k = (rng() % 3000) as u32;
                    if rng() % 6 == 0 {
                        // A key between two existing ones, new to the store.
                        m.append(
                            &mut db,
                            &format!("{}x{step}-{i}", key(k)),
                            &format!("n{step}-{i}"),
                        );
                    } else {
                        m.delete(&mut db, &key(k));
                        m.append(&mut db, &key(k), &format!("s{step}-{i}"));
                    }
                }
                db.commit().unwrap();
                if upkeep != supdb::Upkeep::Inline && rng() % 2 == 0 {
                    db.settle().unwrap();
                }
            }
            4..=7 => {
                let from = key((rng() % 3300) as u32);
                let limit = 1 + (rng() % 200) as usize;
                m.check_one(
                    &db,
                    from.as_bytes(),
                    limit,
                    &format!("{name} step {step}: the writer"),
                );
                m.check_one(
                    &r,
                    from.as_bytes(),
                    limit,
                    &format!("{name} step {step}: the handle"),
                );
            }
            8 => {
                for _ in 0..3 {
                    let from = key((rng() % 3300) as u32);
                    m.check_one(
                        &r,
                        from.as_bytes(),
                        400,
                        &format!("{name} step {step}: the handle, wide"),
                    );
                }
            }
            _ => match rng() % 5 {
                0 => {
                    db.commit().unwrap();
                    db.settle().unwrap();
                }
                1 => {
                    db.commit().unwrap();
                    db.seal().unwrap();
                    db.settle().unwrap();
                }
                _ => {}
            },
        }
    }
    db.commit().unwrap();
    if fit || auto > 0 {
        held(&db, budget.max(auto));
    }
    m.check(&r, &format!("{name}: the handle at the end"));
    m.check(&db, &format!("{name}: the writer at the end"));
    db.cache_bindings()
}

/// The differential runs above, kept to fit or not, on the upkeep inline
/// and on a thread at the levels that lend. Two seeds a shape: the
/// stale form this found failed every run without the retraction.
#[test]
fn a_budgeted_cache_answers_the_model_with_a_handle_claimed() {
    for seed in 1..=2u64 {
        for (fit, upkeep) in [
            (false, supdb::Upkeep::Inline),
            (true, supdb::Upkeep::Inline),
            (false, supdb::Upkeep::Background(1)),
            (true, supdb::Upkeep::Background(1)),
            (true, supdb::Upkeep::Background(3)),
        ] {
            let name = format!("differential-{fit}-{upkeep:?}-{seed}");
            differential_under_a_budget(
                &name,
                fit,
                seed.wrapping_mul(0x9E37_79B9_7F4A_7C15),
                upkeep,
                6 << 10,
            );
        }
    }
}

/// The cache's own budget (`Options::scan_cache_auto`) small enough to
/// bind, with a handle claimed beside the writer: the binding drops the
/// writer's claim that its tables are complete as a shed begins, and the
/// handle and the writer answer the model before it, across it and after.
#[test]
fn the_caches_own_budget_answers_the_model_with_a_handle_claimed() {
    let mut bound = 0;
    for seed in 1..=2u64 {
        for upkeep in [
            supdb::Upkeep::Inline,
            supdb::Upkeep::Background(1),
            supdb::Upkeep::Background(3),
        ] {
            let name = format!("differential-auto-{upkeep:?}-{seed}");
            bound += differential_budgeted(
                &name,
                false,
                seed.wrapping_mul(0x9E37_79B9_7F4A_7C15),
                upkeep,
                0,
                6 << 10,
            );
        }
    }
    assert!(bound > 0, "the budget bound, so the runs above crossed it");
}

/// The seal grows with the partitions: past the floor, a memtable seals
/// only once it holds a sixteenth of what a merge would rewrite. On a
/// store whose partitions are far larger than the floor, a commit past
/// the floor and under the grown threshold seals nothing.
#[test]
fn the_seal_grows_with_the_store() {
    {
        let d = dir("seal-grows");
        let opts = Options {
            seal_bytes: 64 << 10,
            partition_bytes: Some(256 << 10),
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let val = vec![7u8; 200];
        for k in 0..20_000u32 {
            db.append(format!("key-{k:06}").as_bytes(), &val);
            if k % 500 == 499 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        let (parts, _) = db.levels();
        assert!(parts > 1, "the load did not partition: {parts}");
        let floor = 64usize << 10;
        let threshold = db.seal_threshold();
        assert!(
            threshold > 4 * floor,
            "the threshold did not grow past the floor: {threshold}"
        );
        // Twice the floor, under the grown threshold. On the direct path a
        // seal of these ordered keys is a partition more, not a piece.
        let parts = db.levels().0;
        for k in 0..600u32 {
            db.append(format!("late-{k:06}").as_bytes(), &val);
        }
        db.commit().unwrap();
        let sealed = db.in_flight().0 || db.levels().1 > 0 || db.levels().0 > parts;
        assert!(
            !sealed,
            "a commit of twice the floor sealed under the grown threshold"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The forms fit for want of memory (`forms_fit_when_short`): the
/// segment work finds the store short while its partitions' raw bytes
/// exceed the budget the memory available leaves, here the one a test
/// sets through the seam, and not short once the budget holds them, and
/// the trim thread starts at the first look that finds it short and not
/// before; without the option it never looks and no thread starts.
#[test]
fn the_store_is_short_of_memory_while_its_raw_form_exceeds_the_budget() {
    let wait = |db: &Db, want: bool, what: &str| {
        let t = std::time::Instant::now();
        while db.forms_short() != want {
            assert!(t.elapsed().as_secs() < 20, "{what}: never {want}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    for on in [true, false] {
        let d = dir(if on { "fit-short" } else { "fit-short-off" });
        let inject = std::sync::Arc::new(supdb::ZInject::new());
        inject.set_budget(1 << 50);
        let opts = Options {
            seal_bytes: 64 << 10,
            partition_bytes: Some(256 << 10),
            forms_fit_when_short: on,
            zpages: supdb::ZPages::Off,
            zpages_inject: Some(inject.clone()),
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let val = vec![7u8; 200];
        for k in 0..5_000u32 {
            db.append(format!("key-{k:06}").as_bytes(), &val);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        assert!(db.levels().0 > 0, "the store has partitions");
        // Room for every byte: not short, whatever the option.
        std::thread::sleep(std::time::Duration::from_millis(1200));
        assert!(!db.forms_short(), "on={on}: short with room");
        assert!(!db.trimmer_started(), "on={on}: a trim thread with room");
        // A budget of a byte: short with the option, and nothing without.
        inject.set_budget(1);
        if on {
            wait(&db, true, "a budget of a byte");
            assert!(db.trimmer_started(), "short, and no trim thread");
            inject.set_budget(1 << 50);
            wait(&db, false, "room again");
        } else {
            std::thread::sleep(std::time::Duration::from_millis(2500));
            assert!(!db.forms_short(), "off: the store was looked at");
            assert!(!db.trimmer_started(), "off: a trim thread");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The WAL's synced frames leave the page cache a megabyte at a time,
/// and the page that holds the log's tail stays for the next append.
/// Writes go through the log (`direct_ingest` off), each commit
/// synced, and no seal comes near.
#[cfg(target_os = "linux")]
#[test]
fn the_wal_drops_its_synced_frames_from_the_page_cache() {
    // A check below is that the page cache kept a page: a failure with the
    // cache dropped from outside says so (`common::witness_here`).
    common::witness_here("wal-drops");
    // The drop's stride (`WAL_DROP_BYTES`).
    let stride = 1usize << 20;
    {
        let d = dir("wal-drop");
        let opts = Options {
            sync: supdb::SyncPolicy::Always,
            direct_ingest: false,
            seal_bytes: 256 << 20,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let val = vec![9u8; 1000];
        for b in 0..200u32 {
            for k in 0..20u32 {
                let key = format!("k{:08}", (k * 7919 + b * 31) % 100_000);
                db.append(key.as_bytes(), &val);
            }
            db.commit().unwrap();
        }
        // The log's tail, short of the file's end by the zeros its
        // pre-write keeps ahead (`Options::wal_ahead_bytes`), which were
        // written and not synced frames.
        let len = db.wal_durable().2 as usize;
        let wal = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("wal-"))
            })
            .expect("a WAL");
        assert!(len > 3 << 20, "the log holds {len} bytes");
        // Everything below the last stride before the tail was synced and
        // dropped; the tail's own stretch, and its page, stay.
        let below = len - stride - 4096;
        let cached = cached_pages(&wal, 0, below);
        let tail = cached_pages(&wal, len - 1, 1);
        assert_eq!(cached, 0, "{cached} synced pages left cached");
        assert_eq!(tail, 1, "the tail's page dropped");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A rotation that takes the spare reads the spare's first eight bytes, to
/// learn whether the file is laid in pages, and the file's head is out of
/// the page cache by then, dropped behind its syncs. The read takes from
/// the device the one page that holds them, which the header's write then
/// lands in, and none ahead of it: by the kernel's default it read four,
/// sixteen kilobytes on the writer's thread at every rotation where the
/// write alone had read four.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_rotation_reads_one_page_of_the_spare_it_takes() {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::AsRawFd;
    let d = dir("spare-one-page");
    let opts = Options {
        recycle_wal: true,
        seal_bytes: 64 << 10,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    // Out of order, so the writes go through the log, and enough of them
    // that the file a flush retires is many pages long.
    for n in 0u32..3000 {
        let i = n * 7919 % 3000;
        db.append(format!("k{i:05}").as_bytes(), &[1u8; 64]);
        if n % 50 == 49 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let spare = std::fs::read_dir(&d)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("spare-"))
        })
        .expect("premise: a retired log kept as the spare");
    let (ino, len) = {
        let m = std::fs::metadata(&spare).unwrap();
        (m.ino(), m.len() as usize)
    };
    const HEAD: usize = 8 * 4096;
    assert!(
        len >= HEAD,
        "premise: a spare of eight pages, not {len} bytes"
    );
    // The spare's head as a store that ran longer leaves it: written back
    // and out of the page cache.
    {
        let f = std::fs::File::open(&spare).unwrap();
        f.sync_all().unwrap();
        // SAFETY: a hint on an open descriptor.
        let rc = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        assert_eq!(rc, 0, "fadvise");
    }
    assert_eq!(
        cached_pages(&spare, 0, HEAD),
        0,
        "premise: the spare's head out of the page cache before the rotation"
    );
    let (before, _, _) = db.wal_durable();
    let mut fills = 0u32;
    while db.wal_durable().0 == before {
        db.append(format!("f{fills:05}").as_bytes(), &[2u8; 64]);
        db.commit().unwrap();
        fills += 1;
        assert!(fills < 10_000, "the log never rotated");
    }
    let (live, _, written) = db.wal_durable();
    assert_eq!(
        std::fs::metadata(&live).unwrap().ino(),
        ino,
        "premise: the rotation took the spare"
    );
    assert!(
        written < 4096,
        "premise: the new life's writes within the file's first page: {written}"
    );
    assert_eq!(
        cached_pages(&live, 0, 4096),
        1,
        "premise: the page the header was written in is the cache's"
    );
    let ahead = cached_pages(&live, 4096, HEAD - 4096);
    assert_eq!(
        ahead, 0,
        "{ahead} pages past the spare's first read from the device for its eight bytes"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The seal grows with the store whatever the compact form's gate: a
/// store whose threshold grew in core reads the same threshold with the
/// gate away from the raw form, and a commit of twice the floor seals
/// nothing there either.
#[test]
fn the_seal_grows_out_of_core_as_in_core() {
    let d = dir("seal-floor-ooc-off");
    let opts = Options {
        seal_bytes: 64 << 10,
        partition_bytes: Some(256 << 10),
        // The gate is the test's to set.
        zpages: supdb::ZPages::Off,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let val = vec![7u8; 200];
    for k in 0..20_000u32 {
        db.append(format!("key-{k:06}").as_bytes(), &val);
        if k % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let floor = 64usize << 10;
    let grown = db.seal_threshold();
    assert!(grown > 4 * floor, "the threshold did not grow: {grown}");
    for gate in [1u8, 2] {
        db.zgate_set(gate);
        let t = db.seal_threshold();
        assert_eq!(t, grown, "gate {gate}: the gate moved the threshold");
    }
    // Twice the floor, under the grown threshold: out of core it seals
    // nothing.
    let parts = db.levels().0;
    for k in 0..600u32 {
        db.append(format!("late-{k:06}").as_bytes(), &val);
    }
    db.commit().unwrap();
    let sealed = db.in_flight().0 || db.levels().1 > 0 || db.levels().0 > parts;
    assert!(!sealed, "a commit of twice the floor sealed out of core");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A key the frozen memtable holds and the live one then touches, with a
/// scan between the seal and the touch so the snapshot of unsealed keys
/// was built with the frozen entry and the live one arrives through the
/// side list: the two must fold into one key, a live tombstone cutting
/// the frozen values, a live append following them.
#[test]
fn a_live_write_over_a_frozen_key_folds_into_it_after_the_snapshot() {
    fold_model(true);
}

/// The fold with the blocks the bursts make wide copied once their walks
/// have paid (`Options::forms_copy_hot_wide`): every phase -- the rebuilds
/// of the snapshot, the rehash, the seal and the landing -- with the copies
/// standing where the other runs walk the blocks wide.
#[test]
fn the_fold_answers_the_same_model_with_hot_wide_copies() {
    fold_model_with(true, true);
}

/// The same phases on the merge path, where the keys written since the
/// snapshot are filed into its side runs instead of by block: a burst
/// under the rebuild threshold is filed and folded, one over it rebuilds,
/// and a rehash under either renumbers the runs' slots.
#[test]
fn the_merge_path_files_the_keys_written_since_its_snapshot() {
    fold_model(false);
}

fn fold_model(block_cache: bool) {
    fold_model_with(block_cache, false)
}

/// `hot_copy` lets the wide blocks be copied once their walks pay
/// (`Options::forms_copy_hot_wide`); without it they stay wide, the form
/// these phases are written for.
fn fold_model_with(block_cache: bool, hot_copy: bool) {
    let d = dir(&format!("overlay-fold-{block_cache}-{hot_copy}"));
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        scan_block_cache: block_cache,
        forms_copy_hot_wide: hot_copy,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in (0..600).step_by(3) {
        m.append(&mut db, &key(k), &format!("p{k}"));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    assert!(db.levels().0 > 1);
    for k in [300, 303, 306, 600, 603] {
        m.append(&mut db, &key(k), "f");
    }
    // Two keys alone in a block far from the others: their block stays
    // sparse, so a later tombstone over them exercises the sparse form's
    // shadowing, not the dense copy's.
    m.append(&mut db, &key(30), "f");
    m.append(&mut db, &key(33), "f");
    db.commit().unwrap();
    // The seal's landing held until the settle below: every phase up to
    // it reads with the frozen table standing, which the segment work,
    // on a thread of its own, would otherwise land as soon as the seal
    // finished -- in one file, within the first check.
    let standing = |db: &Db, at: &str| {
        assert_eq!(
            (db.frozen_tables(), db.in_flight().0),
            (1, true),
            "{at}: the held seal's frozen table stands"
        );
    };
    db.hold_seal_landing(true);
    db.seal().unwrap();
    standing(&db, "the seal");
    m.check(&db, "frozen over the partitions, snapshot built");
    held(&db, 0);
    standing(&db, "frozen over the partitions, snapshot built");
    // Live writes to frozen keys, each creating a live entry.
    m.delete(&mut db, &key(300));
    m.append(&mut db, &key(303), "l");
    m.delete(&mut db, &key(306));
    m.append(&mut db, &key(306), "l-after-delete");
    m.delete(&mut db, &key(600));
    m.append(&mut db, &key(603), "l");
    m.check(&db, "live over frozen, through the side list");
    held(&db, 0);
    standing(&db, "live over frozen, through the side list");
    // More keys than the side list may hold before a scan rebuilds the
    // snapshot: the rebuild happens with the tables standing, and the
    // writes after are filed under blocks whose bounds were walked again.
    // The blocks these land in hold hundreds of keys above the partition
    // from here on, and are walked as a merge rather than built.
    let burst = |k: u32| format!("key-00{:03}x{:02}", 100 + k % 500, k / 500);
    for k in 0..4200 {
        m.append(&mut db, &burst(k), "burst");
    }
    m.check(&db, "a burst that rebuilds the snapshot under the tables");
    held(&db, 0);
    standing(&db, "a burst that rebuilds the snapshot under the tables");
    // With the forms holding the pieces' fold alone, a block dense with
    // memtable keys overlays the snapshot and is not held wide.
    assert!(
        !block_cache || hot_copy || db.block_cache_wide() > 0,
        "the burst's blocks are walked wide"
    );
    // Fewer than the snapshot holds, so no rebuild: the wide blocks take
    // these as filed keys and keep them in order.
    for k in 4200..6200 {
        m.append(&mut db, &burst(k), "burst");
    }
    m.check(&db, "a burst the wide blocks file");
    held(&db, 0);
    standing(&db, "a burst the wide blocks file");
    // Still under the rebuild threshold, and past the count the memtable
    // holds before it rehashes: every filed key's slot is renumbered,
    // in the wide blocks' orders and in the snapshot's side runs, and
    // the check reads through them.
    for k in 6200..8200 {
        m.append(&mut db, &burst(k), "burst");
    }
    m.check(&db, "a burst that rehashes under the filed keys");
    held(&db, 0);
    standing(&db, "a burst that rehashes under the filed keys");
    // Past the snapshot's count: the rebuild happens with wide blocks
    // standing that hold filed keys, whose order names slots the new
    // snapshot holds.
    for k in 8200..10600 {
        m.append(&mut db, &burst(k), "burst");
    }
    m.check(&db, "a burst that rebuilds the snapshot under wide blocks");
    held(&db, 0);
    standing(&db, "a burst that rebuilds the snapshot under wide blocks");
    // Keys filed into wide blocks after that rebuild: a wide block kept
    // across it would count them against the order it made before.
    for k in 10600..10640 {
        m.append(&mut db, &burst(k), "after-rebuild");
    }
    m.delete(&mut db, &burst(7));
    m.check(&db, "keys filed into wide blocks after the rebuild");
    held(&db, 0);
    standing(&db, "keys filed into wide blocks after the rebuild");
    assert!(
        !block_cache || hot_copy || db.block_cache_wide() > 0,
        "the wide blocks stand after the rebuild"
    );
    assert!(
        !hot_copy || db.build_kinds().1 > 0,
        "the bursts' wide blocks were copied once their walks paid"
    );
    m.delete(&mut db, &key(303));
    m.append(&mut db, &key(309), "l-after-rebuild");
    m.delete(&mut db, "key-00150x");
    m.append(&mut db, "key-00151y", "between-after-rebuild");
    m.check(&db, "writes filed after the rebuild");
    held(&db, 0);
    standing(&db, "writes filed after the rebuild");
    db.hold_seal_landing(false);
    db.settle().unwrap();
    m.check(&db, "pieces and live");
    held(&db, 0);
    m.delete(&mut db, &key(309));
    m.delete(&mut db, &key(30));
    m.append(&mut db, &key(33), "l-over-piece");
    m.append(&mut db, "key-00152y", "over pieces");
    m.check(&db, "writes filed over the pieces");
    held(&db, 0);
    db.flush().unwrap();
    m.flushed();
    // Keys created while their partition has no table yet: the flush
    // dropped every table, a scan that stays in the first partition makes
    // only that one's, the writes below land in the last partition's
    // range, and the check makes the last partition's table with those
    // keys already written.
    let mut n = 0usize;
    db.scan(key(0).as_bytes(), 1, kv(&mut |_, _| n += 1))
        .unwrap();
    assert_eq!(n, 1);
    m.append(&mut db, "key-00590a", "before-the-table");
    m.delete(&mut db, &key(594));
    m.append(&mut db, &key(597), "before-the-table");
    m.append(&mut db, "key-00599z", "before-the-table");
    m.check(
        &db,
        "merged, with keys created before their partition's table",
    );
}

/// A write is settled into the built block it lands in, in place, as a
/// rebuild would have it: a clean block becomes sparse with the key's
/// merged run; a sparse block takes a new key at its place and an update
/// of a partition key as one entry standing for the partition's record;
/// a copy takes a new key at its place, an update in the key's run, and a
/// delete as an empty run. One partition of several blocks, since a
/// partition with nothing unsealed anywhere is walked in bulk and its
/// blocks never built: the first write makes the rest materialize clean,
/// and every later write finds a built block to patch. The model's scans
/// and reads hold each result to the merge.
/// A copy built over updates alone starts a scan at the rank the
/// partition's seek found, instead of searching its entries for the
/// cursor, and streams what the search streamed. One partition of several
/// blocks, every
/// key updated once: every block is dense with overlay keys that are all
/// updates, so its copy's entries are its records. The model's scans start
/// at every key and between keys, where the two starts could differ. Then
/// one insert, which leaves that block's copy searched from there and the
/// others starting at the rank. In the checked profile the walk also
/// asserts the two starts agree on every scan.
#[test]
fn a_copy_of_updates_starts_a_scan_at_the_seeks_rank() {
    let d = dir("copy-start-at-rank");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 10),
        scan_block_cache: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in (0..1200).step_by(3) {
        m.append(&mut db, &key(k), &format!("p{k}"));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    assert_eq!(db.levels(), (1, 0), "one partition of several blocks");
    for k in (0..1200).step_by(3) {
        m.append(&mut db, &key(k), &format!("u{k}"));
    }
    db.commit().unwrap();
    m.check(&db, "every key updated once: copies of the records alone");
    let [at_rank, searched] = db.copy_starts();
    assert!(
        at_rank > 0,
        "the scans walked copies and started at the seek's rank"
    );
    assert_eq!(
        searched, 0,
        "no copy was searched: every block's keys are updates"
    );
    m.append(&mut db, &key(601), "new");
    db.commit().unwrap();
    m.check(&db, "one block holds an insert");
    let [at_rank2, searched2] = db.copy_starts();
    assert!(
        at_rank2 > at_rank,
        "the blocks without the insert still start at the rank"
    );
    assert!(searched2 > 0, "the block with the insert is searched");
}

/// A dense sparse form is converted into a copy from its own deltas and the
/// partition's records, where the build from
/// the sources gathered every key's run again. The forms here grow dense
/// in rounds -- each round writes a part of every block, small enough that
/// the first fill leaves a sparse form and the next finds it dense -- and
/// hold every kind of delta: updates of a record, a key with two values,
/// inserts between records, deletes of a record, which keep the entry with
/// an empty run, and a delete of a key no record has. The model's scans
/// check the copies after every round, and in the checked profile the
/// conversion also builds the copy from the sources and asserts the two
/// agree.
#[test]
fn a_dense_form_converts_from_its_own_deltas() {
    let d = dir("convert-from-form");
    // The writer's own commits file and fill, so the conversion is the
    // commit's after the round that made a form dense, and not a thread's
    // whose pass a scan may take back first.
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 10),
        scan_block_cache: true,
        upkeep: supdb::Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in (0..1200).step_by(3) {
        m.append(&mut db, &key(k), &format!("p{k}"));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    assert_eq!(db.levels(), (1, 0), "one partition of several blocks");
    m.check(&db, "clean: no block has a delta");
    let before = db.forms_events()[13];
    for off in [0u32, 3, 6, 9, 12] {
        for k in (off..1200).step_by(15) {
            m.append(&mut db, &key(k), &format!("u{k}"));
            if k % 45 == off {
                m.append(&mut db, &key(k), &format!("v{k}"));
            }
            if k % 75 == off {
                m.append(&mut db, &key(k + 1), "new");
            }
            if k % 105 == off {
                m.delete(&mut db, &key(k));
            }
        }
        if off == 6 {
            m.delete(&mut db, &key(1199));
        }
        db.commit().unwrap();
        m.check(
            &db,
            &format!("round {off}: the forms grow by a part of every block"),
        );
    }
    assert!(
        db.forms_events()[13] > before,
        "dense forms were converted from their own deltas"
    );
}

/// A sparse form of updates alone, converted to a copy from its deltas,
/// is a copy whose entries are its partition's records, and of that
/// partition (`CachedBlock::identity_for`): a patch after it writes by the
/// key's rank and a walk starts there.
#[test]
fn a_copy_converted_from_updates_alone_is_its_partitions_records() {
    let d = dir("convert-identity");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 10),
        scan_block_cache: true,
        upkeep: supdb::Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1200 {
        m.append(&mut db, &key(k), &format!("p{k}"));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    assert_eq!(db.levels(), (1, 0), "one partition of several blocks");
    m.check(&db, "clean");
    let before = db.forms_events()[13];
    // A part of every block a round, all of them updates of a record: the
    // first fill leaves sparse forms and the next finds them dense.
    for off in 0..5u32 {
        for k in (off..1200).step_by(5) {
            m.delete(&mut db, &key(k));
            m.append(&mut db, &key(k), &format!("u{k}"));
        }
        db.commit().unwrap();
        m.check(&db, &format!("round {off}"));
    }
    assert!(
        db.forms_events()[13] > before,
        "dense forms were converted from their own deltas"
    );
    let (claimed, holds) = db.block_cache_identity();
    assert!(
        claimed >= 1 && holds == claimed,
        "the converted copies are their partition's records: {claimed} claimed, {holds} of it"
    );
}

/// A light sparse form -- under the dense count, at least
/// `Options::forms_convert_from` deltas -- is converted to a copy by a fill
/// on the upkeep thread, where the write mixes' few deltas a block are filed,
/// and by no pass over a burst's batch (`Reader::burst_pass`), whose pace
/// holds the writer to the thread; at the dense count alone it stays deltas.
/// Each case gives sixty blocks one delta a round for six rounds, in commits
/// of sixty writes, or of three hundred where the case is a burst's -- under
/// the paced share of a store of 32,000 keys and past `UPKEEP_WAKE_WRITES`,
/// so the batches are lent to the thread rather than filed in the commit --
/// with one write a round into a block no write has reached, which has the
/// fill walk the table, and the scans after hold every block to the model.
#[test]
fn a_light_form_converts_on_the_upkeep_thread_and_not_over_a_burst() {
    for (line, burst, converts) in [(4usize, false, true), (0, false, false), (4, true, false)] {
        let d = dir(&format!("convert-light-{line}-{burst}"));
        let opts = Options {
            seal_bytes: 1 << 26,
            partition_bytes: Some(1 << 20),
            scan_block_cache: true,
            forms_convert_from: line,
            // In memory, the controller's FITS: a light form converts
            // only while the gate is at the raw form, and the forced
            // form's is not.
            zpages: supdb::ZPages::Auto,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in 0..32_000u32 {
            m.append(&mut db, &key(k), "p");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        // A scan, so that the commits after it maintain the forms.
        m.check_one(&db, key(0).as_bytes(), 100, "clean");
        let before = db.forms_events()[13];
        let passes = db.upkeep_counts()[0];
        for round in 0..6u32 {
            for b in 0..60u32 {
                let k = b * 64 + 2 + round * 9;
                for i in 0..if burst { 5 } else { 1 } {
                    m.append(&mut db, &key(k), &format!("u{round}-{i}"));
                }
            }
            // And a block no write has reached, as the mixes' writes keep
            // reaching: a write into a block the table holds no form for is
            // what has the next fill walk the table, and the walk is where
            // a light form is met.
            m.append(&mut db, &key((100 + round) * 64 + 5), "fresh");
            db.commit().unwrap();
            db.settle().unwrap();
        }
        assert!(
            db.upkeep_counts()[0] > passes,
            "line {line}, burst {burst}: the thread made no pass, so nothing above tested it"
        );
        let converted = db.forms_events()[13] - before;
        if converts {
            assert!(
                converted >= 30,
                "line {line}: the thread converted {converted} light forms of sixty"
            );
        } else {
            assert_eq!(
                converted, 0,
                "line {line}, burst {burst}: a light form converted"
            );
        }
        for b in (0..60u32).step_by(7) {
            m.check_one(
                &db,
                key(b * 64).as_bytes(),
                200,
                &format!("line {line}, burst {burst}: block {b} after the rounds"),
            );
        }
    }
}

/// A settle that converts the form its batch takes to the dense count
/// leaves the fill its walk of the tables (`Options::settle_convert_fills`),
/// as the patch that left a form at the dense count had: the walk is where
/// the fill meets the light forms, and in a store whose written blocks all
/// hold a form nothing else starts one. Sixty blocks take a delta a round
/// for five rounds, light forms past the line and under the dense count,
/// with no walk after the first round's, whose writes landed in blocks with
/// no form; then twelve writes take one block's form past the dense count.
/// With the walk left, the fill converts the light forms behind the settle's
/// one conversion; without it (`supdb-settleconvertquiet`'s shape) the
/// settle converts its one form and every light form stays deltas. The
/// scans read the model's answers each way.
#[test]
fn a_settles_conversion_leaves_the_fill_its_walk() {
    for (name, fills) in [("fills", true), ("quiet", false)] {
        let d = dir(&format!("settle-convert-{name}"));
        let opts = Options {
            seal_bytes: 1 << 26,
            partition_bytes: Some(1 << 20),
            scan_block_cache: true,
            settle_convert_fills: fills,
            // In memory, the controller's FITS: a light form converts
            // only while the gate is at the raw form.
            zpages: supdb::ZPages::Auto,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in 0..32_000u32 {
            m.append(&mut db, &key(k), "p");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        // A scan, so that the commits after it maintain the forms.
        m.check_one(&db, key(0).as_bytes(), 100, "clean");
        let events = db.forms_events()[13];
        for round in 0..5u32 {
            for b in 0..60u32 {
                m.append(&mut db, &key(b * 64 + 2 + round * 9), &format!("u{round}"));
            }
            db.commit().unwrap();
            db.settle().unwrap();
        }
        // The premise: sixty light forms, and nothing has converted one.
        let (_, sparse, copies, _) = db.block_cache_kinds();
        assert!(
            sparse >= 60 && copies == 0,
            "{name}: sixty light forms before the crossing: {sparse} sparse, {copies} copies"
        );
        assert_eq!(
            db.forms_events()[13],
            events,
            "{name}: a form converted before any reached the dense count"
        );
        assert_eq!(db.settle_lean().1, 0, "{name}: a settle converted early");
        let passes = db.upkeep_counts()[0];
        // Twelve more keys of the first block: five deltas and twelve.
        for k in 40..52u32 {
            m.append(&mut db, &key(k), "dense");
        }
        db.commit().unwrap();
        db.settle().unwrap();
        assert!(
            db.upkeep_counts()[0] > passes,
            "{name}: the thread made no pass, so nothing above tested it"
        );
        let by_settle = db.settle_lean().1;
        let from_form = db.forms_events()[13] - events;
        let (_, sparse, copies, _) = db.block_cache_kinds();
        assert_eq!(
            by_settle, 1,
            "{name}: the settle converts the block it grew dense"
        );
        if fills {
            assert!(
                from_form >= 31 && copies >= 31,
                "{name}: the walk converts the light forms: {from_form} conversions, \
                 {copies} copies, {sparse} sparse"
            );
        } else {
            assert_eq!(
                (from_form, copies),
                (1, 1),
                "{name}: no walk, and the light forms stay deltas ({sparse} sparse)"
            );
            assert!(sparse >= 59, "{name}: {sparse} sparse");
        }
        for b in (0..60u32).step_by(7) {
            m.check_one(
                &db,
                key(b * 64).as_bytes(),
                200,
                &format!("{name}: block {b} after the crossing"),
            );
        }
    }
}

/// A manifest publish under the shape before the slots kept the manifest
/// it replaced linked under a spare name, for the segment work's idle tick
/// to unlink; a store a crash left with one is opened as if it were not
/// there, and the open removes it.
#[test]
fn an_open_sweeps_a_manifest_spare_a_crash_left() {
    let d = dir("manifest-spare");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 10),
        // A store in one file keeps no such manifest (`Options::one_file`).
        ..common::files(common::options())
    };
    let spares = |d: &std::path::Path| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("manifest.prev-"))
            .collect();
        v.sort();
        v
    };
    {
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for k in 0..2000u32 {
            db.append(format!("key-{k:05}").as_bytes(), b"v1");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        drop(db);
    }
    std::fs::write(d.join("manifest.prev-77"), b"stale").unwrap();
    assert_eq!(spares(&d).len(), 1, "premise: the spare is there");
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(
        spares(&d),
        Vec::<String>::new(),
        "an open sweeps the spares a crash would leave"
    );
    let r = db.reader().unwrap();
    let mut n = 0usize;
    r.scan(
        b"key-00000",
        5000,
        kv(&mut |_k, v| {
            assert_eq!(v, b"v1");
            n += 1;
        }),
    )
    .unwrap();
    assert_eq!(n, 2000, "the store reads as published");
}

/// A publish writes one of two slots, each stamped a sequence past the
/// last, and never a temp name: one fsync, no rename, no directory fsync.
/// The slot it writes is never the one holding the newest manifest known
/// durable, so at rest the two slots hold the newest manifest and one
/// before it, and the next publish writes over the older. The open takes
/// the newest valid slot, so a slot a crash tore mid-write is the one it
/// ignores and the slot before it is the store, and the torn slot is the
/// one the reopened store writes over first. A store from before the
/// slots -- one `manifest` with no sequence -- opens as a sequence of zero
/// and gets its second slot at that open, so no publish after it ever
/// creates a directory entry.
#[test]
fn a_manifest_publish_spares_the_newest_durable_slot_and_the_open_takes_the_newest_valid() {
    let d = dir("manifest-slots");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 10),
        ..common::options()
    };
    let key = |k: u32| format!("key-{k:05}");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    assert!(
        d.join("manifest").is_file() && d.join("manifest.alt").is_file(),
        "both slots from birth"
    );
    assert_eq!(
        manifest_seq_of(&manifest_bytes(&d)),
        Some(0),
        "the birth manifest"
    );
    for k in 0..2000u32 {
        db.append(key(k).as_bytes(), b"v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let (slot_a, bytes_a) = newest_manifest(&d);
    let seq_a = manifest_seq_of(&bytes_a).unwrap();
    assert!(seq_a >= 1, "the flush published: {seq_a}");
    assert_eq!(db.manifest_seq(), seq_a, "the store's count is the slot's");
    // The slot that does not hold the newest: the one the next publish
    // writes, holding a manifest before it.
    let other = if slot_a.ends_with(MANIFEST_SLOTS[0]) {
        d.join(MANIFEST_SLOTS[1])
    } else {
        d.join(MANIFEST_SLOTS[0])
    };
    let other_seq = manifest_seq_of(&std::fs::read(&other).unwrap());
    assert!(
        other_seq.is_some_and(|s| s < seq_a),
        "the other slot holds a manifest before the newest: {other_seq:?} beside {seq_a}"
    );
    assert!(!d.join("manifest.tmp").exists(), "no temp name under slots");
    // The window a publish torn by a crash leaves: the slot of the next
    // sequence holds a manifest whose checksum fails, and the slot before
    // it is the store, every file it names in place since a landing
    // retires nothing until its publish has returned. Staged by hand on
    // the store as the flush left it; the torn publish's own files, had
    // it any, would be swept as unnamed, which the merge-window test holds.
    // (A real second publish torn after the fact names files the publish
    // retired, which is a different store from the window's.)
    let mut torn = bytes_a.clone();
    torn[9..17].copy_from_slice(&(seq_a + 1).to_le_bytes());
    std::fs::write(&other, &torn).unwrap();
    drop(db);
    let db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(
        db.manifest_seq(),
        seq_a,
        "the slot before the torn one is the store"
    );
    assert_eq!(read_vec(&db, key(7).as_bytes()), vec![b"v0".to_vec()]);
    drop(db);
    // Both torn: refused, as a torn single manifest was.
    let mut torn_a = bytes_a.clone();
    let last = torn_a.len() - 1;
    torn_a[last] ^= 0xFF;
    std::fs::write(&slot_a, &torn_a).unwrap();
    assert!(
        Db::open(&d, opts.clone()).is_err(),
        "no valid slot is a torn store"
    );
    // The store restored: each publish past the last, into the slot that
    // does not hold the newest manifest known durable, and the torn slot
    // the first one written over. Every slot write is watched, with the
    // sequence each slot file's last returned fdatasync covered.
    std::fs::write(&slot_a, &bytes_a).unwrap();
    let mut db = Db::open(&d, opts.clone()).unwrap();
    type Seen = std::sync::Arc<std::sync::Mutex<Vec<supdb::db::SlotWrite>>>;
    let seen: Seen = Default::default();
    let watch: supdb::db::SlotWatch = {
        let seen = seen.clone();
        std::sync::Arc::new(move |w: &supdb::db::SlotWrite| {
            seen.lock().unwrap_or_else(|e| e.into_inner()).push(*w);
        })
    };
    db.watch_slot_writes(Some(watch));
    for k in 0..2000u32 {
        db.put(key(k).as_bytes(), b"v1");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let (slot_b, bytes_b) = newest_manifest(&d);
    let seq_b = manifest_seq_of(&bytes_b).unwrap();
    assert!(
        seq_b > seq_a,
        "every publish moves the sequence: {seq_b} after {seq_a}"
    );
    assert_eq!(db.manifest_seq(), seq_b);
    assert_ne!(
        std::fs::read(&other).unwrap(),
        torn,
        "the torn slot, not the store's, is the one written over"
    );
    let other_b = if slot_b.ends_with(MANIFEST_SLOTS[0]) {
        d.join(MANIFEST_SLOTS[1])
    } else {
        d.join(MANIFEST_SLOTS[0])
    };
    let other_seq = manifest_seq_of(&std::fs::read(&other_b).unwrap()).unwrap();
    db.watch_slot_writes(None);
    let writes = seen.lock().unwrap().clone();
    let last = writes.last().expect("the round published");
    assert_eq!(
        (last.seq, MANIFEST_SLOTS[last.slot]),
        (seq_b, slot_b.file_name().unwrap().to_str().unwrap()),
        "the last slot write is the newest slot's"
    );
    for w in &writes {
        assert!(
            w.synced[1 - w.slot] >= w.synced[w.slot],
            "a publish wrote over the slot holding the newest manifest known durable: {w:?}"
        );
    }
    assert_eq!(
        other_seq,
        last.synced[1 - last.slot],
        "the slot the last publish did not write holds the newest manifest known durable \
         when it was written: {other_seq} beside {seq_b}, {last:?}"
    );
    assert_eq!(read_vec(&db, key(7).as_bytes()), vec![b"v1".to_vec()]);
    drop(db);
    let db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(db.manifest_seq(), seq_b, "the open takes the newest");
    assert_eq!(read_vec(&db, key(7).as_bytes()), vec![b"v1".to_vec()]);
    drop(db);
    // A store from before the slots: one manifest, version 1, no sequence.
    // Its one write goes through the WAL -- a key above the store's
    // greatest opens a direct run otherwise, whose temp file the open
    // recovers and publishes, a sequence of its own.
    let d2 = dir("manifest-slots-v1");
    let opts = Options {
        direct_ingest: false,
        ..opts
    };
    let mut db = Db::create(&d2, opts.clone()).unwrap();
    db.append(b"only", b"walled");
    db.commit().unwrap();
    drop(db);
    let body: Vec<u8> = [0u64.to_le_bytes().as_slice(), 0u32.to_le_bytes().as_slice()].concat();
    let mut v1 = b"SUPDBMAN\x01".to_vec();
    v1.extend_from_slice(&(body.len() as u32).to_le_bytes());
    v1.extend_from_slice(&crc32c(&body).to_le_bytes());
    v1.extend_from_slice(&body);
    std::fs::write(d2.join("manifest"), &v1).unwrap();
    std::fs::remove_file(d2.join("manifest.alt")).unwrap();
    let mut db = Db::open(&d2, opts).unwrap();
    // A version-1 manifest is sequence zero, and a store from before the
    // pending flags has both slots rewritten in this version at the open,
    // the newer sequence first: one publish past the zero it read.
    assert_eq!(
        db.manifest_seq(),
        1,
        "a version-1 manifest is sequence zero, rewritten one on"
    );
    assert_eq!(
        read_vec(&db, b"only"),
        vec![b"walled".to_vec()],
        "the WAL replayed"
    );
    assert!(
        d2.join("manifest.alt").is_file(),
        "the open made the second slot"
    );
    for slot in MANIFEST_SLOTS {
        assert_eq!(
            std::fs::read(d2.join(slot)).unwrap()[8],
            4,
            "{slot} rewritten in this version at the open"
        );
    }
    for k in 0..2000u32 {
        db.append(key(k).as_bytes(), b"v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.manifest_seq() >= 1);
    assert!(!d2.join("manifest.tmp").exists());
    let (_, newest) = newest_manifest(&d2);
    assert_eq!(manifest_seq_of(&newest), Some(db.manifest_seq()));
}

/// CRC-32C over `data`, bitwise, for a test to make a manifest by hand.
fn crc32c(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[test]
fn a_write_settles_into_the_block_it_lands_in() {
    let d = dir("settle-in-place");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 10),
        scan_block_cache: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in (0..1200).step_by(3) {
        m.append(&mut db, &key(k), &format!("p{k}"));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    assert_eq!(db.levels(), (1, 0), "one partition of several blocks");
    m.check(&db, "the partition, walked in bulk");
    // The first write: the partition is no longer clean throughout, and
    // the scans after it build every block, this one sparse from sources.
    m.append(&mut db, &key(301), "new");
    db.commit().unwrap();
    m.check(&db, "a new key in a partition that was clean throughout");
    // A clean block becomes sparse: a new key between two partition keys.
    m.append(&mut db, &key(1001), "new in a clean block");
    db.commit().unwrap();
    m.check(&db, "a new key settled into a clean block");
    // The same block, sparse now: an update of a partition key beside it,
    // one entry standing for the partition's record and the new value.
    m.delete(&mut db, &key(303));
    m.append(&mut db, &key(303), "updated");
    db.commit().unwrap();
    m.check(&db, "a partition key updated in a sparse block");
    // A clean block elsewhere, its first write an update of a partition
    // key: sparse now with one entry standing for the partition's record.
    m.delete(&mut db, &key(900));
    m.append(&mut db, &key(900), "updated clean");
    db.commit().unwrap();
    m.check(&db, "a partition key updated in a clean block");
    // A block made dense enough to be a copy: twenty new keys in it, then
    // the copy patched with a new key, an update and a delete.
    for k in (600..660).step_by(3) {
        m.append(&mut db, &key(k + 1), "dense");
    }
    db.commit().unwrap();
    let mut sink = 0usize;
    db.scan(key(600).as_bytes(), 40, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    assert!(sink > 0);
    m.append(&mut db, &key(632), "inserted");
    m.delete(&mut db, &key(612));
    m.append(&mut db, &key(612), "updated");
    m.delete(&mut db, &key(615));
    db.commit().unwrap();
    m.check(
        &db,
        "a copy patched: a key inserted, one updated, one deleted",
    );
    // Reads and scans after a reopen see the same store: the cache held
    // nothing the WAL did not.
    drop(db);
    let db = Db::open(
        &d,
        Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(64 << 10),
            scan_block_cache: true,
            ..common::options()
        },
    )
    .unwrap();
    m.check(&db, "reopened");
}

/// A builder ahead of the reader: at the writer's first scan over a
/// state, and again at a commit once the memtable has grown by an eighth
/// since, the blocks a piece or an unsealed key overlays are built on a
/// thread from the partitions, the pieces and the memtables as of the
/// last commit, and installed at the store's next scan with the keys
/// written since that commit spliced in. A scan starts it, `settle`
/// waits for it, and the scan after finds every block of every partition
/// built; the model holds the installed forms to the merge, with keys
/// written after the builder's commit that only the store knew, and with
/// the store reopened between, so the second builder's forms are the
/// ones installed and the memtable it built from is the one the log
/// replayed and then grew.
#[test]
fn a_builder_ahead_of_the_reader_fills_the_cache() {
    let d = dir("build-ahead");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: true,
        scan_cache_ahead_min_blocks: 0,
        // The builder at the state's first scan: one scan here stands for
        // a state that is being scanned.
        ahead_in_core_scans_div: 0,
        // In memory, the controller's FITS: the forced form's gate reads
        // as out of core, where the builder waits for a state scanned
        // many times (`Options::ahead_out_of_core_scans`).
        zpages: supdb::ZPages::Auto,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in (0..1200).step_by(3) {
        m.append(&mut db, &key(k), &format!("p{k}"));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    let parts = db.levels().0;
    assert!(parts > 1);
    // A piece over every range: every loaded key updated once and sealed;
    // `settle` waits for the builder the join started.
    for k in (0..1200).step_by(3) {
        m.append(&mut db, &key(k), "r1");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels().1, parts, "a piece over every range");
    // The first scan over the published state starts the builder, over
    // the memtable as of the last commit; the keys written after it are
    // the builder's to lack and the install's to splice.
    let mut sink = 0usize;
    db.scan(key(0).as_bytes(), 3, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.settle().unwrap();
    for k in (1..1200).step_by(50) {
        m.append(&mut db, &key(k), "live");
    }
    db.commit().unwrap();
    db.scan(key(0).as_bytes(), 3, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let (blocks, _) = db.block_cache_size();
    assert!(
        blocks >= parts,
        "every partition's blocks built ahead: {blocks} blocks over {parts} partitions after one scan of three"
    );
    m.check(
        &db,
        "installed forms with the keys since the builder's commit spliced in",
    );
    // More writes settle into the installed forms as into any built block.
    for k in (2..1200).step_by(70) {
        m.append(&mut db, &key(k), "later");
    }
    m.delete(&mut db, &key(600));
    db.commit().unwrap();
    m.check(&db, "writes settled into installed forms");
    // Reopened: the cache is empty, the memtable is the log's replay, and
    // the builder is gone. A scan starts one; a commit of more than a
    // thousand writes, an eighth of the memtable and more, starts another
    // over the memtable as of that commit, dropping the first's forms;
    // `settle` waits for it, with its forms held for the next scan.
    drop(db);
    let mut db = Db::open(
        &d,
        Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(2 << 10),
            l0_trigger: 64,
            scan_block_cache: true,
            scan_cache_ahead: true,
            scan_cache_ahead_min_blocks: 0,
            ..common::options()
        },
    )
    .unwrap();
    db.scan(key(0).as_bytes(), 3, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let between = |k: u32| format!("key-{k:05}x");
    for k in 0..1100 {
        m.append(&mut db, &between(k), "m");
    }
    for k in (0..1200).step_by(9) {
        m.append(&mut db, &key(k), "m2");
    }
    m.delete(&mut db, &key(300));
    db.commit().unwrap();
    db.settle().unwrap();
    // Written after the builder's commit: keys its forms lack, that the
    // install splices in, among them a key it built and one it never saw.
    for k in (5..1200).step_by(40) {
        m.append(&mut db, &key(k), "since");
    }
    m.append(&mut db, &between(1100), "since");
    m.delete(&mut db, &key(9));
    m.delete(&mut db, &between(7));
    db.commit().unwrap();
    db.scan(key(0).as_bytes(), 3, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let (blocks, _) = db.block_cache_size();
    assert!(
        blocks >= parts,
        "every partition's blocks built ahead from the memtable: {blocks} blocks over {parts} partitions after one scan of three"
    );
    m.check(
        &db,
        "forms built from the memtable, with the keys since the builder's commit spliced in",
    );
    for k in (3..1200).step_by(90) {
        m.append(&mut db, &key(k), "later2");
    }
    db.commit().unwrap();
    m.check(&db, "writes settled into the second builder's forms");
    std::hint::black_box(sink);
}

/// A key updated in every seal is in every piece over its range, and it
/// is one key above the partition: a block whose every key sits in
/// sixteen pieces holds a block's worth, not sixteen, and is built rather
/// than walked as a merge of seventeen sources on every scan through it.
/// A block with three hundred keys past the end in one source is wide
/// still.
#[test]
fn a_key_held_by_many_pieces_counts_once_toward_a_wide_block() {
    let d = dir("overlay-pieces");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        // The premise is sixteen pieces over every range, so none merge.
        // What is counted is the wide form: the block stays wide.
        forms_copy_hot_wide: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in (0..600).step_by(3) {
        m.append(&mut db, &key(k), &format!("p{k}"));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    let parts = db.levels().0;
    assert!(parts > 1);
    // Every loaded key again in each of sixteen seals, each joined:
    // sixteen pieces over every range, each holding every key of every
    // block, and the blocks here hold about twenty keys, so summed once
    // per piece every block would be over the wide threshold.
    for round in 0..16 {
        for k in (0..600).step_by(3) {
            m.append(&mut db, &key(k), &format!("r{round}"));
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
    }
    assert_eq!(db.levels().1, 16 * parts, "sixteen pieces over every range");
    m.check(&db, "every key in eight pieces");
    held(&db, 0);
    assert_eq!(
        db.block_cache_wide(),
        0,
        "a key in sixteen pieces counted once per piece"
    );
    // Three hundred keys past the end, filed under the last block from
    // the live memtable alone: one source, and the block is wide.
    for k in 0..300 {
        m.append(&mut db, &format!("key-00600x{k:03}"), "tail");
    }
    m.check(&db, "three hundred keys past the end in one source");
    held(&db, 0);
    assert_eq!(db.block_cache_wide(), 1, "the tail's block is wide");
}

/// A wide block's walk takes at most a scan's limit of the overlay's keys,
/// and the window that merges its sources for the scan stops there; a key
/// one source holds is emitted without the tombstone search. Held to the
/// model, over a block whose keys past the end sit in four pieces
/// interleaved key by key, every seventh in two pieces, every eleventh
/// deleted in another, and the live memtable over some of them and between
/// them.
#[test]
fn a_wide_blocks_window_stops_at_the_scans_limit() {
    let d = dir("wide-window");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        // Four pieces over the last range, none merged.
        // The window is what is tested: the block stays wide.
        forms_copy_hot_wide: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in (0..600).step_by(3) {
        m.append(&mut db, &key(k), &format!("p{k}"));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    let tail = |k: u32| format!("key-00600x{k:04}");
    for round in 0..4u32 {
        for k in 0..1280u32 {
            if k % 4 == round || (k % 7 == 0 && (k + 1) % 4 == round) {
                m.append(&mut db, &tail(k), &format!("r{round}"));
            }
            if k % 11 == 0 && (k + 2) % 4 == round {
                m.delete(&mut db, &tail(k));
            }
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
    }
    assert!(db.levels().1 >= 4, "the tail's four pieces stand");
    for k in (0..1280u32).step_by(5) {
        m.append(&mut db, &tail(k), "live");
    }
    for k in (0..1280u32).step_by(13) {
        m.append(&mut db, &format!("{}+", tail(k)), "live-new");
    }
    m.delete(&mut db, &tail(40));
    db.commit().unwrap();
    let state = "pieces and the live table past the end";
    m.check(&db, state);
    held(&db, 0);
    assert!(
        db.block_cache_wide() > 0,
        "{state}: the tail's block is wide"
    );
    // That table frozen and held, and a live one over it and between
    // its keys: the window's memtable sources are a base and the live
    // run, a key in both folded from both, a live tombstone over a
    // frozen key.
    db.hold_seal_landing(true);
    db.seal().unwrap();
    for k in (0..1280u32).step_by(10) {
        m.append(&mut db, &tail(k), "over-frozen");
    }
    for k in (3..1280u32).step_by(17) {
        m.append(&mut db, &format!("{}-", tail(k)), "live-between");
    }
    m.delete(&mut db, &tail(65));
    db.commit().unwrap();
    assert!(db.in_flight().0, "the seal is held");
    let state = "a frozen table and a live one past the end";
    m.check(&db, state);
    held(&db, 0);
    db.hold_seal_landing(false);
    db.settle().unwrap();
    m.check(&db, &format!("{state}, landed"));
    held(&db, 0);
}

/// A scan's window over a block takes its limit of keys from each source,
/// which held enough while every key counted; a run of keys a delete left
/// no value of counts nothing, so the walk stops at the window's last key
/// and the scan resumes above it (`Overlay::cut`) until it has its limit.
/// Held over a wide block's window, with a run of keys past the
/// partitions' end appended and deleted in the live table and scans of a
/// few from inside it, each a page at a time beside it.
#[test]
fn a_scan_resumes_past_a_window_of_keys_with_no_value() {
    {
        let shape = "wide";
        let d = dir("window-resume");
        let opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(2 << 10),
            l0_trigger: 64,
            scan_block_cache: true,
            forms_copy_hot_wide: false,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        for k in (0..600u32).step_by(3) {
            m.append(&mut db, &format!("key-{k:05}"), &format!("p{k}"));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        let tail = |k: u32| format!("key-00600x{k:04}");
        for k in 0..1280u32 {
            m.append(&mut db, &tail(k), "tail");
        }
        // Forty keys appended and deleted, between and among the rest.
        for k in 100..140u32 {
            m.delete(&mut db, &tail(k));
        }
        db.commit().unwrap();
        let before = db.window_resumes();
        for from in [tail(98), tail(100), tail(120)] {
            for limit in [1usize, 3, 5] {
                m.check_one(&db, from.as_bytes(), limit, shape);
            }
        }
        assert!(
            db.window_resumes() > before,
            "{shape}: a walk stopped at a cut window and the scan resumed"
        );
        m.check(&db, shape);
        for page in [1, 4] {
            m.check_pages(&db, page, shape);
        }
        held(&db, 0);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A scan through a handle that resumes past a cut window counts as one
/// scan in the handle's looks at the canonical forms, and takes back of the
/// walk it made again exactly what that walk counted: with the forms'
/// position moved to the handle's own between a walk and its take-back
/// (`Reader::move_forms_at_resume`) -- the walk read the forms not current
/// and counted no hit, and a take-back that read the position again would
/// take one back from none and wrap the count -- the hits never pass the
/// tries, and the tries are the scans made.
#[test]
fn a_resumed_scan_takes_back_what_its_walk_counted_and_no_more() {
    let d = dir("window-resume-counts");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        forms_copy_hot_wide: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in (0..600u32).step_by(3) {
        db.append(format!("key-{k:05}").as_bytes(), b"p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let tail = |k: u32| format!("key-00600x{k:04}");
    for k in 0..1280u32 {
        db.append(tail(k).as_bytes(), b"tail");
    }
    for k in 100..140u32 {
        db.delete(tail(k).as_bytes());
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    let (tried0, hit0) = db.canonical_tries();
    let resumes0 = r.window_resumes();
    r.move_forms_at_resume(true);
    let mut scans = 0u64;
    for from in [tail(98), tail(100), tail(120)] {
        for limit in [1usize, 3, 5] {
            let mut keys = 0usize;
            let mut last: Vec<u8> = Vec::new();
            let n = r
                .scan(
                    from.as_bytes(),
                    limit,
                    kv(&mut |k, _| {
                        if last.as_slice() != k {
                            keys += 1;
                            last = k.to_vec();
                        }
                    }),
                )
                .unwrap();
            assert_eq!((n, keys), (limit, limit), "from {from} limit {limit}");
            scans += 1;
        }
    }
    r.move_forms_at_resume(false);
    assert!(
        r.window_resumes() > resumes0,
        "premise: a walk through the handle stopped at a cut window and resumed"
    );
    let (tried, hit) = db.canonical_tries();
    assert_eq!(tried - tried0, scans, "one look at the forms a scan");
    assert!(
        hit >= hit0 && hit - hit0 <= tried - tried0,
        "the hits within the tries: {} of {}",
        hit.wrapping_sub(hit0),
        tried - tried0
    );
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A block wide by its count of keys past the end is copied once its walks
/// have paid for the copy, and the copy stands past the wide bound: the
/// inserts after it are appended to it, a delete and an update of keys in it
/// are spliced in, and every scan answers what the model holds
/// (`Options::forms_copy_hot_wide`). Without the option the block stays
/// wide. The copy is bought when its walks have paid for it: the block's
/// eight records and the six hundred keys past the end are 608 entries,
/// and walks of fifty pay for them by the fourteenth.
#[test]
fn a_hot_wide_block_is_copied_and_kept_past_the_bound() {
    for on in [true, false] {
        let d = dir(&format!("hot-wide-{on}"));
        let opts = Options {
            seal_bytes: 1 << 26,
            partition_bytes: Some(2 << 10),
            scan_block_cache: true,
            forms_copy_hot_wide: on,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in (0..600).step_by(3) {
            m.append(&mut db, &key(k), &format!("p{k}"));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        let tail = |k: u32| format!("key-00600x{k:04}");
        // An update first, as the mixes' batches have, so the inserts past
        // the end go to the hash table and open no direct run.
        m.append(&mut db, &key(3), "u");
        for k in 0..600u32 {
            m.append(&mut db, &tail(k), "t");
        }
        db.commit().unwrap();
        let state = format!("hot wide {on}");
        // Six hundred keys past the end and the block's eight records: the
        // copy pays at the fourteenth walk of fifty.
        for i in 0..14u32 {
            m.check_one(&db, tail(i * 37).as_bytes(), 50, &state);
        }
        let (_, recopies, _) = db.build_kinds();
        if on {
            assert_eq!(recopies, 1, "{state}: the tail's block copied once");
            assert_eq!(db.block_cache_wide(), 0, "{state}: and no longer wide");
        } else {
            assert_eq!(recopies, 0, "{state}: never copied");
            assert_eq!(db.block_cache_wide(), 1, "{state}: and wide");
        }
        // Inserts past the end, a delete and an update in the copy, filed
        // by the settle after a scan.
        m.append(&mut db, &key(6), "u2");
        for k in 600..900u32 {
            m.append(&mut db, &tail(k), "t2");
        }
        m.delete(&mut db, &tail(5));
        m.append(&mut db, &tail(77), "updated");
        db.commit().unwrap();
        for i in 0..12u32 {
            m.check_one(
                &db,
                tail(i * 61).as_bytes(),
                1 + (i as usize * 11) % 90,
                &state,
            );
        }
        m.check(&db, &format!("{state}, after the inserts"));
        held(&db, 0);
        let (_, recopies, _) = db.build_kinds();
        if on {
            assert_eq!(recopies, 1, "{state}: the copy stood across the inserts");
            assert_eq!(db.block_cache_wide(), 0, "{state}: and is a copy still");
        } else {
            assert_eq!(db.block_cache_wide(), 1, "{state}: still wide");
        }
    }
}

/// A hot wide block's copy is bought once the keys its earlier walks
/// merged reach the entries the copy will merge, every source's run over
/// the block and its records (`Reader::wide_copy_pays`): six
/// hundred keys past the end and the block's eight records are 608
/// entries, a scan of fifty from the tail merges fifty, and the fourteenth
/// walk copies -- the keys all in the live table, or half of them in a
/// frozen table under it.
#[test]
fn a_hot_wide_blocks_copy_is_bought_once_its_walks_have_paid() {
    for frozen in [false, true] {
        let d = dir(&format!("wide-priced-{frozen}"));
        let opts = Options {
            seal_bytes: 1 << 26,
            partition_bytes: Some(2 << 10),
            scan_block_cache: true,
            ..common::options()
        };
        assert!(opts.forms_copy_hot_wide);
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in (0..600).step_by(3) {
            m.append(&mut db, &key(k), &format!("p{k}"));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        let tail = |k: u32| format!("key-00600x{k:04}");
        // An update first in each table, so the inserts past the end go to
        // the hash table and open no direct run.
        m.append(&mut db, &key(3), "u");
        let split = if frozen { 300 } else { 600 };
        for k in 0..split {
            m.append(&mut db, &tail(k), "t");
        }
        db.commit().unwrap();
        if frozen {
            db.hold_seal_landing(true);
            db.seal().unwrap();
            assert_eq!(db.frozen_tables(), 1, "the frozen table");
            m.append(&mut db, &key(6), "u");
            for k in split..600 {
                m.append(&mut db, &tail(k), "t");
            }
            db.commit().unwrap();
        }
        let state = format!("priced, frozen {frozen}");
        let copies_at = 14;
        for walk in 1..=copies_at {
            let (_, recopies, _) = db.build_kinds();
            assert_eq!(recopies, 0, "{state}: no copy before walk {walk}");
            if walk > 1 {
                assert_eq!(db.block_cache_wide(), 1, "{state}: wide before walk {walk}");
            }
            m.check_one(&db, tail(walk * 7).as_bytes(), 50, &state);
        }
        let (_, recopies, _) = db.build_kinds();
        assert_eq!(recopies, 1, "{state}: copied at walk {copies_at}");
        assert_eq!(db.block_cache_wide(), 0, "{state}: and no longer wide");
        assert_eq!(
            db.wide_walks(),
            u64::from(copies_at) - 1,
            "{state}: the walks before the copy"
        );
        m.check(&db, &format!("{state}, after the copy"));
        if frozen {
            db.hold_seal_landing(false);
            db.settle().unwrap();
        }
        held(&db, 0);
    }
}

/// A read consults the level-0 pieces over its key, found by their
/// fences: every piece while one spans the ranges, and once every piece
/// is aligned to a partition, the run over the key's range alone, oldest
/// first after the partition and before the memtables. Keys in the first
/// range, middle ones and the last, through the values and the count,
/// with a tombstone sealed into a piece cutting the sources below it.
#[test]
fn a_read_consults_the_pieces_over_its_range() {
    let d = dir("read-route");
    // The spanning piece needs the first partitioning to happen under a
    // seal; on the direct path the first seal is already a partition.
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(1 << 10),
        l0_trigger: 5,
        ..wal_arm()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let key = |k: u32| format!("key-{k:05}");
    let val = |v: &str| format!("{v:<16}");
    let write = |db: &mut Db, v: &str| {
        for k in (0..600).step_by(3) {
            db.append(key(k).as_bytes(), val(v).as_bytes());
        }
        db.commit().unwrap();
    };
    let read = |db: &Db, k: u32| -> (Vec<String>, u64, u64) {
        let mut got = Vec::new();
        let n = db
            .read_all(
                key(k).as_bytes(),
                vf(&mut |v| got.push(String::from_utf8(v.to_vec()).unwrap())),
            )
            .unwrap();
        (got, n, db.count(key(k).as_bytes()).unwrap())
    };
    let want = |tags: &[&str]| tags.iter().map(|t| val(t)).collect::<Vec<_>>();
    let probe = [0, 3, 297, 300, 303, 594, 597];
    // Five seals reach the trigger, which starts the first partitioning;
    // the sixth is cut with no fence to split at, so it spans every range
    // the partitioning makes, and a read anywhere must consult it. The
    // partitioning is held at its start, its plan made over the five,
    // until the sixth seal has landed: a writer off its core before its
    // sixth seal met the partitions made, and the seal was split at their
    // fences into a piece a range.
    db.hold_merge_start(true);
    for round in 0..6 {
        write(&mut db, &format!("s{round}"));
        db.seal().unwrap();
    }
    wait_for("the sixth seal landed beside the partitioning held", || {
        db.merges_in_flight() == 1 && !db.in_flight().0 && db.levels() == (0, 6)
    });
    db.hold_merge_start(false);
    db.settle().unwrap();
    let (parts, l0) = db.levels();
    assert!(
        parts >= 3 && l0 == 1,
        "partitions with one piece spanning them, got {parts} and {l0}"
    );
    assert!(!db.pieces_aligned());
    for k in probe {
        let (got, n, c) = read(&db, k);
        assert_eq!(got, want(&["s0", "s1", "s2", "s3", "s4", "s5"]), "key {k}");
        assert_eq!((n, c), (6, 6), "key {k}");
    }
    // A scan across the same store: the merge over the partitions and
    // the spanning piece, on both scan paths, must carry the piece's
    // values for keys in every range.
    for from in [0, 297, 591] {
        let mut got: Vec<(String, String)> = Vec::new();
        let n = db
            .scan(
                key(from).as_bytes(),
                3,
                kv(&mut |k, v| {
                    got.push((
                        String::from_utf8(k.to_vec()).unwrap(),
                        String::from_utf8(v.to_vec()).unwrap(),
                    ))
                }),
            )
            .unwrap();
        assert_eq!(n, 3, "scan from {from}");
        let mut want_all: Vec<(String, String)> = Vec::new();
        for k in [from, from + 3, from + 6] {
            for t in ["s0", "s1", "s2", "s3", "s4", "s5"] {
                want_all.push((key(k), val(t)));
            }
        }
        assert_eq!(got, want_all, "scan from {from} over the spanning piece");
    }
    // Merged, then two seals split at the fences and joined: two aligned
    // pieces over every range, a frozen memtable under a seal not joined,
    // and live writes over all of it.
    db.flush().unwrap();
    let parts = db.levels().0;
    for round in 0..2 {
        write(&mut db, &format!("a{round}"));
        db.seal().unwrap();
        db.settle().unwrap();
    }
    assert_eq!(db.levels(), (parts, 2 * parts));
    assert!(db.pieces_aligned());
    write(&mut db, "f");
    // The seal's landing held while the reads count the frozen table
    // among their sources: the segment work, on a thread of its own,
    // lands a finished seal itself.
    db.hold_seal_landing(true);
    db.seal().unwrap();
    assert_eq!(
        (db.frozen_tables(), db.in_flight().0),
        (1, true),
        "the held seal's frozen table stands"
    );
    for k in (0..600).step_by(3) {
        db.append(key(k).as_bytes(), val("l").as_bytes());
    }
    let all = ["s0", "s1", "s2", "s3", "s4", "s5", "a0", "a1", "f", "l"];
    for k in probe {
        let (got, n, c) = read(&db, k);
        assert_eq!(got, want(&all), "key {k} over aligned pieces");
        assert_eq!((n, c), (10, 10), "key {k}");
    }
    assert_eq!(
        (db.frozen_tables(), db.in_flight().0),
        (1, true),
        "the reads over aligned pieces: the held seal's frozen table stands"
    );
    // Tombstones: live first, then sealed with the live values into a
    // third piece over every range, where a read of a deleted key finds
    // the tombstone and skips every source below it, and a read of its
    // neighbour finds everything, the live value now in that piece.
    db.delete(key(3).as_bytes());
    db.delete(key(300).as_bytes());
    for k in [3, 300] {
        let (got, n, c) = read(&db, k);
        assert!(got.is_empty() && n == 0 && c == 0, "key {k} deleted live");
    }
    db.hold_seal_landing(false);
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(db.pieces_aligned());
    assert!(
        db.levels().1 > 3 * parts,
        "the tombstones' seal made pieces"
    );
    for k in [3, 300] {
        let (got, n, c) = read(&db, k);
        assert!(
            got.is_empty() && n == 0 && c == 0,
            "key {k} deleted in a piece"
        );
    }
    for k in [0, 297, 303, 597] {
        let (got, n, c) = read(&db, k);
        assert_eq!(got, want(&all), "key {k} beside a deleted one");
        assert_eq!((n, c), (10, 10), "key {k}");
    }
}

/// A scan builds its snapshot of the unsealed keys naming the live
/// memtable's slots; a seal replaces that memtable with an empty one,
/// and the inserts after it rehash the new table at a few hundred keys,
/// renumbering every slot the snapshot names through a map the size of
/// the new table. The snapshot must not outlive the memtable it names:
/// thousands of keys in the old one, so their slots run past the new
/// map, then a seal, then enough inserts to rehash before any scan.
#[test]
fn a_seal_drops_the_scan_snapshot_before_the_next_rehash() {
    let d = dir("seal-snapshot");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 10),
        scan_block_cache: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    for k in 0..2100 {
        m.append(&mut db, &format!("key-{k:05}"), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    assert!(db.levels().0 > 1);
    // Written high to low: an ordered batch over an empty memtable would
    // go straight to a segment, and this test is about the memtable's seal.
    for k in (0..2100).rev() {
        m.append(&mut db, &format!("live-{k:05}"), "l");
    }
    db.commit().unwrap();
    m.check(&db, "a snapshot over thousands of live keys");
    // The seal's landing held while the inserts rehash the table it left:
    // the segment work, on a thread of its own, lands a finished seal
    // itself.
    let standing = |db: &Db, at: &str| {
        assert_eq!(
            (db.frozen_tables(), db.in_flight().0),
            (1, true),
            "{at}: the held seal's frozen table stands"
        );
    };
    db.hold_seal_landing(true);
    db.seal().unwrap();
    standing(&db, "the seal");
    for k in 0..600 {
        m.append(&mut db, &format!("new-{k:05}"), "n");
    }
    m.check(&db, "inserts past a rehash of the memtable the seal made");
    standing(&db, "inserts past a rehash of the memtable the seal made");
    db.hold_seal_landing(false);
    db.settle().unwrap();
    m.check(&db, "the seal joined");
}

/// A seal's piece landed readable, with its keys above the last
/// partition's last key, before the writer looks at its log again, and
/// then a key above the store's greatest opens a direct run: the writer's
/// switch to the ordered table is its own publish and carries its tables,
/// and the landing between is not its own. Carried across both, the
/// tables had no bounds for the piece and the snapshot named a frozen
/// table the landing had retired, so every scan through the writer read
/// the last block without a key of the piece, while a point read and a
/// handle found them all. The seal is held between its phases so the
/// piece stays unpromoted for the scans.
#[test]
fn a_direct_run_opened_after_a_landing_the_writer_has_not_seen_keeps_the_piece() {
    for staged in [true, false] {
        let d = dir(&format!("switch-after-landing-{staged}"));
        let opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(64 << 10),
            scan_block_cache: true,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        for k in 0..2100 {
            m.append(&mut db, &format!("key-{k:05}"), "p");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        assert!(db.levels().0 > 1);
        // Written high to low, so the seal is the memtable's and not a
        // direct run's.
        for k in (0..2100).rev() {
            m.append(&mut db, &format!("live-{k:05}"), "l");
        }
        db.commit().unwrap();
        m.check(&db, "a snapshot over thousands of live keys");
        db.hold_seal_durable(true);
        db.seal().unwrap();
        // The landing, with nothing through the writer that reads its log.
        wait_for("the piece's publish", || db.levels().1 == 1);
        assert!(db.in_flight().0, "held: in flight until durable");
        // Ascending and above everything: the first opens a direct run.
        for k in 0..600 {
            m.append(&mut db, &format!("new-{k:05}"), "n");
        }
        if !staged {
            db.commit().unwrap();
        }
        m.check(&db, "a direct run opened after the landing");
        if !staged {
            let r = db.reader().unwrap();
            m.check(&r, "a handle beside it");
        }
        db.hold_seal_durable(false);
        db.commit().unwrap();
        db.settle().unwrap();
        m.check(&db, "the seal durable");
    }
}

/// A scan starts at the first partition that may reach its start, found
/// by a gallop from the front: over enough partitions for the gallop to
/// double past them several times, every scan from every sampled start,
/// on both scan paths, against the model, with unsealed keys in the
/// first range and the last so the start's partition is not always the
/// one the keys are in.
#[test]
fn a_scan_starts_at_the_first_partition_that_reaches_it() {
    for block_cache in [false, true] {
        let d = dir(&format!("scan-start-{block_cache}"));
        let opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(1 << 10),
            scan_block_cache: block_cache,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        for k in 0..3000 {
            m.append(&mut db, &format!("key-{k:05}"), "p");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        assert!(db.levels().0 > 40, "partitions: {}", db.levels().0);
        m.append(&mut db, "key-00001x", "l");
        m.append(&mut db, "key-02999x", "l");
        m.check(
            &db,
            &format!("scans over many partitions, cache {block_cache}"),
        );
    }
}

/// The ordered index's seek brackets its search with a top level of every
/// sixty-fourth head: over a partition of tens of thousands of keys the
/// scans from sampled starts, at keys and between them, must land where
/// the model says on both scan paths, across hundreds of brackets and
/// their edges. Live keys between and past the loaded ones so the seek's
/// answer is laid over, not only read.
#[test]
fn a_seek_brackets_its_search_in_the_top_level() {
    for block_cache in [false, true] {
        let d = dir(&format!("seek-top-{block_cache}"));
        let opts = Options {
            seal_bytes: 8 << 20,
            partition_bytes: Some(64 << 20),
            scan_block_cache: block_cache,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        for k in 0..50_000u32 {
            m.append(&mut db, &format!("key-{:06}", k * 2), "p");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        assert_eq!(db.levels().0, 1, "one partition of fifty thousand keys");
        for k in (1..50_000u32).step_by(997) {
            m.append(&mut db, &format!("key-{:06}", k * 2 - 1), "l");
        }
        m.append(&mut db, "key-100001", "l");
        m.check(
            &db,
            &format!("seeks over a large partition, cache {block_cache}"),
        );
        // Starts exactly on a sample's rank, just below one and just past
        // one, which the check's sampling never lands on: rank r is the
        // loaded key 2r.
        let visited = m.visited();
        for r in (64..50_000usize).step_by(64 * 3) {
            for from in [
                format!("key-{:06}", r * 2),
                format!("key-{:06}", r * 2 - 1),
                format!("key-{:06}", r * 2 + 2),
            ] {
                let want: Vec<(Vec<u8>, Vec<u8>)> = visited
                    .iter()
                    .filter(|k| **k >= from.as_bytes())
                    .take(3)
                    .flat_map(|k| m.vals[*k].iter().map(move |v| (k.to_vec(), v.clone())))
                    .collect();
                let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
                db.scan(
                    from.as_bytes(),
                    3,
                    kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
                )
                .unwrap();
                assert_eq!(got, want, "scan from {from} at a sample's edge");
            }
        }
    }
}

/// Ordered ingest goes straight into a segment: a load of keys in order,
/// batch by batch, leaves the WAL holding nothing but its header, the
/// store readable and scannable throughout against the model, and the
/// segments closing at the partition size as partitions whose fences
/// tile the space. A batch that is not in order under an open segment
/// closes it and goes through the WAL whole, and the store reopens to
/// the same model, so the batch's frames replay and the segment's do not.
#[test]
fn an_ordered_load_goes_straight_into_segments() {
    for block_cache in [false, true] {
        let d = dir(&format!("direct-{block_cache}"));
        // A direct segment closes at the seal threshold and joins whole,
        // so the seal is the small size here and the partition the larger.
        let opts = Options {
            seal_bytes: 32 << 10,
            partition_bytes: Some(256 << 10),
            scan_block_cache: block_cache,
            // The segments as the threshold left them, none merged.
            ..common::options()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:06}");
        let val = |k: u32| format!("value-{k:06}-{:>20}", "");
        for batch in 0..60u32 {
            for k in batch * 100..(batch + 1) * 100 {
                m.append(&mut db, &key(k), &val(k));
            }
            db.commit().unwrap();
            if batch % 30 == 29 {
                m.check(&db, &format!("under the direct segment, batch {batch}"));
            }
        }
        // Nothing but the WAL's eight-byte header.
        let (_, _, written) = db.wal_durable();
        assert!(
            written <= 8 + 16,
            "the WAL took {written} bytes under an ordered load"
        );
        // The segments closed at the seal threshold, and joined as a
        // seal's pieces do: promoted to partitions by rename once their
        // range held enough of them, the rest still pieces over it.
        db.settle().unwrap();
        let (parts, l0) = db.levels();
        assert!(
            parts >= 4 && parts + l0 >= 6,
            "segments as the threshold was crossed: {parts} partitions, {l0} pieces"
        );
        assert!(db.pieces_aligned() || l0 == 0);
        // One more ordered batch, so a segment is open for what follows.
        for k in 10000..10100u32 {
            m.append(&mut db, &key(k), &val(k));
        }
        db.commit().unwrap();
        assert!(db.wal_durable().2 <= 8 + 16);
        let (parts, l0) = db.levels();
        // Not in order: inserts past the end, then an update of a loaded
        // key. The inserts went into the run; at the update the run's
        // committed batches close as a segment and the inserts move to
        // the memtable with the WAL frames they never had, in order, and
        // the batch goes whole through the WAL -- as do the ordered
        // batches after it, since the memtable is no longer empty.
        for k in 10100..10150u32 {
            m.append(&mut db, &key(k), &val(k));
        }
        m.check(&db, "ordered inserts staged in the run");
        m.delete(&mut db, &key(7));
        m.append(&mut db, &key(7), "updated");
        m.check(&db, "a mixed batch staged, the segment closing under it");
        db.commit().unwrap();
        m.check(&db, "a mixed batch under the segment");
        db.settle().unwrap();
        let (parts_after, l0_after) = db.levels();
        assert!(
            parts_after > parts || l0_after > l0,
            "the segment closed and joined: {parts}+{l0} -> {parts_after}+{l0_after}"
        );
        m.check(&db, "the closed segment joined");
        assert!(
            db.wal_durable().2 > 8,
            "the mixed batch went through the WAL"
        );
        let before = db.wal_durable().2;
        for k in 10150..10300u32 {
            m.append(&mut db, &key(k), &val(k));
        }
        db.commit().unwrap();
        assert!(
            db.wal_durable().2 > before,
            "through the WAL, the memtable not empty"
        );
        m.check(&db, "ordered batches after, through the WAL");
        // Reopened: the partitions from the manifest, the mixed batch and
        // what followed from the WAL, the same model.
        drop(db);
        let mut db = Db::open(&d, opts.clone()).unwrap();
        m.check(&db, "reopened");
        db.flush().unwrap();
        m.flushed();
        m.check(&db, "flushed");
        // Empty again after the flush: the next ordered batch goes direct.
        for k in 11000..11100u32 {
            m.append(&mut db, &key(k), &val(k));
        }
        let before = db.wal_durable().2;
        db.commit().unwrap();
        assert_eq!(
            db.wal_durable().2,
            before,
            "direct again over an empty memtable"
        );
        m.check(&db, "direct again");
        db.flush().unwrap();
        m.flushed();
        // A run forming with nothing committed yet, left the same way: the
        // inserts move to the memtable, and there is no segment to close.
        for k in 12000..12050u32 {
            m.append(&mut db, &key(k), &val(k));
        }
        m.delete(&mut db, &key(9));
        db.commit().unwrap();
        m.check(&db, "a forming run left mid-batch");
        drop(db);
        let db = Db::open(&d, opts.clone()).unwrap();
        m.check(&db, "reopened: the moved inserts from the WAL");
        // A close flushes, and the flush's merge reclaims the tombstone.
        db.close().unwrap();
        m.flushed();
        let db = Db::open(&d, opts).unwrap();
        m.check(&db, "reopened after close");
    }
}

/// A direct segment's crash windows, emulated on the file a dropped store
/// leaves: batches after the last commit marker are lost whole, whatever
/// bytes follow it; a marker torn in half loses its batch; and a temp file
/// whose id the manifest already names is a close that published and never
/// unlinked, removed rather than recovered twice.
#[test]
fn a_direct_segment_recovers_to_its_last_commit_marker() {
    let key = |k: u32| format!("key-{k:06}");
    let load = |d: &std::path::Path| -> (Db, ScanModel) {
        let opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(1 << 20),
            ..common::options()
        };
        let mut db = Db::create(d, opts).unwrap();
        let mut m = ScanModel::default();
        for batch in 0..3u32 {
            for k in batch * 100..(batch + 1) * 100 {
                m.append(&mut db, &key(k), "v");
            }
            db.commit().unwrap();
        }
        (db, m)
    };
    let tmp_of = |d: &std::path::Path| d.join("direct-00000000.tmp");
    // Bytes after the last marker: a batch that never committed.
    {
        let d = dir("direct-torn-tail");
        let (db, m) = load(&d);
        db.crash();
        let tmp = tmp_of(&d);
        assert!(tmp.exists(), "the open segment's temp file");
        let mut f = std::fs::OpenOptions::new().append(true).open(&tmp).unwrap();
        std::io::Write::write_all(&mut f, &[0x2a; 777]).unwrap();
        drop(f);
        let db = Db::open(&d, common::options()).unwrap();
        assert!(!tmp.exists(), "recovered and removed");
        m.check(
            &db,
            "three batches, the garbage after the last marker ignored",
        );
    }
    // The last marker torn: its batch is gone whole, the two before stand.
    {
        let d = dir("direct-torn-marker");
        let (db, mut m) = load(&d);
        db.crash();
        let tmp = tmp_of(&d);
        let len = std::fs::metadata(&tmp).unwrap().len();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&tmp)
            .unwrap()
            .set_len(len - 8)
            .unwrap();
        for k in 200..300u32 {
            m.vals.remove(key(k).as_bytes());
            m.touched.remove(key(k).as_bytes());
        }
        let mut db = Db::open(&d, common::options()).unwrap();
        m.check(&db, "two batches");
        for k in 200..300u32 {
            assert!(
                read_vec(&db, key(k).as_bytes()).is_empty(),
                "key {k} lost whole"
            );
        }
        // The recovered piece merges like any other.
        db.flush().unwrap();
        m.flushed();
        m.check(&db, "two batches, merged");
    }
    // The marker's page on disk and not a page of its batch: one byte of
    // the last batch's last key flipped, so the record still parses and
    // the marker after it is whole and counts the batch correctly. The
    // batch is gone whole; a marker vouches for its bytes, not for its
    // own presence.
    {
        let d = dir("direct-lost-page");
        let (db, mut m) = load(&d);
        db.crash();
        let tmp = tmp_of(&d);
        let mut bytes = std::fs::read(&tmp).unwrap();
        let last = key(299);
        let at = bytes
            .windows(last.len())
            .rposition(|w| w == last.as_bytes())
            .expect("the last key in the stream");
        bytes[at + last.len() - 1] ^= 0x40;
        std::fs::write(&tmp, &bytes).unwrap();
        for k in 200..300u32 {
            m.vals.remove(key(k).as_bytes());
            m.touched.remove(key(k).as_bytes());
        }
        let db = Db::open(&d, common::options()).unwrap();
        m.check(
            &db,
            "two batches, the third's record damaged under its marker",
        );
        assert!(
            read_vec(&db, key(299).as_bytes()).is_empty(),
            "the damaged key"
        );
        assert!(
            read_vec(&db, key(200).as_bytes()).is_empty(),
            "its batch, whole"
        );
    }
    // A close that published and never unlinked its temp file.
    {
        let d = dir("direct-stale-tmp");
        let (mut db, mut m) = load(&d);
        db.flush().unwrap();
        m.flushed();
        let parts = db.levels().0;
        let par = std::fs::read_dir(&d)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.starts_with("par-00000000-"))
            .expect("the closed segment as a partition");
        drop(db);
        std::fs::copy(d.join(&par), tmp_of(&d)).unwrap();
        let db = Db::open(&d, common::options()).unwrap();
        assert!(!tmp_of(&d).exists());
        assert_eq!(db.levels(), (parts, 0), "not recovered twice");
        m.check(&db, "the stale temp file removed");
    }
}

/// A value above the inline size goes to a block, which a direct segment
/// holds in memory until it closes, so a batch carrying one goes through
/// the WAL: durable at its commit and back after a crash. Beside it the
/// same keys with values one byte shorter, which do fit, to show which
/// path each takes.
#[test]
fn a_value_the_record_cannot_hold_sends_its_batch_through_the_wal() {
    let key = |k: u32| format!("key-{k:06}");
    for (name, big) in [("direct-fits", false), ("direct-block", true)] {
        let d = dir(name);
        let opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(1 << 20),
            ..common::options()
        };
        let val = "x".repeat(opts.inline_bytes + usize::from(big));
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        for batch in 0..3u32 {
            for k in batch * 100..(batch + 1) * 100 {
                m.append(&mut db, &key(k), &val);
            }
            db.commit().unwrap();
        }
        let (_, _, written) = db.wal_durable();
        // Whether a run began: its file holds something. The file alone
        // says nothing, the first run's being made ahead of it, empty
        // (`Options::run_spare`).
        let began = std::fs::metadata(d.join("direct-00000000.tmp")).is_ok_and(|m| m.len() > 0);
        if big {
            assert!(written > 8 + 16, "{name}: through the WAL");
            assert!(!began, "{name}: no segment opened");
        } else {
            assert!(written <= 8 + 16, "{name}: the WAL untouched");
            assert!(began, "{name}: a segment open");
        }
        db.crash();
        let db = Db::open(&d, common::options()).unwrap();
        m.check(&db, &format!("{name}: every batch back after a crash"));
    }
}

/// After a check has filled the cache: the bytes it counts against a
/// walk of what it holds, and against the budget with one block's slack,
/// since the block a scan is about to walk is never shed.
fn held(db: &Db, budget: usize) {
    let (_, walked) = db.block_cache_size();
    assert_eq!(
        walked,
        db.block_cache_bytes(),
        "the cache miscounts what it holds"
    );
    if budget > 0 {
        let largest = db.block_cache_largest();
        assert!(
            walked <= budget + largest,
            "the cache holds {walked} B against a budget of {budget} and a largest block of {largest}"
        );
    }
}

fn overlay_model(name: &str, block_cache: bool, budget: usize) {
    overlay_model_with(name, block_cache, budget, supdb::Upkeep::Inline)
}

fn overlay_model_with(name: &str, block_cache: bool, budget: usize, upkeep: supdb::Upkeep) {
    overlay_model_opts(name, block_cache, budget, upkeep, false)
}

fn overlay_model_opts(
    name: &str,
    block_cache: bool,
    budget: usize,
    upkeep: supdb::Upkeep,
    fit: bool,
) {
    overlay_model_z(name, block_cache, budget, upkeep, fit, false, Some(0));
}

/// The overlay model with the compact form forced: every partition the
/// flush makes gets a form file as it lands, and the scans walk them -- the
/// bulk walk, the merge path over a piece and the block path alike -- with
/// the unsealed keys laid over them as before.
#[test]
fn the_bulk_walk_lays_unsealed_keys_over_the_partitions_as_the_merge_does_with_zpages() {
    overlay_model_z(
        "overlay-zpages",
        false,
        0,
        supdb::Upkeep::Inline,
        false,
        true,
        Some(0),
    );
}

#[test]
fn the_block_cache_answers_the_same_model_with_zpages() {
    overlay_model_z(
        "overlay-cache-zpages",
        true,
        0,
        supdb::Upkeep::Inline,
        false,
        true,
        Some(0),
    );
}

#[allow(clippy::too_many_arguments)]
fn overlay_model_z(
    name: &str,
    block_cache: bool,
    budget: usize,
    upkeep: supdb::Upkeep,
    fit: bool,
    zpages: bool,
    auto: Option<usize>,
) -> ((u64, u64), u64) {
    let d = dir(name);
    // The cache's own budget held as a budget given is, where it is small
    // enough to bind; `None` is the store with none.
    let budget_held = budget.max(auto.unwrap_or(0));
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        scan_block_cache: block_cache,
        scan_cache_bytes: budget,
        scan_cache_auto: auto.is_some(),
        scan_cache_auto_bytes: auto.unwrap_or(0),
        upkeep,
        forms_to_fit: fit,
        zpages: if zpages {
            supdb::ZPages::Always
        } else {
            supdb::ZPages::Off
        },
        zpages_min_bytes: 0,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    // On a thread, a commit of a few writes wakes nothing and the next
    // scan takes the upkeep back untouched; `settle` waits for the
    // thread's pass instead, so the check after it reads what the thread
    // filed.
    let pass = |db: &mut Db| {
        if upkeep != supdb::Upkeep::Inline {
            db.settle().unwrap();
        }
    };
    for k in (0..600).step_by(3) {
        m.append(&mut db, &key(k), &format!("p{k}"));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.zpages_settle().unwrap();
    let (parts, l0) = db.levels();
    assert!(
        parts > 1 && l0 == 0,
        "want several partitions and no piece, got {parts}/{l0}"
    );
    m.check(&db, "partitions only");
    held(&db, budget_held);

    // A few writes in one partition's range: an update, a delete, a new
    // key between two, so a block holds unsealed keys without being dense
    // with them.
    m.append(&mut db, &key(300), "s");
    m.delete(&mut db, &key(306));
    m.append(&mut db, &key(310), "s-between");
    db.commit().unwrap();
    pass(&mut db);
    m.check(&db, "a few unsealed keys in one partition");
    held(&db, budget_held);

    // The YCSB shape: inserts past the end, committed, nothing sealed.
    for k in (600..660).step_by(3) {
        m.append(&mut db, &key(k), &format!("e{k}"));
    }
    db.commit().unwrap();
    assert_eq!(db.levels(), (parts, 0));
    m.check(&db, "live inserts past the end");
    held(&db, budget_held);

    // What the frozen memtable will hold.
    for k in (0..600).step_by(3) {
        match k % 10 {
            1 => m.append(&mut db, &key(k), "f"),
            2 => m.append(&mut db, &key(k + 1), "f-between"),
            4 => m.delete(&mut db, &key(k)),
            7 => {
                m.delete(&mut db, &key(k));
                m.append(&mut db, &key(k), "f-after-delete");
            }
            _ => {}
        }
    }
    m.delete(&mut db, &key(1)); // a key no source holds
    m.append(&mut db, "kex-below", "f-below");
    db.commit().unwrap();
    // Held before its landing: the segment work lands a seal on its own
    // thread as soon as the seal thread names its segments, which is
    // before the checks below could run, and the frozen table is what
    // they are about.
    db.hold_seal_landing(true);
    db.seal().unwrap();
    assert!(db.in_flight().0, "the seal is in flight, held");
    assert_eq!(db.levels(), (parts, 0), "a held seal publishes no piece");

    // The live memtable over it, uncommitted so nothing joins the seal.
    for k in (0..600).step_by(3) {
        match k % 10 {
            0 => {
                m.delete(&mut db, &key(k));
                m.append(&mut db, &key(k), "l-after-delete");
            }
            1 => m.append(&mut db, &key(k), "l"),
            4 => m.append(&mut db, &key(k), "l-after-frozen-delete"),
            5 => m.append(&mut db, &key(k + 2), "l-between"),
            7 => m.delete(&mut db, &key(k)),
            _ => {}
        }
    }
    m.append(&mut db, &key(600), "l-on-frozen-insert");
    m.append(&mut db, "kex-below", "l-below");
    m.append(&mut db, "kez-above", "l-above");
    assert!(db.in_flight().0);
    assert_eq!(db.levels(), (parts, 0));
    m.check(&db, "frozen and live over the partitions");
    held(&db, budget_held);

    db.hold_seal_landing(false);
    db.settle().unwrap();
    assert!(db.levels().1 > 0, "settle publishes the sealed pieces");
    m.check(&db, "level-0 pieces and live over the partitions");
    held(&db, budget_held);

    db.flush().unwrap();
    m.flushed();
    assert_eq!(db.levels().1, 0);
    db.zpages_settle().unwrap();
    m.check(&db, "partitions only, after the merge");
    held(&db, budget_held);

    // And the YCSB shape once more on the merged store.
    for k in (660..700).step_by(3) {
        m.append(&mut db, &key(k), &format!("e{k}"));
    }
    db.commit().unwrap();
    pass(&mut db);
    assert_eq!(db.levels().1, 0);
    m.check(&db, "live inserts past the end, after the merge");
    held(&db, budget_held);
    if upkeep != supdb::Upkeep::Inline {
        assert!(
            db.upkeep_counts()[0] > 0,
            "the thread made no pass, so nothing above tested it"
        );
    }
    if zpages {
        // The point reads above went through the form files and every
        // partition has one; without the block cache the scans' partition
        // walks went through them too, where the block path's walks stay
        // raw.
        let c = db.zpage_counts();
        assert!(
            c.partitions > 0 && c.form_files == c.partitions && c.reads > 0,
            "the compact form served the checks: {c:?}"
        );
        assert!(
            block_cache || c.scans > 0,
            "the scans went through the form files: {c:?}"
        );
    }
    let counts = (db.blocks_built(), db.cache_bindings());
    db.close().unwrap();
    counts
}

/// What a reader handle on another thread asks of the store, and what it
/// answers with.
enum Ask {
    Read(Vec<u8>),
    Scan(Vec<u8>, usize),
    Isolation(Isolation),
    Snapshot,
    Release,
    Stop,
}

fn serve(
    r: Reader,
    asks: std::sync::mpsc::Receiver<Ask>,
    answers: std::sync::mpsc::Sender<Vec<Vec<u8>>>,
) {
    for ask in asks {
        match ask {
            Ask::Read(k) => answers.send(read_vec(&r, &k)).unwrap(),
            Ask::Scan(from, n) => {
                let mut out = Vec::new();
                r.scan(&from, n, kv(&mut |k, v| out.push([k, b":", v].concat())))
                    .unwrap();
                answers.send(out).unwrap();
            }
            Ask::Isolation(i) => {
                r.set_isolation(i);
                answers.send(Vec::new()).unwrap();
            }
            Ask::Snapshot => {
                r.snapshot();
                answers.send(Vec::new()).unwrap();
            }
            Ask::Release => {
                r.release();
                answers.send(Vec::new()).unwrap();
            }
            Ask::Stop => {
                answers.send(Vec::new()).unwrap();
                break;
            }
        }
    }
}

/// A reader handle on another thread sees each commit as the writer makes
/// it and nothing of the batch the writer is still staging; a dirty one
/// sees the batch; a snapshot holds its view across commits, a seal and a
/// merge until it is released, and the states it held are freed once it
/// lets go. The writer never waits for any of them.
#[test]
fn a_reader_handle_sees_what_its_isolation_says() {
    let d = dir("reader-isolation");
    let opts = Options {
        seal_bytes: 64 << 10,
        partition_bytes: Some(128 << 10),
        l0_trigger: 2,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    for k in 0..2000u32 {
        db.append(&key(k), b"v0");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    let (ask, asks) = std::sync::mpsc::channel();
    let (answer, answers) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || serve(r, asks, answer));
    let read = |k: u32| -> Vec<Vec<u8>> {
        ask.send(Ask::Read(key(k))).unwrap();
        answers.recv().unwrap()
    };
    let tell = |a: Ask| {
        ask.send(a).unwrap();
        answers.recv().unwrap();
    };
    assert_eq!(
        read(7),
        vec![b"v0".to_vec()],
        "a committed value, from the other thread"
    );
    // A batch staged and not committed: latest reads stop at the commit,
    // dirty reads see the batch.
    db.put(&key(7), b"v1");
    db.append(&key(2500), b"new");
    assert_eq!(
        read(7),
        vec![b"v0".to_vec()],
        "latest: the staged put is not there"
    );
    assert_eq!(
        read(2500),
        Vec::<Vec<u8>>::new(),
        "latest: the staged key is not there"
    );
    tell(Ask::Isolation(Isolation::Dirty));
    assert_eq!(
        read(7),
        vec![b"v1".to_vec()],
        "dirty: the staged put is there"
    );
    assert_eq!(
        read(2500),
        vec![b"new".to_vec()],
        "dirty: the staged key is there"
    );
    tell(Ask::Isolation(Isolation::Latest));
    db.commit().unwrap();
    assert_eq!(read(7), vec![b"v1".to_vec()], "latest, after the commit");
    // A snapshot holds through commits, a seal that moves the memtable
    // into a segment, and the merge that follows.
    tell(Ask::Snapshot);
    for k in 0..2000u32 {
        db.put(&key(k), b"v2");
    }
    db.commit().unwrap();
    assert_eq!(
        read(7),
        vec![b"v1".to_vec()],
        "snapshot: the commit after it is invisible"
    );
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(
        db.retired_states() >= 1,
        "the state the snapshot holds is kept"
    );
    assert_eq!(
        read(7),
        vec![b"v1".to_vec()],
        "snapshot: the seal after it is invisible"
    );
    assert_eq!(
        read(1999),
        vec![b"v0".to_vec()],
        "snapshot: a key the puts after it changed"
    );
    ask.send(Ask::Scan(key(5), 3)).unwrap();
    let got = answers.recv().unwrap();
    assert_eq!(
        got,
        vec![
            [key(5), b":v0".to_vec()].concat(),
            [key(6), b":v0".to_vec()].concat(),
            [key(7), b":v1".to_vec()].concat()
        ],
        "snapshot: a scan sees the view it took"
    );
    tell(Ask::Release);
    assert_eq!(read(7), vec![b"v2".to_vec()], "released: the latest commit");
    // Another publish, and the states the snapshot held are freed: nothing
    // is pinned before them. Waited for by the count, with no operation
    // of the store's between: the sweep that frees the last of them may
    // be another thread's and still have it in hand as the settle returns
    // -- the segment work's, leaving an operation of its loop as the
    // writer leaves its own -- and read at once the count was one, once in
    // a gate. Nothing sweeps on this wait's behalf: a state put back and
    // left for the next sweep fails it (`RetireList::asks`).
    db.append(&key(3000), b"x");
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    let since = std::time::Instant::now();
    while db.retired_states() != 0 {
        assert!(
            since.elapsed() < std::time::Duration::from_secs(60),
            "no reader pins the retired states: {} left",
            db.retired_states()
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    tell(Ask::Stop);
    t.join().unwrap();
}

/// Reader handles on their own threads keep answering while the writer
/// puts, seals, promotes and merges under them: every value read is one
/// the writer wrote for that key, a key's version never goes backwards
/// for one reader, and a scan comes back in key order with each value
/// under its key.
#[test]
fn readers_on_threads_keep_answering_through_seals_and_merges() {
    readers_through_seals_and_merges("readers-threads", false, true);
}

/// The same with the compact form forced: every partition the merges make
/// gets a form file as it lands and the readers' point reads go through
/// them, while the writer seals and merges under them and the landings
/// retire the form files of the partitions they replace. The scans take the
/// block path here, whose walks stay raw.
#[test]
fn readers_on_threads_keep_answering_through_seals_and_merges_with_zpages() {
    readers_through_seals_and_merges("readers-threads-zpages", true, true);
}

/// And without the block cache, so the readers' scans walk the partitions
/// through the form files' cursors while the landings retire them.
#[test]
fn readers_on_threads_keep_answering_through_seals_and_merges_with_zpages_and_no_cache() {
    readers_through_seals_and_merges("readers-threads-zpages-nocache", true, false);
}

fn readers_through_seals_and_merges(name: &str, zpages: bool, cache: bool) {
    let d = dir(name);
    let mut opts = Options {
        seal_bytes: 32 << 10,
        partition_bytes: Some(64 << 10),
        l0_trigger: 2,
        scan_block_cache: cache,
        ..common::options()
    };
    if zpages {
        opts.zpages = supdb::ZPages::Always;
        opts.zpages_min_bytes = 0;
    }
    let mut db = Db::create(&d, opts).unwrap();
    let keys = 3000u32;
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    for k in 0..keys {
        db.append(&key(k), b"0");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut threads = Vec::new();
    for t in 0..3u64 {
        let r = db.reader().unwrap();
        let stop = stop.clone();
        threads.push(std::thread::spawn(move || {
            let mut seen: HashMap<u32, u64> = HashMap::new();
            let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ t;
            let mut reads = 0usize;
            let mut scans = 0usize;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                if x.is_multiple_of(8) {
                    let mut last: Option<Vec<u8>> = None;
                    r.scan(
                        &key(k),
                        20,
                        kv(&mut |kk, v| {
                            if let Some(l) = &last {
                                assert!(l.as_slice() < kk, "a scan out of key order");
                            }
                            last = Some(kk.to_vec());
                            let s = std::str::from_utf8(v).unwrap();
                            assert!(
                                s.parse::<u64>().is_ok(),
                                "a scanned value that is no version: {s}"
                            );
                        }),
                    )
                    .unwrap();
                    scans += 1;
                } else {
                    let got = read_vec(&r, &key(k));
                    assert!(got.len() <= 1, "a put key with two values");
                    if let Some(v) = got.first() {
                        let ver: u64 = std::str::from_utf8(v).unwrap().parse().unwrap();
                        let prev = seen.entry(k).or_insert(0);
                        assert!(
                            ver >= *prev,
                            "a version that went backwards: key {k} read {ver} after {prev}"
                        );
                        *prev = ver;
                    }
                    reads += 1;
                }
            }
            (reads, scans)
        }));
    }
    let mut x = 42u64;
    for round in 1..=300u64 {
        for _ in 0..50 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let k = (x % keys as u64) as u32;
            db.put(&key(k), round.to_string().as_bytes());
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut total = (0usize, 0usize);
    for t in threads {
        let (r, s) = t.join().unwrap();
        total.0 += r;
        total.1 += s;
    }
    assert!(
        total.0 > 1000 && total.1 > 100,
        "the readers read: {total:?}"
    );
    assert!(
        db.levels().0 > 1,
        "the writer partitioned under them: {:?}",
        db.levels()
    );
    // Under the compact form, every partition standing has its form file
    // before the closing reads, so they go through it.
    db.zpages_settle().unwrap();
    // Every key's last version, from the writer's own handle and from a
    // fresh reader, agree.
    let r = db.reader().unwrap();
    for k in (0..keys).step_by(97) {
        assert_eq!(read_vec(&db, &key(k)), read_vec(&r, &key(k)), "key {k}");
    }
    if zpages {
        // And a scan over the settled store; then the counts say the reads,
        // the threads' during the run and these after it, were served by
        // the form files and every partition has one, and without the block
        // cache that the scans' partition walks were too.
        let mut n = 0;
        db.scan(&key(0), 200, kv(&mut |_, _| n += 1)).unwrap();
        assert!(n > 0);
        let c = db.zpage_counts();
        assert!(
            c.partitions > 0 && c.form_files == c.partitions && c.reads > 0,
            "the compact form served the readers: {c:?}"
        );
        assert!(
            cache || c.scans > 0,
            "the scans went through the form files: {c:?}"
        );
    }
}

/// The reader table has a slot for each handle and no more: the handle
/// past the last slot is refused, and a dropped handle's slot is free
/// again.
#[test]
fn the_reader_table_has_a_slot_for_each_handle() {
    let d = dir("reader-slots");
    let db = Db::create(&d, common::options()).unwrap();
    let mut held = Vec::new();
    while let Ok(r) = db.reader() {
        held.push(r);
    }
    assert_eq!(held.len(), 256, "the table's slots, all claimed");
    assert!(db.reader().is_err(), "one more is refused");
    held.pop();
    assert!(db.reader().is_ok(), "a dropped handle's slot is free");
}

/// What a reopen replays from the WAL was committed before the crash, and
/// a reader handle under `Latest` sees it from the open on: the replayed
/// memtable carries the commit watermark, not zero until the writer's
/// first commit after. Found by the builder ahead of the reader, which
/// reads a reopened store at that watermark and built as if the memtable
/// were empty.
#[test]
fn a_reader_sees_the_replayed_writes_from_the_open_on() {
    let d = dir("reopen-watermark");
    let mut db = Db::create(&d, common::options()).unwrap();
    for k in 0..300u32 {
        db.append(format!("key-{k:05}").as_bytes(), b"v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    for k in (0..300u32).step_by(7) {
        db.append(format!("key-{k:05}").as_bytes(), b"v1");
    }
    db.delete(b"key-00001");
    db.commit().unwrap();
    drop(db);
    let db = Db::open(&d, common::options()).unwrap();
    let reader = db.reader().unwrap();
    assert_eq!(reader.isolation(), Isolation::Latest);
    assert_eq!(
        read_vec(&reader, b"key-00007"),
        vec![b"v0".to_vec(), b"v1".to_vec()]
    );
    assert_eq!(read_vec(&reader, b"key-00001"), Vec::<Vec<u8>>::new());
    assert_eq!(reader.count(b"key-00014").unwrap(), 2);
    let mut n = 0;
    reader
        .scan(
            b"key-00006",
            3,
            kv(&mut |k, v| {
                if k == b"key-00007" && v == b"v1" {
                    n += 1;
                }
            }),
        )
        .unwrap();
    assert_eq!(n, 1, "the replayed append in a scan");
    reader.snapshot();
    assert_eq!(
        read_vec(&reader, b"key-00021"),
        vec![b"v0".to_vec(), b"v1".to_vec()]
    );
    reader.release();
}

/// A handle under `Latest` reads the write log as far as it goes, past the
/// last commit, and settles a key it finds there into the block the key
/// falls in under the committed watermark: the uncommitted value is left
/// out, as it must be. When the commit lands, the log has not moved, so
/// the handle's next scan must still find the value the commit made
/// visible, in the block it settled and in the run of a block it builds
/// after.
#[test]
fn a_reader_under_latest_sees_the_commit_of_a_key_it_settled_uncommitted() {
    let d = dir("latest-commit-after-settle");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..2000u32 {
        db.append(key(k).as_bytes(), b"v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.levels().0 > 1);
    let reader = db.reader().unwrap();
    let scan_one = |r: &supdb::Reader, k: u32| -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let want = key(k);
        r.scan(
            want.as_bytes(),
            1,
            kv(&mut |kk, v| {
                if kk == want.as_bytes() {
                    out.push(v.to_vec());
                }
            }),
        )
        .unwrap();
        out
    };
    // Built clean through the handle, then a write the handle settles
    // while it is uncommitted.
    assert_eq!(scan_one(&reader, 100), vec![b"v0".to_vec()]);
    assert_eq!(scan_one(&reader, 1500), vec![b"v0".to_vec()]);
    db.append(key(100).as_bytes(), b"v1");
    db.append(key(1500).as_bytes(), b"v1");
    assert_eq!(
        scan_one(&reader, 100),
        vec![b"v0".to_vec()],
        "uncommitted, so unseen under Latest"
    );
    db.commit().unwrap();
    assert_eq!(
        scan_one(&reader, 100),
        vec![b"v0".to_vec(), b"v1".to_vec()],
        "the commit of a key the handle settled while uncommitted"
    );
    assert_eq!(
        scan_one(&reader, 1500),
        vec![b"v0".to_vec(), b"v1".to_vec()],
        "the commit of a key the handle settled while uncommitted, in a block it had not walked since"
    );
    assert_eq!(
        read_vec(&reader, key(100).as_bytes()),
        vec![b"v0".to_vec(), b"v1".to_vec()]
    );
    // The same through a block the handle builds after the commit.
    db.append(key(700).as_bytes(), b"v1");
    db.commit().unwrap();
    assert_eq!(
        scan_one(&reader, 700),
        vec![b"v0".to_vec(), b"v1".to_vec()],
        "a block built after the commit"
    );
}

/// A store's first flush seals its partition directly: one publish, the
/// file under the partition's name, no piece to promote -- through the
/// direct segment an ordered run takes and through the memtable a
/// shuffled one takes. A piece with a tombstone cannot be a partition as
/// it is, so that flush publishes twice and still leaves one partition.
/// The publishes are counted once the segment work is settled: a durable
/// flush is answered at its seal's readable landing, and the seal's slot
/// follows (`Options::drain_answers_readable`).
#[test]
fn a_first_flush_seals_the_partition_in_one_publish() {
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    let files = |d: &std::path::Path| -> Vec<String> { seg_names(d) };
    for (name, shuffled) in [
        ("first-partition-ordered", false),
        ("first-partition-shuffled", true),
    ] {
        let d = dir(name);
        let mut db = Db::create(&d, common::options()).unwrap();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for i in 0..3000u32 {
            let k = if shuffled {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x % 3000) as u32
            } else {
                i
            };
            db.append(&key(k), b"v");
            if i % 100 == 99 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        let before = db.seal_waits().publishes;
        db.flush().unwrap();
        assert_eq!(db.levels(), (1, 0), "{name}: one partition, no piece");
        db.settle().unwrap();
        assert_eq!(
            db.seal_waits().publishes - before,
            1,
            "{name}: the flush published once"
        );
        let names = files(&d);
        assert_eq!(names.len(), 1, "{name}: {names:?}");
        assert!(
            names[0].starts_with("par-") && names[0].ends_with("--.sup"),
            "{name}: the file carries the partition's name with empty fences: {names:?}"
        );
        assert_eq!(read_vec(&db, &key(7)), vec![b"v".to_vec()]);
        let mut n = 0usize;
        db.scan(&key(0), 5000, kv(&mut |_k, _v| n += 1)).unwrap();
        assert_eq!(n, 3000, "{name}");
    }
    let d = dir("first-partition-tombstone");
    let mut db = Db::create(&d, common::options()).unwrap();
    for i in 0..3000u32 {
        db.append(&key(i), b"v");
    }
    db.delete(&key(5));
    db.commit().unwrap();
    let before = db.seal_waits().publishes;
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0));
    db.settle().unwrap();
    assert!(
        db.seal_waits().publishes - before >= 2,
        "a piece with a tombstone is not a partition as it is"
    );
    assert_eq!(read_vec(&db, &key(5)), Vec::<Vec<u8>>::new());
    // A store that does not partition on flush seals its piece a piece --
    // the seal names only what a partitioning flush would have promoted --
    // and with `flush_schedules` off the flush leaves it one.
    let d = dir("first-partition-unpartitioned");
    let mut db = Db::create(
        &d,
        Options {
            partition_on_flush: false,
            flush_schedules: false,
            ..common::options()
        },
    )
    .unwrap();
    for i in 0..3000u32 {
        db.append(&key(i), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(
        db.levels(),
        (0, 1),
        "no partition where the flush makes none"
    );
    let names = files(&d);
    assert!(
        names.len() == 1 && names[0].starts_with("seg-"),
        "the piece keeps its name: {names:?}"
    );
    assert_eq!(read_vec(&db, &key(7)), vec![b"v".to_vec()]);
    // With it on, the default, the flush promotes the piece it sealed:
    // a partition by link, under the partition's name, nothing rewritten.
    let d = dir("first-partition-scheduled");
    let mut db = Db::create(
        &d,
        Options {
            partition_on_flush: false,
            ..common::options()
        },
    )
    .unwrap();
    for i in 0..3000u32 {
        db.append(&key(i), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "the lone piece promoted");
    let names = files(&d);
    assert!(
        names.len() == 1 && names[0].starts_with("par-") && names[0].ends_with("--.sup"),
        "the promoted file carries the partition's name: {names:?}"
    );
    assert_eq!(read_vec(&db, &key(7)), vec![b"v".to_vec()]);
    let mut n = 0usize;
    db.scan(&key(0), 5000, kv(&mut |_k, _v| n += 1)).unwrap();
    assert_eq!(n, 3000);
}

/// An ordered load a `sync` only makes durable is left in its direct run,
/// unpartitioned; with `Options::adaptive_shape` the sync hands the run to
/// a seal as well, and the seal, over a store with no segment, names the
/// first partition itself, so no promotion follows and the first read
/// after the landing routes by fence.
#[test]
fn a_durable_only_sync_seals_an_ordered_load_as_its_first_partition() {
    let d = dir("adaptive-shape-sync");
    let mut db = Db::create(
        &d,
        Options {
            adaptive_shape: true,
            ..common::options()
        },
    )
    .unwrap();
    let n = 30_000u32;
    let val = |i: u32| {
        let mut v = i.to_le_bytes().to_vec();
        v.extend_from_slice(&[b'x'; 100]);
        v
    };
    for i in 0..n {
        db.append(format!("k{i:08}").as_bytes(), &val(i));
        if i % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.sync().unwrap();
    db.settle().unwrap();
    assert_eq!(
        db.levels(),
        (1, 0),
        "the sync's seal is the first partition"
    );
    let r = db.reader().unwrap();
    for i in (0..n).step_by(97) {
        assert_eq!(read_vec(&r, format!("k{i:08}").as_bytes()), vec![val(i)]);
    }
    drop(r);
    db.close().unwrap();
}

/// A store reopened with one piece and no partition is promoted by the
/// segment work at once, with nothing reading it: a promotion rewrites
/// nothing, so it waits for nobody.
#[test]
fn a_lone_piece_is_promoted_at_open_without_a_read() {
    let d = dir("adaptive-shape-open");
    let val = |i: u32| {
        let mut v = i.to_le_bytes().to_vec();
        v.extend_from_slice(&[b'x'; 100]);
        v
    };
    let n = 20_000u32;
    {
        // Without the shaping, a seal that is not a flush's leaves a piece.
        let mut db = Db::create(&d, common::options()).unwrap();
        for i in 0..n {
            db.append(format!("k{i:08}").as_bytes(), &val(i));
            if i % 1000 == 999 {
                db.commit().unwrap();
            }
        }
        db.seal().unwrap();
        db.settle().unwrap();
        assert_eq!(db.levels(), (0, 1), "a seal leaves a piece");
        // Dropped, not closed: a close flushes, and a flush partitions.
    }
    let db = Db::open(
        &d,
        Options {
            adaptive_shape: true,
            ..common::options()
        },
    )
    .unwrap();
    let t = std::time::Instant::now();
    while db.levels().0 == 0 && t.elapsed() < std::time::Duration::from_secs(10) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(db.levels(), (1, 0), "the open promoted the piece");
    for i in (0..n).step_by(97) {
        assert_eq!(read_vec(&db, format!("k{i:08}").as_bytes()), vec![val(i)]);
    }
}

/// Overlapping pieces a promotion cannot partition are merged once the
/// store is read, and not before: left unread, the store stays as it is.
#[test]
fn overlapping_pieces_are_merged_once_the_store_is_read() {
    let d = dir("adaptive-shape-merge");
    let n = 20_000u64;
    let val = |i: u64| {
        let mut v = i.to_le_bytes().to_vec();
        v.extend_from_slice(&[b'x'; 100]);
        v
    };
    // Shuffled, so every piece spans the key space; seals small enough
    // to leave several, and a trigger that never fires.
    let key = |i: u64| format!("k{:08}", (i * 7919) % n);
    let pieces = {
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 512 << 10,
                l0_trigger: 100,
                ..common::options()
            },
        )
        .unwrap();
        for i in 0..n {
            db.append(key(i).as_bytes(), &val((i * 7919) % n));
            if i % 1000 == 999 {
                db.commit().unwrap();
            }
        }
        db.seal().unwrap();
        db.settle().unwrap();
        let (parts, pieces) = db.levels();
        assert_eq!(parts, 0);
        assert!(
            pieces >= 2,
            "the load leaves {pieces} pieces; the test wants several"
        );
        pieces
    };
    let db = Db::open(
        &d,
        Options {
            adaptive_shape: true,
            l0_trigger: 100,
            ..common::options()
        },
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(
        db.levels(),
        (0, pieces),
        "nothing was read, and the store was merged anyway"
    );
    let r = db.reader().unwrap();
    let t = std::time::Instant::now();
    let mut scans = 0u64;
    while db.levels().0 == 0 && t.elapsed() < std::time::Duration::from_secs(20) {
        let from = format!("k{:08}", (scans * 131) % n);
        r.scan(from.as_bytes(), 100, kv(&mut |_, _| {})).unwrap();
        scans += 1;
    }
    assert!(db.levels().0 > 0, "{scans} scans and nothing was merged");
    for i in (0..n).step_by(97) {
        assert_eq!(read_vec(&r, format!("k{i:08}").as_bytes()), vec![val(i)]);
    }
    drop(r);
    db.close().unwrap();
}

/// A seal lands without the writer: with the segment work on a thread of
/// its own, the frozen table's segment is published, and a handle reads
/// it, while the writer makes no call at all. Before it, a finished seal
/// waited for the writer's next commit, seal or flush to be published.
#[test]
fn a_seal_lands_while_the_writer_is_away() {
    let d = dir("seal-lands-away");
    let opts = Options {
        publish_in_background: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let key = |k: u32| format!("key-{k:06}");
    for k in 0..2000u32 {
        db.append(key(k).as_bytes(), format!("v{k}").as_bytes());
    }
    db.commit().unwrap();
    db.seal().unwrap();
    let r = db.reader().unwrap();
    // No call on the writer from here on.
    let t = std::time::Instant::now();
    while r.unsealed_keys() > 0 {
        assert!(
            t.elapsed() < std::time::Duration::from_secs(20),
            "the seal did not land without the writer"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(r.levels().1 > 0, "a piece landed: {:?}", r.levels());
    for k in (0..2000u32).step_by(37) {
        assert_eq!(
            read_vec(&r, key(k).as_bytes()),
            vec![format!("v{k}").into_bytes()],
            "key {k}"
        );
    }
    drop(r);
    db.close().unwrap();
}

/// A flush that does not partition leaves what promotion cannot make
/// partitions -- pieces that overlap -- to a merge it starts in the
/// background, which the segment work lands once it finishes where it
/// has a thread of its own, and the writer at its first commit after it
/// finishes where it has none. Before `flush_schedules` nothing ever did:
/// the background waits for `l0_trigger` pieces, and a store of fewer
/// stayed pieces, every scan on the merge path. Held against the same
/// store with the option off, which is the check that the test reaches
/// the path. The merge is held at its start until the flush's own shape
/// is read: on its own thread the segment work lands a finished merge at
/// its next look, without a commit, and a writer slow to read after the
/// flush read a partition the merge had made.
#[test]
fn a_flush_that_does_not_partition_merges_the_rest_in_the_background() {
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    // A hundred-byte value, the suite's, so the load seals several times.
    let val = |k: u32| format!("v{k:06}-{}", "x".repeat(92)).into_bytes();
    let keys = 4000u32;
    let mut order: Vec<u32> = (0..keys).collect();
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for i in (1..order.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        order.swap(i, (x % (i as u64 + 1)) as usize);
    }
    // The segment work on a thread of its own, which lands the merge,
    // and inline, where the writer's commit does.
    for (schedules, away) in [(false, true), (true, true), (true, false)] {
        let d = dir(&format!("flush-schedules-{schedules}-{away}"));
        let mut db = Db::create(
            &d,
            Options {
                partition_on_flush: false,
                flush_schedules: schedules,
                seal_bytes: 64 << 10,
                // No merge of the seals' own: the pieces the flush leaves
                // are the whole of what happens to the store.
                l0_trigger: 100,
                publish_in_background: away,
                ..common::options()
            },
        )
        .unwrap();
        for (i, &k) in order.iter().enumerate() {
            db.append(&key(k), &val(k));
            if i % 100 == 99 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        assert_eq!(db.merges_in_flight(), 0, "no merge before the flush");
        db.hold_merge_start(true);
        db.flush().unwrap();
        let (parts, pieces) = db.levels();
        assert_eq!(
            parts, 0,
            "schedules {schedules}, away {away}: nothing partitioned in the flush ({pieces} pieces, {} merges in flight, promotions {:?})",
            db.merges_in_flight(),
            db.promotions()
        );
        assert!(
            pieces >= 2,
            "schedules {schedules}, away {away}: overlapping pieces, which no promotion tiles: {pieces}"
        );
        assert_eq!(
            db.merges_in_flight(),
            usize::from(schedules),
            "schedules {schedules}, away {away}: the merge the flush started, held at its start"
        );
        for k in [0, 1234, keys - 1] {
            assert_eq!(
                read_vec(&db, &key(k)),
                vec![val(k)],
                "schedules {schedules}, away {away}"
            );
        }
        db.hold_merge_start(false);
        let t = std::time::Instant::now();
        loop {
            db.commit().unwrap();
            if db.levels().1 == 0
                || t.elapsed() > std::time::Duration::from_secs(if schedules { 30 } else { 1 })
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (parts, pieces) = db.levels();
        if schedules {
            assert!(
                parts >= 1 && pieces == 0,
                "away {away}: the merge the flush started was published: {parts} partitions, {pieces} pieces"
            );
        } else {
            assert_eq!(parts, 0, "without the option the store stays pieces");
        }
        let mut n = 0usize;
        let mut last: Option<Vec<u8>> = None;
        db.scan(
            &key(0),
            keys as usize + 10,
            kv(&mut |k, v| {
                if let Some(l) = &last {
                    assert!(l.as_slice() < k, "a scan out of key order");
                }
                let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                assert_eq!(v, val(kn).as_slice());
                last = Some(k.to_vec());
                n += 1;
            }),
        )
        .unwrap();
        assert_eq!(n, keys as usize, "schedules {schedules}: every key, once");
    }
}

/// The range-read structure written at ingest: with `commit_forms` the
/// writer keeps a canonical form of every overlaid block current at each
/// commit, and a reader handle under `Latest` walks those forms instead
/// of building its own. Held to the model through a commit, a staged
/// batch, a seal, a merge and a delete, with a reader taking the forms,
/// a second reader pinned behind them, and the writer reading its own.
#[test]
fn a_reader_walks_the_forms_the_writer_maintains_at_commit() {
    let d = dir("commit-forms");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        // This test is about the scan-gated regime -- nothing maintained before a
        // scan -- so the backlog bound, which maintains past a share of the
        // store's writes with no scan at all, is off here.
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        // The commit's own maintenance, step by step: on the thread, which
        // commit a pass files is the thread's timing.
        upkeep: supdb::Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    // Overlay keys in most blocks, and the commit that maintains them.
    for k in (0..1500u32).step_by(5) {
        m.append(&mut db, &key(k), "v1");
    }
    m.delete(&mut db, &key(77));
    db.commit().unwrap();
    let r = db.reader().unwrap();
    let mut sink = 0usize;
    // The first scan is what tells the store it is range-read; nothing
    // was maintained before it, so this one builds for itself.
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    assert_eq!(
        db.canonical_forms().0,
        0,
        "nothing maintained before a scan"
    );
    for k in (1..1500u32).step_by(13) {
        m.append(&mut db, &key(k), "v1b");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let (forms, bytes, takes, complete) = db.canonical_forms();
    assert!(forms > 0 && bytes > 0, "{forms} forms, {bytes} bytes");
    assert!(complete, "the table is complete after a maintained commit");
    assert!(takes > 0, "the reader walked the forms: {takes}");
    let (built, _) = r.block_cache_size();
    assert_eq!(built, 0, "the reader built nothing of its own");
    m.check(&r, "a reader over the maintained forms");
    m.check(&db, "the writer over its own forms");
    // A batch staged and not committed: the reader must not see it, and
    // the forms it walks must not hold it.
    for k in (1..1500u32).step_by(11) {
        m.append(&mut db, &key(k), "staged");
    }
    // Key 1 took "v1b" at the commit before, and "staged" after it.
    let mut got = Vec::new();
    r.scan(
        key(1).as_bytes(),
        1,
        kv(&mut |k, v| {
            if k == key(1).as_bytes() {
                got.push(v.to_vec());
            }
        }),
    )
    .unwrap();
    assert_eq!(
        got,
        vec![b"v0".to_vec(), b"v1b".to_vec()],
        "a staged write is not in what a reader walks"
    );
    let mut staged = 0usize;
    r.scan(
        key(0).as_bytes(),
        1500,
        kv(&mut |_k, v| {
            if v == b"staged" {
                staged += 1;
            }
        }),
    )
    .unwrap();
    assert_eq!(staged, 0, "no staged value anywhere in a reader's scan");
    db.commit().unwrap();
    m.check(&r, "after the staged batch committed");
    // A second reader pinned before the commit keeps its own answer.
    for k in (2..1500u32).step_by(23) {
        m.append(&mut db, &key(k), "v2");
    }
    db.commit().unwrap();
    let pinned = db.reader().unwrap();
    pinned.snapshot();
    let before: Vec<Vec<u8>> = {
        let mut v = Vec::new();
        pinned
            .scan(
                key(4).as_bytes(),
                1,
                kv(&mut |k, val| {
                    if k == key(4).as_bytes() {
                        v.push(val.to_vec());
                    }
                }),
            )
            .unwrap();
        v
    };
    for k in (4..1500u32).step_by(37) {
        m.append(&mut db, &key(k), "v3");
    }
    db.commit().unwrap();
    let after: Vec<Vec<u8>> = {
        let mut v = Vec::new();
        pinned
            .scan(
                key(4).as_bytes(),
                1,
                kv(&mut |k, val| {
                    if k == key(4).as_bytes() {
                        v.push(val.to_vec());
                    }
                }),
            )
            .unwrap();
        v
    };
    assert_eq!(before, after, "a pinned reader is not moved by a commit");
    m.check(&r, "a reader at the latest commit");
    pinned.release();
    m.check(&pinned, "the released reader");
    // A seal and a merge: a new state, an empty table, and the forms
    // maintained again from the commits after it.
    // A seal, which keeps every tombstone in its piece, so a deleted key
    // is still visited with no values; only the merge below drops one.
    db.seal().unwrap();
    db.settle().unwrap();
    for k in (3..1500u32).step_by(17) {
        m.append(&mut db, &key(k), "v4");
    }
    m.delete(&mut db, &key(300));
    db.commit().unwrap();
    m.check(&r, "after a seal, through the reader");
    db.flush().unwrap();
    m.flushed();
    for k in (7..1500u32).step_by(29) {
        m.append(&mut db, &key(k), "v5");
    }
    db.commit().unwrap();
    m.check(&r, "after a merge, through the reader");
    m.check(&db, "after a merge, through the writer");
    // Keys above the store's greatest, which fall in the last block
    // alone, and a reader over them.
    for k in 1500..1700u32 {
        m.append(&mut db, &key(k), "top");
    }
    db.commit().unwrap();
    m.check(&r, "keys past the top");
    std::hint::black_box(sink);
}

/// Three reader threads and a writer that seals and merges under
/// `commit_forms`: every version a thread reads is one the writer wrote,
/// no scan comes back out of order or older than a read before it, and
/// no key holds two values.
#[test]
fn reader_threads_over_maintained_forms_keep_answering() {
    reader_threads_over_blocks(true, supdb::Upkeep::Inline);
}

/// The same threads over blocks each handle builds and settles itself.
#[test]
fn reader_threads_over_their_own_blocks_keep_answering() {
    reader_threads_over_blocks(false, supdb::Upkeep::Inline);
}

/// The same threads with the writer's upkeep on a thread of its own: the
/// forms they walk are the ones the upkeep thread published, at the
/// commits the writer named for it.
#[test]
fn reader_threads_over_forms_the_upkeep_thread_maintains() {
    reader_threads_over_blocks(true, supdb::Upkeep::Background(3));
}

/// The same at level 2, which files a batch of fifty itself and holds a
/// commit of four hundred for the thread's pass.
#[test]
fn reader_threads_over_forms_the_adaptive_upkeep_maintains() {
    reader_threads_over_blocks(true, supdb::Upkeep::Background(2));
}

/// The same at level 1, where no commit holds: the thread's passes run
/// while the writer commits past them, so the forms a pass publishes
/// must carry the commit it was named and not the writer's latest.
#[test]
fn reader_threads_over_forms_a_lagging_upkeep_maintains() {
    reader_threads_over_blocks(true, supdb::Upkeep::Background(1));
}

/// The same on a buffered store, whose commits of four hundred near the
/// threads' reads file their batch themselves and publish it before they
/// return (`Options::upkeep_inline_bursts`), the commits of fifty lent.
#[test]
fn reader_threads_over_forms_a_buffered_writer_files_at_its_commits() {
    reader_threads_over_blocks_on(true, supdb::Upkeep::Background(1), Some(true));
}

/// And the buffered store lending every batch, the shape before it.
#[test]
fn reader_threads_over_forms_a_buffered_writer_lends() {
    reader_threads_over_blocks_on(true, supdb::Upkeep::Background(1), Some(false));
}

/// The same threads over a cache budgeted at a few blocks, on partitions a
/// few blocks wide: the writer's upkeep sheds all the time, from whichever
/// partition's table, and the forms the threads take from the state are
/// the ones it has published, with a marker for every block it has shed.
/// The budget is kept at the builds the thread's passes make.
#[test]
fn reader_threads_over_forms_under_a_budget_keep_answering() {
    reader_threads_over_blocks_tuned("-budget", true, supdb::Upkeep::Background(1), None, |o| {
        o.partition_bytes = Some(4 << 10);
        o.scan_cache_bytes = 4 << 10;
    });
}

/// The same kept to fit, at each place the upkeep runs: the sheds after
/// every patch, the retractions from any partition's table, the sweep at
/// the end of the operations of the writer, the segment work and the
/// upkeep thread's passes, and the trim thread asked at every stride of
/// forms freed.
#[test]
fn reader_threads_over_forms_under_a_budget_kept_to_fit_keep_answering() {
    for upkeep in [
        supdb::Upkeep::Inline,
        supdb::Upkeep::Background(1),
        supdb::Upkeep::Background(3),
    ] {
        reader_threads_over_blocks_tuned("-budget-fit", true, upkeep, None, |o| {
            o.partition_bytes = Some(4 << 10);
            o.scan_cache_bytes = 4 << 10;
            o.forms_to_fit = true;
            o.forms_trim_bytes = 256 << 10;
        });
    }
}

fn reader_threads_over_blocks(commit_forms: bool, upkeep: supdb::Upkeep) {
    reader_threads_over_blocks_with(commit_forms, upkeep)
}

fn reader_threads_over_blocks_with(commit_forms: bool, upkeep: supdb::Upkeep) {
    reader_threads_over_blocks_on(commit_forms, upkeep, None)
}

/// `buffered`: `None` for a durable store, `Some(files)` for one whose
/// commits never sync, filing a burst's batch themselves or lending it.
fn reader_threads_over_blocks_on(
    commit_forms: bool,
    upkeep: supdb::Upkeep,
    buffered: Option<bool>,
) {
    reader_threads_over_blocks_tuned("", commit_forms, upkeep, buffered, |_| {})
}

/// `reader_threads_over_blocks_on` with the options `tune` sets after the
/// test's own, and `tag` in the store's name. A store tuned to a budget
/// holds a few blocks' forms and is not asked, at the end, to have
/// maintained the forms of a quiet writer: its readers' invariants are
/// what the threads held.
fn reader_threads_over_blocks_tuned(
    tag: &str,
    commit_forms: bool,
    upkeep: supdb::Upkeep,
    buffered: Option<bool>,
    tune: impl FnOnce(&mut Options),
) {
    let d = dir(&format!(
        "commit-forms-threads-{commit_forms}-{upkeep:?}-{buffered:?}{tag}"
    ));
    let mut opts = Options {
        upkeep,
        sync: if buffered.is_some() {
            supdb::SyncPolicy::EveryN(u32::MAX)
        } else {
            supdb::SyncPolicy::Always
        },
        upkeep_inline_bursts: buffered.unwrap_or(Options::default().upkeep_inline_bursts),
        seal_bytes: 32 << 10,
        partition_bytes: Some(64 << 10),
        l0_trigger: 2,
        scan_block_cache: true,
        commit_forms,
        ..common::options()
    };
    tune(&mut opts);
    let budgeted = opts.scan_cache_bytes > 0;
    let mut db = Db::create(&d, opts).unwrap();
    let keys = 3000u32;
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    for k in 0..keys {
        db.append(&key(k), b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // While set, the threads read and do not scan, each saying so once:
    // the writer's two commits under it meet with no scan between them.
    let no_scans = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let scanless = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut threads = Vec::new();
    for t in 0..3u64 {
        let r = db.reader().unwrap();
        let stop = stop.clone();
        let no_scans = no_scans.clone();
        let scanless = scanless.clone();
        threads.push(std::thread::spawn(move || {
            let mut seen: HashMap<u32, u64> = HashMap::new();
            let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ t;
            let mut ops = 0usize;
            let mut said = false;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                let quiet = no_scans.load(std::sync::atomic::Ordering::SeqCst);
                if quiet && !said {
                    scanless.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                said = quiet;
                if x.is_multiple_of(4) && !quiet {
                    // A point read and then a scan from the same key: the
                    // scan walks cached blocks -- the writer's forms or
                    // the handle's own -- and the point read the
                    // memtable, so a block settled short of a commit it
                    // claims shows the key older than the read before it.
                    if let Some(v) = read_vec(&r, &key(k)).first() {
                        let ver: u64 = std::str::from_utf8(v).unwrap().parse().unwrap();
                        let prev = seen.entry(k).or_insert(0);
                        *prev = (*prev).max(ver);
                    }
                    let mut last: Option<Vec<u8>> = None;
                    // A scan that went backwards is diagnosed after the
                    // scan returns, through the same handle: the point
                    // read's answer, a second scan's, and the forms the
                    // handle was taking.
                    let mut bad: Option<(u32, u64, u64, usize)> = None;
                    let mut scanned: Vec<(u32, u64)> = Vec::new();
                    r.scan(
                        &key(k),
                        30,
                        kv(&mut |kk, v| {
                            if let Some(l) = &last {
                                assert!(l.as_slice() < kk, "a scan out of key order");
                            }
                            last = Some(kk.to_vec());
                            let s = std::str::from_utf8(v).unwrap();
                            let ver: u64 = s.parse().unwrap_or_else(|_| {
                                panic!("a scanned value that is no version: {s}")
                            });
                            let kn: u32 = std::str::from_utf8(&kk[4..]).unwrap().parse().unwrap();
                            scanned.push((kn, ver));
                            let prev = seen.entry(kn).or_insert(0);
                            if ver < *prev && bad.is_none() {
                                bad = Some((kn, ver, *prev, scanned.len() - 1));
                            }
                            *prev = (*prev).max(ver);
                        }),
                    )
                    .unwrap();
                    if let Some((kn, ver, prev, at)) = bad {
                        let point: Vec<String> = read_vec(&r, &key(kn))
                            .iter()
                            .map(|v| String::from_utf8_lossy(v).into_owned())
                            .collect();
                        let mut again: Vec<String> = Vec::new();
                        r.scan(
                            &key(kn),
                            1,
                            kv(&mut |_, v| again.push(String::from_utf8_lossy(v).into_owned())),
                        )
                        .unwrap();
                        let (forms, _, takes, complete) = r.canonical_forms();
                        let kinds = r.block_cache_kinds();
                        let where_ = r.debug_key(&key(kn));
                        panic!(
                            "a scan went backwards: key {kn} scanned {ver} after {prev} \
                             (entry {at} of {} from key {k}); point read now {point:?}, \
                             scan again {again:?}; published forms {forms} takes {takes} \
                             complete {complete}, own forms clean/sparse/copies/wide \
                             {kinds:?}; where: {where_}; scanned {scanned:?}",
                            scanned.len()
                        );
                    }
                } else {
                    let got = read_vec(&r, &key(k));
                    assert!(got.len() <= 1, "a put key with two values");
                    if let Some(v) = got.first() {
                        let ver: u64 = std::str::from_utf8(v).unwrap().parse().unwrap();
                        let prev = seen.entry(k).or_insert(0);
                        assert!(
                            ver >= *prev,
                            "a version that went backwards: key {k} read {ver} after {prev}"
                        );
                        *prev = ver;
                    }
                }
                ops += 1;
            }
            ops
        }));
    }
    let mut x = 42u64;
    // The thread is lent a batch only by a commit with no scan since the
    // commit before it: a buffered commit after a scan files or settles
    // its batch itself (`Options::upkeep_inline_bursts`), and the threads
    // scan between almost every two commits, so whether it made a pass at all
    // was their timing -- none, one run in thirty, and nothing here
    // tested it. Halfway, the threads stop scanning, the writer commits
    // twice, and the pass the second commit lends is waited for.
    let lends = matches!(upkeep, supdb::Upkeep::Background(l) if l != 2);
    for round in 1..=200u64 {
        // Every tenth batch large enough to wake an upkeep thread, so its
        // passes run while the commits after them land.
        let batch = if round % 10 == 0 { 400 } else { 50 };
        let held = lends && round == 101;
        if held {
            no_scans.store(true, std::sync::atomic::Ordering::SeqCst);
            let t0 = std::time::Instant::now();
            while scanless.load(std::sync::atomic::Ordering::SeqCst) < 3 {
                assert!(t0.elapsed().as_secs() < 60, "the threads stopped scanning");
                std::thread::yield_now();
            }
        }
        let passes = db.upkeep_counts()[0];
        for _ in 0..if held { 2 } else { 1 } {
            for _ in 0..batch {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                db.put(&key(k), round.to_string().as_bytes());
            }
            db.commit().unwrap();
        }
        if held {
            let t0 = std::time::Instant::now();
            while db.upkeep_counts()[0] == passes {
                assert!(
                    t0.elapsed().as_secs() < 60,
                    "the thread made no pass over the batch lent with no scan before it"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            no_scans.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
    db.flush().unwrap();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut total = 0usize;
    for t in threads {
        total += t.join().unwrap();
    }
    assert!(total > 100, "the threads did some work: {total}");
    if !commit_forms || budgeted {
        return;
    }
    // The forms are current to a commit, so a reader only walks them
    // while the writer is between commits: under the writer above, which
    // commits every fifty puts, a reader is behind the table and builds
    // its own, which is what the invariants held. With the writer quiet
    // the same handle takes them.
    // On a thread, the forms of a commit are published once its pass has
    // run: `settle` waits for that, as a quiet writer would.
    let quiet = |db: &mut Db| {
        if upkeep != supdb::Upkeep::Inline {
            db.settle().unwrap();
        }
    };
    for k in (0..keys).step_by(9) {
        db.put(&key(k), b"901");
    }
    db.commit().unwrap();
    quiet(&mut db);
    // The writer's own walk of its store, which is what builds its forms
    // where they have gone: a commit that files writes does not fill
    // (`Options::forms_settle_builds_filed`), and whether the threads'
    // last landings above left the writer's tables standing was the
    // store's timing -- one run in thirty, a look refused at the flush's
    // last landing dropped them, every commit after filed writes, and
    // the quiet writer below had published no form at all.
    let mut sink = 0usize;
    db.scan(b"", usize::MAX, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let r = db.reader().unwrap();
    r.scan(&key(0), 500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    for k in (1..keys).step_by(11) {
        db.put(&key(k), b"902");
    }
    db.commit().unwrap();
    quiet(&mut db);
    let before = db.canonical_forms().2;
    r.scan(&key(0), 500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let (forms, _, takes, _) = db.canonical_forms();
    assert!(forms > 0, "the quiet writer maintained forms: {forms}");
    assert!(
        takes > before,
        "a reader over a quiet store walks them: {takes} against {before}"
    );
    // At level 2 every commit above followed a scan, which the commit's
    // own rules file, so the thread is not asked to.
    if matches!(upkeep, supdb::Upkeep::Background(l) if l != 2) {
        assert!(
            db.upkeep_counts()[0] > 0,
            "the thread made no pass, so nothing above tested it"
        );
    }
    std::hint::black_box(sink);
}

/// Level 2 hands the thread only what a commit's own rules would leave
/// to the next read: a commit a scan preceded files its batch itself, as
/// does a batch too small to wake the thread for, and a batch under the
/// settle bound with no scan since holds for the thread's pass. Every
/// write reads back through the scan after.
#[test]
fn the_adaptive_upkeep_holds_only_for_what_a_commit_leaves_to_a_read() {
    let d = dir("upkeep-adaptive");
    let opts = Options {
        upkeep: supdb::Upkeep::Background(2),
        partition_bytes: Some(256 << 10),
        // The plain seal, so the few hundred writes below seal nothing.
        seal_max_pct: 0,
        // A commit leaves its batch to the next read, which is what the hold is for
        // (`Options::forms_settle_every` and `forms_settle_builds` off).
        forms_settle_every: false,
        forms_settle_builds: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    // The settle bound is 2% of the partitions' keys: 400.
    let keys = 20_000u32;
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    for k in 0..keys {
        db.append(&key(k), b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert!(db.levels().0 > 0, "partitions for the forms to hang on");
    let mut want: HashMap<u32, String> = HashMap::new();
    let check = |db: &Db, want: &HashMap<u32, String>, when: &str| {
        let mut seen = 0u32;
        db.scan(
            &key(0),
            keys as usize,
            kv(&mut |k, v| {
                let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                let got = std::str::from_utf8(v).unwrap();
                let expect = want.get(&kn).map_or("0", |s| s.as_str());
                assert_eq!(got, expect, "key {kn} {when}");
                seen += 1;
            }),
        )
        .unwrap();
        assert_eq!(seen, keys, "every key {when}");
    };
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let mut write = |db: &mut Db, want: &mut HashMap<u32, String>, n: usize, v: &str| {
        for _ in 0..n {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let k = (x % keys as u64) as u32;
            db.put(&key(k), v.as_bytes());
            want.insert(k, v.to_string());
        }
        db.commit().unwrap();
    };
    let holds = |db: &Db| db.upkeep_counts()[4];
    check(&db, &want, "before any write");
    let h = holds(&db);
    write(&mut db, &mut want, 300, "a");
    assert_eq!(
        holds(&db),
        h,
        "a commit a scan preceded files its own batch"
    );
    write(&mut db, &mut want, 300, "b");
    assert_eq!(holds(&db), h + 1, "a batch left to the next read holds");
    write(&mut db, &mut want, 100, "c");
    assert_eq!(holds(&db), h + 1, "a batch too small to wake for does not");
    check(&db, &want, "after the three commits");
}

/// With `upkeep_inline_bursts`, a buffered commit near reads whose batch
/// would wake the thread files the batch itself before it returns -- the
/// forms stand at the commit's position with no pass run and no scan
/// made -- and a batch too small to wake for is lent as ever, so the
/// thread's pass is what takes it. Every write reads back through the
/// writer and through a handle after each.
#[test]
fn a_buffered_commit_near_reads_files_its_burst_and_lends_a_small_batch() {
    let d = dir("upkeep-inline-bursts");
    let opts = Options {
        upkeep: supdb::Upkeep::Background(1),
        upkeep_inline_bursts: true,
        sync: supdb::SyncPolicy::EveryN(u32::MAX),
        partition_bytes: Some(256 << 10),
        // The plain seal, so the few hundred writes below seal nothing.
        seal_max_pct: 0,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    // The settle bound is 2% of the partitions' keys, 400: the batches
    // below are under it, so nothing but the option files them at the
    // commit.
    let keys = 20_000u32;
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    for k in 0..keys {
        db.append(&key(k), b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert!(db.levels().0 > 0, "partitions for the forms to hang on");
    // A handle live throughout: the forms are published only while one
    // is, and the position they are published at is what says who filed.
    let live = db.reader().unwrap();
    let mut want: HashMap<u32, String> = HashMap::new();
    let check = |db: &Db, want: &HashMap<u32, String>, when: &str| {
        let verify = |k: &[u8], v: &[u8], who: &str| {
            let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
            let got = std::str::from_utf8(v).unwrap();
            let expect = want.get(&kn).map_or("0", |s| s.as_str());
            assert_eq!(got, expect, "key {kn} {when} through {who}");
        };
        let mut seen = 0u32;
        db.scan(
            &key(0),
            keys as usize,
            kv(&mut |k, v| {
                verify(k, v, "the writer");
                seen += 1;
            }),
        )
        .unwrap();
        assert_eq!(seen, keys, "every key {when} through the writer");
        let r = db.reader().unwrap();
        let mut seen = 0u32;
        r.scan(
            &key(0),
            keys as usize,
            kv(&mut |k, v| {
                verify(k, v, "a handle");
                seen += 1;
            }),
        )
        .unwrap();
        assert_eq!(seen, keys, "every key {when} through a handle");
    };
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let mut write = |db: &mut Db, want: &mut HashMap<u32, String>, n: usize, v: &str| {
        for _ in 0..n {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let k = (x % keys as u64) as u32;
            db.put(&key(k), v.as_bytes());
            want.insert(k, v.to_string());
        }
        db.commit().unwrap();
    };
    let passes = |db: &Db| db.upkeep_counts()[0];
    check(&db, &want, "before any write");
    // Reads are around now. A commit the scan preceded files its batch by
    // the commit's own rules whatever the option says; the second batch,
    // with no scan since and under the bound, is the option's.
    write(&mut db, &mut want, 300, "a");
    let (p, at) = (passes(&db), db.forms_position());
    write(&mut db, &mut want, 300, "b");
    assert_eq!(passes(&db), p, "no pass of the thread filed the burst");
    assert!(
        db.forms_position() > at,
        "the commit filed its own batch: forms at {} against {at}",
        db.forms_position()
    );
    assert_eq!(db.upkeep_counts()[4], 0, "and held for nothing");
    // A batch too small to wake the thread for is lent, and the thread's
    // pass is what takes it -- by the commit's own rules, which leave a
    // batch under the bound with no scan since to the next read.
    write(&mut db, &mut want, 100, "c");
    db.settle().unwrap();
    assert!(passes(&db) > p, "the thread took the small batch");
    check(&db, &want, "after the three commits");
    drop(live);
}

/// Under the held log a burst's batches are lent to the upkeep thread and
/// never filed by their commits or waited for
/// (`Options::held_bursts_lend`): with the thread held before its pass,
/// each commit of a burst returns with its batch lent and unfiled, the one
/// a scan preceded among them, and no commit holds; the scan after the
/// burst files what the thread had not, and every key reads as written
/// through the writer and through a handle. A batch too small to wake the
/// thread for is handed as under any policy, settled by the commit a scan
/// preceded and lent to nobody. With the option off the held log's commits
/// file their bursts themselves, and under a policy that is not the held
/// log the option lends nothing.
#[test]
fn a_held_logs_burst_is_lent_and_never_waited_for() {
    // The writes lent to the thread and not filed by its report, before
    // the burst, after its first commit and after its third, and whether
    // the small batch's commit moved the count. The count is the writer's
    // own and stands where no commit lends: the load's one commit, with
    // no scan before it, is lent under every policy, and whether the scan
    // before the burst found the thread's report of it is the thread's
    // timing -- the count before the burst is the load's twenty thousand
    // or nothing. So a burst that lends nothing leaves the count where it
    // was, whichever that is, and one that lends starts it over at its
    // first batch: the first version held the first count under the one
    // before the burst, which under the gate's load was nothing.
    let run = |name: &str, sync: supdb::SyncPolicy, lend: Option<bool>| -> [u64; 4] {
        let d = dir(name);
        let mut opts = Options {
            upkeep: supdb::Upkeep::Background(1),
            sync,
            partition_bytes: Some(256 << 10),
            // The plain seal, so the few hundred writes below seal nothing.
            seal_max_pct: 0,
            ..common::options()
        };
        if let Some(lend) = lend {
            opts.held_bursts_lend = lend;
        }
        let mut db = Db::create(&d, opts).unwrap();
        let keys = 20_000u32;
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        for k in 0..keys {
            db.append(&key(k), b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(db.levels().0 > 0, "partitions for the forms to hang on");
        let live = db.reader().unwrap();
        let mut want: HashMap<u32, String> = HashMap::new();
        let check = |db: &Db, want: &HashMap<u32, String>, when: &str| {
            let verify = |k: &[u8], v: &[u8], who: &str| {
                let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                let got = std::str::from_utf8(v).unwrap();
                let expect = want.get(&kn).map_or("0", |s| s.as_str());
                assert_eq!(got, expect, "{name}: key {kn} {when} through {who}");
            };
            let mut seen = 0u32;
            db.scan(
                &key(0),
                keys as usize,
                kv(&mut |k, v| {
                    verify(k, v, "the writer");
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, keys, "{name}: every key {when} through the writer");
            let r = db.reader().unwrap();
            let mut seen = 0u32;
            r.scan(
                &key(0),
                keys as usize,
                kv(&mut |k, v| {
                    verify(k, v, "a handle");
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, keys, "{name}: every key {when} through a handle");
        };
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let mut write = |db: &mut Db, want: &mut HashMap<u32, String>, n: usize, v: &str| {
            for _ in 0..n {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                db.put(&key(k), v.as_bytes());
                want.insert(k, v.to_string());
            }
            db.commit().unwrap();
        };
        // Reads are around, and the burst's first commit is the one a scan
        // preceded. The thread is held before its pass, so whatever a
        // commit lends stands unfiled, and a commit that waited for its
        // filing would not return.
        check(&db, &want, "before any write");
        let watch = Watchdog::arm("a commit of a burst never returned beside a held thread");
        db.hold_upkeep_pass(true);
        let holds = db.upkeep_counts()[4];
        let before = db.upkeep_behind_writes();
        write(&mut db, &mut want, 300, "a");
        let first = db.upkeep_behind_writes();
        write(&mut db, &mut want, 300, "b");
        write(&mut db, &mut want, 300, "c");
        let third = db.upkeep_behind_writes();
        assert_eq!(db.upkeep_counts()[4], holds, "{name}: no commit held");
        db.hold_upkeep_pass(false);
        check(&db, &want, "after the burst");
        db.settle().unwrap();
        // A batch too small to wake the thread for, behind the scans above.
        db.hold_upkeep_pass(true);
        let at = db.upkeep_behind_writes();
        write(&mut db, &mut want, 100, "d");
        let small = u64::from(db.upkeep_behind_writes() != at);
        db.hold_upkeep_pass(false);
        drop(watch);
        check(&db, &want, "after the small batch");
        drop(live);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
        [before, first, third, small]
    };
    let [before, first, third, small] = run("held-burst-lent", supdb::SyncPolicy::Explicit, None);
    assert_eq!(
        (first, third),
        (300, 900),
        "every commit of the burst lent its batch, the first among them, from {before}"
    );
    assert_eq!(small, 0, "a small batch a scan preceded is the commit's");
    let [before, first, third, small] =
        run("held-burst-filed", supdb::SyncPolicy::Explicit, Some(false));
    assert_eq!(
        (first, third, small),
        (before, before, 0),
        "with the option off the held log's commits file their bursts"
    );
    let [before, first, third, small] = run(
        "buffered-burst-filed",
        supdb::SyncPolicy::EveryN(u32::MAX),
        Some(true),
    );
    assert_eq!(
        (first, third, small),
        (before, before, 0),
        "the option lends nothing under a policy that is not the held log"
    );
}

/// As the options stand, a buffered burst's batches are filed by their
/// commits, the ones after the first as the first is: none is lent to the
/// upkeep thread and no commit holds for it. The batches here are within a
/// hundredth of the store's keys.
#[test]
fn a_default_burst_is_filed_by_its_commits() {
    let d = dir("default-burst-filed");
    let mut db = Db::create(
        &d,
        Options {
            sync: supdb::SyncPolicy::EveryN(u32::MAX),
            upkeep: supdb::Upkeep::Background(1),
            partition_bytes: Some(256 << 10),
            seal_max_pct: 0,
            ..common::options()
        },
    )
    .unwrap();
    let keys = 100_000u32;
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    for k in 0..keys {
        db.append(&key(k), b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert!(db.levels().0 > 0, "partitions for the forms to hang on");
    let mut want: HashMap<u32, String> = HashMap::new();
    // Reads around: a scan over the store.
    let mut n = 0u32;
    db.scan(&key(0), 100, kv(&mut |_, _| n += 1)).unwrap();
    assert_eq!(n, 100);
    let (holds, lent) = (db.upkeep_counts()[4], db.upkeep_behind_writes());
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    for round in 0..4u32 {
        for _ in 0..300 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let k = (x % keys as u64) as u32;
            db.put(&key(k), format!("b{round}").as_bytes());
            want.insert(k, format!("b{round}"));
        }
        db.commit().unwrap();
        assert_eq!(
            (db.upkeep_counts()[4], db.upkeep_behind_writes()),
            (holds, lent),
            "commit {round}: nothing lent and nothing held for"
        );
    }
    let mut seen = 0u32;
    db.scan(
        &key(0),
        keys as usize,
        kv(&mut |k, v| {
            let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
            let expect = want.get(&kn).map_or("0", |s| s.as_str());
            assert_eq!(std::str::from_utf8(v).unwrap(), expect, "key {kn}");
            seen += 1;
        }),
    )
    .unwrap();
    assert_eq!(seen, keys);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The first batch after a scan, filed in the commit on the writer's own
/// path, files into the forms that stand and builds nothing -- neither the
/// settle's builds nor the commit's fill -- for the walks after it to build
/// (`Options::forms_settle_builds_filed` off); with the option on the
/// commit builds them. Every write reads back through the writer and
/// through a handle, after it and after the batches that follow.
#[test]
fn a_burst_filed_in_the_commit_leaves_its_builds_to_the_walk() {
    for filed in [false, true] {
        let d = dir(&format!("settle-builds-filed-{filed}"));
        let opts = Options {
            upkeep: supdb::Upkeep::Background(1),
            upkeep_inline_bursts: true,
            sync: supdb::SyncPolicy::EveryN(u32::MAX),
            partition_bytes: Some(256 << 10),
            seal_max_pct: 0,
            forms_settle_builds_filed: filed,
            ..common::options()
        };
        assert!(opts.forms_settle_every && opts.forms_settle_builds);
        let mut db = Db::create(&d, opts).unwrap();
        let keys = 20_000u32;
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        for k in 0..keys {
            db.append(&key(k), b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(db.levels().0 > 0, "partitions for the forms to hang on");
        let live = db.reader().unwrap();
        let mut want: HashMap<u32, String> = HashMap::new();
        let check = |db: &Db, want: &HashMap<u32, String>, when: &str| {
            let verify = |k: &[u8], v: &[u8], who: &str| {
                let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                let got = std::str::from_utf8(v).unwrap();
                let expect = want.get(&kn).map_or("0", |s| s.as_str());
                assert_eq!(got, expect, "key {kn} {when} through {who}, filed {filed}");
            };
            let mut seen = 0u32;
            db.scan(
                &key(0),
                keys as usize,
                kv(&mut |k, v| {
                    verify(k, v, "the writer");
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, keys, "every key {when} through the writer");
            let r = db.reader().unwrap();
            let mut seen = 0u32;
            r.scan(
                &key(0),
                keys as usize,
                kv(&mut |k, v| {
                    verify(k, v, "a handle");
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, keys, "every key {when} through a handle");
        };
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let mut write = |db: &mut Db, want: &mut HashMap<u32, String>, n: usize, v: &str| {
            for _ in 0..n {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                db.put(&key(k), v.as_bytes());
                want.insert(k, v.to_string());
            }
            db.commit().unwrap();
        };
        // Reads around, and nothing unsealed: the first batch after the
        // scan is filed in the commit, into blocks none of which holds a
        // form.
        check(&db, &want, "before any write");
        let built = (db.settle_built(), db.blocks_built().1);
        let passes = db.upkeep_counts()[0];
        write(&mut db, &mut want, 300, "a");
        assert_eq!(
            db.upkeep_counts()[0],
            passes,
            "no pass of the thread filed it"
        );
        let by_commit = (db.settle_built() - built.0) + (db.blocks_built().1 - built.1);
        if filed {
            assert!(by_commit > 0, "the commit built the blocks it filed into");
        } else {
            assert_eq!(
                by_commit, 0,
                "the commit built none of the blocks it filed into"
            );
        }
        // A batch after scans over forms, and two with no scan between
        // them, the second over the pace's share and filed in the commit
        // with its builds.
        check(&db, &want, "after the first batch");
        write(&mut db, &mut want, 300, "b");
        check(&db, &want, "after the second batch");
        write(&mut db, &mut want, 300, "c");
        write(&mut db, &mut want, 300, "d");
        check(&db, &want, "after a burst of two");
        drop(live);
        db.close().unwrap();
    }
}

/// A commit that syncs lends the same burst, option or no option: the
/// thread works through the fsync, and holds for nothing. The forms stand
/// at the commit's position once the thread has run. The pace a syncing
/// commit's burst takes in core is off here, since it counts a hold for
/// every paced commit, and is its own test's
/// (`a_syncing_commits_burst_batches_are_paced_behind_the_thread`).
#[test]
fn a_commit_that_syncs_lends_its_burst_to_the_thread() {
    let d = dir("upkeep-inline-bursts-durable");
    let opts = Options {
        upkeep: supdb::Upkeep::Background(1),
        upkeep_inline_bursts: true,
        upkeep_pace_syncs_bp: 0,
        partition_bytes: Some(256 << 10),
        seal_max_pct: 0,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let keys = 20_000u32;
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    for k in 0..keys {
        db.append(&key(k), b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert!(db.levels().0 > 0, "partitions for the forms to hang on");
    let live = db.reader().unwrap();
    let mut want: HashMap<u32, String> = HashMap::new();
    let mut sink = 0usize;
    // A handle's scan: reads around, and a scan since the writer's last
    // maintenance, so the commit's own rules file the batch -- on the
    // thread, since the commit syncs.
    live.scan(&key(0), keys as usize, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    for _ in 0..300 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let k = (x % keys as u64) as u32;
        db.put(&key(k), b"a");
        want.insert(k, "a".to_string());
    }
    assert_eq!(
        db.forms_position(),
        usize::MAX,
        "nothing maintained before the burst"
    );
    db.commit().unwrap();
    db.settle().unwrap();
    assert!(
        db.upkeep_counts()[0] > 0,
        "the thread's pass filed the burst"
    );
    assert_eq!(db.upkeep_counts()[4], 0, "and the commit held for nothing");
    assert_ne!(
        db.forms_position(),
        usize::MAX,
        "and published the forms at the commit's position"
    );
    let mut seen = 0u32;
    live.scan(
        &key(0),
        keys as usize,
        kv(&mut |k, v| {
            let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
            let expect = want.get(&kn).map_or("0", |s| s.as_str());
            assert_eq!(std::str::from_utf8(v).unwrap(), expect, "key {kn}");
            seen += 1;
        }),
    )
    .unwrap();
    assert_eq!(seen, keys);
    std::hint::black_box(sink);
}

/// A piece sealed while a merge of its range runs is kept across the
/// merge's publish, under a new partition over the same range. The ranks
/// it was given at its own publish -- each key's cut in the partition it
/// was aligned to -- were taken against the partition the merge replaced,
/// and against the new one every cut below a key the merge folded in is
/// behind by that key. A block built through a stale cut emits the
/// piece's key where the old partition had it. The oracle test reached
/// this in about one run in twenty as an assertion under the checked
/// profile, once the seal's timing put a piece inside a merge; here the
/// merge is held before its landing (`Db::hold_merge_landing`) until the
/// piece has published, so the piece is published while the merge runs
/// every time -- a long merge and a short seal were the bet before, and
/// the bet lost once under the gate's load -- and the pieces the merge
/// folds in carry new keys below the kept piece's, so the old ranks are
/// wrong by ten.
#[test]
fn a_piece_kept_across_a_merge_is_ranked_against_the_partition_it_meets() {
    let d = dir("kept-piece-ranks");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 20),
        l0_trigger: 2,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    let between = |k: u32, i: u32| format!("key-{k:06}x{i}").into_bytes();
    let put = |db: &mut Db, model: &mut BTreeMap<Vec<u8>, Vec<Vec<u8>>>, k: &[u8], v: &str| {
        db.append(k, v.as_bytes());
        model
            .entry(k.to_vec())
            .or_default()
            .push(v.as_bytes().to_vec());
    };
    for k in 0..400_000 {
        put(&mut db, &mut model, &key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "one partition over every key");
    // Two pieces over keys the partition holds, so the range is merged
    // rather than promoted, each with new keys below the third piece's.
    for i in 0..10 {
        put(&mut db, &mut model, &key(1000 + i), "a");
        put(&mut db, &mut model, &between(1000, i), "a");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    for i in 0..10 {
        put(&mut db, &mut model, &key(2000 + i), "b");
        put(&mut db, &mut model, &between(2000, i), "b");
    }
    db.commit().unwrap();
    // The second piece's landing starts the merge; held before its
    // landing, the merge stays in flight until the test lets it go.
    db.hold_merge_landing(true);
    db.seal().unwrap();
    // The third piece: keys the partition holds and keys between them.
    // Its seal waits for the second piece's publish, whose landing then
    // starts the merge on the segment work's thread -- a few fsyncs after
    // the publish the writer waited for, so the start is polled for -- and
    // that thread lands this piece after it, so the merge is running when
    // this piece lands.
    for i in 0..10 {
        put(&mut db, &mut model, &key(3000 + i), "c");
        put(&mut db, &mut model, &between(3000, i), "c");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    let t = std::time::Instant::now();
    while !db.in_flight().1 && t.elapsed() < std::time::Duration::from_secs(10) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        db.in_flight().1,
        "the merge did not start at the second piece's landing"
    );
    // A commit joins a finished seal and leaves a running merge alone:
    // the third piece is published, and ranked, under the old partition.
    while db.in_flight().0 {
        db.commit().unwrap();
        std::thread::yield_now();
    }
    assert!(
        db.in_flight().1,
        "the merge finished before the third piece was published; the case was not reached"
    );
    assert_eq!(db.levels(), (1, 3));
    db.hold_merge_landing(false);
    db.settle().unwrap();
    assert_eq!(
        db.levels(),
        (1, 1),
        "a new partition, and the third piece kept over it"
    );
    let mut seen: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| seen.entry(k.to_vec()).or_default().push(v.to_vec())),
    )
    .unwrap();
    assert_eq!(seen.len(), model.len(), "the scan's key count");
    assert!(seen == model, "the scan disagrees with the model");
    // Short scans from inside the blocks the kept piece's keys land in,
    // which are built from those keys' cuts.
    for k in [2990u32, 2999, 3000, 3004, 3009, 3010] {
        let from = key(k);
        let mut got: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
        db.scan(
            &from,
            20,
            kv(&mut |k, v| match got.last_mut() {
                Some((last, vals)) if last.as_slice() == k => vals.push(v.to_vec()),
                _ => got.push((k.to_vec(), vec![v.to_vec()])),
            }),
        )
        .unwrap();
        let want: Vec<(Vec<u8>, Vec<Vec<u8>>)> = model
            .range(from.clone()..)
            .take(20)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert!(
            got == want,
            "a scan of twenty from {} disagrees with the model",
            String::from_utf8_lossy(&from)
        );
    }
}

/// A handle's scan snapshot is the sorted keys of the memtables, and it
/// stands across a publish that leaves them: a
/// merge's landing, which changes the segments alone, and a seal's, whose
/// frozen table leaves with its base. The look that carries the writer's
/// tables kept it across both; the look with no tables to carry -- the
/// writer on the merge paths, every reader handle -- dropped it at each, and
/// the scan after sorted every unsealed key again: one to three builds of
/// 50-60 ms inside the pass after the lag sweep's full rewrite at ten
/// million keys under 1.25 GiB, beside the merge chain's landings.
///
/// The merge is held before its landing (`Db::hold_merge_landing`) while
/// the unsealed keys are written and scanned, so the snapshot is built
/// over a state the landing then replaces, every run; the seal likewise
/// (`Db::hold_seal_landing`). No landing is a build, and the scans answer
/// as the model before the publish, after it, and after writes filed into
/// the snapshot that stood.
#[test]
fn a_scan_snapshot_stands_across_a_publish_that_leaves_the_memtables() {
    for (label, block_cache) in [("stands", false), ("stands-cache", true)] {
        let d = dir(&format!("snap-stands-{label}"));
        let opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(64 << 20),
            l0_trigger: 2,
            scan_block_cache: block_cache,
            // The builds counted below are the scans' own.
            forms_settle_backlog_pct: 0,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:06}");
        let between = |k: u32, i: u32| format!("key-{k:06}x{i}");
        for k in 0..6000 {
            m.append(&mut db, &key(k), "p");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        assert_eq!(db.levels(), (1, 0), "{label}: one partition over every key");
        // Two pieces over keys the partition holds, so the range is merged
        // and not promoted; the second's landing starts the merge, held
        // before its own.
        for i in 0..10 {
            m.append(&mut db, &key(1000 + i), "a");
            m.append(&mut db, &between(1000, i), "a");
        }
        db.commit().unwrap();
        db.seal().unwrap();
        for i in 0..10 {
            m.append(&mut db, &key(2000 + i), "b");
            m.append(&mut db, &between(2000, i), "b");
        }
        db.commit().unwrap();
        db.hold_merge_landing(true);
        db.seal().unwrap();
        let t = std::time::Instant::now();
        while !db.in_flight().1 && t.elapsed() < std::time::Duration::from_secs(10) {
            db.commit().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(db.in_flight().1, "{label}: the merge did not start");
        while db.in_flight().0 {
            db.commit().unwrap();
            std::thread::yield_now();
        }
        // The unsealed keys the snapshot is of: keys the partition holds,
        // keys the pieces hold, and new ones between and past them.
        for k in (0..6000u32).step_by(13) {
            m.append(&mut db, &key(k), "u");
        }
        for i in 0..10 {
            m.append(&mut db, &between(1000, i), "u");
            m.append(&mut db, &between(4000, i), "n");
            m.append(&mut db, &key(7000 + i), "n");
        }
        db.commit().unwrap();
        m.check(&db, &format!("{label}: the writer before the landing"));
        let reader = db.reader().unwrap();
        m.check(&reader, &format!("{label}: a handle before the landing"));
        assert!(
            db.in_flight().1,
            "{label}: the merge landed before the snapshot was built; the case was not reached"
        );
        // Writes between the scans and the landing: keys created since the
        // snapshot and updates of keys it holds, read by a scan of the
        // writer's and the handle's, so the lists of keys since the
        // snapshot and of slots written since its runs are not empty at
        // the landing; and then more, read by no scan, which the stood
        // snapshot takes from the log where its look left it.
        for i in 0..10 {
            m.append(&mut db, &between(6000, i), "pre");
        }
        for k in (11..6000u32).step_by(29) {
            m.append(&mut db, &key(k), "pre");
        }
        db.commit().unwrap();
        m.check_one(
            &db,
            b"",
            usize::MAX,
            &format!("{label}: the writer after the pre-writes"),
        );
        m.check_one(
            &reader,
            b"",
            usize::MAX,
            &format!("{label}: a handle after the pre-writes"),
        );
        for i in 0..10 {
            m.append(&mut db, &between(6100, i), "pre2");
        }
        for k in (13..6000u32).step_by(31) {
            m.append(&mut db, &key(k), "pre2");
        }
        db.commit().unwrap();
        let (builds, stood) = (db.snapshot_builds(), db.snapshots_stood());
        assert!(builds > 0, "{label}: a snapshot was built");
        // The landing: the segments change and the memtables do not.
        db.hold_merge_landing(false);
        // The wait is for the landing itself, the pieces gone: the merge's
        // count drops when the segment work takes the merge home, before
        // it joins the merge's thread and publishes the outputs, so a wait
        // on the count alone read the store before its landing, once under
        // the gate's load.
        let t = std::time::Instant::now();
        while (db.in_flight().1 || db.levels() != (1, 0))
            && t.elapsed() < std::time::Duration::from_secs(20)
        {
            db.commit().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!db.in_flight().1, "{label}: the merge did not land");
        assert_eq!(db.levels(), (1, 0), "{label}: the pieces merged");
        m.check(&db, &format!("{label}: the writer after the landing"));
        m.check(&reader, &format!("{label}: a handle after the landing"));
        assert_eq!(
            db.snapshot_builds(),
            builds,
            "{label}: nothing sorted again across the merge's landing"
        );
        // The handle's look has no tables to carry; the writer's has
        // them with the cache and carries the snapshot with them.
        let want = if block_cache { 1 } else { 2 };
        assert!(
            db.snapshots_stood() >= stood + want,
            "{label}: the snapshot stood for the writer and the handle: {} from {stood}",
            db.snapshots_stood()
        );
        // Writes after it: updates of keys the snapshot holds and keys
        // created since, filed into the snapshot that stood.
        for k in (5..6000u32).step_by(17) {
            m.append(&mut db, &key(k), "v");
        }
        for i in 0..10 {
            m.append(&mut db, &between(5000, i), "n2");
            m.append(&mut db, &key(7000 + i), "n2");
        }
        db.commit().unwrap();
        m.check(
            &db,
            &format!("{label}: the writer after writes over the stood snapshot"),
        );
        m.check(&reader, &format!("{label}: a handle after writes over it"));
        // A seal held before its landing: the freeze is the writer's own
        // publish and changes the memtables, so the scan after it builds;
        // the landing then retires the frozen table and leaves the live
        // one, and the snapshot stands without its base.
        db.hold_seal_landing(true);
        db.seal().unwrap();
        for k in (3..6000u32).step_by(19) {
            m.append(&mut db, &key(k), "w");
        }
        for i in 0..10 {
            m.append(&mut db, &between(3000, i), "n3");
        }
        db.commit().unwrap();
        m.check(&db, &format!("{label}: the writer over the frozen table"));
        m.check(&reader, &format!("{label}: a handle over the frozen table"));
        assert!(db.in_flight().0, "{label}: the seal is held");
        let (builds, stood) = (db.snapshot_builds(), db.snapshots_stood());
        db.hold_seal_landing(false);
        let t = std::time::Instant::now();
        while db.in_flight().0 && t.elapsed() < std::time::Duration::from_secs(20) {
            db.commit().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!db.in_flight().0, "{label}: the seal did not land");
        m.check(
            &db,
            &format!("{label}: the writer after the seal's landing"),
        );
        m.check(
            &reader,
            &format!("{label}: a handle after the seal's landing"),
        );
        assert_eq!(
            db.snapshot_builds(),
            builds,
            "{label}: nothing sorted again across the seal's landing"
        );
        assert!(
            db.snapshots_stood() > stood,
            "{label}: the snapshot stood without the landed table's base"
        );
        for k in (7..6000u32).step_by(23) {
            m.append(&mut db, &key(k), "x");
        }
        db.commit().unwrap();
        m.check(&db, &format!("{label}: the writer at the end"));
        m.check(&reader, &format!("{label}: a handle at the end"));
        drop(reader);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The scan snapshot is the sorted keys of everything unsealed, and a
/// handle that builds its own sorts all of them: at a hundred thousand
/// keys each updated once, 9 ms, paid again by every handle that reads
/// the same state. Published in the state, the first handle to want one
/// builds it and the rest adopt it.
#[test]
fn every_handle_after_the_first_adopts_the_snapshot_it_published() {
    let d = dir("share-snap");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        // The count of builds below assumes no commit refreshes the snapshot on
        // its own; the backlog bound would, so it is off here.
        forms_settle_backlog_pct: 0,
        share_snapshot: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    // Unsealed keys, which are what a snapshot holds.
    for k in (0..1500u32).step_by(3) {
        m.append(&mut db, &key(k), "v1");
    }
    db.commit().unwrap();
    let before = db.snapshot_builds();
    let mut sink = 0usize;
    let first = db.reader().unwrap();
    first
        .scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    assert_eq!(
        db.snapshot_builds(),
        before + 1,
        "the handle that wants one first builds it"
    );
    let mut others = Vec::new();
    for _ in 0..4 {
        let r = db.reader().unwrap();
        r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        others.push(r);
    }
    assert_eq!(
        db.snapshot_builds(),
        before + 1,
        "the handles after it adopt that one"
    );
    for (i, r) in others.iter().enumerate() {
        m.check(r, &format!("handle {i} over a snapshot it adopted"));
    }
}

/// A published snapshot stops where the memtable was when it was built,
/// and a handle that adopts it is typically past that point: the slots
/// created since stay in the handle's added list, keyed by the length
/// the snapshot it took covers rather than by the length it would have
/// built at. Getting that wrong loses exactly the newest keys, which no
/// scan of a store written and read in one go would show. The writer's
/// forms are off here so the handle has nothing but the snapshot to read
/// the memtable through: with them on, the short adoption was reached
/// only when the upkeep thread had made no pass to publish a longer
/// snapshot or the forms, one run in a hundred under load, and the
/// handle's empty added list -- its first scan reads no log -- lost the
/// newest keys there and nowhere else.
#[test]
fn a_handle_that_adopts_a_snapshot_sees_the_keys_written_past_it() {
    let d = dir("share-snap-past");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        share_snapshot: true,
        // Wide enough that the writes below leave the published snapshot
        // adoptable, which is what this test is about.
        snapshot_adopt_behind: 4096,
        commit_forms: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    for k in (0..1500u32).step_by(3) {
        m.append(&mut db, &key(k), "v1");
    }
    db.commit().unwrap();
    let mut sink = 0usize;
    let first = db.reader().unwrap();
    first
        .scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let published = db.snapshot_builds();
    // Keys the published snapshot cannot hold: some beyond its greatest,
    // some between the keys it has, and one it must stop reporting.
    for k in 1500..1700u32 {
        m.append(&mut db, &key(k), "v2");
    }
    for k in (1..1500u32).step_by(7) {
        m.append(&mut db, &key(k), "v2");
    }
    m.delete(&mut db, &key(9));
    db.commit().unwrap();
    let next = db.reader().unwrap();
    // The scan the model's check fails on first when the handle streams
    // the adopted snapshot's copy of a key the last commit rewrote: named
    // here with the key's every source, since the check's own message
    // says only which value came back.
    let mut got: Vec<(String, String)> = Vec::new();
    next.scan(
        key(0).as_bytes(),
        2,
        kv(&mut |k, v| {
            got.push((
                String::from_utf8_lossy(k).into_owned(),
                String::from_utf8_lossy(v).into_owned(),
            ))
        }),
    )
    .unwrap();
    let want: Vec<(String, String)> = [(0, "v0"), (0, "v1"), (1, "v0"), (1, "v2")]
        .iter()
        .map(|(k, v)| (key(*k), v.to_string()))
        .collect();
    if got != want {
        let k1 = key(1);
        panic!(
            "the handle's first scan streamed {got:?} for {want:?}; handle: {}; writer: {}; \
             forms at {} (MAX is unset), builds {} (published at {published}), handle forms \
             (forms, bytes, takes, complete) {:?}, kinds clean/sparse/copies/wide {:?}, upkeep \
             counts {:?}",
            next.debug_key(k1.as_bytes()),
            db.debug_key(k1.as_bytes()),
            db.forms_position(),
            db.snapshot_builds(),
            next.canonical_forms(),
            next.block_cache_kinds(),
            db.upkeep_counts(),
        );
    }
    m.check(
        &next,
        "a handle over a snapshot from before the last writes",
    );
    assert_eq!(
        db.snapshot_builds(),
        published,
        "and it read them without building one of its own"
    );
}

/// A snapshot carried forward rather than sorted again: the batch written
/// since it was built is sorted on its own and merged into the run, which
/// is what an immutable batch costs once. The merge has to fold as the
/// build's sort does: a key the frozen memtable holds and a live write
/// then touches is one key with two slots, and left as two entries the
/// merge path emits the frozen values and drops the live ones.
#[test]
fn a_snapshot_carried_forward_folds_a_live_write_onto_a_frozen_key() {
    carry_model(true);
}

/// The same on the merge path, where the snapshot's runs are what a scan
/// walks rather than the bounds of a block it builds: a key left in the
/// run twice is emitted twice there, which the block path does not show.
#[test]
fn a_snapshot_carried_forward_on_the_merge_path_folds_it_too() {
    carry_model(false);
}

/// The extension orders its batch by the keys' prefix words and finds
/// each key's place from the last one's, by a gallop where the batch is
/// sparse in the run and a walk where it is dense (`Snapshot::extend`).
/// Neither raises anything when wrong: a key put in the wrong gap of
/// the run is a scan out of order, and a tie the prefix words cannot
/// settle is a batch in insertion order. So both shapes are scanned
/// against the model: a batch of a dozen keys spread a hundred and fifty
/// run keys apart, extended onto the seal's snapshot of two thousand --
/// the gallop, doubling several times and searching inside its last
/// span -- then a batch of thousands, half of them alike through sixteen
/// bytes and written out of order, half between the run's keys, carried
/// forward by the walk. Keys of every batch are checked at every start.
fn extend_order_model(block_cache: bool) {
    extend_order_model_with(block_cache)
}

fn extend_order_model_with(block_cache: bool) {
    let d = dir(&format!("extend-order-{block_cache}"));
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        scan_block_cache: block_cache,
        scan_cache_ahead: false,
        share_snapshot: true,
        // The seal's copy is what is tested, and nothing scans the
        // store before its seal: built whatever the reads
        // (`Options::seal_snapshot_far`).
        seal_snapshot_far: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:06}");
    for k in (0..6000u32).step_by(3) {
        m.append(&mut db, &key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    assert!(db.levels().0 > 1, "several partitions");
    // The run: the seal's snapshot over a frozen table of two thousand
    // keys, the seal held short of its landing so the run stands.
    for k in (0..6000u32).step_by(3) {
        m.append(&mut db, &key(k), "f");
    }
    db.commit().unwrap();
    db.hold_seal_landing(true);
    db.seal().unwrap();
    assert!(db.in_flight().0, "a seal in flight");
    wait_for("the seal's snapshot", || {
        db.seal_snapshots() > 0 || !db.in_flight().0
    });
    let (b0, e0) = (db.snapshot_builds(), db.snapshot_extends());
    // Sparse: a key just above every four hundred and fiftieth run key.
    for k in (0..6000u32).step_by(450) {
        m.append(&mut db, &format!("{}x", key(k)), "s");
    }
    db.commit().unwrap();
    let mut sink = 0usize;
    db.scan(key(0).as_bytes(), 100, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    assert_eq!(
        (db.snapshot_builds() - b0) + (db.snapshot_extends() - e0),
        1,
        "the sparse batch is one extension of the seal's snapshot, or one sort"
    );
    m.check(&db, "a sparse batch galloped into the run");
    // Dense, and more than a snapshot may lack before a scan carries it
    // forward: keys between the run's, and keys alike through sixteen
    // bytes in an order that is not theirs.
    let (b1, e1) = (db.snapshot_builds(), db.snapshot_extends());
    for k in (1..6000u32).step_by(3) {
        m.append(&mut db, &key(k), "d");
    }
    let tie = |i: u32| format!("tiekey-000000000{i:05}");
    let mut x = 7u32;
    for _ in 0..2600 {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        m.append(&mut db, &tie((x >> 8) % 100_000), "t");
    }
    db.commit().unwrap();
    db.scan(key(0).as_bytes(), 100, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    assert_eq!(
        db.snapshot_builds(),
        b1,
        "carried forward, not sorted again"
    );
    assert_eq!(db.snapshot_extends(), e1 + 1, "by one walk");
    m.check(
        &db,
        "a dense batch alike through sixteen bytes walked into the run",
    );
    db.hold_seal_landing(false);
}

#[test]
fn the_extension_gallops_a_sparse_batch_and_walks_a_dense_one_into_the_run() {
    extend_order_model(true);
}

#[test]
fn the_extension_orders_a_batch_alike_through_sixteen_bytes_on_the_merge_path() {
    extend_order_model(false);
}

/// The extension's batch pushed without the fold's compare: the same
/// model through the
/// sparse gallop, the dense walk with keys alike through sixteen bytes,
/// and the run walked to its end, where the rest of the batch is pushed
/// without reading a key, on both scan paths; and the carry over a
/// frozen table's own snapshot, an extension of an empty run whose live
/// writes fold onto the frozen keys in the merge after it and not in the
/// extension, under the order a checked build asserts at every push.
/// A scan's extension of its own live run, the route the lag sweep's
/// first scans take (`refresh_snapshot_to`): the batch past the keys
/// held, so the walk is the dense one, into a run of interleaved keys
/// with some alike through sixteen bytes, then a batch above every key
/// -- the run walked to its end at the batch's first key, the rest
/// pushed without a read -- and one below every key. Each scan extends
/// and none sorts again, and the model holds the answer on either path.
fn extend_live_run_model(block_cache: bool) {
    let d = dir(&format!("extend-live-{block_cache}"));
    let opts = Options {
        seal_bytes: 256 << 20,
        partition_bytes: Some(2 << 10),
        scan_block_cache: block_cache,
        scan_cache_ahead: false,
        share_snapshot: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:06}");
    for k in (0..12000u32).step_by(3) {
        m.append(&mut db, &key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    assert!(db.levels().0 > 1, "several partitions");
    let mut sink = 0usize;
    let mut scan = |db: &mut Db| {
        db.scan(key(0).as_bytes(), 100, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
    };
    // The run: a sort of the live keys, at the first scan over them.
    for k in (1..12000u32).step_by(3) {
        m.append(&mut db, &key(k), "a");
    }
    db.commit().unwrap();
    let (b0, l0) = (db.snapshot_builds(), db.snapshot_lean_builds());
    scan(&mut db);
    assert_eq!(db.snapshot_builds(), b0 + 1, "the run is one sort");
    assert_eq!(
        db.snapshot_lean_builds(),
        l0 + 1,
        "a hash table's keys lie in its order: the lean build takes them"
    );
    let (b1, e1) = (db.snapshot_builds(), db.snapshot_extends());
    // Dense, past the run's count: keys between the run's, and keys
    // alike through sixteen bytes in an order that is not theirs.
    for k in (2..12000u32).step_by(3) {
        m.append(&mut db, &key(k), "b");
    }
    let tie = |i: u32| format!("tiekey-000000000{i:05}");
    let mut x = 11u32;
    for _ in 0..1500 {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        m.append(&mut db, &tie((x >> 8) % 100_000), "t");
    }
    db.commit().unwrap();
    scan(&mut db);
    assert_eq!(
        (db.snapshot_builds(), db.snapshot_extends()),
        (b1, e1 + 1),
        "a dense batch walked into the run, not sorted again"
    );
    m.check(&db, "a dense batch walked into a live run");
    // Above every key, more of them than the run holds: the walk passes
    // the run at the batch's first key.
    for k in 0..14000u32 {
        m.append(&mut db, &format!("zz-{k:06}"), "z");
    }
    db.commit().unwrap();
    scan(&mut db);
    assert_eq!(
        (db.snapshot_builds(), db.snapshot_extends()),
        (b1, e1 + 2),
        "a batch above the run extends it"
    );
    m.check(&db, "a batch above every key of the run");
    // Below every key: the run stands whole after the batch.
    for k in 0..30000u32 {
        m.append(&mut db, &format!("aa-{k:06}"), "y");
    }
    db.commit().unwrap();
    scan(&mut db);
    assert_eq!(
        (db.snapshot_builds(), db.snapshot_extends()),
        (b1, e1 + 3),
        "a batch below the run extends it"
    );
    m.check(&db, "a batch below every key of the run");
}

#[test]
fn a_scan_extends_its_live_run_without_the_fold_compare() {
    extend_live_run_model(true);
    extend_live_run_model(false);
}

/// The lean build over an ordered table, a direct run in progress: with
/// short keys every key is read
/// in the run's stream, and with keys of a kilobyte most block seams
/// fall inside one and the key is copied apart from the stream, past
/// the bias, so the table's keys do not lie in its entries' order. The
/// snapshot copies them in that order either way, and the model holds.
fn lean_ordered_model(n: u32, val: usize, pad: usize) {
    let d = dir(&format!("lean-ordered-{n}-{val}-{pad}"));
    let opts = Options {
        seal_bytes: 256 << 20,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let v = "v".repeat(val);
    let pad = "k".repeat(pad);
    for k in 0..n {
        m.append(&mut db, &format!("key-{k:08}{pad}"), &v);
        if k % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    let (b0, l0) = (db.snapshot_builds(), db.snapshot_lean_builds());
    let mut sink = 0usize;
    db.scan(b"key-", 100, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    assert_eq!(
        (db.snapshot_builds() - b0, db.snapshot_lean_builds() - l0),
        (1, 1),
        "the scan's sort of the ordered table is a lean one"
    );
    m.check(&db, "a lean snapshot of an ordered table");
}

#[test]
fn the_lean_snapshot_of_an_ordered_table_takes_its_copied_keys_too() {
    lean_ordered_model(2000, 100, 0);
    lean_ordered_model(20000, 100, 900);
}

fn carry_model(block_cache: bool) {
    carry_model_with(block_cache)
}

fn carry_model_with(block_cache: bool) {
    let d = dir(&format!("extend-snap-{block_cache}"));
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        scan_block_cache: block_cache,
        scan_cache_ahead: false,
        share_snapshot: true,
        // The seal's copy is what is tested, and nothing scans the
        // store before its seal: built whatever the reads
        // (`Options::seal_snapshot_far`).
        seal_snapshot_far: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:06}");
    for k in (0..6000u32).step_by(3) {
        m.append(&mut db, &key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    assert!(db.levels().0 > 1, "several partitions");
    // A seal that is not landed, so the snapshot is built over a frozen
    // memtable and a live one both: held before its segments are written,
    // since a landing between the two scans below replaces the frozen
    // table and the snapshot with it, and the landing waits for no fsync
    // now, so it came inside the scans on a loaded machine.
    for k in (0..6000u32).step_by(6) {
        m.append(&mut db, &key(k), "f");
    }
    db.commit().unwrap();
    db.hold_seal_landing(true);
    db.seal().unwrap();
    assert!(db.in_flight().0, "a seal in flight");
    // The seal's own snapshot published before anything here makes one,
    // so the first snapshot below is that
    // one extended over the live keys, or sorted from nothing where the
    // seal has landed already -- one either way. Left to race, a
    // snapshot sorted before the seal's publish was switched for the
    // seal's at the scan after, and counted twice.
    let t = std::time::Instant::now();
    while db.seal_snapshots() == 0 && db.in_flight().0 {
        assert!(
            t.elapsed() < std::time::Duration::from_secs(30),
            "the seal published no snapshot"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let (b0, e0) = (db.snapshot_builds(), db.snapshot_extends());
    for k in (0..6000u32).step_by(12) {
        m.append(&mut db, &key(k), "l0");
    }
    db.commit().unwrap();
    let mut sink = 0usize;
    db.scan(key(0).as_bytes(), 6000, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let built = db.snapshot_builds();
    let extended = db.snapshot_extends();
    assert_eq!(
        (built - b0) + (extended - e0),
        1,
        "the first one is sorted, or extends the seal's"
    );
    // More new slots than a snapshot may lack before a scan renews it.
    // Half of these are live writes onto keys only the frozen table
    // holds, which is the fold; the rest are keys nothing holds yet.
    for k in (0..6000u32).step_by(6) {
        m.append(&mut db, &key(k), "l1");
    }
    m.delete(&mut db, &key(18));
    for k in 6000..13000u32 {
        m.append(&mut db, &key(k), "l1");
    }
    db.commit().unwrap();
    db.scan(key(0).as_bytes(), 6000, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    assert_eq!(
        db.snapshot_builds(),
        built,
        "the second is carried forward, not sorted again"
    );
    assert_eq!(db.snapshot_extends(), extended + 1, "by one merge");
    m.check(&db, "a snapshot carried forward over a frozen memtable");
    db.hold_seal_landing(false);
}

/// The maintenance regime is the store's behaviour, not a setting: the
/// canonical forms cost the writer at every commit and are read by
/// whoever holds a handle, so they pay where several read and lose where
/// the writer reads its own store -- 1.280x and 1.441x of the arm without
/// them on the threaded scan mix, 0.849x and 0.879x on ycsb-E. The writer
/// maintains them once a handle its caller made is live, and not before.
#[test]
fn the_writer_maintains_the_forms_once_a_reader_handle_is_live() {
    let d = dir("regime-readers");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        // The regime this test is about, which is the arm rather than the
        // default: the default maintains wherever anything has scanned,
        // since with the snapshot shared the forms cost the writer's own
        // reads nothing.
        forms_from_reader_scans: 1,
        // The commit's own maintenance, step by step: on the thread, which
        // commit a pass files is the thread's timing.
        upkeep: supdb::Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let mut sink = 0usize;
    // The writer reading its own store: it scans, it writes, it commits,
    // and nothing is maintained, because there is nobody to read it.
    for round in 0..3 {
        for k in (0..1500u32).step_by(5) {
            m.append(&mut db, &key(k), "vw");
        }
        db.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        db.commit().unwrap();
        assert_eq!(
            db.canonical_forms().0,
            0,
            "round {round}: nothing maintained for the writer alone"
        );
    }
    // A handle the caller holds, scanning: from the next commit the
    // writer keeps the forms current for it.
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    for k in (1..1500u32).step_by(7) {
        m.append(&mut db, &key(k), "vr");
    }
    db.commit().unwrap();
    assert!(
        db.canonical_forms().0 > 0,
        "maintained once a handle is live"
    );
    m.check(&r, "a reader over the forms the writer maintains for it");
    // The evidence is the store's rather than the state's, so a seal
    // carries it: a store being read through handles goes on being read,
    // and kept per state the threaded scan mix at three hundred thousand
    // keys measured 1.49x for the arm that maintains regardless, because
    // a seal lands there often enough that the writer commits several
    // times before a handle reads again. Nothing has to forget, since a
    // commit with no scan since the last one maintains nothing anyway.
    let r2 = db.reader().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    for k in (2..1500u32).step_by(11) {
        m.append(&mut db, &key(k), "vg");
    }
    r2.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.commit().unwrap();
    assert!(
        db.canonical_forms().0 > 0,
        "the state after the seal keeps what the store learned"
    );
    m.check(&r2, "a reader over the state a seal published");
}

/// The writer's own handle reads none of the canonical forms it
/// maintains: it builds its own, and answers a write it has staged past
/// the commit the forms were settled at.
#[test]
fn the_writers_own_handle_builds_its_own_forms() {
    {
        let d = dir("wforms-off");
        let opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(2 << 10),
            l0_trigger: 64,
            scan_block_cache: true,
            scan_cache_ahead: false,
            // Maintained for the writer alone, which is the case this is
            // about: with the default the writer's own scans start it too,
            // but only once a handle the caller made has scanned.
            forms_from_reader_scans: 0,
            // The commit's own maintenance, step by step: on the thread, which
            // commit a pass files is the thread's timing.
            upkeep: supdb::Upkeep::Inline,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in 0..1500u32 {
            m.append(&mut db, &key(k), "v0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        assert!(db.levels().0 > 1, "several partitions");
        let mut sink = 0usize;
        // A handle the forms are published for, a scan over the state so
        // the commit after it has something to maintain for, then writes,
        // then the commit that maintains.
        let _handle = db.reader().unwrap();
        db.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        for k in (0..1500u32).step_by(5) {
            m.append(&mut db, &key(k), "vw");
        }
        db.commit().unwrap();
        assert!(db.canonical_forms().0 > 0, "the commit maintained forms");
        let before = db.form_takes();
        m.check(&db, "the writer over the forms it maintains");
        let took = db.form_takes() - before;
        assert_eq!(took, 0, "the writer builds its own");
        // Staged past that commit: the scan builds its own and must
        // answer the staged value.
        m.append(&mut db, &key(7), "staged");
        let before = db.form_takes();
        m.check(&db, "the writer with a write staged past the forms");
        assert_eq!(
            db.form_takes() - before,
            0,
            "a form settled at the last commit cannot carry a staged write"
        );
        db.commit().unwrap();
        m.check(&db, "committed");
    }
}

/// EXPERIMENT: the seal capped by a share of the store, so a store
/// smaller than `seal_bytes` cannot hold the whole of itself unsealed.
/// The cap engages only once something has been sealed, since a store of
/// no bytes has no share to take, which is why a first load runs
/// uncapped.
#[test]
fn a_store_below_the_seal_floor_still_seals_once_it_has_bytes() {
    // Values big enough that a few thousand keys clear `SEAL_CAP_FLOOR`
    // without the test writing for a second.
    let val = "v".repeat(400);
    let key = |k: u32| format!("key-{k:06}");
    let run = |cap: usize| -> (usize, usize) {
        let d = dir(&format!("sealcap-{cap}"));
        let opts = Options {
            // Far above anything this test writes, so the cap is the only
            // thing that can seal it.
            seal_bytes: 32 << 20,
            seal_max_pct: cap,
            partition_bytes: Some(2 << 20),
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        for k in 0..9000u32 {
            db.append(key(k).as_bytes(), val.as_bytes());
            if k % 500 == 499 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let after_load = db.levels().0;
        // Updates to a store that now has bytes: the capped arm seals
        // through them, the uncapped one holds them all.
        for k in (0..9000u32).step_by(2) {
            db.append(key(k).as_bytes(), val.as_bytes());
            if k % 500 == 498 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        // The seal runs on its own thread and is published when a commit
        // finds it finished: counted before it is joined, the piece was
        // there or not by the disk's timing, one run in three.
        db.settle().unwrap();
        let sealed = db.levels().1;
        assert!(after_load > 0, "cap {cap}: the load left partitions");
        (after_load, sealed)
    };
    let (_, uncapped) = run(0);
    let (_, capped) = run(10);
    assert_eq!(
        uncapped, 0,
        "uncapped, the memtable holds every update: it is far below `seal_bytes`"
    );
    assert!(
        capped > 0,
        "capped, the updates seal once they pass a share of the store; got {capped}"
    );
}

/// The seal is sized by the key and value bytes the store holds, which
/// every segment records in its superblock, and not by the partitions'
/// file bytes, which move with the record format: the same writes in
/// compact records and in full ones seal at one threshold, and a reopened
/// store reads the recorded payload back rather than estimating it. The
/// load goes through ordered ingest's segment and the updates through the
/// WAL, a seal and a merge, so each writer of a partition is asked.
#[test]
fn the_seal_is_sized_by_the_data_and_not_by_the_file() {
    let val = "v".repeat(100);
    let key = |k: u32| format!("{k:016}");
    // Enough that a tenth of the store clears `SEAL_CAP_FLOOR`, so the
    // threshold is the cap's and moves with the size it is taken from.
    let n = 80_000u32;
    let run = |compact: bool| -> (u64, u64, usize) {
        let d = dir(&format!("sealdata-{compact}"));
        let opts = Options {
            segment: supdb::SegmentOptions {
                compact_records: compact,
                ..Default::default()
            },
            ..common::options()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for k in 0..n {
            db.append(key(k).as_bytes(), val.as_bytes());
            if k % 1000 == 999 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        for k in (0..n).step_by(4) {
            db.append(key(k).as_bytes(), val.as_bytes());
            if k % 1000 == 996 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let (file, data) = db.sized_bytes();
        let threshold = db.seal_threshold();
        drop(db);
        let db = Db::open(&d, opts).unwrap();
        assert_eq!(
            db.sized_bytes(),
            (file, data),
            "compact {compact}: a reopened store reads the sizes back"
        );
        assert_eq!(db.seal_threshold(), threshold);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        (file, data, threshold)
    };
    let (full_file, full_data, full_t) = run(false);
    let (compact_file, compact_data, compact_t) = run(true);
    let per = (16 + val.len()) as u64;
    let want = n as u64 * per + (n as u64).div_ceil(4) * per;
    assert_eq!(full_data, want, "the payload is every key and value put");
    assert_eq!(compact_data, want);
    assert!(
        compact_file < full_file,
        "compact records are the smaller file: {compact_file} against {full_file}"
    );
    assert_eq!(
        compact_t, full_t,
        "sized by the data, the format does not move the seal"
    );
}

/// EXPERIMENT: a write burst with no read between its commits is settled
/// into the forms once its unfiled backlog passes `forms_settle_backlog_pct`
/// of the store's keys, so the first read after the burst does not file
/// the whole of it. `forms_position` is the log position the forms are
/// settled to: a commit that maintained them moves it, one that did not
/// leaves it where it was.
#[test]
fn a_write_burst_is_settled_once_its_backlog_passes_the_bound() {
    let run = |pct: usize| -> (bool, ScanModel, Db) {
        let d = dir(&format!("settle-backlog-{pct}"));
        let opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(2 << 10),
            l0_trigger: 64,
            scan_block_cache: true,
            scan_cache_ahead: false,
            forms_from_reader_scans: 0,
            forms_settle_backlog_pct: pct,
            // The commit's own rules, whose deferred burst the upkeep
            // thread would file ahead of the read.
            upkeep: supdb::Upkeep::Inline,
            // The settle waits for the backlog bound, which is what is measured here
            // (`Options::forms_settle_every` and `forms_settle_builds` off).
            forms_settle_every: false,
            forms_settle_builds: false,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in 0..1500u32 {
            m.append(&mut db, &key(k), "v0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        assert!(db.levels().0 > 1, "several partitions");
        // A handle the forms are published for, and one scan and a
        // commit, so the forms exist and are current.
        let _handle = db.reader().unwrap();
        let mut sink = 0usize;
        db.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        db.commit().unwrap();
        let before = db.forms_position();
        assert_ne!(before, usize::MAX, "maintained once");
        // The burst: three batches of 400 writes, committed, with no read
        // between them. Five percent of 1,500 keys is 75, so every batch
        // is past the bound.
        for batch in 0..3u32 {
            for k in (batch..1500u32).step_by(4).take(400) {
                m.append(&mut db, &key(k), "burst");
            }
            db.commit().unwrap();
        }
        (db.forms_position() != before, m, db)
    };
    let (moved, m0, db0) = run(0);
    assert!(
        !moved,
        "with no bound, the forms stay where the last read left them"
    );
    m0.check(&db0, "unbounded, after the burst");
    let (moved, m1, db1) = run(5);
    assert!(
        moved,
        "past the bound, the burst's commits settle as they go"
    );
    m1.check(&db1, "bounded, after the burst");
}

/// The settle bound is a share of the partitions' keys. A level-0 piece
/// sealed from updates holds keys a partition holds already, and summed
/// with them the bound grew with every seal, until a batch past the share
/// the bound meant no longer crossed it and was left for the first read
/// to file.
#[test]
fn the_settle_bound_is_a_share_of_the_partitions_keys() {
    let run = || -> (bool, ScanModel, Db) {
        let d = dir("settle-keys");
        let opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(2 << 10),
            l0_trigger: 64,
            scan_block_cache: true,
            scan_cache_ahead: false,
            forms_from_reader_scans: 0,
            forms_settle_backlog_pct: 5,
            // The commit's own rules; see the test above.
            upkeep: supdb::Upkeep::Inline,
            // The settle waits for the backlog bound, which is what is measured here
            // (`Options::forms_settle_every` and `forms_settle_builds` off).
            forms_settle_every: false,
            forms_settle_builds: false,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in 0..1500u32 {
            m.append(&mut db, &key(k), "v0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        // Every key written again and sealed into pieces the partitions
        // keep beside them: the store still holds 1,500 keys, and its
        // segments 3,000.
        for k in 0..1500u32 {
            m.append(&mut db, &key(k), "v1");
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        let (parts, pieces) = db.levels();
        assert!(
            parts > 1 && pieces > 0,
            "partitions and pieces: {parts}, {pieces}"
        );
        let _handle = db.reader().unwrap();
        let mut sink = 0usize;
        db.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        db.commit().unwrap();
        let before = db.forms_position();
        assert_ne!(before, usize::MAX, "maintained once");
        // One batch of 100 writes and no read: past five percent of the
        // partitions' 1,500 keys, short of five percent of 3,000.
        for k in (0..1500u32).step_by(15) {
            m.append(&mut db, &key(k), "burst");
        }
        db.commit().unwrap();
        (db.forms_position() != before, m, db)
    };
    let (moved, m, db) = run();
    assert!(
        moved,
        "a batch past the share of the store's keys settles at its commit"
    );
    m.check(&db, "the bound on the partitions' keys");
}

/// A block whose overlay outgrows every form but the wide one -- the
/// last block of the last partition, which collects every key inserted
/// past the end -- read through the canonical forms by a handle the
/// caller made. The writer drops its own form for such a block and
/// builds it wide, a form it never publishes, so what the reader finds
/// in the table for that block is whatever was published before or
/// nothing; either must send it to build for itself, never to walk the
/// block as clean.
#[test]
fn a_reader_meets_a_block_gone_wide_through_the_forms() {
    let d = dir("forms-wide");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        // The commit's own maintenance, step by step: on the thread, which
        // commit a pass files is the thread's timing.
        upkeep: supdb::Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let mut sink = 0usize;
    // A handle's scan, so the writer maintains the forms from here on.
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    // A few keys in the last block first, so it has a published form to
    // go stale, then keys past the end until the block is wide, a
    // handle scanning between the commits so each one maintains.
    for k in (1400..1500u32).step_by(10) {
        m.append(&mut db, &key(k), "v1");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(key(1400).as_bytes(), 100, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    for batch in 0..5u32 {
        for k in 0..100u32 {
            m.append(&mut db, &key(2000 + batch * 100 + k), "past");
        }
        db.commit().unwrap();
        let r = db.reader().unwrap();
        r.scan(key(1400).as_bytes(), 50, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
    }
    db.commit().unwrap();
    std::hint::black_box(sink);
    let (forms, _, _, _) = db.canonical_forms();
    assert!(forms > 0, "the forms are maintained");
    let r = db.reader().unwrap();
    m.check(&r, "a reader through the forms, the last block wide");
    m.check(&db, "the writer over its own forms");
}

/// EXPERIMENT: the canonical forms survive a seal. A form's content is
/// the merged block, which a seal does not change; what the seal changes
/// is what the form was resolved against, and that is remade. Held to
/// the model with a burst the forms were not settled to before the seal,
/// a delete, a block gone wide, a handle taking the carried forms, the
/// writer over its carried tables, writes settled into them after the
/// seal, and the merge that finally drops them.
/// A merge that folds updates into a partition rewrites it over the same
/// keys, and the copies built over the old partition are the new one's
/// blocks as they were the old one's: carried rather than dropped, which
/// was a pass that rebuilt every block after the fully-unmerged burst.
/// The sparse forms splice deltas at the old partition's ranks and are
/// dropped. Every answer is held to the model, through a reader handle
/// and through the writer, before and after writes into the carried
/// copies; and the path is asserted taken.
#[test]
fn the_copies_survive_a_merge_that_keeps_every_key() {
    // Over both record forms: the merge rewrites the partition, and a
    // compact record's extent is rebuilt at every read of it.
    for compact in [false, true] {
        the_copies_survive_a_merge_with(compact);
    }
}

fn the_copies_survive_a_merge_with(compact: bool) {
    let d = dir(if compact {
        "forms-rebase-compact"
    } else {
        "forms-rebase"
    });
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(4 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        segment: supdb::SegmentOptions {
            compact_records: compact,
            ..Default::default()
        },
        // The commit's own maintenance, step by step: on the thread, which
        // commit a pass files is the thread's timing.
        upkeep: supdb::Upkeep::Inline,
        // The freeze's own carry, which this is about: off, the next look
        // at the log carries the tables (`the_next_look_carries_the_forms_across_a_freeze`).
        freeze_settles: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..3000u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    let parts = db.levels().0;
    assert!(parts > 1, "several partitions");
    let mut sink = 0usize;
    // Every key of the first half updated, so its blocks are copies, and
    // a few of the second half, so those are sparse; a handle's scan so
    // the forms are maintained, and the pieces the seal leaves.
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v1");
    }
    for k in (1500..3000u32).step_by(40) {
        m.append(&mut db, &key(k), "v1");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 3000, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    let (held, _, _, _) = db.canonical_forms();
    assert!(held > 0, "forms held before the merge: {held}");
    // The merge: the flush folds the pieces into their partitions, and
    // no key comes or goes.
    let rebased0 = db.forms_rebased();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert_eq!(db.levels(), (parts, 0), "the pieces merged");
    let carried0 = db.forms_rebased() - rebased0;
    assert!(carried0 > 0, "the forms were carried across the merge");
    let (after, _, _, _) = db.canonical_forms();
    assert!(after > 0, "copies survived the merge: {after}");
    let r = db.reader().unwrap();
    m.check(&r, "a reader over copies carried across a merge");
    m.check(&db, "the writer over them");
    // Writes into the carried copies, a scan so they are settled, and a
    // delete, which a copy must drop.
    for k in (0..3000u32).step_by(9) {
        m.append(&mut db, &key(k), "after");
    }
    m.delete(&mut db, &key(33));
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 10, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.commit().unwrap();
    let r = db.reader().unwrap();
    m.check(&r, "a reader after writes into the carried copies");
    m.check(&db, "the writer after them");
    // A merge that loses a key cuts different blocks, and that
    // partition's forms start afresh; the others, rewritten over the same
    // keys by the same merge, are carried each on its own.
    let rebased1 = db.forms_rebased();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert_eq!(
        db.forms_rebased() - rebased1,
        carried0 - 1,
        "the partition that deleted a key is not carried, and only it"
    );
    m.check(&db, "after a merge that deleted a key");
    std::hint::black_box(sink);
}

/// Whether a merge rewrote a partition over the same blocks -- the same
/// key count and the same key at every block's first rank and at the last --
/// is asked of the two ordered indexes where their heads are whole keys and
/// of the records otherwise: over keys a head holds whole every question is
/// answered from the indexes, over keys it does not from the records, and
/// the same partitions are carried across a merge that keeps every key and
/// one that replaces the store's first key with another below it, the count
/// kept; over the short keys, every partition across the first and every
/// one but the changed partition across the second, and again across a
/// merge that replaces the store's last key.
#[test]
fn a_rewrite_over_the_same_blocks_is_found_from_the_index_or_the_records() {
    for long in [false, true] {
        let (carried, after, last, asked) = same_blocks_carries(long);
        let label = format!("long {long}");
        assert!(
            carried > 0,
            "{label}: the forms were carried across the merge"
        );
        // Over the short keys every partition holds forms at both
        // merges, so the count is exact; over the long ones a partition
        // the first merge left without forms makes it inexact.
        if !long {
            assert_eq!(
                after,
                carried - 1,
                "{label}: the partition whose first key changed is not carried, and only it"
            );
            assert_eq!(
                last,
                carried - 1,
                "{label}: the partition whose last key changed is not carried, and only it"
            );
            assert!(
                asked[0] > 0 && asked[1] == 0,
                "{label}: every question answered from the indexes: {asked:?}"
            );
        } else {
            assert!(
                asked[0] == 0 && asked[1] > 0,
                "{label}: every question answered from the records: {asked:?}"
            );
        }
    }
}

/// The body of the test above: the forms carried across a merge that keeps
/// every key, across one that replaces the store's first key, and the
/// landings' questions by how they were answered.
fn same_blocks_carries(long: bool) -> (u64, u64, u64, [u64; 2]) {
    let d = dir(&format!("same-blocks-{long}"));
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(4 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        upkeep: supdb::Upkeep::Inline,
        freeze_settles: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    // Forty bytes past the number: one length, longer than a head holds.
    let pad = "p".repeat(40);
    let key = |k: &str| {
        if long {
            format!("key-{k}-{pad}")
        } else {
            format!("key-{k}")
        }
    };
    let num = |k: u32| format!("{k:05}");
    for k in 0..3000u32 {
        m.append(&mut db, &key(&num(k)), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    let parts = db.levels().0;
    assert!(parts > 1, "several partitions");
    let mut sink = 0usize;
    for k in 0..1500u32 {
        m.append(&mut db, &key(&num(k)), "v1");
    }
    for k in (1500..3000u32).step_by(40) {
        m.append(&mut db, &key(&num(k)), "v1");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(
        key(&num(0)).as_bytes(),
        3000,
        kv(&mut |_k, v| sink += v.len()),
    )
    .unwrap();
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    let rebased0 = db.forms_rebased();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert_eq!(db.levels(), (parts, 0), "the pieces merged");
    let carried = db.forms_rebased() - rebased0;
    m.check(&db, "after a merge that keeps every key");
    // Writes over every partition, and the store's first key replaced by
    // one below it of the same length: the count kept, the first block's
    // first key not.
    for k in (0..3000u32).step_by(9) {
        m.append(&mut db, &key(&num(k)), "after");
    }
    m.delete(&mut db, &key(&num(0)));
    m.append(&mut db, &key("0000/"), "first");
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(
        key(&num(0)).as_bytes(),
        10,
        kv(&mut |_k, v| sink += v.len()),
    )
    .unwrap();
    db.commit().unwrap();
    let rebased1 = db.forms_rebased();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    let after = db.forms_rebased() - rebased1;
    m.check(&db, "after a merge that replaced the first key");
    // And the store's last key replaced by one above it of the same
    // length: every block's first key kept, the last key not.
    for k in (4..3000u32).step_by(9) {
        m.append(&mut db, &key(&num(k)), "last");
    }
    m.delete(&mut db, &key(&num(2999)));
    m.append(&mut db, &key("0299:"), "last");
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(
        key(&num(0)).as_bytes(),
        10,
        kv(&mut |_k, v| sink += v.len()),
    )
    .unwrap();
    db.commit().unwrap();
    let rebased2 = db.forms_rebased();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    let last = db.forms_rebased() - rebased2;
    m.check(&db, "after a merge that replaced the last key");
    std::hint::black_box(sink);
    let asked = db.same_blocks_asked();
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
    (carried, after, last, asked)
}

/// A store whose writer has published its forms for a live handle, over
/// partitions of several blocks, every block walked by both. The budget
/// keeps the commit's fill for a scan, so a publish after a write moves
/// the forms' position without building the written block again: the
/// publish the upkeep thread's pass makes when it leaves its fill for a
/// commit the writer has posted.
fn forms_published_for_a_handle(name: &str) -> (Db, Reader, ScanModel, PathBuf) {
    let d = dir(name);
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        scan_cache_bytes: 1 << 30,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        upkeep: supdb::Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    for k in (0..1500u32).step_by(5) {
        m.append(&mut db, &key(k), "v1");
    }
    db.commit().unwrap();
    let mut sink = 0usize;
    db.scan(b"", usize::MAX, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let r = db.reader().unwrap();
    r.scan(b"", usize::MAX, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.commit().unwrap();
    std::hint::black_box(sink);
    assert!(
        db.canonical_forms().0 > 0,
        "{name}: published for the handle"
    );
    m.check(&r, &format!("{name}: published"));
    (db, r, m, d)
}

/// A writer that drops its forms withdraws the forms it published of
/// them (`drop_blocks`): left standing, the writer's next publish moved
/// the forms' position past a write it filed into no form, and a handle
/// took the published copy as the block -- a key's value from before the
/// write, while the point read beside it, through the memtable, was
/// right. The look whose rebase is refused drops so, in the reader
/// threads' test one run in a few hundred.
#[test]
fn a_writer_that_drops_its_forms_withdraws_what_it_published() {
    let name = "forms-drop-withdraws";
    let (mut db, r, mut m, d) = forms_published_for_a_handle(name);
    let takes = db.canonical_forms().2;
    db.drop_forms();
    for k in (2..1500u32).step_by(100) {
        m.append(&mut db, &format!("key-{k:05}"), "after");
    }
    db.commit().unwrap();
    assert!(
        db.forms_position() != usize::MAX,
        "{name}: the commit published, moving the forms' position"
    );
    m.check(&r, &format!("{name}: the handle after the drop"));
    m.check(&db, &format!("{name}: the writer after the drop"));
    std::hint::black_box(takes);
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A look at a new generation withdraws what the state publishes for a
/// partition the writer carries no table to. A drop made in an operation
/// that holds an older state withdraws only there, and the forms the
/// upkeep thread's pass had published into the state a landing made, or
/// that a landing carried on, stood in the new generation; the look
/// rebased with every table gone and kept them, and the publish after it
/// made them the blocks. Built here by a seam that drops the tables and
/// withdraws nothing, while the frozen table's landing is held, so that
/// the landing carries the writer's forms into the state the look finds.
#[test]
fn a_look_withdraws_the_forms_of_a_partition_it_holds_no_table_for() {
    let name = "forms-look-withdraws";
    let (mut db, r, mut m, d) = forms_published_for_a_handle(name);
    db.hold_seal_landing(true);
    for k in (1..1500u32).step_by(50) {
        m.append(&mut db, &format!("key-{k:05}"), "frozen");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    assert_eq!(db.frozen_tables(), 1, "{name}: the frozen table");
    // The writer's look carries its tables to the frozen table's state
    // and publishes into it, at a commit a scan precedes.
    let mut sink = 0usize;
    db.scan(b"", usize::MAX, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    m.append(&mut db, "key-00003", "live");
    db.commit().unwrap();
    std::hint::black_box(sink);
    let landed = db.tables_landed();
    db.forget_forms_unretracted();
    db.hold_seal_landing(false);
    let t0 = std::time::Instant::now();
    while db.tables_landed() == landed {
        assert!(t0.elapsed().as_secs() < 30, "{name}: the landing");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    for k in (2..1500u32).step_by(100) {
        m.append(&mut db, &format!("key-{k:05}"), "after");
    }
    db.commit().unwrap();
    assert!(
        db.forms_position() != usize::MAX,
        "{name}: the commit published, moving the forms' position"
    );
    m.check(&r, &format!("{name}: the handle after the landing"));
    m.check(&db, &format!("{name}: the writer after the landing"));
    drop(r);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_forms_survive_a_seal() {
    // And with `snapshot_carry`, which carries the scan snapshot across
    // the same publishes rather than dropping it: the merge's snapshot
    // whole and the freeze's live entries made frozen ones. A snapshot
    // carried wrong answers a scan with keys the seal has taken, or
    // loses the ones its lists held, so the model check below is what
    // holds it.
    for snapshot_carry in [false, true] {
        the_forms_survive_a_seal_with(snapshot_carry);
    }
}

fn the_forms_survive_a_seal_with(snapshot_carry: bool) {
    let d = dir(if snapshot_carry {
        "forms-carry-snap"
    } else {
        "forms-carry"
    });
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        // The commit's own maintenance, step by step: on the thread, which
        // commit a pass files is the thread's timing.
        upkeep: supdb::Upkeep::Inline,
        snapshot_carry,
        // The freeze's own carry, which this is about: off, the next look
        // at the log carries the tables (`the_next_look_carries_the_forms_across_a_freeze`).
        freeze_settles: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let mut sink = 0usize;
    // Overlay in most blocks and keys past the end enough to make the
    // last block wide, a handle's scan so the forms are maintained.
    for k in (0..1500u32).step_by(5) {
        m.append(&mut db, &key(k), "v1");
    }
    for k in 0..300u32 {
        m.append(&mut db, &key(2000 + k), "past");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 2000, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.commit().unwrap();
    let (forms, _, _, _) = db.canonical_forms();
    assert!(forms > 0, "maintained");
    // A burst the forms are not settled to -- no scan between these
    // commits and the bound is off -- then the seal, which files it.
    for k in (2..1500u32).step_by(7) {
        m.append(&mut db, &key(k), "burst");
    }
    db.commit().unwrap();
    m.delete(&mut db, &key(10));
    db.commit().unwrap();
    assert_ne!(
        db.forms_position(),
        usize::MAX,
        "maintained before the seal"
    );
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(db.levels().1 > 0, "the seal left a piece");
    let (after, _, _, _) = db.canonical_forms();
    assert!(after > 0, "the forms survived the seal: {after}");
    // The publish carried them and vouches for no commit: the writer
    // does, when it next publishes into the new state -- here for the
    // handle it is asked for.
    assert_eq!(
        db.forms_position(),
        usize::MAX,
        "carried, and current to no commit until the writer says so"
    );
    // A handle takes them, and finds the burst and the delete in them.
    let r = db.reader().unwrap();
    assert_eq!(
        db.forms_position(),
        0,
        "current to the new log, which holds nothing yet"
    );
    let (_, hit0) = db.canonical_tries();
    m.check(&r, "a reader over the carried forms");
    let (_, hit1) = db.canonical_tries();
    assert!(hit1 > hit0, "the reader took the carried forms");
    m.check(&db, "the writer over its carried tables");
    // Writes after the seal land in the new memtable and are settled
    // into the carried forms at the commit a scan precedes.
    for k in (3..1500u32).step_by(11) {
        m.append(&mut db, &key(k), "after");
    }
    m.delete(&mut db, &key(2005));
    for k in 300..320u32 {
        m.append(&mut db, &key(2000 + k), "past");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 10, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.commit().unwrap();
    let r = db.reader().unwrap();
    m.check(&r, "a reader after writes into the carried forms");
    m.check(&db, "the writer after them");
    // A second seal, from a store with a piece already.
    for k in (4..1500u32).step_by(13) {
        m.append(&mut db, &key(k), "again");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(db.levels().1 > 1, "two pieces");
    let (twice, _, _, _) = db.canonical_forms();
    assert!(twice > 0, "carried again: {twice}");
    let r = db.reader().unwrap();
    m.check(&r, "a reader after the second seal");
    m.check(&db, "the writer after the second seal");
    std::hint::black_box(sink);
    // A merge changes the partitions: the table starts afresh.
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert_eq!(
        db.forms_position(),
        usize::MAX,
        "a merge starts the table afresh"
    );
    m.check(&db, "after the merge");
}

/// A seal that empties the live table, then a run of keys above the
/// store's greatest, which the writer takes into an ordered table for
/// direct ingest: the writer's forms survive the switch as they survive
/// the seal, so the scans after the piece lands build nothing. Left to
/// the next look at the log, the rebase found a live table it did not
/// know and dropped every form, and the scans built every block.
#[test]
fn the_forms_survive_a_direct_runs_start() {
    let d = dir("forms-carry-direct");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        // The commit's own maintenance, step by step: on the thread, which
        // commit a pass files is the thread's timing.
        upkeep: supdb::Upkeep::Inline,
        // The freeze's own carry, which this is about: off, the next look
        // at the log carries the tables (`the_next_look_carries_the_forms_across_a_freeze`).
        freeze_settles: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let mut sink = 0usize;
    // Overlay in most blocks, a handle's scan so the forms are
    // maintained, then the seal, which files the overlay, carries the
    // forms across and leaves the live table empty.
    for k in (0..1500u32).step_by(5) {
        m.append(&mut db, &key(k), "v1");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 2000, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.commit().unwrap();
    let (forms, _, _, _) = db.canonical_forms();
    assert!(forms > 0, "maintained");
    db.seal().unwrap();
    // Keys above the store's greatest into the empty table: a direct
    // run, which replaces the live table with an ordered one.
    for k in 0..200u32 {
        m.append(&mut db, &key(2000 + k), "run");
    }
    db.commit().unwrap();
    // The seal's piece lands on the segment work's thread; `settle`
    // would join it, but a flush would close the run too.
    let t = std::time::Instant::now();
    while db.levels().1 == 0 && t.elapsed() < std::time::Duration::from_secs(30) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(db.levels().1 > 0, "the seal landed a piece");
    let built0 = db.blocks_built().1;
    m.check(&db, "the writer after the switch and the landing");
    let built = db.blocks_built().1 - built0;
    assert!(
        built <= 2,
        "the writer's tables survived the switch: {built} blocks built by the scans after it"
    );
    let (after, _, _, _) = db.canonical_forms();
    assert!(after > 0, "the forms survived: {after}");
    m.check(&r, "a reader after the run");
    db.settle().unwrap();
    m.check(&db, "the writer after the settle");
    db.close().unwrap();
    std::hint::black_box(sink);
}

/// The builder ahead starts while the store is in core, the controller's
/// gate at the raw form, and out of core once the state has been scanned
/// `Options::ahead_out_of_core_scans` times: a burst out of core dirties
/// every block, and the builder built each from pages the bound pushed out
/// for scans that read a few. A scan of the state a seal over a piece
/// publishes starts the builder with the gate at raw, and out of core
/// where the scans are counted enough, and none where they are not; the
/// next commit installs its forms, and the model holds through a handle
/// and the writer in every case.
#[test]
fn the_builder_ahead_starts_out_of_core_once_the_state_is_scanned() {
    for (gate, scans, builds) in [
        (0u8, 0u64, true),
        (1, 0, true),
        (1, 3, true),
        (1, u64::MAX, false),
    ] {
        let d = dir(&format!("ahead-gate-{gate}-{scans}"));
        let opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(2 << 10),
            l0_trigger: 64,
            scan_block_cache: true,
            scan_cache_ahead_min_blocks: 0,
            forms_settle_backlog_pct: 0,
            commit_forms: true,
            upkeep: supdb::Upkeep::Inline,
            zpages: supdb::ZPages::Off,
            ahead_out_of_core_scans: scans,
            // In core, the builder at the state's first scan.
            ahead_in_core_scans_div: 0,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        db.zgate_set(gate);
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in 0..1500u32 {
            m.append(&mut db, &key(k), "v0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        for k in (0..1500u32).step_by(5) {
            m.append(&mut db, &key(k), "v1");
        }
        db.commit().unwrap();
        let _handle = db.reader().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        assert_eq!(db.canonical_forms().0, 0, "the seal emptied the table");
        // Scans over the published state, one more than the count the
        // builder waits for where it waits for one it can reach, and four
        // where it never starts.
        let started = db.forms_events()[2];
        let mut sink = 0usize;
        for _ in 0..=scans.min(3) {
            db.scan(key(7).as_bytes(), 1, kv(&mut |_k, v| sink += v.len()))
                .unwrap();
        }
        db.settle().unwrap();
        assert_eq!(
            db.forms_events()[2] > started,
            builds,
            "gate {gate}, scans {scans}: the scans started the builder"
        );
        for k in (1..1500u32).step_by(11) {
            m.append(&mut db, &key(k), "v2");
        }
        db.commit().unwrap();
        let forms = db.canonical_forms().0;
        assert!(
            !builds || forms > 0,
            "gate {gate}, scans {scans}: the builder's forms installed: {forms}"
        );
        let r = db.reader().unwrap();
        m.check(&r, "a reader");
        drop(r);
        m.check(&db, "the writer");
        db.close().unwrap();
    }
}

/// In core a scan starts the builder ahead once the state's scans number
/// its blocks over `Options::ahead_in_core_scans_div`, and at the state's
/// first scan where the option is zero, the shape before: a pass shorter
/// than the builder's run paid for the install of forms it never walked.
/// The scans it waits through build what they walk and answer the model,
/// the count of scans it waits for is the blocks over the option at two
/// values of it, and out of core the option decides nothing.
#[test]
fn a_scan_starts_the_builder_ahead_in_core_once_the_state_is_scanned() {
    // The scans a state takes before a builder starts, capped.
    let scans_to_start = |div: u64, gate: u8| -> (u64, bool) {
        let d = dir(&format!("ahead-scanned-{div}-{gate}"));
        let opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(2 << 10),
            l0_trigger: 64,
            scan_block_cache: true,
            scan_cache_ahead_min_blocks: 0,
            // The scans start the builder here and no commit does.
            commit_forms_build: false,
            upkeep: supdb::Upkeep::Inline,
            zpages: supdb::ZPages::Off,
            ahead_in_core_scans_div: div,
            ahead_out_of_core_scans: 0,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in 0..6000u32 {
            m.append(&mut db, &key(k), "v0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        db.zgate_set(gate);
        for k in (0..6000u32).step_by(5) {
            m.append(&mut db, &key(k), "v1");
        }
        db.commit().unwrap();
        let started = |db: &Db| db.forms_events()[2];
        assert_eq!(started(&db), 0, "div {div}: no commit started a builder");
        let mut sink = 0usize;
        let mut n = 0u64;
        while started(&db) == 0 && n < 2000 {
            let from = key(((n * 37) % 6000) as u32);
            db.scan(from.as_bytes(), 5, kv(&mut |_k, v| sink += v.len()))
                .unwrap();
            n += 1;
        }
        let did = started(&db) > 0;
        // A state's one builder, however many scans come after.
        for i in 0..50u32 {
            db.scan(key(i * 100).as_bytes(), 5, kv(&mut |_k, v| sink += v.len()))
                .unwrap();
        }
        assert!(started(&db) <= 1, "div {div}: one builder a state");
        db.settle().unwrap();
        m.check(&db, "the writer");
        let r = db.reader().unwrap();
        m.check(&r, "a reader");
        drop(r);
        db.close().unwrap();
        (n, did)
    };
    let (first, did) = scans_to_start(0, 0);
    assert!(
        did && first == 1,
        "zero starts it at the first scan: {first}"
    );
    let (n8, did8) = scans_to_start(8, 0);
    let (n2, did2) = scans_to_start(2, 0);
    assert!(did8 && did2);
    assert!(
        n8 > 4,
        "an eighth of the blocks is more than a few scans: {n8}"
    );
    // `n` is the first count with `n * div >= blocks`: the two readings
    // bracket one block count.
    let (lo, hi) = (((n8 - 1) * 8).max((n2 - 1) * 2), (n8 * 8).min(n2 * 2));
    assert!(
        lo < hi,
        "the scans waited for are the blocks over the option: {n8} at an eighth, {n2} at a half"
    );
    // Out of core the builder's own count decides, here none.
    let (ooc, did) = scans_to_start(8, 1);
    assert!(
        did && ooc == 1,
        "out of core the option decides nothing: {ooc}"
    );
}

/// EXPERIMENT: the forms are published for a handle and not before.
/// Commits with no handle live leave the table where it was, so a
/// handle at that commit still finds its forms; a claim files the
/// backlog and publishes everything dirty, at once when nothing is
/// staged and at the next commit otherwise. Held to the model through
/// the handle and the writer at each step.
#[test]
fn the_forms_are_published_when_a_handle_asks() {
    let d = dir("publish-lazily");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        // The commit's own maintenance, step by step: on the thread, which
        // commit a pass files is the thread's timing.
        upkeep: supdb::Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let mut sink = 0usize;
    for k in (0..1500u32).step_by(5) {
        m.append(&mut db, &key(k), "v1");
    }
    db.commit().unwrap();
    // A handle's scan and a commit: maintained and, with the handle
    // live, published.
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.commit().unwrap();
    let at_first = db.forms_position();
    assert_ne!(at_first, usize::MAX, "published for the handle");
    assert!(db.canonical_forms().0 > 0);
    drop(r);
    // Writes and commits with no handle live: settled at the commits a
    // scan precedes, published for nobody, the table left where it was.
    for round in 0..3u32 {
        for k in (round..1500u32).step_by(7) {
            m.append(&mut db, &key(k), "quiet");
        }
        db.scan(key(0).as_bytes(), 10, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        db.commit().unwrap();
    }
    assert_eq!(
        db.forms_position(),
        at_first,
        "nothing published with no handle to publish for"
    );
    m.check(&db, "the writer over its own forms, unpublished");
    // A claim: the backlog filed and the forms published at the log's
    // length, which the handle reads at.
    let r = db.reader().unwrap();
    let published = db.forms_position();
    assert!(
        published != usize::MAX && published > at_first,
        "published at the claim: {published} after {at_first}"
    );
    let (_, hit0) = db.canonical_tries();
    m.check(&r, "a handle over the forms published at its claim");
    let (_, hit1) = db.canonical_tries();
    assert!(hit1 > hit0, "the handle took them");
    m.check(&db, "the writer beside it");
    drop(r);
    // Staged writes when a handle is claimed: nothing published until
    // the commit, which then publishes whether or not a scan preceded.
    for k in (3..1500u32).step_by(11) {
        m.append(&mut db, &key(k), "staged");
    }
    db.scan(key(0).as_bytes(), 10, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let r = db.reader().unwrap();
    assert_eq!(
        db.forms_position(),
        published,
        "staged writes: not published at the claim"
    );
    db.commit().unwrap();
    assert!(
        db.forms_position() > published,
        "published at the commit after the claim"
    );
    let r2 = db.reader().unwrap();
    m.check(&r2, "a handle after the commit, over the forms");
    m.check(&r, "the earlier handle, after the commit");
    m.check(&db, "the writer");
    std::hint::black_box(sink);
}

/// A table the commit's fill made is one the writes after it are filed
/// into. The writer's first table over a state was made by its own scan
/// until the forms were maintained at commit; made by the commit's fill
/// instead -- a handle's scan asked for the maintenance, not the
/// writer's -- the flag that files writes into the tables stayed off,
/// and every write after went unfiled for the rest of the state: the
/// writer's own scan answered key 0 short of the value it had just
/// written, while the point read beside it answered it, and the forms
/// it published carried the same hole.
#[test]
fn a_table_the_commit_filled_takes_the_writes_after_it() {
    let d = dir("commit-filled-table");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        // The commit's own maintenance, step by step: on the thread, which
        // commit a pass files is the thread's timing.
        upkeep: supdb::Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let mut sink = 0usize;
    for k in (0..1500u32).step_by(5) {
        m.append(&mut db, &key(k), "v1");
    }
    db.commit().unwrap();
    // A handle's scan, not the writer's, and the commit that maintains:
    // the writer's tables are the commit's fill.
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.commit().unwrap();
    assert!(db.canonical_forms().0 > 0, "maintained");
    // A write staged, the writer's own scan, and the commit: the scan
    // and the read agree at each step, and a handle after the commit.
    m.append(&mut db, &key(0), "after");
    m.check(&db, "the writer with a write staged past the fill");
    db.commit().unwrap();
    m.check(&db, "the writer after the commit");
    let r = db.reader().unwrap();
    m.check(&r, "a handle over the forms after the commit");
    std::hint::black_box(sink);
}

/// A handle claimed after a write burst adopts the writer's snapshot
/// rather than building one, and its first read files nothing from the
/// log: the claim brings the writer's snapshot current and publishes
/// it. Before this the published snapshot was whatever the writer last
/// built -- at ten thousand keys the empty one the drained scan pass
/// made -- and every handle claimed after the mixes sorted the unsealed
/// keys itself, 70 µs of a first scan whose steady successors take two.
#[test]
fn a_handle_claimed_after_a_burst_adopts_the_writers_snapshot() {
    let d = dir("adopt-at-claim");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        commit_forms: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let mut sink = 0usize;
    // The writer scans the drained store, then a burst: its snapshot is
    // the empty one and the burst's keys are filed by block.
    db.scan(key(0).as_bytes(), 10, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    for k in (0..1500u32).step_by(3) {
        m.append(&mut db, &key(k), "burst");
    }
    db.commit().unwrap();
    let builds = db.snapshot_builds();
    // The claim brings the writer's snapshot current; the handle's scans
    // build none of their own.
    let r = db.reader().unwrap();
    let at_claim = db.snapshot_builds() + db.snapshot_extends();
    assert!(at_claim > builds, "the claim brought the snapshot current");
    r.scan(key(0).as_bytes(), 200, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    r.scan(key(700).as_bytes(), 200, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    assert_eq!(
        db.snapshot_builds() + db.snapshot_extends(),
        at_claim,
        "the handle adopted the writer's snapshot"
    );
    m.check(&r, "a handle over the adopted snapshot");
    m.check(&db, "the writer");
    // Staged writes at a claim: the snapshot is not moved past them, and
    // the handle before the commit sees none of them.
    for k in (1..1500u32).step_by(7) {
        m.append(&mut db, &key(k), "staged");
    }
    let r2 = db.reader().unwrap();
    let mut got = Vec::new();
    r2.scan(
        key(1).as_bytes(),
        1,
        kv(&mut |k, v| {
            if k == key(1).as_bytes() {
                got.push(v.to_vec());
            }
        }),
    )
    .unwrap();
    assert_eq!(got, vec![b"v0".to_vec()], "a handle sees nothing staged");
    db.commit().unwrap();
    let r3 = db.reader().unwrap();
    m.check(&r3, "a handle after the commit");
    m.check(&db, "the writer after the commit");
    std::hint::black_box(sink);
}

/// A run no longer than the one it replaces is written over it in the
/// writer's copy of a form, so a burst that rewrites every key leaves the
/// copies the size a build makes them. Appended instead, half of every
/// copy's bytes were pointed at by nothing after such a burst, and the
/// blocks past twice their live bytes were unlisted and built again in
/// the scans that followed.
#[test]
fn a_replacing_write_patches_a_copy_in_place() {
    let d = dir("inplace");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        forms_from_reader_scans: 0,
        // The bytes compared below are the forms' contents. The store's
        // own budget counts their buffers' capacity, and a copy the claimed
        // handle shares is cloned at its first patch to buffers of exactly
        // its contents, so its capacity falls where nothing grew.
        scan_cache_auto: false,
        // The commit's own fill, which this is about: on the thread, which
        // commit a pass files is the thread's timing, and a count read
        // before the pass began counts a table nothing has been filed into.
        upkeep: supdb::Upkeep::Inline,
        // The three buffers' patch, which this is about: a copy held as
        // one stream of fixed-size records takes a value of its own length
        // in place and is made the three buffers by any other, a shorter
        // run among them (`tests/settle.rs` holds that).
        copy_packed: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0000");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let _handle = db.reader().unwrap();
    let mut sink = 0usize;
    // Every key replaced once: each block's deltas grow past the dense
    // bound and the commit's fill builds the block as a copy.
    let mut replace = |db: &mut Db, m: &mut ScanModel, val: &str| {
        db.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        for k in 0..1500u32 {
            m.delete(db, &key(k));
            m.append(db, &key(k), val);
        }
        db.commit().unwrap();
    };
    replace(&mut db, &mut m, "v0001");
    let (_, _, copies, _) = db.block_cache_kinds();
    assert!(copies > 0, "the rewritten blocks are copies");
    let (blocks, bytes) = db.block_cache_size();
    m.check(&db, "copies built from the first rewrite");
    // The same again, at the same length and then shorter: nothing grows.
    replace(&mut db, &mut m, "v0002");
    assert_eq!(
        db.block_cache_size(),
        (blocks, bytes),
        "a run of the same length is written over the one it replaces"
    );
    m.check(&db, "copies patched in place at the same length");
    replace(&mut db, &mut m, "v3");
    assert_eq!(
        db.block_cache_size(),
        (blocks, bytes),
        "a shorter run is written over the one it replaces"
    );
    m.check(&db, "copies patched in place with a shorter run");
    // Longer: appended, as every run was before.
    replace(&mut db, &mut m, "v0004-longer");
    let (blocks2, bytes2) = db.block_cache_size();
    assert!(
        blocks2 == blocks && bytes2 > bytes,
        "a longer run is appended: {blocks2} blocks {bytes2} bytes from {blocks} {bytes}"
    );
    m.check(&db, "copies patched with a longer run");
}

/// A scan that finds no snapshot of its state -- dropped at the publish
/// before it -- builds one and walks: over held forms alone, from held
/// blocks into blocks with no form, and from a first block with no form,
/// each against the model.
#[test]
fn a_scan_over_held_forms_and_bare_blocks_answers_the_model() {
    {
        let d = dir("lazysnap-off");
        let opts = Options {
            seal_bytes: 1 << 20,
            partition_bytes: Some(4 << 10),
            l0_trigger: 64,
            scan_block_cache: true,
            scan_cache_ahead: false,
            forms_settle_backlog_pct: 0,
            forms_from_reader_scans: 0,
            commit_forms: true,
            // The commit's own maintenance, step by step: on the thread,
            // which commit a pass files is the thread's timing.
            upkeep: supdb::Upkeep::Inline,
            // The freeze's own carry, which this is about: off, the next look
            // at the log carries the tables (`the_next_look_carries_the_forms_across_a_freeze`).
            freeze_settles: true,
            // The forms are the scans' to build, the shape whose first scan this counts
            // (`Options::forms_settle_every` and `forms_settle_builds` off).
            forms_settle_every: false,
            forms_settle_builds: false,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:05}");
        for k in 0..3000u32 {
            m.append(&mut db, &key(k), "v0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.settle().unwrap();
        assert!(db.levels().0 > 1, "several partitions");
        let mut sink = 0usize;
        // The first half overlaid, so its blocks get forms from the fill;
        // the second half's blocks stay without one.
        db.scan(key(0).as_bytes(), 3000, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        for k in (0..1500u32).step_by(3) {
            m.append(&mut db, &key(k), "v1");
        }
        db.commit().unwrap();
        db.scan(key(0).as_bytes(), 10, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        db.commit().unwrap();
        // More overlay, then the seal, whose landing drops the snapshot.
        for k in (1..1500u32).step_by(7) {
            m.append(&mut db, &key(k), "v2");
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        assert!(db.levels().1 > 0, "the seal left a piece");
        // A write inside the store and past every scan below, so
        // something is unsealed: with nothing unsealed the snapshot is
        // empty and the scan builds it. Above the store's greatest key
        // it would open an ordered run instead.
        m.append(&mut db, &key(2500), "v9");
        db.commit().unwrap();

        m.check_one(&db, key(100).as_bytes(), 200, "held forms only");
        m.check_one(
            &db,
            key(1400).as_bytes(),
            500,
            "held forms into bare blocks",
        );
        // A second landing, and a scan whose very first block has no form:
        // the walk stops before emitting anything and goes on from the
        // scan's own start.
        for k in (2..1500u32).step_by(11) {
            m.append(&mut db, &key(k), "v3");
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        m.append(&mut db, &key(2600), "v9");
        db.commit().unwrap();
        m.check_one(&db, key(2100).as_bytes(), 50, "a bare first block");
        // Everything, now that the snapshot stands.
        m.check(&db, "eager, after");
    }
}

/// Whether `needle` occurs in `hay`: a segment's name in the manifest's
/// bytes.
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// Poll `done` until it holds, and fail rather than hang when it does not
/// within two minutes: a test that waits for a thread's state says so when
/// the state is never reached.
fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let t = std::time::Instant::now();
    while !done() {
        assert!(
            t.elapsed() < std::time::Duration::from_secs(120),
            "{what}: the case was not reached"
        );
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
}

/// The `.sup` and `ord-` files of a store, sorted.
fn segment_files(d: &std::path::Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".sup") || n.starts_with("ord-"))
        .collect();
    out.sort();
    out
}

/// The window a seal opens by renaming its segment into place before its
/// fsyncs: the segment and its index stand under their final names, the
/// manifest -- a store has one from birth -- does not name them, and the
/// WAL still holds every write they carry. Open sweeps the segment and
/// replays the WAL. Trusting the segment would read a file whose sync
/// never happened, and reading both would answer every value twice; before
/// the manifest from birth, an open with no manifest took every `seg-`
/// file as live and skipped the WAL behind it, which is the second of
/// those.
#[test]
fn a_segment_the_manifest_does_not_name_is_swept_and_its_wal_replayed() {
    let d = dir("unnamed-seg");
    let mut db = Db::create(&d, common::files(wal_arm())).unwrap();
    assert!(d.join("manifest").exists(), "a manifest from birth");
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for round in 0u32..3 {
        for k in 0u32..200 {
            let key = format!("k{k:04}").into_bytes();
            let val = format!("v{round}-{k}").into_bytes();
            db.append(&key, &val);
            model.entry(key).or_default().push(val);
        }
        db.commit().unwrap();
    }
    drop(db); // the writes are in the WAL alone

    // A copy of the store seals them; its segment and index, moved into
    // the original, are the files phase R leaves before phase D and the
    // manifest that would name them.
    let d2 = dir("unnamed-seg2");
    for e in std::fs::read_dir(&d).unwrap() {
        let name = e.unwrap().file_name();
        std::fs::copy(d.join(&name), d2.join(&name)).unwrap();
    }
    let mut db2 = Db::open(&d2, common::files(wal_arm())).unwrap();
    db2.seal().unwrap();
    db2.settle().unwrap();
    assert_eq!(db2.levels(), (0, 1), "the copy sealed one piece");
    drop(db2);
    let moved = segment_files(&d2);
    assert!(
        moved.iter().any(|n| n.ends_with(".sup")) && moved.iter().any(|n| n.starts_with("ord-")),
        "the copy left no segment and index to stage the window with: {moved:?}"
    );
    for name in &moved {
        std::fs::copy(d2.join(name), d.join(name)).unwrap();
    }
    let manifest = manifest_bytes(&d);
    for name in &moved {
        assert!(
            !contains(&manifest, name.as_bytes()),
            "the window is a segment the manifest does not name: {name}"
        );
    }

    let db = Db::open(&d, common::files(wal_arm())).unwrap();
    for name in &moved {
        assert!(!d.join(name).exists(), "{name} is swept at open");
    }
    assert_eq!(db.segments(), 0, "nothing the manifest names");
    let r = db.reader().unwrap();
    for (key, want) in &model {
        assert_eq!(
            &read_vec(&db, key),
            want,
            "every value once, in order, from the WAL: {}",
            String::from_utf8_lossy(key)
        );
        assert_eq!(
            &read_vec(&r, key),
            want,
            "and through a handle: {}",
            String::from_utf8_lossy(key)
        );
    }
}

/// A seal whose readable landing fails is counted out, and the seals
/// queued behind it do not land: a manifest a later landing wrote would
/// cover the failed seal's sequence with its segments unnamed, and a
/// reopen would skip the WAL that holds its writes. The first version of
/// the queue let the next seal land, and a frozen table whose piece could
/// not be opened was gone at the reopen after. Here the first seal is a
/// frozen table and the second a table `sync` handed beside it; the
/// first's landing fails, the settle reports it, no manifest moves, every
/// value still reads through the tables, and the reopen replays both
/// WALs, each value once.
#[test]
fn a_failed_landing_stops_the_seals_behind_it_and_a_reopen_replays_them() {
    let d = dir("wedged-landing");
    let opts = Options {
        seal_bytes: 1 << 30,
        adaptive_shape: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    // Descending, so the batch is a hashed table and not an ordered run.
    for k in (0..3000u32).rev() {
        db.append(&key(k), b"a");
        model.entry(key(k)).or_default().push(b"a".to_vec());
    }
    db.commit().unwrap();
    db.hold_seal_landing(true);
    db.seal().unwrap();
    for k in (0..3000u32).rev().step_by(3) {
        db.append(&key(k), b"b");
        model.entry(key(k)).or_default().push(b"b".to_vec());
    }
    db.commit().unwrap();
    db.sync().unwrap();
    assert!(db.in_flight().0, "two seals in flight, both held");
    let manifest_before = manifest_bytes(&d);
    db.fail_next_landing();
    db.hold_seal_landing(false);
    assert!(
        db.settle().is_err(),
        "the failed landing is reported to the settle"
    );
    assert!(db.seals_wedged(), "the seals behind the failed one stopped");
    assert_eq!(
        manifest_bytes(&d),
        manifest_before,
        "no manifest covers the failed seal's sequence"
    );
    for (k, want) in &model {
        assert_eq!(
            &read_vec(&db, k),
            want,
            "still readable through the tables: {}",
            String::from_utf8_lossy(k)
        );
    }
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    for (k, want) in &model {
        assert_eq!(
            &read_vec(&db, k),
            want,
            "replayed from the WALs, once: {}",
            String::from_utf8_lossy(k)
        );
    }
}

/// A store written before manifests has none, and its `seg-` files are
/// what it has: open takes them as live and the replay bound from their
/// names, as it always did. The path is kept for those stores and taken by
/// no store `create` made, which has a manifest from birth.
#[test]
fn a_store_from_before_manifests_opens_from_its_segment_names() {
    let d = dir("premanifest");
    let mut db = Db::create(&d, common::files(wal_arm())).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for round in 0u32..2 {
        for k in 0u32..200 {
            let key = format!("k{k:04}").into_bytes();
            let val = format!("v{round}-{k}").into_bytes();
            db.append(&key, &val);
            model.entry(key).or_default().push(val);
        }
        db.commit().unwrap();
    }
    db.seal().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels(), (0, 1));
    // A batch after the seal, in the WAL the segment does not cover.
    db.append(b"after", b"walled");
    db.commit().unwrap();
    model.insert(b"after".to_vec(), vec![b"walled".to_vec()]);
    drop(db);
    remove_manifests(&d);
    let segs: Vec<String> = segment_files(&d)
        .into_iter()
        .filter(|n| n.ends_with(".sup"))
        .collect();
    assert!(
        !segs.is_empty() && segs.iter().all(|n| n.starts_with("seg-")),
        "the fallback reads seg- names: {segs:?}"
    );

    let db = Db::open(&d, common::files(wal_arm())).unwrap();
    assert_eq!(db.segments(), 1, "the segment taken as live from its name");
    for (key, want) in &model {
        assert_eq!(
            &read_vec(&db, key),
            want,
            "key {}",
            String::from_utf8_lossy(key)
        );
    }
}

/// A seal's segments are published to readers before their fsyncs, and no
/// manifest may be written until those are paid: a merge that finishes in
/// that window waits for it. Here the window is held open
/// (`hold_seal_durable`) with a merge of the partition running beside the
/// seal, so the merge finishes inside it every time; the segment work must
/// leave the merge unlanded and the manifest untouched until the seal is
/// durable, and land both after. Under the checked profile `publish`
/// asserts the same rule.
#[test]
fn a_merge_that_finishes_while_a_seal_is_between_its_phases_lands_after_it() {
    let d = dir("held-landing");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 20),
        l0_trigger: 2,
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    let between = |k: u32, i: u32| format!("key-{k:06}x{i}").into_bytes();
    let put = |db: &mut Db, model: &mut BTreeMap<Vec<u8>, Vec<Vec<u8>>>, k: &[u8], v: &str| {
        db.append(k, v.as_bytes());
        model
            .entry(k.to_vec())
            .or_default()
            .push(v.as_bytes().to_vec());
    };
    for k in 0..400_000 {
        put(&mut db, &mut model, &key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "one partition over every key");
    // Two pieces over keys the partition holds: the second's durable
    // landing starts the merge of the range, which is held before it
    // returns until the third piece is published below: unheld, a merge of
    // the partition could finish and land before the writer looked.
    db.hold_merge_landing(true);
    for (tag, base) in [("a", 1000u32), ("b", 2000u32)] {
        for i in 0..10 {
            put(&mut db, &mut model, &key(base + i), tag);
            put(&mut db, &mut model, &between(base, i), tag);
        }
        db.commit().unwrap();
        db.seal().unwrap();
        wait_for("the seal's landing", || !db.in_flight().0);
    }
    wait_for("the merge's start", || db.in_flight().1);
    assert_eq!(db.levels(), (1, 2));
    let manifest_before = manifest_bytes(&d);
    // The third piece, held between its phases: published, not durable.
    db.hold_seal_durable(true);
    for i in 0..10 {
        put(&mut db, &mut model, &key(3000 + i), "c");
        put(&mut db, &mut model, &between(3000, i), "c");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    wait_for("the third piece's publish", || db.levels() == (1, 3));
    assert!(
        db.in_flight().0,
        "a seal is in flight until its segments are durable"
    );
    assert!(
        db.in_flight().1,
        "the merge landed before the third piece was published; the case was not reached"
    );
    // The merge let go inside the window: it finishes under the seal's
    // hold, and the segment work finds it finished and leaves it, which
    // is the look the counter counts.
    db.hold_merge_landing(false);
    wait_for("a merge held for the seal", || {
        db.seal_waits().held_landings > 0
    });
    assert!(db.in_flight().1, "the merge is not landed in the window");
    assert_eq!(
        manifest_bytes(&d),
        manifest_before,
        "no manifest is written while the seal is between its phases"
    );
    assert_eq!(db.levels(), (1, 3));
    db.hold_seal_durable(false);
    db.settle().unwrap();
    assert_eq!(db.in_flight(), (false, false));
    assert_eq!(
        db.levels(),
        (1, 1),
        "the merge landed after the seal: a new partition, the third piece kept"
    );
    let manifest_after = manifest_bytes(&d);
    assert_ne!(manifest_after, manifest_before, "the landings wrote it");
    let check = |db: &Reader, state: &str| {
        let mut seen: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
        db.scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| seen.entry(k.to_vec()).or_default().push(v.to_vec())),
        )
        .unwrap();
        assert_eq!(seen.len(), model.len(), "{state}: the scan's key count");
        assert!(seen == model, "{state}: the scan disagrees with the model");
    };
    check(&db, "after the landings");
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(db.levels(), (1, 1), "the manifest names both landings");
    check(&db, "reopened");
}

/// A handle under `Latest` or `Snapshot` reads the live table to the entry
/// count of the commit it holds, as it reads the log to that commit's
/// length and the values to its watermark. A handle held across a direct
/// run's exit is the sharp case: the run's uncommitted tail is truncated
/// from the ordered table and re-appended to the next one, so a snapshot
/// over the table's raw length names an entry the table no longer has.
#[test]
fn a_held_handle_never_names_an_entry_a_direct_run_left_uncommitted() {
    let d = dir("held-direct-exit");
    let mut db = Db::create(&d, common::options()).unwrap();
    let r = db.reader().unwrap();
    // The first key of an empty store opens an ordered run, left
    // uncommitted.
    db.append(b"key-5", b"staged");
    r.snapshot();
    let mut first = Vec::new();
    let n = r
        .scan(
            b"",
            10,
            kv(&mut |k, v| first.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
    assert!(first.is_empty(), "the held commit has nothing: {first:?}");
    assert_eq!(n, 0, "a scan counted a key its commit does not hold");
    // A key below the run's greatest leaves the run: its uncommitted tail
    // is truncated from the ordered table.
    db.append(b"key-1", b"staged");
    let mut again = Vec::new();
    let n = r
        .scan(
            b"",
            10,
            kv(&mut |k, v| again.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
    assert!(again.is_empty(), "the held commit has nothing: {again:?}");
    assert_eq!(n, 0);
    r.release();
    db.commit().unwrap();
    let mut after = Vec::new();
    r.scan(b"", 10, kv(&mut |k, _| after.push(k.to_vec())))
        .unwrap();
    assert_eq!(after, vec![b"key-1".to_vec(), b"key-5".to_vec()]);
}

/// A scan's limit counts the keys its commit holds: a key the writer has
/// staged and not committed is not one, and a handle that counted it
/// answered short of the limit with every key it skipped still unsealed.
#[test]
fn a_handles_scan_limit_counts_only_committed_keys() {
    let d = dir("scan-limit-committed");
    let opts = Options {
        direct_ingest: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..20u32 {
        db.append(format!("key-{k:02}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    // New keys between the committed ones, staged and not committed.
    for k in 0..10u32 {
        db.append(format!("key-{k:02}a").as_bytes(), b"staged");
    }
    let mut got = Vec::new();
    let n = r
        .scan(b"", 10, kv(&mut |k, _| got.push(k.to_vec())))
        .unwrap();
    let want: Vec<Vec<u8>> = (0..10u32)
        .map(|k| format!("key-{k:02}").into_bytes())
        .collect();
    assert_eq!(
        got, want,
        "a handle's scan answered keys of no commit or fell short"
    );
    assert_eq!(n, 10);
    db.commit().unwrap();
}

/// A published snapshot is adopted only by a handle whose commit holds
/// every entry it names: one published at a later commit, or by the
/// writer over what it has staged, names keys the adopting handle's
/// commit does not hold, and a scan that walked it counted them.
#[test]
fn a_handle_adopts_no_snapshot_past_its_commit() {
    let d = dir("adopt-past-commit");
    let opts = Options {
        direct_ingest: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..20u32 {
        db.append(format!("key-{k:02}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    let want: Vec<Vec<u8>> = (0..10u32)
        .map(|k| format!("key-{k:02}").into_bytes())
        .collect();
    let scan10 = |r: &Reader| {
        let mut got = Vec::new();
        let n = r
            .scan(b"", 10, kv(&mut |k, _| got.push(k.to_vec())))
            .unwrap();
        (got, n)
    };
    // A handle pinned at this commit, and a later commit's snapshot
    // published by another handle over the same state.
    let pinned = db.reader().unwrap();
    pinned.snapshot();
    for k in 0..10u32 {
        db.append(format!("key-{k:02}a").as_bytes(), b"later");
    }
    db.commit().unwrap();
    let latest = db.reader().unwrap();
    let (got, n) = scan10(&latest);
    assert_eq!(n, 10);
    assert_eq!(got.len(), 10);
    let (got, n) = scan10(&pinned);
    assert_eq!(got, want, "a pinned handle walked a later commit's keys");
    assert_eq!(n, 10);
    pinned.release();
    // The writer's own scan over keys it has staged, and a handle at the
    // last commit after it.
    for k in 0..10u32 {
        db.append(format!("key-{k:02}b").as_bytes(), b"staged");
    }
    let mut mine = 0usize;
    db.scan(b"", 40, kv(&mut |_, _| mine += 1)).unwrap();
    assert_eq!(mine, 40, "the writer reads what it has staged");
    let fresh = db.reader().unwrap();
    let (got, n) = scan10(&fresh);
    let want_latest: Vec<Vec<u8>> = (0..5u32)
        .flat_map(|k| [format!("key-{k:02}"), format!("key-{k:02}a")])
        .map(String::into_bytes)
        .collect();
    assert_eq!(
        got, want_latest,
        "a handle walked keys the writer has only staged"
    );
    assert_eq!(n, 10);
    db.commit().unwrap();
}

/// Reader handles across seals whose segments land before their fsyncs:
/// every value of a key once and in order, through point reads and scans,
/// before the landing, in the window between the phases -- held open at
/// each seal -- and after it, and a handle never sees fewer values of a key
/// than it saw before.
#[test]
fn reader_handles_across_seals_see_every_value_once_and_in_order() {
    let d = dir("readers-across-seals");
    let opts = Options {
        // Seals are the test's own.
        seal_bytes: 1 << 30,
        partition_bytes: Some(1 << 30),
        l0_trigger: 1 << 20,
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let keys = 2000u32;
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut threads = Vec::new();
    for t in 0..3u64 {
        let r = db.reader().unwrap();
        let stop = stop.clone();
        threads.push(std::thread::spawn(move || {
            // A value is the round it was appended in, so a key's values
            // are ascending and distinct, and a handle's view of a key
            // only grows.
            let mut seen: HashMap<u32, usize> = HashMap::new();
            let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ (t + 1);
            let mut ops = 0usize;
            let check = |seen: &mut HashMap<u32, usize>, k: u32, vals: &[Vec<u8>], how: &str| {
                let mut last = 0u64;
                for v in vals {
                    let ver: u64 = std::str::from_utf8(v).unwrap().parse().unwrap();
                    assert!(
                        ver > last,
                        "{how}: key {k} has value {ver} after {last}: repeated or out of order"
                    );
                    last = ver;
                }
                let prev = seen.entry(k).or_insert(0);
                assert!(
                    vals.len() >= *prev,
                    "{how}: key {k} lost values: {} after {prev}",
                    vals.len()
                );
                *prev = vals.len();
            };
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                if x.is_multiple_of(4) {
                    let mut by_key: BTreeMap<u32, Vec<Vec<u8>>> = BTreeMap::new();
                    r.scan(
                        &key(k),
                        20,
                        kv(&mut |kk, v| {
                            let kn: u32 = std::str::from_utf8(&kk[4..]).unwrap().parse().unwrap();
                            by_key.entry(kn).or_default().push(v.to_vec());
                        }),
                    )
                    .unwrap();
                    for (kn, vals) in &by_key {
                        check(&mut seen, *kn, vals, "scan");
                    }
                } else {
                    let got = read_vec(&r, &key(k));
                    check(&mut seen, k, &got, "read");
                }
                ops += 1;
            }
            ops
        }));
    }
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    let mut x = 42u64;
    let mut pieces = 0usize;
    for round in 1..=40u64 {
        // Each key at most once a round, so a key's values are distinct,
        // in the order drawn: an ascending batch would be an ordered run
        // and go straight to a segment of its own.
        let mut drawn = BTreeSet::new();
        let mut batch = Vec::new();
        for _ in 0..300 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let k = (x % keys as u64) as u32;
            if drawn.insert(k) {
                batch.push(k);
            }
        }
        for k in batch {
            let v = round.to_string().into_bytes();
            db.append(&key(k), &v);
            model.entry(key(k)).or_default().push(v);
        }
        db.commit().unwrap();
        if round % 5 == 0 {
            // The seal's segments published and held short of durable, so
            // the readers see the window; then released. The last seal is
            // durable before the hold is set again: a seal thread released
            // and not yet past its check would take the new hold, and the
            // seal after it would wait for a durable end nobody ends.
            wait_for("the last seal's durable end", || !db.in_flight().0);
            db.hold_seal_durable(true);
            db.seal().unwrap();
            pieces += 1;
            wait_for("the seal's publish", || db.levels().1 >= pieces);
            assert!(db.in_flight().0, "held: in flight until durable");
            std::thread::sleep(std::time::Duration::from_millis(3));
            db.hold_seal_durable(false);
        }
    }
    db.settle().unwrap();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut total = 0usize;
    for t in threads {
        total += t.join().unwrap();
    }
    assert!(total > 100, "the threads did some work: {total}");
    assert_eq!(db.levels(), (0, pieces));
    let check = |db: &Reader, state: &str| {
        for (k, want) in &model {
            assert_eq!(
                &read_vec(db, k),
                want,
                "{state}: key {}",
                String::from_utf8_lossy(k)
            );
        }
    };
    let r = db.reader().unwrap();
    check(&r, "a handle after the seals");
    drop(r);
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(db.levels(), (0, pieces), "every seal's manifest landed");
    check(&db, "reopened");
}

/// A store for the seal-snapshot tests: keys with several values each,
/// deletes that end a chain, deletes followed by values again, and a key
/// created only to be deleted, all committed and none sealed. The seal
/// is landed by nothing but the settle, since the segment work is
/// inline, so the reads below are made while it runs; and the table has
/// a few megabytes of values and the seal syncs at every block, so the
/// seal outlasts the writer's commits below by a wide margin -- only a
/// writer's commit could land a finished seal under them. A table of a
/// few hundred kilobytes did not: this disk's syncs are fast, and the
/// seal was landed by a commit two milliseconds after its publish.
fn seal_snapshot_store(name: &str) -> (Db, ScanModel) {
    seal_snapshot_store_with(
        name,
        Options {
            // The seal's copy is what is tested, and nothing scans the
            // store before its seal: built whatever the reads
            // (`Options::seal_snapshot_far`).
            seal_snapshot_far: true,
            ..common::options()
        },
    )
}

fn seal_snapshot_store_with(name: &str, base: Options) -> (Db, ScanModel) {
    let d = dir(name);
    let opts = Options {
        seal_bytes: 1 << 30,
        publish_in_background: false,
        seal_sync_every: 1024,
        ..base
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    let val = |k: u32, v: &str| format!("{v}-{k}-{}", "x".repeat(1000));
    for k in 0..3000u32 {
        m.append(&mut db, &key(k), &val(k, "v0"));
        if k.is_multiple_of(3) {
            m.append(&mut db, &key(k), &val(k, "v1"));
        }
        if k % 5 == 0 {
            m.append(&mut db, &key(k), &val(k, "v2"));
        }
    }
    for k in (0..3000u32).step_by(7) {
        m.delete(&mut db, &key(k));
    }
    for k in (0..3000u32).step_by(14) {
        m.append(&mut db, &key(k), &val(k, "v3"));
    }
    m.append(&mut db, "key-01500x", "gone");
    m.delete(&mut db, "key-01500x");
    db.commit().unwrap();
    (db, m)
}

/// Wait for the seal thread to publish its snapshot; the seal itself
/// stays in flight until the settle.
fn await_seal_snapshot(db: &Db) {
    let t = std::time::Instant::now();
    while db.seal_snapshots() == 0 {
        assert!(
            t.elapsed() < std::time::Duration::from_secs(30),
            "the seal did not publish its snapshot"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(db.in_flight().0, "the seal is still in flight");
}

/// The seal thread publishes the frozen table's snapshot, every chain
/// copied beside its key in key order, into the state the freeze made,
/// and a handle that scans while the seal runs adopts it instead of
/// sorting the table itself: every value in order, the tombstones
/// cutting what they cut, through the snapshot's runs first and then
/// through the piece the seal wrote from the same runs. The counters say
/// the arm was reached, since a handle that built its own would answer
/// the same.
#[test]
fn a_handle_reads_the_seals_snapshot_while_the_seal_runs() {
    let (mut db, m) = seal_snapshot_store("seal-snapshot-reads");
    db.seal().unwrap();
    await_seal_snapshot(&db);
    let r = db.reader().unwrap();
    m.check(&r, "a handle during the seal");
    assert_eq!(
        (db.snapshot_builds(), db.snapshot_extends()),
        (0, 0),
        "the handle adopted the seal's snapshot as it stood"
    );
    m.check(&db, "the writer during the seal");
    assert_eq!(db.snapshot_builds(), 0, "and so did the writer");
    assert!(db.in_flight().0, "nothing landed the seal");
    db.settle().unwrap();
    assert_eq!(db.levels(), (0, 1), "the piece landed");
    m.check(&r, "a handle after the landing");
    m.check(&db, "the writer after the landing");
    assert_eq!(db.seal_snapshots(), 1);
    drop(r);
    db.close().unwrap();
}

/// A seal far from every scan builds no copy (`Options::seal_snapshot_far`
/// off), a drain's excepted: the copy is the table's bytes again, held
/// until the seal lands, and a load nobody read held one beside every
/// table frozen until a bound killed it. A handle's scan while such a seal runs sorts the
/// frozen table itself and answers what the copy would have; a seal after
/// a scan builds the copy, counted on the merge path before the first
/// partitioning and on the block path after it; and under the arm every
/// seal builds one. The seal decides on the writer's thread before it
/// starts, so the counts after its landing are its verdict.
#[test]
fn a_seal_far_from_reads_builds_no_copy() {
    for far in [false, true] {
        let (mut db, mut m) = seal_snapshot_store_with(
            &format!("seal-copy-far-{far}"),
            Options {
                seal_snapshot_far: far,
                ..common::options()
            },
        );
        db.hold_seal_landing(true);
        db.seal().unwrap();
        if far {
            await_seal_snapshot(&db);
        }
        let r = db.reader().unwrap();
        m.check(&r, "a handle during a seal nobody read before");
        assert_eq!(
            db.frozen_sorts() > 0,
            !far,
            "with no copy the handle sorts the frozen table itself"
        );
        assert!(db.in_flight().0, "nothing landed the seal");
        db.hold_seal_landing(false);
        db.settle().unwrap();
        assert_eq!(
            (db.seal_snapshots(), db.seal_table_snapshots()),
            (u64::from(far), u64::from(far)),
            "a copy only under the arm"
        );
        m.check(&db, "the writer after the landing");
        // A scan on the merge path, the store having no partition: the
        // next seal is near it and builds the copy.
        assert_eq!(db.levels().0, 0, "no partition yet");
        let mut sink = 0usize;
        db.scan(b"key-00000", 10, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        let before = db.seal_snapshots();
        for k in (0..3000u32).step_by(5) {
            m.append(&mut db, &format!("key-{k:05}"), "after-a-scan");
        }
        db.commit().unwrap();
        db.hold_seal_landing(true);
        db.seal().unwrap();
        let t = std::time::Instant::now();
        while db.seal_snapshots() == before {
            assert!(
                t.elapsed() < std::time::Duration::from_secs(30),
                "a seal after a scan published no copy"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        db.hold_seal_landing(false);
        db.settle().unwrap();
        m.check(&r, "a handle after the second landing");
        drop(r);
        db.close().unwrap();
    }
    // The block path's count, and the landings' bounds: a store with
    // partitions, sealed once with no scan and once after one, under the
    // default and under the seam.
    for far in [false, true] {
        let d = dir(&format!("seal-copy-far-blocks-{far}"));
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 1 << 30,
                partition_bytes: Some(2 << 10),
                // One seal's pieces stand until the test is done with them.
                l0_trigger: 1 << 20,
                seal_snapshot_far: far,
                ..common::options()
            },
        )
        .unwrap();
        let mut m = ScanModel::default();
        let key = |k: u32| format!("key-{k:06}");
        for k in (0..6000u32).step_by(3) {
            m.append(&mut db, &key(k), "p");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        assert!(db.levels().0 > 1, "several partitions");
        // The flush's own landings count as near for their ranks; this
        // seal, with no scan in the store's life, is far, and its count is
        // taken from the flush's, whatever the flush built.
        let drained = (db.seal_snapshots(), db.seal_table_snapshots());
        for k in (0..6000u32).step_by(7) {
            m.append(&mut db, &key(k), "unread");
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        let (ranked, pieces) = db.pieces_ranked();
        assert!(pieces > 0, "the seal's pieces stand");
        assert_eq!(
            (
                db.seal_snapshots() - drained.0,
                db.seal_table_snapshots() - drained.1
            ),
            (u64::from(far), u64::from(far)),
            "no scan in the store's life: a copy only under the arm"
        );
        assert_eq!(
            ranked, 0,
            "the landing far from reads published its pieces unranked"
        );
        // The first scan takes what the landing left, and answers right.
        m.check(&db, "the writer over pieces landed unranked");
        assert_eq!(db.pieces_ranked().0, pieces, "the scan ranked them");
        // A seal after a scan, through the block path: its copy, and its
        // pieces ranked at the landing, before anything scans again.
        let before = db.seal_table_snapshots();
        for k in (0..6000u32).step_by(11) {
            m.append(&mut db, &key(k), "read");
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        assert_eq!(
            db.seal_table_snapshots(),
            before + 1,
            "a seal after a scan through the block path builds its copy"
        );
        let (ranked, pieces) = db.pieces_ranked();
        assert_eq!(ranked, pieces, "a landing near reads ranked its pieces");
        m.check(&db, "the writer after both seals");
        db.close().unwrap();
    }
    // A drain's seal builds its copy, far from reads or not: shuffled, so
    // the table is hashed and the seal sorts it.
    {
        let d = dir("seal-copy-far-drain");
        let mut db = Db::create(&d, common::options()).unwrap();
        let mut m = ScanModel::default();
        for i in 0..4000u64 {
            m.append(&mut db, &format!("key-{:05}", i * 7919 % 4000), "a");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        assert_eq!(
            db.seal_table_snapshots(),
            1,
            "a drain's copy, nobody having scanned"
        );
        m.check(&db, "the writer after the drain");
        db.close().unwrap();
    }
}

/// A frozen table's snapshot lives on the table, not in the state it was
/// published into: a state the writer publishes while the seal runs --
/// here the switch to an ordered table a key above the store's greatest
/// makes -- holds no published snapshot, and the first scan over it, a
/// handle's or the writer's, carries the table's own forward instead of
/// sorting the table again. The seal sorted it once and nobody else does.
/// The seal is held after its publish until the settle, since the commit
/// that opens the run lands a seal that has finished.
// No piece is ranked whole: a landing near reads and the first scan over
// pieces landed far from reads take every piece's bounds and leave the
// ranks, and a build finds each piece key's cut where its walk stops at
// the key. The model holds every read, count and scan, through the writer
// and through a handle.
#[test]
fn the_pieces_are_never_ranked_whole() {
    let d = dir("ranks-whole");
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 1 << 30,
            partition_bytes: Some(2 << 10),
            // One seal's pieces stand until the test is done with them.
            l0_trigger: 1 << 20,
            ..common::options()
        },
    )
    .unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:06}");
    for k in (0..6000u32).step_by(3) {
        m.append(&mut db, &key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    assert!(db.levels().0 > 1, "several partitions");
    // A seal with no scan in the store's life lands far from reads and
    // takes neither ranks nor bounds.
    for k in (0..6000u32).step_by(7) {
        m.append(&mut db, &key(k), "far");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    let (ranks, bounds, pieces) = db.pieces_with_ranks();
    assert!(pieces > 0, "the seal's pieces stand");
    assert_eq!(
        (ranks, bounds),
        (0, 0),
        "a landing far from reads published its pieces bare"
    );
    // The first scan makes every partition's table: the bounds for
    // every piece, and no ranks.
    m.check(&db, "the writer over pieces landed bare");
    let (ranks, bounds, pieces) = db.pieces_with_ranks();
    assert_eq!(bounds, pieces, "the scan took every piece's bounds");
    assert_eq!(ranks, 0, "the scan ranked no piece whole");
    // A seal after a scan lands near reads: its landing takes the
    // bounds, and no ranks, before anything scans.
    for k in (0..6000u32).step_by(11) {
        m.append(&mut db, &key(k), "near");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    let (ranks, bounds, pieces) = db.pieces_with_ranks();
    assert_eq!(
        bounds, pieces,
        "a landing near reads took its pieces' bounds"
    );
    assert_eq!(ranks, 0, "a landing near reads ranked no piece whole");
    m.check(&db, "the writer after both seals");
    let r = db.reader().unwrap();
    m.check(&r, "a handle after both seals");
    drop(r);
    db.close().unwrap();
}

#[test]
fn a_frozen_tables_snapshot_outlives_the_state_it_was_published_in() {
    {
        let (mut db, mut m) = seal_snapshot_store_with(
            "frozen-snap-on-table-true",
            Options {
                seal_snapshot_far: true,
                ..common::options()
            },
        );
        db.hold_seal_landing(true);
        db.seal().unwrap();
        await_seal_snapshot(&db);
        // Above every key, over the empty live table: a direct run opens,
        // and its switch publishes a state with no snapshot in it.
        m.append(&mut db, "zz-00001", "after");
        m.append(&mut db, "zz-00002", "after");
        db.commit().unwrap();
        let r = db.reader().unwrap();
        m.check(&r, "a handle over the switched state");
        m.check(&db, "the writer over the switched state");
        assert_eq!(
            db.snapshot_builds(),
            0,
            "the handle and the writer carried the table's snapshot forward"
        );
        assert_eq!(db.frozen_sorts(), 0, "nobody sorted the frozen table alone");
        assert!(db.in_flight().0, "nothing landed the seal");
        db.hold_seal_landing(false);
        db.settle().unwrap();
        m.check(&r, "a handle after the landing");
        m.check(&db, "the writer after the landing");
        assert_eq!(db.seal_waits().seal_sorts, 1, "the seal sorted its table");
        drop(r);
        db.close().unwrap();
    }
}

/// The writer's snapshot carried across its freeze (`snapshot_carry`) is
/// the frozen table's whole order, set on the table at the freeze, so the
/// seal takes it rather than sorting the table again, and the reads
/// through the seal and after its landing answer as the model does.
#[test]
fn the_seal_takes_the_order_the_writers_freeze_carried() {
    let d = dir("seal-takes-carried-order");
    let opts = Options {
        seal_bytes: 1 << 30,
        partition_bytes: Some(64 << 10),
        snapshot_carry: true,
        direct_ingest: false,
        // The order set at the freeze itself, which this is about: off,
        // the look that carries the snapshot races the seal's own sort.
        freeze_settles: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    for k in 0..3000u32 {
        m.append(&mut db, &format!("key-{k:05}"), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    assert!(db.levels().0 > 1, "partitions for the forms to carry over");
    for k in (0..3000u32).step_by(3) {
        m.append(&mut db, &format!("key-{k:05}"), "u");
    }
    for k in 0..500u32 {
        m.append(&mut db, &format!("key-{k:05}a"), "n");
    }
    for k in (0..3000u32).step_by(11) {
        m.delete(&mut db, &format!("key-{k:05}"));
    }
    db.commit().unwrap();
    // A scan through the writer before the freeze, so its tables are in
    // use and the freeze carries them and the snapshot.
    m.check(&db, "the writer before the freeze");
    // The flush's seal sorted its own table; this seal is counted alone.
    let sorts_before = db.seal_waits().seal_sorts;
    db.seal().unwrap();
    m.check(&db, "the writer during the seal");
    let r = db.reader().unwrap();
    m.check(&r, "a handle during the seal");
    db.settle().unwrap();
    m.check(&db, "the writer after the landing");
    m.check(&r, "a handle after the landing");
    assert_eq!(
        db.seal_waits().seal_sorts,
        sorts_before,
        "the seal took the order the freeze set on its table"
    );
    assert_eq!(db.frozen_sorts(), 0, "and so did every reader");
    drop(r);
    db.close().unwrap();
}

/// A key the frozen table holds and the live table writes again is one
/// key on every path a scan takes, read from the snapshot's base -- the
/// frozen table's own run -- and its live runs together: a live
/// tombstone cuts the frozen values, a live append comes after them, a
/// frozen tombstone cuts what was older and nothing written live. The
/// store has partitions and a piece under the frozen table, and the seal
/// is held before it writes, so every scan meets all four sources;
/// through the writer and a handle, before and after the landing, on
/// every scan arm.
#[test]
fn a_live_write_over_the_frozen_table_is_one_key_on_every_scan_path() {
    let arms = scan_path_arms();
    let key = |k: u32| format!("key-{k:05}");
    for (name, base) in arms {
        let d = dir(&format!("live-over-frozen-{name}"));
        let mut db = Db::create(
            &d,
            Options {
                seal_bytes: 1 << 30,
                partition_bytes: Some(64 << 10),
                direct_ingest: false,
                ..base
            },
        )
        .unwrap();
        let mut m = ScanModel::default();
        for k in 0..3000u32 {
            m.append(&mut db, &key(k), "p");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        m.flushed();
        db.zpages_settle().unwrap();
        assert!(db.levels().0 > 1, "{name}: partitions under the rest");
        // A piece: updates and new keys sealed and landed over them.
        for k in (0..3000u32).step_by(5) {
            m.append(&mut db, &key(k), "q");
        }
        for k in (0..3000u32).step_by(13) {
            m.delete(&mut db, &key(k));
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        assert!(db.levels().1 >= 1, "{name}: a piece over the partitions");
        // The frozen table: values, tombstones, and keys of its own.
        for k in (0..3000u32).step_by(3) {
            m.append(&mut db, &key(k), "f");
        }
        for k in (0..3000u32).step_by(11) {
            m.delete(&mut db, &key(k));
        }
        for k in 0..400u32 {
            m.append(&mut db, &format!("key-{k:05}f"), "f");
        }
        db.commit().unwrap();
        m.check(&db, &format!("{name}: the writer before the freeze"));
        db.hold_seal_landing(true);
        db.seal().unwrap();
        assert!(db.in_flight().0, "{name}: the seal is held");
        // The live table over it: appends after frozen values and after
        // frozen tombstones, tombstones over frozen values, keys of its
        // own, and a key the frozen table made and the live one deletes.
        for k in (0..3000u32).step_by(4) {
            m.append(&mut db, &key(k), "l");
        }
        for k in (0..3000u32).step_by(9) {
            m.delete(&mut db, &key(k));
        }
        for k in (0..400u32).step_by(2) {
            m.delete(&mut db, &format!("key-{k:05}f"));
        }
        for k in 0..300u32 {
            m.append(&mut db, &format!("key-{k:05}l"), "l");
        }
        db.commit().unwrap();
        let r = db.reader().unwrap();
        m.check(&r, &format!("{name}: a handle during the seal"));
        m.check(&db, &format!("{name}: the writer during the seal"));
        db.hold_seal_landing(false);
        db.settle().unwrap();
        db.zpages_settle().unwrap();
        m.check(&r, &format!("{name}: a handle after the landing"));
        m.check(&db, &format!("{name}: the writer after the landing"));
        if name.contains("zpages") {
            // The point reads went through the form files and every partition
            // has one; without the block cache the scans' partition walks
            // went through them too, where the block path's walks stay raw.
            let c = db.zpage_counts();
            assert!(
                c.partitions > 0 && c.form_files == c.partitions && c.reads > 0,
                "{name}: the compact form served the checks: {c:?}"
            );
            assert!(
                !name.starts_with("nocache") || c.scans > 0,
                "{name}: the scans went through the form files: {c:?}"
            );
        }
        drop(r);
        db.close().unwrap();
    }
}

/// The scan paths a frozen table's keys reach a scan through, each the
/// arm that keeps it: the block cache's, the merge over unrouted sources
/// and a snapshot each handle builds alone.
fn scan_path_arms() -> [(&'static str, Options); 5] {
    [
        ("default", common::options()),
        // The compact form forced, with the block cache and without it: the
        // block path over the form files, and the merge and bulk-walk paths
        // through them.
        (
            "zpages",
            Options {
                zpages: supdb::ZPages::Always,
                zpages_min_bytes: 0,
                ..common::options()
            },
        ),
        (
            "nocachezpages",
            Options {
                zpages: supdb::ZPages::Always,
                zpages_min_bytes: 0,
                scan_block_cache: false,
                ..common::options()
            },
        ),
        (
            "nocache",
            Options {
                scan_block_cache: false,
                ..common::options()
            },
        ),
        (
            "unshared",
            Options {
                share_snapshot: false,
                ..common::options()
            },
        ),
    ]
}

/// The writer's snapshot holds the live table's keys alone over the
/// frozen table's own as its base, so the landing that seals the frozen
/// table keeps it with the base dropped: the writer's first scan after
/// the landing builds and extends nothing, where a snapshot of both
/// tables went with the frozen keys it held and was sorted again.
#[test]
fn the_writer_keeps_its_live_snapshot_across_a_landing() {
    let d = dir("live-snap-across-landing");
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 1 << 30,
            partition_bytes: Some(64 << 10),
            direct_ingest: false,
            ..common::options()
        },
    )
    .unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..3000u32 {
        m.append(&mut db, &key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    for k in (0..3000u32).step_by(3) {
        m.append(&mut db, &key(k), "f");
    }
    db.commit().unwrap();
    m.check(&db, "the writer before the freeze");
    db.hold_seal_landing(true);
    db.seal().unwrap();
    for k in (0..3000u32).step_by(7) {
        m.append(&mut db, &key(k), "l");
    }
    db.commit().unwrap();
    m.check(&db, "the writer during the seal");
    let before = (db.snapshot_builds(), db.snapshot_extends());
    db.hold_seal_landing(false);
    db.settle().unwrap();
    assert!(!db.in_flight().0, "the seal landed");
    m.check(&db, "the writer after the landing");
    assert_eq!(
        (db.snapshot_builds(), db.snapshot_extends()),
        before,
        "the writer's live snapshot stood across the landing"
    );
    db.close().unwrap();
}

// ------------------------------------------------------------------------
// The tail a `sync` hands to a seal without freezing it
// (`Options::adaptive_shape`): replaced by whichever side publishes first.

fn tail_key(i: u32) -> Vec<u8> {
    format!("k{i:08}").into_bytes()
}

/// A hundred-byte value carrying `ver`, the suite's shape, so a load of a
/// few thousand keys crosses a small seal.
fn tail_val(ver: u32) -> Vec<u8> {
    format!("{ver:08}{}", "x".repeat(92)).into_bytes()
}

fn tail_ver(v: &[u8]) -> u32 {
    std::str::from_utf8(&v[..8]).unwrap().parse().unwrap()
}

fn sup_files(d: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".sup"))
        .collect();
    v.sort();
    v
}

/// Reader threads over keys `0..n`, each holding one value whose version
/// never goes backwards: point reads, and scans that check the keys come
/// in order and every one is present. Returns the operations made.
fn tail_readers(
    db: &Db,
    n: u32,
    stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Vec<std::thread::JoinHandle<usize>> {
    (0..3u64)
        .map(|t| {
            let r = db.reader().unwrap();
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut seen: HashMap<u32, u32> = HashMap::new();
                let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ (t + 1);
                let mut ops = 0usize;
                // A floor under each thread's reads, whatever the window:
                // the callers' count of them bet the window would hold a
                // hundred, and a commit that stopped holding for the
                // upkeep made it short enough on a loaded box to lose.
                while ops < 50 || !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    let k = (x % n as u64) as u32;
                    if x.is_multiple_of(8) {
                        let mut expect = k;
                        r.scan(
                            &tail_key(k),
                            50,
                            kv(&mut |kk, v| {
                                assert_eq!(
                                    kk,
                                    tail_key(expect).as_slice(),
                                    "scan from {k}: key {expect} missing or out of order"
                                );
                                let ver = tail_ver(v);
                                let prev = seen.entry(expect).or_insert(0);
                                assert!(ver >= *prev, "key {expect} scanned {ver} after {prev}");
                                *prev = ver;
                                expect += 1;
                            }),
                        )
                        .unwrap();
                        assert_eq!(expect, (k + 50).min(n), "scan from {k} came up short");
                    } else {
                        let got = read_vec(&r, &tail_key(k));
                        assert_eq!(got.len(), 1, "key {k}: {} values", got.len());
                        let ver = tail_ver(&got[0]);
                        let prev = seen.entry(k).or_insert(0);
                        assert!(ver >= *prev, "key {k} read {ver} after {prev}");
                        *prev = ver;
                    }
                    ops += 1;
                }
                ops
            })
        })
        .collect()
}

/// `n` keys loaded in order under a seal small enough that the run closes
/// once mid-load, leaving a tail live beside a seal in flight or a
/// partition: the shape a durable-only `sync` used to leave for good.
fn load_ordered_with_tail(d: &std::path::Path, n: u32) -> Db {
    load_ordered_with_tail_opts(d, n, load_ordered_with_tail_options())
}

/// The options `load_ordered_with_tail` opens its store with.
fn load_ordered_with_tail_options() -> Options {
    Options {
        adaptive_shape: true,
        seal_bytes: 1 << 20,
        partition_bytes: Some(8 << 20),
        ..common::options()
    }
}

/// `load_ordered_with_tail` with the store opened under `opts`.
fn load_ordered_with_tail_opts(d: &std::path::Path, n: u32, opts: Options) -> Db {
    let mut db = Db::create(d, opts).unwrap();
    for i in 0..n {
        db.append(&tail_key(i), &tail_val(1));
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    // The run closed once mid-load -- its seal in flight or landed -- and
    // the keys since are the live tail. The unsealed count takes in the
    // frozen table too, so the tail's size is not read here; a sync over
    // an empty live table would hand nothing, which the tests then see.
    assert!(
        db.in_flight().0 || db.levels() == (1, 0),
        "the run closed once mid-load: {:?}, {:?}",
        db.in_flight(),
        db.levels()
    );
    assert!(db.unsealed_keys() > 0, "a tail beside the run that closed");
    db
}

/// An ordered load whose run closed once mid-load leaves a tail; a `sync`
/// hands the tail to a seal without freezing it, the seal lands beside the
/// first partition as a piece over its range, and the landing promotes
/// the piece by link: two partitions, no unsealed key, no merge. Reader
/// threads read and scan throughout, and every key reads once with its
/// value after. Before this the tail stayed live for good -- the sync
/// sealed nothing while a seal was in flight or a partition existed -- and
/// every read of another key searched it.
#[test]
fn an_ordered_tail_handed_at_sync_is_promoted_beside_the_partition() {
    let d = dir("handed-tail-ordered");
    let n = 14_000u32;
    let db = load_ordered_with_tail(&d, n);
    let merges_before = db.phase_ns().2;
    let mut db = db;
    db.sync().unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let readers = tail_readers(&db, n, &stop);
    let t = std::time::Instant::now();
    while !(db.levels() == (2, 0) && db.unsealed_keys() == 0) {
        assert!(
            t.elapsed() < std::time::Duration::from_secs(20),
            "the tail did not land and promote: levels {:?}, unsealed {}",
            db.levels(),
            db.unsealed_keys()
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    std::thread::sleep(std::time::Duration::from_millis(30));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let ops: usize = readers.into_iter().map(|h| h.join().unwrap()).sum();
    assert!(ops > 100, "the readers read: {ops}");
    assert_eq!(
        db.phase_ns().2,
        merges_before,
        "promoted by link, not merged"
    );
    // The landing retires the piece's and the old partition's files after
    // it has published the state the wait above read and written the
    // manifest; a settle joins the segment work, so the listing is of the
    // directory the landing leaves and not of the moment the state moved
    // (thirty milliseconds after it, the files were still there on a
    // loaded runner).
    db.settle().unwrap();
    let names = sup_files(&d);
    assert!(
        names.len() == 2 && names.iter().all(|nm| nm.starts_with("par-")),
        "two partitions and nothing else: {names:?}"
    );
    assert_eq!(db.tail_swaps(), (0, 1), "the landing replaced the table");
    let r = db.reader().unwrap();
    for i in 0..n {
        assert_eq!(read_vec(&r, &tail_key(i)), vec![tail_val(1)], "key {i}");
    }
    drop(r);
    db.close().unwrap();
    let db = Db::open(
        &d,
        Options {
            adaptive_shape: true,
            ..common::options()
        },
    )
    .unwrap();
    assert_eq!(db.levels(), (2, 0));
    for i in (0..n).step_by(37) {
        assert_eq!(
            read_vec(&db, &tail_key(i)),
            vec![tail_val(1)],
            "key {i} reopened"
        );
    }
}

/// The writer writes again before the handed seal lands, in both orders.
/// The landing first: the writer's next write finds the table replaced by
/// an empty one. The writer first: its write freezes the handed table
/// under a fresh one, forced by a seal slow enough -- a large hashed table
/// -- that the write comes before it. Which side swapped is asserted from
/// the store's own count, and every value reads exactly once before,
/// during and after, through reader threads and a handle.
#[test]
fn a_write_after_a_handed_seal_takes_a_fresh_table_from_whichever_side_swapped() {
    // The landing first.
    {
        let d = dir("handed-tail-landing-first");
        let n = 14_000u32;
        let mut db = load_ordered_with_tail(&d, n);
        assert_eq!(db.tail_swaps(), (0, 0), "no table replaced before the sync");
        db.sync().unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let readers = tail_readers(&db, n, &stop);
        // Waited for by the count the replacing leaves: the landing
        // publishes the state its fresh table is in and counts the swap
        // after, so the store reads no unsealed key a moment before the
        // count says who replaced the table.
        wait_for("the handed table's replacing", || db.tail_swaps() != (0, 0));
        assert_eq!(db.tail_swaps(), (0, 1), "the landing replaced the table");
        assert_eq!(db.unsealed_keys(), 0, "the tail landed");
        // Writes of every kind after: updates of loaded keys under the
        // readers, then -- the readers' model ends at `n` -- keys above
        // the store's greatest, which go direct again over the empty
        // table the landing installed.
        for k in (0..n).step_by(7) {
            db.put(&tail_key(k), &tail_val(2));
        }
        db.commit().unwrap();
        assert_eq!(db.tail_swaps(), (0, 1), "nothing for the writer to replace");
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let ops: usize = readers.into_iter().map(|h| h.join().unwrap()).sum();
        assert!(ops > 100, "the readers read: {ops}");
        for k in n..n + 2000 {
            db.append(&tail_key(k), &tail_val(1));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        let r = db.reader().unwrap();
        for k in 0..n + 2000 {
            let want = if k < n && k % 7 == 0 { 2 } else { 1 };
            assert_eq!(read_vec(&r, &tail_key(k)), vec![tail_val(want)], "key {k}");
        }
    }
    // The writer first.
    {
        let d = dir("handed-tail-writer-first");
        let n = 60_000u32;
        let mut db = Db::create(
            &d,
            Options {
                adaptive_shape: true,
                // Never on its own: the whole table is the sync's to hand.
                seal_bytes: 1 << 40,
                partition_bytes: Some(64 << 20),
                ..common::options()
            },
        )
        .unwrap();
        // Shuffled, so the table is hashed and its seal sorts and writes
        // sixty thousand keys: tens of milliseconds the write below beats.
        for i in 0..n {
            let k = (i as u64 * 7919 % n as u64) as u32;
            db.append(&tail_key(k), &tail_val(1));
            if i % 1000 == 999 {
                db.commit().unwrap();
            }
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let readers = tail_readers(&db, n, &stop);
        // The handed table's landing held until the writer has written
        // over it: the seal of sixty thousand keys is tens of
        // milliseconds, which a writer slow to come back after its sync
        // could lose, and the segment work, on a thread of its own, lands
        // a finished seal itself.
        db.hold_seal_landing(true);
        db.sync().unwrap();
        assert!(db.in_flight().0, "the tail's seal is in flight");
        db.put(&tail_key(3), &tail_val(2));
        assert_eq!(
            db.tail_swaps(),
            (1, 0),
            "the writer froze the handed table under a fresh one before the landing"
        );
        assert_eq!(read_vec(&db, &tail_key(3)), vec![tail_val(2)]);
        assert_eq!(read_vec(&db, &tail_key(4)), vec![tail_val(1)]);
        for k in (0..n).step_by(11) {
            db.put(&tail_key(k), &tail_val(2));
        }
        db.commit().unwrap();
        assert!(db.in_flight().0, "the held seal is in flight");
        db.hold_seal_landing(false);
        // Until the landing, the handed table is the frozen one and the
        // reads merge both; after it, the piece and the live table.
        let t = std::time::Instant::now();
        while db.in_flight().0 {
            assert!(
                t.elapsed() < std::time::Duration::from_secs(30),
                "the handed table did not land: unsealed {}",
                db.unsealed_keys()
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(
            db.unsealed_keys() < n as usize / 2,
            "the handed table went with its landing: unsealed {}",
            db.unsealed_keys()
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let ops: usize = readers.into_iter().map(|h| h.join().unwrap()).sum();
        assert!(ops > 100, "the readers read: {ops}");
        assert_eq!(db.tail_swaps(), (1, 0));
        db.flush().unwrap();
        let r = db.reader().unwrap();
        for k in 0..n {
            let want = if k % 11 == 0 || k == 3 { 2 } else { 1 };
            assert_eq!(read_vec(&r, &tail_key(k)), vec![tail_val(want)], "key {k}");
        }
    }
}

/// Partitions under a piece, the store each held-seal test below starts
/// from: three thousand keys flushed, then updates and tombstones over a
/// fifth and a thirteenth of them sealed and landed as a piece.
fn partitions_under_a_piece(name: &str, base: Options) -> (Db, ScanModel, PathBuf) {
    let d = dir(name);
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 1 << 30,
            partition_bytes: Some(64 << 10),
            direct_ingest: false,
            // No merge of the pieces the landings leave: a merge drops
            // the tombstones the model's scans still visit.
            l0_trigger: 64,
            ..base
        },
    )
    .unwrap();
    let key = |k: u32| format!("key-{k:05}");
    let mut m = ScanModel::default();
    for k in 0..3000u32 {
        m.append(&mut db, &key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.zpages_settle().unwrap();
    assert!(db.levels().0 > 1, "{name}: partitions under the rest");
    for k in (0..3000u32).step_by(5) {
        m.append(&mut db, &key(k), "q");
    }
    for k in (0..3000u32).step_by(13) {
        m.delete(&mut db, &key(k));
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(db.levels().1 >= 1, "{name}: a piece over the partitions");
    (db, m, d)
}

/// Frozen table `f` of three: values, tombstones and keys of its own,
/// each table over a different stride so every pair of them shares keys,
/// and two keys whose versions cross all three -- a value, a tombstone
/// and a value again, and two values under a tombstone -- committed and
/// sealed.
fn freeze_one_of_three(db: &mut Db, m: &mut ScanModel, f: u32) {
    let key = |k: u32| format!("key-{k:05}");
    for k in (0..3000u32).step_by(3 + f as usize) {
        m.append(db, &key(k), &format!("f{f}"));
    }
    for k in (0..3000u32).step_by(11 + 2 * f as usize) {
        m.delete(db, &key(k));
    }
    for k in 0..200u32 {
        m.append(db, &format!("key-{k:05}f{f}"), "f");
    }
    match f {
        0 => {
            m.append(db, "key-cross-a", "v0");
            m.append(db, "key-cross-b", "a");
        }
        1 => {
            m.delete(db, "key-cross-a");
            m.append(db, "key-cross-b", "b");
        }
        _ => {
            m.append(db, "key-cross-a", "v2");
            m.delete(db, "key-cross-b");
        }
    }
    db.commit().unwrap();
    db.seal().unwrap();
}

/// Three seals in flight, each held before it writes
/// (`hold_seal_landing`): the writer freezes into the room the list has
/// and waits for none of them, and every read path folds the three
/// frozen tables and the live one by age -- a tombstone in a newer frozen
/// table cuts the values of the older ones and of the piece and the
/// partition under them, and the values after it stand. Released, the
/// seals land in the order they were handed and every read holds after.
#[test]
fn a_writer_freezes_into_room_while_three_seals_are_held() {
    let key = |k: u32| format!("key-{k:05}");
    for (name, base) in scan_path_arms() {
        let (mut db, mut m, _) = partitions_under_a_piece(&format!("three-held-{name}"), base);
        let watch = Watchdog::arm("a freeze waited for a held seal: the list had no room");
        let w0 = db.seal_waits();
        db.hold_seal_landing(true);
        for f in 0..3u32 {
            freeze_one_of_three(&mut db, &mut m, f);
            assert_eq!(
                db.frozen_tables(),
                f as usize + 1,
                "{name}: frozen into room, the seals held"
            );
            m.check(&db, &format!("{name}: the writer over {} frozen", f + 1));
        }
        drop(watch);
        let w = db.seal_waits();
        assert_eq!(
            (
                w.join_wait_ns - w0.join_wait_ns,
                w.blocked_joins - w0.blocked_joins
            ),
            (0, 0),
            "{name}: no freeze waited: {w:?}"
        );
        // The live table over the three: values after frozen values and
        // after frozen tombstones, tombstones over frozen values, and a
        // key the oldest frozen table made that the live one deletes.
        for k in (0..3000u32).step_by(4) {
            m.append(&mut db, &key(k), "l");
        }
        for k in (0..3000u32).step_by(9) {
            m.delete(&mut db, &key(k));
        }
        for k in (0..200u32).step_by(2) {
            m.delete(&mut db, &format!("key-{k:05}f0"));
        }
        m.append(&mut db, "key-cross-a", "v3");
        db.commit().unwrap();
        let r = db.reader().unwrap();
        m.check(&r, &format!("{name}: a handle beside three held seals"));
        m.check(&db, &format!("{name}: the writer beside three held seals"));
        // The two crossing keys, spelled out: the middle table's tombstone
        // cut the oldest's value, and the newest's cut both of theirs.
        assert_eq!(
            read_vec(&db, b"key-cross-a"),
            vec![b"v2".to_vec(), b"v3".to_vec()],
            "{name}"
        );
        assert_eq!(db.count(b"key-cross-a").unwrap(), 2, "{name}");
        assert!(read_vec(&db, b"key-cross-b").is_empty(), "{name}");
        assert_eq!(db.count(b"key-cross-b").unwrap(), 0, "{name}");
        db.hold_seal_landing(false);
        db.settle().unwrap();
        assert_eq!(db.frozen_tables(), 0, "{name}: all three landed");
        db.zpages_settle().unwrap();
        m.check(&r, &format!("{name}: a handle after the landings"));
        m.check(&db, &format!("{name}: the writer after the landings"));
        if name.contains("zpages") {
            // The point reads went through the form files and every partition
            // has one; without the block cache the scans' partition walks
            // went through them too, where the block path's walks stay raw.
            let c = db.zpage_counts();
            assert!(
                c.partitions > 0 && c.form_files == c.partitions && c.reads > 0,
                "{name}: the compact form served the checks: {c:?}"
            );
            assert!(
                !name.starts_with("nocache") || c.scans > 0,
                "{name}: the scans went through the form files: {c:?}"
            );
        }
        drop(r);
        db.close().unwrap();
    }
}

/// A fourth freeze beside three held seals waits, and only for the front:
/// once the hold lifts the oldest lands, the freeze takes its room, and
/// the wait is counted once. The seals land in the order they were
/// handed, so a newer table's tombstone keeps cutting an older table's
/// values at every landing.
#[test]
fn a_fourth_freeze_waits_for_the_front_to_land() {
    let key = |k: u32| format!("key-{k:05}");
    let (mut db, mut m, _) = partitions_under_a_piece("fourth-freeze", common::options());
    let watch = Watchdog::arm("a freeze waited for a held seal, or the fourth past the release");
    db.hold_seal_landing(true);
    // The durable phase held as well, so once the release lets the front
    // land readable the seals behind it stay frozen: only the oldest
    // lands at all until it is durable. Without it the release let every
    // seal land, and a count of frozen tables after the fourth freeze
    // read zero as often as not on a loaded machine.
    db.hold_seal_durable(true);
    for f in 0..3u32 {
        freeze_one_of_three(&mut db, &mut m, f);
    }
    assert_eq!(db.frozen_tables(), 3);
    for k in (0..3000u32).step_by(7) {
        m.append(&mut db, &key(k), "f3");
    }
    m.append(&mut db, "key-cross-b", "c");
    db.commit().unwrap();
    let w0 = db.seal_waits();
    let release = db.release_seal_landing_after(std::time::Duration::from_millis(500));
    db.seal().unwrap();
    release.join().unwrap();
    drop(watch);
    let w = db.seal_waits();
    assert_eq!(
        w.blocked_joins - w0.blocked_joins,
        1,
        "the fourth freeze waited once: {w:?}"
    );
    assert!(w.join_wait_ns > w0.join_wait_ns, "{w:?}");
    assert_eq!(
        (w.frozen_byte_waits, w.frozen_byte_wait_ns),
        (w0.frozen_byte_waits, w0.frozen_byte_wait_ns),
        "for the count, which the bytes' wait is told apart from: {w:?}"
    );
    assert_eq!(
        db.frozen_tables(),
        3,
        "the fourth table frozen into the front's room"
    );
    m.check(&db, "the writer over the fourth frozen table");
    let r = db.reader().unwrap();
    m.check(&r, "a handle over the fourth frozen table");
    db.hold_seal_durable(false);
    db.settle().unwrap();
    assert_eq!(db.frozen_tables(), 0, "every seal landed");
    m.check(&db, "the writer after the landings");
    m.check(&r, "a handle after the landings");
    assert_eq!(
        read_vec(&db, b"key-cross-b"),
        vec![b"c".to_vec()],
        "the fourth table's value over the third's tombstone"
    );
}

/// The frozen tables are held to bytes as well as to a count
/// (`Options::frozen_bytes`). One store's shape three times, a table
/// frozen behind a held seal and a second one committed: bounded by the
/// count alone the second freezes beside the first and waits for
/// nothing; bounded at exactly what the two hold it does the same; a byte
/// under that it waits for the front's landing, freezes with none ahead,
/// and the wait is counted once, as the bytes'. The first table froze
/// under every bound, since one is frozen whatever it holds.
#[test]
fn a_freeze_past_the_frozen_tables_bytes_waits_for_the_front_to_land() {
    let key = |k: u32| format!("key-{k:05}");
    // What the second freeze holds, and whether it waited.
    let run = |name: &str, bound: usize, waits: bool| -> u64 {
        let (mut db, mut m, _) = partitions_under_a_piece(
            name,
            Options {
                frozen_bytes: bound,
                ..common::options()
            },
        );
        let watch = Watchdog::arm("a freeze within the frozen tables' bytes waited, or one past them outlasted the release");
        db.hold_seal_landing(true);
        // The durable phase held too, so the front's readable landing
        // is the one landing the release lets through.
        db.hold_seal_durable(true);
        freeze_one_of_three(&mut db, &mut m, 0);
        assert_eq!(db.frozen_tables(), 1, "{name}: one table frozen");
        for k in (0..3000u32).step_by(4) {
            m.append(&mut db, &key(k), "f1");
        }
        m.append(&mut db, "key-cross-b", "b");
        db.commit().unwrap();
        let (held, resolved) = db.frozen_bytes_held();
        assert_eq!(resolved, bound as u64, "{name}: the bound as given");
        // Each table at twice its capacity, the live one with the frozen,
        // by the census's own count of what the tables hold.
        let census: BTreeMap<String, u64> = db.memory_census().into_iter().collect();
        let cap = |k: &str| census.get(k).copied().unwrap_or(0);
        assert!(
            cap("mem_live_cap") > 0 && cap("mem_frozen_cap") > 0,
            "{name}: {census:?}"
        );
        assert_eq!(
            held,
            2 * (cap("mem_live_cap") + cap("mem_frozen_cap")),
            "{name}: {census:?}"
        );
        let w0 = db.seal_waits();
        let release =
            waits.then(|| db.release_seal_landing_after(std::time::Duration::from_millis(500)));
        db.seal().unwrap();
        let frozen = db.frozen_tables();
        let w = db.seal_waits();
        if let Some(r) = release {
            r.join().unwrap();
        }
        drop(watch);
        let ahead = |i: usize| w.frozen_ahead[i] - w0.frozen_ahead[i];
        if waits {
            assert_eq!(
                (
                    w.frozen_byte_waits - w0.frozen_byte_waits,
                    w.blocked_joins - w0.blocked_joins
                ),
                (1, 1),
                "{name}: the freeze waited once, for the bytes: {w:?}"
            );
            assert!(
                w.frozen_byte_wait_ns > w0.frozen_byte_wait_ns && w.join_wait_ns > w0.join_wait_ns,
                "{name}: {w:?}"
            );
            assert_eq!(frozen, 1, "{name}: frozen once the front had landed");
            assert_eq!((ahead(0), ahead(1)), (1, 0), "{name}: with none ahead");
        } else {
            assert_eq!(
                (
                    w.frozen_byte_waits - w0.frozen_byte_waits,
                    w.blocked_joins - w0.blocked_joins,
                    w.join_wait_ns - w0.join_wait_ns
                ),
                (0, 0, 0),
                "{name}: the freeze waited for nothing: {w:?}"
            );
            assert_eq!(frozen, 2, "{name}: frozen beside the first");
            assert_eq!((ahead(0), ahead(1)), (0, 1), "{name}: with one ahead");
        }
        m.check(&db, &format!("{name}: the writer over the frozen tables"));
        let r = db.reader().unwrap();
        m.check(&r, &format!("{name}: a handle over the frozen tables"));
        db.hold_seal_landing(false);
        db.hold_seal_durable(false);
        db.settle().unwrap();
        assert_eq!(db.frozen_tables(), 0, "{name}: every seal landed");
        m.check(&db, &format!("{name}: the writer after the landings"));
        m.check(&r, &format!("{name}: a handle after the landings"));
        held
    };
    let held = run("frozen-bytes-count", usize::MAX, false);
    assert!(held > 0);
    let at = run("frozen-bytes-at", held as usize, false);
    assert_eq!(at, held, "the same writes hold the same bytes");
    let under = run("frozen-bytes-under", held as usize - 1, true);
    assert_eq!(under, held, "the same writes hold the same bytes");
}

/// A store opened with no bound given takes one from the memory
/// available to the process (`Options::frozen_bytes` at zero): where the
/// platform says what that is, an eighth of it at most of the machine's,
/// and no bound where it does not.
#[test]
fn the_frozen_tables_bound_is_taken_from_the_memory_available() {
    let d = dir("frozen-bytes-auto");
    let db = Db::create(&d, common::options()).unwrap();
    let (_, bound) = db.frozen_bytes_held();
    let total = std::fs::read_to_string("/proc/meminfo").ok().and_then(|m| {
        let line = m.lines().find(|l| l.starts_with("MemTotal:"))?;
        let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kb * 1024)
    });
    match total {
        Some(total) => assert!(
            bound > 0 && bound <= total / 8,
            "an eighth of at most the machine's {total} bytes: {bound}"
        ),
        None => assert_eq!(bound, u64::MAX, "no memory to read, no bound"),
    }
}

/// A caller's handle claimed where the block tables it would make, beside
/// those standing, pass the block cache's budget keeps none
/// (`Reader::tables_refused`): its scans take the merge path and answer
/// as the writer's, and the tables standing are the writer's alone. Under
/// a budget that holds both, a handle claimed the same way makes its own
/// and gives them back at its drop. The writer's tables are held to
/// standing at the fixture, or the budget would refuse nothing of theirs.
#[test]
fn a_handle_whose_tables_pass_the_cache_budget_scans_without_them() {
    for (name, budget, refused) in [
        ("tables-refused", 1usize << 10, true),
        ("tables-made", 1usize << 30, false),
    ] {
        let (db, m, _) = partitions_under_a_piece(
            name,
            Options {
                scan_cache_bytes: budget,
                ..common::options()
            },
        );
        m.check(&db, &format!("{name}: the writer"));
        let (writer_tables, r0) = db.tables_held();
        assert!(writer_tables > 0, "{name}: the writer's scans made tables");
        // Each block at its vectors' bytes: two pointers, three words of
        // four bytes, a flag and a list's header.
        let census: BTreeMap<String, u64> = db.memory_census().into_iter().collect();
        assert_eq!(
            writer_tables,
            census["tab_blocks"] * (2 * 8 + 3 * 4 + 1 + 24),
            "{name}: the writer's tables at their blocks' bytes"
        );
        let off0 = db.forms_off_counts()[2];
        let r = db.reader().unwrap();
        m.check(&r, &format!("{name}: the handle"));
        let (now, refusals) = db.tables_held();
        let off = db.forms_off_counts()[2] - off0;
        if refused {
            assert_eq!(refusals - r0, 1, "{name}: the handle refused its tables");
            assert_eq!(now, writer_tables, "{name}: the writer's tables alone");
            assert!(off > 0, "{name}: the handle's scans took the merge path");
        } else {
            assert_eq!(refusals - r0, 0, "{name}: nothing refused");
            assert!(now > writer_tables, "{name}: the handle made its own");
            assert_eq!(off, 0, "{name}: every scan on the block path");
            drop(r);
            assert_eq!(
                db.tables_held().0,
                writer_tables,
                "{name}: the handle's tables given back at its drop"
            );
        }
    }
}

/// The budget a handle's tables are held to is met exactly: a handle
/// whose tables, beside the writer's, come to the budget makes them, and
/// one a byte over keeps none (`Reader::tables_refused`), under a budget
/// given and under the store's own (`Options::scan_cache_auto_bytes`).
/// The writer's tables over every partition, and a handle's the same
/// bytes, are held to that at the fixture.
#[test]
fn a_handles_tables_are_held_to_the_cache_budget_to_the_byte() {
    let total = |name: &str| -> u64 {
        let (db, m, _) = partitions_under_a_piece(name, common::options());
        m.check(&db, name);
        let (w, _) = db.tables_held();
        let r = db.reader().unwrap();
        m.check(&r, name);
        let (both, refused) = db.tables_held();
        assert_eq!(refused, 0, "{name}: no budget binds");
        assert_eq!(
            both,
            2 * w,
            "{name}: the handle's tables are the writer's bytes"
        );
        both
    };
    let both = total("tables-byte-free") as usize;
    for (name, given, auto, refused) in [
        ("tables-byte-at", both, 0, false),
        ("tables-byte-over", both - 1, 0, true),
        ("tables-byte-auto-at", 0, both, false),
        ("tables-byte-auto-over", 0, both - 1, true),
    ] {
        let (db, m, _) = partitions_under_a_piece(
            name,
            Options {
                scan_cache_bytes: given,
                scan_cache_auto_bytes: auto,
                ..common::options()
            },
        );
        m.check(&db, name);
        let (_, r0) = db.tables_held();
        let r = db.reader().unwrap();
        m.check(&r, name);
        let (_, r1) = db.tables_held();
        assert_eq!(r1 - r0, u64::from(refused), "{name}");
    }
}

/// A store's load under the room's seam (`ZInject::set_room`), the seam
/// left to the platform where `room` is `None`, and its seals: the seals
/// joined by the flush and a settle, the flush's own among them, those the
/// room's top made due under the threshold,
/// and the tops the live table was made with, read off the census after
/// every commit, each change once.
fn room_load(
    name: &str,
    room: Option<Option<(u64, u64, u64)>>,
    seal_bytes: usize,
    keys: u32,
    value: usize,
) -> (u64, u64, Vec<(u64, u64)>) {
    let d = dir(name);
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    match room {
        Some(Some((limit, others, kernel))) => inject.set_room(limit, others, kernel),
        Some(None) => inject.set_room_unread(),
        None => {}
    }
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes,
            // The share of the store's size no table of these loads would
            // pass; off, so that the threshold is `seal_bytes`.
            seal_max_pct: 0,
            zpages_inject: Some(inject),
            ..common::options()
        },
    )
    .unwrap();
    // The top and the reserve the room it was read from left out for a
    // merge's cuts, as one: the census reads both off the live table.
    let top = |db: &Db| {
        let c = db.memory_census();
        let get = |name: &str| c.iter().find(|(k, _)| k == name).map(|(_, v)| *v);
        get("room_top").map(|t| (t, get("room_reserve").unwrap_or(0)))
    };
    let mut tops = Vec::new();
    tops.extend(top(&db));
    let v = vec![b'v'; value];
    for k in 0..keys {
        // Out of order, so that the hashed table takes every key and no
        // run of ordered ingest does: an odd multiplier is one to one on
        // the 32-bit words.
        let key = k.wrapping_mul(2_654_435_761);
        db.append(format!("key-{key:010}").as_bytes(), &v);
        if k % 100 == 99 {
            db.commit().unwrap();
            if let Some(t) = top(&db) {
                if tops.last() != Some(&t) {
                    tops.push(t);
                }
            }
        }
    }
    db.commit().unwrap();
    // Every seal joined, the flush's own among them: a flush is answered
    // before its seal is joined, and the settle joins it.
    db.flush().unwrap();
    db.settle().unwrap();
    let w = db.seal_waits();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    (w.joins, w.room_seals, tops)
}

/// A fresh table's top is the room read as it is made, over the tables
/// that may stand (`Options::room_top`): the limit less the process's
/// other owners and the kernel's charge, over three, whatever the store's
/// own tables hold at the time -- the seam reads them into the group's
/// anonymous bytes as the platform does, so a rule that left them in would
/// read a top that falls as tables are made. Each of the three moved both
/// ways moves the top by its share, and every table of a load of several
/// is made with the same one.
#[test]
fn a_tables_top_is_the_room_over_the_tables_that_may_stand() {
    let mb = |x: u64| x << 20;
    let (limit, others, kernel) = (mb(600), mb(60), mb(30));
    let at = |name: &str, l: u64, o: u64, k: u64| {
        let (seals, _, tops) = room_load(name, Some(Some((l, o, k))), 1 << 20, 20_000, 400);
        assert!(seals >= 3, "{name}: the load seals {seals} tables");
        assert!(!tops.is_empty(), "{name}: no table read a top");
        for &(t, r) in &tops {
            assert_eq!(t, (l - o - k - r) / 3, "{name}: every table's top");
        }
        // The first table is the open's, which reads no merge's keys; a
        // later one reads the keys the merges walk.
        assert_eq!(tops[0].1, 0, "{name}: the open's table");
        assert!(
            tops.iter().any(|&(_, r)| r > 0),
            "{name}: no table read a merge's keys"
        );
        // A merge holds at most `FENCE_MAX` bytes of a key beside its
        // offset, 24 a key, and no more keys than the load wrote.
        for &(_, r) in &tops {
            assert_eq!(r % 24, 0, "{name}: {r} bytes a whole count of keys");
            assert!(r <= 20_000 * 24, "{name}: {r} bytes past every key");
        }
        tops[0].0
    };
    let base = at("room-top-base", limit, others, kernel);
    assert_eq!(base, mb(170));
    assert!(at("room-top-limit-up", limit + mb(30), others, kernel) > base);
    assert!(at("room-top-limit-down", limit - mb(30), others, kernel) < base);
    assert!(at("room-top-others-up", limit, others + mb(30), kernel) < base);
    assert!(at("room-top-others-down", limit, others - mb(30), kernel) > base);
    assert!(at("room-top-kernel-up", limit, others, kernel + mb(15)) < base);
    assert!(at("room-top-kernel-down", limit, others, kernel - mb(15)) > base);
}

/// The room is read again at every landing, not only as a table is made
/// (`Maint::publish_segs_with`): a seal's landing held while the other
/// owners' reading grows, the live table made before it keeps the top it
/// was made with until the landing, and takes the grown room's at it.
#[test]
fn a_landing_reads_the_room_again_and_shrinks_the_live_tables_top() {
    let mb = |x: u64| x << 20;
    let (limit, kernel) = (mb(600), mb(30));
    let d = dir("room-landing");
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_room(limit, mb(60), kernel);
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 1 << 20,
            seal_max_pct: 0,
            zpages_inject: Some(inject.clone()),
            ..common::options()
        },
    )
    .unwrap();
    let room = |db: &Db| {
        let c = db.memory_census();
        // The census leaves a zero out: no reserve is a reserve of none.
        let get = |name: &str| c.iter().find(|(k, _)| k == name).map(|(_, v)| *v);
        (get("room_top").unwrap(), get("room_reserve").unwrap_or(0))
    };
    db.hold_readable_landing(true);
    let v = vec![b'v'; 400];
    let mut k = 0u32;
    // One seal: a table past the threshold frozen, its landing held, and
    // a fresh one made, whose top reads the room as it stands.
    let frozen = |db: &Db| {
        db.memory_census()
            .iter()
            .any(|(k, v)| (k == "mem_frozen_n" || k == "mem_handed_n") && *v > 0)
    };
    while !frozen(&db) {
        for _ in 0..100 {
            let key = k.wrapping_mul(2_654_435_761);
            db.append(format!("key-{key:010}").as_bytes(), &v);
            k += 1;
        }
        db.commit().unwrap();
        assert!(k < 20_000, "no seal in {k} keys");
    }
    let (before, r0) = room(&db);
    assert_eq!(
        before,
        (limit - mb(60) - kernel - r0) / 3,
        "the fresh table's top"
    );
    inject.set_room(limit, mb(300), kernel);
    assert_eq!(
        room(&db).0,
        before,
        "nothing reads the room before the landing"
    );
    db.hold_readable_landing(false);
    db.settle().unwrap();
    let (after, r1) = room(&db);
    assert_eq!(
        after,
        (limit - mb(300) - kernel - r1) / 3,
        "the landing's top"
    );
    assert!(
        after < before,
        "the grown reading shrank the top: {before} -> {after}"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Where the room holds the tables the threshold makes, the room seals
/// nothing and the seals are the ones a store with no limit read makes,
/// by count; with no limit read a table has no top at all.
#[test]
fn a_room_with_space_leaves_the_seals_the_threshold_makes() {
    let (unread, unread_room, unread_tops) =
        room_load("room-space-unread", Some(None), 2 << 20, 40_000, 400);
    assert!(
        unread_tops.is_empty(),
        "no limit read, no top: {unread_tops:?}"
    );
    assert_eq!(unread_room, 0);
    assert!(unread >= 4, "the fixture seals {unread} tables");
    let (roomy, roomy_room, tops) = room_load(
        "room-space",
        Some(Some((1 << 40, 1 << 20, 1 << 20))),
        2 << 20,
        40_000,
        400,
    );
    assert!(!tops.is_empty());
    assert_eq!(roomy_room, 0, "the room sealed none");
    assert_eq!(roomy, unread, "the threshold's seals, by count");
}

/// Where the room's top is below the tables the threshold makes, a table
/// is sealed once its blocks reach the top, each seal the room's; where
/// the top is below what a table's first blocks take, a table is still
/// not sealed before it holds `SEAL_CAP_FLOOR` of records -- a megabyte
/// of keys and values here is never sealed by the room, two are.
#[test]
fn a_small_room_seals_a_table_at_its_top_and_no_sooner_than_the_floor() {
    let mb = |x: u64| x << 20;
    // A threshold of 256 MiB no table of this load reaches; a top of 24
    // MiB each table's blocks pass.
    let (seals, room, _) = room_load(
        "room-small",
        Some(Some((mb(80), mb(4), mb(4)))),
        256 << 20,
        120_000,
        400,
    );
    assert!(room >= 2, "the small room sealed {room} of {seals}");
    // The same load with no limit read seals at the flush alone: the
    // room's seals are every seal but the flush's.
    let (unread, unread_room, _) =
        room_load("room-small-unread", Some(None), 256 << 20, 120_000, 400);
    assert_eq!((unread, unread_room), (1, 0), "the threshold seals nothing");
    assert_eq!(seals, room + 1, "every seal the room's but the flush's");
    // A top of a few kilobytes, which the table's first blocks pass at its
    // first write: a megabyte's records less a little are never sealed, two
    // megabytes' are, by the floor.
    let tiny = Some(Some((mb(10), mb(5), mb(5) - (12 << 10))));
    let (under, under_room, _) = room_load("room-floor-under", tiny, 256 << 20, 2_000, 400);
    assert_eq!(
        (under, under_room),
        (1, 0),
        "under the floor the flush alone seals"
    );
    let (over, over_room, _) = room_load("room-floor-over", tiny, 256 << 20, 6_000, 400);
    assert!(
        over_room >= 1,
        "past the floor the room seals: {over} {over_room}"
    );
}

/// A table `sync` handed to a seal is frozen at the writer's next write
/// once the list has room, and room is the bytes' too: beside one frozen
/// table whose seal is held, past the bytes, the write waits for the
/// front's landing and then freezes the handed table with none ahead;
/// bounded by the count alone it freezes it beside the first at once.
#[test]
fn a_handed_tail_past_the_frozen_tables_bytes_waits_for_the_front() {
    for (name, bound, waits) in [
        ("handed-bytes", 1usize, true),
        ("handed-bytes-count", usize::MAX, false),
    ] {
        let (mut db, mut m, _) = partitions_under_a_piece(
            name,
            Options {
                adaptive_shape: true,
                frozen_bytes: bound,
                ..common::options()
            },
        );
        let watch = Watchdog::arm(
            "the write after a hand-off waited within the bytes, or past them outlasted the release",
        );
        db.hold_seal_landing(true);
        db.hold_seal_durable(true);
        freeze_one_of_three(&mut db, &mut m, 0);
        assert_eq!(db.frozen_tables(), 1, "{name}");
        // Shuffled, so the tail is hashed and goes to a seal.
        for i in 0..500u32 {
            m.append(&mut db, &format!("key-{:05}t", i * 7919 % 500), "t");
        }
        db.commit().unwrap();
        db.sync().unwrap();
        assert_eq!(db.tail_swaps(), (0, 0), "{name}: handed, not yet replaced");
        let w0 = db.seal_waits();
        let release =
            waits.then(|| db.release_seal_landing_after(std::time::Duration::from_millis(500)));
        m.append(&mut db, "key-00001", "w");
        db.commit().unwrap();
        let frozen = db.frozen_tables();
        let w = db.seal_waits();
        if let Some(r) = release {
            r.join().unwrap();
        }
        drop(watch);
        assert_eq!(
            db.tail_swaps(),
            (1, 0),
            "{name}: the write froze the handed table"
        );
        assert_eq!(
            (
                w.frozen_byte_waits - w0.frozen_byte_waits,
                w.blocked_joins - w0.blocked_joins,
                frozen
            ),
            if waits { (1, 1, 1) } else { (0, 0, 2) },
            "{name}: {w:?}"
        );
        let r = db.reader().unwrap();
        m.check(
            &r,
            &format!("{name}: a handle over the handed table frozen"),
        );
        m.check(
            &db,
            &format!("{name}: the writer over the handed table frozen"),
        );
        db.hold_seal_landing(false);
        db.hold_seal_durable(false);
        db.settle().unwrap();
        assert_eq!(db.frozen_tables(), 0, "{name}");
        m.check(&r, &format!("{name}: a handle after the landings"));
        m.check(&db, &format!("{name}: the writer after the landings"));
    }
}

/// A table `sync` hands to a seal beside two frozen tables whose seals
/// are held: the writer's next write freezes it into the third room and
/// waits for neither, where a list of one parked the write until the
/// frozen slot emptied. Its seal lands behind the other two.
#[test]
fn a_handed_tail_freezes_into_room_beside_two_seals() {
    let (mut db, mut m, _) = partitions_under_a_piece(
        "handed-into-room",
        Options {
            adaptive_shape: true,
            ..common::options()
        },
    );
    let watch = Watchdog::arm("a freeze or the write after the hand-off waited for a held seal");
    let w0 = db.seal_waits();
    db.hold_seal_landing(true);
    for f in 0..2u32 {
        freeze_one_of_three(&mut db, &mut m, f);
    }
    assert_eq!(db.frozen_tables(), 2);
    // Shuffled, so the tail is hashed and goes to a seal.
    for i in 0..500u32 {
        m.append(&mut db, &format!("key-{:05}t", i * 7919 % 500), "t");
    }
    db.commit().unwrap();
    db.sync().unwrap();
    assert_eq!(db.tail_swaps(), (0, 0), "handed, not yet replaced");
    m.append(&mut db, "key-00001", "w");
    db.commit().unwrap();
    drop(watch);
    assert_eq!(db.tail_swaps(), (1, 0), "the write froze the handed table");
    assert_eq!(db.frozen_tables(), 3, "into the third room");
    let w = db.seal_waits();
    assert_eq!(
        (
            w.join_wait_ns - w0.join_wait_ns,
            w.blocked_joins - w0.blocked_joins
        ),
        (0, 0),
        "{w:?}"
    );
    let r = db.reader().unwrap();
    m.check(&r, "a handle over three frozen, the newest handed");
    m.check(&db, "the writer over three frozen, the newest handed");
    db.hold_seal_landing(false);
    db.settle().unwrap();
    assert_eq!(db.frozen_tables(), 0);
    m.check(&r, "a handle after the landings");
    m.check(&db, "the writer after the landings");
}

/// Every file of a store copied as it stands, as a crash at this instant
/// would leave it on a device that kept every write. A file gone between
/// the listing and its copy -- a merge's temp name renamed or removed --
/// is left out, as a crash before its creation would leave it: no
/// manifest names a file of work that has not landed.
fn copy_store(from: &std::path::Path, to: &std::path::Path) {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if !e.file_type().unwrap().is_file() {
            continue;
        }
        match std::fs::copy(e.path(), to.join(e.file_name())) {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => panic!("copying {:?}: {err}", e.path()),
        }
    }
}

/// A crash with three seals in flight, the store copied as it stood with
/// nothing writing a file: all three held before they write, and the
/// oldest between its phases -- its segment renamed into place, unsynced
/// and named in no manifest -- with the two behind it held before they
/// write. Each copy opens to every committed key: the manifest covers
/// nothing the three sealed, open sweeps the segments it does not name,
/// and the WAL replays the three tables' records by sequence, refusing
/// no gap.
#[test]
fn a_crash_with_three_seals_in_flight_replays_them_all() {
    for between in [false, true] {
        let name = format!("crash-three-{between}");
        let (mut db, mut m, src) = partitions_under_a_piece(&name, common::options());
        let watch = Watchdog::arm("a freeze waited for a held seal");
        if between {
            db.hold_seal_durable(true);
            freeze_one_of_three(&mut db, &mut m, 0);
            wait_for("the oldest seal's readable landing", || {
                db.frozen_tables() == 0
            });
            db.hold_seal_landing(true);
            for f in 1..3u32 {
                freeze_one_of_three(&mut db, &mut m, f);
            }
            assert_eq!(db.frozen_tables(), 2);
        } else {
            db.hold_seal_landing(true);
            for f in 0..3u32 {
                freeze_one_of_three(&mut db, &mut m, f);
            }
            assert_eq!(db.frozen_tables(), 3);
        }
        drop(watch);
        assert!(db.in_flight().0);
        m.append(&mut db, "key-00002", "after");
        db.commit().unwrap();
        let copy = dir(&format!("{name}-copy"));
        copy_store(&src, &copy);
        // Opened as the store was made: no merge of the pieces at open.
        let opts = Options {
            l0_trigger: 64,
            ..common::options()
        };
        let opened = Db::open(&copy, opts.clone()).unwrap();
        m.check(&opened, &format!("{name}: the crash copy reopened"));
        drop(opened);
        db.hold_seal_durable(false);
        db.hold_seal_landing(false);
        db.settle().unwrap();
        m.check(&db, &format!("{name}: the store itself, landed"));
        // The close is a flush.
        db.close().unwrap();
        m.flushed();
        let reopened = Db::open(&src, opts).unwrap();
        m.check(&reopened, &format!("{name}: the store reopened"));
    }
}

/// Reader handles on their own threads keep answering while the writer
/// freezes three tables at a time under held seals and releases them to
/// land under the readers, round after round: every value read is one
/// the writer wrote for that key, a key's version never goes backwards
/// for one reader, and a scan comes back in key order.
#[test]
fn readers_on_threads_keep_answering_beside_three_frozen_tables() {
    let d = dir("readers-three-frozen");
    let opts = Options {
        // Only the test's own seals freeze: no commit seals at a share of
        // the store (`Options::seal_max_pct`), whose floor of a megabyte
        // the commits of the rounds' landings reached on a loaded runner,
        // each round's landings taking as many commits as they took time,
        // and a commit in the held round after froze a fourth table.
        seal_bytes: 1 << 30,
        seal_max_pct: 0,
        partition_bytes: Some(64 << 10),
        l0_trigger: 2,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let keys = 3000u32;
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    for k in 0..keys {
        db.append(&key(k), b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut threads = Vec::new();
    for t in 0..3u64 {
        let r = db.reader().unwrap();
        let stop = stop.clone();
        threads.push(std::thread::spawn(move || {
            let mut seen: HashMap<u32, u64> = HashMap::new();
            let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ t;
            let (mut reads, mut scans) = (0usize, 0usize);
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                if x.is_multiple_of(8) {
                    let mut last: Option<Vec<u8>> = None;
                    r.scan(
                        &key(k),
                        20,
                        kv(&mut |kk, v| {
                            if let Some(l) = &last {
                                assert!(l.as_slice() < kk, "a scan out of key order");
                            }
                            last = Some(kk.to_vec());
                            let s = std::str::from_utf8(v).unwrap();
                            assert!(
                                s.parse::<u64>().is_ok(),
                                "a scanned value that is no version: {s}"
                            );
                        }),
                    )
                    .unwrap();
                    scans += 1;
                } else {
                    let got = read_vec(&r, &key(k));
                    assert!(got.len() <= 1, "a put key with two values");
                    if let Some(v) = got.first() {
                        let ver: u64 = std::str::from_utf8(v).unwrap().parse().unwrap();
                        let prev = seen.entry(k).or_insert(0);
                        assert!(
                            ver >= *prev,
                            "a version that went backwards: key {k} read {ver} after {prev}"
                        );
                        *prev = ver;
                    }
                    reads += 1;
                }
            }
            (reads, scans)
        }));
    }
    let mut x = 42u64;
    let mut ver = 0u64;
    let mut deepest = 0usize;
    for _ in 0..12 {
        let watch = Watchdog::arm("a freeze waited for a held seal: the list had no room");
        db.hold_seal_landing(true);
        for _ in 0..3 {
            for _ in 0..4 {
                ver += 1;
                for _ in 0..50 {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    let k = (x % keys as u64) as u32;
                    db.put(&key(k), ver.to_string().as_bytes());
                }
                db.commit().unwrap();
            }
            db.seal().unwrap();
            deepest = deepest.max(db.frozen_tables());
        }
        drop(watch);
        // Writes over the three while they are held, then the landings
        // under the readers and under the writes that follow.
        for _ in 0..4 {
            ver += 1;
            for _ in 0..50 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                db.put(&key(k), ver.to_string().as_bytes());
            }
            db.commit().unwrap();
        }
        db.hold_seal_landing(false);
        // The landings under the readers and under writes, all of them
        // before the next round holds again: a seal released for less
        // than its poll would be held once more, and the round's first
        // freeze would wait on it for good.
        let watch = Watchdog::arm("the released seals did not land");
        while db.frozen_tables() > 0 {
            ver += 1;
            for _ in 0..50 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                db.put(&key(k), ver.to_string().as_bytes());
            }
            db.commit().unwrap();
        }
        drop(watch);
    }
    db.flush().unwrap();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut total = (0usize, 0usize);
    for t in threads {
        let (r, s) = t.join().unwrap();
        total.0 += r;
        total.1 += s;
    }
    assert_eq!(deepest, 3, "the list reached three");
    assert!(
        total.0 > 1000 && total.1 > 100,
        "the readers read: {total:?}"
    );
    let r = db.reader().unwrap();
    for k in (0..keys).step_by(97) {
        assert_eq!(read_vec(&db, &key(k)), read_vec(&r, &key(k)), "key {k}");
    }
}

/// A table a `sync` handed to a seal is final, and the seal sets its
/// snapshot on the table while it is still live (`FrozenSnaps`); the
/// writer's next write freezes it, and the first scan over that state, a
/// handle's, carries the seal's copy forward with the live key alone. The
/// seal publishes into a state only a snapshot of that state's own frozen
/// table, which a handed table was not when the seal made it. The seal
/// is held before it
/// writes, so the write freezes the table on every run.
#[test]
fn a_handed_tables_seal_snapshot_serves_the_state_that_freezes_it() {
    {
        let d = dir("handed-snap-true");
        let mut db = Db::create(
            &d,
            Options {
                adaptive_shape: true,
                // Never on its own: the whole table is the sync's to hand.
                seal_bytes: 1 << 40,
                partition_bytes: Some(64 << 20),
                // The seal's copy is what is tested, and nothing scans
                // the store before its seal: built whatever the reads
                // (`Options::seal_snapshot_far`).
                seal_snapshot_far: true,
                ..common::options()
            },
        )
        .unwrap();
        let n = 4000u64;
        let mut m = ScanModel::default();
        // Shuffled, so the table is hashed and the seal sorts it.
        for i in 0..n {
            m.append(&mut db, &format!("key-{:05}", i * 7919 % n), "a");
        }
        db.commit().unwrap();
        db.hold_seal_landing(true);
        db.sync().unwrap();
        assert!(db.in_flight().0, "the handed table's seal is in flight");
        // The copy made, its publish refused -- the seal's time is counted
        // after both -- and set on the table.
        wait_for("the seal's snapshot", || {
            db.seal_waits().seal_snap_ns > 0 && db.seal_table_snapshots() == 1
        });
        assert_eq!(
            db.seal_snapshots(),
            0,
            "the handed table is live: no publish"
        );
        m.append(&mut db, "key-00007", "b");
        db.commit().unwrap();
        assert_eq!(db.tail_swaps(), (1, 0), "the write froze the handed table");
        let builds = db.snapshot_builds();
        let r = db.reader().unwrap();
        m.check(&r, "a handle over the frozen handed table");
        assert_eq!(
            db.snapshot_builds(),
            builds,
            "the handle carried the seal's copy forward"
        );
        m.check(&db, "the writer over the frozen handed table");
        assert_eq!(db.frozen_sorts(), 0, "nobody sorted the handed table alone");
        db.hold_seal_landing(false);
        db.settle().unwrap();
        m.check(&r, "a handle after the landing");
        m.check(&db, "the writer after the landing");
        drop(r);
        db.close().unwrap();
    }
}

/// A hashed tail -- shuffled writes -- handed while a seal is in flight:
/// the frozen slot is that seal's, so the tail goes without a freeze, and
/// lands after it as a piece over the partition, which shuffled keys
/// cannot promote. Every key reads right through the landings, and both
/// WALs -- the frozen table's and the handed one's -- are retired by
/// their own landings. The seal in flight is held before it writes
/// (`hold_seal_landing`), so it is in flight at the sync on every run and
/// not only where the machine's timing puts it there.
#[test]
fn a_hashed_tail_handed_beside_a_seal_in_flight_lands_as_a_piece() {
    let d = dir("handed-tail-hashed");
    let n = 40_000u32;
    let mut db = Db::create(
        &d,
        Options {
            adaptive_shape: true,
            seal_bytes: 4 << 20,
            partition_bytes: Some(64 << 20),
            // Buffered commits, the arm's shape, so the tail's few commits
            // do not wait out the seal in flight.
            sync: supdb::SyncPolicy::EveryN(u32::MAX),
            // Each seal's own WAL, retired by its own landing.
            seal_rotates_wal: true,
            ..common::options()
        },
    )
    .unwrap();
    db.hold_seal_landing(true);
    for i in 0..n {
        let k = (i as u64 * 7919 % n as u64) as u32;
        db.append(&tail_key(k), &tail_val(1));
        if i % 200 == 199 {
            db.commit().unwrap();
        }
    }
    // The run's seal is in flight, held, and nothing has landed: every key
    // is in the frozen table or the live tail, which is the case the test
    // is about.
    assert!(
        db.in_flight().0 && db.levels() == (0, 0),
        "a seal in flight and nothing landed: {:?}, {:?}",
        db.in_flight(),
        db.levels()
    );
    assert_eq!(db.unsealed_keys(), n as usize);
    db.sync().unwrap();
    assert!(
        db.in_flight().0 && db.unsealed_keys() == n as usize,
        "the tail handed, and still live beside the frozen table"
    );
    assert_eq!(db.segments(), 2, "two tables whose seals are in flight");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let readers = tail_readers(&db, n, &stop);
    db.hold_seal_landing(false);
    let t = std::time::Instant::now();
    while db.unsealed_keys() > 0 || db.in_flight().0 {
        assert!(
            t.elapsed() < std::time::Duration::from_secs(30),
            "the seals did not land: levels {:?}, unsealed {}",
            db.levels(),
            db.unsealed_keys()
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let ops: usize = readers.into_iter().map(|h| h.join().unwrap()).sum();
    assert!(ops > 100, "the readers read: {ops}");
    assert_eq!(
        db.levels(),
        (1, 1),
        "the partition, and the tail as a piece"
    );
    assert_eq!(db.tail_swaps(), (0, 1));
    // Every seal is durable, its WAL retired behind its own manifest.
    db.settle().unwrap();
    // The first seal rotated to wal-1, the hand-off to wal-2; each landing
    // retired its own.
    assert!(
        !d.join("wal-00000000").exists(),
        "the frozen table's WAL retired"
    );
    assert!(
        !d.join("wal-00000001").exists(),
        "the handed table's WAL retired"
    );
    assert!(d.join("wal-00000002").exists(), "the live WAL");
    let r = db.reader().unwrap();
    for k in 0..n {
        assert_eq!(read_vec(&r, &tail_key(k)), vec![tail_val(1)], "key {k}");
    }
    drop(r);
    db.close().unwrap();
}

/// Keys written into the fresh live table while the seal runs: past the
/// frozen keys, between them, and over them -- an append, a delete, a
/// delete and then an append. A handle's scan extends the published
/// snapshot with them rather than sorting everything, and the frozen
/// runs come along; a second batch is carried onto that extension. Only
/// a writer operation lands the seal inline, and a commit lands one that
/// has finished, so the seal is held after its publish
/// (`hold_seal_landing`) until the settle: the commits once came within
/// milliseconds of the publish on the bet that the seal thread could not
/// have finished, and a seal written faster won the bet back.
#[test]
fn a_handle_extends_the_seals_snapshot_with_the_keys_written_after_it() {
    let (mut db, mut m) = seal_snapshot_store("seal-snapshot-extends");
    let key = |k: u32| format!("key-{k:05}");
    db.hold_seal_landing(true);
    db.seal().unwrap();
    for k in 3000..3200u32 {
        m.append(&mut db, &key(k), "live");
    }
    for k in (1..3000u32).step_by(11) {
        m.append(&mut db, &key(k), "live-over-frozen");
    }
    for k in (2..3000u32).step_by(13) {
        m.delete(&mut db, &key(k));
    }
    for k in (4..3000u32).step_by(26) {
        m.append(&mut db, &key(k), "live-after-delete");
    }
    m.append(&mut db, "key-01000x", "between");
    db.commit().unwrap();
    assert!(
        db.in_flight().0,
        "the seal is still in flight after the first commit"
    );
    await_seal_snapshot(&db);
    let r = db.reader().unwrap();
    // One scan brings the handle's snapshot current: an extension of the
    // seal's, not a build.
    m.check_one(
        &r,
        key(0).as_bytes(),
        5,
        "a handle's first scan during the seal",
    );
    assert_eq!(db.snapshot_builds(), 0, "the handle built no snapshot");
    assert!(
        db.snapshot_extends() >= 1,
        "the handle extended the seal's snapshot"
    );
    // A second batch, committed at once: the handle files it into the
    // extension it holds, or carries that forward, and builds nothing.
    for k in (5..3000u32).step_by(17) {
        m.append(&mut db, &key(k), "live-again");
    }
    m.delete(&mut db, &key(3100));
    db.commit().unwrap();
    assert!(
        db.in_flight().0,
        "the seal is still in flight after the second commit"
    );
    m.check_one(
        &r,
        key(0).as_bytes(),
        5,
        "a handle's scan after the second batch",
    );
    assert_eq!(db.snapshot_builds(), 0, "still no build");
    // The full checks, on handles only: nothing lands the seal under them.
    m.check(
        &r,
        "a handle during the seal, over the keys written after it",
    );
    m.check(&db, "the writer during the seal");
    assert_eq!(db.snapshot_builds(), 0, "the writer extended too");
    assert!(db.in_flight().0, "the seal is still in flight");
    db.hold_seal_landing(false);
    db.settle().unwrap();
    assert_eq!(db.levels(), (0, 1), "the piece landed");
    m.check(&r, "a handle after the landing");
    m.check(&db, "the writer after the landing");
    drop(r);
    db.close().unwrap();
}

/// The crash windows of a handed table, emulated on the files: the WAL
/// the hand-off rotated out is retired only at the landing, so a crash
/// after the manifest and before the retirement replays nothing twice, and
/// a crash before the manifest sweeps the piece and replays the WAL. The
/// ordered tail's log is its direct segment's temp file, with the same
/// two windows.
#[test]
fn a_handed_tables_log_is_retired_at_its_landing_and_replays_before_it() {
    // The windows of a hand-off that rotates the WAL; a seal that keeps
    // it has its own, below.
    let opts = || Options {
        adaptive_shape: true,
        seal_rotates_wal: true,
        ..common::options()
    };
    // The hashed tail: updates over a partition, through the WAL.
    {
        let d = dir("handed-tail-wal");
        let n = 3000u32;
        let mut db = Db::create(&d, opts()).unwrap();
        for i in 0..n {
            db.append(&tail_key(i), &tail_val(1));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        // The slot that names the partition written: a durable flush is
        // answered at its seal's readable landing, before that slot, and
        // the manifest saved below as the state after the flush was the
        // empty store's once, beside the whole binary, which no log
        // replays onto.
        db.settle().unwrap();
        assert_eq!(db.levels(), (1, 0));
        for i in 0..2000u32 {
            let k = (i as u64 * 7919 % 2000) as u32;
            db.put(&tail_key(k), &tail_val(2));
            if i % 500 == 499 {
                db.commit().unwrap();
            }
        }
        // The live WAL, the one the tail's frames are in: the flush of an
        // ordered run rotates nothing, so its id is not fixed here.
        let wal1 = db.wal_durable().0;
        let saved_wal = std::fs::read(&wal1).unwrap();
        let saved_manifest = manifest_bytes(&d);
        db.sync().unwrap();
        let wal2 = db.wal_durable().0;
        assert_ne!(wal1, wal2, "the hand-off rotated the WAL");
        db.settle().unwrap();
        assert_eq!(db.levels(), (1, 1), "the tail landed as a piece");
        assert_eq!(db.unsealed_keys(), 0);
        assert!(
            !wal1.exists(),
            "the handed table's WAL retired at its landing"
        );
        assert!(wal2.exists());
        drop(db);
        let check = |db: &Db, what: &str| {
            for k in 0..n {
                let want = if k < 2000 { 2 } else { 1 };
                assert_eq!(
                    read_vec(db, &tail_key(k)),
                    vec![tail_val(want)],
                    "{what}: key {k}"
                );
            }
        };
        // The manifest names the piece, the WAL was not yet retired: its
        // records are covered by sequence and replay nothing.
        std::fs::write(&wal1, &saved_wal).unwrap();
        let db = Db::open(&d, opts()).unwrap();
        assert_eq!(db.levels(), (1, 1));
        assert_eq!(db.unsealed_keys(), 0, "the covered WAL replayed nothing");
        check(&db, "after the manifest, before the retirement");
        drop(db);
        // Before the manifest: the piece is an orphan and the WAL replays.
        std::fs::write(&wal1, &saved_wal).unwrap();
        restore_manifest(&d, &saved_manifest);
        let db = Db::open(&d, opts()).unwrap();
        assert_eq!(db.levels(), (1, 0), "the piece swept");
        assert_eq!(db.unsealed_keys(), 2000, "the WAL replayed the tail");
        check(&db, "before the manifest");
    }
    // The ordered tail: its direct segment's temp file.
    {
        let d = dir("handed-tail-tmp");
        let n = 14_000u32;
        let mut db = load_ordered_with_tail(&d, n);
        db.settle().unwrap();
        assert_eq!(db.levels(), (1, 0));
        let tmp: Vec<PathBuf> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| common::is_run_file(&d, s))
            })
            .collect();
        assert_eq!(tmp.len(), 1, "the tail's open run: {tmp:?}");
        let saved_tmp = std::fs::read(&tmp[0]).unwrap();
        let saved_manifest = manifest_bytes(&d);
        // The partition as the old manifest names it: a promotion links it
        // under a name with its fence closed and unlinks this one after
        // the manifest, so the window before the manifest still has it.
        let parts = sup_files(&d);
        assert_eq!(
            parts.len(),
            1,
            "one partition before the hand-off: {parts:?}"
        );
        let old_part = d.join(&parts[0]);
        let saved_part = std::fs::read(&old_part).unwrap();
        db.sync().unwrap();
        db.settle().unwrap();
        assert_eq!(db.levels(), (2, 0), "landed and promoted");
        // The promotion's publish names the tail's segment durable, and
        // what waited for that retires with it.
        assert!(
            !tmp[0].exists(),
            "the temp name retired by the promotion's publish"
        );
        assert!(!old_part.exists(), "the partition's old name unlinked");
        drop(db);
        let check = |db: &Db, what: &str| {
            for k in (0..n).step_by(3) {
                assert_eq!(
                    read_vec(db, &tail_key(k)),
                    vec![tail_val(1)],
                    "{what}: key {k}"
                );
            }
        };
        // After the manifest: a temp name whose id the manifest already
        // names is the window's leftover, removed rather than recovered.
        std::fs::write(&tmp[0], &saved_tmp).unwrap();
        let db = Db::open(&d, opts()).unwrap();
        assert_eq!(db.levels(), (2, 0));
        assert_eq!(db.unsealed_keys(), 0);
        assert!(!tmp[0].exists());
        check(&db, "after the manifest");
        drop(db);
        // Before the manifest: the promoted names are orphans, swept, the
        // partition stands under its old name, and the temp file recovers
        // as a piece over the last range -- which the segment work's
        // thread may already have promoted again.
        std::fs::write(&tmp[0], &saved_tmp).unwrap();
        std::fs::write(&old_part, &saved_part).unwrap();
        restore_manifest(&d, &saved_manifest);
        let db = Db::open(&d, opts()).unwrap();
        let lv = db.levels();
        assert!(
            lv == (1, 1) || lv == (2, 0),
            "the orphan swept and the temp file recovered: {lv:?}"
        );
        assert_eq!(db.unsealed_keys(), 0, "nothing replayed into memory");
        check(&db, "before the manifest");
    }
}

/// A landing that installs an empty live table for a handed one carries no
/// form into the new state. A freeze files the writer's backlog first, so
/// the forms of the state it replaces are current to the frozen table's
/// whole log and a copy of one is the block; a hand-off files nothing, so
/// a form copied out of that state is current to a position short of the
/// table's end while the piece the landing publishes holds the rest.
/// Carried, such a form stood as the block once the writer's next
/// maintained commit stamped the new state's position over it, and a
/// handle's scan at that commit read a key short of the handed table's
/// last batch while the point read beside it answered right.
///
/// The shape: the writer scans, which builds the forms its next commit
/// publishes; a handle scans, so that commit maintains; a batch is then
/// committed with no scan since the last maintained commit, so the
/// published forms are behind the log by that batch; the sync hands the
/// table and the landing wins the swap, the writer writing nothing until
/// it has; the handle scans once more, so the writer's next commit
/// maintains; one write and its commit; then the handle's scans against
/// the model. Under a cache budget (`scan_cache_bytes`), the arm where the
/// commit's maintenance stamps the position and publishes only what the
/// writer settled: the arm that builds a form for every overlaid block at
/// the commit rebuilt every carried one first and hid the stale copies,
/// and the settle-only arm publishes none at all.
#[test]
fn a_landing_that_replaces_the_live_table_carries_no_form() {
    let d = dir("handed-tail-forms");
    let opts = Options {
        adaptive_shape: true,
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_bytes: 64 << 20,
        scan_cache_ahead: false,
        commit_forms: true,
        // Filed only where a scan preceded the commit, so a batch committed
        // with none since is left to the next scan, as the shape needs.
        forms_settle_backlog_pct: 0,
        // The writer files at its own commit: the position the forms are
        // current to is the writer's, not a thread's.
        upkeep: supdb::Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let mut sink = 0usize;
    // Overlay keys in most blocks; the writer's scan builds their forms,
    // and a handle's scan makes the next commit publish them.
    for k in (0..1500u32).step_by(5) {
        m.append(&mut db, &key(k), "v1");
    }
    db.commit().unwrap();
    db.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    for k in (1..1500u32).step_by(13) {
        m.append(&mut db, &key(k), "v1b");
    }
    db.commit().unwrap();
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let (forms, _, takes, _) = db.canonical_forms();
    assert!(forms > 0, "forms published before the hand-off: {forms}");
    assert!(takes > 0, "the handle walked them: {takes}");
    m.check(&r, "a handle over the maintained forms");
    // A commit after the handle's scans, maintained, so the one after it
    // has no scan since; then the last batch, left to the next scan, so
    // every published form is behind the log by it.
    m.append(&mut db, &key(1499), "v1x");
    db.commit().unwrap();
    for k in (2..1500u32).step_by(17) {
        m.append(&mut db, &key(k), "v1c");
    }
    db.commit().unwrap();
    assert_eq!(db.tail_swaps(), (0, 0));
    db.sync().unwrap();
    // The landing wins the swap: the writer writes nothing until it has.
    wait_for("the landing", || db.tail_swaps() == (0, 1));
    assert_eq!(db.unsealed_keys(), 0, "the table went with its landing");
    assert_eq!(
        db.canonical_forms().0,
        0,
        "the state the landing published starts with no form"
    );
    // The handle's scans make the writer's next commit maintain; through
    // them the handle reads the piece, since the state has no form yet.
    m.check(&r, "a handle after the landing");
    m.append(&mut db, &key(0), "after");
    db.commit().unwrap();
    // At the new commit's position: whatever form the state holds now is
    // the block to this handle.
    m.check(&r, "a handle at the commit after the landing");
    m.check(&db, "the writer at it");
    db.settle().unwrap();
    m.check(&r, "a handle after the settle");
    std::hint::black_box(sink);
}

/// A form the writer drops after a publish from the segment work copied it
/// stands in the copy's state as the block: the drop's marker goes to the
/// state the writer's operation holds, and the landing, swapping in the
/// state it carried the forms into meanwhile, carries the form. The
/// writer's next look finds a form published where its table holds none;
/// it marked the block dirty for the next publish, and the settle in the
/// same look, writing into the block, tripped the check that a block the
/// writer holds no form for has none published -- the differential fuzz
/// under the promotion arm, a few runs in a hundred under load -- and a
/// publish that builds nothing (`commit_forms_build` off) moved the forms'
/// position past the dirty block without publishing it. The race is
/// microseconds wide; the test leaves the state it leaves
/// (`forget_form_unretracted`: the table's form dropped, nothing
/// published), lands a seal over it, and holds the look to retracting
/// the form at once, then a handle's scans to the model.
#[test]
fn a_form_dropped_under_a_landings_carry_is_retracted_at_the_writers_look() {
    let d = dir("dropped-under-carry");
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_bytes: 64 << 20,
        scan_cache_ahead: false,
        commit_forms: true,
        upkeep: supdb::Upkeep::Inline,
        // The commit leaves its batch to the look, the shape this state is made in
        // (`Options::forms_settle_every` and `forms_settle_builds` off).
        forms_settle_every: false,
        forms_settle_builds: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    assert_eq!(db.levels().1, 0, "no piece yet");
    let mut sink = 0usize;
    for k in (0..1500u32).step_by(5) {
        m.append(&mut db, &key(k), "v1");
    }
    db.commit().unwrap();
    db.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    m.append(&mut db, &key(1), "v1b");
    db.commit().unwrap();
    let hot = key(700);
    let kind = db.published_kind(hot.as_bytes());
    assert!(
        kind.is_some_and(|k| k != "wide"),
        "a form published for the block: {kind:?}"
    );
    // A seal frozen and held before its landing, of a batch away from the
    // block.
    db.hold_seal_landing(true);
    for k in (2..400u32).step_by(7) {
        m.append(&mut db, &key(k), "v2");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    assert!(db.in_flight().0, "a seal in flight, held");
    // The freeze carries no form; a maintained commit publishes them again
    // into the state the landing will carry from.
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    m.append(&mut db, &key(3), "v3");
    db.commit().unwrap();
    assert_eq!(
        db.published_kind(hot.as_bytes()),
        kind,
        "the block's form still published"
    );
    assert!(
        db.block_state(hot.as_bytes())
            .is_some_and(|s| s.4 != "unbuilt"),
        "the writer holds the block's form"
    );
    // A publish from the segment work over the state that still holds the
    // form: a threshold seal, frozen before the form was dropped and
    // landed after, as the race orders them. Nothing writes into the block
    // until the landing: in the state the test leaves, such a write would
    // settle against the very state the form was left standing in.
    db.forget_form_unretracted(hot.as_bytes());
    db.hold_seal_landing(false);
    wait_for("the seal's landing", || db.levels().1 > 0);
    assert_eq!(
        db.published_kind(hot.as_bytes()),
        kind,
        "the landing carried the form the writer's table dropped"
    );
    // The writer's look and, in the same commit, a write into the block
    // settled: the check that a block with no form has none published.
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    m.append(&mut db, &key(700), "into");
    db.commit().unwrap();
    assert_eq!(
        db.published_kind(hot.as_bytes()),
        Some("wide"),
        "the look retracted a form its table holds none for"
    );
    // A write into the block, settled with nothing published for it, and
    // a handle's scans after the commit that publishes.
    m.append(&mut db, &key(701), "after");
    db.commit().unwrap();
    db.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    m.append(&mut db, &key(702), "after2");
    db.commit().unwrap();
    m.check(&r, "a handle after the retraction");
    m.check(&db, "the writer after it");
    db.settle().unwrap();
    m.check(&r, "a handle after the settle");
    std::hint::black_box(sink);
}

/// A handle's scan takes the published forms when they are current to the
/// commit it reads at, and it asked once, at the scan's start, by the
/// forms' position (`forms_at`), while the forms stand in slots whoever
/// publishes swaps in place, the slots first and the position after. A
/// publish of the next commit's forms landing inside a scan -- the upkeep
/// thread's, beside a handle's read -- handed the scan forms of a commit
/// after its own: a handle holding a snapshot read a write made after it,
/// in about one run in five hundred of the windows test with the block
/// cache on (`tests/zpages.rs`), and a handle under `Latest` read one
/// commit's forms beside another's memtable. The race is the publish's two
/// stores apart; the test leaves the state it leaves
/// (`hold_forms_position`: the next commit's forms in their slots, the
/// position not moved) and holds a snapshot's scans and point reads to
/// the commit it names.
#[test]
fn a_scan_takes_no_form_published_after_the_commit_it_reads_at() {
    let d = dir("form-after-snapshot");
    let opts = Options {
        partition_bytes: Some(2 << 10),
        scan_block_cache: true,
        scan_cache_bytes: 64 << 20,
        commit_forms: true,
        upkeep: supdb::Upkeep::Inline,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        db.append(key(k).as_bytes(), b"v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let r = db.reader().unwrap();
    let collect = |rd: &supdb::Reader, from: u32, n: usize| {
        let mut out: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        rd.scan(
            key(from).as_bytes(),
            n,
            kv(&mut |k, v| out.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
        out
    };
    // Writes over every fifth key, scans by both sides, and a commit the
    // writer maintains the forms at and publishes them for the handle.
    for k in (0..1500u32).step_by(5) {
        db.put(key(k).as_bytes(), b"v1");
    }
    db.commit().unwrap();
    let _ = collect(&db, 0, 1500);
    let _ = collect(&r, 0, 1500);
    db.put(key(1).as_bytes(), b"v1b");
    db.commit().unwrap();
    let (_, hits) = db.canonical_tries();
    let before = collect(&r, 680, 40);
    assert!(
        db.canonical_tries().1 > hits,
        "the handle took the forms current to its commit"
    );
    // The snapshot, and the next commit's forms published into the slots
    // with their position held where the snapshot's commit put it.
    r.snapshot();
    assert_eq!(collect(&r, 680, 40), before, "the snapshot as taken");
    db.hold_forms_position(true);
    for k in 690..710u32 {
        db.put(key(k).as_bytes(), b"after the snapshot");
    }
    db.commit().unwrap();
    assert_eq!(
        collect(&r, 680, 40),
        before,
        "the snapshot's scan with the next commit's forms in the slots"
    );
    let mut v = Vec::new();
    r.read_all(key(700).as_bytes(), vf(&mut |x| v.push(x.to_vec())))
        .unwrap();
    assert_eq!(v, vec![b"v1".to_vec()], "the snapshot's point read");
    db.hold_forms_position(false);
    r.release();
    let latest = collect(&r, 690, 20);
    assert!(
        latest.iter().all(|(_, v)| v == b"after the snapshot"),
        "the handle released reads the commit after"
    );
}

/// An ordered load's tail handed while a threshold seal is still in
/// flight, the case a promotion at every landing makes common: the seal
/// in flight is a piece cut open above against the last partition, and
/// the tail is cut the same way; the piece's landing promotes it and
/// closes the partition the tail was cut against, so the tail lands as a
/// piece open above and cut lower than the last range's low fence -- an
/// unaligned piece, which used to go to a merge of every range it
/// overlapped. It is promoted on its keys now (`promote_ranges`), which
/// the counter says, and the store settles as partitions and no merge.
/// The seal in flight is held before it writes (`hold_seal_landing`), so
/// the case is reached on every run rather than when the machine's
/// timing puts a seal inside the sync.
#[test]
fn an_open_cut_tail_handed_beside_a_seal_in_flight_is_promoted_on_its_keys() {
    let d = dir("handed-tail-open-cut");
    let mut db = Db::create(
        &d,
        Options {
            adaptive_shape: true,
            seal_bytes: 512 << 10,
            partition_bytes: Some(8 << 20),
            ..common::options()
        },
    )
    .unwrap();
    // Load until two partitions stand and nothing is in flight, then hold
    // every seal before it writes and load on until the next threshold
    // seal starts, held.
    let mut i = 0u32;
    let mut parts = 0usize;
    let mut held = false;
    while !(held && db.in_flight().0) {
        assert!(i < 80_000, "the shape was not reached: {:?}", db.levels());
        for _ in 0..500 {
            db.append(&tail_key(i), &tail_val(1));
            i += 1;
        }
        db.commit().unwrap();
        // Counted out at its manifest, a seal is not in flight while its
        // landing's promotion still runs: the piece must be gone too.
        // Nothing in flight read first and the levels after it: once no
        // seal is in flight only this thread hands one, and a seal still
        // promoting reads as a piece. Read the other way round, a seal
        // that landed between the two readings left the levels one
        // partition short of the store the hold was set on.
        let quiet = !db.in_flight().0;
        let lv = db.levels();
        if !held && quiet && lv.0 >= 2 && lv.1 == 0 {
            parts = lv.0;
            db.hold_seal_landing(true);
            held = true;
        }
    }
    assert_eq!(
        db.levels(),
        (parts, 0),
        "the held seal's piece has not landed"
    );
    // The tail: a run above the held seal's keys, small enough that no
    // threshold seal waits on the held one.
    for _ in 0..1500 {
        db.append(&tail_key(i), &tail_val(1));
        i += 1;
    }
    db.commit().unwrap();
    let n = i;
    let merges_before = db.phase_ns().2;
    let promoted_before = db.promotions();
    db.sync().unwrap();
    assert!(db.in_flight().0, "the held seal and the handed tail");
    assert_eq!(db.tail_swaps(), (0, 0));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let readers = tail_readers(&db, n, &stop);
    db.hold_seal_landing(false);
    wait_for("the piece and the tail landed and promoted", || {
        db.levels() == (parts + 2, 0) && db.unsealed_keys() == 0 && !db.in_flight().0
    });
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let ops: usize = readers.into_iter().map(|h| h.join().unwrap()).sum();
    assert!(ops > 100, "the readers read: {ops}");
    assert_eq!(db.tail_swaps(), (0, 1), "the landing replaced the table");
    // The promotion unlinks the old names after its manifest, on the
    // segment work's thread: joined before the directory is read.
    db.settle().unwrap();
    assert_eq!(
        db.phase_ns().2,
        merges_before,
        "promoted by link, not merged"
    );
    let (promoted, open) = db.promotions();
    assert_eq!(
        promoted - promoted_before.0,
        2,
        "the held seal's piece and the tail, each promoted at its landing"
    );
    assert_eq!(
        open - promoted_before.1,
        1,
        "the tail promoted as a piece cut against fences a landing closed"
    );
    let names = sup_files(&d);
    assert!(
        names.len() == parts + 2 && names.iter().all(|nm| nm.starts_with("par-")),
        "partitions and nothing else: {names:?}"
    );
    let r = db.reader().unwrap();
    for k in 0..n {
        assert_eq!(read_vec(&r, &tail_key(k)), vec![tail_val(1)], "key {k}");
    }
    drop(r);
    db.close().unwrap();
    let db = Db::open(
        &d,
        Options {
            adaptive_shape: true,
            ..common::options()
        },
    )
    .unwrap();
    assert_eq!(db.levels(), (parts + 2, 0));
    for k in (0..n).step_by(41) {
        assert_eq!(
            read_vec(&db, &tail_key(k)),
            vec![tail_val(1)],
            "key {k} reopened"
        );
    }
}

/// The WAL files in a store's directory, sorted by id.
fn wal_files(d: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut wals: Vec<std::path::PathBuf> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("wal-"))
        .collect();
    wals.sort();
    wals
}

/// Every key the store holds, read back by point read and by one scan,
/// against the values it should hold.
fn holds_all(db: &Reader, want: &BTreeMap<Vec<u8>, Vec<Vec<u8>>>, state: &str) {
    for (k, v) in want {
        let mut got = Vec::new();
        db.read_all(k, vf(&mut |x| got.push(x.to_vec()))).unwrap();
        assert_eq!(&got, v, "{state}: key {:?}", String::from_utf8_lossy(k));
    }
    let mut scanned: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| scanned.entry(k.to_vec()).or_default().push(v.to_vec())),
    )
    .unwrap();
    assert_eq!(&scanned, want, "{state}: the scan");
}

/// A seal that keeps the WAL (`seal_rotates_wal` off) rotates nothing:
/// the seal ends at the live file's sequence, a reopen replays the file
/// from the manifest's covered sequence and finds nothing to replay, and
/// the file rotates only once it passes `seal_bytes`, its unsynced frames
/// left to the policy's next sync, retiring at the next seal's landing.
#[test]
fn a_seal_that_keeps_the_wal_retires_files_by_sequence() {
    let d = dir("walseq-retire");
    let opts = Options {
        seal_rotates_wal: false,
        seal_bytes: 1 << 20,
        seal_max_pct: 0,
        // Buffered, the shape whose commits never sync: a rotation leaves
        // the file's frames as the policy left them.
        sync: supdb::SyncPolicy::EveryN(u32::MAX),
        // Ascending keys would go to ordered ingest, which writes a
        // segment and not the log.
        direct_ingest: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut want: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    let put = |db: &mut Db, want: &mut BTreeMap<Vec<u8>, Vec<Vec<u8>>>, i: u32, ver: u32| {
        db.append(&tail_key(i), &tail_val(ver));
        want.entry(tail_key(i)).or_default().push(tail_val(ver));
    };
    for i in 0..3_000u32 {
        put(&mut db, &mut want, i, 1);
        if i % 100 == 99 {
            db.commit().unwrap();
        }
    }
    db.seal().unwrap();
    db.settle().unwrap();
    let w = db.seal_waits();
    assert_eq!(w.wal_rotations, 0, "the seal rotated nothing");
    assert_eq!(wal_files(&d).len(), 1, "one WAL, spanning the landed seal");
    assert!(db.levels().1 > 0 || db.levels().0 > 0, "the seal landed");
    holds_all(&db, &want, "after the seal");
    drop(db);
    let mut db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(
        db.unsealed_keys(),
        0,
        "the covered records are not replayed"
    );
    holds_all(&db, &want, "reopened over a WAL that spans the seal");

    // Past `seal_bytes` of log -- the first phase's bytes are in the file
    // still -- the commit rotates, leaving the file loose, while the
    // memtable is well under the seal.
    let levels = db.levels();
    let mut i = 3_000u32;
    while db.seal_waits().wal_rotations == 0 {
        put(&mut db, &mut want, i, 1);
        i += 1;
        if i.is_multiple_of(100) {
            db.commit().unwrap();
        }
        assert!(i < 20_000, "the log never rotated");
    }
    db.commit().unwrap();
    let w = db.seal_waits();
    assert!(
        w.rotated_unsynced > 0,
        "the rotation left the closed file's frames to the policy: {w:?}"
    );
    assert_eq!(db.levels(), levels, "nothing sealed since the reopen");
    assert_eq!(db.unsealed_keys(), (i - 3_000) as usize);
    assert_eq!(wal_files(&d).len(), 2, "the closed file and the live one");
    // The next seal covers every record in the closed file, and its
    // landing retires it.
    db.seal().unwrap();
    db.settle().unwrap();
    let wals = wal_files(&d);
    assert_eq!(wals.len(), 1, "the closed files retired: {wals:?}");
    holds_all(&db, &want, "after the rotation's seal");

    // A crash with committed writes past the last seal: the reopen
    // replays them from the live file behind the covered sequence.
    for i in 0..500u32 {
        put(&mut db, &mut want, i, 2);
        if i % 100 == 99 {
            db.commit().unwrap();
        }
    }
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    holds_all(&db, &want, "reopened after a crash past the seal");
}

/// The closed file whole and the new file torn anywhere, including before
/// its header. Every record of the closed file comes back, and of the new
/// file the batches before the tear, each whole -- and the store opens.
/// The closed file's own tail torn, the boundary's other crash, is
/// `a_loose_rotation_syncs_nothing_and_a_gap_at_its_boundary_ends_the_log`.
#[test]
fn a_rotated_wal_torn_in_its_new_file_reopens_to_a_prefix() {
    let d = dir("walseq-torn");
    let opts = Options {
        seal_rotates_wal: false,
        seal_bytes: 1 << 20,
        seal_max_pct: 0,
        sync: supdb::SyncPolicy::EveryN(u32::MAX),
        // Ascending keys would go to ordered ingest, which writes a
        // segment and not the log.
        direct_ingest: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Records until the log has rotated once and before the memtable
    // reaches the seal: a log frame carries its header beside the key and
    // value, so the log passes `seal_bytes` first.
    let mut i = 0u32;
    while db.seal_waits().wal_rotations == 0 {
        db.append(&tail_key(i), &tail_val(1));
        i += 1;
        if i.is_multiple_of(100) {
            db.commit().unwrap();
        }
        assert!(i < 20_000, "the log never rotated");
    }
    let closed = i;
    assert_eq!(
        db.levels(),
        (0, 0),
        "nothing sealed: the closed file is not covered"
    );
    assert!(db.seal_waits().rotated_unsynced > 0, "left loose");
    // Five batches of a hundred into the new file.
    for b in 0..5u32 {
        for j in 0..100u32 {
            db.append(&tail_key(closed + b * 100 + j), &tail_val(1));
        }
        db.commit().unwrap();
    }
    assert_eq!(db.levels(), (0, 0), "still nothing sealed");
    drop(db);
    let wals = wal_files(&d);
    assert_eq!(wals.len(), 2, "the closed file and the new one: {wals:?}");
    let full = std::fs::read(&wals[1]).unwrap();
    for cut in [
        0usize,
        3,
        full.len() / 3,
        full.len() / 2,
        full.len() - 1,
        full.len(),
    ] {
        std::fs::write(&wals[1], &full[..cut]).unwrap();
        let db = Db::open(&d, opts.clone())
            .unwrap_or_else(|e| panic!("the store must open with the new file cut at {cut}: {e}"));
        let mut got = 0u32;
        db.scan(b"", usize::MAX, kv(&mut |_, _| got += 1)).unwrap();
        assert!(
            got >= closed,
            "cut {cut}: every record of the closed file ({closed}), got {got}"
        );
        assert_eq!(
            (got - closed) % 100,
            0,
            "cut {cut}: the new file's batches whole, got {got}"
        );
        if cut == full.len() {
            assert_eq!(got, closed + 500, "uncut, every batch");
        }
        drop(db);
        // The open truncated the file to its last commit; put it back.
        std::fs::write(&wals[1], &full).unwrap();
    }
}

/// A commit under the seal threshold seals whenever the sealer is idle
/// (`seal_idle`) in a stretch of writes nobody reads: no table frozen or
/// handed, the live table past the floor, and no read since the commit
/// before. The seal it starts is held before it writes, so the sealer is
/// busy for as long as the test says: commits past the floor meanwhile
/// seal nothing more, and the first quiet commit after the landing seals
/// what grew. Writes with a read before every commit, as a mix makes
/// them, keep their writes in the table and seal nothing. Off, nothing
/// seals below the threshold at all. Every key reads right throughout.
#[test]
fn a_commit_seals_whenever_the_sealer_is_idle() {
    for idle in [false, true] {
        let d = dir(&format!("seal-idle-{idle}"));
        let opts = Options {
            seal_idle: idle,
            // Never by the threshold: every seal here is the idle rule's.
            seal_bytes: 1 << 30,
            seal_max_pct: 0,
            sync: supdb::SyncPolicy::EveryN(u32::MAX),
            direct_ingest: false,
            ..common::options()
        };
        let mut db = Db::create(&d, opts).unwrap();
        let mut want: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
        let per = tail_key(0).len() + tail_val(1).len();
        // A little past the floor's worth of keys, shuffled so the table
        // is hashed.
        let batch = (1u32 << 20) / per as u32 + 200;
        let mut next = 0u32;
        let mut write = |db: &mut Db, want: &mut BTreeMap<Vec<u8>, Vec<Vec<u8>>>, n: u32| {
            for i in 0..n {
                let k = tail_key((next + i).wrapping_mul(7919) % 1_000_003);
                db.append(&k, &tail_val(1));
                want.entry(k).or_default().push(tail_val(1));
                if i % 100 == 99 {
                    db.commit().unwrap();
                }
            }
            db.commit().unwrap();
            next += n;
        };
        let scan_once = |db: &Db| {
            db.scan(b"", 1, kv(&mut |_, _| {})).unwrap();
        };
        db.hold_seal_landing(true);
        let watch = Watchdog::arm("a commit waited for a held seal");
        write(&mut db, &mut want, batch);
        let first = db.seal_waits().idle_seals;
        assert_eq!(
            (first, db.frozen_tables()),
            if idle { (1, 1) } else { (0, 0) },
            "idle {idle}: one seal past the floor"
        );
        // Busy: past the floor again, and nothing more seals.
        write(&mut db, &mut want, batch);
        assert_eq!(db.seal_waits().idle_seals, first, "idle {idle}: busy");
        drop(watch);
        holds_all(&db, &want, &format!("idle {idle}: beside the held seal"));
        db.hold_seal_landing(false);
        db.settle().unwrap();
        // Idle again: the check's reads are one commit's window, and the
        // next quiet commit seals what grew.
        db.commit().unwrap();
        write(&mut db, &mut want, 100);
        db.settle().unwrap();
        assert_eq!(
            db.seal_waits().idle_seals,
            if idle { 2 } else { 0 },
            "idle {idle}: the next commit after the landing"
        );
        if idle {
            assert!(
                db.unsealed_keys() < 200,
                "idle {idle}: what grew went to the seal: {} unsealed",
                db.unsealed_keys()
            );
        } else {
            assert_eq!(db.segments(), 0, "off, nothing sealed under the threshold");
        }
        // A read before every commit, by key and by range in turn: past
        // the floor, and nothing seals.
        let probe: Vec<Vec<u8>> = want.keys().take(64).cloned().collect();
        for i in 0..batch {
            let k = tail_key((next + i).wrapping_mul(7919) % 1_000_003);
            db.append(&k, &tail_val(2));
            want.entry(k).or_default().push(tail_val(2));
            if i % 100 == 99 {
                if (i / 100) % 2 == 0 {
                    read_vec(&db, &probe[(i as usize / 100) % probe.len()]);
                } else {
                    scan_once(&db);
                }
                db.commit().unwrap();
            }
        }
        read_vec(&db, &probe[0]);
        db.commit().unwrap();
        db.settle().unwrap();
        assert_eq!(
            db.seal_waits().idle_seals,
            if idle { 2 } else { 0 },
            "idle {idle}: reads around keep the writes in the table"
        );
        assert!(
            db.unsealed_keys() >= batch as usize,
            "idle {idle}: unsealed"
        );
        holds_all(&db, &want, &format!("idle {idle}: after the landings"));
    }
}

/// The window a closed file spends between a seal's phases: the seal that
/// takes it published and not durable, held there. The closed file is
/// kept and the manifest untouched for as long as the seal is between its
/// phases, and a crash there -- the drop joins the held seal and lands
/// nothing durable -- reopens on the manifest before it, replaying both
/// files: every committed record comes back.
#[test]
fn a_closed_wal_outlives_a_seal_between_its_phases_and_a_crash_there() {
    let d = dir("walseq-between");
    let opts = Options {
        seal_rotates_wal: false,
        seal_bytes: 1 << 20,
        seal_max_pct: 0,
        sync: supdb::SyncPolicy::EveryN(u32::MAX),
        direct_ingest: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut want: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    let mut i = 0u32;
    while db.seal_waits().wal_rotations == 0 {
        db.append(&tail_key(i), &tail_val(1));
        want.entry(tail_key(i)).or_default().push(tail_val(1));
        i += 1;
        if i.is_multiple_of(100) {
            db.commit().unwrap();
        }
        assert!(i < 20_000, "the log never rotated");
    }
    for _ in 0..3 {
        for _ in 0..100 {
            db.append(&tail_key(i), &tail_val(1));
            want.entry(tail_key(i)).or_default().push(tail_val(1));
            i += 1;
        }
        db.commit().unwrap();
    }
    assert_eq!(db.levels(), (0, 0), "nothing sealed yet");
    let wals = wal_files(&d);
    assert_eq!(wals.len(), 2, "the closed file and the live one: {wals:?}");
    let closed = wals[0].clone();
    let manifest = manifest_bytes(&d);
    db.hold_seal_durable(true);
    db.seal().unwrap();
    wait_for("the seal's publish", || db.levels() != (0, 0));
    assert!(db.in_flight().0, "the seal is between its phases");
    assert!(
        closed.exists(),
        "the closed file outlives the undurable seal"
    );
    assert_eq!(
        manifest_bytes(&d),
        manifest,
        "no manifest while the seal is between its phases"
    );
    holds_all(&db, &want, "between the seal's phases");
    drop(db);
    let db = Db::open(&d, opts.clone()).unwrap();
    holds_all(&db, &want, "reopened after a crash between the phases");
    drop(db);
    // And once a seal lands after the reopen, the open's older file is
    // retired by it, as the closed one was to be.
    let mut db = Db::open(&d, opts).unwrap();
    db.append(&tail_key(i), &tail_val(1));
    want.entry(tail_key(i)).or_default().push(tail_val(1));
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    assert_eq!(
        wal_files(&d).len(),
        1,
        "the open's older files retired: {:?}",
        wal_files(&d)
    );
    holds_all(&db, &want, "after the reopen's seal");
}

/// A flush lands its seal readable before the seal's fsyncs, as the
/// poll does, rather than joining the seal's thread first: held between
/// its phases, the seal's table is already retired and its segment
/// published to a handle while the flush still waits for the fsyncs.
/// Joined whole, the flush published nothing until the hold lifted. On
/// both arms of the segment work, and with every key read back after.
/// A strict flush waits out the hold (`Options::drain_answers_readable`
/// off); one whose writes were durable before it returns without, where
/// the segment work has a thread of its own to land the rest.
#[test]
fn a_flush_publishes_its_seal_before_the_seal_is_durable() {
    for (background, early) in [(true, false), (true, true), (false, true)] {
        let d = dir(&format!("flush-readable-{background}-{early}"));
        let mut db = Db::create(
            &d,
            Options {
                publish_in_background: background,
                direct_ingest: false,
                drain_answers_readable: early,
                ..common::options()
            },
        )
        .unwrap();
        let mut want: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
        for i in 0..2_000u32 {
            let k = tail_key(i.wrapping_mul(7919) % 100_003);
            db.append(&k, &tail_val(1));
            want.entry(k).or_default().push(tail_val(1));
        }
        db.commit().unwrap();
        let handle = db.reader().unwrap();
        db.hold_seal_durable(true);
        // The seal's fsyncs held until a handle has seen the segment
        // published, and let go then from the handle's thread: published
        // under the hold, or never, which ends the wait at its own bound.
        let lifted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watcher = {
            let lifted = lifted.clone();
            std::thread::spawn(move || {
                let t0 = std::time::Instant::now();
                let seen = loop {
                    if handle.unsealed_keys() == 0 {
                        break true;
                    }
                    if t0.elapsed() > std::time::Duration::from_secs(60) {
                        break false;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                };
                lifted.store(true, std::sync::atomic::Ordering::Release);
                handle.hold_seal_durable_from_handle(false);
                seen
            })
        };
        db.flush().unwrap();
        let answered_after_lift = lifted.load(std::sync::atomic::Ordering::Acquire);
        let seen = watcher.join().unwrap();
        assert!(
            seen,
            "background {background}, early {early}: the segment was not published while its \
             seal was held"
        );
        if background && early {
            // Answered at the seal's readable landing with its fsyncs held,
            // which a handle's thread lets go once it has seen the segment:
            // before the answer or after it.
            assert_eq!(db.seal_waits().drains_early, 1);
        } else {
            assert!(
                answered_after_lift,
                "background {background}, early {early}: the flush answered before the held \
                 fsyncs were let go"
            );
            assert_eq!(db.seal_waits().drains_early, 0);
        }
        holds_all(
            &db,
            &want,
            &format!("background {background}: after the flush"),
        );
    }
}

/// The freeze swaps the tables and nothing else (`Options::freeze_settles`
/// off): the writer's tables, the writes it read and had not settled, and
/// the rest of the frozen table's log are carried by the next look at the
/// log, whoever's it is, and a seal whose landing comes before that look
/// carries the same way, from the table the look held. Carried, not
/// rebuilt: nothing is built across the seal. Every answer is held to the
/// model through a handle and the writer, after writes into the carried
/// forms, and across two freezes before one look.
#[test]
fn the_next_look_carries_the_forms_across_a_freeze() {
    for (snapshot_carry, upkeep) in [
        (true, supdb::Upkeep::Inline),
        (false, supdb::Upkeep::Inline),
        (true, supdb::Upkeep::Background(1)),
    ] {
        the_next_look_carries_the_forms_across_a_freeze_with(snapshot_carry, upkeep);
    }
}

fn the_next_look_carries_the_forms_across_a_freeze_with(
    snapshot_carry: bool,
    upkeep: supdb::Upkeep,
) {
    let d = dir(&format!("forms-look-{snapshot_carry}-{upkeep:?}"));
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        forms_settle_backlog_pct: 0,
        commit_forms: true,
        freeze_settles: false,
        snapshot_carry,
        upkeep,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "several partitions");
    let mut sink = 0usize;
    // Overlay in most blocks and keys past the end enough to make the
    // last block wide, and a handle's scan so the forms are kept.
    for k in (0..1500u32).step_by(5) {
        m.append(&mut db, &key(k), "v1");
    }
    for k in 0..300u32 {
        m.append(&mut db, &key(2000 + k), "past");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 2000, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.commit().unwrap();
    // A burst nobody settles -- no scan between these commits and the
    // bound off -- then the seal, which files nothing, and its landing,
    // both before anyone looks at the log.
    for k in (2..1500u32).step_by(7) {
        m.append(&mut db, &key(k), "burst");
    }
    db.commit().unwrap();
    m.delete(&mut db, &key(10));
    db.commit().unwrap();
    db.settle().unwrap();
    let built = db.blocks_built();
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(db.levels().1 > 0, "the seal left a piece");
    // The look: a handle's claim reads the log, carries the tables across
    // the freeze and the landing, settles the frozen table's writes
    // through it, and publishes.
    let r = db.reader().unwrap();
    let (forms, _, _, _) = db.canonical_forms();
    assert!(forms > 0, "the look carried the forms: {forms}");
    assert_ne!(db.forms_position(), usize::MAX, "and published them");
    assert_eq!(db.blocks_built(), built, "carried, not rebuilt");
    m.check(&r, "a handle over the forms the look carried");
    m.check(&db, "the writer over its carried tables");
    // Writes into the carried forms.
    for k in (3..1500u32).step_by(11) {
        m.append(&mut db, &key(k), "after");
    }
    m.delete(&mut db, &key(2005));
    for k in 300..320u32 {
        m.append(&mut db, &key(2000 + k), "past");
    }
    db.commit().unwrap();
    let r = db.reader().unwrap();
    r.scan(key(0).as_bytes(), 10, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.commit().unwrap();
    let r = db.reader().unwrap();
    m.check(&r, "a handle after writes into the carried forms");
    m.check(&db, "the writer after them");
    // Two freezes before one look, the landings held: the look reads the
    // first frozen table from where it stopped and the second whole.
    db.hold_seal_landing(true);
    for k in (4..1500u32).step_by(13) {
        m.append(&mut db, &key(k), "first");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    for k in (5..1500u32).step_by(17) {
        m.append(&mut db, &key(k), "second");
    }
    for k in 320..340u32 {
        m.append(&mut db, &key(2000 + k), "past");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    assert_eq!(db.frozen_tables(), 2, "both frozen, neither landed");
    let r = db.reader().unwrap();
    m.check(&r, "a handle across two freezes");
    m.check(&db, "the writer across two freezes");
    db.hold_seal_landing(false);
    db.settle().unwrap();
    let r = db.reader().unwrap();
    m.check(&r, "a handle after both landed");
    m.check(&db, "the writer after both landed");
    std::hint::black_box(sink);
}

/// A commit that crosses the seal bound freezes without the upkeep and
/// names the new state's commit to the thread, whose pass carries the
/// writer's tables across the freeze and publishes them for the handle
/// that holds them: nothing on the writer's side looks at the log, and the
/// forms are there at the new state for the handle to take.
#[test]
fn a_commit_that_freezes_leaves_the_carry_to_the_upkeep_thread() {
    let d = dir("freeze-carry-thread");
    let opts = Options {
        seal_bytes: 64 << 10,
        partition_bytes: Some(2 << 10),
        l0_trigger: 64,
        scan_block_cache: true,
        scan_cache_ahead: false,
        forms_settle_backlog_pct: 0,
        freeze_settles: false,
        upkeep: supdb::Upkeep::Background(1),
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut m = ScanModel::default();
    let key = |k: u32| format!("key-{k:05}");
    for k in 0..1500u32 {
        m.append(&mut db, &key(k), "v0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    m.flushed();
    db.settle().unwrap();
    let r = db.reader().unwrap();
    let mut sink = 0usize;
    for k in (0..1500u32).step_by(5) {
        m.append(&mut db, &key(k), "v1");
    }
    db.commit().unwrap();
    r.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.scan(key(0).as_bytes(), 1500, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    db.commit().unwrap();
    db.settle().unwrap();
    // Commits until one freezes, the landing held so the table stays
    // frozen and the look is the thread's to make.
    db.hold_seal_landing(true);
    let value = "x".repeat(200);
    let mut round = 0u32;
    // The thread's passes before the commit that froze, which wakes it.
    let mut passes = db.upkeep_counts()[0];
    while db.frozen_tables() == 0 {
        for k in (round % 7..1500u32).step_by(7) {
            m.append(&mut db, &key(k), &value);
        }
        passes = db.upkeep_counts()[0];
        db.commit().unwrap();
        round += 1;
        assert!(round < 200, "a commit froze");
    }
    // The thread counts a pass once the pass has returned, which is after
    // its publish: a wait for the position alone read the count in
    // between, once on a hosted x86 runner under the stride switch. So
    // the two are waited for together, and a publish that no pass of the
    // thread made still fails.
    let t = std::time::Instant::now();
    while db.forms_position() == usize::MAX || db.upkeep_counts()[0] <= passes {
        assert!(
            t.elapsed() < std::time::Duration::from_secs(20),
            "the thread made the pass and published the carried forms: position {}, \
             passes {} against {passes}",
            db.forms_position(),
            db.upkeep_counts()[0]
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    m.check(&r, "a handle over the forms the thread carried");
    m.check(&db, "the writer");
    db.hold_seal_landing(false);
    db.settle().unwrap();
    m.check(&r, "a handle after the landing");
    std::hint::black_box(sink);
}

/// Under the arm whose manifest rides the seal's fsync
/// (`Options::manifest_pending`), the slot naming the seal's segment as
/// pending is written at the readable landing, while the seal thread's
/// fsync is still to come. A crash there leaves a segment that may not be
/// whole, and the open takes the pending name only once the segment reads
/// back whole -- never without block checksums -- else the slot before it
/// is the store and the WAL, which retires only behind a slot naming the
/// segment durable, replays the writes. The windows, emulated on the files
/// a seal held before its fsync leaves.
/// A pending segment the open reads back whole (`Options::manifest_pending`)
/// has had its key section verified by that read, and the open carries the
/// verdict under every check (`Options::key_check`): it opens the segment
/// as one it has read and checks nothing of it again -- not at the open,
/// not at the reads, not at a settle's verify -- and every key reads.
#[test]
fn a_pending_segment_read_back_whole_is_not_checked_again() {
    for check in [
        supdb::KeyCheck::AtOpen,
        supdb::KeyCheck::AtFirstRead,
        supdb::KeyCheck::Never,
    ] {
        let d = dir(&format!("manifest-pending-carried-{check:?}"));
        // Written checked at first read, so that its piece's ordered index
        // carries the facts an open checked so leaves the piece to its
        // reads by, where one without them is opened verified.
        let opts = Options {
            key_check: supdb::KeyCheck::AtFirstRead,
            seal_bytes: 1 << 20,
            manifest_pending: true,
            // A store in one file keeps no pending name.
            ..common::files(common::options())
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut m = ScanModel::default();
        // Written high to low, so the seal is the memtable's.
        for k in (0..3000u32).rev() {
            m.append(&mut db, &format!("key-{k:05}"), "v");
        }
        db.commit().unwrap();
        db.hold_seal_durable(true);
        db.seal().unwrap();
        wait_for("the piece's publish and its pending slot", || {
            db.levels().1 == 1
                && manifest_names_v4(&newest_manifest(&d).1)
                    .iter()
                    .any(|(_, p)| *p)
        });
        db.crash();
        let mut db = Db::open(
            &d,
            Options {
                key_check: check,
                ..opts
            },
        )
        .unwrap();
        assert_eq!(db.levels(), (0, 1), "{check:?}: premise: the piece taken");
        assert_eq!(
            db.pending_checks(),
            (1, 0),
            "{check:?}: read back whole once, and not checked again"
        );
        assert_eq!(
            db.segments_checked_as_read(),
            0,
            "{check:?}: nothing left to the reads"
        );
        m.check(&db, &format!("{check:?}: every key"));
        db.settle().unwrap();
        assert_eq!(
            (db.pieces_hashed(), db.key_check_counts()[1]),
            (0, 0),
            "{check:?}: no piece hashed after the open"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[test]
fn a_pending_manifest_is_the_store_only_once_its_segment_reads_back_whole() {
    // Torn or whole, with block checksums; and whole without them, which
    // the open cannot tell from torn and so falls back from, whether it is
    // opened without them or with them: the segment says its blocks carry
    // none, so an open with checksums on can verify no more of it.
    for (torn, checksums, reopened) in [
        (true, true, true),
        (false, true, true),
        (false, false, false),
        (false, false, true),
    ] {
        let d = dir(&format!("manifest-pending-{torn}-{checksums}-{reopened}"));
        let with = |checksums| Options {
            seal_bytes: 1 << 20,
            manifest_pending: true,
            segment: supdb::SegmentOptions {
                checksums,
                ..Default::default()
            },
            // A store in one file keeps no pending name.
            ..common::files(common::options())
        };
        let opts = with(checksums);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut m = ScanModel::default();
        // Written high to low, so the seal is the memtable's and the WAL
        // holds the writes, not a direct run's.
        for k in (0..3000u32).rev() {
            m.append(&mut db, &format!("key-{k:05}"), "v");
        }
        db.commit().unwrap();
        db.hold_seal_durable(true);
        db.seal().unwrap();
        // The readable landing writes the slot and publishes the piece,
        // in whichever order its shape has: wait for both.
        wait_for("the piece's publish and its pending slot", || {
            db.levels().1 == 1
                && manifest_names_v4(&newest_manifest(&d).1)
                    .iter()
                    .any(|(_, p)| *p)
        });
        assert!(db.in_flight().0, "held before its fsync");
        let (_, bytes) = newest_manifest(&d);
        let names = manifest_names_v4(&bytes);
        assert_eq!(names.len(), 1, "the slot names the seal's piece: {names:?}");
        assert!(names[0].1, "named pending while the fsync is to come");
        let seg = d.join(&names[0].0);
        assert!(seg.is_file(), "the piece is in place under its name");
        // The crash: nothing of the store runs on, the seal thread parked
        // at its hold; the file is what the page cache held, whole, or
        // with a run of its records lost.
        db.crash();
        if torn {
            use std::os::unix::fs::FileExt;
            let f = std::fs::OpenOptions::new().write(true).open(&seg).unwrap();
            f.write_all_at(&[0u8; 4096], 8192).unwrap();
        }
        let db = Db::open(&d, with(reopened)).unwrap();
        m.check(
            &db,
            &format!(
                "torn {torn} checksums {checksums} reopened with {reopened}: every key, \
                 from the piece or the WAL"
            ),
        );
        if torn || !checksums {
            assert_eq!(
                db.levels().1,
                0,
                "a piece not read back whole is not the store's"
            );
            assert!(!seg.exists(), "the untrusted piece is swept as unnamed");
        } else {
            assert_eq!(db.levels().1, 1, "the whole piece is the store's");
        }
        let (_, bytes) = newest_manifest(&d);
        assert!(
            manifest_names_v4(&bytes).iter().all(|(_, p)| !p),
            "the open leaves every name durable"
        );
        drop(db);
    }
}

/// A segment's superblock flags (field 9 of both slots) set to `flags`
/// under a forged FNV, as a newer writer's file would carry them.
fn forge_flags(path: &std::path::Path, flags: u64) {
    let mut b = std::fs::read(path).unwrap();
    for slot in [0usize, 512] {
        b[slot + 72..slot + 80].copy_from_slice(&flags.to_le_bytes());
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &x in &b[slot..slot + 136] {
            h ^= x as u64;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
        b[slot + 136..slot + 144].copy_from_slice(&h.to_le_bytes());
    }
    std::fs::write(path, &b).unwrap();
}

/// Every file of a directory and its bytes, for a refusal that is to leave
/// it as it found it.
fn dir_files(d: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).unwrap_or_default(),
            )
        })
        .collect();
    v.sort();
    v
}

/// A segment carrying a superblock flag this release does not know is a
/// newer writer's: named by the manifest, or named pending by its newest
/// slot, the store is refused as `Unsupported` -- not taken for damage, and
/// a pending one not swept as a torn seal -- with every file as it was;
/// unnamed, it is swept as any unnamed segment is, the store whole from its
/// log.
#[test]
fn a_segment_of_a_newer_writers_flags_is_refused_or_swept_by_where_it_stands() {
    for at in ["named", "pending", "unnamed"] {
        let d = dir(&format!("newer-flags-{at}"));
        let opts = Options {
            seal_bytes: 1 << 20,
            manifest_pending: at == "pending",
            // The test forges a segment by its name.
            ..common::files(common::options())
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut m = ScanModel::default();
        // Written high to low, so the seal is the memtable's and the WAL
        // holds the writes, not a direct run's.
        for k in (0..3000u32).rev() {
            m.append(&mut db, &format!("key-{k:05}"), "v");
        }
        db.commit().unwrap();
        let before = common::seg_names(&d);
        if at == "named" {
            db.flush().unwrap();
            db.settle().unwrap();
            drop(db);
        } else {
            db.hold_seal_durable(true);
            db.seal().unwrap();
            wait_for("the seal's publish", || {
                common::seg_names(&d).len() > before.len()
                    && (at != "pending"
                        || manifest_names_v4(&newest_manifest(&d).1)
                            .iter()
                            .any(|(_, p)| *p))
            });
            db.crash();
        }
        let seg = common::seg_names(&d)
            .into_iter()
            .find(|n| !before.contains(n))
            .unwrap_or_else(|| common::seg_names(&d).pop().expect("a segment"));
        forge_flags(&d.join(&seg), 1 << 7);
        let found = dir_files(&d);
        match Db::open(&d, opts.clone()) {
            Ok(db) if at == "unnamed" => {
                m.check(&db, "the unnamed segment swept, the log replayed");
                assert!(!d.join(&seg).exists(), "the unnamed segment is swept");
            }
            Ok(_) => panic!("{at}: a segment of a newer writer's flags opened"),
            Err(e) => {
                assert_ne!(at, "unnamed", "an unnamed segment refused the store: {e}");
                assert_eq!(e.kind(), std::io::ErrorKind::Unsupported, "{at}: {e}");
                assert!(e.to_string().contains(&seg), "{at}: names {seg}: {e}");
                assert!(
                    dir_files(&d) == found,
                    "{at}: a refused open changed the directory"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A clean close leaves no pending name: the seals the close joined are
/// durable, and the slot says so, so the open after verifies nothing.
#[test]
fn a_clean_close_leaves_no_pending_name() {
    let d = dir("manifest-pending-close");
    let opts = Options {
        seal_bytes: 1 << 20,
        manifest_pending: true,
        // A store in one file keeps no pending name.
        ..common::files(common::options())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in (0..2000u32).rev() {
        db.append(format!("key-{k:05}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    let (_, bytes) = newest_manifest(&d);
    let names = manifest_names_v4(&bytes);
    assert!(!names.is_empty(), "the slot names the store's segments");
    assert!(names.iter().all(|(_, p)| !p), "none pending: {names:?}");
}

/// A store with a manifest from before the pending flags: a reader of
/// that version skips a slot it cannot parse for one it can, so a store
/// with one slot in each version would read to it as the older state and
/// lose the newer; the open rewrites both slots in this version, the
/// newer sequence first, so such a reader parses neither.
#[test]
fn a_store_from_before_the_pending_flags_opens_with_both_slots_rewritten() {
    let d = dir("manifest-upgrade");
    let opts = Options {
        seal_bytes: 1 << 20,
        ..common::options()
    };
    let key = |k: u32| format!("key-{k:05}");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..2000u32 {
        db.append(key(k).as_bytes(), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    // The newest slot's content as a version-2 manifest one sequence on,
    // in the slot of that sequence's parity, which is where a writer of
    // that version put it: it chose a slot by the parity of the publish's
    // sequence, before slots were chosen by which one holds the newest
    // manifest known durable. The store as such a writer would have left
    // it after one more publish.
    let (_, bytes) = newest_manifest(&d);
    let seq = manifest_seq_of(&bytes).unwrap();
    let names: Vec<String> = manifest_names_v4(&bytes)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let seq2 = seq + 1;
    let v2 = manifest_v2_of(&bytes, seq2);
    std::fs::write(d.join(MANIFEST_SLOTS[(seq2 % 2) as usize]), &v2).unwrap();
    let db = Db::open(&d, opts).unwrap();
    for k in (0..2000u32).step_by(97) {
        assert_eq!(
            read_vec(&db, key(k).as_bytes()),
            vec![b"v".to_vec()],
            "key {k} through the upgraded store"
        );
    }
    for slot in MANIFEST_SLOTS {
        let b = std::fs::read(d.join(slot)).unwrap();
        assert_eq!(b[8], 4, "{slot} rewritten in this version");
        let mut got: Vec<String> = manifest_names_v4(&b).into_iter().map(|(n, _)| n).collect();
        let mut want = names.clone();
        got.sort();
        want.sort();
        assert_eq!(got, want, "{slot} names the store");
    }
    let (_, newest) = newest_manifest(&d);
    assert!(
        manifest_seq_of(&newest).unwrap() > seq2,
        "the rewrite is a publish past the version-2 one"
    );
}

/// The records' sync a close issues on the writer's thread while the
/// seal thread composes the trailer reports
/// its failure as the flush's answer. The first version discarded the
/// result on the reading that the seal's fsync of the same file would
/// report the error again, and Linux reports a writeback error once per
/// open file description, which the presync's clone shares: a failed
/// sync of the records was answered as a flush that had made them
/// durable. Past the answer the store names nothing durable until it is
/// reopened -- the segment's records are on no device the store can
/// vouch for -- every flush answers the failure, a commit is durable in
/// the log, and a reopen reads every key.
#[test]
fn a_failed_presync_is_the_flushs_answer() {
    let d = dir("presyncfail");
    // The close that syncs the records beside the trailer: a run whose
    // commits are all synced closes on the writer by default and owes no
    // such sync (`Options::close_readable_inline`, the test after this).
    let opts = Options {
        close_readable_inline: false,
        ..common::options()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for c in 0u32..500 {
        db.append(format!("k{c:04}").as_bytes(), &c.to_le_bytes());
        if c % 50 == 49 {
            db.commit().unwrap();
        }
    }
    db.fail_next_presync();
    assert!(
        db.flush().is_err(),
        "the records' failed sync is the flush's answer"
    );
    // A commit is durable in the log as before; the segment the failed
    // sync covered is named durable by nothing, and every flush says so
    // until the store is reopened.
    db.append(b"k9999", b"z");
    db.commit().unwrap();
    let e = db
        .flush()
        .expect_err("a flush after a failed presync lands nothing");
    assert!(
        e.to_string().contains("the records' sync failed"),
        "the flush after answers the records' failed sync: {e}"
    );
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    for c in 0u32..500 {
        assert_eq!(
            read_vec(&db, format!("k{c:04}").as_bytes()),
            vec![c.to_le_bytes().to_vec()],
            "every key of the run the failed sync was reported for"
        );
    }
    assert_eq!(read_vec(&db, b"k9999"), vec![b"z".to_vec()]);
}

/// A direct run's close on the writer (`Options::close_readable_inline`)
/// writes the files the seal thread wrote, byte for byte but the second each segment was
/// finished in: keys of every length either side of the records' four-byte
/// pad, values empty, short, of every length either side of it, and over
/// the sixty-four kilobytes a slim entry holds, so fat entries among slim
/// ones, records across the stream's blocks, commits of one key and of
/// hundreds, under a policy that syncs every commit and one that syncs none.
#[test]
fn the_lean_direct_run_writes_the_walks_bytes() {
    let mut keys: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    for i in 0u32..4000 {
        let klen = 1 + (i % 23) as usize;
        let mut k = format!("{i:06}").into_bytes();
        k.resize(6 + klen, b'k');
        let vlen = match i % 97 {
            0 => 0,
            1 => 70_000,
            n => (n as usize * 13) % 301,
        };
        let v: Vec<u8> = (0..vlen).map(|j| (j as u32 ^ i) as u8).collect();
        keys.push((k, v));
    }
    for sync in [
        supdb::SyncPolicy::Always,
        supdb::SyncPolicy::EveryN(u32::MAX),
    ] {
        let shapes = [true, false];
        let mut files: Vec<Vec<(String, Vec<u8>)>> = Vec::new();
        for inline in shapes {
            let d = dir(&format!("leanbytes-{sync:?}-{inline}"));
            // Every value inline, so every key is the one run's, the
            // sixty-four-kilobyte ones among them.
            let opts = Options {
                sync,
                close_readable_inline: inline,
                inline_bytes: 128 << 10,
                // One seed for every shape, whose files are compared byte
                // for byte.
                hash_seed: Some([1, 2]),
                ..common::options()
            };
            let mut db = Db::create(&d, opts.clone()).unwrap();
            // One seed for both shapes: a run draws its own (`RUN_NOTE_SEEDED`),
            // which its note and every marker's CRC carry.
            db.fix_run_seed(0x5eed);
            let mut c = 0;
            for (i, (k, v)) in keys.iter().enumerate() {
                db.append(k, v);
                if i % (1 + c % 300) == 0 {
                    db.commit().unwrap();
                    c += 1;
                    assert!(
                        db.runs_unsynced().0.is_some(),
                        "inline {inline}: key {i} in the one run"
                    );
                }
            }
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            assert_eq!(db.segments(), 1, "inline {inline}");
            for (k, v) in &keys {
                assert_eq!(read_vec(&db, k), vec![v.clone()], "inline {inline}");
            }
            drop(db);
            let mut f: Vec<(String, Vec<u8>)> = std::fs::read_dir(&d)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".sup") || n.ends_with(".oidx"))
                .map(|n| {
                    let b = std::fs::read(d.join(&n)).unwrap();
                    let b = if n.ends_with(".sup") {
                        without_the_clock(&b)
                    } else {
                        b
                    };
                    (n, b)
                })
                .collect();
            f.sort();
            assert!(f.iter().any(|(n, _)| n.ends_with(".sup")), "{f:?}");
            files.push(f);
        }
        for (i, f) in files.iter().enumerate().skip(1) {
            assert_eq!(
                f.iter().map(|(n, _)| n).collect::<Vec<_>>(),
                files[0].iter().map(|(n, _)| n).collect::<Vec<_>>(),
                "{sync:?} {:?}: the same files",
                shapes[i]
            );
            for ((n, a), (_, b)) in f.iter().zip(&files[0]) {
                assert!(a == b, "{sync:?} {:?}: {n} differs", shapes[i]);
            }
        }
    }
}

/// A drain's close of a direct run whose every commit is synced runs on the
/// writer up to the readable signal (`Options::close_readable_inline`): it
/// makes no records' sync, since none is owed, so a sync set to fail is
/// never asked and the flush answers; the drain is answered at the seal's
/// readable landing, with the directory's fsync of its name left to the
/// durable landing every time -- the readable signal comes before the
/// flush's ask, and the loop leaves the landing to the ask
/// (`SealJob::early_hint`), where landed first it paid that fsync there;
/// and every key reads back through a handle and after a reopen. The seal
/// is held between its phases across the flush: a seal thread whose fsync
/// ends before the segment work reads the flush's ask is landed whole by
/// the loop, and the drain answered the strict way, which a loaded host
/// made once in twelve stores. A store whose run closes with commits
/// unsynced, and the option off, close on the seal thread as before.
#[test]
fn a_synced_runs_drain_closes_on_the_writer_and_defers_its_directory_sync() {
    let keys = drain_keys(true, 3000);
    for i in 0..12 {
        let d = dir(&format!("closeinline-{i}"));
        let opts = common::options();
        assert!(opts.close_readable_inline, "the engine's default");
        let mut db = Db::create(&d, opts.clone()).unwrap();
        drain_load(&mut db, &keys);
        db.fail_next_presync();
        db.hold_seal_durable(true);
        let release = db.release_seal_durable_after(std::time::Duration::from_secs(30));
        db.flush().unwrap();
        let w = db.seal_waits();
        db.hold_seal_durable(false);
        drop(release);
        wait_for("the seal's durable landing", || !db.in_flight().0);
        assert_eq!(
            (w.closes_inline, w.drains_early, w.drains_beside),
            (1, 1, 0),
            "store {i}: {w:?}"
        );
        let r = db.reader().unwrap();
        drain_check(&r, &keys, "after the flush");
        drop(r);
        db.settle().unwrap();
        let w = db.seal_waits();
        assert_eq!(
            w.dir_owed_syncs, 1,
            "store {i}: the readable landing left the directory's fsync: {w:?}"
        );
        assert!(direct_temps(&d).is_empty(), "{:?}", direct_temps(&d));
        drop(db);
        let db = Db::open(&d, opts).unwrap();
        assert_eq!((db.segments(), db.unsealed_keys()), (1, 0));
        drain_check(&db, &keys, "after the reopen");
    }
    for (name, opts) in [
        (
            "closeinline-buffered",
            Options {
                sync: supdb::SyncPolicy::EveryN(u32::MAX),
                ..common::options()
            },
        ),
        (
            "closeinline-off",
            Options {
                close_readable_inline: false,
                ..common::options()
            },
        ),
    ] {
        let d = dir(name);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        drain_load(&mut db, &keys);
        db.flush().unwrap();
        db.settle().unwrap();
        assert_eq!(db.seal_waits().closes_inline, 0, "{name}");
        drain_check(&db, &keys, name);
        drop(db);
        let db = Db::open(&d, opts).unwrap();
        drain_check(&db, &keys, &format!("{name}, reopened"));
    }
}

/// A seal its close can name the store's first partition before the
/// finish composes no Bloom: a fresh
/// store's drain, ordered and shuffled, closed on the writer, on the seal
/// thread, from the writer's key copies, and sealed from a hashed table.
/// A seal that may be a piece composes it -- one over a partition limit
/// its finished file passes, and a hashed table's with a tombstone in it
/// --. Every key reads back
/// through a handle and after a reopen, and each finished file is held to
/// its bound in a checked build.
#[test]
fn a_seal_named_the_first_partition_ahead_composes_no_bloom() {
    for ordered in [true, false] {
        let keys = drain_keys(ordered, 3000);
        for (case, opts, left) in [
            ("writer", common::options(), 1),
            (
                "seal-thread",
                Options {
                    close_readable_inline: false,
                    ..common::options()
                },
                1,
            ),
            (
                "over-limit",
                Options {
                    partition_bytes: Some(64 << 10),
                    ..common::options()
                },
                0,
            ),
        ] {
            let d = dir(&format!("bloomahead-{case}-{ordered}"));
            let mut db = Db::create(&d, opts.clone()).unwrap();
            drain_load(&mut db, &keys);
            db.flush().unwrap();
            db.settle().unwrap();
            let w = db.seal_waits();
            assert_eq!(w.blooms_left, left, "{case}, ordered {ordered}: {w:?}");
            let r = db.reader().unwrap();
            drain_check(&r, &keys, case);
            drop(r);
            drop(db);
            let db = Db::open(&d, opts).unwrap();
            drain_check(&db, &keys, &format!("{case}, reopened"));
        }
        // The bound held to the finished length a byte at a time: the same
        // keys finish to the same file, so under a limit a byte short of it
        // the seal may be a piece and composes its Bloom, and under one a
        // page past it the bound names the partition ahead.
        let len = {
            let d = dir(&format!("bloomahead-len-{ordered}"));
            let mut db = Db::create(&d, common::options()).unwrap();
            drain_load(&mut db, &keys);
            db.flush().unwrap();
            db.settle().unwrap();
            let parts: Vec<u64> = common::seg_names(&d)
                .into_iter()
                .filter(|n| n.starts_with("par-"))
                .map(|n| common::store_len(d.join(n)))
                .collect();
            assert_eq!(parts.len(), 1, "one partition");
            parts[0]
        };
        for (limit, left) in [(len - 1, 0u64), (len + 4096, 1)] {
            let d = dir(&format!("bloomahead-at-{limit}-{ordered}"));
            let opts = Options {
                partition_bytes: Some(limit as usize),
                ..common::options()
            };
            let mut db = Db::create(&d, opts).unwrap();
            drain_load(&mut db, &keys);
            db.flush().unwrap();
            db.settle().unwrap();
            assert_eq!(
                db.seal_waits().blooms_left,
                left,
                "ordered {ordered}, a file of {len} bytes under a limit of {limit}"
            );
            drain_check(&db, &keys, "at the limit");
        }
    }
    // A tombstone in a hashed table's seal: no partition, the Bloom made.
    let keys = drain_keys(false, 3000);
    let d = dir("bloomahead-tomb");
    let opts = common::options();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    drain_load(&mut db, &keys);
    db.delete(&keys[7]);
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(db.seal_waits().blooms_left, 0, "{:?}", db.seal_waits());
    let r = db.reader().unwrap();
    assert!(read_vec(&r, &keys[7]).is_empty(), "the deleted key");
    drain_check(&r, &keys[8..], "after the delete");
    drop(r);
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    assert!(
        read_vec(&db, &keys[7]).is_empty(),
        "the deleted key, reopened"
    );
    drain_check(&db, &keys[8..], "after the delete, reopened");
}

/// A landing makes an empty live table only for a table it retires that
/// is still the live one: a drain, whose writer froze its table, makes
/// none, and a `sync` that hands the live table and lands before the
/// writer writes again makes the one it installs. The writes after read
/// back.
#[test]
fn a_landing_makes_a_fresh_table_only_where_it_installs_one() {
    {
        let keys = drain_keys(true, 3000);
        let d = dir("landfresh-drain");
        let mut db = Db::create(&d, common::options()).unwrap();
        drain_load(&mut db, &keys);
        db.flush().unwrap();
        db.settle().unwrap();
        assert_eq!(db.seal_waits().landing_tables, 0, "{:?}", db.seal_waits());
        drain_check(&db, &keys, "after the drain");
    }
    {
        let d = dir("landfresh-handed");
        let n = 14_000u32;
        let mut db = load_ordered_with_tail_opts(&d, n, load_ordered_with_tail_options());
        // The run's mid-load seal landed first, so the count read here is
        // every landing's but the sync's.
        wait_for("the mid-load seal's landing", || !db.in_flight().0);
        let before = db.seal_waits().landing_tables;
        assert_eq!(db.tail_swaps(), (0, 0), "no table replaced before the sync");
        db.sync().unwrap();
        // Waited for by the count the replacing leaves, which the landing
        // makes after it publishes the state its fresh table is in.
        wait_for("the handed table's replacing", || db.tail_swaps() != (0, 0));
        assert_eq!(db.tail_swaps(), (0, 1), "the landing replaced the table");
        assert_eq!(db.unsealed_keys(), 0, "the tail landed");
        assert_eq!(
            db.seal_waits().landing_tables - before,
            1,
            "the table it installed"
        );
        for k in (0..n).step_by(7) {
            db.put(&tail_key(k), &tail_val(2));
        }
        db.commit().unwrap();
        let r = db.reader().unwrap();
        for k in 0..n {
            let want = if k % 7 == 0 { 2 } else { 1 };
            assert_eq!(read_vec(&r, &tail_key(k)), vec![tail_val(want)], "key {k}");
        }
    }
}

/// A scan's seek hints the directory lines of its stride window and the
/// record hint estimates its span; both are hints, so every answer is the
/// store's own, over the starts that put the window at the index's edges:
/// a key in the last stride, the last key, above every key, below every
/// key, and from the empty key, on a partitioned run of many strides, a
/// one-key partition and an empty store, at a limit of `usize::MAX` --
/// the span a hint once wrapped on. Through the writer and through a
/// handle.
#[test]
fn a_scans_answers_from_its_seeks_window_edges_are_the_stores_own() {
    let build = |name: &str, keys: u32| -> (PathBuf, Db) {
        let d = dir(name);
        let mut db = Db::create(&d, common::options()).unwrap();
        for k in 0..keys {
            db.append(format!("key-{k:06}").as_bytes(), format!("v{k}").as_bytes());
        }
        if keys > 0 {
            db.commit().unwrap();
            db.flush().unwrap();
        }
        if keys > 1 {
            assert!(db.levels().0 > 0, "{name}: a partition to seek in");
        }
        (d, db)
    };
    type Seen = Vec<(Vec<u8>, Vec<u8>)>;
    let scan_all = |db: &Reader, from: &[u8]| -> (usize, Seen) {
        let mut got = Vec::new();
        let n = db
            .scan(
                from,
                usize::MAX,
                kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
            )
            .unwrap();
        (n, got)
    };
    for (name, keys) in [
        ("dirhint-run", 5_000u32),
        ("dirhint-one", 1),
        ("dirhint-empty", 0),
    ] {
        let (_d, a) = build(name, keys);
        let last = keys.saturating_sub(1);
        let starts: Vec<Vec<u8>> = vec![
            Vec::new(),
            b"key-".to_vec(),
            format!("key-{:06}", last / 64 * 64).into_bytes(),
            format!("key-{:06}", last.saturating_sub(1)).into_bytes(),
            format!("key-{last:06}").into_bytes(),
            b"key-999999".to_vec(),
            b"zzz".to_vec(),
        ];
        let ra = a.reader().unwrap();
        for from in &starts {
            let want: Seen = (0..keys)
                .map(|k| {
                    (
                        format!("key-{k:06}").into_bytes(),
                        format!("v{k}").into_bytes(),
                    )
                })
                .filter(|(k, _)| k.as_slice() >= from.as_slice())
                .collect();
            let (n, got) = scan_all(&a, from.as_slice());
            assert_eq!(
                (n, &got),
                (want.len(), &want),
                "{name}: the writer from {:?}",
                String::from_utf8_lossy(from)
            );
            assert_eq!(scan_all(&ra, from.as_slice()), (n, got), "{name}: a handle");
        }
    }
}

/// A seek on the block path hints its stride window's directory once a
/// scan, through a handle and through the writer, and counts it
/// (`Reader::dir_prefetches`, `Db::dir_prefetches`); the upkeep thread's
/// pass over a lent burst hints nothing, since the settle resolves its
/// keys from the last answer (`seek_exact_from`) and never seeks from
/// the top, so a writer that scanned nothing stays at zero through a
/// burst the thread filed.
#[test]
fn a_seek_counts_its_directory_hint_once_a_scan_and_the_threads_pass_none() {
    // A drained store, one partition: every scan of ten is one seek. The
    // hint is the raw form's seek's, so the store is kept in it: with the
    // compact form forced (the stride group's `SUPDB_TEST_STRIDE`) a
    // partition's form file is built as it lands and serves the scans from
    // there, a seek that reads no directory, and the counts below were
    // whichever side of that build the scans fell on -- one run in sixty
    // read no hint for the first scan, and a gate's read three hints for
    // four partitions.
    let raw = || Options {
        zpages: supdb::ZPages::Off,
        ..common::options()
    };
    let d = dir("dirhint-count");
    let mut db = Db::create(&d, raw()).unwrap();
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    for k in 0..5_000u32 {
        db.append(&key(k), b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert!(db.levels().0 > 0, "a partition to seek in");
    assert_eq!(db.dir_prefetches(), 0, "nothing scanned yet");
    let live = db.reader().unwrap();
    assert_eq!(live.dir_prefetches(), 0);
    let mut sink = 0usize;
    for i in 0..5u32 {
        live.scan(&key(100 + i), 10, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        assert_eq!(
            live.dir_prefetches(),
            u64::from(i) + 1,
            "one hint a scan through the handle"
        );
    }
    assert_eq!(
        db.dir_prefetches(),
        0,
        "the handle's scans are not the writer's"
    );
    for i in 0..3u32 {
        db.scan(&key(200 + i), 10, kv(&mut |_k, v| sink += v.len()))
            .unwrap();
        assert_eq!(
            db.dir_prefetches(),
            u64::from(i) + 1,
            "one hint a scan through the writer"
        );
    }
    assert_eq!(
        live.dir_prefetches(),
        5,
        "and the writer's are not the handle's"
    );
    drop(live);
    db.close().unwrap();

    // A burst lent to the thread and filed with no scan of the writer's:
    // the shape of `a_commit_that_syncs_lends_its_burst_to_the_thread`.
    let d = dir("dirhint-burst");
    let opts = Options {
        upkeep: supdb::Upkeep::Background(1),
        upkeep_inline_bursts: true,
        partition_bytes: Some(256 << 10),
        seal_max_pct: 0,
        ..raw()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let keys = 20_000u32;
    for k in 0..keys {
        db.append(&key(k), b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert!(db.levels().0 > 0, "partitions for the forms to hang on");
    let live = db.reader().unwrap();
    // Reads around, through the handle: the commit lends the burst.
    live.scan(&key(0), keys as usize, kv(&mut |_k, v| sink += v.len()))
        .unwrap();
    // One hint a partition the scan crossed: a seek in each.
    let crossed = db.levels().0 as u64;
    assert_eq!(
        live.dir_prefetches(),
        crossed,
        "one hint a partition crossed"
    );
    let passes = db.upkeep_counts()[0];
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    for _ in 0..300 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let k = (x % keys as u64) as u32;
        db.put(&key(k), b"a");
    }
    db.commit().unwrap();
    db.settle().unwrap();
    assert!(
        db.upkeep_counts()[0] > passes,
        "the thread's pass filed the burst"
    );
    assert_eq!(
        db.dir_prefetches(),
        0,
        "no hint of the thread's, none of the writer's"
    );
    assert_eq!(live.dir_prefetches(), crossed, "and none on the handle");
    std::hint::black_box(sink);
}

/// A load nobody reads files no forms. With the forms maintained at
/// every commit, a stretch of random writes over a partitioned store had
/// the upkeep thread copying every block the writes overlaid into forms
/// the next landing dropped: the shuffled load at three million keys
/// held the store's own size in them. Far from any scan the commit's
/// maintenance files nothing now, and the scan after builds its own and
/// reads every key.
#[test]
fn a_load_nobody_reads_files_no_forms() {
    let d = dir("forms-far");
    let opts = Options {
        // Small seals, so the first flush leaves partitions and the
        // random writes after it overlay their blocks.
        seal_bytes: 1 << 20,
        ..common::options()
    };
    let mut db = Db::create(&d, opts).unwrap();
    // The handle the suite holds from the open, so the forms are
    // maintained as they are there; nothing scans through it yet.
    let r = db.reader().unwrap();
    let key = |i: u32| format!("k{i:08}").into_bytes();
    let val = |i: u32, g: u32| format!("v{i}-{g}").into_bytes();
    let n = 40_000u32;
    for i in 0..n {
        db.append(&key(i), &val(i, 0));
        if i % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.levels().0 > 0, "the load left partitions");
    let built0 = db.blocks_built().1;
    let far0 = db.settle_refusals()[1];
    // Random-order updates over the whole key space, committed in
    // batches of a thousand, with nothing reading between them.
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut rng = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut model: HashMap<u32, Vec<Vec<u8>>> = (0..n).map(|i| (i, vec![val(i, 0)])).collect();
    for step in 0..20_000u32 {
        let i = (rng() % n as u64) as u32;
        db.append(&key(i), &val(i, step + 1));
        model.get_mut(&i).unwrap().push(val(i, step + 1));
        if step % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.settle().unwrap();
    let built = db.blocks_built().1 - built0;
    // What the upkeep did over the stretch, said with a failure.
    let did = format!(
        "upkeep {:?}, events {:?}, refusals {:?}, abandon {:?}, outran {}",
        db.upkeep_counts(),
        db.forms_events(),
        db.settle_refusals(),
        db.upkeep_abandon_state(),
        db.upkeep_outran()
    );
    // The premise: the commits' maintenance was asked over the stretch
    // and refused it as far from every scan, so that nothing built is
    // the clause's and not a stretch no maintenance looked at.
    assert!(
        db.settle_refusals()[1] > far0,
        "the commits' maintenance refused nothing as far: {did}"
    );
    assert_eq!(
        built, 0,
        "a stretch nobody read built {built} blocks: {did}"
    );
    // A scan through the handle and through the writer reads every
    // key with every value in order, forms or none.
    for (who, n_seen) in [("handle", 0usize), ("writer", 0usize)] {
        let mut seen = n_seen;
        let mut last: Option<Vec<u8>> = None;
        let mut check = |k: &[u8], v: &[u8]| {
            if last.as_deref() != Some(k) {
                seen += 1;
                last = Some(k.to_vec());
            }
            let i: u32 = std::str::from_utf8(&k[1..]).unwrap().parse().unwrap();
            let want = &model[&i];
            assert!(
                want.iter().any(|w| w == v),
                "{who}: key {i} value {:?}",
                std::str::from_utf8(v)
            );
        };
        if who == "handle" {
            r.scan(b"", usize::MAX, &mut check).unwrap();
        } else {
            db.scan(b"", usize::MAX, &mut check).unwrap();
        }
        assert_eq!(seen, n as usize, "{who}: every key");
    }
    drop(r);
    db.close().unwrap();
}

/// The merge path's filing of the keys created since the scan snapshot
/// depends on the snapshot and the log, never on which of the writer's
/// operations read the log. A store with no partition yet -- a memtable
/// alone, then a piece beside it -- scans on the merge path with the block
/// cache on, and the keys created since its snapshot reach the walk through
/// the side runs the scan files from the log read's list. A handle claimed
/// between two scans reads the log for the forms (`publish_for_handle`)
/// and, with no partition to hang them on, files nothing and refreshes
/// nothing: the writer's next scan found the log read already, took the
/// refresh for unneeded, and walked a snapshot short of every key created
/// since the handle was claimed. The differential fuzz reached it in four
/// seeds of forty-eight with the cache on in every seed.
#[test]
fn a_handle_claimed_between_two_scans_leaves_the_writers_scan_whole_before_the_first_partition() {
    let d = dir("handle-between-scans");
    // Compaction and promotion off, and partitions smaller than the seal's
    // piece, so the piece is not named the first partition at its landing
    // and the store has no partition through the whole test; the direct
    // runs off, since the keys ascend from an empty store and a run's
    // close at the first lower key is a freeze, which moves the
    // generation and rebuilds the snapshot -- the shape here is a live
    // table that stands across the claim.
    let mut db = Db::create(
        &d,
        Options {
            compact: false,
            promote: false,
            partition_bytes: Some(1 << 10),
            direct_ingest: false,
            ..common::options()
        },
    )
    .unwrap();
    assert!(db.options().scan_block_cache, "the shape is the cache's");
    let key = |k: u32| format!("k{k:05}").into_bytes();
    type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;
    let scanned = |r: &Reader| -> Model {
        let mut m: Model = BTreeMap::new();
        r.scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| m.entry(k.to_vec()).or_default().push(v.to_vec())),
        )
        .unwrap();
        m
    };
    let mut model: Model = BTreeMap::new();
    let write = |db: &mut Db, model: &mut Model, lo: u32, hi: u32, v: &[u8]| {
        for k in lo..hi {
            db.append(&key(k), v);
            model.entry(key(k)).or_default().push(v.to_vec());
        }
    };
    write(&mut db, &mut model, 0, 100, b"one");
    db.commit().unwrap();
    // The first scan builds the writer's snapshot over the hundred.
    assert_eq!(scanned(&db), model, "the memtable alone");
    // Keys created since, an append to a key the snapshot holds and a
    // delete of one, committed; then a handle claimed, which reads the log.
    write(&mut db, &mut model, 100, 160, b"two");
    db.append(&key(5), b"more");
    model.get_mut(&key(5)).unwrap().push(b"more".to_vec());
    db.delete(&key(7));
    model.remove(&key(7));
    db.commit().unwrap();
    let h = db.reader().unwrap();
    assert_eq!(db.levels(), (0, 0), "no segment yet");
    assert_eq!(
        db.frozen_tables(),
        0,
        "the live table stands across the claim"
    );
    assert_eq!(
        scanned(&db),
        model,
        "the writer, after a handle was claimed"
    );
    assert_eq!(scanned(&h), model, "the handle");
    // The same over a piece: the memtable sealed into one and kept one.
    db.seal().unwrap();
    db.settle().unwrap();
    let (parts, pieces) = db.levels();
    assert!(
        parts == 0 && pieces >= 1,
        "pieces and no partition: {parts} {pieces}"
    );
    assert_eq!(scanned(&db), model, "over the piece");
    write(&mut db, &mut model, 160, 230, b"three");
    db.append(&key(150), b"again");
    model.get_mut(&key(150)).unwrap().push(b"again".to_vec());
    db.delete(&key(3));
    model.remove(&key(3));
    db.delete(&key(120));
    model.remove(&key(120));
    db.commit().unwrap();
    let h2 = db.reader().unwrap();
    assert_eq!(
        scanned(&db),
        model,
        "the writer over the piece, after a handle was claimed"
    );
    assert_eq!(scanned(&h2), model, "the second handle");
    assert_eq!(scanned(&h), model, "the first handle, at the latest commit");
    drop(h);
    drop(h2);
    let _ = std::fs::remove_dir_all(&d);
}

/// A size rotation under a policy that leaves frames unsynced syncs nothing
/// on the writer's thread and leaves the closed file loose, with the file it
/// begins saying so in its header kind. A power loss that takes the closed
/// file's tail while keeping the new file's frames leaves a store that opens
/// at the tear, the log ending there and the new file cut to its header; the
/// same files under a chained header are a record lost, and refused, as they
/// are under a policy that syncs every commit, whose rotation leaves nothing
/// loose. The rotation synced the closed file itself before, 32 MiB of a
/// buffered store's frames on the writer's thread, inside the lag sweep's
/// one-percent burst at a million keys.
#[test]
fn a_loose_rotation_syncs_nothing_and_a_gap_at_its_boundary_ends_the_log() {
    let buffered = Options {
        sync: supdb::SyncPolicy::EveryN(u32::MAX),
        seal_rotates_wal: false,
        seal_bytes: 16 << 10,
        // Ascending keys through the log, not a direct run.
        direct_ingest: false,
        ..common::options()
    };
    let key = |i: u32| format!("k{i:05}").into_bytes();
    let val = vec![7u8; 100];
    // Commits of eight records until the log rotates: the frames outrun
    // the table's bytes, so the rotation comes before the first seal, and
    // the rotating commit's batch is the closed file's last.
    let rotate_once = |db: &mut Db, n: &mut u32| {
        while db.seal_waits().wal_rotations == 0 {
            assert!(*n < 10_000, "the log never rotated");
            for _ in 0..8 {
                db.append(&key(*n), &val);
                *n += 1;
            }
            db.commit().unwrap();
        }
    };
    // The last frame's last byte cut off, wherever the frames end: a file
    // pre-written ahead of its tail runs on in zeros past it
    // (`Options::wal_ahead_bytes`), and a commit frame ends in its kind and
    // CRC, never in more zeros than a few.
    let tear = |p: &std::path::Path| {
        let bytes = std::fs::read(p).unwrap();
        let end = bytes.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        std::fs::OpenOptions::new()
            .write(true)
            .open(p)
            .unwrap()
            .set_len(end as u64 - 1)
            .unwrap();
    };
    let d = dir("loose-rotation");
    let mut db = Db::create(&d, buffered.clone()).unwrap();
    let mut n = 0u32;
    rotate_once(&mut db, &mut n);
    let closed = n;
    let w = db.seal_waits();
    assert!(
        w.rotated_unsynced > 0,
        "the rotation left the closed file's frames unsynced: {w:?}"
    );
    assert_eq!(w.loose_synced, 0, "{w:?}");
    // One batch into the new file.
    for _ in 0..8 {
        db.append(&key(n), &val);
        n += 1;
    }
    db.commit().unwrap();
    drop(db);
    assert_eq!(
        std::fs::read(d.join("wal-00000000")).unwrap()[7],
        0x14,
        "the first file heads the chain"
    );
    assert_eq!(
        std::fs::read(d.join("wal-00000001")).unwrap()[7],
        0x15,
        "the new file says the one before it was left loose"
    );
    // The power loss: the closed file's last batch torn, the new file whole.
    let crashed = |name: &str| -> PathBuf {
        let dd = dir(name);
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), dd.join(e.file_name())).unwrap();
        }
        tear(&dd.join("wal-00000000"));
        dd
    };
    // Loose: the log ends at the tear, and the store goes on from there.
    let dd = crashed("loose-rotation-loose");
    let mut db = Db::open(&dd, buffered.clone()).unwrap();
    for i in 0..closed - 8 {
        assert_eq!(
            read_vec(&db, &key(i)),
            vec![val.clone()],
            "key {i}, before the tear"
        );
    }
    for i in closed - 8..n {
        assert!(
            read_vec(&db, &key(i)).is_empty(),
            "key {i}: the torn batch, and the file after the gap"
        );
    }
    assert_eq!(
        std::fs::metadata(dd.join("wal-00000001")).unwrap().len(),
        8 + 16,
        "the live file is cut to its header"
    );
    db.append(b"after", b"A");
    db.commit().unwrap();
    drop(db);
    let db = Db::open(&dd, buffered.clone()).unwrap();
    assert_eq!(read_vec(&db, b"after"), vec![b"A".to_vec()]);
    assert_eq!(read_vec(&db, &key(0)), vec![val.clone()]);
    drop(db);
    // Chained: the same tear is a record lost.
    let dd = crashed("loose-rotation-chained");
    let p = dd.join("wal-00000001");
    let mut file = std::fs::read(&p).unwrap();
    file[7] = 0x14;
    std::fs::write(&p, &file).unwrap();
    let e = Db::open(&dd, buffered.clone())
        .err()
        .expect("a gap under a chained header is refused");
    assert!(e.to_string().contains("wal sequence gap"), "{e}");
    // A policy that syncs every commit leaves nothing loose: its rotation
    // chains, and the same tear is refused.
    let durable = Options {
        sync: supdb::SyncPolicy::Always,
        ..buffered.clone()
    };
    let d2 = dir("loose-rotation-durable");
    let mut db = Db::create(&d2, durable.clone()).unwrap();
    let mut n = 0u32;
    rotate_once(&mut db, &mut n);
    let w = db.seal_waits();
    assert_eq!(w.rotated_unsynced, 0, "{w:?}");
    for _ in 0..8 {
        db.append(&key(n), &val);
        n += 1;
    }
    db.commit().unwrap();
    drop(db);
    assert_eq!(std::fs::read(d2.join("wal-00000001")).unwrap()[7], 0x14);
    tear(&d2.join("wal-00000000"));
    let e = Db::open(&d2, durable)
        .err()
        .expect("a torn tail behind a synced rotation is refused");
    assert!(e.to_string().contains("wal sequence gap"), "{e}");
}

/// Under a policy that syncs every so many commits, a rotation at a commit
/// that did not sync leaves the closed file loose, and the first commit
/// that syncs by policy syncs that file before the live one and rewrites
/// the live file's header chained: from then on a gap at that boundary is
/// a record lost again. `Db::sync`, the caller's own durability point, does
/// the same for a store whose commits never sync.
#[test]
fn the_first_sync_by_policy_after_a_loose_rotation_syncs_the_closed_file_and_chains_the_header() {
    let key = |i: u32| format!("k{i:05}").into_bytes();
    let val = vec![7u8; 100];
    let shape = Options {
        sync: supdb::SyncPolicy::EveryN(u32::MAX),
        seal_rotates_wal: false,
        seal_bytes: 16 << 10,
        direct_ingest: false,
        ..common::options()
    };
    // Commits of eight records until the log rotates once; how many that
    // takes, counted on a store of its own, so the policy below can sync
    // at the commit right after the rotation -- before any seal, whose
    // landing would retire the file the sync is for.
    let rotate_once = |db: &mut Db, n: &mut u32| -> u32 {
        let mut commits = 0u32;
        while db.seal_waits().wal_rotations == 0 {
            assert!(commits < 1_000, "the log never rotated");
            for _ in 0..8 {
                db.append(&key(*n), &val);
                *n += 1;
            }
            db.commit().unwrap();
            commits += 1;
        }
        commits
    };
    let count = {
        let d = dir("loose-chained-count");
        let mut db = Db::create(&d, shape.clone()).unwrap();
        rotate_once(&mut db, &mut 0)
    };
    let policy = Options {
        sync: supdb::SyncPolicy::EveryN(count + 1),
        ..shape.clone()
    };
    let d = dir("loose-chained");
    let mut db = Db::create(&d, policy.clone()).unwrap();
    let mut n = 0u32;
    assert_eq!(
        rotate_once(&mut db, &mut n),
        count,
        "the same writes rotate at the same commit"
    );
    let w = db.seal_waits();
    assert!(w.rotated_unsynced > 0 && w.loose_synced == 0, "{w:?}");
    let header = |d: &std::path::Path| std::fs::read(d.join("wal-00000001")).unwrap()[7];
    assert_eq!(header(&d), 0x15, "left loose");
    // The next commit is the policy's first sync.
    for _ in 0..8 {
        db.append(&key(n), &val);
        n += 1;
    }
    db.commit().unwrap();
    let w = db.seal_waits();
    assert_eq!(
        w.loose_synced, 1,
        "the sync by policy synced the file the rotation left loose: {w:?}"
    );
    assert_eq!(header(&d), 0x14, "and chained the live file's header");
    drop(db);
    let db = Db::open(&d, policy.clone()).unwrap();
    for i in 0..n {
        assert_eq!(read_vec(&db, &key(i)), vec![val.clone()], "key {i}");
    }
    drop(db);
    // Both files synced: a torn tail in the closed one is damage, refused.
    let p = d.join("wal-00000000");
    let len = std::fs::metadata(&p).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&p)
        .unwrap()
        .set_len(len - 1)
        .unwrap();
    let e = Db::open(&d, policy).err().expect("refused");
    assert!(e.to_string().contains("wal sequence gap"), "{e}");
    // `Db::sync` on a store whose commits never sync.
    let d2 = dir("loose-synced");
    let mut db = Db::create(&d2, shape).unwrap();
    rotate_once(&mut db, &mut 0);
    assert_eq!(header(&d2), 0x15);
    db.sync().unwrap();
    let w = db.seal_waits();
    assert_eq!(w.loose_synced, 1, "{w:?}");
    assert_eq!(header(&d2), 0x14, "chained by the caller's sync");
    drop(db);
}

/// The oracle under a policy that never syncs and a log small enough to
/// rotate every few commits: every rotation loose, every file after the
/// first headed so, and crash-reopens across them with every frame still
/// on disk, since a drop takes no page from the cache, so no boundary gaps
/// and nothing is lost.
#[test]
fn the_oracle_holds_with_loose_rotations() {
    let w = oracle_in(
        "oracle-loose",
        Options {
            sync: supdb::SyncPolicy::EveryN(u32::MAX),
            seal_rotates_wal: false,
            seal_bytes: 2 << 10,
            ..common::options()
        },
    );
    assert!(w.wal_rotations > 0 && w.rotated_unsynced > 0, "{w:?}");
}

/// A buffered commit near reads whose batch is worth waking the thread for
/// files it in the commit, the first after a scan and every one after it:
/// nothing is lent and the thread makes no pass, no commit holds for it,
/// the scan after the burst finds nothing left to settle, and every key
/// reads as written through the writer and through a handle.
#[test]
fn a_bursts_batches_are_filed_in_their_commits() {
    // Batches of a thousand over twenty thousand keys: five percent of
    // the store.
    let run = |name: &str| {
        let d = dir(name);
        let mut db = Db::create(
            &d,
            Options {
                sync: supdb::SyncPolicy::EveryN(u32::MAX),
                upkeep: supdb::Upkeep::Background(1),
                partition_bytes: Some(256 << 10),
                seal_max_pct: 0,
                ..common::options()
            },
        )
        .unwrap();
        let keys = 20_000u32;
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        let mut want: HashMap<u32, String> = HashMap::new();
        for k in 0..keys {
            db.append(&key(k), b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(db.levels().0 > 0, "partitions for the forms to hang on");
        let check = |db: &Reader, want: &HashMap<u32, String>, when: &str| {
            let mut seen = 0u32;
            db.scan(
                &key(0),
                keys as usize,
                kv(&mut |k, v| {
                    let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                    let expect = want.get(&kn).map_or("0", |s| s.as_str());
                    assert_eq!(std::str::from_utf8(v).unwrap(), expect, "key {kn} {when}");
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, keys, "every key {when}");
        };
        // Reads around: a scan over the store.
        check(&db, &want, "before the burst");
        let before = db.upkeep_counts();
        // The burst: eight commits of a thousand random puts, each filed in
        // its commit.
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        for round in 0..8u32 {
            for _ in 0..1000 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                db.put(&key(k), format!("b{round}").as_bytes());
                want.insert(k, format!("b{round}"));
            }
            db.commit().unwrap();
        }
        let after = db.upkeep_counts();
        let (passes, holds) = (after[0] - before[0], after[4] - before[4]);
        // The thread's passes joined and the upkeep home, nothing of the
        // backlog settled by this call.
        db.settle().unwrap();
        let settled = db.settle_density()[1];
        check(&db, &want, "after the burst");
        let by_scan = db.settle_density()[1] - settled;
        let h = db.reader().unwrap();
        check(&h, &want, "through a handle after the burst");
        (passes, holds, by_scan)
    };
    let (passes, holds, by_scan) = run("unpaced-burst");
    assert_eq!(
        (passes, holds, by_scan),
        (0, 0, 0),
        "filed in the commits: no pass, no hold, nothing for the scan"
    );
}

/// A syncing commit holds for its batch's filing where a scan is the likelier next operation, by the
/// store's own runs of commits between scans: once a burst of one commit
/// followed by a scan is on record, each such commit returns with the
/// thread caught up, so the scan after it meets nothing to file, and a
/// small batch is paced as a large one is. Every key reads as written
/// after each scan.
#[test]
fn a_syncing_commit_a_scan_follows_holds_for_its_filing() {
    let run = |name: &str, batch: u32| -> (u32, u32) {
        let d = dir(name);
        let mut db = Db::create(
            &d,
            Options {
                upkeep: supdb::Upkeep::Background(1),
                zpages: supdb::ZPages::Off,
                partition_bytes: Some(256 << 10),
                seal_max_pct: 0,
                ..common::options()
            },
        )
        .unwrap();
        assert!(matches!(db.options().sync, supdb::SyncPolicy::Always));
        let keys = 10_000u32;
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        let mut want: HashMap<u32, String> = HashMap::new();
        for k in 0..keys {
            db.append(&key(k), b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        let check = |db: &Reader, want: &HashMap<u32, String>, when: &str| {
            let mut seen = 0u32;
            db.scan(
                &key(0),
                keys as usize,
                kv(&mut |k, v| {
                    let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                    let expect = want.get(&kn).map_or("0", |s| s.as_str());
                    assert_eq!(
                        std::str::from_utf8(v).unwrap(),
                        expect,
                        "{name}: key {kn} {when}"
                    );
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, keys, "{name}: every key {when}");
        };
        check(&db, &want, "before the bursts");
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let (mut caught_up, mut behind_any) = (0u32, 0u32);
        for round in 0..6u32 {
            for _ in 0..batch {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                db.put(&key(k), format!("b{round}").as_bytes());
                want.insert(k, format!("b{round}"));
            }
            db.commit().unwrap();
            // The first burst has no run on record; from the second on, a
            // burst of one commit has one.
            if round > 0 {
                if db.upkeep_behind_writes() == 0 {
                    caught_up += 1;
                } else {
                    behind_any += 1;
                }
            }
            check(&db, &want, &format!("after burst {round}"));
        }
        db.settle().unwrap();
        (caught_up, behind_any)
    };
    assert_eq!(run("pace-model-large", 1000), (5, 0), "held, large batches");
    assert_eq!(run("pace-model-small", 100), (5, 0), "held, small batches");
}

/// A syncing commit lends every batch to the upkeep thread, which files
/// it through the fsync; with `Options::upkeep_pace_syncs_bp` a burst's
/// batch near reads is paced as well while the store is in core, as this
/// one is: after every such commit the thread
/// trails by at most the share of the store's keys, every commit of the
/// burst held for that, and every key reads as written through the
/// writer and through a handle. Off, the commits lend unpaced and hold
/// for nothing. In core is every gate but the compact form's: the burst
/// holds at the census's gate as at the raw form's, and at the compact
/// form's holds for nothing. The gate
/// is set by hand, the controller off so that nothing moves it.
#[test]
fn a_syncing_commits_burst_batches_are_paced_behind_the_thread() {
    // Batches of a thousand over twenty thousand keys, paced within a
    // tenth of the store: two thousand writes, two batches.
    let run = |name: &str, bp: usize, gate: u8| {
        let d = dir(name);
        let mut db = Db::create(
            &d,
            Options {
                upkeep: supdb::Upkeep::Background(1),
                upkeep_pace_syncs_bp: bp,
                zpages: supdb::ZPages::Off,
                partition_bytes: Some(256 << 10),
                seal_max_pct: 0,
                ..common::options()
            },
        )
        .unwrap();
        assert!(
            matches!(db.options().sync, supdb::SyncPolicy::Always),
            "the commits sync: {:?}",
            db.options().sync
        );
        let keys = 20_000u32;
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        let mut want: HashMap<u32, String> = HashMap::new();
        for k in 0..keys {
            db.append(&key(k), b"0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(db.levels().0 > 0, "partitions for the forms to hang on");
        let check = |db: &Reader, want: &HashMap<u32, String>, when: &str| {
            let mut seen = 0u32;
            db.scan(
                &key(0),
                keys as usize,
                kv(&mut |k, v| {
                    let kn: u32 = std::str::from_utf8(&k[4..]).unwrap().parse().unwrap();
                    let expect = want.get(&kn).map_or("0", |s| s.as_str());
                    assert_eq!(std::str::from_utf8(v).unwrap(), expect, "key {kn} {when}");
                    seen += 1;
                }),
            )
            .unwrap();
            assert_eq!(seen, keys, "every key {when}");
        };
        // Reads around: a scan over the store.
        check(&db, &want, "before the burst");
        db.zgate_set(gate);
        let paced = bp > 0 && gate != 2;
        let before = db.upkeep_counts();
        let share = keys as u64 * bp as u64 / 10_000;
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        for round in 0..8u32 {
            for _ in 0..1000 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % keys as u64) as u32;
                db.put(&key(k), format!("b{round}").as_bytes());
                want.insert(k, format!("b{round}"));
            }
            db.commit().unwrap();
            if paced {
                let behind = db.upkeep_behind_writes();
                assert!(
                    behind <= share.max(1000),
                    "commit {round}: the thread trails by at most the share {share}, not {behind}"
                );
            }
        }
        // The thread filed what it was lent. A commit that held has
        // waited for its passes; one that lent and held for nothing has
        // waited for none, and a thread off its core through the burst
        // has not made one yet: its pass is waited for, by its count.
        wait_for("the thread's pass over the lent batches", || {
            db.upkeep_counts()[0] > before[0]
        });
        let holds = db.upkeep_counts()[4] - before[4];
        db.zgate_set(0);
        db.settle().unwrap();
        check(&db, &want, "after the burst");
        let h = db.reader().unwrap();
        check(&h, &want, "through a handle after the burst");
        holds
    };
    for (name, bp, gate, want_holds) in [
        ("paced-sync-burst", 1000, 0u8, 8u64),
        ("paced-sync-burst-census", 1000, 1, 8),
        ("paced-sync-burst-compact", 1000, 2, 0),
        ("unpaced-sync-burst", 0, 0, 0),
    ] {
        let holds = run(name, bp, gate);
        assert_eq!(
            holds, want_holds,
            "{name}: gate {gate}: the commits that held for the thread"
        );
    }
}

/// Out of core, a scan that starts in a block the writer holds a form for
/// counts as a reuse under `Options::scan_forms_off_counts_built`: the
/// forms are given up because a build is repaid only where a later scan
/// walks the block again, and a built form costs no build. A store with an
/// update in every block has every block formed by scans in core; then,
/// with the gate set to the compact form's by hand, uniform starts that no
/// recent scan started in keep the forms with the option and give them up
/// without it; a store with an update in a few blocks has the rest marked
/// clean, which is no build, and gives the forms up with the option too.
/// Every scan answers as the model in each.
#[test]
fn a_form_built_already_is_a_reuse_for_the_forms_off_rule() {
    // An update every sixteenth key forms every block; every two
    // thousandth leaves most blocks clean, and a clean mark is no build.
    for (counts, step) in [(true, 16u32), (false, 16), (true, 2_000)] {
        let kept = counts && step == 16;
        let d = dir(&format!("forms-off-built-{counts}-{step}"));
        let mut db = Db::create(
            &d,
            Options {
                scan_forms_off_unreused: true,
                scan_forms_off_counts_built: counts,
                scan_forms_off_window: 32,
                scan_forms_off_ghost_bits: 6,
                zpages: supdb::ZPages::Off,
                partition_bytes: Some(256 << 10),
                ..common::options()
            },
        )
        .unwrap();
        let keys = 100_000u32;
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        let mut want: BTreeMap<Vec<u8>, String> = BTreeMap::new();
        for k in 0..keys {
            db.append(&key(k), b"0");
            want.insert(key(k), "0".into());
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(db.levels().0 > 1, "partitions for the forms to hang on");
        // An update in every block, and scans in core over the whole store,
        // so that every block has a form.
        for k in (0..keys).step_by(step as usize) {
            db.put(&key(k), b"1");
            want.insert(key(k), "1".into());
        }
        db.commit().unwrap();
        let check = |r: &Reader, want: &BTreeMap<Vec<u8>, String>, start: u32, n: usize| {
            let mut got: Vec<(Vec<u8>, String)> = Vec::new();
            r.scan(
                &key(start),
                n,
                kv(&mut |k, v| {
                    got.push((k.to_vec(), std::str::from_utf8(v).unwrap().to_string()));
                }),
            )
            .unwrap();
            let expect: Vec<(Vec<u8>, String)> = want
                .range(key(start)..)
                .take(n)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            assert_eq!(got, expect, "counts {counts}: scan from {start}");
        };
        let mut start = 0u32;
        while start < keys {
            check(&db, &want, start, 2_000);
            start += 2_000;
        }
        let formed = db.block_cache_size().0;
        assert!(
            step != 16 || formed > 1_000,
            "counts {counts}: every block formed: {formed}"
        );
        assert_eq!(db.forms_off_counts(), [0, 0, 0], "counts {counts}: in core");
        // Out of core, starts uniform over the store's blocks in a table of
        // 64 slots: no recent start recurs, every start's block is formed.
        db.zgate_set(2);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..256 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            check(&db, &want, (x % keys as u64) as u32, 20);
        }
        let c = db.forms_off_counts();
        if kept {
            assert_eq!(c[0], 0, "the built forms kept: {c:?}");
            assert!(
                db.block_cache_size().0 >= formed,
                "counts {counts}: no form dropped"
            );
        } else {
            assert!(
                c[0] >= 1 && c[2] > 0,
                "counts {counts} step {step}: the forms given up: {c:?}"
            );
            assert_eq!(db.block_cache_size().0, 0, "no form kept while off");
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Out of core -- the gate set to the compact form's by hand, the
/// controller off -- a writer whose scans start in blocks no recent scan
/// started in gives its forms up and takes the merge path
/// (`Options::scan_forms_off_unreused`), and its commits build no form
/// meanwhile; scans that come back to one block take the forms back, and
/// the block path builds again; a handle the caller claims takes them back
/// at the writer's next commit, and the writer keeps them while the handle
/// lives; back in core they are taken back at the next scan. Every scan
/// answers as the model through every switch, with writes committed
/// between the scans, through the writer and through a handle.
#[test]
fn scans_that_meet_their_blocks_once_out_of_core_keep_no_forms() {
    let d = dir("forms-off-unreused");
    let mut db = Db::create(
        &d,
        Options {
            scan_forms_off_unreused: true,
            scan_forms_off_window: 32,
            scan_forms_off_ghost_bits: 6,
            zpages: supdb::ZPages::Off,
            partition_bytes: Some(256 << 10),
            ..common::options()
        },
    )
    .unwrap();
    let keys = 100_000u32;
    let key = |k: u32| format!("key-{k:06}").into_bytes();
    let mut want: BTreeMap<Vec<u8>, String> = BTreeMap::new();
    for k in 0..keys {
        db.append(&key(k), b"0");
        want.insert(key(k), "0".into());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert!(db.levels().0 > 1, "partitions for the forms to hang on");
    let check = |r: &Reader, want: &BTreeMap<Vec<u8>, String>, start: u32, when: &str| {
        let mut got: Vec<(Vec<u8>, String)> = Vec::new();
        r.scan(
            &key(start),
            20,
            kv(&mut |k, v| {
                got.push((k.to_vec(), std::str::from_utf8(v).unwrap().to_string()));
            }),
        )
        .unwrap();
        let expect: Vec<(Vec<u8>, String)> = want
            .range(key(start)..)
            .take(20)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert_eq!(got, expect, "scan from {start} {when}");
    };
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let mut round = 0u32;
    // Half of a round's writes are updates anywhere, half new keys among
    // the hot starts below, where the scans after a switch read them.
    let mut write =
        |db: &mut Db, want: &mut BTreeMap<Vec<u8>, String>, next: &mut dyn FnMut() -> u64| {
            round += 1;
            for i in 0..50 {
                let k = if i % 2 == 0 {
                    key((next() % keys as u64) as u32)
                } else {
                    let mut k = key(2_000 + (next() % 40) as u32);
                    k.extend_from_slice(format!("-{round}-{i}").as_bytes());
                    k
                };
                db.put(&k, format!("w{round}").as_bytes());
                want.insert(k, format!("w{round}"));
            }
            db.commit().unwrap();
        };
    // In core first: the forms are kept.
    for i in 0..64 {
        check(&db, &want, (next() % keys as u64) as u32, "in core");
        if i % 8 == 0 {
            write(&mut db, &mut want, &mut next);
        }
    }
    assert_eq!(
        db.forms_off_counts(),
        [0, 0, 0],
        "in core nothing is given up"
    );
    // Out of core, starts uniform over 1,500 blocks in a table of 64 slots.
    db.zgate_set(2);
    for i in 0..256 {
        check(
            &db,
            &want,
            (next() % keys as u64) as u32,
            "uniform out of core",
        );
        if i % 8 == 0 {
            write(&mut db, &mut want, &mut next);
        }
    }
    let c = db.forms_off_counts();
    assert!(c[0] >= 1 && c[2] > 0, "the forms given up: {c:?}");
    // While they are off, commits build nothing and the scans keep none.
    for _ in 0..4 {
        write(&mut db, &mut want, &mut next);
        check(&db, &want, (next() % keys as u64) as u32, "forms off");
    }
    assert_eq!(db.block_cache_size().0, 0, "no form kept while off");
    // A handle claimed: the writer's next commit takes the forms back, and
    // neither the writer nor the handle gives them up while it lives.
    let h = db.reader().unwrap();
    let before = db.forms_off_counts();
    write(&mut db, &mut want, &mut next);
    let after = db.forms_off_counts();
    assert_eq!(
        after[1],
        before[1] + 1,
        "taken back for the handle: {after:?}"
    );
    for i in 0..128 {
        check(
            &db,
            &want,
            (next() % keys as u64) as u32,
            "a handle live, the writer",
        );
        check(
            &h,
            &want,
            (next() % keys as u64) as u32,
            "a handle live, the handle",
        );
        if i % 8 == 0 {
            write(&mut db, &mut want, &mut next);
        }
    }
    assert_eq!(
        db.forms_off_counts(),
        after,
        "nothing given up while it lives"
    );
    drop(h);
    for i in 0..256 {
        check(
            &db,
            &want,
            (next() % keys as u64) as u32,
            "uniform, the handle gone",
        );
        if i % 8 == 0 {
            write(&mut db, &mut want, &mut next);
        }
    }
    assert!(
        db.forms_off_counts()[0] > after[0],
        "given up again with no handle"
    );
    // Scans back in one block: the forms taken back, the block path again.
    let before = db.forms_off_counts();
    for i in 0..128 {
        check(&db, &want, 2_000 + (next() % 30) as u32, "hot out of core");
        if i % 8 == 0 {
            write(&mut db, &mut want, &mut next);
        }
    }
    let after = db.forms_off_counts();
    assert!(
        after[1] > before[1],
        "the forms taken back: {before:?} {after:?}"
    );
    let merged = after[2];
    for _ in 0..16 {
        check(&db, &want, 2_000 + (next() % 30) as u32, "hot, forms on");
    }
    assert_eq!(
        db.forms_off_counts()[2],
        merged,
        "the block path serves them"
    );
    assert!(db.block_cache_size().0 > 0, "forms built again");
    // Off once more, then back in core: taken back at the next scan.
    for i in 0..256 {
        check(&db, &want, (next() % keys as u64) as u32, "uniform again");
        if i % 8 == 0 {
            write(&mut db, &mut want, &mut next);
        }
    }
    let off = db.forms_off_counts();
    assert!(off[0] >= 2, "given up again: {off:?}");
    db.zgate_set(0);
    check(&db, &want, (next() % keys as u64) as u32, "back in core");
    let back = db.forms_off_counts();
    assert!(back[1] > off[1], "taken back in core: {off:?} {back:?}");
    for i in 0..32 {
        check(&db, &want, (next() % keys as u64) as u32, "in core again");
        if i % 8 == 0 {
            write(&mut db, &mut want, &mut next);
        }
    }
    assert_eq!(db.forms_off_counts()[2], back[2], "no scan merged in core");
    db.settle().unwrap();
    let h = db.reader().unwrap();
    for start in (0..keys).step_by(997) {
        check(&db, &want, start, "after the settle");
        check(&h, &want, start, "through a handle after the settle");
    }
}

/// With the writer's forms given up for the merge path the commit's
/// maintenance keeps nothing, and the first scan after a burst reads the
/// burst's log and builds the snapshot of its keys itself: with the upkeep
/// inline, where a commit's maintenance is done at its return, the scan
/// after a burst of twenty thousand new keys builds a snapshot or carries
/// one forward. Every scan answers as the model.
#[test]
fn a_burst_with_the_forms_off_leaves_its_snapshot_to_the_scan_after() {
    {
        let case = "scan-inline";
        let upkeep = supdb::Upkeep::Inline;
        let d = dir(&format!("forms-off-snap-{case}"));
        let mut db = Db::create(
            &d,
            Options {
                scan_forms_off_unreused: true,
                scan_forms_off_window: 32,
                scan_forms_off_ghost_bits: 6,
                // The reading stands through the small commits below.
                scan_forms_off_stale_writes: 0,
                zpages: supdb::ZPages::Off,
                partition_bytes: Some(256 << 10),
                seal_bytes: 2 << 20,
                upkeep,
                ..common::options()
            },
        )
        .unwrap();
        let keys = 100_000u32;
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        let mut want: BTreeMap<Vec<u8>, String> = BTreeMap::new();
        for k in 0..keys {
            db.append(&key(k), b"0");
            want.insert(key(k), "0".into());
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(db.levels().0 > 1, "{case}: partitions for the forms");
        let check = |r: &Reader, want: &BTreeMap<Vec<u8>, String>, start: u32, when: &str| {
            let mut got: Vec<(Vec<u8>, String)> = Vec::new();
            r.scan(
                &key(start),
                20,
                kv(&mut |k, v| {
                    got.push((k.to_vec(), std::str::from_utf8(v).unwrap().to_string()));
                }),
            )
            .unwrap();
            let expect: Vec<(Vec<u8>, String)> = want
                .range(key(start)..)
                .take(20)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            assert_eq!(got, expect, "{case}: scan from {start} {when}");
        };
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut round = 0u32;
        // A commit of `n` writes: half updates anywhere, half new keys
        // anywhere, so that a burst of them creates keys the snapshot has
        // to take in.
        let mut write = |db: &mut Db,
                         want: &mut BTreeMap<Vec<u8>, String>,
                         next: &mut dyn FnMut() -> u64,
                         n: u32| {
            round += 1;
            for i in 0..n {
                let mut k = key((next() % keys as u64) as u32);
                if i % 2 == 1 {
                    k.extend_from_slice(format!("-{round}-{i}").as_bytes());
                }
                db.put(&k, format!("w{round}").as_bytes());
                want.insert(k, format!("w{round}"));
            }
            db.commit().unwrap();
        };
        // In core the forms are kept and the block path keeps its own
        // snapshot: the option keeps nothing.
        for i in 0..64 {
            check(&db, &want, (next() % keys as u64) as u32, "in core");
            if i % 8 == 0 {
                write(&mut db, &mut want, &mut next, 50);
            }
        }
        db.settle().unwrap();
        assert_eq!(db.forms_off_counts(), [0, 0, 0], "{case}: in core");
        // Out of core, starts uniform: the forms given up.
        db.zgate_set(2);
        for i in 0..256 {
            check(&db, &want, (next() % keys as u64) as u32, "uniform");
            if i % 8 == 0 {
                write(&mut db, &mut want, &mut next, 50);
            }
        }
        let c = db.forms_off_counts();
        assert!(c[0] > c[1], "{case}: the forms off: {c:?}");
        // The burst: forty commits of a thousand writes, five hundred new
        // keys each, and no scan between them.
        for _ in 0..40 {
            write(&mut db, &mut want, &mut next, 1000);
        }
        assert_eq!(db.forms_off_counts(), c, "{case}: off through the burst");
        // The first scan after the burst makes its snapshot.
        let made = |db: &Db| db.snapshot_builds() + db.snapshot_extends();
        let before = made(&db);
        check(&db, &want, (next() % keys as u64) as u32, "after the burst");
        let by_scan = made(&db) - before;
        assert!(by_scan >= 1, "{case}: the scan made its snapshot");
        for start in (0..keys).step_by(1009) {
            check(&db, &want, start, "after the burst, everywhere");
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The reading that gave the forms up is of the writer's last window of
/// scans, and it is stale once the writer has made
/// `Options::scan_forms_off_stale_writes` writes in a row in small commits
/// with no scan between them: the commit that crosses the line takes the
/// forms back, the commits after it file their writes, and the next scan is
/// the block path's. A scan between the commits starts the count again,
/// since the regime decides at every scan, and so does a burst's batch,
/// whose filing would be the writer's to pay; with the line at zero the
/// forms stay off until a scan, the shape before.
#[test]
fn forms_given_up_are_taken_back_by_a_stretch_of_small_commits_with_no_scan() {
    for (case, stale, upkeep) in [
        ("stale-inline", 150u32, supdb::Upkeep::Inline),
        ("stale-lent", 150, supdb::Upkeep::default()),
        ("kept", 0, supdb::Upkeep::Inline),
    ] {
        let d = dir(&format!("forms-off-{case}"));
        let mut db = Db::create(
            &d,
            Options {
                scan_forms_off_unreused: true,
                scan_forms_off_stale_writes: stale,
                scan_forms_off_window: 32,
                scan_forms_off_ghost_bits: 6,
                zpages: supdb::ZPages::Off,
                partition_bytes: Some(256 << 10),
                upkeep,
                ..common::options()
            },
        )
        .unwrap();
        let keys = 100_000u32;
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        let mut want: BTreeMap<Vec<u8>, String> = BTreeMap::new();
        for k in 0..keys {
            db.append(&key(k), b"0");
            want.insert(key(k), "0".into());
        }
        db.commit().unwrap();
        db.flush().unwrap();
        assert!(
            db.levels().0 > 1,
            "{case}: partitions for the forms to hang on"
        );
        let check = |r: &Reader, want: &BTreeMap<Vec<u8>, String>, start: u32, when: &str| {
            let mut got: Vec<(Vec<u8>, String)> = Vec::new();
            r.scan(
                &key(start),
                20,
                kv(&mut |k, v| {
                    got.push((k.to_vec(), std::str::from_utf8(v).unwrap().to_string()));
                }),
            )
            .unwrap();
            let expect: Vec<(Vec<u8>, String)> = want
                .range(key(start)..)
                .take(20)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            assert_eq!(got, expect, "{case}: scan from {start} {when}");
        };
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut round = 0u32;
        // A commit of `n` writes: updates anywhere and new keys among the
        // starts the scans after the switch read.
        let mut write = |db: &mut Db,
                         want: &mut BTreeMap<Vec<u8>, String>,
                         next: &mut dyn FnMut() -> u64,
                         n: u32| {
            round += 1;
            for i in 0..n {
                let k = if i % 2 == 0 {
                    key((next() % keys as u64) as u32)
                } else {
                    let mut k = key(2_000 + (next() % 40) as u32);
                    k.extend_from_slice(format!("-{round}-{i}").as_bytes());
                    k
                };
                db.put(&k, format!("w{round}").as_bytes());
                want.insert(k, format!("w{round}"));
            }
            db.commit().unwrap();
        };
        // Out of core, starts uniform over 1,500 blocks in a table of 64
        // slots: the forms given up.
        db.zgate_set(2);
        for i in 0..256 {
            check(&db, &want, (next() % keys as u64) as u32, "uniform");
            if i % 8 == 0 {
                write(&mut db, &mut want, &mut next, 50);
            }
        }
        let off = db.forms_off_counts();
        assert_eq!(off[0], off[1] + 1, "{case}: the forms given up: {off:?}");
        // A scan between the commits: the regime is deciding, and nothing
        // is stale however many writes the commits make.
        for _ in 0..6 {
            write(&mut db, &mut want, &mut next, 50);
            check(
                &db,
                &want,
                (next() % keys as u64) as u32,
                "off, a scan a commit",
            );
        }
        // A burst's batches with no scan between them leave the reading
        // standing, and a batch of one starts the small commits' count
        // again: a hundred writes on either side of it are short of the
        // line.
        for _ in 0..3 {
            write(&mut db, &mut want, &mut next, 300);
        }
        write(&mut db, &mut want, &mut next, 50);
        write(&mut db, &mut want, &mut next, 50);
        write(&mut db, &mut want, &mut next, 300);
        write(&mut db, &mut want, &mut next, 50);
        write(&mut db, &mut want, &mut next, 50);
        assert_eq!(
            (db.forms_off_stale_exits(), db.forms_off_counts()),
            (0, [off[0], off[1], db.forms_off_counts()[2]]),
            "{case}: nothing stale across scans or a burst's batches"
        );
        assert_eq!(db.block_cache_size().0, 0, "{case}: no form kept while off");
        let filed = db.settle_density()[1];
        // The third small commit in a row crosses the line.
        write(&mut db, &mut want, &mut next, 50);
        let now = db.forms_off_counts();
        if stale == 0 {
            assert_eq!(
                (db.forms_off_stale_exits(), now[1]),
                (0, off[1]),
                "{case}: kept off until a scan"
            );
        } else {
            assert_eq!(
                (db.forms_off_stale_exits(), now[1]),
                (1, off[1] + 1),
                "{case}: taken back at the commit that crossed the line"
            );
        }
        // The commits after it file their writes where the forms are back,
        // with no scan to ask for it; inline, where the commit's own fill
        // is the filing and the count is exact.
        for _ in 0..3 {
            write(&mut db, &mut want, &mut next, 50);
        }
        if matches!(upkeep, supdb::Upkeep::Inline) {
            let after = db.settle_density()[1];
            assert_eq!(
                after > filed,
                stale > 0,
                "{case}: keys filed at the commits, {filed} then {after}"
            );
        }
        assert_eq!(
            db.forms_off_stale_exits(),
            u64::from(stale > 0),
            "{case}: once, the forms being on"
        );
        // And the next scan is the block path's, where it was the merge
        // path's.
        let merged = db.forms_off_counts()[2];
        check(&db, &want, 2_010, "after the stretch");
        assert_eq!(
            db.forms_off_counts()[2] == merged,
            stale > 0,
            "{case}: the scan after the stretch"
        );
        // Every answer the model's, through the writer and a handle.
        db.settle().unwrap();
        let h = db.reader().unwrap();
        for start in (0..keys).step_by(997) {
            check(&db, &want, start, "after the settle");
            check(&h, &want, start, "through a handle after the settle");
        }
    }
}

/// The writes since the store's last scan are the live tables' logs, each
/// write counted once. A landing from the segment work publishes a new
/// generation over the live table it leaves alone, and counted by the
/// generation both counts -- the commit's hand-over's, which paces a
/// burst while scans are around, and the pass's, which files only then --
/// took the table's whole log again at the commit after every landing.
/// Over a full rewrite the count passed two stores' worth of writes with
/// one written: the burst's last commits were neither paced nor filed,
/// and the first scan after it settled them.
#[test]
fn the_writes_since_a_scan_are_counted_once_across_a_landing() {
    for (name, upkeep) in [
        ("inline", supdb::Upkeep::Inline),
        ("thread", supdb::Upkeep::Background(1)),
    ] {
        let d = dir(&format!("writes-once-{name}"));
        let mut db = Db::create(
            &d,
            Options {
                scan_block_cache: true,
                partition_bytes: Some(256 << 10),
                upkeep,
                ..common::options()
            },
        )
        .unwrap();
        let keys = 20_000u32;
        let key = |k: u32| format!("key-{k:08}").into_bytes();
        for k in 0..keys {
            db.append(&key(k), &[b'v'; 40]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        assert!(db.levels().0 >= 2, "partitions: {:?}", db.levels());
        // Rewrites of keys the store holds, in an order that is no run.
        let mut at = 7u32;
        let mut write = |db: &mut Db, n: u32| {
            for _ in 0..n {
                at = (at.wrapping_mul(7919).wrapping_add(13)) % keys;
                db.append(&key(at), &[b'w'; 40]);
            }
            db.commit().unwrap();
        };
        // A scan, and the commit after it, which both counts start from.
        let mut seen = 0usize;
        db.scan(&key(0), 50, kv(&mut |_, _| seen += 1)).unwrap();
        assert_eq!(seen, 50);
        write(&mut db, 10);
        let (hand0, pass0) = db.writes_since_scan();
        // A batch, the table frozen with its seal held before its landing,
        // a larger batch into the table after it, the landing -- a publish
        // over that live table -- and a batch more.
        let (a, b, c) = (300u32, 2_000u32, 300u32);
        write(&mut db, a);
        db.hold_seal_landing(true);
        db.seal().unwrap();
        write(&mut db, b);
        assert!(db.in_flight().0, "the seal is in flight, held");
        db.hold_seal_landing(false);
        db.settle().unwrap();
        write(&mut db, c);
        let (hand, pass) = db.writes_since_scan();
        let written = (a + b + c) as u64;
        assert!(
            pass - pass0 <= written,
            "{name}: the pass counted {} of {written} written",
            pass - pass0
        );
        if upkeep == supdb::Upkeep::Inline {
            // Every commit's own maintenance counts.
            assert_eq!(pass - pass0, written, "{name}: the pass's count");
        } else {
            // Every commit hands over, and its batch is its own.
            assert_eq!(hand - hand0, written, "{name}: the hand-over's count");
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Every file in a store's directory by name, with its bytes: what a
/// refused open leaves as it found it.
fn the_directory(d: &std::path::Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(d)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            (name, std::fs::read(e.path()).unwrap())
        })
        .collect()
}

/// A second open of a store while the first is alive is refused -- `create`
/// as much as `open` -- before it changes anything in the directory: an
/// orphan the open would sweep is still there after it. Each open takes the
/// lock through a description of its own, so a second open in one process
/// is refused as a second process's is. Once the first is closed, or
/// crashed, the store opens.
#[test]
fn a_second_open_of_a_store_is_refused_until_the_first_is_gone() {
    let d = dir("second-open");
    // The live store's own form files are built beside the test on a
    // thread of the store's, and would read as the refused open's writes.
    let opts = || supdb::Options {
        zpages: supdb::ZPages::Off,
        ..common::options()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    for i in 0..1000u32 {
        db.append(format!("k{i:05}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // Under the forced form (the stride group's `SUPDB_TEST_STRIDE`) a
    // partition's form file is built on demand on the segment work's
    // thread, and a build still writing its temp name between the two
    // listings below read as a refused open's change: every partition has
    // its file or its reason before the first.
    db.zpages_settle().unwrap();
    std::fs::write(d.join("seg-00000000000000ff.sup"), b"an orphan").unwrap();
    let before = the_directory(&d);
    // A second open meets the lock; a creation is refused before it, by the
    // store it finds, and takes no lock.
    for (what, e, kind, words) in [
        (
            "open",
            Db::open(&d, opts()).err(),
            std::io::ErrorKind::WouldBlock,
            "LOCK",
        ),
        (
            "create",
            Db::create(&d, opts()).err(),
            std::io::ErrorKind::AlreadyExists,
            "holds a store",
        ),
    ] {
        let e = e.unwrap_or_else(|| panic!("a second {what} of a live store"));
        assert_eq!(e.kind(), kind, "{what}: {e}");
        assert!(e.to_string().contains(words), "{what}: {e}");
    }
    assert_eq!(
        the_directory(&d),
        before,
        "a refused open changed the directory"
    );
    db.append(b"k99999", b"after");
    db.commit().unwrap();
    db.close().unwrap();
    let mut db = Db::open(&d, opts()).unwrap();
    assert_eq!(db.count(b"k00500").unwrap(), 1);
    assert_eq!(db.count(b"k99999").unwrap(), 1);
    assert!(
        !d.join("seg-00000000000000ff.sup").exists(),
        "the open that took the lock swept the orphan"
    );
    db.append(b"k99998", b"before the crash");
    db.commit().unwrap();
    db.crash();
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(db.count(b"k99998").unwrap(), 1, "a crashed store opens");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The directory read twice a third of a second apart, and held to be the
/// same both times: what a crashed store's directory is from the moment
/// the crash returns.
fn stands_still(d: &std::path::Path, what: &str) -> BTreeMap<String, Vec<u8>> {
    let lens = |m: &BTreeMap<String, Vec<u8>>| -> Vec<(String, usize)> {
        m.iter().map(|(n, b)| (n.clone(), b.len())).collect()
    };
    let a = the_directory(d);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let b = the_directory(d);
    assert_eq!(
        lens(&a),
        lens(&b),
        "{what}: the directory moved after the crash returned"
    );
    assert!(
        a == b,
        "{what}: a file's bytes changed after the crash returned"
    );
    a
}

/// The segment files among a directory's names.
fn sup_count(m: &BTreeMap<String, Vec<u8>>) -> usize {
    m.keys().filter(|n| n.ends_with(".sup")).count()
}

/// The options of the crash tests below: seals and merges where the test
/// asks for them, the keys through the memtable, and a first partitioning
/// at the second piece.
fn crash_opts() -> Options {
    Options {
        seal_bytes: 64 << 20,
        partition_bytes: Some(64 << 10),
        l0_trigger: 2,
        merge_parallel: 1,
        merge_parallel_quiet: 0,
        promote: false,
        merge_chains: false,
        direct_ingest: false,
        ..common::options()
    }
}

/// Every key of `n` put once, scrambled, and committed.
fn crash_batch(db: &mut Db, n: u32, tag: &str) {
    for i in 0..n {
        db.put(
            format!("key-{:05}", (i * 7919) % n).as_bytes(),
            format!("{tag:-<64}").as_bytes(),
        );
    }
    db.commit().unwrap();
}

/// A crashed store opened again reads every key's last put.
fn crash_reopens(d: &std::path::Path, n: u32, tag: &str) {
    let db = Db::open(d, crash_opts()).unwrap();
    let want = format!("{tag:-<64}").into_bytes();
    for i in (0..n).step_by(37) {
        let k = format!("key-{i:05}");
        let mut got = Vec::new();
        db.read_all(k.as_bytes(), vf(&mut |v: &[u8]| got.push(v.to_vec())))
            .unwrap();
        assert_eq!(got, vec![want.clone()], "{k} after the reopen");
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(d);
}

/// The tests' crash leaves nothing of the store moving in its directory
/// (`Db::crash`). It left every thread running: the segment work's went on
/// landing and retiring, and a seal or a merge in flight wrote its files
/// under whoever opened the store next. A seal let go as the crash is
/// called has run to its end when the crash returns -- its piece on disk,
/// named by no manifest the crash waited for -- and the directory then
/// stands as it is; a seal held stays held, its piece never written.
#[test]
fn a_seal_in_flight_at_a_crash_is_through_before_the_crash_returns() {
    let n = 3000u32;
    for held in [false, true] {
        let d = dir(if held {
            "crash-seal-held"
        } else {
            "crash-seal"
        });
        let mut db = Db::create(&d, common::files(crash_opts())).unwrap();
        crash_batch(&mut db, n, "a");
        let before = sup_count(&the_directory(&d));
        db.hold_seal_landing(true);
        db.seal().unwrap();
        if !held {
            db.hold_seal_landing(false);
        }
        db.crash();
        let left = stands_still(&d, "a seal in flight");
        assert_eq!(
            sup_count(&left) > before,
            !held,
            "held {held}: the seal's piece, {:?}",
            left.keys().collect::<Vec<_>>()
        );
        crash_reopens(&d, n, "a");
    }
}

/// And a merge: one held before it reads anything is in flight for as long
/// as the test says, and let go as the crash is called it has written its
/// outputs when the crash returns, with nobody to land them, whether or
/// not a hold stands before its landing, and whether or not the planner
/// is waiting to join it there (`Db::plan_joins_merge`); held at its
/// start, it writes none, and the crash does not wait for it.
#[test]
fn a_merge_in_flight_at_a_crash_is_through_before_the_crash_returns() {
    let n = 3000u32;
    for (name, held, landing, joined) in [
        ("crash-merge", false, false, false),
        ("crash-merge-held", true, false, false),
        ("crash-merge-landing", false, true, false),
        ("crash-merge-joined", false, true, true),
    ] {
        let d = dir(name);
        let mut db = Db::create(&d, common::files(crash_opts())).unwrap();
        db.hold_merge_start(true);
        db.hold_merge_landing(landing);
        for tag in ["a", "b"] {
            crash_batch(&mut db, n, tag);
            db.seal().unwrap();
        }
        wait_for("the first partitioning, held at its start", || {
            db.merges_in_flight() == 1
        });
        // The pieces durable, so that the segments written after this
        // are the merge's alone.
        wait_for("the seals durable", || !db.in_flight().0);
        let before = sup_count(&the_directory(&d));
        if !held {
            db.hold_merge_start(false);
        }
        // A third piece, whose landing plans a merge beside the one held
        // at its landing and waits to join it first.
        if joined {
            crash_batch(&mut db, n, "c");
            db.plan_joins_merge(true);
            db.seal().unwrap();
            wait_for("the planner's join", || db.merge_plan_joining());
        }
        db.crash();
        let left = stands_still(&d, name);
        assert_eq!(
            sup_count(&left) > before,
            !held,
            "{name}: the merge's outputs, {:?}",
            left.keys().collect::<Vec<_>>()
        );
        crash_reopens(&d, n, if joined { "c" } else { "b" });
    }
}

/// And the two threads that wait under a hold of their own: the segment
/// work's, held between a landing's state and its swap, and the upkeep
/// thread, held before its pass. A crash that finds either parked leaves
/// it parked for good and returns, the landing never published and the
/// pass never run, and the store opens again on what its log holds.
#[test]
fn a_thread_parked_under_a_hold_at_a_crash_stays_parked() {
    let n = 3000u32;
    // The landing's swap.
    let d = dir("crash-swap-held");
    let mut db = Db::create(&d, crash_opts()).unwrap();
    crash_batch(&mut db, n, "a");
    db.hold_landing_swap(true);
    db.seal().unwrap();
    wait_for("the landing at its swap", || db.landing_holding());
    db.crash();
    stands_still(&d, "a landing held at its swap");
    crash_reopens(&d, n, "a");
    // The upkeep thread's pass: a scan first, so that a commit's batch is
    // one the thread is lent.
    let d = dir("crash-upkeep-held");
    let mut db = Db::create(
        &d,
        Options {
            upkeep: supdb::Upkeep::Background(1),
            ..crash_opts()
        },
    )
    .unwrap();
    crash_batch(&mut db, n, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    let mut seen = 0;
    db.scan(b"", 100, kv(&mut |_, _| seen += 1)).unwrap();
    assert!(seen > 0);
    db.hold_upkeep_pass(true);
    crash_batch(&mut db, n, "b");
    wait_for("the upkeep thread at its hold", || db.upkeep_holding());
    db.crash();
    stands_still(&d, "an upkeep pass held");
    crash_reopens(&d, n, "b");
}

/// The upkeep thread reads the store's files through their mappings, and a
/// test may cut one back the moment its crash returns: a pass let go as
/// the crash is called has ended when the crash returns, and none ends
/// after. The segment work is the writer's own here, so that the pass is
/// all the crash has to wait for, and the passes are read through a handle,
/// which a crashed store still answers.
#[test]
fn an_upkeep_pass_in_flight_at_a_crash_is_through_before_the_crash_returns() {
    let n = 3000u32;
    let d = dir("crash-upkeep");
    let opts = || Options {
        upkeep: supdb::Upkeep::Background(1),
        publish_in_background: false,
        ..crash_opts()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    crash_batch(&mut db, n, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    let mut seen = 0;
    db.scan(b"", 100, kv(&mut |_, _| seen += 1)).unwrap();
    assert!(seen > 0);
    let r = db.reader().unwrap();
    db.hold_upkeep_pass(true);
    crash_batch(&mut db, n, "b");
    wait_for("the upkeep thread at its hold", || db.upkeep_holding());
    let before = r.upkeep_passes_ended();
    db.hold_upkeep_pass(false);
    db.crash();
    let at = r.upkeep_passes_ended();
    assert_eq!(
        at,
        before + 1,
        "the pass let go at the crash, ended when the crash returned"
    );
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(r.upkeep_passes_ended(), at, "a pass after the crash");
    drop(r);
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(db.count(b"key-00037").unwrap(), 1);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// And the segment work's own thread, which a flush is answered ahead of:
/// the slot's sync, the log's retirement and whatever it starts next were
/// its to do after the crash had returned. A store crashed straight after
/// its flush stands still.
#[test]
fn the_segment_work_ends_with_a_crash_straight_after_a_flush() {
    let n = 3000u32;
    for round in 0..8 {
        let d = dir("crash-flush");
        let mut db = Db::create(&d, crash_opts()).unwrap();
        crash_batch(&mut db, n, "a");
        db.flush().unwrap();
        crash_batch(&mut db, n, "b");
        db.flush().unwrap();
        db.crash();
        stands_still(&d, &format!("round {round}: a crash after a flush"));
        crash_reopens(&d, n, "b");
    }
}

/// The same refusal from another process: this test binary run again on
/// this one test, with the store's path in `SUPDB_LOCK_PROBE`, opens the
/// store and says through its exit code what it got. Refused while the
/// first process holds the store, opened once it has let go.
#[test]
fn a_store_open_in_one_process_is_refused_to_another() {
    const PROBE: &str = "SUPDB_LOCK_PROBE";
    const TEST: &str = "a_store_open_in_one_process_is_refused_to_another";
    if let Some(p) = std::env::var_os(PROBE) {
        let code = match Db::open(std::path::Path::new(&p), common::options()) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => 3,
            Err(_) => 4,
            Ok(_) => 5,
        };
        std::process::exit(code);
    }
    let d = dir("lock-process");
    let probe = |d: &std::path::Path| {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--test-threads", "1", "--nocapture"])
            .env(PROBE, d)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let mut db = Db::create(&d, common::options()).unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    let (code, err) = probe(&d);
    assert_eq!(
        code,
        Some(3),
        "another process's open of a live store: {err}"
    );
    db.close().unwrap();
    let (code, err) = probe(&d);
    assert_eq!(
        code,
        Some(5),
        "another process's open once the first closed: {err}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// A walk of a source's keys against a partition's block boundaries places
/// a boundary by its head where the head is not the whole of its key, and
/// reads the boundary's record only on a tie (`Options::bounds_by_heads`):
/// the bounds are the vector the walk that reads every record makes, and
/// every scan answers the model.
///
/// The keys run in groups of three that share everything a head covers and
/// differ in their last byte, so a block's boundary -- every sixty-fourth
/// rank, the first, the second or the third of its group by turns -- has
/// neighbours on either side inside its head's bracket. The piece over the
/// partitions writes a quarter of the groups whole again, the boundary's
/// own key and the keys beside it under one head, and puts three new keys
/// into another quarter, below the group, inside it and above it; the rest
/// it leaves, and those boundaries no key of the piece ties with. So the
/// walk meets a boundary with a source key below it under its head, one
/// equal to it, one above it, and none, and a walk that took any tie for
/// the head's verdict would put a key in the block beside its own. A
/// table of unsealed keys of the same kinds is walked the same way
/// (`BuildCtx::snap_bounds`), and held by the scans.
///
/// Near reads the landing walks the bounds, through the raw form's records
/// (`bound_pieces_of`); far from them a handle's tables do, through the
/// reader's (`BuildCtx::table_bounds`). Both are run.
#[test]
fn a_bounds_walk_places_a_boundary_by_its_head_and_reads_its_record_only_on_a_tie() {
    const TAILS: [&str; 3] = ["tail-of-a-key-a", "tail-of-a-key-c", "tail-of-a-key-e"];
    const NEW: [&str; 3] = ["tail-of-a-key-0", "tail-of-a-key-b", "tail-of-a-key-z"];
    let groups = 10_000u32;
    let key = |g: u32, tail: &str| format!("{g:07}/{tail}").into_bytes();
    let all = |r: &Reader| {
        let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        r.scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
        got
    };
    for near in [true, false] {
        let mut bounds: Vec<Vec<(usize, usize, Vec<u32>)>> = Vec::new();
        let mut counts: Vec<(u64, u64)> = Vec::new();
        for on in [true, false] {
            let d = dir(&format!("bounds-by-heads-{near}-{on}"));
            let mut db = Db::create(
                &d,
                Options {
                    zpages: supdb::ZPages::Off,
                    partition_bytes: Some(64 << 10),
                    // One seal's pieces stand until the test is done.
                    seal_bytes: 1 << 30,
                    l0_trigger: 1 << 20,
                    scan_block_cache: true,
                    bounds_by_heads: on,
                    // The commit's fill on the writer's thread: lent to the
                    // upkeep thread, the fill's walk of the burst's snapshot
                    // raced the seal's freeze, and a store whose seal came
                    // first walked once where the other walked twice.
                    upkeep: supdb::Upkeep::Inline,
                    ..common::options()
                },
            )
            .unwrap();
            let mut want: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
            for g in 0..groups {
                for t in TAILS {
                    db.append(&key(g, t), b"loaded");
                    want.insert(key(g, t), b"loaded".to_vec());
                }
                if g % 500 == 499 {
                    db.commit().unwrap();
                }
            }
            db.commit().unwrap();
            db.flush().unwrap();
            assert!(db.levels().0 > 4, "partitions: {:?}", db.levels());
            if near {
                // A scan, so the seal after it lands near reads.
                let mut n = 0;
                db.scan(b"", 5, kv(&mut |_, _| n += 1)).unwrap();
                assert_eq!(n, 5);
            }
            let write = |db: &mut Db, want: &mut BTreeMap<Vec<u8>, Vec<u8>>, round: u32| {
                let v = format!("round-{round}").into_bytes();
                for g in 0..groups {
                    match (g + round) % 4 {
                        0 => {
                            for t in TAILS {
                                db.put(&key(g, t), &v);
                                want.insert(key(g, t), v.clone());
                            }
                        }
                        2 => {
                            for t in NEW {
                                db.put(&key(g, t), &v);
                                want.insert(key(g, t), v.clone());
                            }
                        }
                        _ => {}
                    }
                }
                db.commit().unwrap();
            };
            write(&mut db, &mut want, 0);
            // Taken after the commit's fill of the burst's snapshot: whether
            // a commit fills is the fills' room's to say, read off the
            // group's refaults (`SettleRoom`), so
            // one store's commit may walk the snapshot where the other's
            // does not, and the walks held below are the ones after it.
            let before = db.zpage_counts();
            db.seal().unwrap();
            db.settle().unwrap();
            assert!(db.levels().1 > 0, "a piece stands");
            let landed = db.zpage_counts();
            assert_eq!(
                landed.land_bound_walks > before.land_bound_walks,
                near,
                "the landing walks the bounds near reads and not far from them: {landed:?}"
            );
            let h = db.reader().unwrap();
            let expect: Vec<(Vec<u8>, Vec<u8>)> =
                want.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            assert!(all(&h) == expect, "a handle over the piece, {near} {on}");
            assert!(all(&db) == expect, "the writer over the piece, {near} {on}");
            // The walks since the burst was filed: the landing's near reads,
            // the handle's table far from them, and nothing else.
            let c = db.zpage_counts();
            let c = (
                c.bounds_by_head - before.bounds_by_head,
                c.bounds_records - before.bounds_records,
            );
            if on {
                assert!(
                    c.0 > 0 && c.1 > 0,
                    "boundaries placed by the head, and records read on ties: {c:?}"
                );
                // A quarter of the groups written again and a quarter
                // written into: about half the boundaries tie, and by no
                // count all of them.
                assert!(c.1 < 3 * c.0 && c.0 < 3 * c.1, "{c:?}");
            } else {
                assert!(
                    c.0 == 0 && c.1 > 0,
                    "every boundary a record with the option off: {c:?}"
                );
            }
            counts.push(c);
            let mut b = h.piece_bounds();
            b.sort();
            assert!(
                b.len() > 4 && b.iter().all(|(_, _, at)| at.len() > 2),
                "bounds for every partition the piece meets: {}",
                b.len()
            );
            bounds.push(b);
            // Unsealed keys of the same kinds over the piece: the snapshot's
            // walk against the same boundaries.
            write(&mut db, &mut want, 1);
            let expect: Vec<(Vec<u8>, Vec<u8>)> =
                want.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            assert!(all(&h) == expect, "a handle over the unsealed, {near} {on}");
            assert!(
                all(&db) == expect,
                "the writer over the unsealed, {near} {on}"
            );
            // And from every third boundary's neighbourhood, short windows.
            for g in (0..groups).step_by(211) {
                for t in [TAILS[0], NEW[1], TAILS[2]] {
                    let from = key(g, t);
                    let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
                    h.scan(
                        &from,
                        70,
                        kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
                    )
                    .unwrap();
                    let expect: Vec<(Vec<u8>, Vec<u8>)> = want
                        .range(from.clone()..)
                        .take(70)
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    assert!(got == expect, "a window from group {g} {t}, {near} {on}");
                }
            }
            drop(h);
            db.close().unwrap();
            let _ = std::fs::remove_dir_all(&d);
        }
        assert!(
            bounds[0] == bounds[1],
            "the bounds by the heads are the bounds by the records, near {near}"
        );
        // One store walked twice: what the heads placed and the ties read
        // are together the records the other walk read.
        assert_eq!(
            counts[0].0 + counts[0].1,
            counts[1].1,
            "the two walks' boundaries, near {near}: {counts:?}"
        );
    }
}

/// A landing near reads walks its pieces' bounds before it publishes, for
/// the tables that will read them, and leaves them where no table stands to
/// (`Options::land_bounds_read`): while the writer has given its block
/// forms up (`scan_forms_off_unreused`) and no handle is live. A handle
/// claimed after such a landing walks what its tables need and answers the
/// model, and a landing beside a live handle walks them as before. Off,
/// every landing near reads walks them, the writer's forms given up or
/// not.
#[test]
fn a_landing_leaves_its_pieces_bounds_where_no_table_stands_to_read_them() {
    for on in [true, false] {
        let d = dir(&format!("land-bounds-read-{on}"));
        let mut db = Db::create(
            &d,
            Options {
                scan_forms_off_unreused: true,
                scan_forms_off_window: 32,
                scan_forms_off_ghost_bits: 6,
                zpages: supdb::ZPages::Off,
                partition_bytes: Some(256 << 10),
                seal_bytes: 1 << 30,
                l0_trigger: 1 << 20,
                scan_block_cache: true,
                land_bounds_read: on,
                ..common::options()
            },
        )
        .unwrap();
        let keys = 100_000u32;
        let key = |k: u32| format!("key-{k:06}").into_bytes();
        let mut want: BTreeMap<Vec<u8>, String> = BTreeMap::new();
        for k in 0..keys {
            db.append(&key(k), b"0");
            want.insert(key(k), "0".into());
        }
        db.commit().unwrap();
        db.flush().unwrap();
        let parts = db.levels().0;
        assert!(parts > 1, "partitions for the forms to hang on");
        let check = |r: &Reader, want: &BTreeMap<Vec<u8>, String>, start: u32, when: &str| {
            let mut got: Vec<(Vec<u8>, String)> = Vec::new();
            r.scan(
                &key(start),
                20,
                kv(&mut |k, v| {
                    got.push((k.to_vec(), std::str::from_utf8(v).unwrap().to_string()));
                }),
            )
            .unwrap();
            let expect: Vec<(Vec<u8>, String)> = want
                .range(key(start)..)
                .take(20)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            assert_eq!(got, expect, "scan from {start} {when}, {on}");
        };
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        // A piece's worth of updates over every partition.
        let write = |db: &mut Db, want: &mut BTreeMap<Vec<u8>, String>, round: u32| {
            for k in (round % 7..keys).step_by(7) {
                db.put(&key(k), format!("w{round}").as_bytes());
                want.insert(key(k), format!("w{round}"));
            }
            db.commit().unwrap();
        };
        // In core the writer keeps its forms, and a landing near its
        // scans walks the bounds its tables read, handle or none.
        check(&db, &want, 0, "in core");
        let before = db.zpage_counts();
        write(&mut db, &mut want, 0);
        db.seal().unwrap();
        db.settle().unwrap();
        assert_eq!(db.levels().1, parts, "a piece over every partition");
        let after = db.zpage_counts();
        assert_eq!(
            (
                after.land_bound_walks - before.land_bound_walks,
                after.land_bounds_left - before.land_bounds_left
            ),
            (parts as u64, 0),
            "the writer's forms kept: the landing walks its bounds: {after:?}"
        );
        assert_eq!(db.piece_bounds().len(), parts);
        // Out of core by hand, starts uniform over the blocks: the writer
        // gives its forms up.
        db.zgate_set(2);
        for _ in 0..256 {
            check(&db, &want, (next() % keys as u64) as u32, "uniform");
        }
        let c = db.forms_off_counts();
        assert!(c[0] >= 1 && c[0] > c[1], "the forms given up: {c:?}");
        // A seal lands near those scans with nothing to read its bounds.
        let before = db.zpage_counts();
        write(&mut db, &mut want, 1);
        db.seal().unwrap();
        db.settle().unwrap();
        assert_eq!(db.levels().1, 2 * parts, "a second piece over each");
        let c = db.forms_off_counts();
        assert!(c[0] > c[1], "the forms still given up: {c:?}");
        let after = db.zpage_counts();
        let (walked, left) = (
            after.land_bound_walks - before.land_bound_walks,
            after.land_bounds_left - before.land_bounds_left,
        );
        if on {
            assert_eq!(
                (walked, left > 0),
                (0, true),
                "the landing left its bounds: {after:?}"
            );
            assert_eq!(
                db.piece_bounds().len(),
                parts,
                "no bounds on the pieces it landed"
            );
        } else {
            assert_eq!(
                (walked, left),
                (parts as u64, 0),
                "the landing walked a piece against every partition: {after:?}"
            );
        }
        for _ in 0..16 {
            check(&db, &want, (next() % keys as u64) as u32, "the merge path");
        }
        // A handle claimed: its tables walk what the landing left, and it
        // answers the model.
        let h = db.reader().unwrap();
        for start in (0..keys).step_by(4999) {
            check(&h, &want, start, "a handle after the landing");
        }
        assert!(
            h.piece_bounds().len() > parts,
            "the handle's tables walked the bounds they read"
        );
        drop(h);
        // A handle claimed while a seal is in flight, the writer's forms
        // still given up and no commit of its since to take them back: the
        // landing walks its bounds for the handle's tables either way.
        db.hold_seal_landing(true);
        write(&mut db, &mut want, 2);
        db.seal().unwrap();
        assert_eq!(db.frozen_tables(), 1, "the seal in flight");
        let h = db.reader().unwrap();
        let c = db.forms_off_counts();
        assert!(c[0] > c[1], "the writer's forms still given up: {c:?}");
        let before = db.zpage_counts();
        db.hold_seal_landing(false);
        db.settle().unwrap();
        let after = db.zpage_counts();
        assert!(
            after.land_bound_walks > before.land_bound_walks,
            "a landing beside a live handle walks its bounds: {after:?}"
        );
        assert_eq!(
            after.land_bounds_left, before.land_bounds_left,
            "and leaves none: {after:?}"
        );
        for start in (0..keys).step_by(3331) {
            check(&h, &want, start, "a handle after the landing beside it");
            check(&db, &want, start, "the writer after the landing beside it");
        }
        drop(h);
        // The handle gone and the scans back in one block: the writer has
        // its forms, by its own reading this time, and the landing after
        // walks its bounds for them.
        let taken = db.forms_off_counts();
        for _ in 0..512 {
            check(&db, &want, 2_000 + (next() % 30) as u32, "hot");
        }
        let c = db.forms_off_counts();
        assert_eq!(c[0], c[1], "the forms kept: {taken:?} {c:?}");
        let before = db.zpage_counts();
        write(&mut db, &mut want, 3);
        db.seal().unwrap();
        db.settle().unwrap();
        let after = db.zpage_counts();
        assert!(
            after.land_bound_walks > before.land_bound_walks
                && after.land_bounds_left == before.land_bounds_left,
            "the forms taken back: the landing walks its bounds: {after:?}"
        );
        for start in (0..keys).step_by(2777) {
            check(&db, &want, start, "the writer after the last landing");
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store whose puts overwrite in place (`Options::put_in_place`) answers
/// the last put of every key, by point read and by scan, while its puts
/// overwrite and append in turn, across the seals its writes make and a
/// close and reopen; it is refused where one of the engine's threads would
/// read a live value as the writer overwrites it -- a policy that promises
/// isolation, the block cache, an upkeep thread; and a handle is claimed
/// only with nothing staged, reads what was committed, and is never beside
/// an overwrite: the puts append while one lives, on its thread or another,
/// and overwrite again once it is dropped.
#[test]
fn a_store_that_overwrites_its_puts_answers_the_last_put() {
    let opts = || Options {
        sync: supdb::SyncPolicy::Explicit,
        put_in_place: true,
        upkeep: supdb::Upkeep::Inline,
        scan_block_cache: false,
        seal_bytes: 64 << 10,
        ..common::options()
    };
    for (i, bad) in [
        Options {
            sync: supdb::SyncPolicy::Always,
            ..opts()
        },
        Options {
            scan_block_cache: true,
            ..opts()
        },
        Options {
            upkeep: supdb::Upkeep::Background(1),
            ..opts()
        },
    ]
    .into_iter()
    .enumerate()
    {
        let d = dir(&format!("put-in-place-refused-{i}"));
        assert!(Db::create(&d, bad).is_err(), "combination {i} is refused");
    }
    let d = dir("put-in-place");
    let mut db = Db::create(&d, opts()).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let check = |db: &Db, model: &BTreeMap<Vec<u8>, Vec<u8>>, when: &str| {
        for (k, want) in model {
            let mut got = Vec::new();
            db.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
            assert_eq!(
                got,
                vec![want.clone()],
                "{when}: {}",
                String::from_utf8_lossy(k)
            );
        }
        let mut seen = Vec::new();
        db.scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| seen.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
        let want: Vec<(Vec<u8>, Vec<u8>)> =
            model.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        assert_eq!(seen, want, "{when}: the scan");
    };
    for round in 0..40u32 {
        for i in 0..400u32 {
            let k = format!("{:016}", (i * 7919) % 400).into_bytes();
            // Mostly the length the last put had, so the put overwrites;
            // every fifth round a longer one, so it appends.
            let pad = if round % 5 == 4 { "-longer" } else { "" };
            let v = format!("r{round:04}-i{i:05}{pad}").into_bytes();
            db.put(&k, &v);
            model.insert(k, v);
        }
        if round % 3 == 0 {
            db.append(b"0000000000000007", b"appended");
            model
                .get_mut(b"0000000000000007".as_slice())
                .unwrap()
                .clear();
            db.put(b"0000000000000007", b"after-the-append");
            model.insert(b"0000000000000007".to_vec(), b"after-the-append".to_vec());
        }
        db.commit().unwrap();
        if round % 10 == 9 {
            check(&db, &model, &format!("round {round}"));
        }
    }
    // A store of partitions alone, whose scans emit the live table's keys
    // from the snapshot's copies of their runs where the
    // log says nothing has written them since: every key put once into a
    // fresh table, then a scan, then overwrites of values the snapshot
    // copied, with no seal between, then a scan. An overwrite is a write
    // the log says so of, or the scan reads the copy.
    db.flush().unwrap();
    for i in 0..400u32 {
        let k = format!("{:016}", i).into_bytes();
        let v = format!("fresh-{i:05}").into_bytes();
        db.put(&k, &v);
        model.insert(k, v);
    }
    db.commit().unwrap();
    let before = db.puts_in_place();
    for turn in 0..4u32 {
        check(&db, &model, &format!("before overwrites {turn}"));
        for i in (0..400u32).step_by(7) {
            let k = format!("{:016}", i).into_bytes();
            let len = model[&k].len();
            let mut v = format!("o{turn}-{i:05}").into_bytes();
            v.resize(len, b'.');
            db.put(&k, &v);
            model.insert(k, v);
        }
        db.commit().unwrap();
    }
    check(&db, &model, "after overwrites");
    // Every key a turn writes holds the one value the fresh put left, of
    // the length the turn writes, so each of its puts overwrote.
    assert_eq!(
        db.puts_in_place() - before,
        4 * (0..400).step_by(7).count() as u64,
        "every put of the turns overwrote"
    );
    // A handle: refused with a put staged, claimed after the commit, and
    // the puts beside it append.
    let k7 = b"0000000000000007".to_vec();
    let len7 = model[&k7].len();
    let mut staged = b"staged".to_vec();
    staged.resize(len7, b'.');
    db.put(&k7, &staged);
    assert!(db.reader().is_err(), "a handle refused with a put staged");
    db.commit().unwrap();
    model.insert(k7.clone(), staged);
    let h = db.reader().unwrap();
    let before = db.puts_in_place();
    for i in (0..400u32).step_by(7) {
        let k = format!("{:016}", i).into_bytes();
        let mut v = format!("h-{i:05}").into_bytes();
        v.resize(model[&k].len(), b'.');
        db.put(&k, &v);
        model.insert(k, v);
    }
    db.commit().unwrap();
    assert_eq!(
        db.puts_in_place(),
        before,
        "no overwrite while a handle lives"
    );
    check(&db, &model, "beside a handle");
    for (k, want) in &model {
        let mut got = Vec::new();
        h.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
        assert_eq!(got, vec![want.clone()], "the handle reads the last commit");
    }
    // On another thread, reading as the writer puts values of one length
    // into the keys it reads: every value it reads is one of them whole.
    let keys: Vec<Vec<u8>> = (0..64u32)
        .map(|i| format!("{:016}", i).into_bytes())
        .collect();
    let fill = |n: u32, len: usize| {
        let mut v = vec![b'a' + (n % 26) as u8; len];
        v[0] = b'#';
        v
    };
    for k in &keys {
        let v = fill(0, 24);
        db.put(k, &v);
        model.insert(k.clone(), v);
    }
    db.commit().unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (keys2, stop2) = (keys.clone(), stop.clone());
    let reads = std::thread::spawn(move || {
        let mut n = 0u64;
        while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
            for k in &keys2 {
                h.read_all(
                    k,
                    vf(&mut |v| {
                        assert_eq!(v.len(), 24, "a value of the length written");
                        assert_eq!(v[0], b'#', "a value whole");
                        assert!(v[1..].iter().all(|&b| b == v[1]), "a value torn: {v:?}");
                    }),
                )
                .unwrap();
                n += 1;
            }
        }
        n
    });
    let before = db.puts_in_place();
    for round in 1..200u32 {
        for k in &keys {
            let v = fill(round, 24);
            db.put(k, &v);
            model.insert(k.clone(), v);
        }
        db.commit().unwrap();
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(reads.join().unwrap() > 0, "the handle read");
    assert_eq!(
        db.puts_in_place(),
        before,
        "no overwrite beside a handle on another thread"
    );
    check(&db, &model, "after the handle's thread");
    // The handle dropped with its thread: the puts overwrite again.
    let before = db.puts_in_place();
    for k in &keys {
        let v = fill(7, 24);
        db.put(k, &v);
        model.insert(k.clone(), v);
    }
    db.commit().unwrap();
    assert!(
        db.puts_in_place() > before,
        "the puts overwrite once the handle is gone"
    );
    check(&db, &model, "after the handle");
    db.flush().unwrap();
    check(&db, &model, "flushed");
    db.close().unwrap();
    let db = Db::open(&d, opts()).unwrap();
    check(&db, &model, "reopened");
}

/// The keys of a drain's tests: `n` of them in key order, or in a
/// permutation of it (the stride coprime to `n`).
fn drain_keys(ordered: bool, n: u32) -> Vec<Vec<u8>> {
    (0..n)
        .map(|i| if ordered { i } else { (i * 7919) % n })
        .map(|k| format!("key-{k:06}").into_bytes())
        .collect()
}

fn drain_value(k: &[u8]) -> Vec<u8> {
    let mut v = b"v-".to_vec();
    v.extend_from_slice(k);
    v
}

/// `keys` appended and committed in batches of five hundred.
fn drain_load(db: &mut Db, keys: &[Vec<u8>]) {
    for (i, k) in keys.iter().enumerate() {
        db.append(k, &drain_value(k));
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
}

fn drain_check(r: &Reader, keys: &[Vec<u8>], what: &str) {
    for k in keys {
        assert_eq!(
            read_vec(r, k),
            vec![drain_value(k)],
            "{what}: key {}",
            String::from_utf8_lossy(k)
        );
    }
}

/// The run of ordered ingest's temp names a store's directory holds: the
/// files that hold something, an empty one being the next run's, made
/// ahead of it (`Options::run_spare`).
fn direct_temps(d: &std::path::Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("direct-") && n.ends_with(".tmp"))
                && std::fs::metadata(p).is_ok_and(|m| m.len() > 0)
        })
        .collect();
    v.sort();
    v
}

/// A flush whose writes were all durable before it -- every commit synced
/// -- is answered once its seal is readable (`Options::drain_answers_readable`):
/// with the seal held between its phases (`Db::hold_seal_durable`), where a
/// strict flush waits for the release, the flush returns, a handle reads
/// every key, and the seal is still in flight. The store's drop then lands
/// that seal whole, as a strict flush had before its answer: the run's
/// temp name retired behind the slot that names its segment, and the
/// reopen finds the partition and nothing to replay. Both a load's shapes:
/// the ordered one's direct run and the shuffled one's memtable.
#[test]
fn a_durable_flush_is_answered_at_its_seals_readable_landing() {
    for ordered in [true, false] {
        let d = dir(&format!("drain-readable-{ordered}"));
        let opts = Options {
            drain_answers_readable: true,
            ..common::options()
        };
        let keys = drain_keys(ordered, 3000);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        drain_load(&mut db, &keys);
        db.hold_seal_durable(true);
        // The release a strict flush would wait for, late enough to tell.
        let _release = db.release_seal_durable_after(std::time::Duration::from_secs(30));
        let t = std::time::Instant::now();
        db.flush().unwrap();
        assert!(
            t.elapsed() < std::time::Duration::from_secs(15),
            "ordered {ordered}: the flush waited for its seal's fsync ({:?})",
            t.elapsed()
        );
        let w = db.seal_waits();
        assert_eq!(w.drains_early, 1, "ordered {ordered}: {w:?}");
        assert_eq!(w.drains_beside, 0, "a durable store owes no sync");
        // Held there, and not by timing: a seal let through lands durable
        // in a few milliseconds.
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            db.in_flight().0,
            "ordered {ordered}: the seal is between its phases"
        );
        let r = db.reader().unwrap();
        drain_check(&r, &keys, "after the flush");
        drop(r);
        drop(db);
        assert!(
            direct_temps(&d).is_empty(),
            "ordered {ordered}: the drop left the run's temp name: {:?}",
            direct_temps(&d)
        );
        let db = Db::open(&d, opts.clone()).unwrap();
        assert_eq!(
            (db.segments(), db.unsealed_keys()),
            (1, 0),
            "ordered {ordered}: the reopen recovered what the drop should have landed"
        );
        drain_check(&db, &keys, "after the drop and the reopen");
        let w = db.seal_waits();
        assert_eq!(w.drains_early, 0, "a fresh store's count");
        drop(db);

        // Landed by the loop, with nothing held between the phases: the
        // slot that names the seal written behind the directory's fsync
        // the readable landing owed. The seal is held before it writes for
        // a second, so that the flush's ask is at the segment work before
        // the seal is readable and the loop cannot land it readable first,
        // which syncs the directory there.
        let d2 = dir(&format!("drain-readable-loop-{ordered}"));
        let mut db = Db::create(&d2, opts.clone()).unwrap();
        drain_load(&mut db, &keys);
        db.hold_seal_landing(true);
        let _release = db.release_seal_landing_after(std::time::Duration::from_secs(1));
        // And between its phases across the flush: where the close runs
        // on the writer (`Options::close_readable_inline`) the landing's
        // hold is the writer's, the ask comes after the readable signal,
        // and a seal whose fsync ended first would be landed whole by the
        // loop and the drain answered the strict way.
        db.hold_seal_durable(true);
        let durable = db.release_seal_durable_after(std::time::Duration::from_secs(30));
        db.flush().unwrap();
        db.hold_seal_durable(false);
        drop(durable);
        // Landed as no flush's: its slot synced where it was written and
        // the run's temp name retired behind it, with no ask to pay a
        // slot left owed.
        wait_for("the seal's durable landing", || !db.in_flight().0);
        assert!(
            direct_temps(&d2).is_empty(),
            "ordered {ordered}: the durable landing left the temp name: {:?}",
            direct_temps(&d2)
        );
        db.settle().unwrap();
        let w = db.seal_waits();
        assert_eq!(
            (w.drains_early, w.dir_owed_syncs),
            (1, 1),
            "ordered {ordered}: {w:?}"
        );
        assert!(direct_temps(&d2).is_empty());
        drop(db);
        let db = Db::open(&d2, opts).unwrap();
        assert_eq!((db.segments(), db.unsealed_keys()), (1, 0));
        drain_check(&db, &keys, "after the settle and the reopen");
    }
}

/// A machine's crash after a flush answered at its seal's readable landing
/// may take whatever that seal had not made durable -- its trailer, its
/// names, its segment's pages -- and nothing the flush covers: every commit
/// was synced before it. Built: the seal held between its phases, the
/// store crashed, and what the seal wrote taken back -- a direct run's file
/// cut to the length its last synced commit left, a memtable's segment torn
/// in half. The reopen finds every key.
#[test]
fn a_crash_after_a_flush_answered_at_readable_keeps_every_commit() {
    for ordered in [true, false] {
        let d = dir(&format!("drain-readable-crash-{ordered}"));
        // No form files, which a builder this process still runs after
        // the crash would read through the segment the test tears
        // (`a_buffered_flush_syncs_its_log_beside_its_seal_and_answers_readable`).
        // A segment torn by its name in the directory: a store of files.
        let opts = Options {
            drain_answers_readable: true,
            zpages: supdb::ZPages::Off,
            ..common::files(common::options())
        };
        let keys = drain_keys(ordered, 3000);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        drain_load(&mut db, &keys);
        let synced: Vec<(PathBuf, u64)> = direct_temps(&d)
            .into_iter()
            .map(|p| {
                let n = std::fs::metadata(&p).unwrap().len();
                (p, n)
            })
            .collect();
        assert_eq!(
            synced.len(),
            usize::from(ordered),
            "a run is the ordered load's"
        );
        db.hold_seal_durable(true);
        db.flush().unwrap();
        assert_eq!(db.seal_waits().drains_early, 1);
        assert!(db.in_flight().0);
        // Held for good: the crashed store's seal thread never syncs.
        db.crash();
        if ordered {
            for (p, n) in &synced {
                let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                f.set_len(*n).unwrap();
            }
        } else {
            let mut torn = 0;
            for name in common::seg_names(&d) {
                let p = d.join(&name);
                let n = std::fs::metadata(&p).unwrap().len();
                let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
                f.set_len(n / 2).unwrap();
                torn += 1;
            }
            assert!(torn > 0, "the seal left no segment to tear");
        }
        let db = Db::open(&d, opts).unwrap();
        drain_check(&db, &keys, "after the crash");
    }
}

/// A flush with anything behind no sync waits for its seal's fsync, the
/// slot behind it: a buffered store's, whose log frames and whose run of
/// ordered ingest no commit synced, where the drain does not pay the sync
/// beside its seal (`Options::drain_syncs_beside` off); a store whose segment work is inline,
/// where nothing would land the seal until the writer's next operation;
/// and a drain that leaves a level-0 piece to merge.
#[test]
fn a_flush_owed_anything_waits_for_its_seals_fsync() {
    for ordered in [true, false] {
        let keys = drain_keys(ordered, 3000);
        for case in ["buffered", "inline"] {
            let d = dir(&format!("drain-strict-{case}-{ordered}"));
            let opts = Options {
                drain_answers_readable: true,
                drain_syncs_beside: false,
                sync: if case == "buffered" {
                    supdb::SyncPolicy::EveryN(u32::MAX)
                } else {
                    Options::default().sync
                },
                publish_in_background: case != "inline",
                ..common::options()
            };
            let mut db = Db::create(&d, opts.clone()).unwrap();
            drain_load(&mut db, &keys);
            db.flush().unwrap();
            assert_eq!(
                db.seal_waits().drains_early,
                0,
                "{case}, ordered {ordered}: answered early"
            );
            drain_check(&db, &keys, case);
            drop(db);
            let db = Db::open(&d, opts).unwrap();
            drain_check(&db, &keys, case);
        }
        // A seal handed before the drain's and held between its phases:
        // the drain lands it whole first, as a strict one does, and its
        // own seal after it. Shaped (`adaptive_shape`), the held seal is
        // the store's first partition, so that a drain that took it for
        // its own would find no piece standing and answer.
        let d = dir(&format!("drain-strict-behind-{ordered}"));
        let opts = Options {
            drain_answers_readable: true,
            adaptive_shape: true,
            ..common::options()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let (first, second) = keys.split_at(keys.len() / 2);
        drain_load(&mut db, first);
        db.hold_seal_durable(true);
        db.seal().unwrap();
        // The published segments, which `segments` also counts frozen
        // tables among.
        wait_for("the first seal's readable landing", || {
            db.levels() != (0, 0)
        });
        assert!(db.in_flight().0, "the held seal is between its phases");
        assert_eq!(db.levels(), (1, 0), "the held seal is the first partition");
        drain_load(&mut db, second);
        let _release = db.release_seal_durable_after(std::time::Duration::from_secs(1));
        db.flush().unwrap();
        assert_eq!(
            db.seal_waits().drains_early,
            0,
            "ordered {ordered}: answered with a seal before the drain's in flight"
        );
        assert!(
            !db.in_flight().0,
            "ordered {ordered}: a seal left in flight"
        );
        drain_check(&db, &keys, "behind a held seal");
        drop(db);
        let db = Db::open(&d, opts).unwrap();
        assert_eq!(db.unsealed_keys(), 0);
        drain_check(&db, &keys, "behind a held seal, reopened");
        drop(db);
        // A partitioned store's flush over keys inside its range: the seal
        // leaves a piece over the partition, and the drain merges it.
        let d = dir(&format!("drain-strict-piece-{ordered}"));
        let opts = Options {
            drain_answers_readable: true,
            ..common::options()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        drain_load(&mut db, &keys);
        // Held between its phases, as the early answer needs: a seal
        // whose fsync ends before the segment work reads the flush's ask
        // is landed whole, and the drain answered the strict way.
        db.hold_seal_durable(true);
        let release = db.release_seal_durable_after(std::time::Duration::from_secs(30));
        db.flush().unwrap();
        assert_eq!(db.seal_waits().drains_early, 1);
        db.hold_seal_durable(false);
        drop(release);
        wait_for("the seal's durable landing", || !db.in_flight().0);
        let more: Vec<Vec<u8>> = keys
            .iter()
            .step_by(7)
            .map(|k| {
                let mut k = k.clone();
                k.push(b'x');
                k
            })
            .collect();
        drain_load(&mut db, &more);
        db.flush().unwrap();
        assert_eq!(
            db.seal_waits().drains_early,
            1,
            "ordered {ordered}: a drain with a piece to merge answered early"
        );
        assert_eq!(db.levels().1, 0, "the drain left a piece");
        drain_check(&db, &keys, "the first load");
        drain_check(&db, &more, "the second");
    }
}

/// A buffered flush -- its commits synced by no policy -- pays the log's
/// sync beside its seal and is answered at the seal's readable landing
/// (`Options::drain_syncs_beside`): with the seal held between its phases,
/// where the strict drain waits for the release and its slot, the flush
/// returns, the log is synced to its end and a handle reads every key. The
/// drop then lands the seal whole, and the reopen finds the partition and
/// nothing to replay. And a machine's crash in the window takes what the
/// seal wrote and the log past its sync, which is nothing: built, the store
/// crashed with the seal held for good, the log cut to its synced length
/// and the segment torn, and the reopen replays every key from the log.
#[test]
fn a_buffered_flush_syncs_its_log_beside_its_seal_and_answers_readable() {
    let keys = drain_keys(false, 3000);
    // A segment torn by its name in the directory: a store of files.
    let opts = Options {
        drain_answers_readable: true,
        drain_syncs_beside: true,
        sync: supdb::SyncPolicy::EveryN(u32::MAX),
        ..common::files(common::options())
    };
    let d = dir("drain-beside");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    drain_load(&mut db, &keys);
    let (_, synced, written) = db.wal_durable();
    assert!(
        synced < written,
        "the load left its frames unsynced: {synced} of {written}"
    );
    db.hold_seal_durable(true);
    let _release = db.release_seal_durable_after(std::time::Duration::from_secs(30));
    let t = std::time::Instant::now();
    db.flush().unwrap();
    assert!(
        t.elapsed() < std::time::Duration::from_secs(15),
        "the flush waited for its seal's fsync ({:?})",
        t.elapsed()
    );
    let w = db.seal_waits();
    assert_eq!((w.drains_early, w.drains_beside), (1, 1), "{w:?}");
    assert!(db.in_flight().0, "the seal is between its phases");
    let (_, synced, written) = db.wal_durable();
    assert_eq!(synced, written, "the log synced to its end");
    let r = db.reader().unwrap();
    drain_check(&r, &keys, "after the flush");
    drop(r);
    drop(db);
    let db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(
        (db.segments(), db.unsealed_keys()),
        (1, 0),
        "the reopen recovered what the drop should have landed"
    );
    drain_check(&db, &keys, "after the drop and the reopen");
    drop(db);

    let d = dir("drain-beside-crash");
    // No form files: the crash leaves this process's threads running, as
    // `Db::crash` says, and a form file's build forced under the stride
    // switch read the segment this test then tears, through its mapping:
    // the binary died of SIGBUS, one run in four. A crashed process has no
    // builder to read anything.
    let opts = Options {
        zpages: supdb::ZPages::Off,
        ..opts
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    drain_load(&mut db, &keys);
    db.hold_seal_durable(true);
    db.flush().unwrap();
    assert_eq!(db.seal_waits().drains_early, 1);
    assert!(db.in_flight().0);
    let (wal, synced, _) = db.wal_durable();
    // Held for good: the crashed store's seal thread never syncs.
    db.crash();
    let f = std::fs::OpenOptions::new().write(true).open(&wal).unwrap();
    f.set_len(synced).unwrap();
    let mut torn = 0;
    for name in common::seg_names(&d) {
        let p = d.join(&name);
        let n = std::fs::metadata(&p).unwrap().len();
        let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        f.set_len(n / 2).unwrap();
        torn += 1;
    }
    assert!(torn > 0, "the seal left no segment to tear");
    let db = Db::open(&d, opts).unwrap();
    drain_check(&db, &keys, "after the crash");
}

/// The drains `Options::drain_syncs_beside` leaves to wait for their slot,
/// each with the option on: one that closed a run of ordered ingest the
/// policy left unsynced, whose name wants a barrier the seal's own fsync
/// holds up -- over a log with nothing unsynced, and over one whose frames
/// from before the run are, so the drain owes the log as well; a log held
/// in the process (`SyncPolicy::Explicit`); a store whose segment work is
/// inline; and one whose flush answers only behind its slot
/// (`drain_answers_readable` off); and a drain whose seal is a piece over
/// a partition the store holds, which the drain merges. None pays a sync
/// beside its seal, none is answered early, and each reopens with every
/// key. A durable store owes nothing and is answered early with nothing
/// paid beside.
#[test]
fn a_drain_the_beside_sync_cannot_answer_pays_nothing_beside() {
    for case in [
        "ordered", "owed-run", "held", "inline", "strict", "durable", "piece",
    ] {
        let keys = drain_keys(case == "ordered", 3000);
        let d = dir(&format!("drain-beside-not-{case}"));
        let opts = Options {
            drain_answers_readable: case != "strict",
            drain_syncs_beside: true,
            sync: match case {
                "held" => supdb::SyncPolicy::Explicit,
                "durable" => Options::default().sync,
                _ => supdb::SyncPolicy::EveryN(u32::MAX),
            },
            publish_in_background: case != "inline",
            ..common::options()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        drain_load(&mut db, &keys);
        // Keys above every one the log holds frames for, in order, over an
        // empty live table: a run of ordered ingest the drain closes, with
        // the frames from before it unsynced in the log.
        let above: Vec<Vec<u8>> = (0..1000u32)
            .map(|k| format!("lay-{k:06}").into_bytes())
            .collect();
        if case == "owed-run" {
            db.seal().unwrap();
            wait_for("the seal's landing", || !db.in_flight().0);
            drain_load(&mut db, &above);
            let (_, synced, written) = db.wal_durable();
            assert!(
                synced < written,
                "the log's frames are unsynced: {synced} of {written}"
            );
        }
        // A store's second flush, over keys inside the partition its first
        // made: the drain's seal is a piece the drain merges, and its first
        // flush, answered early with the log synced beside its seal, is
        // the one count.
        let more: Vec<Vec<u8>> = keys
            .iter()
            .step_by(7)
            .map(|k| {
                let mut k = k.clone();
                k.push(b'x');
                k
            })
            .collect();
        // A flush that can be answered early holds its seal between its
        // phases, so that the seal cannot be landed whole before the ask
        // comes: a seal that finished first leaves the drain nothing to
        // answer early, and the count read 0 once beside the whole binary.
        let held_flush = |db: &mut Db| {
            db.hold_seal_durable(true);
            let release = db.release_seal_durable_after(std::time::Duration::from_secs(30));
            db.flush().unwrap();
            let w = db.seal_waits();
            db.hold_seal_durable(false);
            drop(release);
            wait_for("the seal's durable landing", || !db.in_flight().0);
            w
        };
        if case == "piece" {
            let w = held_flush(&mut db);
            assert_eq!((w.drains_early, w.drains_beside), (1, 1), "{case}: {w:?}");
            drain_load(&mut db, &more);
        }
        let w = if case == "durable" {
            held_flush(&mut db)
        } else {
            db.flush().unwrap();
            db.seal_waits()
        };
        let early = u64::from(case == "durable" || case == "piece");
        assert_eq!(
            (w.drains_early, w.drains_beside),
            (early, u64::from(case == "piece")),
            "{case}: {w:?}"
        );
        if case == "piece" {
            assert_eq!(db.levels().1, 0, "the drain left a piece");
            drain_check(&db, &more, case);
        }
        drain_check(&db, &keys, case);
        if case == "owed-run" {
            drain_check(&db, &above, case);
        }
        drop(db);
        let db = Db::open(&d, opts).unwrap();
        drain_check(&db, &keys, case);
        if case == "owed-run" {
            drain_check(&db, &above, case);
        }
    }
}

/// How long a wake's test waits for its wait to park before it causes the
/// change anyway, and the floor its waits park on, past that
/// (`Reader::set_wait_floor`): a wait's one way out is its wake, and a
/// wait whose wake is gone sits until the floor and fails on its count.
const WAKE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);
const WAKE_FLOOR: std::time::Duration = std::time::Duration::from_secs(30);

/// A thread that lifts the landing holds once the wait `parks` reads has
/// parked past `from`, a count read before the wait was caused, so the
/// lift comes while the wait sleeps whatever the box's load; past a
/// deadline it lifts anyway, and the test fails on its count rather than
/// hanging.
fn lift_once_parked(
    h: Reader,
    from: u64,
    parks: fn(&supdb::db::WakeCounts) -> u64,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let t = std::time::Instant::now();
        while parks(&h.wake_counts()) <= from && t.elapsed() < WAKE_DEADLINE {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        h.lift_landing_holds_from_handle();
    })
}

/// A wait on another thread's work is woken by the change it waits for,
/// and its timeout is only the floor under a missed wake: a flush whose
/// seal is held waits in the join of that seal, inline and on the segment
/// work's thread, and the seal's naming of its segments unparks it
/// (`Db::wake_counts`). Polled on its clock, the wait turned once a tenth
/// of a millisecond for as long as the seal took, and was unparked by
/// nothing.
#[test]
fn a_wait_for_a_held_seal_is_woken_by_the_seal() {
    for away in [false, true] {
        let d = dir(&format!("seal-wake-{away}"));
        let mut db = Db::create(
            &d,
            Options {
                publish_in_background: away,
                ..common::options()
            },
        )
        .unwrap();
        for k in 0..2000u32 {
            db.put(format!("key-{k:05}").as_bytes(), b"value");
        }
        db.commit().unwrap();
        db.set_wait_floor(WAKE_FLOOR);
        let before = db.wake_counts().seal;
        db.hold_seal_landing(true);
        let lift = lift_once_parked(db.reader().unwrap(), before.0, |c| c.seal.0);
        db.flush().unwrap();
        let after = db.wake_counts().seal;
        lift.join().unwrap();
        let (parks, woken) = (after.0 - before.0, after.1 - before.1);
        assert!(parks > 0, "away {away}: the flush waited for its seal");
        assert!(
            woken >= 1,
            "away {away}: the seal woke its waiter: {parks} parks, {woken} wakes"
        );
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The writer's wait for room in the frozen list is woken by the landing
/// that makes the room (`Db::wake_counts`): a second seal behind a held
/// one, under a byte bound one frozen table passes, waits for the first
/// to land, and the landing unparks it.
#[test]
fn a_writers_wait_for_room_is_woken_by_the_landing() {
    room_wake("room-wake", false);
}

/// The writer's wait for room ends at a stop of the seal queue as at a
/// landing, woken by the stop (`Db::wake_counts`): the seal it waits
/// behind fails at its readable landing, and the wait answers the
/// failure rather than sleep to its floor.
#[test]
fn a_writers_wait_for_room_is_woken_by_a_failed_landing() {
    room_wake("room-wake-failed", true);
}

fn room_wake(name: &str, fail: bool) {
    let d = dir(name);
    let mut db = Db::create(
        &d,
        Options {
            publish_in_background: true,
            frozen_bytes: 1,
            ..common::options()
        },
    )
    .unwrap();
    db.hold_seal_landing(true);
    for k in 0..2000u32 {
        db.put(format!("key-{k:05}").as_bytes(), b"value");
    }
    db.commit().unwrap();
    if fail {
        db.fail_next_landing();
    }
    db.seal().unwrap();
    assert_eq!(
        db.frozen_tables(),
        1,
        "the first table frozen, its seal held"
    );
    for k in 2000..4000u32 {
        db.put(format!("key-{k:05}").as_bytes(), b"value");
    }
    db.commit().unwrap();
    db.set_wait_floor(WAKE_FLOOR);
    let before = db.wake_counts().room;
    let lift = lift_once_parked(db.reader().unwrap(), before.0, |c| c.room.0);
    let sealed = db.seal();
    let after = db.wake_counts().room;
    lift.join().unwrap();
    let (parks, woken) = (after.0 - before.0, after.1 - before.1);
    assert_eq!(
        sealed.is_err(),
        fail,
        "the second seal's answer: {sealed:?}"
    );
    assert!(parks > 0, "the second seal waited for room");
    assert!(
        woken >= 1,
        "the {} woke the writer: {parks} parks, {woken} wakes",
        if fail { "stop" } else { "landing" }
    );
    if fail {
        drop(db);
    } else {
        db.settle().unwrap();
        for k in (0..4000u32).step_by(97) {
            assert_eq!(read_vec(&db, format!("key-{k:05}").as_bytes()).len(), 1);
        }
        db.close().unwrap();
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The writer's wait for room ends at the segment work's error, with the
/// queue going on, and the error's post is what wakes it
/// (`Shared::put_maint_err`): no landing and no stop comes meanwhile, the
/// seal it waits behind held. A merge's or a plan's failure posts so.
#[test]
fn a_writers_wait_for_room_is_woken_by_the_segment_works_error() {
    let d = dir("room-wake-error");
    let mut db = Db::create(
        &d,
        Options {
            publish_in_background: true,
            frozen_bytes: 1,
            ..common::options()
        },
    )
    .unwrap();
    db.hold_seal_landing(true);
    let fill = |db: &mut Db, from: u32| {
        for k in from..from + 2000 {
            db.put(format!("key-{k:05}").as_bytes(), b"value");
        }
        db.commit().unwrap();
    };
    fill(&mut db, 0);
    db.seal().unwrap();
    fill(&mut db, 2000);
    db.set_wait_floor(WAKE_FLOOR);
    let before = db.wake_counts().room;
    let h = db.reader().unwrap();
    let post = std::thread::spawn(move || {
        let t = std::time::Instant::now();
        while h.wake_counts().room.0 <= before.0 && t.elapsed() < WAKE_DEADLINE {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        h.put_segment_work_err("a merge failed (posted by the test)");
        h
    });
    let sealed = db.seal();
    let h = post.join().unwrap();
    let after = db.wake_counts().room;
    h.lift_landing_holds_from_handle();
    drop(h);
    let (parks, woken) = (after.0 - before.0, after.1 - before.1);
    assert!(
        sealed
            .as_ref()
            .is_err_and(|e| e.to_string().contains("a merge failed")),
        "the error answered the wait: {sealed:?}"
    );
    assert!(parks > 0, "the second seal waited for room");
    assert!(
        woken >= 1,
        "the error's post woke the writer: {parks} parks, {woken} wakes"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The writer's wait for room ends at a stop that posts no error -- the
/// segment work's thread panicking -- and the stop is what wakes it
/// (`Shared::wedge`): the thread paused with the panic queued behind the
/// pause, the writer waits for room, and the pause lifted once it has
/// parked.
#[test]
fn a_writers_wait_for_room_is_woken_by_a_stop_alone() {
    let d = dir("room-wake-stop");
    let mut db = Db::create(
        &d,
        Options {
            publish_in_background: true,
            frozen_bytes: 1,
            ..common::options()
        },
    )
    .unwrap();
    db.hold_seal_landing(true);
    let fill = |db: &mut Db, from: u32| {
        for k in from..from + 2000 {
            db.put(format!("key-{k:05}").as_bytes(), b"value");
        }
        db.commit().unwrap();
    };
    fill(&mut db, 0);
    db.seal().unwrap();
    fill(&mut db, 2000);
    let paused = db.pause_segment_work().expect("the segment work paused");
    assert!(db.panic_segment_work(), "the panic queued behind the pause");
    db.set_wait_floor(WAKE_FLOOR);
    let before = db.wake_counts().room;
    let h = db.reader().unwrap();
    let go = std::thread::spawn(move || {
        let t = std::time::Instant::now();
        while h.wake_counts().room.0 <= before.0 && t.elapsed() < WAKE_DEADLINE {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        drop(paused);
        h
    });
    let sealed = db.seal();
    let h = go.join().unwrap();
    let after = db.wake_counts().room;
    h.lift_landing_holds_from_handle();
    drop(h);
    let (parks, woken) = (after.0 - before.0, after.1 - before.1);
    assert!(
        sealed
            .as_ref()
            .is_err_and(|e| e.to_string().contains("panicked")),
        "the stop answered the wait: {sealed:?}"
    );
    assert!(parks > 0, "the second seal waited for room");
    assert!(
        woken >= 1,
        "the stop woke the writer: {parks} parks, {woken} wakes"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Room in the frozen list is made by a landing and by nothing else, so
/// the landing's wake is the wait's whole account (`Shared::room_wakers`):
/// what the writer's waits for room read -- the state's frozen list and
/// live table, each table's capacity (`MemTable::kept_bytes`), the bound
/// set at the open -- moves under them by a publish of the segment work's
/// alone, which wakes them; the writer's own writes only add to it, and a
/// frozen table is one nothing writes. Held here: a frozen table's seal
/// held, its bytes and the live table's read before and after readers on
/// other threads read and scan the store for a while, its upkeep with
/// them, and unmoved until the landing takes them down.
#[test]
fn nothing_but_a_landing_makes_room_in_the_frozen_list() {
    let d = dir("room-only-landing");
    let mut db = Db::create(
        &d,
        Options {
            publish_in_background: true,
            frozen_bytes: 1,
            ..common::options()
        },
    )
    .unwrap();
    db.hold_seal_landing(true);
    for k in 0..4000u32 {
        db.put(format!("key-{k:05}").as_bytes(), b"value");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    for k in 4000..4500u32 {
        db.put(format!("key-{k:05}").as_bytes(), b"value");
    }
    db.commit().unwrap();
    assert_eq!(db.frozen_tables(), 1, "a frozen table, its seal held");
    let (held, bound) = db.frozen_bytes_held();
    assert!(
        held > bound,
        "the list has no room by bytes: {held} > {bound}"
    );
    let readers: Vec<_> = (0..3)
        .map(|_| {
            let h = db.reader().unwrap();
            std::thread::spawn(move || {
                let t = std::time::Instant::now();
                while t.elapsed() < std::time::Duration::from_millis(300) {
                    for k in (0..4500u32).step_by(37) {
                        let _ = read_vec(&h, format!("key-{k:05}").as_bytes());
                    }
                    let mut n = 0usize;
                    h.scan(b"", 1000, kv(&mut |_, _| n += 1)).unwrap();
                }
            })
        })
        .collect();
    for r in readers {
        r.join().unwrap();
    }
    assert_eq!(
        db.frozen_bytes_held(),
        (held, bound),
        "the frozen and live tables' bytes moved with no landing"
    );
    db.hold_seal_landing(false);
    db.settle().unwrap();
    assert_eq!(
        db.frozen_tables(),
        0,
        "the landing retired the frozen table"
    );
    assert!(db.frozen_bytes_held().0 < held, "the landing made the room");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// Checked at first read, damage the open's walk of an older release's
/// partitions for a record with no value meets (`Seg::walk_bare`) refuses
/// the open in the words a read meeting it answers -- the segment and the
/// piece -- where it was answered as a rank the index did not have.
#[test]
fn damage_the_opens_walk_meets_is_answered_as_a_reads() {
    let d = dir("first-read-bare-damage");
    let o = Options {
        seal_bytes: 1 << 30,
        direct_ingest: false,
        ..common::files(common::options())
    };
    let mut db = Db::create(&d, o.clone()).unwrap();
    db.write_as_older_release(true);
    // A partition of keys with values, walked whole, beside one whose
    // deletes make it hold records with none.
    for k in 0u32..3000 {
        db.append(format!("key-{k:05}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    for k in 3000u32..3_100 {
        db.append(format!("key-{k:05}").as_bytes(), b"v");
    }
    for k in (3004u32..3020).step_by(2) {
        db.delete(format!("key-{k:05}").as_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.close().unwrap();
    let mut damaged = 0;
    for name in common::store_names(&d) {
        if !name.starts_with("par-") || !name.ends_with(".sup") {
            continue;
        }
        let p = d.join(&name);
        let mut b = std::fs::read(&p).unwrap();
        if let Some(at) = b.windows(9).position(|w| w == b"key-01501") {
            b[at + 4] = b'9';
            std::fs::write(&p, &b).unwrap();
            damaged += 1;
        }
    }
    assert_eq!(damaged, 1, "premise: a key changed");
    let at_open = Db::open(
        &d,
        Options {
            key_check: supdb::KeyCheck::AtOpen,
            ..o.clone()
        },
    )
    .err()
    .expect("premise: the damage refused at an open that checks it")
    .to_string();
    let e = Db::open(
        &d,
        Options {
            key_check: supdb::KeyCheck::AtFirstRead,
            ..o
        },
    )
    .err()
    .expect("the damage the walk met refuses the open")
    .to_string();
    assert!(
        e.starts_with("segment par-") && e.ends_with("key index checksum mismatch in piece 2"),
        "{e}"
    );
    assert!(
        at_open.ends_with("key index checksum mismatch in piece 2"),
        "{at_open}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Checked never (`KeyCheck::Never`), a merge that takes a piece whose key
/// a byte changed refuses it as its own open verifies it, and the refusal
/// is kept: the flush that asked for the merge answers it, by the input's
/// name and the checksum's words, and so do the settle after it and every
/// flush after that, from the refusal kept and not from a merge tried
/// again, since one tried again over the byte put back would be made.
/// Commits go on, and the records stay where they were, readable.
#[test]
fn a_merges_refusal_under_never_is_kept_and_answered_by_the_settle() {
    let (d, o) = lone_piece_store("never-merge-refused", true);
    let mut db = Db::open(
        &d,
        Options {
            key_check: supdb::KeyCheck::Never,
            publish_in_background: false,
            ..o
        },
    )
    .unwrap();
    for k in (0..3000u32).step_by(3) {
        db.append(format!("key-{k:05}").as_bytes(), b"again");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    let piece = common::store_names(&d)
        .into_iter()
        .find(|n| {
            n.ends_with(".sup")
                && std::fs::read(d.join(n))
                    .unwrap()
                    .windows(9)
                    .any(|w| w == b"key-11501")
        })
        .expect("premise: the damaged piece");
    let words = |what: &str, r: std::io::Result<()>| {
        let e = r.expect_err(what).to_string();
        assert!(
            e.contains(&format!("compact input {piece}"))
                && e.contains("key index checksum mismatch"),
            "{what}: the input named and the checksum's words: {e}"
        );
    };
    words("the flush whose merge is refused", db.flush());
    // The byte put back: a merge tried again would read a sound input.
    {
        let path = d.join(&piece);
        let bytes = std::fs::read(&path).unwrap();
        let at = bytes
            .windows(9)
            .position(|w| w == b"key-11501")
            .expect("the changed key");
        use std::io::{Seek, Write};
        let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.seek(std::io::SeekFrom::Start(at as u64 + 4)).unwrap();
        f.write_all(b"0").unwrap();
    }
    words("the settle after it", db.settle());
    db.append(b"key-99999", b"after");
    db.commit().expect("commits go on");
    words("a flush after it", db.flush());
    words("the settle after that", db.settle());
    assert_eq!(
        read_vec(&db, b"key-00003"),
        vec![b"value-00003".to_vec(), b"again".to_vec()]
    );
    assert_eq!(read_vec(&db, b"key-00004"), vec![b"value-00004".to_vec()]);
    assert_eq!(read_vec(&db, b"key-99999"), vec![b"after".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
