//! The engine's durability contract held against crash states built by
//! hand: a write the store acknowledged reads back after any crash the
//! acknowledgement promised to survive, and under a buffered policy what a
//! crash leaves is a state the store was in. Each test drives the store
//! into its window with the engine's own holds (and, where a failure has
//! to be made, the seams that inject it), copies its files at that instant
//! as a crash would leave them, and opens the copy. Nothing here asserts
//! what the engine happens to do; each test asserts the promise, so a test
//! that fails names a broken promise.
//!
//! One binary for every defect of the plain store's durability that was
//! reproduced and fixed together, a section each.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[cfg(feature = "cipher")]
use supdb::Encryption;
#[cfg(feature = "cipher")]
use supdb::StoreCipher;
use supdb::{
    Atomicity, Db, HelperFault, Options, Reader, SegmentOptions, SegmentWriter, SyncPolicy,
};

mod common;
#[cfg(feature = "cipher")]
use common::Gcm;
use common::{kv, scratch, seg_names, vf};

/// The options the tests here build on: the default, and the store kept in
/// one file under the switch (`common::one_file_switch`), so that the
/// `onefile` group runs every seam here through the data file -- a seal's
/// durability is a sync of the data file through its segment's own handle
/// there (`vault::File::ride`, `One::sync`). A test about the files a store
/// of files keeps in its directory names that store (`common::files`).
///
/// The memory is stated, as in `common::options`.
fn base() -> Options {
    Options {
        one_file: common::one_file_switch(),
        // A put here is a write to the log (`common::options`).
        direct_puts: false,
        memory_budget: Some(common::ROOM),
        ..common::defaults()
    }
}

/// The switch's count: a store built on `base()` keeps a data file exactly
/// where the switch says, so that the `onefile` group's green over this
/// binary is read after a count that its stores were in one file. The
/// group asks for this test by name (`scripts/check.sh onefile`).
#[test]
fn the_stores_here_are_kept_in_one_file_under_the_switch() {
    let d = scratch("dur-base-one");
    let db = Db::create(&d, base()).unwrap();
    assert_eq!(
        db.stats().one.is_some(),
        common::one_file_switch(),
        "a store built on base() keeps a data file only under the switch"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The switch's count: a store built on `base()` opens with its segments on
/// their checks exactly where the switch says, so that the `firstread`
/// group's green over this binary is read after a count that its stores
/// were checked as they are read. The group asks for this test by name
/// (`scripts/check.sh firstread`).
#[test]
fn the_stores_here_are_checked_as_they_are_read_under_the_switch() {
    let d = scratch("dur-base-first-read");
    // The segment work run by the writer's calls alone, so that none is
    // returned to the plain mapping before the count.
    let o = Options {
        publish_in_background: false,
        ..base()
    };
    let mut db = Db::create(&d, o.clone()).unwrap();
    db.append(b"key", b"value");
    db.commit().unwrap();
    db.flush().unwrap();
    db.close().unwrap();
    let mut db = Db::open(&d, o).unwrap();
    let on = common::first_read_switch();
    assert_eq!(
        db.segments_checked_as_read() > 0,
        on,
        "a store built on base() opens on its checks only under the switch"
    );
    db.settle().unwrap();
    assert_eq!(
        (db.segments_checked_as_read(), db.key_check_counts()[0] > 0),
        (0, on),
        "and is returned to the plain mapping"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

fn read_vec(db: &Reader, key: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let n = db.read_all(key, vf(&mut |v| out.push(v.to_vec()))).unwrap();
    assert_eq!(n, out.len() as u64, "read_all's count against its values");
    out
}

/// Every file of a store copied as it stands: a crash at this instant on a
/// device that kept every completed write, which is what a process kill
/// leaves. A file gone between the listing and its copy is left out, as a
/// crash before its creation would leave it. A store under a cipher loses
/// its memory files here, as it does at a crash. Only a state the store
/// holds still while the files are read is one a crash leaves, so this is
/// reached through the three below, each of which says why it does.
fn copy_files(from: &Path, to: &Path) {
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

/// A store open in `db` copied from `from` as a process kill leaves it:
/// its segment work paused across the copy (`Db::pause_segment_work`), so
/// no landing falls inside it -- a landing writes a slot naming segments
/// the listing may have missed and removes what the slot before named --
/// and the writer, which is the caller, makes no call meanwhile. Seal and
/// merge threads may still be writing their own files, which no slot names
/// until a landing: a state a kill leaves too. The copy that once went red
/// was a seal landing between the listing and the slot's copy, a slot that
/// named a segment the copy did not hold, which no crash leaves.
fn copy_live(db: &Db, from: &Path, to: &Path) {
    let paused = db.pause_segment_work();
    copy_files(from, to);
    drop(paused);
}

/// A store no `Db` holds open copied from `from`: closed, dropped or
/// forgotten after its segment work joined, or a copy made earlier.
fn copy_closed(from: &Path, to: &Path) {
    copy_files(from, to);
}

/// A store open in a `Db` whose segment work a hold of the test's keeps
/// from landing anything for the length of the copy -- parked at the owed
/// slot's fdatasync (`Db::hold_owed_slot`), where a pause would wait for
/// it -- copied from `from`. The caller says which hold.
fn copy_held(from: &Path, to: &Path) {
    copy_files(from, to);
}

fn wait_for(what: &str, done: impl FnMut() -> bool) {
    common::wait_for_with(done, || format!("{what}: the case was not reached"));
}

/// Every thread of this process as the kernel has it -- its id, name and
/// state, where it sleeps, and the syscall it is in with its arguments, a
/// timed wait's among them -- for a test that gives up on a state it waits
/// for: a stall is named by who waits on whom. Linux's `/proc`, and
/// nothing where there is none.
fn thread_states() -> String {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return String::new();
    };
    let mut out: Vec<String> = tasks
        .flatten()
        .map(|t| {
            let p = t.path();
            let r = |f: &str| {
                std::fs::read_to_string(p.join(f))
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            };
            let stat = r("stat");
            let state = stat
                .rsplit(") ")
                .next()
                .and_then(|s| s.split(' ').next())
                .unwrap_or("?")
                .to_string();
            format!(
                "{} {:?} {state} wchan {} syscall {}",
                t.file_name().to_string_lossy(),
                r("comm"),
                r("wchan"),
                r("syscall")
            )
        })
        .collect();
    out.sort();
    out.join("\n")
}

fn open_run(d: &Path) -> bool {
    std::fs::read_dir(d).unwrap().any(|e| {
        let n = e.unwrap().file_name().to_string_lossy().into_owned();
        common::is_run_file(d, &n)
    })
}

fn key(k: u32) -> String {
    format!("key-{k:06}")
}

/// The arm under a cipher of a test that runs a store in the clear and one
/// under a cipher, where the library has the cipher and the system the
/// memory files it keeps its plaintext in (Linux); none otherwise.
fn cipher_arm() -> Option<(&'static str, Options)> {
    #[cfg(all(feature = "cipher", target_os = "linux"))]
    return Some(("cipher", under_cipher()));
    #[cfg(not(all(feature = "cipher", target_os = "linux")))]
    None
}

/// A store under a cipher keeps its plaintext in memory files
/// (`pager::memfile`), which Linux alone has, so every test of one is
/// compiled there and the macOS leg runs the rest.
#[cfg(feature = "cipher")]
fn under_cipher() -> Options {
    let c = StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new).key_id(7);
    Options {
        encryption: Encryption::Cipher(c),
        ..base()
    }
}

// ---------------------------------------------------------------------
// delete-above-max: a delete raises the store's greatest key, so a key a
// tombstone in the log names never opens a direct run, whose piece a
// recovery orders below the log's replayed frames.
// ---------------------------------------------------------------------

/// Which window the seal carrying the tombstone is held in when the store
/// crashes: before it writes anything, or with its segment renamed into
/// place, synced and published to readers but named by no manifest.
#[derive(Clone, Copy, Debug)]
enum SealHeld {
    BeforeWrite,
    BetweenPhases,
}

/// How the key is deleted: first in its batch, second in it (behind a
/// staged write), alone in its batch, in a transaction, or staged with no
/// commit, for the seal to commit.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Del {
    Delete,
    DeleteSecond,
    Alone,
    Txn,
    SealCommits,
}

/// The write that follows the delete.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    Append,
    AppendBatch,
    Put,
}

/// A store whose greatest key is key(999), loaded by a direct run and
/// flushed, its run's temp name retired.
fn loaded(d: &Path, opts: Options) -> Db {
    let mut db = Db::create(d, opts).unwrap();
    for k in 0..1000 {
        db.append(key(k).as_bytes(), b"base");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    // The flush is answered before the manifest's slot is synced and the
    // closed run's temp name retired; the settle joins that.
    db.settle().unwrap();
    assert!(!open_run(d), "the load's run closed at the flush");
    db
}

/// The key deleted, beside a write of key(10) so the batch has a record a
/// replay shows whatever a seal does with a lone tombstone (but for
/// `Del::Alone`), and committed (but for `Del::SealCommits`).
fn delete_and_commit(db: &mut Db, k: &str, del: Del) {
    match del {
        Del::Delete => {
            db.delete(k.as_bytes());
            db.put(key(10).as_bytes(), b"rewritten");
            db.commit().unwrap();
        }
        Del::DeleteSecond => {
            db.put(key(10).as_bytes(), b"rewritten");
            db.delete(k.as_bytes());
            db.commit().unwrap();
        }
        Del::Alone => {
            db.delete(k.as_bytes());
            db.commit().unwrap();
        }
        Del::Txn => {
            let mut t = db.begin();
            t.delete(k.as_bytes());
            t.delete(key(10).as_bytes());
            t.append(key(10).as_bytes(), b"rewritten");
            t.commit().unwrap();
        }
        Del::SealCommits => {
            db.delete(k.as_bytes());
            db.put(key(10).as_bytes(), b"rewritten");
        }
    }
}

fn hold(db: &Db, held: SealHeld, on: bool) {
    match held {
        SealHeld::BeforeWrite => db.hold_seal_landing(on),
        SealHeld::BetweenPhases => db.hold_seal_durable(on),
    }
}

/// The live table, holding the tombstone, frozen and handed to a seal held
/// in `held`'s window.
fn seal_held(db: &mut Db, held: SealHeld) {
    hold(db, held, true);
    let before = db.levels().1;
    db.seal().unwrap();
    if let SealHeld::BetweenPhases = held {
        common::wait_past("the seal's readable landing", before as u64, || {
            db.levels().1 as u64
        });
    }
    assert!(db.in_flight().0, "the seal is in flight, held");
}

/// The key and two above it written after the delete, and committed.
fn write_after(db: &mut Db, k: &str, then: Then) {
    let ks = [k.to_string(), key(500_001), key(500_002)];
    match then {
        Then::Append => {
            for x in &ks {
                db.append(x.as_bytes(), b"after-delete");
            }
        }
        Then::AppendBatch => {
            let items: Vec<(&[u8], &[u8])> = ks
                .iter()
                .map(|x| (x.as_bytes(), &b"after-delete"[..]))
                .collect();
            db.append_batch(&items);
        }
        Then::Put => {
            for x in &ks {
                db.put(x.as_bytes(), b"after-delete");
            }
        }
    }
    db.commit().unwrap();
}

/// What the copy must read: the batch after the delete whole, the delete's
/// batch replayed, and the key with the value written after its delete --
/// at the first open and at the one after it, since the order a recovery
/// gives the sources is the store's for good.
fn holds_the_write(c: &Path, opts: &Options, k: &str, del: Del, tag: &str) {
    for open in ["the first open", "the next open"] {
        let r = Db::open(c, opts.clone()).unwrap();
        assert_eq!(
            read_vec(&r, key(500_002).as_bytes()),
            vec![b"after-delete".to_vec()],
            "{tag}, {open}: the write's last key was recovered (the premise)"
        );
        // A lone tombstone's batch has nothing else to show it replayed;
        // the key's own read below is then the whole check.
        let k10: Vec<Vec<u8>> = if del == Del::Alone {
            vec![b"base".to_vec()]
        } else {
            vec![b"rewritten".to_vec()]
        };
        assert_eq!(
            read_vec(&r, key(10).as_bytes()),
            k10,
            "{tag}, {open}: the delete's batch replayed (the premise)"
        );
        assert_eq!(
            read_vec(&r, k.as_bytes()),
            vec![b"after-delete".to_vec()],
            "{tag}, {open}: a write acknowledged after the key's delete reads back after the crash"
        );
    }
}

/// A delete of a key above the store's greatest, committed and frozen into
/// a seal that has not landed durably, then that key written again and
/// committed: both acknowledged under `Always`, in that order. After a
/// crash in either window of the seal the key reads its value written
/// after the delete. The delete's frames are in the log past what the
/// manifest covers and replay as newer than every segment; an append that
/// opened a direct run would be recovered as a piece below them.
fn delete_then_write_crash_while_sealing(
    opts: Options,
    held: SealHeld,
    del: Del,
    then: Then,
    tag: &str,
) {
    let tag = format!("{tag}-{held:?}-{del:?}-{then:?}");
    let d = scratch(&format!("dur-del-above-max-{tag}"));
    let c = scratch(&format!("dur-del-above-max-{tag}-crash"));
    assert!(matches!(opts.sync, supdb::SyncPolicy::Always));
    assert!(opts.direct_ingest, "the default ingests ordered keys");
    let mut db = loaded(&d, opts.clone());
    let k = key(500_000);
    delete_and_commit(&mut db, &k, del);
    seal_held(&mut db, held);
    write_after(&mut db, &k, then);
    if then == Then::Put {
        assert!(!open_run(&d), "a put opens no direct run");
    }
    // Control: the live store reads the write.
    assert_eq!(
        read_vec(&db, k.as_bytes()),
        vec![b"after-delete".to_vec()],
        "{tag}: the live store reads the acknowledged write"
    );

    // The crash.
    copy_live(&db, &d, &c);
    hold(&db, held, false);
    db.settle().unwrap();
    assert_eq!(
        read_vec(&db, k.as_bytes()),
        vec![b"after-delete".to_vec()],
        "{tag}: the live store reads the write once the seal has landed"
    );
    drop(db);

    holds_the_write(&c, &opts, &k, del, &tag);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&c);
}

/// A store a writer from before deletes raised the greatest key left
/// (`Db::emulate_unraised_deletes`): the run opened on the deleted key, its
/// append in the run's file and the delete in the log past what the
/// manifest covers, at a lower sequence than the run's start. The open
/// orders the two by their sequence -- the delete older than the run, of a
/// key at or above its first, masks nothing the run did not follow -- and
/// reads the append, at every open after; it counts the delete it dropped.
#[test]
fn an_append_after_an_unraised_delete_is_ordered_by_its_sequence_at_the_open() {
    for held in [SealHeld::BeforeWrite, SealHeld::BetweenPhases] {
        let tag = format!("unraised-{held:?}");
        let d = scratch(&format!("dur-del-unraised-{tag}"));
        let c = scratch(&format!("dur-del-unraised-{tag}-crash"));
        let opts = base();
        let mut db = loaded(&d, opts.clone());
        db.emulate_unraised_deletes(true);
        let k = key(500_000);
        delete_and_commit(&mut db, &k, Del::Delete);
        seal_held(&mut db, held);
        write_after(&mut db, &k, Then::Append);
        assert!(
            open_run(&d),
            "{tag}: premise: the append opened a run on the deleted key"
        );
        copy_live(&db, &d, &c);
        hold(&db, held, false);
        drop(db);
        let r = Db::open(&c, opts.clone()).unwrap();
        assert_eq!(r.seal_waits().stale_deletes, 1, "{tag}: the delete dropped");
        drop(r);
        holds_the_write(&c, &opts, &k, Del::Delete, &tag);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&c);
    }
}

#[test]
fn an_append_after_a_delete_survives_a_crash_before_the_deletes_seal_writes() {
    delete_then_write_crash_while_sealing(
        base(),
        SealHeld::BeforeWrite,
        Del::Delete,
        Then::Append,
        "plain",
    );
}

#[test]
fn an_append_after_a_delete_survives_a_crash_between_the_deletes_seal_phases() {
    delete_then_write_crash_while_sealing(
        base(),
        SealHeld::BetweenPhases,
        Del::Delete,
        Then::Append,
        "plain",
    );
}

#[test]
fn an_append_batch_after_a_delete_survives_a_crash_before_the_deletes_seal_writes() {
    delete_then_write_crash_while_sealing(
        base(),
        SealHeld::BeforeWrite,
        Del::Delete,
        Then::AppendBatch,
        "plain",
    );
}

/// The delete made in a transaction, which applies it through the store's
/// own `delete`.
#[test]
fn an_append_after_a_transactions_delete_survives_a_crash_before_its_seal_writes() {
    delete_then_write_crash_while_sealing(
        base(),
        SealHeld::BeforeWrite,
        Del::Txn,
        Then::Append,
        "plain",
    );
}

/// The delete second in its batch, behind a staged write: the raise does not
/// depend on the batch or the table being empty when the delete is made.
#[test]
fn an_append_after_a_delete_second_in_its_batch_survives_a_crash_before_its_seal_writes() {
    delete_then_write_crash_while_sealing(
        base(),
        SealHeld::BeforeWrite,
        Del::DeleteSecond,
        Then::Append,
        "plain",
    );
}

/// The delete staged and committed by the seal that freezes it, which
/// commits what is staged without `commit`: the raise is the delete's own,
/// not a step of whichever call makes the batch durable.
#[test]
fn an_append_after_a_delete_its_seal_commits_survives_a_crash_before_the_seal_writes() {
    delete_then_write_crash_while_sealing(
        base(),
        SealHeld::BeforeWrite,
        Del::SealCommits,
        Then::Append,
        "plain",
    );
}

/// The delete alone in its batch, into an empty table: the raise does not
/// depend on the table holding anything when the delete is made.
#[test]
fn an_append_after_a_lone_delete_survives_a_crash_before_its_seal_writes() {
    delete_then_write_crash_while_sealing(
        base(),
        SealHeld::BeforeWrite,
        Del::Alone,
        Then::Append,
        "plain",
    );
}

/// Control: a put leaves no direct run and writes the log behind the
/// tombstone, so replay keeps the order.
#[test]
fn a_put_after_a_delete_survives_a_crash_before_the_deletes_seal_writes() {
    delete_then_write_crash_while_sealing(
        base(),
        SealHeld::BeforeWrite,
        Del::Delete,
        Then::Put,
        "plain",
    );
}

/// The same order under a cipher. A run's commits there go to the log as
/// well, behind the tombstone, so the order holds by the log whatever the
/// greatest key says; the test holds that it stays so.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn an_append_after_a_delete_survives_a_crash_under_a_cipher() {
    for held in [SealHeld::BeforeWrite, SealHeld::BetweenPhases] {
        delete_then_write_crash_while_sealing(
            under_cipher(),
            held,
            Del::Delete,
            Then::Append,
            "cipher",
        );
    }
}

/// The delete made while the load's run is still open: the delete ends the
/// run (`leave_direct`) and goes to the log behind it, and the key it names
/// is above the run's greatest, so the rule holds on that path too.
#[test]
fn an_append_after_a_delete_that_ends_a_run_survives_a_crash_before_its_seal_writes() {
    let tag = "ends-a-run";
    let d = scratch("dur-del-above-max-ends-a-run");
    let c = scratch("dur-del-above-max-ends-a-run-crash");
    let opts = base();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..1000 {
        db.append(key(k).as_bytes(), b"base");
    }
    db.commit().unwrap();
    assert!(open_run(&d), "the load's run is open (the premise)");
    // An uncommitted tail in the run: the delete that ends the run moves
    // it to the log ahead of itself, and the delete's commit makes it
    // durable there.
    let tail: Vec<String> = (1000..1010).map(key).collect();
    for t in &tail {
        db.append(t.as_bytes(), b"tail");
    }
    let k = key(500_000);
    delete_and_commit(&mut db, &k, Del::Delete);
    seal_held(&mut db, SealHeld::BeforeWrite);
    write_after(&mut db, &k, Then::Append);
    copy_live(&db, &d, &c);
    hold(&db, SealHeld::BeforeWrite, false);
    db.settle().unwrap();
    assert_eq!(
        read_vec(&db, k.as_bytes()),
        vec![b"after-delete".to_vec()],
        "{tag}: the live store reads the write once the seal has landed"
    );
    for t in &tail {
        assert_eq!(
            read_vec(&db, t.as_bytes()),
            vec![b"tail".to_vec()],
            "{tag}: the live store reads the run's tail"
        );
    }
    drop(db);
    holds_the_write(&c, &opts, &k, Del::Delete, tag);
    for open in ["the first open", "the next open"] {
        let r = Db::open(&c, opts.clone()).unwrap();
        for t in &tail {
            assert_eq!(
                read_vec(&r, t.as_bytes()),
                vec![b"tail".to_vec()],
                "{tag}, {open}: the run's tail, committed with the delete that ended the run, was recovered"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&c);
}

/// A tombstone the open replays out of the log into the memtable counts
/// toward the store's greatest key as a delete made live does: the store
/// reopened after a crash with the delete in its log, the table sealed and
/// held, the key appended and the store crashed again -- the key reads its
/// append.
#[test]
fn an_append_after_a_replayed_delete_survives_a_crash_before_its_seal_writes() {
    let tag = "replayed";
    let d = scratch("dur-del-above-max-replayed");
    let c1 = scratch("dur-del-above-max-replayed-crash1");
    let c2 = scratch("dur-del-above-max-replayed-crash2");
    let opts = base();
    let mut db = loaded(&d, opts.clone());
    let k = key(500_000);
    delete_and_commit(&mut db, &k, Del::Delete);
    copy_live(&db, &d, &c1);
    drop(db);

    let mut db = Db::open(&c1, opts.clone()).unwrap();
    assert!(
        read_vec(&db, k.as_bytes()).is_empty(),
        "the delete replayed (the premise)"
    );
    assert_eq!(
        read_vec(&db, key(10).as_bytes()),
        vec![b"rewritten".to_vec()],
        "the delete's batch replayed into the memtable (the premise)"
    );
    seal_held(&mut db, SealHeld::BeforeWrite);
    write_after(&mut db, &k, Then::Append);
    copy_live(&db, &c1, &c2);
    hold(&db, SealHeld::BeforeWrite, false);
    db.settle().unwrap();
    assert_eq!(
        read_vec(&db, k.as_bytes()),
        vec![b"after-delete".to_vec()],
        "{tag}: the live store reads the write once the seal has landed"
    );
    drop(db);

    holds_the_write(&c2, &opts, &k, Del::Delete, tag);
    for x in [&d, &c1, &c2] {
        let _ = std::fs::remove_dir_all(x);
    }
}

/// The same order under a buffered policy, after a process kill: nothing is
/// acknowledged durable at a commit, but what a crash leaves is a state the
/// store was in. A batch that came after the delete of its first key, and
/// is on the file whole because the next batch filled past it, holds that
/// key with its value wherever a recovery finds the batch.
#[test]
fn a_buffered_crash_never_recovers_a_batch_without_its_first_key() {
    let d = scratch("dur-del-above-max-buffered");
    let c = scratch("dur-del-above-max-buffered-crash");
    let opts = Options {
        sync: supdb::SyncPolicy::EveryN(u32::MAX),
        ..base()
    };
    let mut db = loaded(&d, opts.clone());
    let k = key(500_000);
    delete_and_commit(&mut db, &k, Del::Delete);
    seal_held(&mut db, SealHeld::BeforeWrite);

    // Two batches of hundred-byte values: the first of 1,000, the second of
    // 9,500. Through a direct run the second carries its file past the
    // first 1 MiB write piece, so that piece, the first batch and its
    // marker whole, is on the file while the rest is in the writer's
    // buffer; through the log, both are written at their commits.
    let v = vec![b'v'; 100];
    for i in 0..1_000u32 {
        db.append(key(500_000 + i).as_bytes(), &v);
    }
    db.commit().unwrap();
    for i in 1_000..10_500u32 {
        db.append(key(500_000 + i).as_bytes(), &v);
    }
    db.commit().unwrap();

    copy_live(&db, &d, &c);
    hold(&db, SealHeld::BeforeWrite, false);
    db.settle().unwrap();
    drop(db);

    let r = Db::open(&c, opts.clone()).unwrap();
    assert_eq!(
        read_vec(&r, key(500_999).as_bytes()),
        vec![v.clone()],
        "the first batch after the delete was recovered (the premise)"
    );
    assert_eq!(
        read_vec(&r, k.as_bytes()),
        vec![v.clone()],
        "a recovered batch holds its first key, appended after that key's delete"
    );
    drop(r);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&c);
}

/// Every key of the model read back from `db`.
fn holds_the_model(db: &Reader, model: &BTreeMap<u32, Vec<Vec<u8>>>, tag: &str) {
    for (k, want) in model {
        assert_eq!(
            &read_vec(db, key(*k).as_bytes()),
            want,
            "{tag}: {}",
            key(*k)
        );
    }
}

/// Keys appended between the store's least and its greatest, across
/// several partitions, after `prep` has done whatever it does to the
/// store's greatest: read back live, after a kill, once flushed and
/// merged, and at a reopen. A greatest lowered below the store's keys lets
/// those appends open a direct run, which is cut for keys above every
/// partition and is refused by the merge that meets it below them.
fn appends_below_the_greatest_read_back(
    tag: &str,
    prep: impl FnOnce(&Path, Db, &Options) -> Db,
    deleted: Option<u32>,
) {
    let d = scratch(&format!("dur-del-above-max-{tag}"));
    let c = scratch(&format!("dur-del-above-max-{tag}-crash"));
    // Small seals and partitions that follow them, so a few hundred
    // records make several partitions.
    let opts = Options {
        seal_bytes: 4 << 10,
        l0_trigger: 2,
        partition_bytes: None,
        ..base()
    };
    let mut model: BTreeMap<u32, Vec<Vec<u8>>> = BTreeMap::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for round in 0..6 {
        for k in 0..100 {
            let v = format!("v{round}-{k}").into_bytes();
            db.append(key(k).as_bytes(), &v);
            model.entry(k).or_default().push(v);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.levels().0 > 2, "{tag}: several partitions (the premise)");
    let mut db = prep(&d, db, &opts);
    if let Some(k) = deleted {
        model.insert(k, Vec::new());
    }
    for k in 6..100 {
        db.append(key(k).as_bytes(), b"after");
        model.get_mut(&k).unwrap().push(b"after".to_vec());
    }
    db.commit().unwrap();
    holds_the_model(&db, &model, &format!("{tag}, live"));
    copy_live(&db, &d, &c);
    db.flush().unwrap();
    db.settle().unwrap();
    holds_the_model(&db, &model, &format!("{tag}, flushed and settled"));
    drop(db);
    for (at, what) in [(&d, "reopened"), (&c, "after the kill")] {
        let mut r = Db::open(at, opts.clone()).unwrap();
        holds_the_model(&r, &model, &format!("{tag}, {what}"));
        r.flush().unwrap();
        r.settle().unwrap();
        holds_the_model(&r, &model, &format!("{tag}, {what}, settled"));
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&c);
}

/// A delete below the store's greatest leaves the greatest where it was:
/// the raise is a raise and never a lowering.
#[test]
fn a_delete_below_the_greatest_leaves_it_where_it_was() {
    appends_below_the_greatest_read_back(
        "below",
        |_, mut db, _| {
            db.delete(key(5).as_bytes());
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            db
        },
        Some(5),
    );
}

/// An open takes the store's greatest from its segments' last keys as well
/// as its memtable's: a store reopened from segments alone keeps it.
#[test]
fn an_open_keeps_the_greatest_its_segments_hold() {
    appends_below_the_greatest_read_back(
        "open",
        |d, db, opts| {
            drop(db);
            Db::open(d, opts.clone()).unwrap()
        },
        None,
    );
}

// ---------------------------------------------------------------------
// log-errors: what the log does after the device refuses a write or a
// sync. A failed write is put back -- the file cut to its last good length,
// the batch staged again -- and the next commit writes it as frames a
// replay accepts; a failed fdatasync or fsync of the log is kept, and every
// commit, sync and flush after it answers with it until the store is
// reopened, since Linux reports a writeback error once and a later sync of
// the same file answers `Ok` over pages it never wrote.
// ---------------------------------------------------------------------

/// The words every answer after a kept failure carries, the log's or the
/// segment work's (`Db::lost`).
const KEPT: &str = "the store refuses every commit, sync, flush and settle until it is reopened";

/// `put` and not `append`: an `append` of a key above the store's greatest
/// opens a direct run, whose commits never reach a plain store's log, and
/// `put` stays in the log under the default options.
fn put_commit(db: &mut Db, k: &str, v: &str) -> supdb::Result<()> {
    db.put(k.as_bytes(), v.as_bytes());
    db.commit()
}

fn reads(db: &Reader, k: &str, v: &str, what: &str) {
    assert_eq!(
        read_vec(db, k.as_bytes()),
        vec![v.as_bytes().to_vec()],
        "{what}: {k} reads back once"
    );
}

/// An answer that is the kept error: refused, in its words.
fn inode(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).unwrap().ino()
}

/// The guard a failed directory barrier gives a file (`vault::guard`).
fn guard_of(p: &Path) -> PathBuf {
    let mut g = p.as_os_str().to_os_string();
    g.push(".guard");
    PathBuf::from(g)
}

fn kept(r: supdb::Result<()>, what: &str) {
    match r {
        Ok(()) => panic!("{what}: answered Ok after the log's device error"),
        Err(e) => assert!(
            e.to_string().contains(KEPT),
            "{what}: answered with an error that is not the kept one: {e}"
        ),
    }
}

/// `kept`, of the kind the error that was kept had: a caller that tells
/// a device out of space from one that failed reads the same kind from
/// every answer after it, under the kept answer's own.
fn kept_as(r: supdb::Result<()>, kind: std::io::ErrorKind, what: &str) {
    if let Err(e) = &r {
        assert_eq!(
            e.kind(),
            supdb::ErrorKind::Kept,
            "{what}: a kept answer: {e}"
        );
        assert_eq!(e.as_io().kind(), kind, "{what}: the kept error's kind: {e}");
    }
    kept(r, what);
}

/// `a_failed_write_is_written_again`'s `after` for a record whose seal
/// fails under a cipher, before anything is written.
const SEAL: usize = usize::MAX;

/// A store whose next log write fails after `after` bytes, through `put`,
/// whose batches go to the log alone: the commit answers the error and
/// commits nothing, its batch dropped and read by nothing after it
/// (`Db::commit`); the commits after it are acknowledged, and every one of
/// them reads back live and from a
/// copy of the files, which under `Always` is what a kill and a power cut
/// both leave, the first of them written where the failed batch would have
/// stood. With `reopened`, the store is opened from a kill's copy
/// before the failure, so its log is the file an open appends to
/// (`O_APPEND`), where a write lands at the file's end whatever the
/// cursor says and only the cut back of the file keeps the next one from
/// landing behind the failed write's bytes; otherwise its log is the file
/// the creation made, written at its cursor.
fn a_failed_write_drops_its_batch(tag: &str, opts: Options, after: usize, reopened: bool) {
    let d = scratch(&format!("dur-walwrite-{tag}"));
    let crash = scratch(&format!("dur-walwrite-{tag}-crash"));
    assert!(
        matches!(opts.sync, SyncPolicy::Always),
        "{tag}: the premise"
    );
    let mut db = if reopened {
        let first = scratch(&format!("dur-walwrite-{tag}-first"));
        let mut db = Db::create(&first, opts.clone()).unwrap();
        put_commit(&mut db, "k0", "v0").unwrap();
        copy_live(&db, &first, &d);
        drop(db);
        let _ = std::fs::remove_dir_all(&first);
        let db = Db::open(&d, opts.clone()).unwrap();
        assert_eq!(db.levels(), (0, 0), "{tag}: the log alone holds k0");
        db
    } else {
        let mut db = Db::create(&d, opts.clone()).unwrap();
        put_commit(&mut db, "k0", "v0").unwrap();
        db
    };
    if after == SEAL {
        #[cfg(feature = "cipher")]
        db.fail_next_wal_seal();
        #[cfg(not(feature = "cipher"))]
        unreachable!("{tag}: a sealed log is the cipher's");
    } else {
        db.fail_next_wal_write(after);
    }
    match put_commit(&mut db, "k1", "v1") {
        Ok(()) => panic!("{tag}: the injected write failure is the commit's answer"),
        // A seal that fails is answered before any write is made: the
        // answer is the seal's, not a write's of whatever the seal's
        // buffer held before.
        Err(e) if after == SEAL => assert!(
            e.to_string().contains("seal failed"),
            "{tag}: the commit's answer is the seal's and no write was made: {e}"
        ),
        Err(_) => {}
    }
    let h = db.reader().unwrap();
    assert!(
        read_vec(&h, b"k1").is_empty(),
        "{tag}: a batch whose commit failed is not visible to a handle"
    );
    assert!(
        read_vec(&db, b"k1").is_empty(),
        "{tag}: nor staged, for the writer to read"
    );
    put_commit(&mut db, "k2", "v2").unwrap();
    put_commit(&mut db, "k3", "v3").unwrap();
    for (r, what) in [(&*db, "the writer"), (&h, "a handle")] {
        assert!(
            read_vec(r, b"k1").is_empty(),
            "{tag}, live through {what}: no later commit carried the failed batch"
        );
        reads(r, "k2", "v2", &format!("{tag}, live through {what}"));
    }
    drop(h);
    assert_eq!(
        db.levels(),
        (0, 0),
        "{tag}: nothing sealed, the log alone holds the commits"
    );
    copy_live(&db, &d, &crash);
    drop(db);
    for (at, what) in [(&crash, "the crash"), (&d, "the closed store")] {
        let db = Db::open(at, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {what} opens: {e}"));
        let what = format!("{tag}, {what}");
        reads(&db, "k0", "v0", &format!("{what}: before the failure"));
        assert!(
            read_vec(&db, b"k1").is_empty(),
            "{what}: the batch whose commit failed"
        );
        reads(
            &db,
            "k2",
            "v2",
            &format!("{what}: acknowledged after the failure"),
        );
        reads(
            &db,
            "k3",
            "v3",
            &format!("{what}: acknowledged after the failure"),
        );
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A write that failed whole: nothing of it on the file.
#[test]
fn a_failed_log_write_loses_no_commit_acknowledged_after_it() {
    a_failed_write_drops_its_batch("zero", base(), 0, false);
}

/// A write that put part of the batch on the file and then failed: the
/// prefix on the file and the cursor past it, which is what `write_all`
/// leaves after a short write and a failed one. Cut inside the first
/// frame's header (1, 5) and at the first frame's end (20: a delete frame
/// of a two-byte key is 8 + 8 + 1 + 1 + 2 bytes), which leaves a
/// well-formed record frame in front of whatever is written next.
#[test]
fn a_log_write_that_failed_part_way_loses_no_commit_acknowledged_after_it() {
    for after in [1usize, 5, 20] {
        a_failed_write_drops_its_batch(&format!("part-{after}"), base(), after, false);
    }
}

/// The same cuts in a store reopened before the failure, whose log is
/// appended to (`O_APPEND`): the write after the failure lands at the
/// file's end, so the failed bytes have to be cut off it.
#[test]
fn a_log_write_that_failed_part_way_in_a_reopened_store_loses_no_commit_acknowledged_after_it() {
    for after in [1usize, 5, 20] {
        a_failed_write_drops_its_batch(&format!("reopened-part-{after}"), base(), after, true);
    }
}

/// The same under a cipher, whose log takes a commit's frames as one
/// sealed record: a record cut part way and one never written.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_failed_log_write_loses_no_commit_acknowledged_after_it_under_a_cipher() {
    for after in [0usize, 5, 40] {
        a_failed_write_drops_its_batch(&format!("cipher-{after}"), under_cipher(), after, false);
    }
    for after in [5usize, 40] {
        a_failed_write_drops_its_batch(
            &format!("cipher-reopened-{after}"),
            under_cipher(),
            after,
            true,
        );
    }
}

/// A record that fails to seal under a cipher -- a commit too large for
/// one record -- is a write that failed whole: the seal's buffer holds
/// the record before it, and none of it reaches the file.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_log_record_that_fails_to_seal_loses_no_commit_acknowledged_after_it() {
    a_failed_write_drops_its_batch("cipher-seal", under_cipher(), SEAL, false);
}

/// A commit with nothing staged after a failed one commits nothing: the
/// failed batch is not staged for it. It wrote the failed batch once, and
/// its `Ok` was that batch's durability, the caller's commit of nothing.
#[test]
fn a_commit_with_nothing_staged_after_a_failed_write_commits_nothing() {
    let arms = std::iter::once(("plain", base())).chain(cipher_arm());
    for (tag, opts) in arms {
        let d = scratch(&format!("dur-walwrite-retry-{tag}"));
        let crash = scratch(&format!("dur-walwrite-retry-{tag}-crash"));
        let mut db = Db::create(&d, opts.clone()).unwrap();
        put_commit(&mut db, "k0", "v0").unwrap();
        db.fail_next_wal_write(5);
        assert!(put_commit(&mut db, "k1", "v1").is_err(), "{tag}");
        let (_, _, written) = db.wal_durable();
        db.commit().unwrap();
        assert_eq!(
            db.wal_durable().2,
            written,
            "{tag}: a commit of nothing after the failure wrote nothing"
        );
        copy_live(&db, &d, &crash);
        drop(db);
        let db = Db::open(&crash, opts).unwrap();
        reads(&db, "k0", "v0", tag);
        assert!(
            read_vec(&db, b"k1").is_empty(),
            "{tag}: the failed batch, after a commit of nothing"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&crash);
    }
}

/// Under a cipher an ordered run's commits go to the log as well
/// (`Db::log_run`), and its own file is a memory file until the run
/// closes, so the log is where they are durable. A run's batch whose log
/// write failed is not committed: no handle reads it, since the run's
/// table is marked once the log holds the batch (`SyncPolicy`); and the
/// run's writer has taken the batch and cannot give it back, so the
/// failure is kept: every commit, `sync` and `flush` after it answers it,
/// nothing of the batch is written by any of them, and the store reopened
/// holds the run's commits before it and none of the batch. The batch was
/// marked before its log write once, read from the commit that failed,
/// and written by whichever call came next.
#[cfg(feature = "cipher")]
#[cfg(target_os = "linux")]
fn a_runs_batch_whose_log_write_failed_is_dropped(tag: &str, opts: Options) {
    let d = scratch(&format!("dur-walwrite-run-{tag}"));
    let crash = scratch(&format!("dur-walwrite-run-{tag}-crash"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.append(b"a0", b"v0");
    db.commit().unwrap();
    assert_eq!(db.direct_runs(), (1, 1), "{tag}: the premise, a logged run");
    db.commit().unwrap();
    db.sync().unwrap();
    assert_eq!(
        db.direct_runs(),
        (1, 1),
        "{tag}: a commit and a sync with nothing new write nothing to the log"
    );
    let h = db.reader().unwrap();
    db.fail_next_wal_write(5);
    db.append(b"a1", b"v1");
    assert!(
        db.commit().is_err(),
        "{tag}: the failure is the commit's answer"
    );
    assert!(
        read_vec(&h, b"a1").is_empty(),
        "{tag}: a run's batch whose commit failed is read by no handle"
    );
    assert!(read_vec(&db, b"a1").is_empty(), "{tag}: nor by the writer");
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: a commit of nothing after: {e}"));
    db.sync()
        .unwrap_or_else(|e| panic!("{tag}: a sync after: {e}"));
    db.append(b"a2", b"v2");
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: the next batch in order: {e}"));
    db.flush()
        .unwrap_or_else(|e| panic!("{tag}: a flush after: {e}"));
    assert!(
        read_vec(&h, b"a1").is_empty(),
        "{tag}: nor is it read after them"
    );
    reads(&h, "a0", "v0", &format!("{tag}: reads go on"));
    reads(&h, "a2", "v2", &format!("{tag}: the batch after"));
    drop(h);
    copy_live(&db, &d, &crash);
    drop(db);
    for (at, what) in [(&crash, "a kill's copy"), (&d, "the closed store")] {
        let db = Db::open(at, opts.clone()).unwrap_or_else(|e| panic!("{tag}, {what}: opens: {e}"));
        reads(
            &db,
            "a0",
            "v0",
            &format!("{tag}, {what}: before the failure"),
        );
        reads(&db, "a2", "v2", &format!("{tag}, {what}: the batch after"));
        assert!(
            read_vec(&db, b"a1").is_empty(),
            "{tag}, {what}: a batch whose commit failed"
        );
        drop(db);
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_runs_batch_whose_log_write_failed_under_a_cipher_is_dropped_and_the_store_goes_on() {
    a_runs_batch_whose_log_write_failed_is_dropped("always", under_cipher());
    a_runs_batch_whose_log_write_failed_is_dropped(
        "buffered",
        Options {
            sync: SyncPolicy::EveryN(u32::MAX),
            ..under_cipher()
        },
    );
}

/// The same failure under the buffered policy, acknowledged by a `sync`:
/// a `sync` that returns `Ok` makes everything committed before it
/// durable. The seal `sync` hands the live table to (`adaptive_shape`) is
/// held before it writes anything, so the copy is the crash that falls
/// between the answer and the seal, where the log is the store.
#[test]
fn a_sync_after_a_failed_log_write_makes_every_commit_before_it_durable() {
    let d = scratch("dur-walwrite-sync");
    let crash = scratch("dur-walwrite-sync-crash");
    let opts = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        ..base()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    put_commit(&mut db, "k0", "v0").unwrap();
    db.fail_next_wal_write(0);
    assert!(put_commit(&mut db, "k1", "v1").is_err());
    put_commit(&mut db, "k2", "v2").unwrap();
    put_commit(&mut db, "k3", "v3").unwrap();
    db.hold_seal_landing(true);
    db.sync().unwrap();
    copy_live(&db, &d, &crash);
    db.hold_seal_landing(false);
    drop(db);
    assert!(
        seg_names(&crash).is_empty(),
        "the held seal wrote nothing: the crash's store is its log alone"
    );
    let db = Db::open(&crash, opts).unwrap();
    reads(&db, "k0", "v0", "sync");
    assert!(
        read_vec(&db, b"k1").is_empty(),
        "sync: the batch whose commit failed, which no later commit carried"
    );
    reads(&db, "k2", "v2", "sync: committed before it");
    reads(&db, "k3", "v3", "sync: committed before it");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A failure armed for the log's next write (`Db::fail_next_wal_write`)
/// is that write's whichever file it lands in: a rotation with no write
/// before it -- a seal's -- leaves it armed (`Db::fail_no_wal_write`), and
/// the first commit into the next file takes it. Left on the file the
/// rotation closed, the seam read as taken where no write had failed, and
/// the fuzz held the commit after to a failure nothing owed.
#[test]
fn a_failure_armed_for_the_logs_next_write_goes_with_the_log_across_a_rotation() {
    let d = scratch("dur-walwrite-armed-rot");
    let opts = Options {
        seal_rotates_wal: true,
        ..base()
    };
    for took in [false, true] {
        let _ = std::fs::remove_dir_all(&d);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        put_commit(&mut db, "k0", "v0").unwrap();
        db.fail_next_wal_write(0);
        let rotations = db.seal_waits().wal_rotations;
        db.seal().unwrap();
        assert_eq!(
            db.seal_waits().wal_rotations,
            rotations + 1,
            "the premise: the seal rotated the log, and wrote nothing to it"
        );
        if took {
            let e = put_commit(&mut db, "k1", "v1").unwrap_err();
            assert!(e.to_string().contains("injected"), "{e}");
            assert!(!db.fail_no_wal_write(), "the commit's write took it");
        } else {
            assert!(
                db.fail_no_wal_write(),
                "no write took the failure: it is armed still"
            );
        }
        put_commit(&mut db, "k2", "v2").unwrap();
        reads(&db, "k0", "v0", "armed across a rotation");
        reads(&db, "k2", "v2", "armed across a rotation");
        drop(db);
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// After a failed write the log rotates by size (`seal_rotates_wal` off,
/// the default) before any seal retires the closed file: the store opens,
/// with every acknowledged commit, and with no gap in the sequence across
/// the two files.
#[test]
fn a_store_whose_log_rotated_after_a_failed_write_opens_with_every_acknowledged_commit() {
    let d = scratch("dur-walwrite-rot");
    let crash = scratch("dur-walwrite-rot-crash");
    let opts = Options {
        seal_rotates_wal: false,
        // The log passes `seal_bytes` before the memtable reaches the
        // seal: a frame carries a header beside its key and value, and a
        // `put` a delete frame as well.
        seal_bytes: 64 << 10,
        seal_max_pct: 0,
        ..base()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    put_commit(&mut db, "a0000000", "v").unwrap();
    db.fail_next_wal_write(5);
    assert!(put_commit(&mut db, "a0000001", "v").is_err());
    let val = "x".repeat(100);
    let mut acked: Vec<String> = Vec::new();
    let mut i = 0u32;
    while db.seal_waits().wal_rotations == 0 {
        let k = format!("b{i:07}");
        put_commit(&mut db, &k, &val).unwrap();
        acked.push(k);
        i += 1;
        assert!(i < 10_000, "the log never rotated");
    }
    put_commit(&mut db, "c0000000", &val).unwrap();
    acked.push("c0000000".into());
    assert_eq!(
        db.levels(),
        (0, 0),
        "nothing sealed: the closed file is not retired, the window under test"
    );
    copy_live(&db, &d, &crash);
    drop(db);
    assert!(crash.join("wal-00000000").exists(), "the closed file");
    assert!(
        crash.join("wal-00000001").exists(),
        "the file the rotation began"
    );
    let db = Db::open(&crash, opts).unwrap_or_else(|e| panic!("the crash opens: {e}"));
    reads(&db, "a0000000", "v", "rotation");
    assert!(
        read_vec(&db, b"a0000001").is_empty(),
        "rotation: the batch whose commit failed"
    );
    for k in &acked {
        reads(&db, k, &val, "rotation: acknowledged under Always");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A failed write whose bytes cannot be cut back off the file leaves a
/// log the next write would land behind a stray prefix in: the error is
/// kept, every commit, sync and flush after it answers with it while
/// reads go on, and the store opens again at what its log holds.
#[test]
fn a_failed_write_that_cannot_be_put_back_is_kept_until_the_store_is_reopened() {
    let d = scratch("dur-walwrite-stuck");
    let opts = base();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    put_commit(&mut db, "k0", "v0").unwrap();
    db.fail_next_wal_write(5);
    db.fail_next_wal_cut();
    kept(
        put_commit(&mut db, "k1", "v1"),
        "the commit whose write could not be put back",
    );
    kept(put_commit(&mut db, "k2", "v2"), "a commit after");
    kept(db.sync(), "a sync after");
    kept(db.flush(), "a flush after");
    kept(db.commit(), "a commit after a flush");
    reads(&db, "k0", "v0", "reads go on");
    kept(db.close(), "the close");
    let mut db = Db::open(&d, opts.clone()).unwrap();
    reads(&db, "k0", "v0", "reopened");
    for k in ["k1", "k2"] {
        let got = read_vec(&db, k.as_bytes());
        assert!(got.len() <= 1, "reopened: {k} read back {got:?}");
    }
    put_commit(&mut db, "k4", "v4").expect("a reopened store commits again");
    db.flush().unwrap();
    reads(&db, "k4", "v4", "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Every call that writes the log keeps a write it could not put back,
/// whichever it is: the call answers the kept error, and so does the
/// commit after it; the store opens again at what its log holds.
fn a_stray_write_is_kept(
    tag: &str,
    opts: Options,
    run: bool,
    call: fn(&mut Db) -> supdb::Result<()>,
) {
    let d = scratch(&format!("dur-walwrite-stray-{tag}"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    if run {
        db.append(b"a0", b"v0");
        db.commit().unwrap();
        assert_eq!(db.direct_runs(), (1, 1), "{tag}: the premise, a logged run");
        db.append(b"a1", b"v1");
    } else {
        put_commit(&mut db, "a0", "v0").unwrap();
        db.put(b"a1", b"v1");
    }
    db.fail_next_wal_write(5);
    db.fail_next_wal_cut();
    kept(
        call(&mut db),
        &format!("{tag}: the call whose write could not be put back"),
    );
    // The seam's own premise: the failed write's prefix reached the file,
    // past what the log counts written, as a short write leaves it.
    let (log, _, written) = db.wal_durable();
    assert!(
        std::fs::metadata(&log).unwrap().len() > written,
        "{tag}: the failed write left its bytes on the file"
    );
    db.append(b"a2", b"v2");
    kept(db.commit(), &format!("{tag}: a commit after"));
    kept(db.sync(), &format!("{tag}: a sync after"));
    reads(&db, "a0", "v0", &format!("{tag}: reads go on"));
    drop(db);
    let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{tag}: the store opens again: {e}"));
    reads(&db, "a0", "v0", &format!("{tag}: reopened"));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_write_that_cannot_be_put_back_is_kept_by_a_sync() {
    a_stray_write_is_kept("sync", base(), false, |db| db.sync());
}

#[test]
fn a_write_that_cannot_be_put_back_is_kept_by_a_flush() {
    a_stray_write_is_kept("flush", base(), false, |db| db.flush());
}

#[test]
fn a_write_that_cannot_be_put_back_is_kept_by_a_seal() {
    a_stray_write_is_kept("seal", base(), false, |db| db.seal());
    let rotates = Options {
        seal_rotates_wal: true,
        ..base()
    };
    a_stray_write_is_kept("seal-rotates", rotates, false, |db| db.seal());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_write_that_cannot_be_put_back_is_kept_by_a_runs_commit_under_a_cipher() {
    a_stray_write_is_kept("run", under_cipher(), true, |db| db.commit());
}

/// Under the default policy a commit whose fdatasync failed leaves the
/// store unable to answer `Ok` for anything after it until it is reopened,
/// and an `Ok` that was given anyway is durable: every commit answered
/// `Ok` reads back from the store as a power cut after a later, successful
/// sync of the same file leaves it (`Db::fail_next_wal_sync`). The store
/// is flushed first so its writes after go to the log and not to a direct
/// run (a key below the store's greatest), the path of every update.
fn a_commit_after_a_failed_sync(tag: &str, opts: Options) {
    let d = scratch(&format!("dur-walsync-commit-{tag}"));
    let crash = scratch(&format!("dur-walsync-commit-{tag}-crash"));
    assert!(matches!(opts.sync, SyncPolicy::Always), "the premise");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for c in 0u32..100 {
        db.append(format!("m{c:04}").as_bytes(), &c.to_le_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.append(b"a-acked", b"A");
    db.commit().unwrap();
    db.fail_next_wal_sync();
    db.append(b"b-failed", b"B");
    assert!(
        db.commit().is_err(),
        "{tag}: the injected failure reached the log's sync"
    );
    db.append(b"c-after", b"C");
    let c = db.commit();
    copy_live(&db, &d, &crash);
    drop(db);
    let reopened = Db::open(&crash, opts).expect("a store whose log lost unsynced frames opens");
    assert_eq!(
        read_vec(&reopened, b"a-acked"),
        vec![b"A".to_vec()],
        "{tag}"
    );
    for i in 0u32..100 {
        assert_eq!(
            read_vec(&reopened, format!("m{i:04}").as_bytes()),
            vec![i.to_le_bytes().to_vec()],
            "{tag}: the flushed keys"
        );
    }
    if c.is_ok() {
        assert_eq!(
            read_vec(&reopened, b"c-after"),
            vec![b"C".to_vec()],
            "{tag}: a commit answered Ok after a failed sync of the log is durable"
        );
    }
    kept(c, &format!("{tag}: the commit after a failed sync"));
    drop(reopened);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_commit_answered_ok_after_a_failed_log_sync_survives_a_crash() {
    a_commit_after_a_failed_sync("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_commit_answered_ok_after_a_failed_log_sync_survives_a_crash_under_a_cipher() {
    a_commit_after_a_failed_sync("cipher", under_cipher());
}

/// Under a buffered policy `sync` is the promise: a `sync` after a failed
/// one answers with the failure, and one answered `Ok` would have made
/// every commit before it durable.
#[test]
fn a_sync_answered_ok_after_a_failed_one_makes_every_commit_before_it_durable() {
    let d = scratch("dur-walsync-sync");
    let crash = scratch("dur-walsync-sync-crash");
    let opts = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        ..base()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for c in 0u32..100 {
        db.append(format!("m{c:04}").as_bytes(), &c.to_le_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    for c in 0u32..20 {
        db.append(format!("a{c:04}").as_bytes(), &c.to_le_bytes());
        db.commit().unwrap();
    }
    db.fail_next_wal_sync();
    assert!(
        db.sync().is_err(),
        "the injected failure reached the log's sync"
    );
    let again = db.sync();
    copy_live(&db, &d, &crash);
    drop(db);
    let reopened = Db::open(&crash, opts).expect("a store whose log lost unsynced frames opens");
    for c in 0u32..100 {
        assert_eq!(
            read_vec(&reopened, format!("m{c:04}").as_bytes()),
            vec![c.to_le_bytes().to_vec()],
            "the flushed keys"
        );
    }
    if again.is_ok() {
        for c in 0u32..20 {
            assert_eq!(
                read_vec(&reopened, format!("a{c:04}").as_bytes()),
                vec![c.to_le_bytes().to_vec()],
                "a sync answered Ok after a failed one made the commits before it durable"
            );
        }
    }
    kept(again, "the sync after a failed one");
    drop(reopened);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A write on a condition answers the failure the store keeps, as the
/// commit after it would: once a sync of the log has failed, `put_if` and
/// `delete_if` say so, whatever the key holds, and stage nothing.
#[test]
fn a_write_on_a_condition_answers_the_failure_the_store_keeps() {
    let d = scratch("dur-condwrite-kept");
    let mut db = Db::create(&d, base()).unwrap();
    put_commit(&mut db, "a", "A").unwrap();
    assert!(
        db.put_if(b"b", None, b"B").unwrap(),
        "the premise: it writes"
    );
    db.commit().unwrap();
    db.fail_next_wal_sync();
    let full = std::io::ErrorKind::StorageFull;
    kept_as(
        put_commit(&mut db, "c", "C"),
        full,
        "the commit whose sync failed",
    );
    kept_as(
        db.put_if(b"d", None, b"D").map(|_| ()),
        full,
        "a put on a condition that holds",
    );
    kept_as(
        db.put_if(b"a", Some(b"no"), b"D").map(|_| ()),
        full,
        "a put on a condition that does not",
    );
    kept_as(
        db.delete_if(b"a", Some(b"A")).map(|_| ()),
        full,
        "a delete on a condition that holds",
    );
    reads(&db, "a", "A", "the delete staged nothing");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What a test's failed sync loses (`Db::fail_next_wal_sync`) is what no
/// sync covered: after a reopen, the commits of this life past the open's
/// own sync, and none of those the open read back and made durable.
#[test]
fn a_failed_sync_after_a_reopen_loses_nothing_the_open_made_durable() {
    let d = scratch("dur-walsync-reopened");
    let opts = common::files(base());
    let mut db = Db::create(&d, opts.clone()).unwrap();
    put_commit(&mut db, "a", "A").unwrap();
    db.crash();
    let mut db = Db::open(&d, opts.clone()).unwrap();
    reads(&db, "a", "A", "the premise, replayed");
    db.fail_next_wal_sync();
    assert!(put_commit(&mut db, "b", "B").is_err(), "the premise");
    db.crash();
    let db = Db::open(&d, opts).unwrap();
    reads(&db, "a", "A", "what the open made durable");
    assert!(read_vec(&db, b"b").is_empty(), "what no sync covered");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A failed fdatasync of the log is kept: every commit, sync, flush and
/// transaction after it answers with it while reads go on; the close
/// answers it too and seals nothing; and the store reopens at a prefix of
/// what it acknowledged and commits again.
#[test]
fn a_failed_log_sync_is_kept_until_the_store_is_reopened() {
    let d = scratch("dur-walsync-kept");
    let opts = base();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    put_commit(&mut db, "a", "A").unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    put_commit(&mut db, "b", "B").unwrap();
    db.fail_next_wal_sync();
    let first = put_commit(&mut db, "c", "C");
    // The seam fails the sync as a writeback out of space would.
    let full = std::io::ErrorKind::StorageFull;
    kept_as(first, full, "the commit whose sync failed");
    kept_as(put_commit(&mut db, "d", "D"), full, "a commit after");
    kept_as(db.commit(), full, "a commit of nothing after");
    kept_as(db.sync(), full, "a sync after");
    kept_as(db.flush(), full, "a flush after");
    let mut t = db.begin();
    t.append(b"e", b"E");
    kept_as(t.commit(), full, "a transaction after");
    kept_as(db.seal(), full, "a seal after");
    reads(&db, "a", "A", "reads go on");
    reads(&db, "b", "B", "reads go on");
    // By the levels, which read the same of a store in one file, closed,
    // whose segments no listing of the directory names; and in a store of
    // files by the listing too, which sees a piece sealed and not named.
    let levels = db.levels();
    let segs = (!common::one_file_switch()).then(|| seg_names(&d));
    kept(db.close(), "the close");
    if let Some(segs) = segs {
        assert_eq!(
            seg_names(&d),
            segs,
            "the close under a kept error sealed nothing"
        );
    }
    let mut db = Db::open(&d, opts).unwrap();
    assert_eq!(
        db.levels(),
        levels,
        "the close under a kept error sealed nothing"
    );
    reads(&db, "a", "A", "reopened: flushed");
    reads(&db, "b", "B", "reopened: synced before the failure");
    assert!(
        read_vec(&db, b"c").is_empty(),
        "reopened: the frames the failed sync lost"
    );
    put_commit(&mut db, "f", "F").expect("a reopened store commits again");
    db.sync().expect("and syncs");
    reads(&db, "f", "F", "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

// The held log's failures (`SyncPolicy::Explicit`): the seams above, at
// the writes and the sync a log that holds its commits makes -- a `sync`,
// the cap, a rotation -- and a seal that fails with batches held.

/// A store whose log holds its commits, under a cap a commit of one
/// `HELD_VALUE` stays under and a commit of two crosses.
fn held_opts() -> Options {
    Options {
        sync: SyncPolicy::Explicit,
        wal_hold_bytes: 1000,
        ..base()
    }
}

fn held_value(k: &str) -> String {
    format!("{k}-{}", "h".repeat(600))
}

fn held_commit(db: &mut Db, k: &str) -> supdb::Result<()> {
    put_commit(db, k, &held_value(k))
}

fn held_reads(db: &Reader, k: &str, what: &str) {
    reads(db, k, &held_value(k), what);
}

/// An answer that is an error and not the kept one: a write put back,
/// which the next write of the log makes again.
fn put_back(r: supdb::Result<()>, what: &str) {
    match r {
        Ok(()) => panic!("{what}: answered Ok over the injected write failure"),
        Err(e) => assert!(
            !e.to_string().contains(KEPT),
            "{what}: a write that was put back is kept: {e}"
        ),
    }
}

/// The commit whose batch crosses the cap, and whose spill of every held
/// batch fails after `after` bytes: it answers the error, the batch held
/// before it stays held, and its own batch is dropped (`Db::commit`), seen
/// by no handle and in no held mark. With `then`, a commit after it
/// carries its own batch alone, which is visible, written and, after a
/// `sync`, on a copy of the files beside the batch held before; without,
/// the store is dropped, which writes what it holds, and the open finds
/// the batch held before and not the one whose commit failed.
fn a_failed_spill_at_the_cap(tag: &str, after: usize, then: bool) {
    let d = scratch(&format!("dur-held-cap-{tag}"));
    let crash = scratch(&format!("dur-held-cap-{tag}-crash"));
    let opts = held_opts();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    held_commit(&mut db, "k0").unwrap();
    let h0 = db.wal_held();
    assert!(h0.held > 0 && h0.spills == 0, "{tag}: k0 is held: {h0:?}");
    db.fail_next_wal_write(after);
    put_back(
        held_commit(&mut db, "k1"),
        &format!("{tag}: the commit at the cap"),
    );
    let h1 = db.wal_held();
    assert_eq!(
        (h1.held, h1.spills),
        (h0.held, 0),
        "{tag}: the batch held before stays held, and the failed one is not: {h1:?}"
    );
    let h = db.reader().unwrap();
    assert!(
        read_vec(&h, b"k1").is_empty(),
        "{tag}: a batch whose commit failed is not visible to a handle"
    );
    held_reads(&h, "k0", &format!("{tag}: committed before"));
    assert!(
        read_vec(&db, b"k1").is_empty(),
        "{tag}: nor staged, for the writer to read"
    );
    if then {
        held_commit(&mut db, "k2").unwrap();
        held_commit(&mut db, "k3").unwrap();
        assert!(db.wal_held().spills >= 1, "{tag}: a commit after spilled");
        for (r, what) in [(&*db, "the writer"), (&h, "a handle")] {
            for k in ["k0", "k2", "k3"] {
                held_reads(r, k, &format!("{tag}, live through {what}"));
            }
            assert!(
                read_vec(r, b"k1").is_empty(),
                "{tag}, live through {what}: no later commit carried the failed batch"
            );
        }
        drop(h);
        db.sync().unwrap();
        copy_live(&db, &d, &crash);
        drop(db);
        let db = Db::open(&crash, opts).unwrap();
        for k in ["k0", "k2", "k3"] {
            held_reads(&db, k, &format!("{tag}: synced after the failure"));
        }
        assert!(
            read_vec(&db, b"k1").is_empty(),
            "{tag}: the batch whose commit failed, after the sync"
        );
        drop(db);
    } else {
        drop(h);
        drop(db);
        let db = Db::open(&d, opts).unwrap();
        held_reads(&db, "k0", &format!("{tag}: held, and written by the drop"));
        assert!(
            read_vec(&db, b"k1").is_empty(),
            "{tag}: the batch whose commit failed, committed by nothing after, is in the log"
        );
        drop(db);
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_held_commit_whose_spill_at_the_cap_fails_drops_its_batch() {
    for after in [0usize, 5, 700] {
        a_failed_spill_at_the_cap(&format!("then-{after}"), after, true);
        a_failed_spill_at_the_cap(&format!("dropped-{after}"), after, false);
    }
}

fn held_reads_once(db: &Db, k: &str, v: &str, tag: &str) {
    let mut got = Vec::new();
    db.read_all(k.as_bytes(), |x| got.push(x.to_vec())).unwrap();
    assert_eq!(got, [v.as_bytes().to_vec()], "{tag}: {k}");
}

/// A `sync` whose write of the held batches fails after `after` bytes
/// answers the error and promises nothing; the batches stay held, the
/// commits after it are answered, and the next `sync` writes them and
/// promises every commit before it. A copy taken between the two is a
/// prefix of the commits.
#[test]
fn a_sync_whose_write_of_the_held_log_fails_is_answered_and_made_by_the_next() {
    for after in [0usize, 5, 700] {
        let tag = format!("sync-{after}");
        let d = scratch(&format!("dur-held-{tag}"));
        let crash = scratch(&format!("dur-held-{tag}-crash"));
        let opts = Options {
            wal_hold_bytes: 64 << 10,
            ..held_opts()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        held_commit(&mut db, "k0").unwrap();
        held_commit(&mut db, "k1").unwrap();
        let held = db.wal_held().held;
        db.fail_next_wal_write(after);
        put_back(db.sync(), &format!("{tag}: the sync"));
        assert_eq!(db.wal_held().held, held, "{tag}: every batch still held");
        held_commit(&mut db, "k2").unwrap();
        held_reads(&db, "k1", &tag);
        // A batch committed ahead of the sync stands past the sync's
        // failure, and so does one the sync commits itself.
        for (key, first) in [("staged", true), ("staged by a sync", false)] {
            db.append(key.as_bytes(), b"once");
            if first {
                db.commit().expect("the commit answers for its batch");
            }
            db.fail_next_wal_write(after);
            put_back(db.sync(), &format!("{tag}: a sync over {key}"));
            held_reads_once(&db, key, "once", &tag);
        }
        copy_live(&db, &d, &crash);
        {
            let db = Db::open(&crash, opts.clone()).unwrap();
            let got: Vec<bool> = ["k0", "k1", "k2"]
                .iter()
                .map(|k| !read_vec(&db, k.as_bytes()).is_empty())
                .collect();
            assert!(
                got.windows(2).all(|w| w[0] || !w[1]),
                "{tag}: the copy after a failed sync is a prefix: {got:?}"
            );
        }
        db.sync().unwrap();
        assert_eq!(db.wal_held().held, 0, "{tag}: the sync wrote what was held");
        copy_live(&db, &d, &crash);
        held_commit(&mut db, "k3").expect("a commit after the sync");
        drop(db);
        let db = Db::open(&crash, opts).unwrap();
        for k in ["k0", "k1", "k2"] {
            held_reads(&db, k, &format!("{tag}: promised by the second sync"));
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&crash);
    }
}

/// A batch with a refused write is dropped whole by the call that would have
/// committed it, a `sync` or a `flush` as a `commit`, and only the `commit`'s
/// answer says so: one made after either answers `Ok` over nothing staged.
#[test]
fn a_batch_a_sync_or_a_flush_drops_is_told_by_a_commit_ahead_of_it() {
    type Call = fn(&mut Db) -> supdb::Result<()>;
    let calls: [(&str, Call); 3] = [
        ("commit", |db| db.commit()),
        ("sync", |db| db.sync()),
        ("flush", |db| db.flush()),
    ];
    for (tag, call) in calls {
        let d = scratch(&format!("dur-dropped-{tag}"));
        let mut db = Db::create(&d, held_opts()).unwrap();
        db.append(b"a", b"1");
        db.append(&[b'k'; 65_536], b"refused");
        let e = call(&mut db).expect_err(tag);
        assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{tag}: {e}");
        db.commit().expect("nothing is staged");
        assert!(read_vec(&db, b"a").is_empty(), "{tag}: dropped");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A write of the held batches whose bytes cannot be cut back off the log,
/// at a `sync`, at the cap and at a rotation: kept, and answered by every
/// commit, `sync` and `flush` after it until the store is reopened, which
/// opens at what its log holds.
#[test]
fn a_held_write_that_cannot_be_put_back_is_kept() {
    // Torn inside a frame's header, and whole: a write that lands every
    // byte and then fails leaves the stray bytes ending on a batch's end,
    // where the same batches written again after them would pass their
    // checks and stand as a gap in the sequence.
    for (at, after) in [
        ("sync", 5),
        ("cap", 5),
        ("rotation", 5),
        ("sync", usize::MAX),
        ("cap", usize::MAX),
        ("rotation", usize::MAX),
    ] {
        let d = scratch(&format!("dur-held-stray-{at}-{after}"));
        let opts = if at == "rotation" {
            held_rotating()
        } else {
            held_opts()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        held_commit(&mut db, "k0").unwrap();
        db.sync().unwrap();
        if at == "rotation" {
            fill_past_rotation(&mut db);
        } else {
            held_commit(&mut db, "k1").unwrap();
        }
        db.fail_next_wal_write(after);
        db.fail_next_wal_cut();
        match at {
            "sync" => kept(db.sync(), "the sync whose write could not be put back"),
            "cap" => kept(
                held_commit(&mut db, "k2"),
                "the commit whose spill could not be put back",
            ),
            _ => {
                // The rotation is after the commit's batch is held: the
                // next call answers it.
                held_commit(&mut db, "k2").unwrap();
                assert_eq!(db.seal_waits().wal_rotations, 0, "the rotation failed");
                kept(held_commit(&mut db, "k3"), "the call after the rotation");
            }
        }
        kept(held_commit(&mut db, "k4"), &format!("{at}: a commit after"));
        kept(db.sync(), &format!("{at}: a sync after"));
        kept(db.flush(), &format!("{at}: a flush after"));
        held_reads(&db, "k0", &format!("{at}: reads go on"));
        kept(db.close(), &format!("{at}: the close"));
        let db = Db::open(&d, opts)
            .unwrap_or_else(|e| panic!("{at}, {after}: the store does not open: {e}"));
        held_reads(&db, "k0", &format!("{at}: reopened, synced before"));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store whose log holds its commits and rotates by size, at a size the
/// held batches reach before the memtable seals.
fn held_rotating() -> Options {
    Options {
        sync: SyncPolicy::Explicit,
        seal_rotates_wal: false,
        seal_bytes: 64 << 10,
        seal_max_pct: 0,
        ..base()
    }
}

/// The log's file written past `seal_bytes` by a `sync` of what it held,
/// which rotates nothing: the next commit's batch is held, and the
/// rotation after it spills the batch to the file it committed under.
fn fill_past_rotation(db: &mut Db) {
    let val = "x".repeat(100);
    let mut i = 0u32;
    while db.wal_durable().2 < 64 << 10 {
        put_commit(db, &format!("b{i:07}"), &val).unwrap();
        i += 1;
        if i.is_multiple_of(64) {
            db.sync().unwrap();
        }
        assert!(i < 10_000, "the log never reached its size");
    }
    assert_eq!(db.seal_waits().wal_rotations, 0, "rotated by a sync");
    assert_eq!(db.wal_held().held, 0, "the sync wrote what was held");
}

/// The rotation's spill of the held batches fails, put back: the log stays
/// on the file the batches committed under, the next call answers the
/// failure -- a commit, which commits nothing of its own batch
/// (`Db::commit`) -- and the rotation after it writes them there; a `sync`
/// then promises every commit acknowledged, on both files.
#[test]
fn a_held_rotation_whose_write_fails_stays_on_its_file_and_is_answered_by_the_next_call() {
    let d = scratch("dur-held-rot");
    let crash = scratch("dur-held-rot-crash");
    let opts = held_rotating();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    fill_past_rotation(&mut db);
    let live = db.wal_durable().0;
    db.fail_next_wal_write(5);
    held_commit(&mut db, "r0").expect("the commit before the rotation holds its batch");
    assert_eq!(db.seal_waits().wal_rotations, 0, "the rotation failed");
    assert_eq!(
        db.wal_durable().0,
        live,
        "on the file the batch committed under"
    );
    assert!(db.wal_held().held > 0, "r0 is still held");
    put_back(
        held_commit(&mut db, "r1"),
        "the call after the failed rotation",
    );
    assert!(
        read_vec(&db, b"r1").is_empty(),
        "the commit that answered the rotation's failure committed nothing"
    );
    held_commit(&mut db, "r2").unwrap();
    assert_eq!(db.seal_waits().wal_rotations, 1, "the rotation made again");
    for k in ["r0", "r2"] {
        held_reads(&db, k, "live");
    }
    db.sync().unwrap();
    copy_live(&db, &d, &crash);
    drop(db);
    let db = Db::open(&crash, opts).unwrap();
    for k in ["r0", "r2"] {
        held_reads(&db, k, "synced across the rotation");
    }
    assert!(
        read_vec(&db, b"r1").is_empty(),
        "the batch whose commit answered the failure, across the rotation"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A failed fdatasync of the held log at a `sync`, after the sync wrote
/// what was held: kept, and every commit, `sync`, `flush`, transaction and
/// seal after it answers it, of its kind, while reads go on; the close
/// answers it; and the store reopens at what a `sync` promised before the
/// failure, the frames the failure lost gone, and commits again.
#[test]
fn a_failed_sync_of_the_held_log_is_kept_until_the_store_is_reopened() {
    let d = scratch("dur-held-synckept");
    let opts = Options {
        wal_hold_bytes: 64 << 10,
        ..held_opts()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    held_commit(&mut db, "a").unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    held_commit(&mut db, "b").unwrap();
    db.sync().unwrap();
    held_commit(&mut db, "c").unwrap();
    held_commit(&mut db, "d").unwrap();
    assert!(db.wal_held().held > 0, "the premise: c and d are held");
    db.fail_next_wal_sync();
    let full = std::io::ErrorKind::StorageFull;
    kept_as(db.sync(), full, "the sync whose fdatasync failed");
    assert_eq!(
        db.wal_held().held,
        0,
        "the failed sync wrote what was held before its fdatasync"
    );
    kept_as(held_commit(&mut db, "e"), full, "a commit after");
    kept_as(db.commit(), full, "a commit of nothing after");
    kept_as(db.sync(), full, "a sync after");
    kept_as(db.flush(), full, "a flush after");
    let mut t = db.begin();
    t.append(b"f", b"F");
    kept_as(t.commit(), full, "a transaction after");
    kept_as(db.seal(), full, "a seal after");
    for k in ["a", "b", "c", "d"] {
        held_reads(&db, k, "reads go on");
    }
    kept(db.close(), "the close");
    let mut db = Db::open(&d, opts).unwrap();
    held_reads(&db, "a", "reopened: flushed");
    held_reads(&db, "b", "reopened: synced before the failure");
    for k in ["c", "d", "e"] {
        assert!(
            read_vec(&db, k.as_bytes()).is_empty(),
            "reopened: {k}, which the failed sync lost"
        );
    }
    held_commit(&mut db, "g").expect("a reopened store commits again");
    db.sync().expect("and syncs");
    held_reads(&db, "g", "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A seal whose data fsync fails after its publish, with batches held: its
/// publish covers their records in the live state, but no manifest on the
/// device names its segments, so it drops none of the batches it would
/// have covered, however many commits look at the log meanwhile. The
/// failure is kept (`Db::lost`): every commit, `flush`, `settle` and
/// `sync` after it answers it, and a batch staged again is refused. The
/// close writes what the log held, and a power cut that then takes the
/// seal's segment whole leaves every commit acknowledged before the
/// failure in the log, and none after it.
#[test]
fn a_failed_seal_drops_no_held_batch_it_would_have_covered() {
    let d = scratch("dur-held-seal");
    let crash = scratch("dur-held-seal-crash");
    // A store of files: it cuts the seal's piece by its name.
    let opts = common::files(Options {
        wal_hold_bytes: 64 << 10,
        ..held_opts()
    });
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let before = seg_names(&d);
    // Written high to low, so the seal is the memtable's and the log
    // holds the writes, not a direct run's.
    let keys: Vec<String> = (0..20u32).rev().map(key).collect();
    for k in &keys {
        held_commit(&mut db, k).unwrap();
    }
    db.hold_seal_sync(true);
    db.seal().unwrap();
    wait_for("the seal before its fsync", || {
        db.seals_at_landing_hold() > 0
    });
    let piece = seg_names(&d)
        .into_iter()
        .find(|n| !before.contains(n))
        .expect("the seal's piece");
    // Commits beside the held seal: each looks at what the log may drop.
    let after: Vec<String> = (100..110u32).map(key).collect();
    for k in &after {
        held_commit(&mut db, k).unwrap();
    }
    let held = db.wal_held();
    assert!(held.held > 0 && held.dropped == 0, "the premise: {held:?}");
    db.fail_next_seal_sync();
    db.hold_seal_sync(false);
    wait_for("the seal's end", || !db.in_flight().0);
    assert!(
        !db.seal_sync_fault_pending(),
        "the seal's fsync was failed; the case was reached"
    );
    // The first commit after a failure the segment work met on its own
    // answers it and commits nothing (`Db::commit`), and so does every
    // call after it: the failure is kept until the store is reopened.
    let fsync = "a test failed this seal's fsync";
    ss_wedged(held_commit(&mut db, "z"), fsync, "the commit after");
    assert!(read_vec(&db, b"z").is_empty(), "and its batch is dropped");
    ss_wedged(held_commit(&mut db, "z"), fsync, "the batch staged again");
    assert!(read_vec(&db, b"z").is_empty(), "and its batch is dropped");
    let h = db.wal_held();
    assert_eq!(h.dropped, 0, "the failed seal dropped held batches: {h:?}");
    ss_wedged(db.flush(), fsync, "the flush");
    ss_wedged(db.settle(), fsync, "the settle");
    ss_wedged(db.sync(), fsync, "the sync");
    ss_wedged(db.commit(), fsync, "a commit with nothing staged");
    for k in keys.iter().chain(&after) {
        held_reads(&db, k, "reads go on behind the kept failure");
    }
    drop(db);
    copy_closed(&d, &crash);
    // The power cut: the piece's data, which no fsync that succeeded
    // covered, is lost whole.
    std::fs::OpenOptions::new()
        .write(true)
        .open(crash.join(&piece))
        .unwrap()
        .set_len(0)
        .unwrap();
    let db = Db::open(&crash, opts).unwrap();
    for k in keys.iter().chain(&after) {
        held_reads(&db, k, "held behind the failed seal, then closed");
    }
    assert!(
        read_vec(&db, b"z").is_empty(),
        "the batch every commit after the failure refused"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A seal's failure the segment work meets on its own turn is kept from
/// the first commit after it, whichever moment of that turn the commit
/// comes in: held past the landing that failed, the seal counted out of
/// those in flight and the turn's rest to come (`Db::hold_failed_seal_collect`),
/// the commit answers the failure and commits nothing, its batch dropped
/// and read by nothing, and every commit, `sync`, `flush` and `settle`
/// after it answers it until the store is reopened (`Db::lost`); and
/// before the failure, with the seal held ahead of its fsync, a commit
/// answers `Ok` and its batch is the log's as its policy makes it. Under
/// the default policy and the held log. The batch once stayed staged, and
/// a `sync` after the failure wrote it and promised it; then the commits
/// after the first answered `Ok`.
#[test]
fn a_seal_failed_on_the_segment_works_turn_is_kept_from_the_first_commit_after_it() {
    for (tag, opts) in [("default", base()), ("held", held_opts())] {
        // A store of files: the power cut takes the seal's piece by name.
        let opts = common::files(Options {
            wal_hold_bytes: 64 << 10,
            ..opts
        });
        let d = scratch(&format!("dur-seal-turn-{tag}"));
        let crash = scratch(&format!("dur-seal-turn-{tag}-crash"));
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let before = seg_names(&d);
        // High to low: the memtable's seal, the log holding the writes.
        let keys: Vec<String> = (0..20u32).rev().map(key).collect();
        for k in &keys {
            held_commit(&mut db, k).unwrap();
        }
        db.hold_seal_sync(true);
        db.seal().unwrap();
        wait_for("the seal before its fsync", || {
            db.seals_at_landing_hold() > 0
        });
        let piece = seg_names(&d)
            .into_iter()
            .find(|n| !before.contains(n))
            .expect("the seal's piece");
        // Before the failure: answered Ok.
        held_commit(&mut db, "before").expect("a commit before the seal's failure");
        db.hold_failed_seal_collect(true);
        db.fail_next_seal_sync();
        db.hold_seal_sync(false);
        wait_for("the seal counted out, the turn held after it", || {
            !db.in_flight().0
        });
        assert!(!db.seal_sync_fault_pending(), "{tag}: the case was reached");
        assert!(db.seals_wedged(), "{tag}: the queue stopped");
        // Inside the turn, after the failure: answered.
        let e = held_commit(&mut db, "after")
            .err()
            .unwrap_or_else(|| panic!("{tag}: a commit after the seal's failure answered Ok"));
        assert!(e.to_string().contains("fsync"), "{tag}: {e}");
        let h = db.reader().unwrap();
        assert!(
            read_vec(&h, b"after").is_empty(),
            "{tag}: the batch its commit answered is seen"
        );
        assert!(
            read_vec(&db, b"after").is_empty(),
            "{tag}: the batch its commit answered is still staged"
        );
        db.hold_failed_seal_collect(false);
        let fsync = "a test failed this seal's fsync";
        ss_wedged(db.sync(), fsync, &format!("{tag}: the sync after"));
        assert!(
            read_vec(&h, b"after").is_empty(),
            "{tag}: the sync after wrote the batch its commit answered"
        );
        drop(h);
        ss_wedged(
            held_commit(&mut db, "again"),
            fsync,
            &format!("{tag}: a commit after it"),
        );
        ss_wedged(db.sync(), fsync, &format!("{tag}: and its sync"));
        ss_wedged(db.flush(), fsync, &format!("{tag}: a flush"));
        ss_wedged(db.settle(), fsync, &format!("{tag}: a settle"));
        for k in keys.iter().map(String::as_str).chain(["before"]) {
            held_reads(&db, k, &format!("{tag}: reads go on"));
        }
        drop(db);
        copy_closed(&d, &crash);
        std::fs::OpenOptions::new()
            .write(true)
            .open(crash.join(&piece))
            .unwrap()
            .set_len(0)
            .unwrap();
        let db = Db::open(&crash, opts).unwrap();
        for k in keys.iter().map(String::as_str).chain(["before"]) {
            held_reads(&db, k, &format!("{tag}: after the power cut"));
        }
        for k in ["after", "again"] {
            assert!(
                read_vec(&db, k.as_bytes()).is_empty(),
                "{tag}: {k}, a batch whose commit answered the failure, after the power cut"
            );
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&crash);
    }
}

/// A buffered store whose log has rotated by size with frames no sync had
/// covered: a loose file, synced by the first sync after it, behind the
/// directory fsync the new file's name is owed.
/// `rotated_loose`'s store's options.
fn rotated_loose_opts() -> Options {
    Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        seal_rotates_wal: false,
        seal_bytes: 64 << 10,
        seal_max_pct: 0,
        ..base()
    }
}

fn rotated_loose(tag: &str) -> (PathBuf, Db) {
    rotated_loose_with(tag, rotated_loose_opts())
}

fn rotated_loose_with(tag: &str, opts: Options) -> (PathBuf, Db) {
    let d = scratch(&format!("dur-walsync-{tag}"));
    let mut db = Db::create(&d, opts).unwrap();
    let val = "x".repeat(100);
    let mut i = 0u32;
    while db.seal_waits().wal_rotations == 0 {
        put_commit(&mut db, &format!("b{i:07}"), &val).unwrap();
        i += 1;
        assert!(i < 10_000, "the log never rotated");
    }
    assert!(
        db.seal_waits().rotated_unsynced > 0,
        "{tag}: a loose rotation"
    );
    (d, db)
}

/// A failed fdatasync of a loose log file is kept.
#[test]
fn a_failed_sync_of_a_loose_log_file_is_kept() {
    let (d, mut db) = rotated_loose("loose");
    db.fail_next_loose_wal_sync();
    assert!(
        db.sync().is_err(),
        "the injected failure reached the loose file"
    );
    kept(db.sync(), "the sync after");
    kept(put_commit(&mut db, "z", "Z"), "a commit after");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A failed fsync of the directory a rotation owes its new log file, where
/// the sync by policy owes it, is never retried: the live log file and the
/// files rotations closed loose are given guards (`Db::dir_guards`) and the
/// directory is synced again, which makes the barrier, and the sync and
/// the writes after it answer `Ok`.
#[test]
fn a_failed_sync_of_the_log_directory_is_made_by_a_guard() {
    let (d, mut db) = rotated_loose("dir");
    let live = db.wal_durable().0;
    db.fail_next_wal_dir_sync();
    Db::trace_dir_io(&d, true);
    db.sync()
        .unwrap_or_else(|e| panic!("the barrier made by its guards: {e}"));
    let calls = Db::trace_dir_io(&d, false);
    assert_eq!(
        calls.iter().filter(|(what, _)| *what == "sync_dir").count(),
        1,
        "the directory synced again after the guards, and once: {calls:?}"
    );
    assert!(db.dir_guards() >= 1, "the names were guarded");
    assert!(Db::is_guarded(&live), "the live log file stands guarded");
    assert_eq!(
        inode(&live),
        inode(&guard_of(&live)),
        "the guard is a second entry for the live log file"
    );
    put_commit(&mut db, "z", "Z").unwrap();
    db.sync().unwrap();
    // A crash that kept both entries: the open keeps the guard beside the
    // live log file, whose own entry is no more durable for the crash.
    db.crash();
    let mut db = Db::open(&d, rotated_loose_opts()).unwrap();
    assert!(Db::is_guarded(&live), "a guard an open finds is kept");
    assert!(guard_of(&live).exists(), "and left on disk");
    assert_eq!(read_vec(&db, b"z"), vec![b"Z".to_vec()]);
    // The file goes once the log has rotated past it and a durable
    // segment covers it, its guard first.
    let val = "x".repeat(100);
    let mut i = 0u32;
    while db.seal_waits().wal_rotations == 0 {
        put_commit(&mut db, &format!("c{i:07}"), &val).unwrap();
        i += 1;
        assert!(i < 100_000, "the log never rotated");
    }
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(!live.exists(), "the log file retired");
    assert!(!guard_of(&live).exists(), "and its guard with it");
    assert!(!Db::is_guarded(&live));
    drop(db);
    // A power cut that took the live file's own entry and kept its guard
    // opens with the name given back.
    let (d2, mut db) = rotated_loose("dir-lost");
    let live = db.wal_durable().0;
    db.fail_next_wal_dir_sync();
    db.sync().unwrap();
    put_commit(&mut db, "z", "Z").unwrap();
    db.crash();
    std::fs::remove_file(&live).unwrap();
    let db = Db::open(&d2, rotated_loose_opts()).unwrap();
    assert!(live.exists(), "the guard gave the log file its name back");
    assert!(!guard_of(&live).exists());
    assert_eq!(
        read_vec(&db, b"z"),
        vec![b"Z".to_vec()],
        "the commit after the barrier"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&d2);
}

/// Several log files guarded, and a power cut that took the entries of some
/// and not the live one's: the open lists each file once, beside however many
/// names of other kinds, and the live log stands past the landing that covers
/// it, with what is committed behind it.
#[test]
fn guards_of_some_log_files_alone_give_back_theirs_and_list_no_file_twice() {
    let (d, mut db) = rotated_loose("some-guards");
    let val = "x".repeat(100);
    let logs = |d: &Path| -> Vec<PathBuf> {
        let mut logs: Vec<PathBuf> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("wal-"))
            .collect();
        logs.sort();
        logs
    };
    db.hold_seal_landing(true);
    let mut i = 0;
    while logs(&d).len() < 4 {
        put_commit(&mut db, &format!("c{i:07}"), &val).unwrap();
        i += 1;
        assert!(i < 10_000, "the log never rotated");
    }
    db.crash();
    let ids = logs(&d);
    for others in 0..9 {
        for lost in 1..ids.len() {
            let tag = format!("{others} other names, {lost} lost");
            let e = scratch("dur-some-guards-of");
            std::fs::create_dir_all(&e).unwrap();
            for f in std::fs::read_dir(&d).unwrap() {
                let f = f.unwrap().path();
                std::fs::copy(&f, e.join(f.file_name().unwrap())).unwrap();
            }
            let at = |p: &PathBuf| e.join(p.file_name().unwrap());
            for (n, p) in ids.iter().enumerate() {
                std::fs::hard_link(at(p), guard_of(&at(p))).unwrap();
                if n < lost {
                    std::fs::remove_file(at(p)).unwrap();
                }
            }
            // Of nobody's, passed over and counted in the listing.
            for n in 0..others {
                std::fs::write(e.join(format!("note-{n}")), b"").unwrap();
            }
            let mut db =
                Db::open(&e, rotated_loose_opts()).unwrap_or_else(|x| panic!("{tag}: {x}"));
            put_commit(&mut db, "z0", "Z").unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            let live = db.wal_durable().0;
            assert!(live.exists(), "{tag}: the live log removed");
            put_commit(&mut db, "z1", "Z").unwrap();
            db.sync().unwrap();
            db.crash();
            let db = Db::open(&e, rotated_loose_opts()).unwrap_or_else(|x| panic!("{tag}: {x}"));
            for k in [&b"z0"[..], b"z1"] {
                assert_eq!(read_vec(&db, k), [b"Z"], "{tag}");
            }
            drop(db);
            let _ = std::fs::remove_dir_all(&e);
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The same under a cipher, whose log files pass to the store's directory
/// under their own names, and their guards with them: a power cut that
/// took the live log file's entry and kept its guard opens with every
/// commit after the barrier.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_failed_sync_of_the_log_directory_under_a_cipher_is_made_by_a_guard() {
    let d = scratch("dur-walsync-dir-cipher");
    let opts = Options {
        encryption: under_cipher().encryption,
        ..rotated_loose_opts()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let val = "x".repeat(100);
    let mut i = 0u32;
    while db.seal_waits().wal_rotations == 0 {
        put_commit(&mut db, &format!("b{i:07}"), &val).unwrap();
        i += 1;
        assert!(i < 10_000, "the log never rotated");
    }
    db.fail_next_wal_dir_sync();
    db.sync()
        .unwrap_or_else(|e| panic!("the barrier made by its guards: {e}"));
    put_commit(&mut db, "z", "Z").unwrap();
    db.sync().unwrap();
    // The names are read while no seal is in flight: a seal's landing
    // retires a closed log file at a time nothing here waits for.
    assert!(
        !db.in_flight().0,
        "premise: no seal in flight at the read of the log's names"
    );
    let guards: Vec<String> = std::fs::read_dir(&d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("wal-") && n.ends_with(".guard"))
        .collect();
    assert!(
        !guards.is_empty(),
        "the live log file's guard is in the store's directory"
    );
    // A crash under a cipher is a drop: the store's memory files go with it.
    drop(db);
    for g in &guards {
        std::fs::remove_file(d.join(g.trim_end_matches(".guard"))).unwrap();
    }
    let db = Db::open(&d, opts).unwrap();
    for g in &guards {
        assert!(
            d.join(g.trim_end_matches(".guard")).exists(),
            "{g} gave its name back"
        );
    }
    assert_eq!(
        read_vec(&db, b"z"),
        vec![b"Z".to_vec()],
        "the commit after the barrier"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Where the guards cannot be made either -- a link refused, or the
/// directory's fsync after them -- the failure is kept: every sync and
/// commit after answers it, and the reads go on.
#[test]
fn a_failed_sync_of_the_log_directory_whose_guard_fails_is_kept() {
    for link in [true, false] {
        let (d, mut db) = rotated_loose(&format!("dirguard-{link}"));
        put_commit(&mut db, "a", "A").unwrap();
        db.fail_next_wal_dir_sync();
        db.fail_next_dir_guard(link);
        assert!(
            db.sync().is_err(),
            "link {link}: the barrier and its guard both failed"
        );
        kept(db.sync(), "the sync after");
        kept(put_commit(&mut db, "z", "Z"), "a commit after");
        assert_eq!(
            read_vec(&db, b"a"),
            vec![b"A".to_vec()],
            "link {link}: the reads go on"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A loose log file a landing retires between the list of the names a
/// failed directory barrier owes and the guard's link: the segment work
/// notes its name before it unlinks it (`Shared::note_retired`), so the
/// link's `NotFound` is a name no barrier is owed, and the sync answers
/// `Ok`. The same file removed by someone else is a name lost, which
/// nothing covers: kept. The arm test's leg found the first under its
/// load (`a_sync_with_a_run_open_pays_the_log_directorys_barrier`): the
/// landing's unlink between the store's look and its link, which the
/// store read as a guard failed and kept.
#[test]
fn a_loose_log_file_retired_before_its_guard_needs_no_name() {
    for by_store in [true, false] {
        let d = scratch(&format!("dur-walsync-retired-{by_store}"));
        let mut db = Db::create(&d, rotated_loose_opts()).unwrap();
        // The landing held, so the loose file stands until the seam.
        db.hold_seal_landing(true);
        let val = "x".repeat(100);
        let mut i = 0u32;
        while db.seal_waits().wal_rotations == 0 {
            put_commit(&mut db, &format!("b{i:07}"), &val).unwrap();
            i += 1;
            assert!(i < 10_000, "the log never rotated");
        }
        let logs = || -> Vec<String> {
            std::fs::read_dir(&d)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("wal-") && !n.contains('.'))
                .collect()
        };
        let before = logs();
        assert!(
            before.len() >= 2,
            "{by_store}: premise: a loose log file beside the live one: {before:?}"
        );
        let guards = db.dir_guards();
        db.fail_next_wal_dir_sync();
        db.take_guarded_names(by_store);
        let r = db.sync();
        assert!(
            logs().len() < before.len(),
            "{by_store}: premise: the seam took a loose log file: {:?}",
            logs()
        );
        if by_store {
            r.unwrap_or_else(|e| panic!("a file the store retired read as a guard failed: {e}"));
            assert!(
                db.dir_guards() > guards,
                "the live log file was guarded all the same"
            );
            put_commit(&mut db, "z", "Z").unwrap();
            db.sync().unwrap();
        } else {
            let e = r.expect_err("a loose log file nobody covers, gone, is kept");
            assert!(
                e.to_string().contains("could not be guarded"),
                "the refusal says why: {e}"
            );
            kept(db.sync(), "the sync after");
        }
        db.hold_seal_landing(false);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The same where a rotation under `Always` owes the barrier itself: the
/// rotation's barrier fails and is made by its guards, and the commits
/// after it answer `Ok`; where the guards fail too, everything after the
/// commit that rotated answers the kept error.
#[test]
fn a_failed_sync_of_the_log_directory_at_a_rotation_is_made_by_a_guard() {
    for guard_fails in [false, true] {
        let d = scratch(&format!("dur-walsync-dir-always-{guard_fails}"));
        let opts = Options {
            seal_rotates_wal: false,
            seal_bytes: 64 << 10,
            seal_max_pct: 0,
            ..base()
        };
        let mut db = Db::create(&d, opts).unwrap();
        db.fail_next_wal_dir_sync();
        if guard_fails {
            db.fail_next_dir_guard(true);
        }
        let val = "x".repeat(100);
        let mut i = 0u32;
        let mut failed = false;
        while db.seal_waits().wal_rotations == 0 {
            failed |= put_commit(&mut db, &format!("b{i:07}"), &val).is_err();
            i += 1;
            assert!(i < 10_000, "the log never rotated");
        }
        if guard_fails {
            let after = put_commit(&mut db, "y", "Y");
            assert!(failed || after.is_err(), "the rotation's error");
            kept(put_commit(&mut db, "z", "Z"), "a commit after");
            kept(db.sync(), "a sync after");
        } else {
            assert!(!failed, "the rotation's barrier made by its guards");
            assert!(db.dir_guards() >= 1, "the new log file was guarded");
            put_commit(&mut db, "z", "Z").unwrap();
            db.sync().unwrap();
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

// ---------------------------------------------------------------------
// run-errors: what a direct run does after the device refuses a write or
// a sync of its file, which is the run's own log. A failed write leaves
// the batch owed: every byte of it stays with the writer, nothing on the
// file past what the file is known good to counts, and the next commit,
// commit of nothing or sync writes it again at that offset before it
// answers `Ok`. A failed fdatasync of the run's file -- the commit's own
// or the helper thread's behind the writer -- is kept, as the log's is,
// and never retried: not by a later sync, and not by the run's close.
// ---------------------------------------------------------------------

/// The run's arms (`bench/src/engines.rs`): each keeps an older shape of
/// the run alive, and each reaches the writes these tests fail.
/// `run_arms` under each policy: one that syncs every commit, one that
/// syncs none of a test's, and the held log, its run's commits waiting for a
/// whole write piece, of `HELD_PIECE` here, and written as they return
/// (`Options::held_runs_whole`).
fn run_policy_arms() -> Vec<(String, Options)> {
    let mut out = Vec::new();
    for (tag, o) in run_arms() {
        for (p, sync) in [
            ("always", SyncPolicy::Always),
            ("everyn", SyncPolicy::EveryN(1000)),
            ("explicit", SyncPolicy::Explicit),
        ] {
            out.push((format!("{tag}-{p}"), Options { sync, ..o.clone() }));
        }
        let each = Options {
            sync: SyncPolicy::Explicit,
            held_runs_whole: false,
            ..o.clone()
        };
        out.push((format!("{tag}-explicit-each"), each));
    }
    for (_, o) in &mut out {
        if waits_for_a_piece(o) {
            o.segment.write_piece = HELD_PIECE;
        }
    }
    out
}

/// The write piece of a held run whose test is to cross one.
const HELD_PIECE: usize = 4096;

/// Whether a run's commits wait for a whole write piece under `o`.
fn waits_for_a_piece(o: &Options) -> bool {
    o.sync == SyncPolicy::Explicit && o.held_runs_whole
}

/// Records behind `k2` and before `k3` in the staged batch, past a write
/// piece of `HELD_PIECE`, so that the commit of a run that waits for one
/// writes.
fn past_a_piece(db: &mut Db) {
    for i in 0..100 {
        db.append(format!("k2-{i:03}").as_bytes(), &[b'p'; 100]);
    }
}

fn run_arms() -> Vec<(&'static str, Options)> {
    let d = Options::default;
    vec![("default", d())]
}

/// The open run's temp file in `d`: the run's own log until it closes.
/// The next run's file may stand beside it under a temp name of the same
/// shape: the writer reserves the next run's id as a run begins, and the
/// segment work makes that file at the first landing that syncs the
/// directory after (`Options::run_spare`), which may fall before the
/// test names the run's file. The first version took the first temp name
/// the listing gave, and where the next run's file stood and the listing
/// gave it first -- ext4 lists a small directory in the order of its
/// names' hashes, which the filesystem's seed fixes, and tmpfs newest
/// first -- a test named that file: a wait for the run's file's link that
/// never came, or the run's name and its inode taken from two files.
/// Every temp name of a run is below the next run's id, and the open
/// run's is the greatest of them (a closed run's stays until the manifest
/// names its segment), so the next run's file, where the store says it is
/// made, is the greatest name and is passed over. The store's word is
/// read on both sides of the listing, and the listing taken again where
/// the file was made inside it.
fn run_tmp_name(db: &Db, d: &Path) -> std::ffi::OsString {
    loop {
        let before = db.run_spare_state();
        let mut runs: Vec<(u64, std::ffi::OsString)> = std::fs::read_dir(d)
            .unwrap()
            .filter_map(|e| {
                let n = e.unwrap().file_name();
                let id = n
                    .to_str()?
                    .strip_prefix("direct-")?
                    .strip_suffix(".tmp")?
                    .parse()
                    .ok()?;
                Some((id, n))
            })
            .collect();
        if db.run_spare_state() != before {
            continue;
        }
        runs.sort();
        // 2: the next run's file made and its name synced; 4: made, its
        // name behind no sync yet.
        if matches!(before, 2 | 4) {
            let (_, spare) = runs
                .pop()
                .expect("the next run's file the store says it made");
            assert_eq!(
                std::fs::metadata(d.join(&spare)).unwrap().len(),
                0,
                "the next run's file, {spare:?}, is empty until a run begins in it"
            );
        }
        return runs.pop().expect("an open run's temp file").1;
    }
}

/// A power cut of a store whose run is open: its files copied from `d` to
/// `crash`, every name of the run's file (`ino`) cut to what an fdatasync
/// covered (`synced`), and the log to its synced length.
fn power_cut(db: &Db, d: &Path, crash: &Path, ino: u64, synced: u64) {
    use std::os::unix::fs::MetadataExt;
    let (log, log_synced, _) = db.wal_durable();
    copy_live(db, d, crash);
    for e in std::fs::read_dir(d).unwrap() {
        let e = e.unwrap();
        if e.metadata().map(|m| m.ino()).ok() == Some(ino) {
            // A name the file was given after the copy was taken (a
            // closed run's piece name) is no part of the cut.
            if let Ok(f) = std::fs::OpenOptions::new()
                .write(true)
                .open(crash.join(e.file_name()))
            {
                f.set_len(synced).unwrap();
            }
        }
    }
    if let Some(name) = log.file_name() {
        if let Ok(f) = std::fs::OpenOptions::new()
            .write(true)
            .open(crash.join(name))
        {
            f.set_len(log_synced).unwrap();
        }
    }
}

fn run_ino(db: &Db, d: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(d.join(run_tmp_name(db, d)))
        .unwrap()
        .ino()
}

/// A power cut of `d` into `cut` once a run's batch was dropped: the
/// store copied, the run's file of inode `ino` -- under its temp name,
/// its seal held -- cut to what the last fdatasync of it that returned
/// covered: the drop's own cut where it made one, read from the calls
/// the store made (`Db::traced_log_syncs`, on since `real_d`'s trace was
/// asked), and otherwise `synced`, the writer's last; and the live log to
/// what its syncs covered (`power_cut`). The trace is asked off.
fn rw_power_cut(
    db: &Db,
    d: &Path,
    real_d: &Path,
    cut: &Path,
    name: &std::ffi::OsStr,
    ino: u64,
    synced: u64,
) {
    let cut_at = Db::traced_log_syncs(real_d)
        .into_iter()
        .filter(|(p, _)| p.file_name() == Some(name))
        .map(|(_, len)| len)
        .next_back();
    let _ = Db::trace_dir_io(real_d, false);
    power_cut(db, d, cut, ino, cut_at.unwrap_or(synced));
}

fn injected(r: supdb::Result<()>, what: &str) {
    match r {
        Ok(()) => panic!("{what}: answered Ok over the run's failed write"),
        Err(e) => assert!(
            e.to_string().contains("injected"),
            "{what}: answered with an error that is not the device's: {e}"
        ),
    }
}

/// A run's commit whose write of the run's file fails commits nothing and
/// costs nothing more: the commit answers the device's error once, no
/// handle reads its batch under any isolation, the run's file is cut back
/// to its last commit and the run closed (`Db::unwrite_run_batch`), and
/// the store goes on -- a commit of nothing, a `sync`, the next batch in
/// order and a `flush` all answer `Ok`, and the batch after reads back.
/// The store reopened, from a kill's copy taken behind the failed commit,
/// from one taken behind the next commit, and closed, holds every
/// acknowledged batch and nothing of the dropped one, whatever the failed
/// write left on the file past the last commit's marker. With `partial`,
/// the failed write left half of a part on the file first. A run whose
/// commits wait for a whole write piece holds the batch before the failed one
/// when the write fails, and has it on its file behind it; a kill takes the
/// batch after, which no call wrote.
fn a_run_write_that_failed(tag: &str, opts: Options, partial: bool) {
    let d = scratch(&format!("dur-runwrite-{tag}"));
    let crash = scratch(&format!("dur-runwrite-{tag}-crash"));
    let later = scratch(&format!("dur-runwrite-{tag}-later"));
    // Under a policy that does not sync the commit, nothing before the
    // failure is durable yet, and a power cut behind it may take it.
    let always = matches!(opts.sync, SyncPolicy::Always);
    let waits = waits_for_a_piece(&opts);
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.append(b"k1", b"v1");
    db.commit().unwrap();
    assert!(open_run(&d), "{tag}: the premise, a run");
    let (_, held) = db.run_written_and_held().expect("a run open");
    assert_eq!(held > 0, waits, "{tag}: the premise, k1 held");
    let h = db.reader().unwrap();
    let dirty = db.reader().unwrap();
    dirty.set_isolation(supdb::Isolation::Dirty);
    let dropped = db.seal_waits().batches_dropped;
    let cut = scratch(&format!("dur-runwrite-{tag}-cut"));
    // The trace is kept by the path the store was given, not the
    // filesystem's name for it, which differ where a temp directory
    // stands behind a link.
    let real_d = d.clone();
    let (name, ino) = (run_tmp_name(&db, &d), run_ino(&db, &d));
    let synced = db.run_synced_bytes().expect("a run open");
    db.hold_seal_durable(true);
    let _ = Db::trace_dir_io(&real_d, true);
    if partial {
        db.fail_next_run_write_partial();
    } else {
        db.fail_next_run_write();
    }
    db.append(b"k2", b"v2");
    if waits {
        past_a_piece(&mut db);
    }
    injected(db.commit(), &format!("{tag}: the failed write's commit"));
    assert_eq!(
        db.seal_waits().batches_dropped,
        dropped + 1,
        "{tag}: the batch was dropped out of the run"
    );
    for (r, who) in [
        (&*db, "the writer"),
        (&h, "a handle"),
        (&dirty, "a dirty handle"),
    ] {
        assert!(
            read_vec(r, b"k2").is_empty(),
            "{tag}: a batch whose commit failed is read by {who}"
        );
        reads(r, "k1", "v1", &format!("{tag}: {who} reads on"));
    }
    copy_live(&db, &d, &crash);
    rw_power_cut(&db, &d, &real_d, &cut, &name, ino, synced);
    db.hold_seal_durable(false);
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: a commit of nothing after: {e}"));
    db.sync()
        .unwrap_or_else(|e| panic!("{tag}: a sync after: {e}"));
    db.append(b"k3", b"v3");
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: the next batch in order: {e}"));
    for (r, who) in [(&*db, "the writer"), (&h, "a handle")] {
        reads(r, "k3", "v3", &format!("{tag}: {who}, the batch after"));
        assert!(read_vec(r, b"k2").is_empty(), "{tag}: {who}, nor after it");
    }
    copy_live(&db, &d, &later);
    db.flush()
        .unwrap_or_else(|e| panic!("{tag}: a flush after: {e}"));
    drop(h);
    drop(dirty);
    drop(db);
    for (at, what, k3) in [
        (&crash, "a kill behind the failed commit", false),
        (&later, "a kill behind the next commit", !waits),
        (&cut, "a power cut behind the failed commit", false),
        (&d, "the closed store", true),
    ] {
        let mut db =
            Db::open(at, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {what} opens: {e}"));
        if always || !std::ptr::eq(at, &cut) {
            reads(
                &db,
                "k1",
                "v1",
                &format!("{tag}, {what}: before the failure"),
            );
        }
        assert!(
            read_vec(&db, b"k2").is_empty(),
            "{tag}, {what}: a batch whose commit failed"
        );
        if k3 {
            reads(&db, "k3", "v3", &format!("{tag}, {what}: the batch after"));
        } else {
            assert!(read_vec(&db, b"k3").is_empty(), "{tag}, {what}: not yet");
        }
        db.append(b"k4", b"v4");
        db.commit()
            .unwrap_or_else(|e| panic!("{tag}, {what}: commits again: {e}"));
        reads(&db, "k4", "v4", &format!("{tag}, {what}: reopened"));
        drop(db);
    }
    for p in [&d, &crash, &later, &cut] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn a_run_write_that_failed_drops_its_batch_and_the_store_goes_on() {
    for (tag, o) in run_policy_arms() {
        a_run_write_that_failed(&format!("whole-{tag}"), o, false);
    }
}

/// A write that lands part of a batch and then fails leaves bytes on the
/// file past the last commit's marker, which count for nothing at the
/// open.
#[test]
fn a_run_write_that_failed_part_way_leaves_nothing_of_its_batch() {
    for (tag, o) in run_policy_arms() {
        a_run_write_that_failed(&format!("partial-{tag}"), o, true);
    }
}

/// A batch taken back out of a run whose helper thread's fdatasync had
/// failed: the run's file is opened again to cut it, and Linux tells that
/// open of no error it already told the helper's, so the helper is heard
/// before the cut and the failure kept. With no failure of the helper's the
/// batch alone is dropped and the store goes on.
#[test]
fn a_batch_taken_back_from_a_run_whose_helper_lost_a_sync_is_kept_as_lost() {
    for lost in [true, false] {
        let d = scratch(&format!("dur-unwrite-helper-{lost}"));
        let fault = helper_seam(lost, false);
        let opts = Options {
            sync: SyncPolicy::Explicit,
            segment: SegmentOptions {
                write_piece: 4096,
                sync_ahead: 16384,
                helper_fault: Some(fault.clone()),
                ..Default::default()
            },
            ..base()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for k in 0..3000u32 {
            db.append(&hkey(k), &hval(k));
        }
        db.commit().unwrap();
        assert!(db.run_synced_bytes().is_some(), "premise: a run is open");
        if lost {
            wait_count_fault(&fault, "the helper's error stored");
        }
        // No later file's helper is to fail: the stored error is the test's.
        fault.arm(false);
        let dropped = db.seal_waits().batches_dropped;
        db.fail_next_run_write();
        // Past a write piece, which the commit then writes.
        for k in 3000..3100u32 {
            db.append(&hkey(k), &hval(k));
        }
        db.commit().expect_err("the run's write");
        assert_eq!(db.seal_waits().batches_dropped, dropped + 1);
        assert!(read_vec(&db, &hkey(3000)).is_empty());
        let open = db.run_synced_bytes().is_some();
        assert_eq!(open, lost, "left as it stood where a sync was lost");
        if lost {
            db.flush().expect_err("commits the device lost");
            kept(db.commit(), "a commit after");
            kept(db.sync(), "a sync after");
            kept(db.flush(), "a flush after");
        } else {
            db.flush().unwrap();
            drop(db);
            db = Db::open(&d, opts).unwrap();
            for k in 0..3000u32 {
                assert_eq!(read_vec(&db, &hkey(k)).len(), 1, "{k}");
            }
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A `sync` and a `flush` that find a batch staged for a run commit it as
/// a commit does, and a write of the run's file the device refuses then
/// is theirs to answer the same way: the batch dropped, the device's
/// error once, and the store going on, under every policy. In a run whose
/// commits wait for a whole piece the batch is committed ahead of the write,
/// as a held log's batch is, and it is put back: read on, and written by the
/// next call.
#[test]
fn a_sync_and_a_flush_whose_write_of_a_runs_batch_fails_drop_it_and_go_on() {
    for (tag, opts) in run_policy_arms() {
        let put_back = waits_for_a_piece(&opts);
        for flush in [false, true] {
            let call = if flush { "flush" } else { "sync" };
            let d = scratch(&format!("dur-runwrite-staged-{tag}-{call}"));
            let mut db = Db::create(&d, opts.clone()).unwrap();
            db.append(b"k1", b"v1");
            db.commit().unwrap();
            assert!(open_run(&d), "{tag}, {call}: the premise, a run");
            let h = db.reader().unwrap();
            db.fail_next_run_write();
            db.append(b"k2", b"v2");
            let r = if flush { db.flush() } else { db.sync() };
            injected(r, &format!("{tag}: the {call} over the staged batch"));
            for (r, who) in [(&*db, "the writer"), (&h, "a handle")] {
                assert_eq!(
                    read_vec(r, b"k2").len(),
                    usize::from(put_back),
                    "{tag}, {call}: the staged batch, as {who} reads it"
                );
                reads(r, "k1", "v1", &format!("{tag}, {call}: {who} reads on"));
            }
            let again = if flush { db.flush() } else { db.sync() };
            again.unwrap_or_else(|e| panic!("{tag}: the {call} after it: {e}"));
            db.append(b"k3", b"v3");
            db.commit()
                .unwrap_or_else(|e| panic!("{tag}, {call}: the next batch in order: {e}"));
            db.sync()
                .unwrap_or_else(|e| panic!("{tag}, {call}: a sync after: {e}"));
            drop(h);
            db.crash();
            let db = Db::open(&d, opts.clone()).unwrap();
            reads(&db, "k1", "v1", &format!("{tag}, {call}: reopened"));
            reads(&db, "k3", "v3", &format!("{tag}, {call}: reopened"));
            assert_eq!(
                read_vec(&db, b"k2").len(),
                usize::from(put_back),
                "{tag}, {call}: reopened, the batch whose write failed"
            );
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

// ---------------------------------------------------------------------
// A held run: under the held log a run's commits wait in its table until
// their write piece is whole (`Options::held_runs_whole`), so that the page
// cache keeps the file in pages of the piece's size.
// ---------------------------------------------------------------------

/// A store under the held log whose runs write pieces of `piece`.
fn held_run_opts(piece: usize) -> Options {
    Options {
        sync: SyncPolicy::Explicit,
        segment: SegmentOptions {
            write_piece: piece,
            ..Default::default()
        },
        ..base()
    }
}

/// `commits` commits of ten records each into the store's run of ordered
/// ingest, whose keys go on from `from`; the number the next go on from.
fn held_run_commits(db: &mut Db, from: u32, commits: u32) -> u32 {
    let to = from + commits * 10;
    for k in from..to {
        db.append(&hkey(k), &hval(k));
        if k % 10 == 9 {
            db.commit().unwrap();
        }
    }
    to
}

/// How many of `held_run_commits`'s records `r` holds: the first so many of
/// them, each with its value, and whole commits alone.
fn held_run_prefix(r: &Reader, what: &str) -> u32 {
    let mut n = 0;
    let mut each = |k: &[u8], v: &[u8]| {
        assert_eq!((k, v), (&hkey(n)[..], &hval(n)[..]), "{what}: record {n}");
        n += 1;
    };
    r.scan(b"key-", usize::MAX, common::kv(&mut each)).unwrap();
    assert_eq!(n % 10, 0, "{what}: a commit in part");
    n
}

/// A held run's commits are on its file a whole piece at a time, of two
/// mebibytes as the engine has it, and what is left of a piece once a `sync`
/// returned, once the run is closed and once the store is dropped. A kill
/// takes what no piece took, from the end and in whole commits.
#[test]
fn a_held_runs_commits_reach_its_file_by_the_piece_and_at_its_ends() {
    const PIECE: u64 = 2 << 20;
    for whole in [true, false] {
        for end in ["kill", "drop", "sync", "close", "next run"] {
            let what = format!("whole {whole}, {end}");
            let d = scratch(&format!("dur-held-run-{whole}-{}", end.replace(' ', "-")));
            let cut = scratch(&format!("{}-cut", d.file_name().unwrap().to_str().unwrap()));
            let opts = Options {
                held_runs_whole: whole,
                ..held_run_opts(SegmentOptions::default().write_piece)
            };
            let mut db = Db::create(&d, opts.clone()).unwrap();
            let mut n = 0;
            // A piece and the most of another.
            while n < 24_000 {
                n = held_run_commits(&mut db, n, 100);
                let (written, held) = db.run_pieces_written().expect("a run open");
                if whole {
                    assert!(
                        written % PIECE == 0 || written < 64 << 10,
                        "{what}: {written} bytes on the file"
                    );
                    assert!(held < PIECE, "{what}: {held} bytes held");
                } else {
                    assert_eq!(held, 0, "{what}: a commit held");
                }
            }
            let (written, held) = db.run_pieces_written().unwrap();
            if whole {
                assert!(
                    written == PIECE && held > PIECE / 4,
                    "{what}: {written}, {held}"
                );
            }
            assert_eq!(held_run_prefix(&db, &what), n, "{what}: the writer's own");
            let mut all = n;
            let at = match end {
                "kill" => {
                    db.crash();
                    &d
                }
                "drop" => {
                    drop(db);
                    &d
                }
                "sync" => {
                    db.sync().unwrap();
                    db.crash();
                    &d
                }
                _ => {
                    // The run's seal behind a segment work that lands nothing,
                    // and the files as a kill leaves them there.
                    db.hold_seal_sync(true);
                    let paused = db.pause_segment_work();
                    if end == "close" {
                        db.put(b"a", b"below the run");
                        db.commit().unwrap();
                    } else {
                        db.seal().unwrap();
                        n = held_run_commits(&mut db, n, 2_400);
                        let (written, held) = db.run_pieces_written().expect("a run open");
                        assert_eq!(held > 0, whole, "{what}: premise: {written}, {held}");
                    }
                    copy_files(&d, &cut);
                    drop(paused);
                    db.hold_seal_sync(false);
                    drop(db);
                    &cut
                }
            };
            let db = Db::open(at, opts).unwrap_or_else(|e| panic!("{what}: reopened: {e}"));
            let got = held_run_prefix(&db, &what);
            if end != "next run" || !whole {
                all = n;
            }
            if whole && end == "kill" {
                assert!((1..n).contains(&got), "{what}: {got} of {n}");
            } else if whole && end == "next run" {
                assert!(
                    (all + 1..n).contains(&got),
                    "{what}: {got} of {all} and {n}"
                );
            } else {
                assert_eq!(got, all, "{what}: every commit");
            }
            drop(db);
            for d in [&d, &cut] {
                let _ = std::fs::remove_dir_all(d);
            }
        }
    }
}

/// A write of a held run's commits the device refuses is put back, whichever
/// call was to make it: a `sync`, a write below the run's greatest key, which
/// ends the run, and a `seal`. The call, or for a write the next commit,
/// answers the device's error once; the commits are read on by the writer and
/// a handle, and are on the device behind the next `sync`.
#[test]
fn a_held_runs_commits_refused_by_the_device_are_put_back() {
    for by in ["sync", "write below", "seal", "flush"] {
        let d = scratch(&format!("dur-held-run-refused-{}", by.replace(' ', "-")));
        let opts = held_run_opts(HELD_PIECE);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut n = held_run_commits(&mut db, 0, 2);
        let (_, held) = db.run_written_and_held().expect("a run open");
        assert!(held > 0, "{by}: premise: the commits held");
        let h = db.reader().unwrap();
        db.fail_next_run_write();
        let answered = match by {
            "sync" => db.sync(),
            "seal" => db.seal(),
            "flush" => db.flush(),
            _ => {
                db.put(b"a", b"dropped");
                db.commit()
            }
        };
        injected(answered, by);
        assert!(
            !db.fail_no_run_write(),
            "{by}: premise: a write was refused"
        );
        for (r, who) in [(&*db, "the writer"), (&h, "a handle")] {
            assert_eq!(held_run_prefix(r, &format!("{by}: {who}")), n);
            assert!(read_vec(r, b"a").is_empty(), "{by}: {who}: a write refused");
        }
        n = held_run_commits(&mut db, n, 1);
        db.put(b"a", b"after");
        db.commit()
            .unwrap_or_else(|e| panic!("{by}: a commit after: {e}"));
        db.sync()
            .unwrap_or_else(|e| panic!("{by}: a sync after: {e}"));
        drop(h);
        db.crash();
        let db = Db::open(&d, opts).unwrap();
        assert_eq!(held_run_prefix(&db, by), n, "{by}: reopened");
        reads(&db, "a", "after", by);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A commit whose piece the device refuses, and then the commits before it as
/// they are written for the run to be closed: its batch alone is dropped, and
/// the failure is that commit's answer and no other call's. The commits before
/// it are read on, by the writer, by a handle under each isolation and by a
/// snapshot, and whichever call comes next finds them: a batch in order, whose
/// run is another, a write below the run's keys, a `sync`, a `flush`, a `seal`,
/// the close and the store's drop. A kill there takes of them what the run's file
/// has not, in whole commits.
#[test]
fn a_held_runs_batch_refused_with_the_commits_before_it_is_dropped_alone() {
    for sync in [SyncPolicy::Explicit, SyncPolicy::Unlogged] {
        for next in [
            "in order", "below", "sync", "flush", "seal", "close", "drop", "kill",
        ] {
            let what = format!("{sync:?}, then {next}");
            let d = scratch("dur-held-run-twice");
            let opts = Options {
                sync,
                ..held_run_opts(HELD_PIECE)
            };
            let mut db = Db::create(&d, opts.clone()).unwrap();
            let mut n = held_run_commits(&mut db, 0, 7);
            let (written, held) = db.run_written_and_held().expect("a run open");
            assert!(
                written > 0 && held > 0,
                "{what}: premise: some of the commits on the file and some held: {written}, {held}"
            );
            let handles = [(); 3].map(|()| db.reader().unwrap());
            let [latest, dirty, snapshot] = &handles;
            dirty.set_isolation(supdb::Isolation::Dirty);
            snapshot.snapshot();
            let (stood, dropped) = (n, db.seal_waits().batches_dropped);
            db.fail_next_two_run_writes();
            for k in n..n + 100 {
                db.append(&hkey(k), &hval(k));
            }
            let e = db.commit().expect_err("the refused piece's commit");
            assert!(e.to_string().contains("injected"), "{what}: {e}");
            assert_ne!(e.kind(), supdb::ErrorKind::Kept, "{what}: {e}");
            assert!(
                !db.fail_no_run_write(),
                "{what}: premise: both were refused"
            );
            let (_, held) = db.run_written_and_held().expect("the run stands");
            assert!(held > 0, "{what}: premise: with what its commits left");
            assert_eq!(db.seal_waits().batches_dropped, dropped + 1, "{what}");
            let read = |db: &Db, n: u32, at: &str| {
                for (r, n, who) in [
                    (&**db, n, "the writer"),
                    (latest, n, "a handle"),
                    (dirty, n, "a dirty handle"),
                    (snapshot, stood, "a snapshot"),
                ] {
                    assert_eq!(held_run_prefix(r, &what), n, "{what}, {at}: {who}");
                }
            };
            read(&db, n, "refused");
            let ok = |r: supdb::Result<()>| r.unwrap_or_else(|e| panic!("{what}: {e}"));
            ok(db.commit());
            match next {
                "in order" => {
                    n = held_run_commits(&mut db, n, 1);
                    assert!(db.run_written_and_held().is_some(), "{what}: a run");
                }
                "below" => {
                    db.put(b"a", b"below");
                    ok(db.commit());
                }
                "sync" => ok(db.sync()),
                "flush" => ok(db.flush()),
                "seal" => ok(db.seal()),
                _ => {}
            }
            read(&db, n, "behind it");
            if matches!(next, "in order" | "below") {
                ok(db.sync());
            }
            drop(handles);
            let least = match next {
                "close" => {
                    ok(db.close());
                    n
                }
                "drop" => {
                    drop(db);
                    n
                }
                _ => {
                    db.crash();
                    if next == "kill" {
                        10
                    } else {
                        n
                    }
                }
            };
            let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{what}: reopened: {e}"));
            let got = held_run_prefix(&db, &what);
            assert!((least..=n).contains(&got), "{what}: reopened: {got} of {n}");
            assert_eq!(read_vec(&db, b"a").len(), usize::from(next == "below"));
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// What a process's death takes of a run of ordered ingest is no more than
/// `Options::wal_hold_bytes`, however long the pieces are that its file is
/// written in: a run that may hold two of them leaves its commits for a whole
/// one, and never more of them than that, and one that may not has every commit
/// on its file as it returns.
#[test]
fn a_kill_takes_no_more_of_a_run_than_wal_hold_bytes() {
    const MIB: usize = 1 << 20;
    for sync in [SyncPolicy::Explicit, SyncPolicy::Unlogged] {
        for (hold, piece, holds) in [
            (4 * MIB, MIB, true),
            (4 * MIB - 1, MIB, false),
            (6 * MIB, 3 * MIB, true),
            (6 * MIB - 1, 3 * MIB, false),
            (4 * MIB, 64 * MIB, false),
        ] {
            let what = format!("{sync:?}, {hold} held, pieces of {piece}");
            let d = scratch("dur-held-run-hold");
            let opts = Options {
                sync,
                wal_hold_bytes: hold,
                ..held_run_opts(piece)
            };
            let mut db = Db::create(&d, opts.clone()).unwrap();
            let key = |k: u32| format!("key-{k:08}").into_bytes();
            let (mut n, mut most) = (0, 0);
            while n < 45_000 {
                for k in n..n + 50 {
                    db.append(&key(k), &[k as u8; 200]);
                }
                db.commit().unwrap();
                n += 50;
                let (_, held) = db.run_written_and_held().expect("a run open");
                most = most.max(held);
            }
            assert_eq!(most > 0, holds, "{what}: {most} bytes held");
            assert!(most <= hold as u64, "{what}: {most} bytes held");
            db.crash();
            let db = Db::open(&d, opts).unwrap();
            let mut got = 0;
            let mut each = |k: &[u8], v: &[u8]| {
                let want = (&key(got)[..], &[got as u8; 200][..]);
                assert_eq!((k, v), want, "{what}");
                got += 1;
            };
            db.scan(b"", usize::MAX, common::kv(&mut each)).unwrap();
            let lost = (n - got) as usize * 200;
            let most = if holds { hold } else { 0 };
            assert!(lost <= most, "{what}: a kill took {lost} bytes");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// An ordered load ends, whatever `SegmentOptions::sync_ahead` asks its file's
/// thread to be started at and however short its write pieces are: each call
/// that waits for what the run's commits left finds who writes it.
#[test]
fn a_short_ordered_load_ends_whatever_its_files_thread_is_asked_for() {
    let w = common::Watchdog::arm("a short ordered load waited a minute to end");
    for ahead in [1, 4096, 8579, 8580, 8 << 20] {
        for piece in [4096, 64 << 10, SegmentOptions::default().write_piece] {
            for (sync, atomicity) in [
                (SyncPolicy::Explicit, supdb::Atomicity::Batch),
                (SyncPolicy::Unlogged, supdb::Atomicity::Batch),
                (SyncPolicy::Unlogged, supdb::Atomicity::Write),
            ] {
                for end in ["sync", "flush", "close", "drop"] {
                    w.beat();
                    let what = format!("{sync:?}, {atomicity:?}, {ahead}, {piece}, {end}");
                    let d = scratch("dur-short-load");
                    let mut opts = Options {
                        sync,
                        atomicity,
                        ..held_run_opts(piece)
                    };
                    opts.segment.sync_ahead = ahead;
                    let mut db = Db::create(&d, opts.clone()).unwrap();
                    let n = held_run_commits(&mut db, 0, 3);
                    assert!(db.run_written_and_held().is_some(), "{what}: a run");
                    let ok = |r: supdb::Result<()>| r.unwrap_or_else(|e| panic!("{what}: {e}"));
                    match end {
                        "sync" => {
                            ok(db.sync());
                            db.crash();
                        }
                        "flush" => {
                            ok(db.flush());
                            db.crash();
                        }
                        "close" => ok(db.close()),
                        _ => drop(db),
                    }
                    let db = Db::open(&d, opts).unwrap();
                    assert_eq!(held_run_prefix(&db, &what), n, "{what}: reopened");
                    drop(db);
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
        }
    }
}

/// A commit of a held run that fails behind its write, once its batch and the
/// batch's marker are in the run's stream -- the run's mapping cannot grow,
/// its file's name moved from under the store -- and whose batch cannot be
/// taken back for the same: what the writer holds of the batch is let go, so
/// that the store dropped leaves the commits before it alone on the file.
#[test]
fn a_held_runs_batch_that_fails_behind_its_write_is_written_by_no_drop() {
    let d = scratch("dur-held-run-behind");
    let opts = Options {
        direct_map_bytes: 16 << 10,
        ..held_run_opts(HELD_PIECE)
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut n = held_run_commits(&mut db, 0, 7);
    let (name, aside) = (run_tmp_name(&db, &d), d.join("aside"));
    std::fs::rename(d.join(&name), &aside).unwrap();
    let remaps = db.run_remaps();
    // The commit that finds the helper's pieces past the mapping: the one
    // that asked for them, or one behind it.
    let e = loop {
        for k in n..n + 310 {
            db.append(&hkey(k), &hval(k));
        }
        match db.commit() {
            Ok(()) => n += 310,
            Err(e) => break e.to_string(),
        }
    };
    assert!(e.contains(KEPT), "{e}");
    let (written, held) = db.run_written_and_held().expect("the run open");
    assert!(
        written > 16 << 10 && held == 0,
        "premise: pieces of the batch written, and its tail let go: {written}, {held}"
    );
    assert_eq!(db.run_remaps(), remaps, "premise: the mapping did not grow");
    assert_eq!(held_run_prefix(&db, "live"), n);
    std::fs::rename(&aside, d.join(&name)).unwrap();
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(held_run_prefix(&db, "reopened"), n);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The run is open and nothing has been made of it.
fn run_stands(db: &Db) {
    assert!(db.run_synced_bytes().is_some(), "the run closed");
    assert_eq!(db.levels(), (0, 0), "a segment made of the run");
}

/// A step of the recovery that fails is kept (`Db::lost`): the run's file
/// cannot be found to cut, its name moved from under the store, so the
/// batch cannot be taken back out of the run. The commit answers the
/// device's own error, kept, the batch is read by no handle, every call
/// after it answers until a reopen, and the run's commits before it are
/// read on. No write after it makes the cut again, which would close the run
/// into a segment over a file the store has given up, with the name there again.
#[test]
fn a_runs_batch_that_cannot_be_cut_back_is_kept() {
    let d = scratch("dur-runwrite-uncut");
    let opts = Options::default();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.append(b"k1", b"v1");
    db.commit().unwrap();
    let name = run_tmp_name(&db, &d);
    let h = db.reader().unwrap();
    let aside = d.join("aside");
    std::fs::rename(d.join(&name), &aside).unwrap();
    db.fail_next_run_write();
    db.append(b"k2", b"v2");
    let e = db.commit().expect_err("the failed write's commit");
    assert!(
        e.to_string().contains("injected") && e.to_string().contains(KEPT),
        "the device's own error, kept: {e}"
    );
    assert!(
        e.to_string()
            .contains("could not be taken back out of its run of ordered ingest"),
        "in the words of what failed, no sync or write of the log: {e}"
    );
    assert!(read_vec(&h, b"k2").is_empty(), "read by no handle");
    reads(&h, "k1", "v1", "reads go on");
    kept(db.commit(), "a commit after");
    kept(db.sync(), "a sync after");
    std::fs::rename(&aside, d.join(&name)).unwrap();
    db.append(b"k3", b"v3");
    kept(db.commit(), "a write after");
    run_stands(&db);
    drop(h);
    db.crash();
    let db = Db::open(&d, opts).unwrap();
    reads(&db, "k1", "v1", "reopened");
    for k in [b"k2", b"k3"] {
        assert!(read_vec(&db, k).is_empty(), "reopened, the batch");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The run's first write, its file's head with the first batch, fails:
/// the batch is dropped and the run with it, which held no commit, and
/// the store goes on, the same key committed by the next commit.
#[test]
fn a_runs_first_write_that_failed_drops_the_run() {
    for (tag, o) in run_arms() {
        let d = scratch(&format!("dur-runwrite-first-{tag}"));
        let mut db = Db::create(&d, o.clone()).unwrap();
        let h = db.reader().unwrap();
        db.fail_next_run_write();
        db.append(b"k1", b"v1");
        injected(db.commit(), &format!("{tag}: the run's first commit"));
        assert!(read_vec(&h, b"k1").is_empty(), "{tag}: read by no handle");
        assert!(read_vec(&db, b"k1").is_empty(), "{tag}: nor by the writer");
        db.sync()
            .unwrap_or_else(|e| panic!("{tag}: a sync after: {e}"));
        db.append(b"k1", b"again");
        db.append(b"k2", b"v2");
        db.commit()
            .unwrap_or_else(|e| panic!("{tag}: the commit after: {e}"));
        reads(&h, "k1", "again", &format!("{tag}: the key again"));
        reads(&h, "k2", "v2", &format!("{tag}: the batch after"));
        drop(h);
        db.crash();
        let mut db = Db::open(&d, o).unwrap();
        reads(&db, "k1", "again", &format!("{tag}: reopened"));
        reads(&db, "k2", "v2", &format!("{tag}: reopened"));
        db.append(b"k3", b"v3");
        db.commit().expect("a reopened store commits again");
        reads(&db, "k3", "v3", &format!("{tag}: reopened"));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A run refused as it begins, its head already on the file and saying
/// where the run starts, is no run to the open: the batch commits with the
/// next run, and a store killed there opens with it once.
#[test]
fn a_run_refused_with_its_head_written_is_no_run_to_the_open() {
    let d = scratch("dur-run-note");
    let mut o = Options {
        one_file: false,
        sync: SyncPolicy::Always,
        direct_ingest: true,
        run_spare: false,
        ..common::options()
    };
    o.segment.write_piece = 4096;
    let mut db = Db::create(&d, o.clone()).unwrap();
    db.fail_next_run_note();
    db.append(b"k1", b"v1");
    injected(db.commit(), "the run's first commit");
    let runs = || {
        std::fs::read_dir(&d)
            .unwrap()
            .filter_map(|e| e.unwrap().file_name().into_string().ok())
            .filter(|n| n.starts_with("direct-"))
            .count()
    };
    assert_eq!(runs(), 0, "the refused run's file is gone");
    db.append(b"k1", b"again");
    db.commit().expect("the commit after");
    assert_eq!(runs(), 1, "premise: a run of its own");
    db.crash();
    let db = Db::open(&d, o).expect("one run in the history");
    reads(&db, "k1", "again", "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A commit whose batch carries the run's file across a write piece, and
/// whose piece write fails: the commit answers the device's error and
/// commits nothing, the failure kept (`a_run_write_that_failed`), and the
/// store reopened holds the run's commit before it and nothing of the
/// batch, whose pieces on the file end in no marker.
fn a_failed_run_piece_write(tag: &str, opts: Options) {
    let always = matches!(opts.sync, SyncPolicy::Always);
    let d = scratch(&format!("dur-runpiece-{tag}"));
    let crash = scratch(&format!("dur-runpiece-{tag}-crash"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.append(b"a0000000", b"v");
    db.commit().unwrap();
    let h = db.reader().unwrap();
    let ino = run_ino(&db, &d);
    let synced = db.run_synced_bytes().expect("a run open");
    let cut = scratch(&format!("dur-runpiece-{tag}-cut"));
    // The trace is kept by the path the store was given, not the
    // filesystem's name for it, which differ where a temp directory
    // stands behind a link.
    let real_d = d.clone();
    let name = run_tmp_name(&db, &d);
    db.hold_seal_durable(true);
    let _ = Db::trace_dir_io(&real_d, true);
    db.fail_next_run_write();
    let val = vec![b'x'; 100];
    // About 3.4 MB of records: the batch crosses the 1 MiB write piece, so
    // its first write is a whole piece's, before the batch's sync.
    for i in 1..30_000u32 {
        db.append(format!("a{i:07}").as_bytes(), &val);
    }
    injected(db.commit(), &format!("{tag}: the piece's failed write"));
    assert!(
        read_vec(&h, b"a0000001").is_empty() && read_vec(&h, b"a0029999").is_empty(),
        "{tag}: a batch whose commit failed is read by no handle"
    );
    copy_live(&db, &d, &crash);
    db.append(b"b0000001", b"v");
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: the commit after the failed piece: {e}"));
    rw_power_cut(&db, &d, &real_d, &cut, &name, ino, synced);
    db.hold_seal_durable(false);
    db.flush()
        .unwrap_or_else(|e| panic!("{tag}: a flush after: {e}"));
    reads(&h, "a0000000", "v", &format!("{tag}: reads go on"));
    reads(&h, "b0000001", "v", &format!("{tag}: the batch after"));
    drop(h);
    drop(db);
    for (at, what, after) in [
        (&crash, "a kill behind the failed commit", false),
        (&cut, "a power cut behind the next commit", true),
        (&d, "the closed store", true),
    ] {
        let db = Db::open(at, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {what} opens: {e}"));
        // What a power cut keeps of commits no sync covered is the
        // device's to say: under a policy that syncs none of these, only
        // the dropped batch's absence is held there.
        let held = always || !std::ptr::eq(at, &cut);
        if held {
            reads(
                &db,
                "a0000000",
                "v",
                &format!("{tag}, {what}: before the failure"),
            );
        }
        for k in [&b"a0000001"[..], b"a0029999"] {
            assert!(
                read_vec(&db, k).is_empty(),
                "{tag}, {what}: a batch whose commit failed"
            );
        }
        if held {
            assert_eq!(
                !read_vec(&db, b"b0000001").is_empty(),
                after,
                "{tag}, {what}: the batch after the failure"
            );
        }
        drop(db);
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
    let _ = std::fs::remove_dir_all(&cut);
}

/// A write the device takes only part of answers the count it took, and
/// the rest is written at the offset that count reached: a commit whose
/// write is short once -- the tail at its sync, or with `big` the piece a
/// batch of 3.4 MB crosses -- answers `Ok`, and a power cut after the
/// commit behind it reads both back.
fn a_short_run_write(tag: &str, opts: Options, big: bool) {
    let d = scratch(&format!("dur-runshort-{tag}"));
    let crash = scratch(&format!("dur-runshort-{tag}-crash"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.append(b"a0000000", b"v");
    db.commit().unwrap();
    assert!(open_run(&d), "{tag}: the premise, a run");
    db.short_next_run_write();
    let val = vec![b'x'; 100];
    let n = if big { 30_000u32 } else { 2 };
    for i in 1..n {
        db.append(format!("a{i:07}").as_bytes(), &val);
    }
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: the commit whose write was short: {e}"));
    db.append(b"b0000001", b"v");
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: the commit after: {e}"));
    assert_eq!(db.levels(), (0, 0), "{tag}: the run is open");
    let ino = run_ino(&db, &d);
    let synced = db.run_synced_bytes().expect("a run open");
    power_cut(&db, &d, &crash, ino, synced);
    db.crash();
    for (at, what) in [(&crash, "the power cut"), (&d, "the kill")] {
        let db = Db::open(at, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {what} opens: {e}"));
        let what = format!("{tag}, {what}: the short write and the commit after it");
        reads(&db, "a0000000", "v", &what);
        let x = String::from_utf8(val.clone()).unwrap();
        reads(&db, "a0000001", &x, &what);
        reads(&db, &format!("a{:07}", n - 1), &x, &what);
        reads(&db, "b0000001", "v", &what);
        drop(db);
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_short_run_write_is_written_whole_at_the_offset_it_reached() {
    for (tag, o) in run_arms() {
        a_short_run_write(&format!("tail-{tag}"), o.clone(), false);
        a_short_run_write(&format!("piece-{tag}"), o, true);
    }
}

#[test]
fn a_failed_run_piece_write_drops_its_batch_and_the_store_goes_on() {
    for (tag, o) in run_policy_arms() {
        a_failed_run_piece_write(&tag, o);
    }
}

/// A run's failed fdatasync is kept: the commit answers it, and every
/// commit, commit of nothing, sync and flush after it answers it in the
/// kept words, never with a retried fdatasync that Linux would answer
/// `Ok` over pages it failed to write back and marked clean. A power cut
/// leaves the run's file as far as the last successful fdatasync reached,
/// and the store opens there.
fn a_failed_run_sync_is_kept(tag: &str, opts: Options) {
    let d = scratch(&format!("dur-runsync-{tag}"));
    let crash = scratch(&format!("dur-runsync-{tag}-crash"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.append(b"k1", b"v1");
    db.commit().unwrap();
    let before = db.run_synced_bytes().expect("a run open");
    db.fail_next_run_sync();
    db.append(b"k2", b"v2");
    let first = db.commit();
    assert!(
        first
            .as_ref()
            .is_err_and(|e| e.to_string().contains("injected")),
        "{tag}: the failed fdatasync is its commit's answer: {first:?}"
    );
    assert_eq!(
        db.run_synced_bytes(),
        Some(before),
        "{tag}: nothing counts as synced over the failed fdatasync"
    );
    assert!(
        read_vec(&db, b"k2").is_empty(),
        "{tag}: the batch whose commit failed is read by nothing"
    );
    kept(db.commit(), &format!("{tag}: a commit of nothing after"));
    let synced = db.sync();
    // Before the next write, which leaves the run: its table was cut at
    // the failed commit and is written no more.
    let ino = run_ino(&db, &d);
    let covered = db.run_synced_bytes().expect("the run is still open");
    db.append(b"k3", b"v3");
    kept(db.commit(), &format!("{tag}: a commit after"));
    kept(db.flush(), &format!("{tag}: a flush after"));
    reads(&db, "k1", "v1", &format!("{tag}: reads go on"));
    power_cut(&db, &d, &crash, ino, covered);
    db.crash();
    let db = Db::open(&crash, opts).unwrap_or_else(|e| panic!("{tag}: the cut opens: {e}"));
    reads(
        &db,
        "k1",
        "v1",
        &format!("{tag}: the commit before the failure"),
    );
    drop(db);
    // The seam fails before the fdatasync is issued, so a retried one here
    // really syncs; on Linux a writeback error is reported once per open
    // file description and the pages are marked clean, so a retry would
    // answer Ok over bytes the device never took. Only a refusal is sound.
    kept(
        synced,
        &format!("{tag}: a sync after the run's failed fdatasync"),
    );
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_failed_run_fdatasync_is_kept_until_the_store_is_reopened() {
    for (tag, o) in run_arms() {
        a_failed_run_sync_is_kept(tag, o);
    }
}

/// How `a_cut_run` brings a run's table to a cut under a kept failure.
#[derive(Clone, Copy, PartialEq, Debug)]
enum RunCut {
    /// The commit of the batch fails at the run's fdatasync -- under a
    /// cipher at the log's, which is the run's durability there -- with
    /// the run's count past the batch: cut at the table's mark
    /// (`Db::cut_run_at_mark`).
    FailedSync,
    /// A seal's landing failed and the queue stopped with the run open:
    /// the commit of the batch is refused by the kept failure and cut at
    /// the run's count (`Db::drop_staged_run`).
    Refused,
}

/// A batch of an open run cut out of the run's table by a commit that
/// answers a kept failure, with a handle under `Isolation::Dirty` on
/// another thread parked inside a scan of the batch across the cut and
/// across the writes after it. A table is never written below what a
/// reader may hold (`Slab::truncate`), so the cut table takes no write
/// (`Db::run_takes_no_write`): the scan reads every entry it held whole,
/// where the first version pushed the next write over the cut entries
/// (under the checked profile the slab's own check answers that push).
/// After the cut the batch is read by nothing here: not a handle, not a
/// Dirty one whose first scan comes after, not the writer; the writes
/// after it are dropped by their commits; and a reopen holds the commits
/// before the failure. (A Dirty handle that had scanned the batch staged
/// is `a_cut_run_scanned_first`'s.)
fn a_cut_run(tag: &str, opts: Options, how: RunCut, cipher: bool) {
    let d = scratch(&format!("dur-runcut-{tag}"));
    let cause = "a test failed this landing";
    let opts = Options {
        seal_bytes: 64 << 20,
        l0_trigger: 1000,
        ..opts
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    if how == RunCut::Refused {
        // A hashed table's seal held before it writes, to fail under the
        // run.
        db.put(b"a0", b"h");
        db.commit().unwrap();
        db.hold_seal_landing(true);
        db.seal().unwrap();
    }
    let batch: Vec<(Vec<u8>, Vec<u8>)> = (0..40u32)
        .map(|i| {
            (
                format!("k2-{i:03}").into_bytes(),
                format!("staged-{i:03}-").repeat(3).into_bytes(),
            )
        })
        .collect();
    db.append(b"k1", b"v1");
    db.commit().unwrap();
    assert!(db.run_synced_bytes().is_some(), "{tag}: premise, a run");
    if how == RunCut::Refused {
        // The queue stopped and its failure answered once, by a commit of
        // nothing, before the batch is staged: the segment work raises the
        // stop's flag and then leaves its answer for the writer, and a
        // commit that looks between the two is one made before the
        // failure, which would commit the batch.
        db.fail_next_landing();
        db.hold_seal_landing(false);
        wait_for("the failed landing", || db.seals_wedged());
        ss_wedged(
            Err(ss_commit_answer(&mut db)),
            cause,
            &format!("{tag}: the commit that hears the stop"),
        );
        assert!(
            db.run_synced_bytes().is_some(),
            "{tag}: premise, the run stands behind the stop"
        );
    }
    for (k, v) in &batch {
        db.append(k, v);
    }
    // The scan parks at the batch's first entry and is let go once the
    // writer has cut the batch and written after it.
    let dirty = db.reader().unwrap();
    dirty.set_isolation(supdb::Isolation::Dirty);
    let (parked_tx, parked_rx) = std::sync::mpsc::channel::<()>();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let scan = std::thread::spawn(move || {
        let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut first = true;
        dirty
            .scan(
                b"k2-",
                usize::MAX,
                kv(&mut |k, v| {
                    if std::mem::take(&mut first) {
                        parked_tx.send(()).unwrap();
                        go_rx.recv().unwrap();
                    }
                    got.push((k.to_vec(), v.to_vec()));
                }),
            )
            .unwrap();
        (got, dirty)
    });
    parked_rx.recv().unwrap();
    match how {
        RunCut::FailedSync => {
            if cipher {
                db.fail_next_wal_sync();
            } else {
                db.fail_next_run_sync();
            }
            let e = db.commit().expect_err("the commit's sync fails");
            assert!(e.to_string().contains(KEPT), "{tag}: kept: {e}");
        }
        RunCut::Refused => {
            ss_wedged(db.commit(), cause, &format!("{tag}: the batch's commit"));
        }
    }
    assert!(
        db.run_synced_bytes().is_some(),
        "{tag}: premise, the run stands and its table is live behind the cut"
    );
    let unread = |r: &Reader, what: &str| {
        for (k, _) in &batch {
            assert!(
                read_vec(r, k).is_empty(),
                "{tag}: {what} reads {} of the batch whose commit failed",
                String::from_utf8_lossy(k)
            );
        }
        let mut seen = 0;
        r.scan(
            b"k2-",
            usize::MAX,
            kv(&mut |k, _| seen += usize::from(k.starts_with(b"k2-"))),
        )
        .unwrap();
        assert_eq!(seen, 0, "{tag}: {what} scans none of the batch");
    };
    let fresh = db.reader().unwrap();
    fresh.set_isolation(supdb::Isolation::Dirty);
    let h = db.reader().unwrap();
    unread(&db, "the writer, behind the cut");
    unread(&h, "a handle, behind the cut");
    unread(&fresh, "a Dirty handle, behind the cut");
    // The writes after the cut, with the scan still parked: above the
    // run's greatest, which the cut table would have taken over an entry
    // the scan holds, then below it, a put and a delete.
    db.append(b"k5", b"v5");
    assert!(
        db.run_synced_bytes().is_none(),
        "{tag}: the write left the run, whose table is written no more"
    );
    db.append(b"a", b"A");
    db.put(b"k6", b"v6");
    db.delete(b"k1");
    go_tx.send(()).unwrap();
    let (got, dirty) = scan.join().unwrap();
    assert!(!got.is_empty(), "{tag}: premise, the scan held the batch");
    for (k, v) in &got {
        let want = batch.iter().find(|(bk, _)| bk == k);
        assert_eq!(
            want.map(|(_, bv)| bv),
            Some(v),
            "{tag}: the scan read {} whole across the cut and the writes after",
            String::from_utf8_lossy(k)
        );
    }
    unread(
        &dirty,
        "the handle that held the batch, in a read begun after",
    );
    kept(
        db.commit(),
        &format!("{tag}: the commit of the writes after"),
    );
    for k in [&b"k5"[..], b"a", b"k6"] {
        assert!(
            read_vec(&db, k).is_empty(),
            "{tag}: a write a refused commit carried is read by nothing: {}",
            String::from_utf8_lossy(k)
        );
    }
    reads(&db, "k1", "v1", &format!("{tag}: the delete is dropped"));
    unread(&db, "the writer, once the run closed");
    unread(&h, "a handle, once the run closed");
    unread(&fresh, "a Dirty handle, once the run closed");
    db.append(b"k7", b"v7");
    kept(db.commit(), &format!("{tag}: a commit after that"));
    kept(db.flush(), &format!("{tag}: a flush after"));
    assert!(read_vec(&db, b"k7").is_empty(), "{tag}: dropped again");
    reads(&h, "k1", "v1", &format!("{tag}: reads go on"));
    drop((dirty, fresh, h));
    drop(db);
    let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{tag}: reopens: {e}"));
    reads(&db, "k1", "v1", &format!("{tag}: reopened"));
    for k in [&b"k5"[..], b"a", b"k6", b"k7"] {
        assert!(read_vec(&db, k).is_empty(), "{tag}: reopened, refused");
    }
    // The batch: a refused one was never written; one whose sync failed
    // is the device's to say, whole or not at all.
    let held = batch
        .iter()
        .filter(|(k, v)| read_vec(&db, k) == vec![v.clone()])
        .count();
    let none = batch.iter().all(|(k, _)| read_vec(&db, k).is_empty());
    match how {
        RunCut::Refused => assert!(none, "{tag}: reopened, the refused batch"),
        RunCut::FailedSync => assert!(
            none || held == batch.len(),
            "{tag}: reopened, the batch whose sync failed is held whole or not at all: {held}"
        ),
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_run_cut_at_its_failed_sync_is_written_over_no_entry_a_reader_holds() {
    a_cut_run("sync", base(), RunCut::FailedSync, false);
    a_cut_run(
        "sync-files",
        common::files(base()),
        RunCut::FailedSync,
        false,
    );
    a_cut_run(
        "sync-one",
        Options {
            one_file: true,
            ..base()
        },
        RunCut::FailedSync,
        false,
    );
}

#[test]
fn a_run_cut_by_a_refused_commit_is_written_over_no_entry_a_reader_holds() {
    a_cut_run("refused", base(), RunCut::Refused, false);
    // The run's commit held for a whole piece, and written as the store is
    // dropped with its failure kept.
    a_cut_run(
        "refused-held",
        held_run_opts(HELD_PIECE),
        RunCut::Refused,
        false,
    );
    a_cut_run(
        "refused-files",
        common::files(base()),
        RunCut::Refused,
        false,
    );
    a_cut_run(
        "refused-one",
        Options {
            one_file: true,
            ..base()
        },
        RunCut::Refused,
        false,
    );
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_run_cut_under_a_cipher_is_written_over_no_entry_a_reader_holds() {
    a_cut_run("sync-cipher", under_cipher(), RunCut::FailedSync, true);
    a_cut_run("refused-cipher", under_cipher(), RunCut::Refused, true);
}

/// The writer's own scan of a batch staged on an open run, then the
/// batch cut out of the run's table by a commit that answers a kept
/// failure (`RunCut`): the writer's scan after it reads none of the batch.
/// A scan files the keys written since its snapshot into the writer's own
/// forms, and a cut that leaves those standing hands the batch back to the
/// next scan, the table's log no longer than the scan last read it.
/// `cache` scans by the block cache's path (`Options::scan_block_cache`)
/// over a partition, the count of such scans read; without it by the merge.
///
/// A handle under `Isolation::Dirty` that scanned the batch staged is held
/// to what the writer is: its point reads read none of the batch, and
/// neither does its scan. The cut moves no generation and leaves the
/// table's log shorter than the handle last read it, which is how the
/// handle's next scan knows its snapshot holds what it no longer reads
/// (`Reader::log_behind`); before that it handed the whole batch back.
fn a_cut_run_scanned_first(tag: &str, opts: Options, how: RunCut, cache: bool) {
    let d = scratch(&format!("dur-runcut-scan-{tag}"));
    let cause = "a test failed this landing";
    let opts = Options {
        seal_bytes: 64 << 20,
        l0_trigger: 1000,
        scan_block_cache: cache,
        ..opts
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    if cache {
        // A partition, which the block path asks for.
        for i in 0..200u32 {
            db.append(format!("b{i:04}").as_bytes(), b"part");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    }
    if how == RunCut::Refused {
        db.put(b"a0", b"h");
        db.commit().unwrap();
        db.hold_seal_landing(true);
        db.seal().unwrap();
    }
    let batch: Vec<Vec<u8>> = (0..40u32)
        .map(|i| format!("k2-{i:03}").into_bytes())
        .collect();
    db.append(b"k1", b"v1");
    db.commit().unwrap();
    assert!(db.run_synced_bytes().is_some(), "{tag}: premise, a run");
    if how == RunCut::Refused {
        db.fail_next_landing();
        db.hold_seal_landing(false);
        wait_for("the failed landing", || db.seals_wedged());
        ss_wedged(
            Err(ss_commit_answer(&mut db)),
            cause,
            &format!("{tag}: the commit that hears the stop"),
        );
        assert!(
            db.run_synced_bytes().is_some(),
            "{tag}: premise, the run stands behind the stop"
        );
    }
    let scanned = |db: &Db, from: &[u8]| {
        let mut seen: Vec<Vec<u8>> = Vec::new();
        db.scan(
            from,
            usize::MAX,
            kv(&mut |k, _| {
                if k.starts_with(b"k2-") {
                    seen.push(k.to_vec())
                }
            }),
        )
        .unwrap();
        seen
    };
    // A scan before the batch, so that the writer's forms stand, and one
    // of the batch staged.
    assert!(scanned(&db, b"").is_empty(), "{tag}: premise, no batch yet");
    for k in &batch {
        db.append(k, b"staged");
    }
    assert_eq!(scanned(&db, b""), batch, "{tag}: premise, the staged batch");
    let dirty = db.reader().unwrap();
    dirty.set_isolation(supdb::Isolation::Dirty);
    let dirty_scan = |r: &Reader| {
        let mut n = 0;
        r.scan(
            b"",
            usize::MAX,
            kv(&mut |k, _| n += usize::from(k.starts_with(b"k2-"))),
        )
        .unwrap();
        n
    };
    assert_eq!(
        dirty_scan(&dirty),
        batch.len(),
        "{tag}: premise, a Dirty handle scans the staged batch"
    );
    // The path, by the blocks the scans built over the partition.
    let built = db.blocks_built();
    assert_eq!(
        built.0 + built.1 > 0,
        cache,
        "{tag}: premise, the scan's path: {built:?}"
    );
    match how {
        RunCut::FailedSync => {
            db.fail_next_run_sync();
            let e = db.commit().expect_err("the commit's sync fails");
            assert!(e.to_string().contains(KEPT), "{tag}: kept: {e}");
        }
        RunCut::Refused => {
            ss_wedged(db.commit(), cause, &format!("{tag}: the batch's commit"));
        }
    }
    assert!(
        db.run_synced_bytes().is_some(),
        "{tag}: premise, the run stands and its table is live behind the cut"
    );
    for from in [&b""[..], b"k2-", b"k2-020"] {
        let seen = scanned(&db, from);
        assert!(
            seen.is_empty(),
            "{tag}: the writer's scan from {:?} behind the cut reads {} keys of the batch \
             whose commit failed",
            String::from_utf8_lossy(from),
            seen.len()
        );
    }
    for k in &batch {
        assert!(read_vec(&db, k).is_empty(), "{tag}: the writer's read");
    }
    reads(&db, "k1", "v1", &format!("{tag}: the commit before stands"));
    // The Dirty handle that scanned the batch staged, pinned.
    for k in &batch {
        assert!(
            read_vec(&dirty, k).is_empty(),
            "{tag}: the Dirty handle's point read"
        );
    }
    assert_eq!(
        dirty_scan(&dirty),
        0,
        "{tag}: a Dirty handle that scanned the batch staged scans it behind the cut"
    );
    drop(dirty);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_writers_scan_behind_a_runs_failed_sync_reads_none_of_its_batch() {
    a_cut_run_scanned_first("sync-merge", base(), RunCut::FailedSync, false);
}

#[test]
fn a_writers_scan_behind_a_runs_refused_commit_reads_none_of_its_batch() {
    a_cut_run_scanned_first("refused-merge", base(), RunCut::Refused, false);
}

#[test]
fn a_writers_block_scan_behind_a_runs_failed_sync_reads_none_of_its_batch() {
    a_cut_run_scanned_first("sync-cache", base(), RunCut::FailedSync, true);
}

#[test]
fn a_writers_block_scan_behind_a_runs_refused_commit_reads_none_of_its_batch() {
    a_cut_run_scanned_first("refused-cache", base(), RunCut::Refused, true);
}

/// A `seal` behind a seal queue that stopped, with no commit since: the
/// writer has not looked at the segment work's answer, which a commit's
/// look takes and `seal` does not make. It answers the kept failure as a
/// commit does, before it takes anything: the batch staged for it goes to
/// no log and no table, is read by nothing after, and is not there at the
/// reopen. `run` stages it on an open ordered run, whose seal is the
/// run's commit and close; without it, on the log's table.
fn a_seal_behind_a_stop_nobody_heard(tag: &str, opts: Options, run: bool) {
    let d = scratch(&format!("dur-seal-unheard-{tag}"));
    let cause = "a test failed this landing";
    let opts = Options {
        seal_bytes: 64 << 20,
        l0_trigger: 1000,
        sync: SyncPolicy::Always,
        ..opts
    };
    let inline = !opts.publish_in_background;
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.put(b"a0", b"h");
    db.commit().unwrap();
    if inline {
        // The writer drives the landing itself: the seal, or the flush
        // after it, meets the failure and answers it, and the stop stands
        // behind that answer, which is the first.
        db.fail_next_landing();
        let e = db
            .seal()
            .and_then(|()| db.flush())
            .expect_err("the seal's landing fails");
        assert!(
            e.to_string().contains(cause),
            "{tag}: the first answer: {e}"
        );
        assert!(db.seals_wedged(), "{tag}: premise, the queue stopped");
    } else {
        db.hold_seal_landing(true);
        db.seal().unwrap();
    }
    if run {
        db.append(b"k1", b"v1");
        if inline {
            ss_wedged(db.commit(), cause, &format!("{tag}: the run's commit"));
        } else {
            db.commit().unwrap();
            assert!(db.run_synced_bytes().is_some(), "{tag}: premise, a run");
        }
    }
    if !inline {
        db.fail_next_landing();
        db.hold_seal_landing(false);
        wait_for("the failed landing", || db.seals_wedged());
    }
    // No commit since the stop. The batch, above every key where a run
    // is open and so the run's.
    if run {
        db.append(b"k9", b"staged");
    } else {
        db.put(b"k9", b"staged");
    }
    let logs = |d: &Path| -> u64 {
        std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.starts_with("wal-") || n.starts_with("direct-")
            })
            .map(|e| e.metadata().unwrap().len())
            .sum()
    };
    let before = logs(&d);
    ss_wedged(db.seal(), cause, &format!("{tag}: the seal"));
    assert_eq!(
        logs(&d),
        before,
        "{tag}: the refused seal's batch was written to the log or the run"
    );
    assert!(
        read_vec(&db, b"k9").is_empty(),
        "{tag}: the batch a refused seal carried is read by the writer"
    );
    ss_wedged(db.commit(), cause, &format!("{tag}: a commit after"));
    ss_wedged(db.seal(), cause, &format!("{tag}: a seal after"));
    ss_wedged(db.flush(), cause, &format!("{tag}: a flush after"));
    drop(db);
    let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{tag}: reopens: {e}"));
    reads(&db, "a0", "h", &format!("{tag}: reopened"));
    if run && !inline {
        reads(&db, "k1", "v1", &format!("{tag}: reopened"));
    }
    assert!(
        read_vec(&db, b"k9").is_empty(),
        "{tag}: reopened, the batch a refused seal carried"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_seal_behind_a_stopped_queue_nobody_heard_answers_it_and_logs_nothing() {
    a_seal_behind_a_stop_nobody_heard("log", base(), false);
}

#[test]
fn a_runs_seal_behind_a_stopped_queue_nobody_heard_answers_it_and_writes_nothing() {
    a_seal_behind_a_stop_nobody_heard("run", base(), true);
}

/// The same with the segment work on the writer's thread
/// (`Options::publish_in_background` off), where the writer meets the
/// failure itself and every call after its answer answers it.
#[test]
fn a_seal_behind_a_stopped_queue_answers_it_with_the_segment_work_inline() {
    let inline = || Options {
        publish_in_background: false,
        ..base()
    };
    a_seal_behind_a_stop_nobody_heard("log-inline", inline(), false);
    a_seal_behind_a_stop_nobody_heard("run-inline", inline(), true);
}

/// A run whose fdatasync failed is not closed into a segment a manifest
/// names: a write below the greatest leaves the run, and its close would
/// finish the file and fsync it -- a retry of the failed sync, which Linux
/// answers `Ok` -- and the landing's manifest would name a file whose
/// pages the device never took. The power cut cuts every name of the
/// run's file to what its fdatasyncs covered, and the store still opens,
/// with every commit acknowledged before the failure; the reopened store
/// commits again.
#[test]
fn a_run_whose_fdatasync_failed_is_not_closed_into_a_named_segment() {
    for (tag, o) in run_arms() {
        let d = scratch(&format!("dur-runsync-leave-{tag}"));
        let crash = scratch(&format!("dur-runsync-leave-{tag}-crash"));
        let mut db = Db::create(&d, o.clone()).unwrap();
        db.append(b"k1", b"v1");
        db.commit().unwrap();
        db.fail_next_run_sync();
        db.append(b"k2", b"v2");
        assert!(db.commit().is_err(), "{tag}: the failed fdatasync");
        let ino = run_ino(&db, &d);
        let covered = db.run_synced_bytes().expect("the run is open");
        // Below the greatest: the run is left, and its close begins.
        db.put(b"a", b"A");
        kept(
            db.commit(),
            &format!("{tag}: the commit of the write that left"),
        );
        let _ = db.settle();
        power_cut(&db, &d, &crash, ino, covered);
        db.crash();
        let mut db =
            Db::open(&crash, o.clone()).unwrap_or_else(|e| panic!("{tag}: the cut opens: {e}"));
        reads(
            &db,
            "k1",
            "v1",
            &format!("{tag}: acknowledged before the failure"),
        );
        db.put(b"z", b"Z");
        db.commit().expect("a reopened store commits");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&crash);
    }
}

/// Under a cipher the run's file is a memory file and its commits go to
/// the log as well (`Db::log_run`); a failed write of the run's file fails
/// the commit before its batch is logged, and the batch is dropped as in
/// the clear: no handle reads it, no call after it writes it to the file
/// or the log, the store goes on, and a power cut -- the memory file gone,
/// the log cut to what a sync covered -- reads the run's commits before it
/// and the batch after it and none of the batch.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_run_write_that_failed_under_a_cipher_drops_its_batch_unlogged() {
    let tag = "cipher";
    let d = scratch(&format!("dur-runwrite-{tag}"));
    let crash = scratch(&format!("dur-runwrite-{tag}-crash"));
    let opts = under_cipher();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.append(b"k1", b"v1");
    db.commit().unwrap();
    assert_eq!(db.direct_runs(), (1, 1), "{tag}: the premise, a logged run");
    let h = db.reader().unwrap();
    db.fail_next_run_write();
    db.append(b"k2", b"v2");
    injected(db.commit(), &format!("{tag}: the failed write's commit"));
    assert!(read_vec(&h, b"k2").is_empty(), "{tag}: read by no handle");
    assert!(read_vec(&db, b"k2").is_empty(), "{tag}: nor by the writer");
    assert_eq!(
        db.direct_runs(),
        (1, 1),
        "{tag}: the batch whose commit failed was never logged"
    );
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: a commit of nothing after: {e}"));
    db.sync()
        .unwrap_or_else(|e| panic!("{tag}: a sync after: {e}"));
    db.append(b"k3", b"v3");
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: the next batch in order: {e}"));
    reads(&h, "k1", "v1", &format!("{tag}: reads go on"));
    reads(&h, "k3", "v3", &format!("{tag}: the batch after"));
    assert!(read_vec(&h, b"k2").is_empty(), "{tag}: nor after it");
    drop(h);
    let (log, synced, _) = db.wal_durable();
    copy_live(&db, &d, &crash);
    db.crash();
    std::fs::OpenOptions::new()
        .write(true)
        .open(crash.join(log.file_name().unwrap()))
        .unwrap()
        .set_len(synced)
        .unwrap();
    {
        let (at, what) = (&crash, "the power cut");
        let db = Db::open(at, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {what} opens: {e}"));
        reads(
            &db,
            "k1",
            "v1",
            &format!("{tag}, {what}: before the failure"),
        );
        reads(&db, "k3", "v3", &format!("{tag}, {what}: the batch after"));
        assert!(
            read_vec(&db, b"k2").is_empty(),
            "{tag}, {what}: a batch whose commit failed"
        );
        drop(db);
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// The same under a cipher where the policy syncs no commit of the test's:
/// the refused write fails the commit it was made in, which had logged
/// nothing of the batch, and the store goes on.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_buffered_run_write_that_failed_under_a_cipher_drops_its_batch() {
    let d = scratch("dur-runwrite-cipher-buffered");
    let opts = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        ..under_cipher()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.append(b"k1", b"v1");
    db.commit().unwrap();
    assert_eq!(db.direct_runs(), (1, 1), "the premise, a logged run");
    let h = db.reader().unwrap();
    db.fail_next_run_write();
    db.append(b"k2", b"v2");
    injected(
        db.commit(),
        "the failed write's commit, which does not sync",
    );
    assert!(read_vec(&h, b"k2").is_empty(), "read by no handle");
    assert_eq!(db.direct_runs(), (1, 1), "the batch was never logged");
    db.append(b"k3", b"v3");
    db.commit()
        .unwrap_or_else(|e| panic!("the next batch in order: {e}"));
    db.sync().unwrap_or_else(|e| panic!("a sync after: {e}"));
    reads(&h, "k1", "v1", "reads go on");
    reads(&h, "k3", "v3", "the batch after");
    drop(h);
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    reads(&db, "k1", "v1", "reopened");
    reads(&db, "k3", "v3", "reopened");
    assert!(
        read_vec(&db, b"k2").is_empty(),
        "reopened, the dropped batch"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Under a cipher a failed fdatasync of the run's memory file is kept as
/// in the clear: nothing is retried.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_failed_run_fdatasync_is_kept_under_a_cipher() {
    let d = scratch("dur-runsync-cipher");
    let mut db = Db::create(&d, under_cipher()).unwrap();
    db.append(b"k1", b"v1");
    db.commit().unwrap();
    db.fail_next_run_sync();
    db.append(b"k2", b"v2");
    assert!(db.commit().is_err(), "the failed fdatasync");
    kept(db.commit(), "a commit of nothing after");
    kept(db.sync(), "a sync after");
    reads(&db, "k1", "v1", "reads go on");
    drop(db);
    let db = Db::open(&d, under_cipher()).unwrap();
    reads(&db, "k1", "v1", "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

fn hkey(k: u32) -> Vec<u8> {
    format!("key-{k:06}").into_bytes()
}

fn hval(k: u32) -> Vec<u8> {
    format!("value-{k:06}-{}", "x".repeat(100)).into_bytes()
}

fn wait_count(n: &std::sync::atomic::AtomicU64, at_least: u64, what: &str) {
    wait_for(what, || {
        n.load(std::sync::atomic::Ordering::Acquire) >= at_least
    });
}

/// The helper thread behind a marked segment's writer -- a direct run's --
/// fails its fdatasync of part of the records; it keeps the error for the
/// finish, and the writer's own fdatasync, on the same open file
/// description, reports nothing. The writer's `sync` answers the helper's
/// failure, and every `sync` after it.
#[test]
fn a_marked_segments_sync_reports_its_helpers_failed_sync() {
    let d = scratch("dur-helper-writer");
    let failed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let opts = SegmentOptions {
        write_piece: 4096,
        sync_ahead: 16384,
        fail_helper_syncs: Some(failed.clone()),
        ..Default::default()
    };
    let mut w = SegmentWriter::create(d.join("run.sup"), &opts).unwrap();
    // A direct run's writer: records first, a marker a batch.
    w.set_inline_max(256);
    w.set_marks(true);
    for k in 0..3000u32 {
        w.begin(&hkey(k)).unwrap();
        w.value(&hval(k));
        w.end_with(false).unwrap();
    }
    w.mark().unwrap();
    // Several `sync_ahead`s are on the file: the helper's turn comes, and
    // its sync fails.
    wait_count(&failed, 1, "the helper never took its turn at a sync");
    assert!(
        w.sync().is_err(),
        "a sync over records whose earlier fdatasync failed is not answered Ok"
    );
    assert!(w.sync().is_err(), "nor is the sync after it");
    drop(w);
    let _ = std::fs::remove_dir_all(&d);
}

/// A marked segment's own fdatasync that failed is every sync's answer
/// after it, and its finish's: none of them is a retry Linux would answer
/// `Ok` over pages it marked clean.
#[test]
fn a_marked_segments_failed_sync_is_every_later_syncs_answer() {
    // On a thread of its own with an end: a writer that stops being stuck
    // after a held write meets the full piece it holds at every turn of its
    // write, writes nothing and loops there, and the test fails where it
    // would hang.
    let (tx, rx) = std::sync::mpsc::channel();
    // Named as the test's thread, whose directories the body takes (`dir`).
    let name = std::thread::current()
        .name()
        .unwrap_or("a thread with no name")
        .to_string();
    std::thread::Builder::new()
        .name(name)
        .spawn(move || {
            let r = std::panic::catch_unwind(a_marked_segments_failed_sync_body);
            let _ = tx.send(r);
        })
        .unwrap();
    match rx.recv_timeout(std::time::Duration::from_secs(60)) {
        Ok(Ok(())) => {}
        Ok(Err(p)) => std::panic::resume_unwind(p),
        Err(_) => {
            panic!("the writer made no progress for a minute: a write after its held failure loops")
        }
    }
}

fn a_marked_segments_failed_sync_body() {
    // Once to the finish, and once to a batch after the failure: the
    // writer is one a store has kept (`Db::lost`) by then and writes
    // nothing more through, so neither goes on past its answer.
    for batch_after in [false, true] {
        let d = scratch("dur-writer-sync-kept");
        let opts = SegmentOptions {
            write_piece: 4096,
            ..Default::default()
        };
        let mut w = SegmentWriter::create(d.join("run.sup"), &opts).unwrap();
        w.set_inline_max(256);
        w.set_marks(true);
        for k in 0..100u32 {
            w.begin(&hkey(k)).unwrap();
            w.value(&hval(k));
            w.end_with(false).unwrap();
        }
        w.mark().unwrap();
        w.fail_next_sync();
        let first = w.sync().expect_err("the failed fdatasync");
        assert!(first.to_string().contains("injected"), "{first}");
        // A sync with nothing new to write: nothing is owed, and a retried
        // fdatasync would answer Ok over the pages the failed one left.
        let again = w
            .sync()
            .expect_err("a sync with nothing new after the failed fdatasync");
        assert!(again.to_string().contains("injected"), "{again}");
        if batch_after {
            // The first of a batch's pieces to reach the file is refused,
            // since no write after the failed fdatasync is trusted, and
            // nothing is held for a later sync.
            let mut refused = None;
            for k in 100..200u32 {
                let r = w.begin(&hkey(k)).and_then(|()| {
                    w.value(&hval(k));
                    w.end_with(false)
                });
                if let Err(e) = r {
                    refused = Some(e);
                    break;
                }
            }
            let refused = refused
                .or_else(|| w.mark().err())
                .expect("a write after the failed fdatasync is refused");
            assert!(
                refused.to_string().contains("fdatasync"),
                "the write answers the sync that failed: {refused}"
            );
        } else {
            assert!(w.finish(1).is_err(), "the finish, whose fsync is the retry");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A writer that is not a run's -- a seal's, a merge's, a caller's with
/// sorted input -- answers a failed write where it happens: it is given
/// up, and holding the segment's bytes for a sync that never comes would
/// hold them all.
#[test]
fn an_unmarked_segments_failed_write_is_answered_where_it_happens() {
    let d = scratch("dur-writer-write-unmarked");
    let opts = SegmentOptions {
        write_piece: 4096,
        ..Default::default()
    };
    let mut w = SegmentWriter::create(d.join("seg.sup"), &opts).unwrap();
    w.set_inline_max(256);
    w.fail_next_write();
    let mut failed = false;
    for k in 0..1000u32 {
        w.begin(&hkey(k)).unwrap();
        w.value(&hval(k));
        if w.end_with(false).is_err() {
            failed = true;
            break;
        }
    }
    assert!(
        failed,
        "the failed write is the answer of the call that met it"
    );
    drop(w);
    let _ = std::fs::remove_dir_all(&d);
}

/// A commit with nothing new for a run that owes nothing syncs nothing:
/// under the buffered policy the run's file stays synced where it was.
#[test]
fn a_commit_of_nothing_in_a_run_that_owes_nothing_syncs_nothing() {
    for (tag, o) in run_arms() {
        let d = scratch(&format!("dur-run-nothing-{tag}"));
        let opts = Options {
            sync: SyncPolicy::EveryN(u32::MAX),
            ..o
        };
        let mut db = Db::create(&d, opts).unwrap();
        db.append(b"k1", b"v1");
        db.commit().unwrap();
        let before = db.run_synced_bytes().expect("a run open");
        db.commit().unwrap();
        assert_eq!(
            db.run_synced_bytes(),
            Some(before),
            "{tag}: a commit of nothing synced the run"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A `flush` that fails with an error answered once has made nothing
/// durable, and leaves `SyncPolicy::EveryN`'s count of the commits no sync
/// covered as it stood: the policy's next sync is at its nth commit since
/// the last, and a `flush` that answers `Ok` starts the count again.
#[test]
fn a_flush_that_failed_leaves_the_count_of_unsynced_commits() {
    let d = scratch("dur-flush-count");
    let opts = Options {
        sync: SyncPolicy::EveryN(4),
        direct_ingest: false,
        ..base()
    };
    let mut db = Db::create(&d, opts).unwrap();
    // The store's first drain syncs the log beside its seal, which starts
    // the count too (`Options::drain_syncs_beside`).
    put_commit(&mut db, &key(20), "v").unwrap();
    db.flush().unwrap();
    for i in 0..3 {
        put_commit(&mut db, &key(i), "v").unwrap();
    }
    assert!(db.wal_unsynced(), "premise: three of four, no sync");
    db.put_segment_work_err("a merge's, answered once");
    db.flush().expect_err("the merge's failure");
    assert!(db.wal_unsynced(), "premise: the flush synced nothing");
    put_commit(&mut db, &key(3), "v").unwrap();
    assert!(!db.wal_unsynced(), "the fourth commit since the last sync");
    for i in 4..6 {
        put_commit(&mut db, &key(i), "v").unwrap();
    }
    db.flush().unwrap();
    for i in 6..9 {
        put_commit(&mut db, &key(i), "v").unwrap();
        assert!(db.wal_unsynced(), "counted from the flush, commit {i}");
    }
    put_commit(&mut db, &key(9), "v").unwrap();
    assert!(!db.wal_unsynced());
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The commit `SyncPolicy::EveryN` is due at, of a run of ordered ingest,
/// syncs the frames older than the run and then fails to write its own
/// batch: the commits of the run before it are still unsynced, so the next
/// commit is due.
#[test]
fn a_runs_refused_batch_leaves_its_commits_counted_as_unsynced() {
    let d = scratch("dur-run-count");
    let opts = Options {
        sync: SyncPolicy::EveryN(4),
        ..base()
    };
    let mut db = Db::create(&d, opts).unwrap();
    // Greatest first, so that neither opens a run, and then their seal, so
    // that the next key above them finds the table empty.
    for i in [2, 1] {
        put_commit(&mut db, &key(i), "v").unwrap();
    }
    db.hold_seal_landing(true);
    db.seal().unwrap();
    db.append(key(3).as_bytes(), b"v");
    db.commit().unwrap();
    assert!(db.run_attends().is_some(), "premise: a run is open");
    assert!(db.wal_unsynced(), "premise: frames older than it");
    db.append(key(4).as_bytes(), b"v");
    db.fail_next_run_write();
    db.commit().expect_err("the fourth, whose write is refused");
    assert!(db.wal_unsynced(), "premise: the run is behind no sync");
    db.append(key(5).as_bytes(), b"v");
    db.commit().unwrap();
    assert!(!db.wal_unsynced(), "the next commit is due");
    db.hold_seal_landing(false);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The same through the store: under `EveryN(2)` the second commit is the
/// policy's sync of the run, and the helper's fdatasync of the first
/// batch's pieces failed before it. The commit answers the failure, and
/// every commit and sync after it answers it in the kept words. So where
/// the run closed by its size at the first commit, its file synced through
/// another open, which nothing was told to.
#[test]
fn a_due_commit_is_not_acknowledged_over_a_failed_helper_sync() {
    a_due_commit_over_a_failed_helper_sync(Options::default().seal_bytes, true);
    a_due_commit_over_a_failed_helper_sync(64 << 10, false);
}

fn a_due_commit_over_a_failed_helper_sync(seal_bytes: usize, open: bool) {
    let d = scratch("dur-helper-commit");
    let failed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let opts = Options {
        sync: SyncPolicy::EveryN(2),
        seal_bytes,
        segment: SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            fail_helper_syncs: Some(failed.clone()),
            ..Default::default()
        },
        ..base()
    };
    let mut db = Db::create(&d, opts).unwrap();
    // The seal's thread kept from its finish, which hears the helper too.
    db.hold_seal_landing(true);
    // Ascending into an empty store: a direct run.
    for k in 0..3000u32 {
        db.append(&hkey(k), &hval(k));
    }
    db.commit().unwrap(); // the policy's first of two: no sync
    wait_count(&failed, 1, "the run's helper never took its turn at a sync");
    let synced = db.run_synced_bytes();
    assert_eq!(synced.is_some(), open, "premise: the run open, or closed");
    db.append(&hkey(3000), &hval(3000));
    assert!(
        db.commit().is_err(),
        "the policy's sync, after the run's records failed theirs, is not answered Ok"
    );
    if open {
        assert_eq!(
            db.run_synced_bytes(),
            synced,
            "nothing counts as synced over the helper's failure"
        );
    }
    kept(db.commit(), "a commit of nothing after");
    kept(db.sync(), "a sync after");
    db.hold_seal_landing(false);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// H1 under the shipped policy: under `Always` every commit of a run is
/// its own sync, and the helper thread behind the writer fails its
/// fdatasync of the pieces a large batch lands. The commits that met the
/// race may answer either way; once the helper has stored its failure,
/// the next commit answers it, nothing counts as synced over it, and
/// every commit and sync after answers it in the kept words.
#[test]
fn a_commit_under_always_is_not_acknowledged_over_a_failed_helper_sync() {
    let d = scratch("dur-helper-always");
    let failed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let opts = Options {
        segment: SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            fail_helper_syncs: Some(failed.clone()),
            ..Default::default()
        },
        ..base()
    };
    assert!(matches!(opts.sync, SyncPolicy::Always), "the premise");
    let mut db = Db::create(&d, opts).unwrap();
    // Each batch is many `sync_ahead`s of pieces landed before its commit's
    // own sync: the helper's turn comes inside one of them.
    // The first commit that answers the failure may be one of these: the
    // count it leaves is held to the one before it wherever it falls.
    let mut k = 0u32;
    let mut answered = false;
    for _ in 0..20 {
        for _ in 0..3000 {
            db.append(&hkey(k), &hval(k));
            k += 1;
        }
        // No run before the first: nothing of it synced.
        let before = db.run_synced_bytes().unwrap_or(0);
        if db.commit().is_err() {
            assert_eq!(
                db.run_synced_bytes(),
                Some(before),
                "nothing counts as synced over the helper's failure, in the batches"
            );
            answered = true;
            break;
        }
        if failed.load(std::sync::atomic::Ordering::Acquire) > 0 {
            break;
        }
    }
    assert!(open_run(&d), "the premise, a run");
    wait_count(&failed, 1, "the run's helper never took its turn at a sync");
    if !answered {
        let synced = db.run_synced_bytes();
        db.append(&hkey(k), &hval(k));
        k += 1;
        assert!(
            db.commit().is_err(),
            "a commit's sync, after the run's records failed theirs, is not answered Ok"
        );
        assert_eq!(
            db.run_synced_bytes(),
            synced,
            "nothing counts as synced over the helper's failure"
        );
    }
    db.append(&hkey(k + 1), &hval(k + 1));
    kept(db.commit(), "a commit after");
    kept(db.commit(), "a commit of nothing after");
    kept(db.sync(), "a sync after");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

// ---------------------------------------------------------------------
// log-at-open: what an open makes of the log a crash left. A process kill
// keeps the page cache, so the frames an open replays are visible whether
// or not any fdatasync covered them, and the first sync or flush after the
// open has to make them durable; and a log file no sync ever covered can
// come back from a power cut with its first sector zero, which is a log
// with nothing in it and never a refusal.
// ---------------------------------------------------------------------

/// A plain log's header length: its own eight bytes, the kind byte their
/// last, and page 0's header behind them, the log being laid in pages; and
/// the loose kind, its paged bit set.
const WAL_HEAD: u64 = 8 + 16;
const WAL_KIND_AT: u64 = 7;
const WAL_LOOSE_KIND: u8 = 0x10 | 5;

fn bkey(batch: char, i: u32) -> Vec<u8> {
    format!("{batch}{i:04}").into_bytes()
}

fn bval(batch: char, i: u32) -> Vec<u8> {
    format!("v-{batch}-{i}").into_bytes()
}

fn put_batch(db: &mut Db, batch: char, n: u32) {
    for i in 0..n {
        db.put(&bkey(batch, i), &bval(batch, i));
    }
    db.commit().unwrap();
}

/// The log files of a store, by name, in id order.
fn wal_names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("wal-"))
        .collect();
    v.sort();
    v
}

/// Every file of a store by name with its bytes: what a refused open must
/// leave as it found.
fn files_of(d: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().unwrap().is_file())
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).unwrap(),
            )
        })
        .collect()
}

/// The power cut, applied to a copy of the store's files in `crash`: each
/// log file cut to the longest length an fdatasync of it covered in any
/// of the `lives` traced (`Db::wal_syncs_traced`), and never below its
/// header of `head` bytes, which a power cut may keep whether or not it
/// was synced; and a header whose kind was rewritten chained after its
/// file's last fdatasync put back loose, as the device may still hold it.
/// Nothing a sync covered is taken. The files named in `whole` keep what
/// no sync covered as well, as the device may have written it back: the
/// state where a later file's frames survive a cut of an earlier one's.
fn power_cut_logs(crash: &Path, lives: &[&[(PathBuf, Option<u64>)]], head: u64, whole: &[&str]) {
    for name in wal_names(crash) {
        let mut durable = 0u64;
        let mut chained_unsynced = false;
        for (p, ev) in lives.iter().flat_map(|l| l.iter()) {
            if p.file_name().map(|n| n.to_string_lossy() == name.as_str()) != Some(true) {
                continue;
            }
            match ev {
                Some(len) => {
                    durable = durable.max(*len);
                    chained_unsynced = false;
                }
                None => chained_unsynced = true,
            }
        }
        let path = crash.join(&name);
        let len = std::fs::metadata(&path).unwrap().len();
        let keep = if whole.contains(&name.as_str()) {
            len
        } else {
            durable.max(head.min(len))
        };
        assert!(
            durable <= len,
            "{name}: a sync covered more than the file holds"
        );
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        if keep < len {
            f.set_len(keep).unwrap();
        }
        if chained_unsynced && len > WAL_KIND_AT {
            use std::os::unix::fs::FileExt;
            f.write_at(&[WAL_LOOSE_KIND], WAL_KIND_AT).unwrap();
        }
    }
}

fn every_key_of(db: &Reader, batches: &[(char, u32)], what: &str) {
    for &(batch, n) in batches {
        for i in 0..n {
            assert_eq!(
                read_vec(db, &bkey(batch, i)),
                vec![bval(batch, i)],
                "{what}: key {batch}{i:04}, acknowledged before the power cut, is gone after it"
            );
        }
    }
}

/// The batches of `batches` an open shows, which under a buffered policy
/// must be a prefix of them in commit order, each whole or absent.
fn a_prefix_of(db: &Reader, batches: &[(char, u32)], what: &str) -> usize {
    let mut shown = 0;
    for (at, &(batch, n)) in batches.iter().enumerate() {
        let here = (0..n)
            .filter(|&i| !read_vec(db, &bkey(batch, i)).is_empty())
            .count() as u32;
        assert!(
            here == 0 || here == n,
            "{what}: batch {batch} is in part, {here} keys of {n}"
        );
        if here == n {
            assert_eq!(shown, at, "{what}: batch {batch} without a batch before it");
            shown += 1;
        }
    }
    shown
}

fn buffered() -> Options {
    Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        ..base()
    }
}

/// Life 1: batch `a` committed and synced, batch `b` committed and left
/// unsynced, then a process kill: the page cache keeps batch `b`. `put`
/// throughout, so every write goes through the log. Under `Always` the
/// same file is what a kill between batch `b`'s write and its fdatasync
/// leaves: `b` not acknowledged before the kill, visible after the reopen.
/// The kill is a copy of the files at that instant, opened in place of
/// the store (`killed`). Returns what life 1's syncs covered.
fn life_one(d: &Path, opts: Options) -> Vec<(PathBuf, Option<u64>)> {
    let mut db = Db::create(made(d), opts).unwrap();
    db.trace_wal_syncs(true);
    put_batch(&mut db, 'a', 100);
    db.sync().unwrap();
    put_batch(&mut db, 'b', 100);
    let (_, synced, written) = db.wal_durable();
    assert!(
        written > synced,
        "life 1 leaves batch b unsynced: synced {synced}, written {written}"
    );
    assert_eq!(
        db.levels(),
        (0, 0),
        "life 1: the log alone holds both batches"
    );
    let traced = db.wal_syncs_traced();
    killed(db, d);
    traced
}

/// Where a store whose kill `killed` copies into `d` is made.
fn made(d: &Path) -> PathBuf {
    let m = d.with_extension("made");
    let _ = std::fs::remove_dir_all(&m);
    m
}

/// A process kill of `db`, made where `made(d)` names: its files copied
/// into `d` as they stand, which keeps whatever the page cache holds, and
/// the store closed, its own directory gone. The copy is opened in the
/// store's place; a store under a cipher is one open in the process, so
/// the original is dropped before that open, never forgotten.
fn killed(db: Db, d: &Path) {
    let m = d.with_extension("made");
    copy_live(&db, &m, d);
    drop(db);
    let _ = std::fs::remove_dir_all(&m);
}

/// The reopen that replays batch `b` out of the page cache, with its syncs
/// traced from the open on.
fn life_two(d: &Path, opts: Options) -> Db {
    let mut db = Db::open(d, opts).unwrap();
    db.trace_wal_syncs(true);
    assert_eq!(
        read_vec(&db, &bkey('b', 7)),
        vec![bval('b', 7)],
        "precondition: the reopen made batch b visible"
    );
    db
}

/// The syncs of the live log `live` an open makes before it cuts it, the file
/// `len` bytes as the open found it: none where the open can tell what the
/// kernel holds of it, and anywhere else (`common::PAGES_COUNTED`) the one
/// behind its writing the file again.
fn written_again(live: &Path, len: u64) -> Vec<(PathBuf, Option<u64>)> {
    match common::PAGES_COUNTED {
        true => vec![],
        false => vec![(live.to_path_buf(), Some(len))],
    }
}

fn a_sync_after_a_reopen(tag: &str, life1: Options, opts: Options, head: u64) {
    let d = scratch(&format!("dur-reopen-sync-{tag}"));
    let crash = scratch(&format!("dur-reopen-sync-{tag}-cut"));
    let one = life_one(&d, life1);
    let mut db = life_two(&d, opts.clone());
    // The acknowledgement: everything visible before it is durable.
    db.sync().unwrap();
    copy_live(&db, &d, &crash);
    power_cut_logs(&crash, &[&one, &db.wal_syncs_traced()], head, &[]);
    drop(db);
    let db = Db::open(&crash, opts).unwrap();
    every_key_of(
        &db,
        &[('a', 100), ('b', 100)],
        &format!("{tag}: sync after a reopen"),
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_sync_after_a_reopen_makes_the_replayed_writes_durable_buffered() {
    a_sync_after_a_reopen("everyn", buffered(), buffered(), WAL_HEAD);
}

#[test]
fn a_sync_after_a_reopen_makes_the_replayed_writes_durable_always() {
    a_sync_after_a_reopen("always", buffered(), base(), WAL_HEAD);
}

/// The sealed log's header, the kind and the file's wrapped key, is longer
/// than the plain one's; the power cut keeps all of it or a prefix only
/// where no sync covered it, and here life 1's sync did.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_sync_after_a_reopen_makes_the_replayed_writes_durable_under_a_cipher() {
    let o = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        ..under_cipher()
    };
    a_sync_after_a_reopen("cipher", o.clone(), o, WAL_HEAD);
}

/// Run with the store's merges on and off: on, the drain joins a merge
/// whose synced publish names its segment before the answer, so a slot
/// left owed is superseded there; off, the drain's own slot is all that
/// names it, and only the order of the answer and the slot's fdatasync
/// keeps the replayed writes.
fn a_flush_after_a_reopen(tag: &str, life1: Options, opts: Options) {
    a_flush_after_a_reopen_once(tag, life1.clone(), opts.clone());
    let off = Options {
        compact: false,
        ..opts
    };
    a_flush_after_a_reopen_once(&format!("{tag}-nomerge"), life1, off);
}

fn a_flush_after_a_reopen_once(tag: &str, life1: Options, opts: Options) {
    let d = scratch(&format!("dur-reopen-flush-{tag}"));
    let crash = scratch(&format!("dur-reopen-flush-{tag}-cut"));
    let one = life_one(&d, life1);
    let mut db = life_two(&d, opts.clone());
    // The slots as they stand, durable as far as this test is concerned.
    let slots = ["manifest", "manifest.alt"];
    let before: Vec<Option<Vec<u8>>> = slots
        .iter()
        .map(|s| std::fs::read(d.join(s)).ok())
        .collect();
    // A slot the drain leaves owed is not synced until the hold lifts, so
    // the instant after the answer can be copied.
    db.hold_owed_slot(true);
    db.flush().unwrap();
    let owed = db.owed_slots_held();
    // A slot owed parks the segment work at the hold before its
    // fdatasync, where nothing else lands; with none owed it is paused.
    if owed > 0 {
        copy_held(&d, &crash);
    } else {
        copy_live(&db, &d, &crash);
    }
    power_cut_logs(&crash, &[&one, &db.wal_syncs_traced()], WAL_HEAD, &[]);
    if owed > 0 {
        // The slot the drain wrote, its fdatasync not yet run: a power cut
        // may keep the slots as they were before the write.
        for (s, b) in slots.iter().zip(&before) {
            match b {
                Some(bytes) => std::fs::write(crash.join(s), bytes).unwrap(),
                None => {
                    let _ = std::fs::remove_file(crash.join(s));
                }
            }
        }
    }
    db.hold_owed_slot(false);
    drop(db);
    let db = Db::open(&crash, opts).unwrap();
    every_key_of(
        &db,
        &[('a', 100), ('b', 100)],
        &format!("{tag}: flush after a reopen"),
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_flush_after_a_reopen_is_answered_only_once_its_writes_are_durable_buffered() {
    a_flush_after_a_reopen("everyn", buffered(), buffered());
}

#[test]
fn a_flush_after_a_reopen_is_answered_only_once_its_writes_are_durable_always() {
    a_flush_after_a_reopen("always", buffered(), base());
}

/// The same under a cipher: the drain's segment gets its envelope and its
/// slot names it, and the log's sealed records are what the flush covers.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_flush_after_a_reopen_is_answered_only_once_its_writes_are_durable_under_a_cipher() {
    let o = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        ..under_cipher()
    };
    a_flush_after_a_reopen("cipher", o.clone(), o);
}

/// The instrument the flush tests above read their power cut by, held to
/// firing: a drain over a log that owes nothing is answered before its
/// slot's fdatasync, so with the hold on the answer comes with a slot
/// counted owed, and the closed log file the slot covers is still in the
/// directory however long the hold stands -- a power cut there that
/// takes the slot replays it. Without this, a hold that counted nothing
/// would let those tests keep the drain's slot through the cut, and a
/// drain answered before the slot of a log that owes frames would pass
/// them; and a hold that held nothing would retire the file before the
/// copy. And the count is of slots still owed: one a merge's synced
/// publish superseded before the answer is not, or those tests would put
/// back a slot the device holds and fail a drain for nothing.
#[test]
fn a_drain_answered_before_its_slots_sync_keeps_the_log_file_the_slot_covers() {
    let d = scratch("dur-owed-slot");
    let crash = scratch("dur-owed-slot-cut");
    // The seal syncs and closes the log file it covers, so the drain's
    // slot is what retires a file, and the log owes nothing at the drain;
    // no merge, whose synced publish would supersede the slot before the
    // answer.
    let opts = Options {
        seal_rotates_wal: true,
        compact: false,
        ..base()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    put_batch(&mut db, 'a', 100);
    assert!(!db.wal_unsynced(), "precondition: the log owes nothing");
    let closed = wal_names(&d)[0].clone();
    let slots = ["manifest", "manifest.alt"];
    let before: Vec<Option<Vec<u8>>> = slots
        .iter()
        .map(|s| std::fs::read(d.join(s)).ok())
        .collect();
    db.hold_owed_slot(true);
    db.flush().unwrap();
    assert!(
        db.owed_slots_held() > 0,
        "the drain over a log that owes nothing left its slot owed"
    );
    // Held, the slot's fdatasync and the retirement behind it wait; a hold
    // that does not hold retires the file within this.
    for _ in 0..30 {
        assert!(
            d.join(&closed).exists(),
            "the closed log file {closed} retired before the slot that covers it was synced"
        );
        // Kept (tests/data/sleeps.txt): an absence over a window: a hold that
        // held nothing would retire the file in it, and no seam counts the
        // segment work parked at the owed slot's hold.
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // The segment work is parked at the owed slot's hold, before its
    // fdatasync, where nothing else lands.
    copy_held(&d, &crash);
    for (s, b) in slots.iter().zip(&before) {
        match b {
            Some(bytes) => std::fs::write(crash.join(s), bytes).unwrap(),
            None => {
                let _ = std::fs::remove_file(crash.join(s));
            }
        }
    }
    db.hold_owed_slot(false);
    db.settle().unwrap();
    assert!(
        !d.join(&closed).exists(),
        "the slot, synced, retires the closed log file {closed}"
    );
    assert!(
        wal_names(&crash).contains(&closed),
        "the copy holds the closed log file"
    );
    drop(db);
    let db = Db::open(&crash, opts.clone())
        .unwrap_or_else(|e| panic!("the slot a power cut took before its sync: {e}"));
    every_key_of(&db, &[('a', 100)], "a drain whose slot a power cut took");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
    // With the merges on, the drain joins a merge whose synced publish
    // supersedes the slot before the answer: nothing is owed then, and
    // the closed file is retired behind the durable slot.
    let opts = Options {
        compact: true,
        ..opts
    };
    let mut db = Db::create(&d, opts).unwrap();
    put_batch(&mut db, 'a', 100);
    let closed = wal_names(&d)[0].clone();
    db.hold_owed_slot(true);
    db.flush().unwrap();
    assert_eq!(
        db.owed_slots_held(),
        0,
        "a slot a merge's publish superseded before the answer counted owed"
    );
    assert!(
        !d.join(&closed).exists(),
        "the superseding slot, synced, retired the closed log file {closed}"
    );
    db.hold_owed_slot(false);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// `r` is a failure whose words hold `words`.
fn kept_words(r: supdb::Result<()>, words: &str, what: &str) {
    let e = r.expect_err(what).to_string();
    assert!(e.contains(words), "{what}: {e}");
}

/// The wait for forced forms answers a failure the store keeps under every
/// form option, whether the writer has heard it or not, and is `Ok` before.
#[test]
fn a_wait_for_forced_forms_answers_the_kept_failure_under_every_option() {
    use supdb::ZPages;
    for (n, zpages) in [ZPages::Off, ZPages::Auto, ZPages::Always]
        .into_iter()
        .enumerate()
    {
        for heard in [true, false] {
            let what = format!("{zpages:?}, heard: {heard}");
            let d = scratch(&format!("dur-forced-kept-{n}-{heard}"));
            let opts = Options { zpages, ..base() };
            let mut db = Db::create(&d, opts).unwrap();
            put_batch(&mut db, 'a', 100);
            db.zpages_settle().unwrap();
            db.put(b"b", b"b");
            if heard {
                db.fail_next_wal_sync();
                db.commit().expect_err(&what);
            } else {
                db.commit().unwrap();
                db.fail_next_landing();
                db.seal().unwrap();
                wait_for("the failed landing", || db.seals_wedged());
            }
            for _ in 0..2 {
                kept_words(db.zpages_settle(), "until it is reopened", &what);
            }
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A buffered store whose log rotated by size with frames no sync had
/// covered, killed: two log files, the closed one loose, the live one's
/// header saying so, both read back by the open out of the page cache.
fn rotated_and_killed(d: &Path, opts: Options) -> (Vec<(PathBuf, Option<u64>)>, u32) {
    let mut db = Db::create(made(d), opts).unwrap();
    db.trace_wal_syncs(true);
    let val = "x".repeat(100);
    let mut i = 0u32;
    while db.seal_waits().wal_rotations == 0 {
        put_commit(&mut db, &format!("r{i:07}"), &val).unwrap();
        i += 1;
        assert!(i < 10_000, "the log never rotated");
    }
    put_commit(&mut db, "s0000000", &val).unwrap();
    assert!(db.seal_waits().rotated_unsynced > 0, "a loose rotation");
    assert_eq!(
        db.levels(),
        (0, 0),
        "nothing sealed: both files hold frames"
    );
    let traced = db.wal_syncs_traced();
    assert!(traced.is_empty(), "nothing synced in life 1: {traced:?}");
    killed(db, d);
    assert_eq!(wal_names(d).len(), 2, "two log files");
    (traced, i)
}

fn rotating() -> Options {
    Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        seal_rotates_wal: false,
        seal_bytes: 64 << 10,
        seal_max_pct: 0,
        ..base()
    }
}

/// The reopen of a store whose closed log file was left loose: a sync
/// after it makes the closed file's replayed frames durable as well as the
/// live file's. Synced alone, the live file's header is rewritten chained
/// over a closed file a power cut can still cut, and the open after that
/// cut reads a gap at a chained boundary and refuses the store.
#[test]
fn a_sync_after_a_reopen_makes_a_replayed_loose_log_file_durable() {
    let d = scratch("dur-reopen-loose");
    let crash = scratch("dur-reopen-loose-cut");
    let opts = rotating();
    let (one, n) = rotated_and_killed(&d, opts.clone());
    let mut db = Db::open(&d, opts.clone()).unwrap();
    db.trace_wal_syncs(true);
    db.sync().unwrap();
    copy_live(&db, &d, &crash);
    power_cut_logs(&crash, &[&one, &db.wal_syncs_traced()], WAL_HEAD, &[]);
    drop(db);
    let db = Db::open(&crash, opts)
        .unwrap_or_else(|e| panic!("a store synced after its reopen is refused: {e}"));
    let val = "x".repeat(100);
    for i in 0..n {
        reads(&db, &format!("r{i:07}"), &val, "the closed file's frames");
    }
    reads(&db, "s0000000", &val, "the live file's frame");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// The reopen of a store whose live log holds replayed frames no sync
/// covered, past the size a rotation closes a file at, and a commit of
/// nothing, which rotates it before anything else is written or synced:
/// the file it closes is loose, and the new file's header says so, so a
/// power cut that takes the replayed frames and keeps a commit after the
/// rotation leaves a log that ends at the boundary. Closed as chained, the
/// commit after reads as a gap after a synced file, a record lost, and the
/// open refuses.
#[test]
fn a_rotation_after_a_reopen_leaves_the_replayed_file_loose() {
    let d = scratch("dur-reopen-rotate");
    let crash = scratch("dur-reopen-rotate-cut");
    let one = life_one(&d, buffered());
    let opts = Options {
        seal_bytes: 4096,
        ..rotating()
    };
    let mut db = life_two(&d, opts.clone());
    assert!(
        db.wal_durable().2 >= 4096,
        "the replayed file is past the size"
    );
    // The table is past `seal_bytes` too, so the commits may hand it to a
    // seal: held before its landing, so the copy is of a store whose seal
    // is in flight, and never of a listing taken before a segment's rename
    // beside a manifest copied after the slot that names it, which is no
    // state a crash leaves. Let go before anything here can fail, so a
    // red run is not a hung one.
    db.hold_seal_landing(true);
    let rotate = db.commit();
    let rotations = db.seal_waits().wal_rotations;
    let after = put_commit(&mut db, "s0000000", "S");
    let levels = db.levels();
    copy_live(&db, &d, &crash);
    db.hold_seal_landing(false);
    rotate.unwrap();
    assert_eq!(rotations, 1, "the commit of nothing rotated");
    after.unwrap();
    assert_eq!(levels, (0, 0), "nothing landed");
    // The new file's frame written back, the replayed file's tail lost.
    let newest = wal_names(&crash).pop().unwrap();
    assert_eq!(newest, "wal-00000001", "the rotation's file");
    power_cut_logs(
        &crash,
        &[&one, &db.wal_syncs_traced()],
        WAL_HEAD,
        &[newest.as_str()],
    );
    drop(db);
    let db = Db::open(&crash, opts).unwrap_or_else(|e| {
        panic!("a power cut a buffered store may meet after a rotation is refused: {e}")
    });
    every_key_of(&db, &[('a', 100)], "synced in life 1");
    a_prefix_of(&db, &[('b', 100)], "replayed in life 2");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A reopen whose live log file's header a power cut had lost, beside a
/// closed file it replayed frames out of the page cache from: the header
/// the open writes says the file before it is loose, since no sync has
/// covered that file's frames, so a commit after it that the device kept
/// while it lost the closed file's tail reads as the log's end. Written
/// chained, it reads as a record lost and the open refuses.
#[test]
fn a_header_an_open_writes_beside_an_unsynced_closed_file_is_loose() {
    let d = scratch("dur-reopen-newhead");
    let crash = scratch("dur-reopen-newhead-cut");
    let opts = rotating();
    let (one, _) = rotated_and_killed(&d, opts.clone());
    // The live file's header lost, its page with it.
    let live = d.join(wal_names(&d).last().unwrap());
    let mut bytes = std::fs::read(&live).unwrap();
    let n = bytes.len().min(4096);
    bytes[..n].fill(0);
    std::fs::write(&live, &bytes).unwrap();
    let mut db = Db::open(&d, opts.clone())
        .unwrap_or_else(|e| panic!("a lost header of a never-synced log is refused: {e}"));
    db.trace_wal_syncs(true);
    put_commit(&mut db, "t0000000", "T").unwrap();
    copy_live(&db, &d, &crash);
    // A power cut that keeps what a sync covered, the open's of the closed
    // file with it, and the live file as it was written back. Of the live
    // file the syncs from the cut that emptied it on: the one before covered
    // what the cut took.
    let newest = wal_names(&crash).pop().unwrap();
    let since = |syncs: Vec<(PathBuf, Option<u64>)>| {
        let live = |p: &Path| p.ends_with(&newest);
        let emptied = syncs.iter().position(|(p, n)| live(p) && *n == Some(0));
        let emptied = emptied.expect("the open's cut of the lost header, synced");
        let kept = syncs.into_iter().enumerate();
        let kept = kept.filter(|(i, (p, _))| !live(p) || *i >= emptied);
        kept.map(|(_, sync)| sync).collect::<Vec<_>>()
    };
    let two = since(db.wal_syncs_traced());
    power_cut_logs(&crash, &[&one, &two], WAL_HEAD, &[newest.as_str()]);
    let at_once = Db::open(&crash, opts.clone())
        .unwrap_or_else(|e| panic!("a power cut a buffered store may meet is refused: {e}"));
    drop(at_once);
    // Then a sync, which syncs the closed file and rewrites the header
    // chained, both durable with it: damage after the power cut that takes
    // the closed file's frames is a gap the open refuses, never the log's
    // end with the acknowledged commit dropped.
    db.sync().unwrap();
    copy_live(&db, &d, &crash);
    let two = since(db.wal_syncs_traced());
    power_cut_logs(&crash, &[&one, &two], WAL_HEAD, &[]);
    drop(db);
    let names = wal_names(&crash);
    std::fs::OpenOptions::new()
        .write(true)
        .open(crash.join(&names[0]))
        .unwrap()
        .set_len(WAL_HEAD)
        .unwrap();
    let found = files_of(&crash);
    match Db::open(&crash, opts) {
        Ok(db) => reads(&db, "t0000000", "T", "acknowledged by the sync"),
        Err(e) => {
            assert!(
                e.to_string().contains("sequence gap"),
                "refused for the gap: {e}"
            );
            assert_eq!(files_of(&crash), found, "a refused open leaves the files");
        }
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A store that crashed with nothing to replay -- closed; killed after a
/// flush whose manifest covers every frame; killed with a closed file the
/// manifest covers still beside the live one, as a kill between the
/// manifest's sync and the file's removal leaves it -- or whose replayed
/// frames the open synced itself, cutting a torn tail off them, reopens to
/// a log nothing is owed: a sync and a flush after it issue no fdatasync
/// of the log beyond the open's own, which the trace begins with where the
/// open cut a tail and nowhere else, but the one that names a live file
/// with nothing in it. (A commit of nothing under `Always`
/// syncs the log whatever was replayed.)
#[test]
fn a_reopen_with_nothing_replayed_owes_its_log_no_sync() {
    for (tag, how) in [
        ("closed", 0u8),
        ("killed after a flush", 1),
        ("killed with a torn tail", 2),
        ("killed beside a covered closed file", 3),
        (
            "killed beside a covered closed file, the live header lost",
            4,
        ),
    ] {
        let d = scratch(&format!("dur-reopen-clean-{how}"));
        for opts in [buffered(), base()] {
            let _ = std::fs::remove_dir_all(&d);
            let life1 = if how >= 3 { rotating() } else { buffered() };
            let mut db = Db::create(made(&d), life1).unwrap();
            put_batch(&mut db, 'a', 100);
            if how == 0 {
                db.close().unwrap();
                copy_closed(&d.with_extension("made"), &d);
            } else if how == 1 {
                db.flush().unwrap();
                db.settle().unwrap();
                killed(db, &d);
            } else if how == 2 {
                put_batch(&mut db, 'b', 100);
                killed(db, &d);
                let wal = d.join("wal-00000000");
                let mut f = std::fs::OpenOptions::new().append(true).open(&wal).unwrap();
                std::io::Write::write_all(&mut f, &[9, 0, 0, 0, 1]).unwrap();
            } else {
                let val = "x".repeat(100);
                let mut i = 0u32;
                while db.seal_waits().wal_rotations == 0 {
                    put_commit(&mut db, &format!("r{i:07}"), &val).unwrap();
                    i += 1;
                    assert!(i < 10_000, "the log never rotated");
                }
                let before = d.with_extension("before");
                copy_live(&db, &d.with_extension("made"), &before);
                db.flush().unwrap();
                db.settle().unwrap();
                killed(db, &d);
                assert!(
                    !d.join("wal-00000000").exists(),
                    "the flush retired the closed file"
                );
                std::fs::copy(before.join("wal-00000000"), d.join("wal-00000000")).unwrap();
                let _ = std::fs::remove_dir_all(&before);
                if how == 4 {
                    // Whatever the live file holds the flush covered;
                    // its every byte zero is a first sector a power cut
                    // took, with nothing behind it a replay could keep.
                    let names = wal_names(&d);
                    let last = d.join(names.last().unwrap());
                    let len = std::fs::metadata(&last).unwrap().len() as usize;
                    assert!(
                        names.len() == 2 && len >= 8,
                        "{tag}: two log files, the live one its header at least: {names:?}, {len}"
                    );
                    std::fs::write(&last, vec![0u8; len]).unwrap();
                }
            }
            let last = d.join(wal_names(&d).last().unwrap());
            let found = std::fs::metadata(last).unwrap().len();
            let mut db = Db::open(&d, opts.clone()).unwrap();
            db.trace_wal_syncs(true);
            let at_open = db.wal_syncs_traced();
            let (live, _, written) = db.wal_durable();
            if how == 2 {
                let mut want = written_again(&live, found);
                want.push((live.clone(), Some(written)));
                assert_eq!(
                    at_open, want,
                    "{tag}: the open's cut synced the live file to its frames"
                );
            } else if how == 4 {
                assert_eq!(
                    at_open,
                    vec![(live.clone(), Some(0))],
                    "{tag}: the open's cut of the lost header synced the live file empty"
                );
            } else {
                assert_eq!(at_open, vec![], "{tag}: the open synced nothing");
            }
            every_key_of(&db, &[('a', 100)], tag);
            // A live file of a header alone owes its name the directory's
            // sync, and its frames nothing.
            let (frames, loose, name, bare) = db.wal_owed();
            assert_eq!(
                (frames, loose),
                (false, 0),
                "{tag}: the reopened log owes nothing"
            );
            assert_eq!(name, bare, "{tag}: a name is owed by a bare file alone");
            db.sync().unwrap();
            db.flush().unwrap();
            // What a bare file's name is owed is paid by the first call that
            // promises anything, the file synced behind it, once.
            let mut owed = at_open.clone();
            if bare {
                owed.push((live.clone(), Some(WAL_HEAD)));
            }
            assert_eq!(
                db.wal_syncs_traced(),
                owed,
                "{tag}: a reopen with nothing replayed synced its log"
            );
            if how == 4 {
                // No file before the header the open wrote is owed a
                // sync, so it says chained, and the first sync with frames
                // to cover rewrites nothing.
                assert_ne!(
                    std::fs::read(&live).unwrap()[WAL_KIND_AT as usize],
                    WAL_LOOSE_KIND,
                    "{tag}: the header the open wrote beside covered files says loose"
                );
                put_batch(&mut db, 'c', 10);
                db.sync().unwrap();
                let after = db.wal_syncs_traced();
                assert!(
                    after[owed.len()..].iter().all(|(_, e)| e.is_some()),
                    "{tag}: the first sync after the open rewrote the live header: {after:?}"
                );
            }
            drop(db);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The sync that syncs a loose file and rewrites the live file's header
/// chained makes that header durable with it: after a power cut the
/// boundary still says the file before was synced, so damage that takes
/// that file's frames is a gap the open refuses, where a header left loose
/// on the device would read it as the log's end and drop the live file's
/// acknowledged frames with nothing said.
#[test]
fn a_sync_that_chains_a_loose_boundary_makes_the_chained_header_durable() {
    let d = scratch("dur-chain-durable");
    let crash = scratch("dur-chain-durable-cut");
    let opts = rotating();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.trace_wal_syncs(true);
    let val = "x".repeat(100);
    let mut i = 0u32;
    while db.seal_waits().wal_rotations == 0 {
        put_commit(&mut db, &format!("r{i:07}"), &val).unwrap();
        i += 1;
        assert!(i < 10_000, "the log never rotated");
    }
    put_commit(&mut db, "s0000000", &val).unwrap();
    db.sync().unwrap();
    copy_live(&db, &d, &crash);
    power_cut_logs(&crash, &[&db.wal_syncs_traced()], WAL_HEAD, &[]);
    drop(db);
    // Damage after the power cut: the closed file's frames gone.
    let names = wal_names(&crash);
    assert_eq!(names.len(), 2, "the closed file and the live one");
    std::fs::OpenOptions::new()
        .write(true)
        .open(crash.join(&names[0]))
        .unwrap()
        .set_len(WAL_HEAD)
        .unwrap();
    let found = files_of(&crash);
    match Db::open(&crash, opts) {
        Ok(db) => {
            // Opened: it must hold every acknowledged frame, which it
            // cannot, the damage having taken some.
            for i in 0..i {
                reads(&db, &format!("r{i:07}"), &val, "acknowledged by the sync");
            }
            reads(&db, "s0000000", &val, "acknowledged by the sync");
        }
        Err(e) => {
            assert!(
                e.to_string().contains("sequence gap"),
                "refused for the gap: {e}"
            );
            assert_eq!(files_of(&crash), found, "a refused open leaves the files");
        }
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// `n` bytes from the start of `p` made zero, the length kept: what a
/// power cut leaves of the pages of a file no fdatasync covered, the
/// inode's size and any later page surviving.
fn zero_prefix(p: &Path, n: usize) {
    let mut bytes = std::fs::read(p).unwrap();
    let n = n.min(bytes.len());
    bytes[..n].fill(0);
    std::fs::write(p, &bytes).unwrap();
}

/// The live log file's real path (under a cipher, where the directory the
/// store names is not the real one) and its name.
fn live_wal_name(db: &Db) -> String {
    let (p, _, _) = db.wal_durable();
    p.file_name().unwrap().to_string_lossy().into_owned()
}

fn a_store_just_created(tag: &str, opts: Options) {
    let d = scratch(&format!("dur-created-header-{tag}"));
    let crash = scratch(&format!("dur-created-header-{tag}-cut"));
    let db = Db::create(&d, opts.clone()).unwrap();
    let wal = live_wal_name(&db);
    let (p, synced, written) = db.wal_durable();
    assert_eq!(synced, 0, "{tag}: no sync covered the header");
    drop(db);
    let real = p.parent().unwrap().to_path_buf();
    assert_eq!(
        std::fs::metadata(real.join(&wal)).unwrap().len(),
        written,
        "{tag}: a fresh store's log holds only its header"
    );
    copy_closed(&real, &crash);
    zero_prefix(&crash.join(&wal), usize::MAX);
    let mut db = Db::open(&crash, opts.clone()).unwrap_or_else(|e| {
        panic!("{tag}: a store whose log header never reached the device is refused: {e}")
    });
    put_commit(&mut db, "after", "A").unwrap();
    drop(db);
    let db = Db::open(&crash, opts).unwrap();
    reads(
        &db,
        "after",
        "A",
        &format!("{tag}: committed after the open"),
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A store just created: `Db::create` returned `Ok`, the log's header was
/// written and never synced, and a power cut that keeps the file's size
/// and not its page leaves zeroes under `wal-00000000`. The store opens,
/// empty, and takes writes that a reopen reads back.
#[test]
fn a_store_just_created_opens_after_a_power_cut_loses_its_logs_unsynced_header() {
    a_store_just_created("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_store_just_created_opens_after_a_power_cut_loses_its_logs_unsynced_header_under_a_cipher() {
    a_store_just_created("cipher", under_cipher());
}

/// The default store, durable, loaded in key order: every commit goes to
/// the direct run and fdatasyncs the run's own file, so each one is
/// acknowledged, and the log is never synced -- it holds its header alone,
/// unsynced, for the whole load. A power cut that loses that header must
/// not cost the acknowledged commits: the store opens and reads every one,
/// at this open and at the next.
#[test]
fn acknowledged_direct_run_commits_survive_a_power_cut_that_loses_the_logs_unsynced_header() {
    let d = scratch("dur-run-header");
    let crash = scratch("dur-run-header-cut");
    let opts = base();
    assert!(
        matches!(opts.sync, SyncPolicy::Always),
        "the default is durable"
    );
    let k = |i: u32| format!("k{i:05}").into_bytes();
    let val = vec![7u8; 100];
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut n = 0u32;
    for _ in 0..64 {
        for _ in 0..8 {
            db.append(&k(n), &val);
            n += 1;
        }
        db.commit().unwrap();
    }
    drop(db);
    assert!(
        open_run(&d),
        "an ordered load on a fresh store opens a direct run"
    );
    assert_eq!(
        std::fs::metadata(d.join("wal-00000000")).unwrap().len(),
        WAL_HEAD,
        "the log holds only its header, which no fdatasync of it has covered"
    );
    copy_closed(&d, &crash);
    zero_prefix(&crash.join("wal-00000000"), usize::MAX);
    let mut refused = Vec::new();
    for round in 0..2 {
        match Db::open(&crash, opts.clone()) {
            Ok(db) => {
                for i in 0..n {
                    assert_eq!(
                        read_vec(&db, &k(i)),
                        vec![val.clone()],
                        "open {round}, key {i}"
                    );
                }
                drop(db);
            }
            Err(e) => refused.push(format!("open {round}: {e}")),
        }
    }
    assert!(
        refused.is_empty(),
        "acknowledged commits made unreachable by a lost log header: {refused:#?}"
    );
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A buffered store: commits never sync, and a flush acknowledges them by
/// a segment and a manifest without syncing the log
/// (`Options::drain_syncs_beside` off, which
/// syncs the log beside a store's first drain and so never leaves this
/// state there, where a later drain's does). The log's header and frames may then
/// never be synced in the file's life, and a power cut can leave its first
/// page zero -- with the later pages written back by the kernel, or with
/// the whole file zero. Everything the flush acknowledged is in the
/// segment, and the store opens and reads it, in either case.
fn a_flush_survives_a_lost_first_page(tag: &str, base: Options) {
    let opts = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        direct_ingest: false,
        drain_syncs_beside: false,
        ..base
    };
    let k = |i: u32| format!("k{:05}", (i * 7919) % 100_000).into_bytes();
    let val = vec![7u8; 100];
    let d = scratch(&format!("dur-buffered-header-{tag}"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let wal = live_wal_name(&db);
    let n = 400u32;
    for c in 0..n / 8 {
        for i in c * 8..c * 8 + 8 {
            db.append(&k(i), &val);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    assert_eq!(db.wal_durable().1, 0, "{tag}: nothing synced the log");
    drop(db);
    let len = std::fs::metadata(d.join(&wal)).unwrap().len();
    assert!(
        len > 2 * 4096,
        "{tag}: the flush left the live log with its frames, over several pages: {len}"
    );
    let mut failed = Vec::new();
    for (name, zeroed) in [("page", 4096usize), ("whole", usize::MAX)] {
        let crash = scratch(&format!("dur-buffered-header-{tag}-{name}"));
        copy_closed(&d, &crash);
        zero_prefix(&crash.join(&wal), zeroed);
        match Db::open(&crash, opts.clone()) {
            Ok(db) => {
                for i in 0..n {
                    assert_eq!(
                        read_vec(&db, &k(i)),
                        vec![val.clone()],
                        "{tag} {name}, key {i}"
                    );
                }
                drop(db);
            }
            Err(e) => failed.push(format!("{name}: {e}")),
        }
        let _ = std::fs::remove_dir_all(&crash);
    }
    assert!(
        failed.is_empty(),
        "{tag}: a flushed store refused for a log no sync ever covered: {failed:#?}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_flush_survives_a_power_cut_that_loses_the_first_page_of_a_never_synced_log() {
    a_flush_survives_a_lost_first_page("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_flush_survives_a_power_cut_that_loses_the_first_page_of_a_never_synced_log_under_a_cipher() {
    a_flush_survives_a_lost_first_page("cipher", under_cipher());
}

/// A durable store whose log rotated by size: the commit that crossed the
/// boundary was synced into the closed file, and the new file's header
/// was written and not synced. A power cut that loses it leaves the
/// newest file zero, and the store opens with every commit the closed
/// file holds.
#[test]
fn a_log_file_a_rotation_began_whose_header_a_power_cut_lost_opens_with_every_commit_before_it() {
    let d = scratch("dur-rotated-header");
    let crash = scratch("dur-rotated-header-cut");
    let opts = Options {
        seal_rotates_wal: false,
        seal_bytes: 64 << 10,
        seal_max_pct: 0,
        ..base()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let val = "x".repeat(100);
    let mut i = 0u32;
    while db.seal_waits().wal_rotations == 0 {
        put_commit(&mut db, &format!("r{i:07}"), &val).unwrap();
        i += 1;
        assert!(i < 10_000, "the log never rotated");
    }
    assert_eq!(db.levels(), (0, 0), "nothing sealed");
    copy_live(&db, &d, &crash);
    drop(db);
    let names = wal_names(&crash);
    assert_eq!(
        names.len(),
        2,
        "the closed file and the one the rotation began"
    );
    assert_eq!(
        std::fs::metadata(crash.join(&names[1])).unwrap().len(),
        WAL_HEAD,
        "the new file holds its header alone"
    );
    zero_prefix(&crash.join(&names[1]), usize::MAX);
    let db = Db::open(&crash, opts)
        .unwrap_or_else(|e| panic!("a lost header of a never-synced log file is refused: {e}"));
    for i in 0..i {
        reads(&db, &format!("r{i:07}"), &val, "acknowledged under Always");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A closed log file no sync ever covered, its first page lost: a buffered
/// store's first file after a loose rotation. The log ends there; the
/// files after it continue a tail the power cut took, and the store opens
/// as the state before it.
#[test]
fn an_older_log_file_whose_unsynced_header_a_power_cut_lost_opens_as_the_logs_end() {
    let d = scratch("dur-older-header");
    let crash = scratch("dur-older-header-cut");
    let opts = rotating();
    let (_, _) = rotated_and_killed(&d, opts.clone());
    copy_closed(&d, &crash);
    let names = wal_names(&crash);
    zero_prefix(&crash.join(&names[0]), 4096);
    let db = Db::open(&crash, opts)
        .unwrap_or_else(|e| panic!("a lost header of a never-synced log file is refused: {e}"));
    // Nothing of either file was acknowledged; what shows is a prefix,
    // which with the first file's first page gone is nothing.
    assert!(
        read_vec(&db, b"r0000000").is_empty(),
        "the frames behind a lost first page are not replayed"
    );
    assert!(
        read_vec(&db, b"s0000000").is_empty(),
        "nothing after a lost tail is replayed"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// Under `Always`, a frame behind a zero header is a frame no sync
/// covered, since a sync covers the header too: here a buffered life's
/// commits after a durable life's, in the file the durable life's rotation
/// began, its first sector lost -- with the rest of its first page kept,
/// and with that page lost whole. The open drops them, as a power cut may,
/// and reads every commit the durable life acknowledged.
#[test]
fn frames_behind_a_lost_first_sector_are_dropped_as_unsynced() {
    for lost in [512usize, 4096] {
        let d = scratch(&format!("dur-behind-header-{lost}"));
        let crash = scratch(&format!("dur-behind-header-{lost}-cut"));
        let always = Options {
            seal_rotates_wal: false,
            seal_bytes: 64 << 10,
            seal_max_pct: 0,
            ..base()
        };
        let mut db = Db::create(made(&d), always.clone()).unwrap();
        let val = "x".repeat(100);
        let mut i = 0u32;
        while db.seal_waits().wal_rotations == 0 {
            put_commit(&mut db, &format!("r{i:07}"), &val).unwrap();
            i += 1;
            assert!(i < 10_000, "the log never rotated");
        }
        killed(db, &d);
        let buffered = Options {
            sync: SyncPolicy::EveryN(u32::MAX),
            ..always.clone()
        };
        let mut db = Db::open(&d, buffered).unwrap();
        let later = [('c', 100), ('d', 100), ('e', 100), ('f', 100)];
        for (b, n) in later {
            put_batch(&mut db, b, n);
        }
        assert_eq!(db.levels(), (0, 0), "nothing sealed");
        copy_live(&db, &d, &crash);
        drop(db);
        let names = wal_names(&crash);
        assert_eq!(names.len(), 2);
        let newest = crash.join(&names[1]);
        assert!(std::fs::metadata(&newest).unwrap().len() > 2 * 4096);
        zero_prefix(&newest, lost);
        let bytes = std::fs::read(&newest).unwrap();
        assert!(
            bytes[lost..4096.max(lost)].iter().all(|&b| b == 0) == (lost == 4096)
                && bytes[4096..].iter().any(|&b| b != 0),
            "{lost}: frames kept behind the lost bytes, in the first page where a sector alone was lost"
        );
        let db = Db::open(&crash, always).unwrap_or_else(|e| {
            panic!("{lost}: a lost first sector of a never-synced log file is refused: {e}")
        });
        for i in 0..i {
            reads(&db, &format!("r{i:07}"), &val, "acknowledged under Always");
        }
        assert_eq!(
            a_prefix_of(&db, &later, "the buffered life"),
            0,
            "{lost}: frames behind a lost first sector are not replayed"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&crash);
    }
}

/// A first sector of zeroes over commit frames that verify behind it: a
/// power cut that kept a page no sync covered leaves it, and so does damage
/// to a synced sector over acknowledged frames. Where the log runs past its
/// first page, the headers of the pages behind the sector say which: they
/// name the commits a sync had covered when each was laid, so a sector of
/// zeroes before them is damage, and the open refuses, in words, before it
/// keeps or cuts anything. Where the log is one page, nothing behind the
/// sector can say, and the open reads the log as having nothing in it, as
/// it did, keeping the file's bytes first under `wal-<id>.aside` and
/// counting them, so the acknowledged frames are not cut out of existence;
/// a sector of zeroes with nothing behind it keeps nothing.
#[test]
fn a_lost_first_sector_over_frames_that_verify_is_set_aside_and_not_cut() {
    let opts = Options {
        direct_ingest: false,
        ..base()
    };
    // Past its first page: refused, the directory as found.
    let d = scratch("dur-header-paged");
    let mut db = Db::create(made(&d), opts.clone()).unwrap();
    for i in 0..40u32 {
        put_commit(&mut db, &format!("k{i:04}"), &"v".repeat(100)).unwrap();
    }
    killed(db, &d);
    let log = d.join("wal-00000000");
    assert!(
        std::fs::read(&log).unwrap().len() > 4096,
        "premise: commits behind the first page"
    );
    zero_prefix(&log, 512);
    let found = files_of(&d);
    match Db::open(&d, opts.clone()) {
        Ok(_) => panic!("a zeroed first sector before pages that name its commits opened"),
        Err(e) => assert!(
            e.to_string()
                .contains("a page of wal-00000000 says every commit below sequence")
                && e.to_string().contains("a durable commit is missing"),
            "refused in words: {e}"
        ),
    }
    assert_eq!(
        files_of(&d),
        found,
        "a refused open leaves the files, and keeps no copy"
    );
    let _ = std::fs::remove_dir_all(&d);

    // One page: nothing behind the sector says, and the file is set aside.
    let d = scratch("dur-header-aside");
    let mut db = Db::create(made(&d), opts.clone()).unwrap();
    for i in 0..20u32 {
        put_commit(&mut db, &format!("k{i:04}"), &"v".repeat(100)).unwrap();
    }
    killed(db, &d);
    let log = d.join("wal-00000000");
    let was = std::fs::read(&log).unwrap();
    assert!(
        was.len() > 512 && was.len() <= 4096,
        "premise: commits behind the first sector, in one page"
    );
    zero_prefix(&log, 512);
    let damaged = std::fs::read(&log).unwrap();
    let db = Db::open(&d, opts.clone()).expect("a lost first sector opens as a log of nothing");
    assert_eq!(db.seal_waits().wal_set_aside, 1, "the file was set aside");
    drop(db);
    assert_eq!(
        std::fs::read(d.join("wal-00000000.aside")).unwrap(),
        damaged,
        "the bytes the open found, kept whole"
    );
    // Opened again: the copy is no log file and is left where it is.
    let db = Db::open(&d, opts.clone()).expect("a store beside a file set aside opens");
    assert_eq!(db.seal_waits().wal_set_aside, 0);
    drop(db);
    assert!(d.join("wal-00000000.aside").exists());
    let _ = std::fs::remove_dir_all(&d);

    // A sector of zeroes and nothing behind it: a log no sync covered.
    let d = scratch("dur-header-aside-none");
    let db = Db::create(made(&d), opts.clone()).unwrap();
    killed(db, &d);
    zero_prefix(&d.join("wal-00000000"), 512);
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(
        db.seal_waits().wal_set_aside,
        0,
        "nothing behind the sector"
    );
    drop(db);
    assert!(!d.join("wal-00000000.aside").exists());
    let _ = std::fs::remove_dir_all(&d);
}

/// A commit frame the pages' layout splits -- its bytes on both sides of a
/// later page's header -- is a commit behind the lost sector as any is: a
/// file whose one commit lies so is set aside before it is cut.
#[test]
fn a_lost_first_sector_over_a_commit_split_by_a_page_is_set_aside() {
    let opts = Options {
        direct_ingest: false,
        ..common::files(base())
    };
    // One synced batch of one value `len` long, and its log's length.
    let store = |tag: &str, len: usize| {
        let d = scratch(&format!("dur-split-commit-{tag}"));
        let mut db = Db::create(made(&d), opts.clone()).unwrap();
        put_commit(&mut db, "k", &"v".repeat(len)).unwrap();
        killed(db, &d);
        let log = d.join("wal-00000000");
        let n = std::fs::metadata(&log).unwrap().len() as usize;
        (d, log, n)
    };
    const COMMIT: usize = 21;
    let (d, _, n) = store("probe", 100);
    let _ = std::fs::remove_dir_all(&d);
    assert!(n < 4096, "premise: one page: {n}");
    // Where the commit's frame begins: whole at a page's end, split by it
    // at its first, a middle and its last byte, and whole behind it.
    for at in [4096 - COMMIT, 4096 - COMMIT + 1, 4080, 4095, 4096] {
        let (d, log, len) = store(&format!("{at}"), 100 + at - (n - COMMIT));
        assert_eq!(
            len,
            at + COMMIT + if at + COMMIT > 4096 { 16 } else { 0 },
            "premise: the commit's frame begins at {at}"
        );
        zero_prefix(&log, 512);
        let db = Db::open(&d, opts.clone()).unwrap();
        assert_eq!(db.seal_waits().wal_set_aside, 1, "at {at}: set aside");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A log file left under the header of its last life, which a crash at the
/// rotation that recycled it leaves (`Options::recycle_wal`): it holds
/// nothing of its own, and says of the file before it what that life's
/// said. The open begins it again saying what it did, that it synced the
/// file before it: a power cut that takes the commits after leaves the ones
/// the open replayed, and a file before it that lost them is refused.
#[test]
fn a_log_file_under_its_last_lifes_header_is_begun_again() {
    let opts = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        direct_ingest: false,
        ..common::files(base())
    };
    // The last life: a log of another store's first file, which says that
    // everything before it was synced.
    let other = scratch("dur-stale-header-other");
    let mut db = Db::create(&other, opts.clone()).unwrap();
    put_commit(&mut db, "old", "old").unwrap();
    db.crash();
    let old = std::fs::read(other.join("wal-00000000")).unwrap();
    let _ = std::fs::remove_dir_all(&other);

    let d = scratch("dur-stale-header");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    put_commit(&mut db, "k0", "v0").unwrap();
    assert!(db.wal_unsynced(), "premise: nothing synced");
    db.crash();
    std::fs::write(d.join("wal-00000001"), &old).unwrap();
    let mut db = Db::open(&d, opts.clone()).unwrap();
    assert!(read_vec(&db, b"old").is_empty(), "another life's frames");
    reads(&db, "k0", "v0", "replayed");
    put_commit(&mut db, "k1", "v1").unwrap();
    assert!(
        db.wal_durable().0.ends_with("wal-00000001"),
        "premise: the commit went to the recycled file"
    );
    db.crash();
    // Damage: the first file's synced frames gone, the second's kept.
    let cut = |name: &str| {
        std::fs::OpenOptions::new()
            .write(true)
            .open(d.join(name))
            .unwrap()
            .set_len(24)
            .unwrap()
    };
    let first = std::fs::read(d.join("wal-00000000")).unwrap();
    cut("wal-00000000");
    let e = Db::open(&d, opts.clone())
        .err()
        .expect("a synced commit is gone");
    assert!(e.to_string().contains("a durable record is missing"), "{e}");
    std::fs::write(d.join("wal-00000000"), first).unwrap();
    // The power cut: the second file's frames, which nothing synced, gone.
    cut("wal-00000001");
    let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("only unsynced commits were lost: {e}"));
    reads(&db, "k0", "v0", "synced by the open");
    assert!(
        read_vec(&db, b"k1").is_empty(),
        "the log ends where the loss begins"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A zero header over a first sector that still holds frames is not a
/// page a power cut lost -- the page would have gone whole -- but bytes
/// changed on the device, under acknowledged commits: refused, in words,
/// with the store's files left as they were.
#[test]
fn a_zeroed_header_over_frames_in_its_first_sector_is_refused_as_damage() {
    let d = scratch("dur-header-damage");
    let opts = base();
    let mut db = Db::create(made(&d), opts.clone()).unwrap();
    put_commit(&mut db, "k0", "v0").unwrap();
    put_commit(&mut db, "k1", "v1").unwrap();
    killed(db, &d);
    zero_prefix(&d.join("wal-00000000"), WAL_HEAD as usize);
    let found = files_of(&d);
    match Db::open(&d, opts) {
        Ok(_) => panic!("a log whose header was zeroed over acknowledged frames opened"),
        Err(e) => assert!(
            e.to_string().contains("not a supdb WAL"),
            "refused as a log that is not one: {e}"
        ),
    }
    assert_eq!(files_of(&d), found, "a refused open leaves the files");
    let _ = std::fs::remove_dir_all(&d);
}

/// A header that is neither a log's nor zeroes is refused, in words, with
/// the files left as they were: a power cut leaves a page lost or whole. A
/// header of a log's name and a kind this release does not read is refused
/// as maybe a newer release's, unsupported, and not as no log.
#[test]
fn a_foreign_log_header_is_refused() {
    for (tag, head) in [
        ("other-name", *b"SUPDBWX\x04"),
        ("other-kind", *b"SUPDBWL\x09"),
        ("noise", *b"\x00\x00\x00\x00\x00\x00\x00\x01"),
    ] {
        let d = scratch(&format!("dur-header-foreign-{tag}"));
        let opts = base();
        let db = Db::create(&d, opts.clone()).unwrap();
        drop(db);
        {
            use std::os::unix::fs::FileExt;
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(d.join("wal-00000000"))
                .unwrap();
            f.write_at(&head, 0).unwrap();
        }
        let found = files_of(&d);
        match Db::open(&d, opts) {
            Ok(_) => panic!("{tag}: a foreign log header opened"),
            Err(e) if tag == "other-kind" => assert!(
                e.kind() == supdb::ErrorKind::Unsupported
                    && e.to_string().contains("of kind 9")
                    && e.to_string()
                        .contains("an older format or a newer release's"),
                "{tag}: refused as a log of a kind this release does not read: {e}"
            ),
            Err(e) => assert!(
                e.to_string().contains("not a supdb WAL"),
                "{tag}: refused as a log that is not one: {e}"
            ),
        }
        assert_eq!(
            files_of(&d),
            found,
            "{tag}: a refused open leaves the files"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A closed log file whose first sector is zeroes, before a file whose
/// header says chained: the chained header was written by the sync that
/// synced the closed file, header and frames, first, so no power cut
/// leaves that file's first sector lost, and the zeroes are bytes changed
/// on the device under acknowledged commits. The gap they leave before the
/// chained file is refused, in words, plain and sealed, with the store's
/// files as they were found -- never read as the log's end, which would
/// drop the chained file's acknowledged frames with nothing said.
fn a_zero_older_file_before_a_chained_one(tag: &str, base: Options) {
    let d = scratch(&format!("dur-older-zero-chained-{tag}"));
    let opts = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        seal_rotates_wal: false,
        seal_bytes: 64 << 10,
        seal_max_pct: 0,
        ..base
    };
    let mut db = Db::create(made(&d), opts.clone()).unwrap();
    let val = "x".repeat(100);
    let mut i = 0u32;
    while db.seal_waits().wal_rotations == 0 {
        put_commit(&mut db, &format!("r{i:07}"), &val).unwrap();
        i += 1;
        assert!(i < 10_000, "{tag}: the log never rotated");
    }
    put_commit(&mut db, "s0000000", &val).unwrap();
    assert!(
        db.seal_waits().rotated_unsynced > 0,
        "{tag}: a loose rotation"
    );
    // The sync that syncs the closed file and chains the live one.
    db.sync().unwrap();
    assert_eq!(db.levels(), (0, 0), "{tag}: nothing sealed");
    killed(db, &d);
    let names = wal_names(&d);
    assert_eq!(names.len(), 2, "{tag}: the closed file and the live one");
    let live = std::fs::read(d.join(&names[1])).unwrap();
    assert_ne!(
        live[WAL_KIND_AT as usize], WAL_LOOSE_KIND,
        "{tag}: the live header says chained"
    );
    zero_prefix(&d.join(&names[0]), 512);
    let found = files_of(&d);
    match Db::open(&d, opts) {
        Ok(_) => panic!("{tag}: a zeroed log file before a chained one opened as the log's end"),
        Err(e) => assert!(
            e.to_string().contains("sequence gap"),
            "{tag}: refused for the gap: {e}"
        ),
    }
    assert_eq!(
        files_of(&d),
        found,
        "{tag}: a refused open leaves the files"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_zeroed_older_log_file_before_a_chained_one_is_refused_as_damage() {
    a_zero_older_file_before_a_chained_one("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_zeroed_older_log_file_before_a_chained_one_is_refused_as_damage_under_a_cipher() {
    a_zero_older_file_before_a_chained_one("cipher", under_cipher());
}

/// A kill with batch `b` unsynced and a torn batch behind it: the open cuts
/// the tail off and fdatasyncs the live file, which makes `b` durable and
/// is the trace's first record; the sync after it issues nothing more, and
/// a power cut that keeps what the syncs covered -- the open's included,
/// and only because the trace records it -- reads both batches back.
fn a_sync_after_a_reopen_that_cut_a_torn_tail(tag: &str, opts: Options) {
    let d = scratch(&format!("dur-reopen-torn-{tag}"));
    let crash = scratch(&format!("dur-reopen-torn-{tag}-cut"));
    let one = life_one(&d, opts.clone());
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(d.join("wal-00000000"))
            .unwrap();
        std::io::Write::write_all(&mut f, &[9, 0, 0, 0, 1, 2, 3]).unwrap();
    }
    let torn = std::fs::metadata(d.join("wal-00000000")).unwrap().len();
    let mut db = life_two(&d, opts.clone());
    let at_open = db.wal_syncs_traced();
    let (live, _, written) = db.wal_durable();
    // Under a cipher the file's last page shows that it is this store's, and
    // of a store with nothing sealed the open begins the sync of its log
    // ahead of the replay, the torn batch with it.
    let mut want = match tag {
        "cipher" => vec![(live.clone(), Some(torn))],
        _ => written_again(&live, torn),
    };
    want.push((live, Some(written)));
    assert_eq!(at_open, want, "{tag}: the open's cut synced the live file");
    db.sync().unwrap();
    assert_eq!(
        db.wal_syncs_traced(),
        at_open,
        "{tag}: nothing more owed after the open's sync"
    );
    copy_live(&db, &d, &crash);
    // The syncs from the cut on: one before it covered what the cut took.
    let since = db.wal_syncs_traced()[at_open.len() - 1..].to_vec();
    power_cut_logs(&crash, &[&one, &since], WAL_HEAD, &[]);
    drop(db);
    let db = Db::open(&crash, opts).unwrap();
    every_key_of(
        &db,
        &[('a', 100), ('b', 100)],
        &format!("{tag}: sync after a reopen that cut a torn tail"),
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_reopen_that_cuts_a_torn_tail_makes_the_replayed_writes_durable() {
    a_sync_after_a_reopen_that_cut_a_torn_tail("plain", buffered());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_reopen_that_cuts_a_torn_tail_makes_the_replayed_writes_durable_under_a_cipher() {
    let o = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        ..under_cipher()
    };
    a_sync_after_a_reopen_that_cut_a_torn_tail("cipher", o);
}

/// A sync whose fdatasync of a loose file fails returns before it rewrites
/// the live file's header: the kind stays loose in the page cache, so the
/// kernel's write-back of that header beside a power cut that takes the
/// loose file's tail leaves a log that ends at the boundary. A header
/// chained before the loose file was synced, written back, reads that gap
/// as a record lost and the store is refused for a sync that failed.
fn a_failed_loose_sync_leaves_the_header(tag: &str, base: Options) {
    let d = scratch(&format!("dur-loose-fail-head-{tag}"));
    let crash = scratch(&format!("dur-loose-fail-head-{tag}-cut"));
    let opts = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        seal_rotates_wal: false,
        seal_bytes: 64 << 10,
        seal_max_pct: 0,
        ..base
    };
    let mut db = Db::create(made(&d), opts.clone()).unwrap();
    db.trace_wal_syncs(true);
    // The header's length, plain or sealed: a fresh log holds it alone.
    let head = db.wal_durable().2;
    let val = "x".repeat(100);
    let mut i = 0u32;
    while db.seal_waits().wal_rotations == 0 {
        put_commit(&mut db, &format!("r{i:07}"), &val).unwrap();
        i += 1;
        assert!(i < 10_000, "{tag}: the log never rotated");
    }
    put_commit(&mut db, "s0000000", &val).unwrap();
    db.fail_next_loose_wal_sync();
    assert!(db.sync().is_err(), "{tag}: the injected failure answers");
    assert_eq!(db.levels(), (0, 0), "{tag}: nothing sealed");
    let traced = db.wal_syncs_traced();
    killed(db, &d);
    let names = wal_names(&d);
    assert_eq!(names.len(), 2, "{tag}: the closed file and the live one");
    copy_closed(&d, &crash);
    // The live file's header as the page cache holds it, written back whole
    // with the file; the loose file's frames, which no sync covered, lost.
    let header: Vec<u8> = std::fs::read(crash.join(&names[1])).unwrap()[..head as usize].to_vec();
    power_cut_logs(&crash, &[&traced], head, &[names[1].as_str()]);
    {
        use std::os::unix::fs::FileExt;
        std::fs::OpenOptions::new()
            .write(true)
            .open(crash.join(&names[1]))
            .unwrap()
            .write_at(&header, 0)
            .unwrap();
    }
    let db = Db::open(&crash, opts).unwrap_or_else(|e| {
        panic!("{tag}: a store whose loose file's sync failed is refused after a power cut: {e}")
    });
    assert!(
        read_vec(&db, b"r0000000").is_empty() && read_vec(&db, b"s0000000").is_empty(),
        "{tag}: the log ends at the lost tail"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_failed_sync_of_a_loose_log_file_leaves_the_live_header_loose() {
    a_failed_loose_sync_leaves_the_header("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_failed_sync_of_a_loose_log_file_leaves_the_live_header_loose_under_a_cipher() {
    a_failed_loose_sync_leaves_the_header("cipher", under_cipher());
}

/// Three log files, the two older left loose by their rotations, killed and
/// reopened: the open syncs every file replay read, oldest first, the
/// `sync` after it has nothing left to do, and a power cut that keeps what
/// the open's syncs covered reads every commit back. A file left off the
/// list is cut by the power cut, and the loose header after it ends the log
/// there. Two rotations' worth of frames is a table past the
/// seal size, so every seal is held before its landing in both lives: a
/// landing would retire the older files it covers, and the files asked
/// for here are the ones the sync has to make durable.
#[test]
fn an_open_syncs_every_file_it_replayed_oldest_first() {
    let d = scratch("dur-reopen-three");
    let crash = scratch("dur-reopen-three-cut");
    let opts = Options {
        seal_idle: false,
        ..rotating()
    };
    let m = made(&d);
    let mut db = Db::create(&m, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    db.trace_wal_syncs(true);
    let val = "x".repeat(100);
    let mut i = 0u32;
    while db.seal_waits().wal_rotations < 2 {
        put_commit(&mut db, &format!("r{i:07}"), &val).unwrap();
        i += 1;
        assert!(i < 20_000, "the log never rotated twice");
    }
    put_commit(&mut db, "s0000000", &val).unwrap();
    assert_eq!(db.levels(), (0, 0), "nothing landed");
    let one = db.wal_syncs_traced();
    assert!(one.is_empty(), "nothing synced in life 1: {one:?}");
    // The kill: the files as they stand, then the original let go.
    copy_live(&db, &m, &d);
    db.hold_seal_landing(false);
    drop(db);
    let _ = std::fs::remove_dir_all(&m);
    let names = wal_names(&d);
    assert_eq!(names.len(), 3, "three log files");
    for n in &names[1..] {
        assert_eq!(
            std::fs::read(d.join(n)).unwrap()[WAL_KIND_AT as usize],
            WAL_LOOSE_KIND,
            "{n}: both rotations left the file before loose"
        );
    }
    let mut db = Db::open(&d, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    db.trace_wal_syncs(true);
    assert!(!db.wal_unsynced(), "nothing left for the sync after it");
    db.sync().unwrap();
    assert_eq!(db.levels(), (0, 0), "nothing landed after the reopen");
    let two = db.wal_syncs_traced();
    let order: Vec<_> = two
        .iter()
        .map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        order, names,
        "each file once, oldest first, and by the open"
    );
    copy_live(&db, &d, &crash);
    db.hold_seal_landing(false);
    drop(db);
    power_cut_logs(&crash, &[&one, &two], WAL_HEAD, &[]);
    let db = Db::open(&crash, opts)
        .unwrap_or_else(|e| panic!("a store synced after its reopen is refused: {e}"));
    for i in 0..i {
        reads(&db, &format!("r{i:07}"), &val, "an older file's frames");
    }
    reads(&db, "s0000000", &val, "the live file's frame");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// The log-errors section's failed write, in a store that recycles its log
/// files (`Options::recycle_wal`): the live file was written through to
/// `seal_bytes` and synced at its creation, so the cut back of a failed
/// write shortens a pre-written file. Every commit reads back.
#[test]
fn a_failed_log_write_in_a_recycled_log_loses_no_commit_acknowledged_after_it() {
    let opts = Options {
        recycle_wal: true,
        ..base()
    };
    a_failed_write_drops_its_batch("recycled", opts.clone(), 5, false);
    a_failed_write_drops_its_batch("recycled-reopened", opts, 5, true);
}

/// The log-errors section's rotation after a failed write, with the power
/// cut applied: each log file cut to what its syncs covered. Under
/// `Always` every acknowledged commit was synced, the new file's name by
/// the rotation's directory fsync, and every one reads back.
#[test]
fn a_store_whose_log_rotated_after_a_failed_write_survives_a_power_cut() {
    for recycle_wal in [false, true] {
        let tag = if recycle_wal { "recycled" } else { "plain" };
        let d = scratch(&format!("dur-walwrite-rotcut-{tag}"));
        let crash = scratch(&format!("dur-walwrite-rotcut-{tag}-cut"));
        let opts = Options {
            seal_rotates_wal: false,
            seal_bytes: 64 << 10,
            seal_max_pct: 0,
            recycle_wal,
            ..base()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.trace_wal_syncs(true);
        put_commit(&mut db, "a0000000", "v").unwrap();
        db.fail_next_wal_write(5);
        assert!(put_commit(&mut db, "a0000001", "v").is_err());
        let val = "x".repeat(100);
        let mut acked: Vec<String> = Vec::new();
        let mut i = 0u32;
        while db.seal_waits().wal_rotations == 0 {
            let k = format!("b{i:07}");
            put_commit(&mut db, &k, &val).unwrap();
            acked.push(k);
            i += 1;
            assert!(i < 10_000, "{tag}: the log never rotated");
        }
        put_commit(&mut db, "c0000000", &val).unwrap();
        acked.push("c0000000".into());
        assert_eq!(db.levels(), (0, 0), "{tag}: nothing sealed");
        copy_live(&db, &d, &crash);
        let traced = db.wal_syncs_traced();
        drop(db);
        // A pre-written file's tail of zeroes is synced with it; the cut
        // keeps what the syncs covered and no more.
        power_cut_logs(&crash, &[&traced], WAL_HEAD, &[]);
        let db =
            Db::open(&crash, opts).unwrap_or_else(|e| panic!("{tag}: the power cut opens: {e}"));
        reads(&db, "a0000000", "v", tag);
        assert!(
            read_vec(&db, b"a0000001").is_empty(),
            "{tag}: the batch whose commit failed"
        );
        for k in &acked {
            reads(&db, k, &val, &format!("{tag}: acknowledged under Always"));
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&crash);
    }
}

// ---------------------------------------------------------------------
// sync-run: a `sync` makes an open run's commits durable whatever the
// policy left of them -- the tail its writer still held written, the
// run's file synced -- and syncs the log wherever it holds frames no
// sync covered, the live table ordered or not.
// ---------------------------------------------------------------------

/// A store whose writes above its greatest key go to one direct run for
/// as long as these tests write, sealed by nothing but a test's own call,
/// under `sync` and the run's arm `arm`.
fn sr_opts(sync: SyncPolicy, arm: Options) -> Options {
    Options {
        sync,
        seal_bytes: 64 << 20,
        seal_max_pct: 0,
        seal_idle: false,
        partition_bytes: Some(1 << 20),
        ..arm
    }
}

fn sr_key(k: u32) -> Vec<u8> {
    format!("key-{k:06}").into_bytes()
}

/// A hundred bytes naming its key, so a value read back is the key's own.
fn sr_val(k: u32) -> Vec<u8> {
    let mut v = format!("v{k:06}-").into_bytes();
    v.resize(100, b'b');
    v
}

/// Keys `from..to` appended above the store's greatest, in commits of
/// `per`: every one goes to the run. `append`, since a `put` is a replace,
/// which no run takes.
fn sr_commits(db: &mut Db, from: u32, to: u32, per: u32) {
    let mut k = from;
    while k < to {
        for k in k..(k + per).min(to) {
            db.append(&sr_key(k), &sr_val(k));
        }
        db.commit().unwrap();
        k += per;
    }
}

/// The keys of `0..n` that do not read back their one value in `db`, as
/// a failure's words, or `None`.
fn sr_missing(db: &Reader, n: u32, what: &str) -> Option<String> {
    let missing: Vec<u32> = (0..n)
        .filter(|&k| read_vec(db, &sr_key(k)) != vec![sr_val(k)])
        .collect();
    (!missing.is_empty()).then(|| {
        format!(
            "{what}: {} of {n} keys written before an Ok sync did not read back, the first {:?}",
            missing.len(),
            String::from_utf8_lossy(&sr_key(missing[0]))
        )
    })
}

/// What a run holds when `sync` is called: one commit of a hundred, the
/// one commit no sync has covered; three commits of a hundred, none of
/// them on the file at all; twelve of a thousand, whole write
/// pieces on the file and the tail held; three of a hundred and a hundred
/// more staged, which the sync itself commits; three of a hundred
/// synced, then three more, then synced again; and three of a hundred
/// synced, then a hundred staged, which the second sync commits as the
/// one commit no sync has covered; and six of a hundred, under `EveryN(5)`
/// one commit past the policy's due sync.
#[derive(Clone, Copy, Debug)]
enum RunHeld {
    One,
    Small,
    Large,
    Staged,
    Twice,
    SyncedThenStaged,
    AfterDue,
}

const RUN_HELD: [RunHeld; 7] = [
    RunHeld::One,
    RunHeld::Small,
    RunHeld::Large,
    RunHeld::Staged,
    RunHeld::Twice,
    RunHeld::SyncedThenStaged,
    RunHeld::AfterDue,
];

/// The run `held` names written and synced: the keys committed before the
/// last `sync`, which answered `Ok`.
fn sr_written_and_synced(db: &mut Db, held: RunHeld) -> u32 {
    match held {
        RunHeld::One => sr_commits(db, 0, 100, 100),
        RunHeld::Small => sr_commits(db, 0, 300, 100),
        RunHeld::Large => sr_commits(db, 0, 12_000, 1000),
        RunHeld::AfterDue => sr_commits(db, 0, 600, 100),
        RunHeld::Staged => {
            sr_commits(db, 0, 300, 100);
            for k in 300..400 {
                db.append(&sr_key(k), &sr_val(k));
            }
        }
        RunHeld::Twice => {
            sr_commits(db, 0, 300, 100);
            db.sync().unwrap();
            sr_commits(db, 300, 600, 100);
        }
        RunHeld::SyncedThenStaged => {
            sr_commits(db, 0, 300, 100);
            db.sync().unwrap();
            for k in 300..400 {
                db.append(&sr_key(k), &sr_val(k));
            }
        }
    }
    db.sync().unwrap();
    match held {
        RunHeld::One => 100,
        RunHeld::Small => 300,
        RunHeld::Large => 12_000,
        RunHeld::Staged => 400,
        RunHeld::Twice => 600,
        RunHeld::SyncedThenStaged => 400,
        RunHeld::AfterDue => 600,
    }
}

const SR_POLICIES: [(&str, SyncPolicy); 2] = [
    ("every5", SyncPolicy::EveryN(5)),
    ("buffered", SyncPolicy::EveryN(u32::MAX)),
];

/// A process killed after `sync` answered `Ok`, with a run open under a
/// policy that does not sync every commit: the page cache is kept, and
/// every commit before the sync reads back, the batch's tail the writer
/// held among them. Under `EveryN(5)` the large run's commits end two past
/// a due sync; under `EveryN(u32::MAX)` none is ever due. Every arm of the
/// run, since each keeps the records on their way to the file in its own
/// shape.
#[test]
fn a_sync_puts_an_open_runs_commits_where_a_process_kill_keeps_them() {
    let mut failures = Vec::new();
    for (arm, base) in run_arms() {
        for (pol, sync) in SR_POLICIES {
            for held in RUN_HELD {
                let tag = format!("{arm}-{pol}-{held:?}");
                let d = scratch(&format!("dur-srkill-{tag}"));
                let crash = scratch(&format!("dur-srkill-{tag}-crash"));
                let opts = sr_opts(sync, base.clone());
                let mut db = Db::create(&d, opts.clone()).unwrap();
                let n = sr_written_and_synced(&mut db, held);
                assert!(open_run(&d), "{tag}: the run is open");
                assert!(!db.in_flight().0, "{tag}: no seal in flight to write it");
                copy_live(&db, &d, &crash);
                drop(db);
                let opened = Db::open(&crash, opts).unwrap();
                failures.extend(sr_missing(
                    &opened,
                    n,
                    &format!("{tag}: killed after the sync"),
                ));
                drop(opened);
                let _ = std::fs::remove_dir_all(&d);
                let _ = std::fs::remove_dir_all(&crash);
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The same runs, and a power cut after `sync` answered `Ok`: the run's
/// file keeps only what its writer's fdatasyncs covered, and the log what
/// its syncs did, and that is every commit before the sync.
#[test]
fn a_sync_makes_an_open_runs_commits_survive_a_power_cut() {
    let mut failures = Vec::new();
    for (arm, base) in run_arms() {
        for (pol, sync) in SR_POLICIES {
            for held in RUN_HELD {
                let tag = format!("{arm}-{pol}-{held:?}");
                let d = scratch(&format!("dur-srcut-{tag}"));
                let crash = scratch(&format!("dur-srcut-{tag}-crash"));
                let opts = sr_opts(sync, base.clone());
                let mut db = Db::create(&d, opts.clone()).unwrap();
                let n = sr_written_and_synced(&mut db, held);
                let synced = db
                    .run_synced_bytes()
                    .expect("the run is open after a sync that seals nothing");
                power_cut(&db, &d, &crash, run_ino(&db, &d), synced);
                drop(db);
                let opened = Db::open(&crash, opts).unwrap();
                failures.extend(sr_missing(
                    &opened,
                    n,
                    &format!("{tag}: a power cut after the sync"),
                ));
                drop(opened);
                let _ = std::fs::remove_dir_all(&d);
                let _ = std::fs::remove_dir_all(&crash);
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Commits into a hashed table, in the log and unsynced under the policy;
/// the table frozen and handed to a seal held between its phases, so no
/// manifest names its segment; then a run opened beside it, and `sync`.
/// The live table being ordered is no reason to leave the log unsynced:
/// after a power cut the log's frames are the only copy of the first
/// commits, and the run's file of the second, and both read back.
#[test]
fn a_sync_with_a_run_open_makes_the_logs_unsynced_frames_survive_a_power_cut() {
    let opts = sr_opts(SyncPolicy::EveryN(u32::MAX), base());
    let d = scratch("dur-srlog");
    let crash = scratch("dur-srlog-crash");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Values the record cannot hold inline: the batch goes to the log and
    // a hashed table, and no run opens.
    let big = "x".repeat(opts.inline_bytes + 1);
    for k in 0..200u32 {
        db.append(format!("a-{k:06}").as_bytes(), big.as_bytes());
    }
    db.commit().unwrap();
    db.hold_seal_durable(true);
    // Everything between the hold and its release under `catch_unwind`, so
    // a failure lets the seal thread go before the store is dropped.
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.seal().unwrap();
        sr_commits(&mut db, 0, 300, 100);
        assert!(
            db.run_synced_bytes().is_some(),
            "the keys above the greatest opened a run beside the seal in flight"
        );
        assert!(
            db.in_flight().0,
            "the hashed table's seal is held in flight"
        );
        db.sync().unwrap();
        let synced = db.run_synced_bytes().expect("the run is open");
        power_cut(&db, &d, &crash, run_ino(&db, &d), synced);
    }));
    db.hold_seal_durable(false);
    if let Err(p) = caught {
        std::panic::resume_unwind(p);
    }
    drop(db);
    let opened = Db::open(&crash, opts).unwrap();
    let a_missing = (0..200u32)
        .filter(|k| {
            read_vec(&opened, format!("a-{k:06}").as_bytes()) != vec![big.as_bytes().to_vec()]
        })
        .count();
    let run = sr_missing(&opened, 300, "the run's keys");
    assert!(
        a_missing == 0 && run.is_none(),
        "a power cut after an Ok sync: {a_missing} of 200 keys committed to the log \
         did not read back; {run:?}"
    );
    drop(opened);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// Under `adaptive_shape` a `sync` hands the open run to a seal without
/// waiting for it. The commits it answered for are on the run's file
/// before the hand-off, not left to the seal thread: with the seal held
/// before it writes anything, a process killed after the answer keeps
/// every one. A second `sync` in a row, the run handed and nothing
/// committed since, answers `Ok` and leaves the handed run as it was.
#[test]
fn a_sync_that_hands_an_open_run_to_a_seal_has_put_its_commits_on_the_file() {
    let mut failures = Vec::new();
    {
        let (arm, base) = ("default", base());
        for held in [RunHeld::Small, RunHeld::Large] {
            let tag = format!("{arm}-{held:?}");
            let opts = Options {
                adaptive_shape: true,
                ..sr_opts(SyncPolicy::EveryN(u32::MAX), base.clone())
            };
            let d = scratch(&format!("dur-srhand-{tag}"));
            let crash = scratch(&format!("dur-srhand-{tag}-crash"));
            let mut db = Db::create(&d, opts.clone()).unwrap();
            db.hold_seal_landing(true);
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let n = sr_written_and_synced(&mut db, held);
                db.sync()
                    .unwrap_or_else(|e| panic!("{tag}: a second sync after the hand-off: {e}"));
                assert!(
                    db.run_synced_bytes().is_none(),
                    "{tag}: the sync handed the run to a seal"
                );
                assert!(db.in_flight().0, "{tag}: its seal is held in flight");
                assert!(
                    open_run(&d),
                    "{tag}: the run's temp name stays until a manifest names it"
                );
                copy_live(&db, &d, &crash);
                n
            }));
            db.hold_seal_landing(false);
            let n = match caught {
                Ok(n) => n,
                Err(p) => std::panic::resume_unwind(p),
            };
            drop(db);
            let opened = Db::open(&crash, opts).unwrap();
            failures.extend(sr_missing(
                &opened,
                n,
                &format!("{tag}: killed after a sync that handed the run"),
            ));
            drop(opened);
            let _ = std::fs::remove_dir_all(&d);
            let _ = std::fs::remove_dir_all(&crash);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Under a cipher a run's commits go to the log as well (`Db::log_run`),
/// and the log is their durable form, since the run's file is a memory
/// file until the run closes. Under a policy that does not sync every
/// commit, a `sync` with the run open syncs the frames the run left in
/// the log: after a power cut -- the memory files gone, the log cut to
/// what its syncs covered -- every commit before the sync reads back.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_sync_makes_an_open_runs_logged_commits_survive_a_power_cut_under_a_cipher() {
    let mut failures = Vec::new();
    for (pol, sync) in SR_POLICIES {
        for held in RUN_HELD {
            let tag = format!("{pol}-{held:?}");
            let d = scratch(&format!("dur-srcipher-{tag}"));
            let crash = scratch(&format!("dur-srcipher-{tag}-crash"));
            let opts = sr_opts(sync, under_cipher());
            let mut db = Db::create(&d, opts.clone()).unwrap();
            let n = sr_written_and_synced(&mut db, held);
            assert!(db.run_synced_bytes().is_some(), "{tag}: the run is open");
            let (log, log_synced, _) = db.wal_durable();
            copy_live(&db, &d, &crash);
            let name = log.file_name().expect("the log's file name");
            std::fs::OpenOptions::new()
                .write(true)
                .open(crash.join(name))
                .unwrap()
                .set_len(log_synced)
                .unwrap();
            drop(db);
            let opened = Db::open(&crash, opts).unwrap();
            failures.extend(sr_missing(
                &opened,
                n,
                &format!("{tag}: a power cut after the sync"),
            ));
            drop(opened);
            let _ = std::fs::remove_dir_all(&d);
            let _ = std::fs::remove_dir_all(&crash);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A `sync` whose fdatasync of the open run's file fails answers the
/// failure, and the store keeps it: every commit, `sync` and `flush` after
/// it answers the kept error until the store is reopened, as after the
/// run's own commit's failed fdatasync (`SyncPolicy`), since a sync
/// retried would answer `Ok` over pages the device never took.
#[test]
fn a_sync_whose_run_fdatasync_fails_answers_it_and_keeps_it() {
    for (arm, base) in run_arms() {
        let tag = format!("{arm}-buffered");
        let d = scratch(&format!("dur-srsyncfail-{tag}"));
        let opts = sr_opts(SyncPolicy::EveryN(u32::MAX), base);
        let mut db = Db::create(&d, opts).unwrap();
        sr_commits(&mut db, 0, 300, 100);
        db.fail_next_run_sync();
        injected(
            db.sync(),
            &format!("{tag}: the sync over the failed fdatasync"),
        );
        kept(db.commit(), &format!("{tag}: a commit of nothing after"));
        kept(db.sync(), &format!("{tag}: a sync after"));
        db.append(&sr_key(300), &sr_val(300));
        kept(db.commit(), &format!("{tag}: a commit after"));
        kept(db.flush(), &format!("{tag}: a flush after"));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The order inside a `sync`: the log's frames are older than every
/// commit of the open run, so the log is synced first, and a sync of the
/// log that fails leaves the run's file as the policy left it. A power cut
/// after that failure keeps a prefix of the commit order -- the run's
/// commits only with the log's before them.
#[test]
fn a_sync_with_a_run_open_syncs_the_log_before_the_run() {
    let opts = sr_opts(SyncPolicy::EveryN(u32::MAX), base());
    let d = scratch("dur-srorder");
    let crash = scratch("dur-srorder-crash");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let big = "x".repeat(opts.inline_bytes + 1);
    for k in 0..200u32 {
        db.append(format!("a-{k:06}").as_bytes(), big.as_bytes());
    }
    db.commit().unwrap();
    db.hold_seal_durable(true);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.seal().unwrap();
        sr_commits(&mut db, 0, 300, 100);
        assert!(
            db.run_synced_bytes().is_some(),
            "a run opened beside the seal"
        );
        db.fail_next_wal_sync();
        kept(db.sync(), "the sync whose log sync failed");
        let synced = db.run_synced_bytes().expect("the run is open");
        power_cut(&db, &d, &crash, run_ino(&db, &d), synced);
    }));
    db.hold_seal_durable(false);
    if let Err(p) = caught {
        std::panic::resume_unwind(p);
    }
    drop(db);
    let opened = Db::open(&crash, opts).unwrap();
    let a_missing = (0..200u32)
        .filter(|k| read_vec(&opened, format!("a-{k:06}").as_bytes()).is_empty())
        .count();
    let run_kept = (0..300u32)
        .filter(|&k| !read_vec(&opened, &sr_key(k)).is_empty())
        .count();
    assert!(
        a_missing == 0 || run_kept == 0,
        "a power cut after a sync whose log sync failed kept {run_kept} of the run's 300 \
         keys and lost {a_missing} of the 200 committed to the log before them"
    );
    drop(opened);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A `sync` with nothing of the open run unsynced syncs nothing of it:
/// under `Always` every commit synced the run, and under `EveryN` a due
/// commit did. The run's fdatasync is armed to fail, and the `sync` that
/// owes nothing answers `Ok` with the failure still armed, which the
/// run's next commit then meets.
#[test]
fn a_sync_with_nothing_of_the_run_unsynced_syncs_nothing_of_it() {
    for (pol, sync, commits) in [
        ("always", SyncPolicy::Always, 1u32),
        ("every5-due", SyncPolicy::EveryN(5), 5),
    ] {
        let d = scratch(&format!("dur-srnothing-{pol}"));
        let mut db = Db::create(&d, sr_opts(sync, base())).unwrap();
        sr_commits(&mut db, 0, commits * 100, 100);
        let synced = db.run_synced_bytes().expect("the run is open");
        db.fail_next_run_sync();
        db.sync()
            .unwrap_or_else(|e| panic!("{pol}: a sync that owes the run nothing: {e}"));
        assert_eq!(db.run_synced_bytes(), Some(synced), "{pol}: nothing synced");
        let mut r = Ok(());
        for c in commits..commits + 5 {
            for k in c * 100..(c + 1) * 100 {
                db.append(&sr_key(k), &sr_val(k));
            }
            r = db.commit();
            if r.is_err() {
                break;
            }
        }
        injected(
            r,
            &format!("{pol}: the policy's next sync meets the armed failure"),
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A `sync` starts the policy's count over for the open run as it does
/// for the log: under `EveryN(5)`, three commits, a `sync`, and four
/// commits after it leave the run as the `sync` left it; the fifth after
/// it is due.
#[test]
fn a_sync_starts_the_policys_count_over_for_an_open_run() {
    let d = scratch("dur-srcount");
    let mut db = Db::create(&d, sr_opts(SyncPolicy::EveryN(5), base())).unwrap();
    sr_commits(&mut db, 0, 300, 100);
    db.sync().unwrap();
    let synced = db.run_synced_bytes().expect("the run is open");
    sr_commits(&mut db, 300, 700, 100);
    assert_eq!(
        db.run_synced_bytes(),
        Some(synced),
        "four commits after a sync are not due under EveryN(5)"
    );
    sr_commits(&mut db, 700, 800, 100);
    assert!(
        db.run_synced_bytes() > Some(synced),
        "the fifth commit after the sync is due"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A `sync` that finds only the open run owing syncs the run and nothing
/// of the log: under `EveryN(u32::MAX)` a `sync` leaves the log owing
/// nothing, the run's commits after it write nothing to the log, and the next
/// `sync` writes and syncs the run with no fdatasync of a log file
/// (`Db::trace_wal_syncs`).
#[test]
fn a_sync_with_only_the_run_owing_syncs_nothing_of_the_log() {
    let d = scratch("dur-srlogclean");
    let mut db = Db::create(&d, sr_opts(SyncPolicy::EveryN(u32::MAX), base())).unwrap();
    sr_commits(&mut db, 0, 300, 100);
    db.sync().unwrap();
    db.trace_wal_syncs(true);
    let traced = db.wal_syncs_traced().len();
    sr_commits(&mut db, 300, 600, 100);
    let synced = db.run_synced_bytes().expect("the run is open");
    db.sync().unwrap();
    assert!(
        db.run_synced_bytes() > Some(synced),
        "the sync synced the run's commits"
    );
    assert_eq!(
        db.wal_syncs_traced().len(),
        traced,
        "a sync that owed the log nothing synced a log file: {:?}",
        db.wal_syncs_traced()
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A run closed under `EveryN(u32::MAX)` -- by a key below its greatest,
/// or by `Db::seal` -- goes to a seal with its commits unsynced; what
/// makes them durable is that seal's landing, which a `flush` waits for.
/// Cut to what the device was told to keep after the flush's `Ok`, every
/// commit before it reads back. (A `sync` in that window does not cover
/// the closed run: `SyncPolicy`, and `ROADMAP.md`.)
#[test]
fn a_flush_after_a_run_closed_into_a_seal_makes_the_runs_commits_durable() {
    for (closed, how) in [(false, "lower-key"), (true, "seal")] {
        let d = scratch(&format!("dur-srclosedflush-{how}"));
        let crash = scratch(&format!("dur-srclosedflush-{how}-crash"));
        let opts = sr_opts(SyncPolicy::EveryN(u32::MAX), base());
        let mut db = Db::create(&d, opts.clone()).unwrap();
        sr_commits(&mut db, 0, 300, 100);
        if closed {
            db.seal().unwrap();
        } else {
            db.append(b"a-lower", b"below the run");
            db.commit().unwrap();
        }
        assert!(db.run_synced_bytes().is_none(), "{how}: the run closed");
        db.flush().unwrap();
        let (log, log_synced, _) = db.wal_durable();
        copy_live(&db, &d, &crash);
        if let Some(name) = log.file_name() {
            if let Ok(f) = std::fs::OpenOptions::new()
                .write(true)
                .open(crash.join(name))
            {
                f.set_len(log_synced).unwrap();
            }
        }
        drop(db);
        let opened = Db::open(&crash, opts).unwrap();
        if let Some(m) = sr_missing(&opened, 300, &format!("{how}: a power cut after the flush")) {
            panic!("{m}");
        }
        if !closed {
            assert_eq!(
                read_vec(&opened, b"a-lower"),
                vec![b"below the run".to_vec()],
                "{how}: the lower key's commit"
            );
        }
        drop(opened);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&crash);
    }
}

/// Under a cipher a run's commits are frames of the log (`Db::log_run`),
/// so a run closed into a seal in flight leaves them where a `sync`
/// covers them: with the seal held, a `sync` answered `Ok`, and a power
/// cut -- the memory files gone, the log cut to what its syncs covered --
/// every commit before the sync reads back, under both policies.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_sync_after_a_run_closed_into_a_seal_covers_its_logged_commits_under_a_cipher() {
    let mut failures = Vec::new();
    for (pol, sync) in SR_POLICIES {
        for (closed, how) in [(false, "lower-key"), (true, "seal")] {
            let tag = format!("{pol}-{how}");
            let d = scratch(&format!("dur-srclosedcipher-{tag}"));
            let crash = scratch(&format!("dur-srclosedcipher-{tag}-crash"));
            let opts = sr_opts(sync, under_cipher());
            let mut db = Db::create(&d, opts.clone()).unwrap();
            sr_commits(&mut db, 0, 300, 100);
            db.hold_seal_landing(true);
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if closed {
                    db.seal().unwrap();
                } else {
                    db.append(b"a-lower", b"below the run");
                    db.commit().unwrap();
                }
                assert!(db.run_synced_bytes().is_none(), "{tag}: the run closed");
                assert!(db.in_flight().0, "{tag}: its seal is held in flight");
                db.sync().unwrap();
                let (log, log_synced, _) = db.wal_durable();
                copy_live(&db, &d, &crash);
                let name = log.file_name().expect("the log's file name");
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(crash.join(name))
                    .unwrap()
                    .set_len(log_synced)
                    .unwrap();
            }));
            db.hold_seal_landing(false);
            if let Err(p) = caught {
                std::panic::resume_unwind(p);
            }
            drop(db);
            let opened = Db::open(&crash, opts).unwrap();
            failures.extend(sr_missing(
                &opened,
                300,
                &format!("{tag}: a power cut after the sync"),
            ));
            if !closed && read_vec(&opened, b"a-lower").is_empty() {
                failures.push(format!("{tag}: the lower key's commit lost"));
            }
            drop(opened);
            let _ = std::fs::remove_dir_all(&d);
            let _ = std::fs::remove_dir_all(&crash);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The helper thread behind the run's writer syncs the run's pieces as
/// they reach the file, and its fdatasync fails before the `sync`: a
/// `sync` over the run answers the helper's failure, since the writer's
/// own fdatasync on the same open file description reports nothing, and
/// the store keeps it.
#[test]
fn a_sync_over_a_run_whose_helper_sync_failed_answers_it_and_keeps_it() {
    let d = scratch("dur-srhelper");
    let failed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let opts = Options {
        segment: SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            fail_helper_syncs: Some(failed.clone()),
            ..Default::default()
        },
        ..sr_opts(SyncPolicy::EveryN(u32::MAX), base())
    };
    let mut db = Db::create(&d, opts).unwrap();
    // One commit, since one after the failure would answer it.
    sr_commits(&mut db, 0, 3000, 3000);
    wait_count(&failed, 1, "the run's helper never took its turn at a sync");
    assert!(db.run_synced_bytes().is_some(), "the run is open");
    assert!(
        db.sync().is_err(),
        "a sync over the run, after its records failed their helper's sync, is not answered Ok"
    );
    kept(db.commit(), "a commit of nothing after");
    kept(db.sync(), "a sync after");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A settle after the run's helper stored a failed fdatasync of the run's
/// records, with no commit or sync between: the settle syncs nothing of
/// the run, and it answers the failure all the same and keeps it, as
/// every call after a failed sync of the store's files does. It answered
/// `Ok` where the writer heard the helper only at its next sync of the
/// run, and the commit after it was the first to refuse.
#[test]
fn a_settle_after_a_run_helpers_failed_sync_answers_it_and_keeps_it() {
    let d = scratch("dur-srhelper-settle");
    let failed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let opts = Options {
        segment: SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            fail_helper_syncs: Some(failed.clone()),
            ..Default::default()
        },
        ..sr_opts(SyncPolicy::EveryN(u32::MAX), base())
    };
    let mut db = Db::create(&d, opts).unwrap();
    // One commit, since one after the failure would answer it.
    sr_commits(&mut db, 0, 3000, 3000);
    // The count follows the helper's store of the error.
    wait_count(&failed, 1, "the run's helper never took its turn at a sync");
    assert!(db.run_synced_bytes().is_some(), "premise: the run is open");
    kept(db.settle(), "the settle after the helper's failed sync");
    kept(db.commit(), "a commit of nothing after");
    kept(db.sync(), "a sync after");
    kept(db.settle(), "a settle after");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A flush after the same failure, which the writer's own sync of the run's
/// file is told nothing of: the flush is not answered on that sync
/// (`Options::drain_syncs_beside`), and the failure is its answer, kept.
#[test]
fn a_flush_after_a_run_helpers_failed_sync_answers_it_and_keeps_it() {
    let d = scratch("dur-srhelper-flush");
    let failed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let opts = Options {
        segment: SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            fail_helper_syncs: Some(failed.clone()),
            ..Default::default()
        },
        ..sr_opts(SyncPolicy::EveryN(u32::MAX), base())
    };
    let mut db = Db::create(&d, opts).unwrap();
    // One commit, since one after the failure would answer it.
    sr_commits(&mut db, 0, 3000, 3000);
    wait_count(&failed, 1, "the run's helper never took its turn at a sync");
    kept(db.flush(), "the flush after the helper's failed sync");
    assert_eq!(db.seal_waits().drains_early, 0, "answered early");
    kept(db.commit(), "a commit of nothing after");
    kept(db.flush(), "a flush after");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// One 4 KiB page of the file at `path` zeroed in place from `at`, through
/// a descriptor of the test's own: what the run's mapping reads of a page
/// whose writeback the device refused, once the cache has dropped it.
/// Returns what stood there.
fn lose_page(path: &std::path::Path, at: u64) -> Vec<u8> {
    use std::os::unix::fs::FileExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    let mut was = vec![0; 4096];
    f.read_exact_at(&mut was, at).unwrap();
    assert!(was.iter().any(|&b| b != 0), "premise: a page of records");
    f.write_all_at(&[0; 4096], at).unwrap();
    was
}

/// Under a policy that leaves an open run's commits unsynced, the table
/// keeps their blocks: a page of the run's file the device refused, gone
/// from the cache, changes no read of a committed key. Once a sync of the
/// file has covered them the next commit gives them up.
#[test]
fn a_run_gives_up_no_block_a_sync_has_not_covered() {
    const N: u32 = 10_000;
    let key = |i: u32| format!("key-{i:06}").into_bytes();
    let val = |i: u32| vec![b'a' + (i % 26) as u8; 200];
    for (tag, policy) in [
        ("every", SyncPolicy::EveryN(1000)),
        ("explicit", SyncPolicy::Explicit),
    ] {
        let d = scratch(&format!("dur-run-page-{tag}"));
        // No helper, so that no writeback is waited for and only the
        // `sync` below covers the run.
        let opts = Options {
            segment: SegmentOptions {
                sync_ahead: 0,
                ..Default::default()
            },
            ..sr_opts(policy, base())
        };
        let mut db = Db::create(&d, opts).unwrap();
        let commit = |db: &mut Db, b: u32| {
            for i in b * N..(b + 1) * N {
                db.append(&key(i), &val(i));
            }
            db.commit().unwrap();
        };
        (0..3).for_each(|b| commit(&mut db, b));
        assert_eq!(db.run_synced_bytes(), Some(0), "{tag}: premise: a run");
        let tmp = d.join("direct-00000000.tmp");
        let was = lose_page(&tmp, 512 << 10);
        let r = db.reader().unwrap();
        for i in 0..3 * N {
            assert_eq!(read_vec(&db, &key(i)), [val(i)], "{tag}: the writer, {i}");
            assert_eq!(read_vec(&r, &key(i)), [val(i)], "{tag}: a handle, {i}");
        }
        assert_eq!(db.stream_recycled(), 0, "{tag}: a block given up");
        std::os::unix::fs::FileExt::write_all_at(
            &std::fs::OpenOptions::new().write(true).open(&tmp).unwrap(),
            &was,
            512 << 10,
        )
        .unwrap();
        db.sync().unwrap();
        commit(&mut db, 3);
        assert!(db.stream_recycled() >= 2, "{tag}: a synced block kept");
        for i in 0..4 * N {
            assert_eq!(read_vec(&r, &key(i)), [val(i)], "{tag}: from the file, {i}");
        }
        drop((r, db));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A block comes back once the device has taken its bytes, which the run's
/// helper waits for a block at a time under a policy that leaves commits
/// unsynced, and long before it syncs: with no sync of the run made, all
/// but its last blocks are given up and read from the file.
#[test]
#[cfg(target_os = "linux")]
fn a_run_gives_its_blocks_up_behind_their_writeback() {
    let key = |i: u32| format!("key-{i:06}").into_bytes();
    let val = |i: u32| vec![b'a' + (i % 26) as u8; 200];
    for (tag, policy) in [
        ("every", SyncPolicy::EveryN(u32::MAX)),
        ("explicit", SyncPolicy::Explicit),
    ] {
        let d = scratch(&format!("dur-run-back-{tag}"));
        // On a filesystem that waits for no range the helper syncs the file,
        // and says a range was waited for.
        let fault = std::sync::Arc::new(HelperFault::default());
        fault.answer_ranges(true);
        let mut opts = sr_opts(policy, base());
        opts.segment.helper_fault = Some(fault);
        let mut db = Db::create(&d, opts).unwrap();
        let mut n = 0;
        let mut commit = |db: &mut Db, keys: u32| {
            for i in n..n + keys {
                db.append(&key(i), &val(i));
            }
            n += keys;
            db.commit().unwrap();
            n
        };
        (0..30).for_each(|_| _ = commit(&mut db, 1000));
        let (written, _) = db.run_pieces_written().unwrap();
        assert!(written >= 6 << 20, "{tag}: premise: {written} bytes");
        // Each commit gives up what the helper has waited for so far.
        let mut last = 0;
        wait_for("the blocks given up", || {
            last = commit(&mut db, 1);
            db.stream_recycled() >= 2
        });
        assert_eq!(
            db.run_device_synced(),
            Some((0, 0)),
            "{tag}: the run was synced"
        );
        for i in 0..last {
            assert_eq!(read_vec(&db, &key(i)), [val(i)], "{tag}: key {i}");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The same of the syncs the run's helper makes behind its writer: the
/// blocks they covered are given up, and none past one that failed, whose
/// extent covers nothing; those given up before it still read.
#[test]
fn a_run_gives_up_no_block_behind_its_helpers_failed_sync() {
    let d = scratch("dur-run-page-helper");
    let key = |i: u32| format!("key-{i:06}").into_bytes();
    let val = |i: u32| vec![b'a' + (i % 26) as u8; 200];
    let fault = std::sync::Arc::new(HelperFault::default());
    let opts = Options {
        segment: SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            helper_fault: Some(fault.clone()),
            ..Default::default()
        },
        ..sr_opts(SyncPolicy::Explicit, base())
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut n = 0;
    let mut commit = |db: &mut Db, keys: u32| {
        for i in n..n + keys {
            db.append(&key(i), &val(i));
        }
        n += keys;
        db.commit().unwrap();
        n
    };
    commit(&mut db, 15_000);
    wait_for("the helper's sync of the run", || {
        db.run_device_synced().unwrap().0 > 2 << 20
    });
    // Held before its failure is stored, so that this commit is answered
    // `Ok` and gives up the last of what was taken before.
    fault.hold_store(true);
    fault.arm(true);
    let last = commit(&mut db, 15_000);
    let gone = db.stream_recycled();
    assert!(gone >= 1, "a block the helper synced kept");
    fault.hold_store(false);
    wait_count_fault(&fault, "the helper's failed sync");
    // The next commit answers the failure, and gives up nothing.
    db.append(&key(last), &val(last));
    kept(db.commit(), "the commit after the helper's failed sync");
    assert_eq!(db.stream_recycled(), gone, "a block behind a failed sync");
    lose_page(&d.join("direct-00000000.tmp"), 5 << 20);
    for i in 0..last {
        assert_eq!(read_vec(&db, &key(i)), [val(i)], "key {i}");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A run's commits count toward the policy's `n` across the run's close:
/// under `EveryN(5)`, three commits of a run, the run closed -- by a key
/// below its greatest, committed to the log, or by `Db::seal` and a
/// commit below it -- and the fifth commit is the policy's sync of the
/// log.
#[test]
fn a_runs_commits_count_toward_the_policys_sync_after_it_closes() {
    for (seal, how) in [(false, "lower-key"), (true, "seal")] {
        let d = scratch(&format!("dur-srclosedcount-{how}"));
        let mut db = Db::create(&d, sr_opts(SyncPolicy::EveryN(5), base())).unwrap();
        sr_commits(&mut db, 0, 300, 100);
        if seal {
            db.seal().unwrap();
        }
        db.append(b"a-lower-1", b"below the run");
        db.commit().unwrap();
        assert!(db.run_synced_bytes().is_none(), "{how}: the run closed");
        let (_, synced, written) = db.wal_durable();
        assert!(synced < written, "{how}: the fourth commit is not due");
        db.append(b"a-lower-2", b"below the run");
        db.commit().unwrap();
        let (_, synced, written) = db.wal_durable();
        assert_eq!(
            synced, written,
            "{how}: the fifth commit is the policy's sync"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A run whose commits end on a write piece's boundary: every byte of
/// them on the file and nothing held by the writer, and none of it synced
/// under `EveryN(u32::MAX)`. A `sync` syncs the file all the same, so a
/// power cut after its `Ok` keeps every commit. Each commit is one record,
/// and the last one's value is sized to end the stream on the boundary.
#[test]
fn a_sync_syncs_a_run_whose_commits_end_on_a_piece_boundary() {
    const PIECE: u64 = 1 << 20;
    let mut failures = Vec::new();
    for (arm, base) in run_arms() {
        let d = scratch(&format!("dur-srpiece-{arm}"));
        let crash = scratch(&format!("dur-srpiece-{arm}-crash"));
        let opts = sr_opts(SyncPolicy::EveryN(u32::MAX), base);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let end = |db: &Db| {
            let (w, h) = db.run_written_and_held().expect("the run is open");
            w + h
        };
        let mut k = 0u32;
        let mut prev = 0u64;
        let last = loop {
            assert!(k < 20_000, "{arm}: the stream never came near a boundary");
            let now = if k == 0 { 0 } else { end(&db) };
            // What one commit of one key and a value of a hundred bytes
            // adds to the stream, read off the last such commit.
            let step = now - prev;
            let left = (now / PIECE + 1) * PIECE - now;
            if k > 2 && left + 90 >= step && left <= step + 20 {
                let len = (100 + left - step) as usize;
                let mut last = format!("v{k:06}-").into_bytes();
                last.resize(len, b'b');
                db.append(&sr_key(k), &last);
                db.commit().unwrap();
                k += 1;
                break last;
            }
            prev = now;
            sr_commits(&mut db, k, k + 1, 1);
            k += 1;
        };
        let (written, held) = db.run_written_and_held().expect("the run is open");
        let synced = db.run_synced_bytes().expect("the run is open");
        assert!(
            held == 0 && written % PIECE == 0 && synced < written,
            "{arm}: the commits end on a piece boundary, all of it on the file and none of it \
             synced: written {written}, held {held}, synced {synced}"
        );
        db.sync().unwrap();
        let synced = db.run_synced_bytes().expect("the run is open");
        power_cut(&db, &d, &crash, run_ino(&db, &d), synced);
        drop(db);
        let opened = Db::open(&crash, opts).unwrap();
        failures.extend(sr_missing(
            &opened,
            k - 1,
            &format!("{arm}: a power cut after the sync"),
        ));
        if read_vec(&opened, &sr_key(k - 1)) != vec![last] {
            failures.push(format!("{arm}: the last commit's key did not read back"));
        }
        drop(opened);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&crash);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The directory barrier a loose rotation owes the new log file's name is
/// paid by a `sync` with a run open, as with a hashed table live: a log
/// rotated loose under `EveryN(u32::MAX)`, its table sealed, a run opened
/// above it, and the `sync` meets the directory's fsync, armed to fail:
/// the log file and the run's temp name are given guards, and the `sync`
/// answers `Ok`.
#[test]
fn a_sync_with_a_run_open_pays_the_log_directorys_barrier() {
    // Without a spare the run's temp name is new and owed the barrier as
    // the log file's is; with one (`Options::run_spare`), the seal's
    // landing fsynced the directory after the spare was made, so the
    // name is promised already and only the log file's is owed.
    for spare in [false, true] {
        let opts = Options {
            run_spare: spare,
            ..rotated_loose_opts()
        };
        let (d, mut db) = rotated_loose_with(&format!("srdir-{spare}"), opts);
        db.seal().unwrap();
        sr_commits(&mut db, 0, 300, 100);
        assert!(
            db.run_synced_bytes().is_some(),
            "a run opened above the sealed table"
        );
        assert_eq!(
            db.seal_waits().run_spares,
            u64::from(spare),
            "spare {spare}: the run took the spare"
        );
        let live = db.wal_durable().0;
        let tmp = d.join(run_tmp_name(&db, &d));
        db.fail_next_wal_dir_sync();
        db.sync()
            .unwrap_or_else(|e| panic!("spare {spare}: the barrier made by its guards: {e}"));
        assert!(
            Db::is_guarded(&live),
            "spare {spare}: the log file stands guarded"
        );
        assert_eq!(
            Db::is_guarded(&tmp),
            !spare,
            "spare {spare}: the run's temp name guarded where it was owed the barrier"
        );
        // The segment work's own handle on the directory hears the failed
        // fsync at its next one, a seal's landing say, and keeps it
        // (`Db::lost`): a sync after that answers it. Before it, `Ok`.
        let after = db.sync();
        if after.is_err() {
            kept_for(
                after,
                "through another description",
                &format!("spare {spare}: the sync after"),
            );
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

// ---------------------------------------------------------------------
// seal-sync: a segment whose sync failed -- its data's, its directory
// entry's at the readable landing, the presync of a closing run's records
// -- is named durable by no manifest, its sequence is covered by none,
// and the log that holds its writes is retired by nothing, whichever path
// would write the next manifest: a merge's landing, a later seal's, a
// drain's, the close. The seal queue stops (`Db::seals_wedged`), readers
// go on reading what was published, and the failure is kept (`Db::lost`):
// every commit, `sync`, `flush` and `settle` answers it until the store is
// reopened.
// ---------------------------------------------------------------------

/// The words every `flush` of a store whose seal failed to make its
/// segments durable answers with, after the call that met the failure,
/// before the failure's own.
/// A panic on the segment work's thread leaves nothing to land a seal or
/// write a manifest for the rest of the open, and the writer that waits
/// for room in the frozen list, or for a landing, answers the thread's
/// failure in its own words where it would wait for a landing nobody
/// makes; reads go on, and the store reopens with every commit it
/// acknowledged. The writer runs on a thread of its own with an end, so a
/// writer that waits for good fails the test where it would hang it.
#[test]
fn a_writer_beside_segment_work_that_panicked_answers_its_failure() {
    let d = scratch("maint-panic");
    let opts = Options {
        publish_in_background: true,
        seal_bytes: 64 << 10,
        seal_max_pct: 0,
        direct_ingest: false,
        ..base()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let val = "v".repeat(100);
    for i in 0..200u32 {
        db.put(format!("before-{i:06}").as_bytes(), val.as_bytes());
    }
    db.commit().unwrap();
    db.settle().unwrap();
    assert!(db.panic_segment_work(), "the segment work runs on a thread");
    let (tx, rx) = std::sync::mpsc::channel();
    let v = val.clone();
    let writer = std::thread::spawn(move || {
        let val = v;
        let mut acked = 0u32;
        let mut answer = None;
        // Enough for many seals: the frozen list fills behind the seals
        // nothing lands, and the commit that waits for room answers.
        for b in 0..2_000u32 {
            for j in 0..100u32 {
                let k = (b * 7919 + j * 104_729) % 1_000_003;
                db.put(format!("after-{k:08}").as_bytes(), val.as_bytes());
            }
            match db.commit() {
                Ok(()) => acked = b + 1,
                Err(e) => {
                    answer = Some(e.to_string());
                    break;
                }
            }
        }
        let flush = db.flush().err().map(|e| e.to_string());
        let read = read_vec(&db, b"before-000007");
        let _ = tx.send((acked, answer, flush, read));
        db
    });
    let (acked, answer, flush, read) = rx
        .recv_timeout(std::time::Duration::from_secs(120))
        .expect("the writer waited for a landing nobody makes");
    let answer = answer.expect("the commits went on past the frozen list's room");
    assert!(
        answer.contains("the store's segment work has stopped") && answer.contains("panicked"),
        "the thread's failure in its own words: {answer}"
    );
    let flush = flush.expect("a flush lands nothing");
    assert!(flush.contains("segment work"), "{flush}");
    assert_eq!(read, vec![val.as_bytes().to_vec()], "the reads go on");
    let db = writer.join().unwrap();
    db.crash();
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(
        read_vec(&db, b"before-000007"),
        vec![val.as_bytes().to_vec()]
    );
    let mut back = 0u32;
    for b in 0..acked {
        let k = (b * 7919 + 99 * 104_729) % 1_000_003;
        if read_vec(&db, format!("after-{k:08}").as_bytes()) == vec![val.as_bytes().to_vec()] {
            back += 1;
        }
    }
    assert_eq!(back, acked, "every acknowledged commit after the reopen");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

const SS_WEDGED: &str = "a seal failed to make its segments durable";

/// `r` the kept failure (`KEPT`), in the failure's own words (`cause`).
fn kept_for(r: supdb::Result<()>, cause: &str, what: &str) {
    match r {
        Ok(()) => panic!("{what}: answered Ok after the store kept a failure"),
        Err(e) => {
            let s = e.to_string();
            assert!(
                s.contains(KEPT) && s.contains(cause),
                "{what}: answered with an error that does not say the store keeps a failure \
                 ({KEPT:?}) and why ({cause:?}): {s}"
            );
        }
    }
}

type SsModel = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

/// A slot as `ss_newest` reads it: its publish sequence, the log sequence
/// it covers, and its names with their pending flags.
type SsSlot = (u64, u64, Vec<(String, bool)>);

/// What the newest valid slot says: its publish sequence, the log
/// sequence it covers, and the names it calls live with their pending
/// flags (`common::plain_slot`). A slot that does not parse is passed
/// over, so a slot read while the engine writes it is not mistaken for
/// one; `None` where no slot parses.
fn ss_newest(d: &Path) -> Option<SsSlot> {
    let mut best: Option<SsSlot> = None;
    for slot in ["manifest", "manifest.alt"] {
        let Ok(b) = std::fs::read(d.join(slot)) else {
            continue;
        };
        let Some(m) = common::plain_slot(&b).filter(|m| m.version >= 3) else {
            continue;
        };
        if best.as_ref().is_none_or(|x| m.seq > x.0) {
            best = Some((m.seq, m.covered, m.names));
        }
    }
    best
}

fn ss_names(d: &Path) -> Vec<String> {
    ss_newest(d)
        .expect("a manifest")
        .2
        .into_iter()
        .map(|(n, _)| n)
        .collect()
}

/// The log sequence a seal's segment ends at, from its name:
/// `seg-<id>-<end>.sup`, `par-<id>-<end>-...` or `pcs-<id>-<end>-...`.
fn ss_end_seq(name: &str) -> u64 {
    let field = name.split('-').nth(2).unwrap();
    field.trim_end_matches(".sup").parse().unwrap()
}

fn ss_logs(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("wal-"))
        .collect();
    v.sort();
    v
}

/// Every key of `model` read back through `r`, by point read and by one
/// scan of the whole store.
fn ss_check(r: &Reader, model: &SsModel, state: &str) {
    for (k, want) in model {
        assert_eq!(
            &read_vec(r, k),
            want,
            "{state}: an acknowledged write of {} reads back",
            String::from_utf8_lossy(k)
        );
    }
    let mut seen: SsModel = BTreeMap::new();
    r.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| seen.entry(k.to_vec()).or_default().push(v.to_vec())),
    )
    .unwrap();
    assert!(seen == *model, "{state}: the scan disagrees with the model");
}

fn ss_key(k: u32) -> Vec<u8> {
    format!("key-{k:06}").into_bytes()
}

fn ss_between(k: u32, i: u32) -> Vec<u8> {
    format!("key-{k:06}x{i}").into_bytes()
}

fn ss_put(db: &mut Db, model: &mut SsModel, k: &[u8], v: &str) {
    db.append(k, v.as_bytes());
    model
        .entry(k.to_vec())
        .or_default()
        .push(v.as_bytes().to_vec());
}

/// The merge in flight either landed or, finished, is held behind the
/// stopped queue: a stopped queue holds every landing that writes a
/// manifest as the window between a seal's phases does, for good, so a
/// finished merge is counted held at every look of the segment work.
fn ss_merge_landed_or_held(db: &Db) {
    let held = db.seal_waits().held_landings;
    wait_for("the merge's end or its hold", || {
        !db.in_flight().1 || db.seal_waits().held_landings > held + 1
    });
}

/// `r` an error carrying the wedge's words and the failure's own (`cause`).
fn ss_wedged(r: supdb::Result<()>, cause: &str, what: &str) {
    match r {
        Ok(()) => panic!("{what}: answered Ok after a seal failed to make its segments durable"),
        Err(e) => {
            let s = e.to_string();
            assert!(
                s.contains(KEPT) && s.contains(SS_WEDGED) && s.contains(cause),
                "{what}: answered with an error that does not say the seal failed \
                 ({SS_WEDGED:?}) and why ({cause:?}): {s}"
            );
        }
    }
}

/// The commit that answers a failure the segment work met on its own:
/// commits with nothing staged until one answers it, since the work stops
/// the queue before it leaves its error for the writer (`seals_wedged`
/// reads true a moment before a commit can answer).
fn ss_commit_answer(db: &mut Db) -> supdb::Error {
    // The writer's commits and the failure's words both read the store.
    let db = std::cell::RefCell::new(db);
    let mut answer = None;
    common::wait_for_with(
        || {
            answer = db.borrow_mut().commit().err();
            answer.is_some()
        },
        || {
            let db = db.borrow();
            format!(
                "a commit to answer the segment work's failure: the queue stopped {}, \
                 in flight {:?}, the seal's fault pending {}, levels {:?}, waits {:?}",
                db.seals_wedged(),
                db.in_flight(),
                db.seal_sync_fault_pending(),
                db.levels(),
                db.seal_waits()
            )
        },
    );
    answer.expect("the commit that answered")
}

/// A store of one partition over 400,000 keys and two pieces over keys it
/// holds, so that the second piece's durable landing starts a merge of the
/// range, as `tests/db.rs`'s held-landing tests build it. `before_second`
/// runs before the second piece's seal; every caller holds the merge's
/// landing there (`Db::hold_merge_landing`), since the wait below for the
/// merge's start, and every phase a caller reads with the merge in
/// flight, needs it standing, and a merge nothing holds can land before
/// either looks. Every commit is under `SyncPolicy::Always`, so every
/// write is acknowledged when it returns.
fn ss_store_with_a_merge_due(
    d: &Path,
    base: Options,
    model: &mut SsModel,
    before_second: impl FnOnce(&Db),
) -> (Db, Options) {
    let mut before_second = Some(before_second);
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 20),
        l0_trigger: 2,
        ..base
    };
    let mut db = Db::create(d, opts.clone()).unwrap();
    for k in 0..400_000 {
        ss_put(&mut db, model, &ss_key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "one partition over every key");
    for (n, (tag, base)) in [("a", 1000u32), ("b", 2000u32)].into_iter().enumerate() {
        for i in 0..10 {
            ss_put(&mut db, model, &ss_key(base + i), tag);
            ss_put(&mut db, model, &ss_between(base, i), tag);
        }
        db.commit().unwrap();
        if n == 1 {
            (before_second.take().unwrap())(&db);
        }
        db.seal().unwrap();
        wait_for("the seal's landing", || !db.in_flight().0);
    }
    wait_for("the merge's start", || db.in_flight().1);
    (db, opts)
}

/// The third piece's keys, written and committed: acknowledged.
fn ss_third(db: &mut Db, model: &mut SsModel) {
    for i in 0..10 {
        ss_put(db, model, &ss_key(3000 + i), "c");
        ss_put(db, model, &ss_between(3000, i), "c");
    }
    db.commit().unwrap();
}

/// The one segment on disk that was not in `before`.
fn ss_new_piece(d: &Path, before: &[String]) -> String {
    let new: Vec<String> = seg_names(d)
        .into_iter()
        .filter(|n| !before.contains(n))
        .collect();
    assert_eq!(new.len(), 1, "the seal's one segment: {new:?}");
    new.into_iter().next().unwrap()
}

/// The slot an open reads names `piece` nowhere, and covers none of its
/// sequence.
fn ss_named_by_no_manifest(d: &Path, piece: &str, why: &str) {
    let (_, covered, names) = ss_newest(d).expect("a manifest");
    assert!(
        !names.iter().any(|(n, _)| n == piece),
        "a manifest names the segment {piece} whose {why} failed: {names:?}"
    );
    assert!(
        covered < ss_end_seq(piece),
        "a manifest covers sequence {covered}, past the writes of {piece} whose {why} failed"
    );
}

/// A seal whose directory fsync fails before its readable landing has its
/// segments in place, published to nobody, and the seal queue
/// stops; a merge in flight across it, whose outputs were written and
/// their directory fsynced before the seal renamed its piece into place,
/// must not then land a manifest that names the piece or covers its
/// sequence. A power cut may lose the piece's directory entry -- no fsync
/// that succeeded covered it -- and the reopen replays the log that holds
/// the piece's acknowledged writes.
#[test]
fn a_seal_whose_directory_fsync_failed_is_named_by_no_manifest() {
    let d = scratch("dur-ss-dirsync");
    let mut model = SsModel::new();
    // A store of files: it removes a segment by its name.
    let (mut db, opts) = ss_store_with_a_merge_due(&d, common::files(base()), &mut model, |db| {
        db.hold_merge_landing(true)
    });
    // The merge's outputs written and their directory fsynced, before the
    // third piece exists: no directory fsync after this succeeds.
    wait_for("the merge at its landing hold", || {
        db.merge_waits_at_landing()
    });
    assert_eq!(db.levels(), (1, 2));
    let pieces_before = seg_names(&d);
    let covered_before = ss_newest(&d).unwrap().1;

    db.fail_next_seal_dir_sync();
    ss_third(&mut db, &mut model);
    db.seal().unwrap();
    wait_for("the failed landing", || db.seals_wedged());
    assert!(
        !db.seal_sync_fault_pending(),
        "the seal's directory fsync was failed; the case was reached"
    );
    let third = ss_new_piece(&d, &pieces_before);
    assert!(ss_end_seq(&third) > covered_before, "the premise");

    // The merge lands, or is refused, and the store closes.
    db.hold_merge_landing(false);
    ss_merge_landed_or_held(&db);
    ss_check(&db, &model, "after the failure, before the close");
    // The answers, read once the files are: a store that names the piece
    // is wrong first in what it left on disk.
    let sync_ans = db.sync();
    let answers = [
        ("a flush after the failure", db.flush()),
        ("the flush after that", db.flush()),
    ];
    drop(db);
    ss_named_by_no_manifest(&d, &third, "directory fsync");

    // The power cut: the piece's link, which no successful directory fsync
    // covered, is gone.
    std::fs::remove_file(d.join(&third)).unwrap();
    let db = Db::open(&d, opts).expect("the store opens after the power cut");
    ss_check(&db, &model, "reopened after the power cut");
    drop(db);
    ss_wedged(sync_ans, "directory fsync", "a sync after the failure");
    for (what, r) in answers {
        ss_wedged(r, "directory fsync", what);
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A close joins a merge in flight and lands nothing of it (`Maint::stop`):
/// the merge's outputs, renamed under their final names, are named by no
/// manifest when the store is closed, and the next open removes each of
/// them as an orphan, and nothing a manifest names, with every
/// acknowledged write read back. The merge is held at its landing, its
/// outputs written and their directory fsynced, and the drop lifts the
/// hold. The segment work inline, where the drop's own thread runs the
/// stop: no turn of the loop can land the merge between the hold's lift
/// and the stop.
#[test]
fn a_merge_a_close_joined_leaves_orphans_the_next_open_removes() {
    let d = scratch("dur-close-merge-orphans");
    let mut model = SsModel::new();
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 20),
        l0_trigger: 2,
        publish_in_background: false,
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..400_000 {
        ss_put(&mut db, &mut model, &ss_key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "one partition over every key");
    db.hold_merge_landing(true);
    for (tag, base) in [("a", 1000u32), ("b", 2000u32)] {
        for i in 0..10 {
            ss_put(&mut db, &mut model, &ss_key(base + i), tag);
            ss_put(&mut db, &mut model, &ss_between(base, i), tag);
        }
        db.commit().unwrap();
        // A seal, not a flush: a flush's drain joins the held merge.
        db.seal().unwrap();
        wait_for("the seal's landing", || {
            if !db.in_flight().0 {
                return true;
            }
            // Inline, the segment work lands and plans at a commit.
            db.commit().unwrap();
            false
        });
    }
    wait_for("the merge at its landing hold", || {
        if db.merge_waits_at_landing() {
            return true;
        }
        db.commit().unwrap();
        false
    });
    assert_eq!(db.levels(), (1, 2), "premise: the two pieces unmerged");
    drop(db);
    // The close joined the merge and landed nothing of it.
    let (_, _, named) = ss_newest(&d).expect("a manifest");
    let named: Vec<String> = named.into_iter().map(|(n, _)| n).collect();
    let on_disk = seg_names(&d);
    let orphans: Vec<&String> = on_disk.iter().filter(|n| !named.contains(n)).collect();
    assert!(
        !orphans.is_empty(),
        "premise: the merge's outputs on disk, named by no manifest: {on_disk:?} named {named:?}"
    );
    assert!(
        named.iter().all(|n| on_disk.contains(n)),
        "every name the manifest holds on disk: {on_disk:?} named {named:?}"
    );
    let db = Db::open(&d, opts).expect("the store opens after the close");
    let after = seg_names(&d);
    let removed = on_disk.iter().filter(|n| !after.contains(n)).count();
    assert_eq!(
        removed,
        orphans.len(),
        "the open removed the merge's outputs and nothing else: before {on_disk:?}, after {after:?}"
    );
    assert!(
        orphans.iter().all(|n| !after.contains(n)),
        "an orphan the open kept: {after:?}"
    );
    ss_check(&db, &model, "reopened after a close that joined a merge");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A flush that does not partition and finds a merge in flight answers at
/// its seal's landing and leaves what it schedules owed to the merge's
/// landing (`Maint::flush_owed`); a store dropped before that landing,
/// without its `close`, joins the merge, lands nothing of it, and drops
/// what was owed with it. The next open removes the merge's outputs as
/// orphans, names nothing twice and reads every acknowledged write back.
/// The merge is held at its landing, and the segment work inline, as in
/// the test above. A `close` settles, and pays what was owed
/// (`a_settle_after_a_drain_that_owed_leaves_nothing_owed`, tests/db.rs).
#[test]
fn a_drop_between_a_flushs_drain_and_the_merges_landing_drops_what_was_owed() {
    let d = scratch("dur-drop-owed-flush");
    let mut model = SsModel::new();
    let opts = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 20),
        l0_trigger: 2,
        publish_in_background: false,
        partition_on_flush: false,
        ..common::files(base())
    };
    assert!(
        opts.compact && opts.flush_schedules,
        "premise: a flush that does not partition schedules"
    );
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..400_000 {
        ss_put(&mut db, &mut model, &ss_key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels(), (1, 0), "one partition over every key");
    db.hold_merge_landing(true);
    for (tag, base) in [("a", 1000u32), ("b", 2000u32)] {
        for i in 0..10 {
            ss_put(&mut db, &mut model, &ss_key(base + i), tag);
            ss_put(&mut db, &mut model, &ss_between(base, i), tag);
        }
        db.commit().unwrap();
        db.seal().unwrap();
        wait_for("the seal's landing", || {
            if !db.in_flight().0 {
                return true;
            }
            db.commit().unwrap();
            false
        });
    }
    wait_for("the merge at its landing hold", || {
        if db.merge_waits_at_landing() {
            return true;
        }
        db.commit().unwrap();
        false
    });
    // The flush: its seal lands, the merge stays held, and what the drain
    // would schedule is owed to the merge's landing.
    let waits = db.seal_waits();
    for i in 0..10 {
        ss_put(&mut db, &mut model, &ss_key(3000 + i), "c");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let after_flush = db.seal_waits();
    assert_eq!(
        after_flush.drains_owed,
        waits.drains_owed + 1,
        "premise: the flush's drain found the merge in flight and owed"
    );
    assert_eq!(
        after_flush.flush_owed_paid, waits.flush_owed_paid,
        "nothing paid yet"
    );
    assert!(db.merge_waits_at_landing(), "premise: the merge still held");
    // What the store leaves the background to merge, as the suite reads it
    // at a load's sync: the one merge, and its inputs' bytes, which are
    // files the manifest names.
    assert_eq!(db.stats().merges_in_flight, 1, "one merge in flight");
    let (_, _, named) = ss_newest(&d).expect("a manifest");
    let named_bytes: u64 = named
        .iter()
        .map(|(n, _)| std::fs::metadata(d.join(n)).map_or(0, |m| m.len()))
        .sum();
    let in_flight = db.stats().merge_in_flight_bytes;
    assert!(
        in_flight > 0 && in_flight <= named_bytes,
        "the merge's inputs' bytes {in_flight} within the named files' {named_bytes}"
    );
    drop(db);
    let (_, _, named) = ss_newest(&d).expect("a manifest");
    let named: Vec<String> = named.into_iter().map(|(n, _)| n).collect();
    let on_disk = seg_names(&d);
    let orphans: Vec<&String> = on_disk.iter().filter(|n| !named.contains(n)).collect();
    assert!(
        !orphans.is_empty(),
        "premise: the merge's outputs on disk, named by no manifest: {on_disk:?} named {named:?}"
    );
    let db = Db::open(&d, opts).expect("the store opens after the close");
    let after = seg_names(&d);
    assert!(
        orphans.iter().all(|n| !after.contains(n)),
        "an orphan the open kept: {after:?}"
    );
    assert_eq!(
        on_disk.iter().filter(|n| !after.contains(n)).count(),
        orphans.len(),
        "the open removed the merge's outputs and nothing else: before {on_disk:?}, after {after:?}"
    );
    let (_, _, named) = ss_newest(&d).expect("a manifest after the open");
    let mut names: Vec<String> = named.into_iter().map(|(n, _)| n).collect();
    let all = names.len();
    names.sort();
    names.dedup();
    assert_eq!(
        names.len(),
        all,
        "a name the manifest holds twice: {names:?}"
    );
    assert!(
        names.iter().all(|n| after.contains(n)),
        "every name the manifest holds on disk: {after:?} named {names:?}"
    );
    ss_check(
        &db,
        &model,
        "reopened after a drop between the drain and the landing",
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A seal whose step that makes its data durable fails has segments in
/// place whose bytes may not be on the device. No reader is given them and
/// no manifest names them or covers their sequence, a merge's landed
/// beside the seal among them, so a power cut that loses the unsynced
/// bytes leaves a store whose log still holds the acknowledged writes. The
/// failure is the seal's own and is not tried again: the queue stops.
#[test]
fn a_seal_whose_data_fsync_failed_is_published_to_nobody_and_named_by_no_manifest() {
    let d = scratch("dur-ss-datasync");
    let mut model = SsModel::new();
    // A store of files: it cuts the seal's piece by its name.
    let (mut db, opts) = ss_store_with_a_merge_due(&d, common::files(base()), &mut model, |db| {
        db.hold_merge_landing(true)
    });
    assert_eq!(db.levels(), (1, 2));
    let pieces_before = seg_names(&d);
    let covered_before = ss_newest(&d).unwrap().1;

    // The third piece, in place under its name, not synced and so not
    // published.
    db.hold_seal_sync(true);
    ss_third(&mut db, &mut model);
    db.seal().unwrap();
    wait_for("the third piece before its fsync", || {
        db.seals_at_landing_hold() > 0
    });
    assert_eq!(db.levels(), (1, 2), "published before its fsync");
    let third = ss_new_piece(&d, &pieces_before);
    assert!(ss_end_seq(&third) > covered_before, "the premise");
    // The merge let go inside the window: its manifest covers its inputs
    // and nothing of the piece.
    assert!(db.in_flight().1, "the merge, held, is in flight");
    db.hold_merge_landing(false);

    db.fail_next_seal_sync();
    db.hold_seal_sync(false);
    wait_for("the seal's end", || !db.in_flight().0);
    assert!(
        !db.seal_sync_fault_pending(),
        "the seal's fsync was failed; the case was reached"
    );
    ss_merge_landed_or_held(&db);
    ss_check(&db, &model, "after the failure, before the close");
    let sync_ans = db.sync();
    let answers = [
        ("a flush after the failure", db.flush()),
        ("a settle after the failure", db.settle()),
    ];
    let wedged = db.seals_wedged();
    drop(db);
    ss_named_by_no_manifest(&d, &third, "fsync");

    // The power cut: the piece's data, which no fsync that succeeded
    // covered, is lost whole.
    std::fs::OpenOptions::new()
        .write(true)
        .open(d.join(&third))
        .unwrap()
        .set_len(0)
        .unwrap();
    let db = Db::open(&d, opts).expect("the store opens after the power cut");
    ss_check(&db, &model, "reopened after the power cut");
    drop(db);
    ss_wedged(
        sync_ans,
        "a test failed this seal's fsync",
        "a sync after the failure",
    );
    for (what, r) in answers {
        ss_wedged(r, "a test failed this seal's fsync", what);
    }
    assert!(
        wedged,
        "a seal that failed at its fsync stops the queue, and is not \
         tried again"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// The same failure, met by the seal after it rather than by a merge: no
/// later seal lands a manifest naming the failed piece or covering its
/// sequence, and no log file that held its writes is retired -- each file
/// on disk when the failed seal was handed is there after the close.
/// The failure is kept (`Db::lost`): the commit after it answers it in the
/// seal's own words, and so does every commit, `sync`, `flush` and
/// `settle` after that until the store is reopened, a batch staged after
/// it refused whole and read by nothing.
#[test]
fn a_later_seal_names_no_seal_whose_fsync_failed_and_retires_none_of_its_log() {
    let d = scratch("dur-ss-later");
    let opts = Options {
        direct_ingest: false,
        seal_bytes: 1 << 20,
        l0_trigger: 1000,
        // A store of files: it cuts a segment by its name.
        ..common::files(base())
    };
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let value = "v".repeat(400);
    let batch = |db: &mut Db, model: &mut SsModel, from: u32| {
        for k in from..from + 3000 {
            ss_put(db, model, &ss_key(k), &value);
        }
        db.commit().unwrap();
    };
    batch(&mut db, &mut model, 0);
    db.settle().unwrap();
    let before = seg_names(&d);
    assert!(!before.is_empty(), "the first batch sealed");

    db.hold_seal_sync(true);
    batch(&mut db, &mut model, 10_000);
    db.seal().unwrap();
    wait_for("the second seal before its fsync", || {
        db.seals_at_landing_hold() > 0
    });
    let failed = ss_new_piece(&d, &before);
    let logs = ss_logs(&d);
    db.fail_next_seal_sync();
    db.hold_seal_sync(false);
    wait_for("the failed seal's end", || !db.in_flight().0);

    // A commit answers the seal's failure, and the one after it refuses
    // its batch before it takes any of it.
    let cause = "a test failed this seal's fsync";
    let e = ss_commit_answer(&mut db);
    ss_wedged(Err(e), cause, "the commit after the failure");
    let mut refused = model.clone();
    for k in 20_000..21_000 {
        ss_put(&mut db, &mut refused, &ss_key(k), &value);
    }
    ss_wedged(db.commit(), cause, "a commit of a batch after it");
    let sync_ans = db.sync();
    let answers = [
        ("a flush after the failure", db.flush()),
        ("a settle after the failure", db.settle()),
        ("a commit after them", db.commit()),
    ];
    ss_check(&db, &model, "after the failure, before the close");
    let wedged = db.seals_wedged();
    drop(db);

    ss_named_by_no_manifest(&d, &failed, "fsync");
    let after = ss_logs(&d);
    for l in &logs {
        assert!(
            after.contains(l),
            "{l}, a log file holding the failed seal's writes, was retired: {after:?}"
        );
    }
    std::fs::OpenOptions::new()
        .write(true)
        .open(d.join(&failed))
        .unwrap()
        .set_len(0)
        .unwrap();
    let db = Db::open(&d, opts).expect("the store opens after the power cut");
    ss_check(&db, &model, "reopened after the power cut");
    drop(db);
    ss_wedged(sync_ans, cause, "a sync after the failure");
    for (what, r) in answers {
        ss_wedged(r, cause, what);
    }
    assert!(wedged, "the queue stopped");
    let _ = std::fs::remove_dir_all(&d);
}

/// Under a cipher a segment is made durable by its envelope, written by
/// its seal (`vault::persist`), and a manifest writes the envelope of any
/// segment it names that has none: a seal whose envelope failed would be
/// made durable, and named, by the next manifest's own write, were it
/// published. It is not, so none writes the envelope late.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_seal_whose_envelope_failed_under_a_cipher_is_made_durable_by_no_manifest() {
    let d = scratch("dur-ss-cipher");
    let mut model = SsModel::new();
    let (mut db, opts) = ss_store_with_a_merge_due(&d, under_cipher(), &mut model, |db| {
        db.hold_merge_landing(true)
    });
    assert_eq!(db.levels(), (1, 2));
    let late_before = db.cipher_counts().unwrap().late;
    db.hold_seal_sync(true);
    ss_third(&mut db, &mut model);
    db.seal().unwrap();
    wait_for("the third piece before its envelope", || {
        db.seals_at_landing_hold() > 0
    });
    // The merge let go inside the window.
    assert!(db.in_flight().1, "the merge, held, is in flight");
    db.hold_merge_landing(false);
    db.fail_next_seal_sync();
    db.hold_seal_sync(false);
    wait_for("the seal's end", || !db.in_flight().0);
    assert!(!db.seal_sync_fault_pending(), "the case was reached");
    ss_merge_landed_or_held(&db);
    ss_check(&db, &model, "after the failure, before the close");
    let late = db.cipher_counts().unwrap().late;
    let sync_ans = db.sync();
    let answers = [("a flush after the failure", db.flush())];
    let wedged = db.seals_wedged();
    drop(db);
    assert_eq!(
        late, late_before,
        "a manifest wrote the envelope of a segment whose seal failed to"
    );
    let db = Db::open(&d, opts).expect("the store opens");
    ss_check(&db, &model, "reopened");
    drop(db);
    ss_wedged(
        sync_ans,
        "a test failed this seal's fsync",
        "a sync after the failure",
    );
    for (what, r) in answers {
        ss_wedged(r, "a test failed this seal's fsync", what);
    }
    assert!(wedged, "the queue stopped");
    let _ = std::fs::remove_dir_all(&d);
}

/// The store's files copied from `from` to `to`, with every whole page of
/// `[from_off, upto)` zeroed in each file whose inode is `ino`: what a power
/// cut leaves of a file whose fdatasync of that range failed and which
/// nothing wrote again. A file the copy cannot read (gone between the
/// listing and the read) is skipped. Returns the files cut.
fn ss_copy_with_lost_pages(from: &Path, to: &Path, ino: u64, from_off: u64, upto: u64) -> usize {
    use std::os::unix::fs::MetadataExt;
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    let mut hit = 0;
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let Ok(md) = std::fs::symlink_metadata(e.path()) else {
            continue;
        };
        if !md.is_file() {
            continue;
        }
        let Ok(mut bytes) = std::fs::read(e.path()) else {
            continue;
        };
        if md.ino() == ino {
            let lo = from_off.div_ceil(4096) * 4096;
            let hi = (upto / 4096 * 4096).min(bytes.len() as u64);
            if hi > lo {
                bytes[lo as usize..hi as usize].fill(0);
                hit += 1;
            }
        }
        std::fs::write(to.join(e.file_name()), &bytes).unwrap();
    }
    hit
}

fn ss_val(k: u32) -> Vec<u8> {
    format!("value-{k:06}-{}", "x".repeat(100)).into_bytes()
}

/// A run of 3000 keys under `EveryN(1_000_000)`, committed in batches the
/// file takes a page at a time, then a flush whose presync of the run's
/// records fails: the presync is the records' first sync.
///
/// The presync runs on the writer's thread after the seal job is handed, and the job's own fsync of the same description
/// reports nothing: the landing that names the segment durable has to
/// wait for the writer's word, and here the writer is held at its presync
/// (`Reader::hold_presync`) until the seal thread has finished and any
/// landing that did not wait would have written its slot. The flush
/// answers the failure, every `flush` after it answers it again, the
/// `sync` after it -- which syncs the run, whose commits no sync had
/// covered, through the writer's own handle on its file -- hears of the
/// failed sync and keeps it, no slot names the
/// run's segment, and a power cut that loses the pages the failed sync
/// covered leaves a store that opens.
///
/// `both` holds the segment work's poll from the seal's readable phase
/// (`Db::hold_readable_landing`) until the seal thread has returned, so
/// one poll meets both phases due: a landing that took the job whole
/// there would name it durable without the writer's word.
///
/// `early` leaves the drain the answer on the presync
/// (`Options::drain_syncs_beside`): its segment is then given to no reader
/// before the presync has returned, and the failure keeps the answer away.
/// Without it the drain answers behind its slot.
fn ss_failed_presync(tag: &str, both: bool, early: bool) {
    let d = scratch(&format!("dur-ss-presync-{tag}"));
    let opts = Options {
        sync: SyncPolicy::EveryN(1_000_000),
        segment: SegmentOptions {
            // The run's records go to the file at each commit, a page at a
            // time, so the presync has something on the file to cover.
            write_piece: 4096,
            ..Default::default()
        },
        drain_syncs_beside: early,
        ..base()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..3000u32 {
        db.append(&ss_key(k), &ss_val(k));
        if k % 300 == 299 {
            db.commit().unwrap();
        }
    }
    db.fail_next_presync();
    let h = db.reader().unwrap();
    db.hold_presync(true);
    if both {
        db.hold_readable_landing(true);
    }
    let dd = d.clone();
    let lifter = std::thread::spawn(move || {
        let _lifted = LiftPresync(&h);
        match early {
            true => wait_for("the presync at its hold", || h.presync_hold_state().1),
            false => wait_for("the run's segment published", || {
                both || h.levels() != (0, 0)
            }),
        }
        if both {
            // The seal thread's readable signal, its fsyncs and its
            // return given their time with the poll held, then the poll
            // let go with the writer still held at its presync: the look
            // that meets both phases due lands the readable one, and a
            // landing that took the job whole there writes a slot that
            // ends the second wait early.
            // Kept (tests/data/sleeps.txt): widens the window in which a
            // landing that took the job whole would write its slot; that wrong
            // slot is the only mark, and its absence leaves none.
            std::thread::sleep(std::time::Duration::from_millis(500));
            h.hold_readable_landing_from_handle(false);
            wait_for("the run's segment published", || h.levels() != (0, 0));
            let t = std::time::Instant::now();
            while t.elapsed() < std::time::Duration::from_secs(2)
                && ss_newest(&dd).is_none_or(|(_, _, n)| n.is_empty())
            {
                // Kept (tests/data/sleeps.txt): a bounded window for a wrong
                // slot to appear, ended early if one does; the correct path
                // leaves no count to wait for.
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            h.hold_presync(false);
        } else {
            // The seal thread's finish and fsyncs given their time, and a
            // landing that did not wait for the writer meanwhile: a slot
            // that names the segment ends the wait early.
            let t = std::time::Instant::now();
            while t.elapsed() < std::time::Duration::from_secs(2)
                && ss_newest(&dd).is_none_or(|(_, _, n)| n.is_empty())
            {
                // Kept (tests/data/sleeps.txt): a bounded window for a wrong
                // slot to appear, ended early if one does; the correct path
                // leaves no count to wait for.
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(
                !early || h.levels() == (0, 0),
                "a segment given to readers before its drain's ask"
            );
            h.hold_presync(false);
        }
    });
    match db.flush() {
        Ok(()) => panic!("{tag}: the flush answered Ok over its records' failed sync"),
        Err(e) => assert!(
            e.to_string()
                .contains("the records' sync failed (injected)"),
            "{tag}: the flush answers the records' failed sync: {e}"
        ),
    }
    lifter.join().unwrap();
    assert_eq!(db.seal_waits().drains_early, 0, "{tag}: answered early");
    let (ino, upto) = db
        .failed_presync_extent()
        .expect("the flush's close ran the injected presync");
    assert!(
        upto >= 16 * 4096,
        "{tag}: premise: the run's records were on its file when the presync failed, {upto} bytes"
    );
    let answers = [("the flush after", db.flush())];
    let sync_ans = db.sync();
    for k in [0u32, 1499, 2999] {
        assert_eq!(
            read_vec(&db, &ss_key(k)),
            vec![ss_val(k)],
            "{tag}: reads go on"
        );
    }
    let settle_ans = db.settle();
    drop(db);
    let names = ss_newest(&d).expect("a manifest").2;
    assert!(
        names.is_empty(),
        "{tag}: a slot names the run's segment durable, whose records' sync failed: {names:?}"
    );
    ss_wedged(
        settle_ans,
        "the records' sync failed (injected)",
        &format!("{tag}: a settle after the failure"),
    );
    let cut = d.with_extension("powercut");
    // The run's records start after the head the finish patches
    // (superblock and section header, 0..8192 under `write_piece` 4096);
    // the pages from there to what the file held at the failure were
    // covered by the failed sync and by nothing after it.
    let hit = ss_copy_with_lost_pages(&d, &cut, ino, 8192, upto);
    assert!(hit > 0, "{tag}: the run's file is in the store");
    let db = Db::open(&cut, opts)
        .unwrap_or_else(|e| panic!("{tag}: the store refused to open after a power cut: {e}"));
    drop(db);
    sy_lost(sync_ans, &format!("{tag}: a sync after the failure"));
    for (what, r) in answers {
        ss_wedged(
            r,
            "the records' sync failed (injected)",
            &format!("{tag}: {what}"),
        );
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&cut);
}

#[test]
fn a_flush_after_a_failed_presync_is_not_ok_over_the_lost_records() {
    ss_failed_presync("writer", false, false);
}

/// The same, where the presync's `Ok` would have been the drain's answer.
#[test]
fn a_flush_after_a_failed_presync_is_not_ok_where_the_presync_would_answer_it() {
    ss_failed_presync("early", false, true);
}

/// The same, with the seal thread's two phases met by one poll of the
/// segment work.
#[test]
fn a_flush_after_a_failed_presync_is_not_ok_where_one_poll_lands_its_seal() {
    ss_failed_presync("both", true, false);
}

/// A direct run closed -- by `Db::seal`, or by a flush -- whose seal fails
/// at the step that makes its segment durable: under `Always` every commit
/// of the run synced its records, so the reopen recovers them from the
/// run's temp name, which nothing retires; and no later landing names the
/// run's segment, whose trailer no fsync covered. `strict` closes a
/// flush's run on the seal thread and answers the drain behind its durable
/// landing (`Options::close_readable_inline` and `drain_answers_readable`
/// off), whose failure the flush answers, in the words of whichever thread
/// is heard first: the writer's sync of the records, made beside
/// the seal's, hears of the seal's failure where it comes after. `held`
/// keeps it until the seal's has failed. As shipped the writer closes it
/// and the drain is answered with the segment written, its fsync still to
/// come: held there, the flush answers `Ok`, which the records' own syncs
/// earned, and the failure behind it is the next call's. It is kept from
/// then on (`Db::lost`): a write after it is refused, and every commit,
/// `sync` and `flush` answers it.
fn ss_run_close_fails(tag: &str, by_flush: bool, strict: bool, held: bool) {
    eprintln!("ss_run_close_fails: {tag}");
    let d = scratch(&format!("dur-ss-runclose-{tag}"));
    let crash = scratch(&format!("dur-ss-runclose-{tag}-crash"));
    let opts = Options {
        close_readable_inline: !strict,
        drain_answers_readable: !strict,
        drain_lands_copied: tag == "flushcopied",
        ..base()
    };
    let copied = opts.drain_lands_copied && cfg!(target_os = "linux") && !opts.one_file;
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..3000u32 {
        ss_put(&mut db, &mut model, &ss_key(k + 100_000), "r");
        if k % 300 == 299 {
            db.commit().unwrap();
        }
    }
    let ino = run_ino(&db, &d);
    let synced = db.run_synced_bytes().expect("a run is open");
    db.fail_next_seal_sync();
    let mut cause = "a test failed this seal's fsync";
    let early = by_flush && !strict;
    if early {
        db.hold_seal_sync(true);
        let _release = db.release_seal_after(std::time::Duration::from_secs(30));
        db.flush()
            .unwrap_or_else(|e| panic!("{tag}: the flush waited for its segment's fsync: {e}"));
        assert_eq!(db.seal_waits().drains_early, 1, "{tag}");
        if copied {
            for k in 0..64 {
                db.read_all(&ss_key(k + 100_000), common::vf(&mut |_: &[u8]| ()))
                    .unwrap();
            }
            wait_for("the copy's publish", || db.levels() == (1, 0));
        }
        db.hold_seal_sync(false);
        wait_for("the failed seal's end", || {
            db.seals_wedged() && !db.in_flight().0
        });
    } else if by_flush {
        db.hold_presync(held);
        let e = std::thread::scope(|s| {
            if held {
                let h = db.reader().unwrap();
                s.spawn(move || {
                    let _lifted = LiftPresync(&h);
                    wait_for("the seal's failure beside the held presync", || {
                        h.presync_hold_state().1 && !h.seal_sync_fault_pending()
                    });
                    h.hold_presync(false);
                });
            }
            db.flush().err()
        })
        .unwrap_or_else(|| panic!("{tag}: the flush answered Ok over its seal's failure"));
        // One failure of one file, kept in the words of the sync that said
        // it first, which every answer after gives again.
        let told = "a sync of this file failed through another description";
        if e.to_string().contains(told) {
            cause = told;
        }
        assert!(
            e.to_string().contains(cause),
            "{tag}: the flush answers its seal's failure: {e}"
        );
        assert_eq!(
            db.seal_waits().drains_early,
            0,
            "{tag}: a drain answered at a landing that never came"
        );
    } else {
        db.seal().unwrap();
        wait_for("the failed seal's end", || !db.in_flight().0);
    }
    // From memory alone, ahead of the sync (`Options::drain_lands_copied`).
    let published = (usize::from(copied), 0);
    assert_eq!(db.levels(), published, "{tag}: the run's segment published");
    assert!(!db.seal_sync_fault_pending(), "{tag}: the case was reached");
    // The segment work's error, left for the writer where the work met
    // the failure on its own, answered by a commit first; then a write
    // below the run's keys, through the log, refused whole.
    if !by_flush || early {
        let e = ss_commit_answer(&mut db);
        ss_wedged(Err(e), cause, &format!("{tag}: a commit after the failure"));
    }
    let mut refused = model.clone();
    ss_put(&mut db, &mut refused, &ss_key(7), "low");
    ss_wedged(
        db.commit(),
        cause,
        &format!("{tag}: the commit of a write after the failure"),
    );
    let answers = [
        ("a flush after", db.flush()),
        ("a settle after", db.settle()),
    ];
    let sync_ans = db.sync();
    ss_check(&db, &model, &format!("{tag}: after the failure"));
    let wedged = db.seals_wedged();
    drop(db);
    let names = ss_names(&d);
    assert!(
        names.is_empty(),
        "{tag}: a slot names a segment, the run's whose seal failed among them: {names:?}"
    );
    // The power cut: the run's file cut to what its commits' fdatasyncs
    // covered, the trailer the failed seal wrote gone.
    copy_closed(&d, &crash);
    use std::os::unix::fs::MetadataExt;
    for e in std::fs::read_dir(&d).unwrap() {
        let e = e.unwrap();
        if e.metadata().map(|m| m.ino()).ok() == Some(ino) {
            std::fs::OpenOptions::new()
                .write(true)
                .open(crash.join(e.file_name()))
                .unwrap()
                .set_len(synced)
                .unwrap();
        }
    }
    let db = Db::open(&crash, opts)
        .unwrap_or_else(|e| panic!("{tag}: the store refused to open after a power cut: {e}"));
    ss_check(&db, &model, &format!("{tag}: reopened after a power cut"));
    drop(db);
    ss_wedged(sync_ans, cause, &format!("{tag}: a sync after the failure"));
    for (what, r) in answers {
        ss_wedged(r, cause, &format!("{tag}: {what}"));
    }
    assert!(wedged, "{tag}: the queue stopped");
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_runs_close_whose_fsync_failed_is_named_by_no_manifest() {
    ss_run_close_fails("seal", false, false, false);
    ss_run_close_fails("flush", true, true, false);
    ss_run_close_fails("flushheld", true, true, true);
    ss_run_close_fails("flushearly", true, false, false);
    ss_run_close_fails("flushcopied", true, false, false);
}

// ---------------------------------------------------------------------
// What a `sync` answers after a seal failed (`Db::sync`): the failure,
// where it reaches what the sync promises, and `Ok` otherwise, at each
// step a seal can fail. A hashed table's commits are in the log, which
// stays; a run closed with commits no sync covered is synced by the sync
// through the writer's own handle on its file, which hears of a failed
// sync of the file whoever made it; and a failed fsync of the directory is
// heard by the writer's own handle on it, whose barrier guards its names.
// The injected failures leave on the file or the directory what a real
// one leaves, the kernel's record that every handle opened before it
// reports once (`vault::mark_failed`).
// ---------------------------------------------------------------------

/// The words every call answers once the store has kept a failure it
/// cannot take back (`Db::lost`).
const SY_LOST: &str = KEPT;

fn sy_ok(r: supdb::Result<()>, what: &str) {
    if let Err(e) = r {
        panic!("{what}: answered a failure that reaches nothing it promises: {e}");
    }
}

fn sy_lost(r: supdb::Result<()>, what: &str) {
    match r {
        Ok(()) => panic!("{what}: answered Ok over a run whose file failed to sync"),
        Err(e) => assert!(
            e.to_string().contains(SY_LOST),
            "{what}: answered without the kept failure's words ({SY_LOST:?}): {e}"
        ),
    }
}

/// The steps of a hashed table's seal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SyHashed {
    /// Its readable landing's open of the segment (`Db::fail_next_landing`).
    Landing,
    /// The directory's fsync of its names at the readable landing.
    Dir,
    /// The fsync of its data, before its readable landing.
    Data,
    /// The envelope of its segment under a cipher.
    Envelope,
}

/// A hashed table sealed under `EveryN`, with commits no sync covered in
/// the log and the new log file's name behind no barrier, and the seal
/// failed at `step` by the segment work on its own. The failure is kept
/// (`Db::lost`): the first commit after it answers it, and every commit,
/// `sync`, `flush` and `settle` after that, a batch staged after it
/// refused whole. The log stays -- no manifest covers what it holds -- so
/// a power cut that loses what the failed step was to make durable leaves
/// every commit written before the failure, and on the directory's
/// failure, which no barrier after it heard, the run whose temp name the
/// failed fsync was for may go with its name, and nothing else.
fn sy_hashed(step: SyHashed) {
    sy_hashed_as(step, true);
    sy_hashed_as(step, false);
}

/// `sy_hashed` with the seal's pieces laid a batch at a time from the
/// table's copy where `laid` (`Options::seal_lays_runs`: every key one
/// value inline), and a record at a time otherwise (values past
/// `Options::inline_bytes`): one tail after the records, the same fsyncs and
/// the same seams, whichever way the records came.
fn sy_hashed_as(step: SyHashed, laid: bool) {
    let tag = format!("{step:?}-{}", if laid { "laid" } else { "records" }).to_lowercase();
    let d = scratch(&format!("dur-sy-hashed-{tag}"));
    let base = match step {
        #[cfg(feature = "cipher")]
        SyHashed::Envelope => under_cipher(),
        _ => base(),
    };
    // Above both batches together, so the seal below is the only one: a
    // commit past it seals as well, and the failure armed for the next
    // seal's fsync was taken by whichever reached it first, or by none.
    // On the directory's failure a run of ordered ingest follows the
    // hashed table, its temp name made before the failed fsync and owed
    // its barrier after it; the hashed table's writes are puts, which no
    // run takes, and the run's file is its own (`run_spare` off).
    let dir_step = step == SyHashed::Dir;
    let opts = Options {
        // Every seal builds the copy a lay reads from (`Db::seal_lay_runs`).
        seal_snapshot_far: laid,
        direct_ingest: dir_step,
        run_spare: false,
        sync: SyncPolicy::EveryN(1_000_000),
        seal_bytes: 8 << 20,
        l0_trigger: 1000,
        ..base
    };
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    assert_eq!(
        db.stats().one.is_some(),
        opts.one_file,
        "premise: the store is kept in one file exactly where its options say"
    );
    assert!(
        opts.seal_lays_runs && opts.inline_bytes < 300,
        "the engine's defaults"
    );
    let value = "v".repeat(if laid { 200 } else { 300 });
    // Appends, one value a key, which a lay takes, high to low: where the
    // directory case lets runs form, the first opens one that the next
    // closes, a piece of one key sealed and landed below, and the rest go
    // to the hashed table, which no run takes.
    let put = |db: &mut Db, model: &mut SsModel, k: u32| {
        db.append(&ss_key(k), value.as_bytes());
        model.insert(ss_key(k), vec![value.as_bytes().to_vec()]);
    };
    for k in (0..3000).rev() {
        put(&mut db, &mut model, k);
    }
    db.commit().unwrap();
    db.sync().unwrap();
    db.settle().unwrap();
    let before = seg_names(&d);
    let levels = db.levels();
    let guards = db.dir_guards();
    for k in (10_000..12_000).rev() {
        put(&mut db, &mut model, k);
    }
    db.commit().unwrap();
    assert_eq!(
        (db.levels(), db.in_flight().0),
        (levels, false),
        "{tag}: premise: nothing sealed since the settle before the seal the failure is armed for"
    );
    match step {
        SyHashed::Landing => db.fail_next_landing(),
        SyHashed::Dir => db.fail_next_seal_dir_sync(),
        SyHashed::Data | SyHashed::Envelope => db.fail_next_seal_sync(),
    }
    if dir_step {
        db.hold_readable_landing(true);
    }
    let laid_before = db.seal_waits().seal_laid;
    db.seal().unwrap();
    // Keys above every one, appended: the run after the hashed table, its
    // values short enough for a run to take whatever the table's were.
    let mut next = 50_000u32;
    let run_value = "r".repeat(100);
    if dir_step {
        for _ in 0..200 {
            ss_put(&mut db, &mut model, &ss_key(next), &run_value);
            next += 1;
        }
        db.commit().unwrap();
        assert!(
            std::fs::read_dir(&d).unwrap().any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("direct-")),
            "{tag}: premise: a run's temp name stands before the seal's directory fsync"
        );
        db.hold_readable_landing(false);
    }
    wait_for("the failed seal's stop", || {
        db.seals_wedged() && !db.in_flight().0
    });
    assert!(!db.seal_sync_fault_pending(), "{tag}: the case was reached");
    assert_eq!(
        db.seal_waits().seal_laid > laid_before,
        laid,
        "{tag}: premise: the failed seal's pieces were laid {}",
        if laid {
            "a batch at a time"
        } else {
            "a record at a time"
        }
    );
    // The commit that answers the segment work's error, and every call
    // after it: a batch staged after the failure is refused whole.
    let cause = match step {
        SyHashed::Landing => "a test failed this landing",
        SyHashed::Dir => "a test failed this seal's directory fsync",
        SyHashed::Data | SyHashed::Envelope => "a test failed this seal's fsync",
    };
    ss_wedged(
        Err(ss_commit_answer(&mut db)),
        cause,
        &format!("{tag}: the commit after the failure"),
    );
    let mut refused = model.clone();
    for _ in 0..500 {
        ss_put(&mut db, &mut refused, &ss_key(next), &run_value);
        next += 1;
    }
    ss_wedged(db.commit(), cause, &format!("{tag}: a batch after it"));
    ss_wedged(
        db.sync(),
        cause,
        &format!("{tag}: the sync after the failure"),
    );
    assert_eq!(
        db.dir_guards(),
        guards,
        "{tag}: a refused sync guarded a name it promises nothing of"
    );
    ss_wedged(
        db.commit(),
        cause,
        &format!("{tag}: a commit after the sync"),
    );
    ss_wedged(db.sync(), cause, &format!("{tag}: the sync after that"));
    ss_wedged(db.settle(), cause, &format!("{tag}: a settle"));
    let flushed = db.flush();
    ss_check(&db, &model, &format!("{tag}: after the failure"));
    drop(db);
    ss_wedged(flushed, cause, &format!("{tag}: the flush"));
    // The power cut: the failed seal's segments gone, whose names or
    // bytes no fsync that returned covered, and on the directory's failure
    // the temp name of the run that followed the hashed table, which no
    // barrier that returned covered either. Under a cipher the files are
    // envelopes, and the store is reopened as the close left it.
    if step != SyHashed::Envelope {
        for n in seg_names(&d) {
            if !before.contains(&n) {
                let _ = std::fs::remove_file(d.join(&n));
            }
        }
    }
    let mut written = model.clone();
    if step == SyHashed::Dir {
        let mut cut = 0;
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if name.starts_with("direct-") {
                std::fs::remove_file(&p).unwrap();
                cut += 1;
            }
        }
        assert!(cut > 0, "{tag}: no run's temp name stood");
        written.retain(|k, _| k.as_slice() < ss_key(50_000).as_slice());
    }
    let db = Db::open(&d, opts).expect("the store opens after the power cut");
    ss_check(
        &db,
        &written,
        &format!("{tag}: reopened after the power cut"),
    );
    for k in 50_000..next {
        if !written.contains_key(&ss_key(k)) {
            assert!(
                read_vec(&db, &ss_key(k)).is_empty(),
                "{tag}: {k}, refused or lost with the run's name, reads after the reopen"
            );
        }
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_hashed_seal_failed_at_its_landing_is_kept_by_every_sync_after_it() {
    sy_hashed(SyHashed::Landing);
}

#[test]
fn a_hashed_seal_failed_at_its_directory_fsync_is_kept_by_every_sync_after_it() {
    sy_hashed(SyHashed::Dir);
}

#[test]
fn a_hashed_seal_failed_at_its_data_fsync_is_kept_by_every_sync_after_it() {
    sy_hashed(SyHashed::Data);
}

#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_hashed_seal_failed_at_its_envelope_is_kept_by_every_sync_after_it() {
    sy_hashed(SyHashed::Envelope);
}

/// The steps of a run's close.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SyRun {
    /// The seal's fsync of the run's file (`Db::seal`).
    Data,
    /// The presync of the run's records at a flush, on the writer.
    Presync,
    /// The readable landing's open of the run's segment.
    Landing,
}

/// A run of ordered ingest under `EveryN`, every commit of it unsynced,
/// closed into a seal that fails at `step`. A failed sync of the run's file
/// -- the seal's fsync, the presync -- may have dropped records of commits
/// no sync covered, and the sync after it, which syncs the run through the
/// writer's own handle on its file, hears of it and keeps it: it answers
/// the failure, and every commit, sync and flush after it does, and a power
/// cut that loses the pages the failed sync covered leaves a store that
/// opens. A landing that failed lost nothing of the file, and is kept all
/// the same (`Db::lost`): the sync answers it, a batch after it is refused
/// whole, and the reopen recovers the run from its temp name.
fn sy_run(step: SyRun) {
    let tag = format!("{step:?}").to_lowercase();
    let d = scratch(&format!("dur-sy-run-{tag}"));
    let opts = Options {
        sync: SyncPolicy::EveryN(1_000_000),
        segment: SegmentOptions {
            write_piece: 4096,
            ..Default::default()
        },
        ..base()
    };
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    assert_eq!(
        db.stats().one.is_some(),
        opts.one_file,
        "premise: the store is kept in one file exactly where its options say"
    );
    for k in 0..3000u32 {
        ss_put(&mut db, &mut model, &ss_key(k), "r");
        if k % 300 == 299 {
            db.commit().unwrap();
        }
    }
    let ino = run_ino(&db, &d);
    let upto = std::fs::metadata(d.join(run_tmp_name(&db, &d)))
        .unwrap()
        .len();
    assert!(
        upto >= 16 * 4096,
        "{tag}: premise: the run's records are on its file"
    );
    match step {
        SyRun::Data => {
            // The writer held between the hand-off and its note of the run
            // as loose until the seal's thread has failed the file's sync:
            // a handle on the file opened at the note would be opened after
            // the failure and hear nothing of it.
            db.fail_next_seal_sync();
            db.hold_loose_note(true);
            let h = db.reader().unwrap();
            let lifter = std::thread::spawn(move || {
                wait_for("the seal never failed", || h.seal_queue_stopped());
                h.hold_loose_note(false);
            });
            db.seal().unwrap();
            lifter.join().unwrap();
            wait_for("the failed seal's stop", || {
                db.seals_wedged() && !db.in_flight().0
            });
        }
        SyRun::Landing => {
            db.fail_next_landing();
            db.seal().unwrap();
            wait_for("the failed seal's stop", || {
                db.seals_wedged() && !db.in_flight().0
            });
        }
        SyRun::Presync => {
            db.fail_next_presync();
            match db.flush() {
                Ok(()) => panic!("{tag}: the flush answered Ok over its records' failed sync"),
                Err(e) => assert!(
                    e.to_string()
                        .contains("the records' sync failed (injected)"),
                    "{tag}: the flush answers the records' failed sync: {e}"
                ),
            }
            // The run's seal waits at the front for the writer's word,
            // which the stopped queue never gives, and stays in flight
            // (`SealJob::awaits_writer`).
            assert!(db.seals_wedged(), "{tag}: the queue stopped");
        }
    }
    assert!(!db.seal_sync_fault_pending(), "{tag}: the case was reached");
    let sync = db.sync();
    if step == SyRun::Landing {
        let cause = "a test failed this landing";
        ss_wedged(sync, cause, &format!("{tag}: the sync after the failure"));
        let mut refused = model.clone();
        for k in 5000..5100u32 {
            ss_put(&mut db, &mut refused, &ss_key(k), "after");
        }
        ss_wedged(
            db.commit(),
            cause,
            &format!("{tag}: a commit after the sync"),
        );
        ss_wedged(db.sync(), cause, &format!("{tag}: the sync after that"));
        ss_wedged(db.flush(), cause, &format!("{tag}: a flush"));
        ss_check(&db, &model, &format!("{tag}: after the failure"));
        drop(db);
        let db = Db::open(&d, opts).expect("the store opens");
        ss_check(&db, &model, &format!("{tag}: reopened"));
        for k in 5000..5100u32 {
            assert!(
                read_vec(&db, &ss_key(k)).is_empty(),
                "{tag}: {k}, refused after the failure, reads after the reopen"
            );
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        return;
    }
    sy_lost(sync, &format!("{tag}: the sync after the failure"));
    db.append(&ss_key(9000), b"x");
    sy_lost(db.commit(), &format!("{tag}: a commit after it"));
    sy_lost(db.sync(), &format!("{tag}: a second sync"));
    sy_lost(db.flush(), &format!("{tag}: a flush"));
    for k in [0u32, 1499, 2999] {
        assert_eq!(
            read_vec(&db, &ss_key(k)),
            vec![b"r".to_vec()],
            "{tag}: reads go on"
        );
    }
    drop(db);
    let cut = d.with_extension("powercut");
    let hit = ss_copy_with_lost_pages(&d, &cut, ino, 8192, upto);
    assert!(hit > 0, "{tag}: the run's file is in the store");
    let db = Db::open(&cut, opts)
        .unwrap_or_else(|e| panic!("{tag}: the store refused to open after a power cut: {e}"));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&cut);
}

#[test]
fn a_sync_after_a_loose_runs_seal_failed_to_sync_its_file_answers_it() {
    sy_run(SyRun::Data);
}

#[test]
fn a_sync_after_a_loose_runs_presync_failed_answers_it() {
    sy_run(SyRun::Presync);
}

#[test]
fn a_sync_after_a_loose_runs_landing_failed_answers_it() {
    sy_run(SyRun::Landing);
}

/// A run of ordered ingest that closes with a commit no sync reached is
/// said in the log before its next frame: in the header of a file that
/// holds none, and in the next file's otherwise. Where the step is refused
/// it is owed, whoever closed the run: the next call that commits anything
/// answers the failure and drops its batch, and the step is made again
/// behind it, a second refusal the call's after that. No frame goes past
/// the run before the log says so: with the run's file lost, as a power cut
/// may lose it, the open ends the history before the run.
#[test]
fn a_loose_run_the_log_cannot_say_yet_is_answered_once_and_said() {
    type Answer = fn(&mut Db) -> supdb::Result<()>;
    let answers: [(&str, Answer); 4] = [
        ("commit", |db| db.commit()),
        ("sync", |db| db.sync()),
        ("flush", |db| db.flush()),
        ("rollback", |db| db.rollback()),
    ];
    for (n, (name, answer)) in answers.into_iter().enumerate() {
        for (frames, by_commit) in [(true, false), (true, true), (false, false)] {
            let what = format!("{name}, frames {frames}, by_commit {by_commit}");
            let d = scratch(&format!("dur-loose-unsaid-{n}-{frames}-{by_commit}"));
            let opts = Options {
                sync: SyncPolicy::EveryN(1000),
                seal_bytes: 64 << 10,
                recycle_wal: false,
                ..common::files(base())
            };
            let mut db = Db::create(&d, opts.clone()).unwrap();
            // Falling keys go to the log; the table sealed, an append above
            // them begins a run.
            if frames {
                for k in ["b", "a"] {
                    db.append(k.as_bytes(), b"logged");
                }
                db.commit().unwrap();
                db.sync().unwrap();
                db.seal().unwrap();
                // Landed, so that what is held below is the run alone.
                db.settle().unwrap();
            }
            db.append(b"m", b"run");
            db.commit().unwrap();
            assert_eq!(db.runs_unsynced(), (Some(true), 0), "{what}: premise");
            let run = std::fs::read_dir(&d)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p.to_string_lossy().contains("direct"))
                .expect("premise: the run's file");
            db.hold_seal_landing(true);
            // Refused: a directory under the next file's name, or the write
            // of the live file's header.
            let (log, _, _) = db.wal_durable();
            let id: u64 = log
                .to_string_lossy()
                .rsplit('-')
                .next()
                .unwrap()
                .parse()
                .unwrap();
            let next = d.join(format!("wal-{:08}", id + 1));
            if frames {
                std::fs::create_dir(&next).unwrap();
            } else {
                db.fail_next_wal_write(0);
            }
            if by_commit {
                // Past the table's bytes, in values a run holds.
                for i in 0..1000 {
                    db.append(format!("n{i:04}").as_bytes(), &[b'x'; 128]);
                }
                db.commit().expect("the batch is committed");
            } else {
                db.seal().expect("the table is sealed");
            }
            assert_eq!(db.runs_unsynced(), (None, 1), "{what}: premise: closed");
            let refused = |r: supdb::Result<()>, at: &str| {
                let e = r.expect_err(&format!("{what}: {at}"));
                assert!(!e.to_string().contains(KEPT), "{what}: {at}: {e}");
            };
            // The seal's refusal, and that of the step made behind it.
            if !frames {
                db.fail_next_wal_write(0);
            }
            db.append(b"c", b"dropped-1");
            refused(answer(&mut db), "the first");
            if frames {
                std::fs::remove_dir(&next).unwrap();
            }
            db.append(b"c", b"dropped-2");
            refused(answer(&mut db), "the second");
            // Below the run's keys, so that they go to the log.
            for i in 0..2 {
                db.append(b"c", format!("after-{i}").as_bytes());
                db.commit().unwrap_or_else(|e| panic!("{what}: {e}"));
            }
            let after = vec![b"after-0".to_vec(), b"after-1".to_vec()];
            assert_eq!(read_vec(&db, b"c"), after, "{what}");
            // The run's file lost and the log's kept.
            db.crash();
            std::fs::remove_file(&run).unwrap();
            let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{what}: {e}"));
            let logged = usize::from(frames);
            assert_eq!(read_vec(&db, b"a").len(), logged, "{what}");
            assert!(read_vec(&db, b"m").is_empty(), "{what}");
            assert!(read_vec(&db, b"c").is_empty(), "{what}: past the run");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// The same where what is refused is the write of the batches the log
/// holds (`SyncPolicy::Explicit`): put back, they stay held and are written
/// by the step made again; a write that could not be cut back off the file
/// is kept.
#[test]
fn a_loose_run_behind_a_refused_spill_is_owed_and_behind_a_stray_one_kept() {
    for stray in [false, true] {
        let what = format!("stray {stray}");
        let d = scratch(&format!("dur-loose-spill-{stray}"));
        let opts = Options {
            sync: SyncPolicy::Explicit,
            ..common::files(base())
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.hold_seal_landing(true);
        for k in ["b", "a"] {
            db.append(k.as_bytes(), b"held");
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.append(b"m", b"run");
        db.commit().unwrap();
        assert_eq!(db.runs_unsynced(), (Some(true), 0), "{what}: premise");
        let held = db.wal_held().held;
        assert!(held > 0, "{what}: premise: batches in the process");
        db.fail_next_wal_write(if stray { 10 } else { 0 });
        if stray {
            db.fail_next_wal_cut();
        }
        db.seal().expect("the table is sealed");
        assert!(!db.fail_no_wal_write(), "{what}: premise: the write failed");
        db.append(b"c", b"dropped");
        let e = db.commit().expect_err(&what);
        assert_eq!(e.to_string().contains(KEPT), stray, "{what}: {e}");
        db.append(b"c", b"after");
        if stray {
            kept(db.commit(), &what);
            kept(db.sync(), &what);
        } else {
            assert_eq!(db.wal_held().held, 0, "{what}: written by the step");
            db.commit().unwrap();
            db.sync().unwrap();
        }
        db.crash();
        let db = Db::open(&d, opts).unwrap();
        let after: &[&[u8]] = if stray { &[] } else { &[b"after"] };
        assert_eq!(read_vec(&db, b"c"), after, "{what}");
        if !stray {
            assert_eq!(read_vec(&db, b"a"), [b"held"], "{what}");
            assert_eq!(read_vec(&db, b"m"), [b"run"], "{what}");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A synced run's drain answered once its segment is written, and the
/// directory's fsync of the run's names, which the segment work makes
/// behind the answer, fails: the queue stops with that failure as
/// its cause, and it is kept (`Db::lost`): every commit, `sync`, `flush`
/// and `settle` answers it in its own words, a `sync` whose every commit
/// was synced before the run closed among them, and the reopen holds
/// every commit acknowledged before it.
#[test]
fn a_sync_after_an_answered_seals_directory_fsync_failed_answers_it() {
    let d = scratch("dur-sy-dirowed");
    let opts = base();
    assert!(opts.close_readable_inline && opts.drain_answers_readable);
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    assert_eq!(
        db.stats().one.is_some(),
        opts.one_file,
        "premise: the store is kept in one file exactly where its options say"
    );
    for k in 0..3000u32 {
        ss_put(&mut db, &mut model, &ss_key(k), "r");
        if k % 300 == 299 {
            db.commit().unwrap();
        }
    }
    // The loop leaves the seal to the flush's ask (`SealJob::early_hint`),
    // so the directory's fsync comes after the answer.
    db.hold_seal_sync(true);
    let _release = db.release_seal_after(std::time::Duration::from_secs(30));
    db.fail_next_seal_dir_sync();
    db.flush().unwrap();
    assert_eq!(
        db.seal_waits().drains_early,
        1,
        "the drain was answered early"
    );
    db.hold_seal_sync(false);
    wait_for("the failed seal's stop", || {
        db.seals_wedged() && !db.in_flight().0
    });
    assert!(!db.seal_sync_fault_pending(), "the case was reached");
    let cause = "a test failed this seal's directory fsync";
    ss_wedged(Err(ss_commit_answer(&mut db)), cause, "a commit");
    ss_wedged(db.sync(), cause, "the sync after the failure");
    ss_wedged(db.flush(), cause, "a flush after the failure");
    ss_wedged(db.settle(), cause, "a settle after the failure");
    ss_wedged(db.sync(), cause, "a sync after those");
    ss_wedged(db.commit(), cause, "a commit after those");
    ss_check(&db, &model, "after the failure");
    drop(db);
    let db = Db::open(&d, opts).expect("the store opens");
    ss_check(&db, &model, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The other way: the writer's barrier fails and is guarded, and the
/// segment work's next fsync of the directory -- a seal's landing -- hears
/// of it through its own handle, since the seal's names may be what the
/// failed fsync lost: the seal fails and the queue stops, no manifest names
/// its segment, and the log that holds its commits stays.
#[test]
fn a_seal_whose_landing_follows_a_failed_barrier_of_the_writers_is_named_by_no_manifest() {
    let d = scratch("dur-sy-barrier-then-seal");
    let opts = Options {
        direct_ingest: false,
        sync: SyncPolicy::EveryN(1_000_000),
        seal_bytes: 1 << 20,
        l0_trigger: 1000,
        ..base()
    };
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    assert_eq!(
        db.stats().one.is_some(),
        opts.one_file,
        "premise: the store is kept in one file exactly where its options say"
    );
    let value = "v".repeat(200);
    for k in 0..3000 {
        ss_put(&mut db, &mut model, &ss_key(k), &value);
    }
    db.commit().unwrap();
    // A rotation, its new name owed a barrier, then the barrier failed and
    // guarded.
    db.seal().unwrap();
    db.settle().unwrap();
    let before = seg_names(&d);
    let guards = db.dir_guards();
    for k in 10_000..12_000 {
        ss_put(&mut db, &mut model, &ss_key(k), &value);
    }
    db.commit().unwrap();
    // The seal's segments made and its landing held, so the writer's
    // barrier fails before the landing's fsync of the directory.
    db.hold_readable_landing(true);
    db.fail_next_dir_barrier();
    db.seal().unwrap();
    sy_ok(db.sync(), "the sync whose barrier failed and was guarded");
    assert!(
        db.dir_guards() > guards,
        "the barrier failed and guarded its names"
    );
    db.hold_readable_landing(false);
    wait_for("the seal's end", || !db.in_flight().0);
    assert!(
        db.seals_wedged(),
        "a seal landed after the writer's failed barrier, through a handle that heard nothing"
    );
    let flushed = db.flush();
    ss_check(&db, &model, "after the failure");
    drop(db);
    // Named by no slot, and the log stays.
    let (_, covered, names) = ss_newest(&d).expect("a manifest");
    for n in seg_names(&d) {
        if !before.contains(&n) {
            assert!(
                !names.iter().any(|(m, _)| *m == n),
                "a slot names {n}, a segment landed after the failed barrier: {names:?}"
            );
            assert!(
                covered < ss_end_seq(&n),
                "a slot covers sequence {covered}, past {n}'s writes"
            );
            let _ = std::fs::remove_file(d.join(&n));
        }
    }
    kept_for(
        flushed,
        "a seal failed to make its segments durable: a sync of this directory failed \
         through another description",
        "the flush",
    );
    let db = Db::open(&d, opts).expect("the store opens after the power cut");
    ss_check(&db, &model, "reopened after the power cut");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A seal whose fsync failed lands in no slot, and the close (the drop,
/// which `Db::close` also ends in) writes none naming its segment, since
/// that slot's covered sequence would skip the log frames that are the
/// commits' only durable copy. With the segment work on its own thread the
/// failure may be landed before the close or joined by it; `inline` runs
/// the segment work on the writer's thread, where nothing lands it but the
/// close's own join (`Maint::stop`).
fn ss_unsynced_close(tag: &str, inline: bool) {
    let d = scratch(&format!("dur-ss-unsynced-close-{tag}"));
    let opts = Options {
        seal_bytes: 1 << 20,
        publish_in_background: !inline,
        // A store of files: the test harms the segment's own.
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // High to low, so the seal is the memtable's and the log holds them.
    let mut model = SsModel::new();
    for k in (0..3000u32).rev() {
        ss_put(&mut db, &mut model, &ss_key(k), "v");
    }
    db.commit().unwrap();
    // The seal held with its segment in place, the fsync not paid.
    db.hold_seal_sync(true);
    db.seal().unwrap();
    wait_for("the seal before its fsync", || {
        db.seals_at_landing_hold() > 0
    });
    let pieces = seg_names(&d);
    assert_eq!(pieces.len(), 1, "{tag}: the seal's piece: {pieces:?}");
    let piece = pieces[0].clone();
    if inline {
        db.commit().unwrap();
    }
    assert!(
        ss_newest(&d).is_none_or(|(_, _, n)| n.is_empty()),
        "{tag}: a slot names a segment not synced"
    );
    // The fsync the hold keeps from starting fails once the drop lifts the
    // hold, and the close writes its slot after.
    db.fail_next_seal_sync();
    drop(db);
    let names = ss_names(&d);
    assert!(
        !names.contains(&piece),
        "{tag}: a slot names a segment whose fsync failed: {names:?}"
    );
    // The power cut: the segment's writeback failed, and its bytes on the
    // device are whatever the failure left.
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(d.join(&piece))
            .unwrap();
        f.write_all_at(&[0u8; 4096], 8192).unwrap();
    }
    let db = Db::open(&d, opts)
        .unwrap_or_else(|e| panic!("{tag}: the store refused its acknowledged commits: {e}"));
    ss_check(&db, &model, &format!("{tag}: reopened after a power cut"));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_seal_whose_fsync_failed_is_not_named_durable_by_the_close() {
    ss_unsynced_close("thread", false);
    ss_unsynced_close("inline", true);
}

/// A run's commit whose sync fails and is kept (`Db::lost`) -- the run's
/// fdatasync, or under a cipher the log's, which is the run's durability
/// there -- then a write the run cannot take: the run closes into a seal
/// that refuses to finish the file and stops the queue. Nothing panics,
/// every call that answers the caller says the device's error, reads go
/// on, and the batch whose commit failed is read by nothing in this life:
/// not a handle, not one under `Isolation::Dirty`, not the writer, while
/// the run stands and once it has closed, whose frozen table is read to
/// its end. The first version left the batch in the table under the
/// run's count, hidden by the mark alone, and the close froze it into
/// every handle's reads. A reopen after a kill reads every commit
/// acknowledged before the failure, and of the failed batch what the
/// device holds, whole or not at all: this fixture's kill keeps the
/// files as written, so in the clear the run's file holds it whole.
fn ss_run_lost(tag: &str, opts: Options, cipher: bool) {
    let d = scratch(&format!("dur-ss-runlost-{tag}"));
    let crash = scratch(&format!("dur-ss-runlost-{tag}-crash"));
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..900u32 {
        ss_put(&mut db, &mut model, &ss_key(k + 100_000), "r");
        if k % 300 == 299 {
            db.commit().unwrap();
        }
    }
    assert!(db.run_synced_bytes().is_some(), "{tag}: premise, a run");
    if cipher {
        db.fail_next_wal_sync();
    } else {
        db.fail_next_run_sync();
    }
    // The batch whose sync fails, kept out of the model: on the file
    // behind its marker, and read by nothing.
    let mut failed = SsModel::new();
    for k in 900..1200u32 {
        ss_put(&mut db, &mut failed, &ss_key(k + 100_000), "r");
    }
    let device = "injected";
    match db.commit() {
        Ok(()) => panic!("{tag}: the commit answered Ok over its failed sync"),
        Err(e) => assert!(
            e.to_string().contains(device),
            "{tag}: the device's error: {e}"
        ),
    }
    let h = db.reader().unwrap();
    let dirty = db.reader().unwrap();
    dirty.set_isolation(supdb::Isolation::Dirty);
    let unread = |db: &Db, state: &str| {
        for (who, r) in [
            ("the writer", &**db),
            ("a handle", &h),
            ("a Dirty handle", &dirty),
        ] {
            ss_check(r, &model, &format!("{tag}: {who}, {state}"));
            for k in failed.keys() {
                assert!(
                    read_vec(r, k).is_empty(),
                    "{tag}: {who}, {state}, reads {} of the batch whose commit failed",
                    String::from_utf8_lossy(k)
                );
            }
        }
    };
    assert!(
        db.run_synced_bytes().is_some(),
        "{tag}: premise, the run stands"
    );
    unread(&db, "with the run standing");
    // Below the run's keys: the run closes.
    db.append(&ss_key(7), b"low");
    assert!(db.run_synced_bytes().is_none(), "{tag}: the run closed");
    for (what, r) in [
        ("a commit", db.commit()),
        ("a sync", db.sync()),
        ("a flush", db.flush()),
        ("a seal", db.seal()),
    ] {
        match r {
            Ok(()) => panic!("{tag}: {what} after the failed sync answered Ok"),
            Err(e) => assert!(
                e.to_string().contains(device),
                "{tag}: {what} answers with the device's error: {e}"
            ),
        }
    }
    unread(&db, "once the run closed");
    drop((h, dirty));
    copy_live(&db, &d, &crash);
    drop(db);
    let db = Db::open(&crash, opts).expect("the store opens after a kill");
    // The device's answer for the failed batch, whole or not at all. In
    // the clear the kill kept the run's file as it was written, the batch
    // behind its marker.
    let held = !read_vec(&db, failed.keys().next().unwrap()).is_empty();
    assert!(held || cipher, "{tag}: reopened, the file held the batch");
    if held {
        model.extend(failed);
    }
    ss_check(&db, &model, &format!("{tag}: reopened after a kill"));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_run_closed_after_its_kept_sync_failure_answers_the_device_and_reads_on() {
    ss_run_lost("clear", base(), false);
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_run_closed_after_its_kept_sync_failure_under_a_cipher_answers_the_device_and_reads_on() {
    ss_run_lost("cipher", under_cipher(), true);
}

/// A run's close that cannot be made -- the seal queue stopped by a seal
/// whose landing failed and the frozen tables full behind it, so the
/// run's table has nowhere to go -- leaves the run open. The tables fill
/// before the failure, behind seals held before they write (`Db::hold_seal_landing`):
/// a commit after it is refused (`Db::lost`), so none fills them after.
/// A write the run cannot take is dropped, and every call after it
/// answers the kept failure; with `seal_first`, `Db::seal` answers it
/// first and the run stays open. Nothing panics, every call that answers
/// says why, reads go on, and a reopen after a kill reads every commit
/// acknowledged before the failure.
fn ss_no_room_for_the_run(tag: &str, seal_first: bool) {
    let d = scratch(&format!("dur-ss-noroom-{tag}"));
    let crash = scratch(&format!("dur-ss-noroom-{tag}-crash"));
    let opts = Options {
        seal_bytes: 64 << 20,
        l0_trigger: 1000,
        ..base()
    };
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Three hashed tables sealed and held before they write: the frozen
    // list full. The first one's landing is the one to fail.
    db.hold_seal_landing(true);
    for t in 0..3u32 {
        for k in (0..100u32).rev() {
            ss_put(&mut db, &mut model, &ss_key(1000 * t + k), "h");
        }
        db.commit().unwrap();
        db.seal().unwrap();
    }
    assert_eq!(db.frozen_tables(), 3, "{tag}: the frozen list is full");
    // A run above every key, committed and acknowledged before the failure.
    for k in 0..300u32 {
        ss_put(&mut db, &mut model, &ss_key(100_000 + k), "r");
    }
    db.commit().unwrap();
    assert!(db.run_synced_bytes().is_some(), "{tag}: a run is open");
    db.fail_next_landing();
    db.hold_seal_landing(false);
    wait_for("the failed landing", || db.seals_wedged());
    let cause = "a test failed this landing";
    // The segment work stops the queue and then, its look done, leaves
    // its failure for the writer: answered by a commit with nothing
    // staged, and by every call after it.
    ss_wedged(
        Err(ss_commit_answer(&mut db)),
        cause,
        &format!("{tag}: the commit after the failure"),
    );
    assert_eq!(
        db.frozen_tables(),
        3,
        "{tag}: premise: the tables behind the failed landing stay frozen"
    );
    if seal_first {
        // Its close has nowhere to go: the seal answers, the run stays.
        ss_wedged(db.seal(), cause, &format!("{tag}: a seal of the run"));
        assert!(db.run_synced_bytes().is_some(), "{tag}: the run stays open");
    }
    // A write the run cannot take: dropped, and the failure answered.
    db.append(&ss_key(7), b"low");
    for (what, r) in [
        ("a commit", db.commit()),
        ("a sync", db.sync()),
        ("a flush", db.flush()),
        ("a settle", db.settle()),
    ] {
        ss_wedged(r, cause, &format!("{tag}: {what}"));
    }
    db.append(&ss_key(100_000 + 600), b"r");
    ss_wedged(
        db.commit(),
        cause,
        &format!("{tag}: a write the run would take"),
    );
    // Through a handle, which reads what was committed: the writer's own
    // reads see the write staged after the failure too.
    let h = db.reader().unwrap();
    ss_check(&h, &model, &format!("{tag}: after the failure"));
    drop(h);
    copy_live(&db, &d, &crash);
    drop(db);
    let db = Db::open(&crash, opts).expect("the store opens after a kill");
    ss_check(&db, &model, &format!("{tag}: reopened after a kill"));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_write_that_ends_a_run_whose_close_cannot_be_made_is_answered_and_panics_nothing() {
    ss_no_room_for_the_run("write", false);
}

#[test]
fn a_seal_of_a_run_whose_close_cannot_be_made_leaves_the_run_open() {
    ss_no_room_for_the_run("seal", true);
}

/// The frozen list full of seals held before their landing -- ordinary
/// backpressure, the queue alive -- and the segment work's own error
/// waiting for the writer, as a merge's failure leaves it: a write that
/// ends an ordered run waits for room as any close does, and is taken.
/// The error is the next commit's answer, once, and that commit commits
/// nothing, the write that ended the run dropped with its batch
/// (`Db::commit`); staged again, it commits, and the store goes on.
/// Nothing is kept as lost.
#[test]
fn a_write_that_ends_a_run_beside_a_segment_work_error_waits_for_room_and_is_taken() {
    let d = scratch("dur-ss-roomerr");
    let crash = scratch("dur-ss-roomerr-crash");
    let opts = Options {
        seal_bytes: 64 << 20,
        l0_trigger: 1000,
        ..base()
    };
    let cause = "a test's error of the segment work";
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    for t in 0..3u32 {
        for k in (0..100u32).rev() {
            ss_put(&mut db, &mut model, &ss_key(1000 * (t + 1) + k), "f");
        }
        db.commit().unwrap();
        db.seal().unwrap();
    }
    assert_eq!(
        db.frozen_tables(),
        3,
        "the frozen list is full, its seals held"
    );
    for k in 0..300u32 {
        ss_put(&mut db, &mut model, &ss_key(100_000 + k), "r");
    }
    db.commit().unwrap();
    assert!(db.run_synced_bytes().is_some(), "a run is open");
    db.put_segment_work_err(cause);
    // Let go once the writer, waiting for room, has met the error.
    let release = db.release_seal_landing_once_taken();
    db.append(&ss_key(7), b"low");
    assert!(
        release.join().unwrap(),
        "the writer, waiting for room, took the segment work's error"
    );
    assert!(!db.seals_wedged(), "no seal failed");
    assert!(db.run_synced_bytes().is_none(), "the run closed");
    assert_eq!(
        read_vec(&db, &ss_key(7)),
        vec![b"low".to_vec()],
        "the write that ended the run was taken"
    );
    match db.commit() {
        Ok(()) => panic!("the commit after the error answered Ok"),
        Err(e) => assert!(
            e.to_string().contains(cause),
            "the next commit answers the segment work's error: {e}"
        ),
    }
    assert!(
        read_vec(&db, &ss_key(7)).is_empty(),
        "the commit that answered the error committed nothing and staged nothing"
    );
    db.commit().expect("the commit after that answers Ok");
    assert!(read_vec(&db, &ss_key(7)).is_empty(), "and carried nothing");
    ss_put(&mut db, &mut model, &ss_key(7), "low");
    db.commit().expect("the write staged again commits");
    ss_put(&mut db, &mut model, &ss_key(8), "after");
    db.commit().expect("and the commits after it");
    db.sync().expect("a sync after it");
    db.flush().expect("a flush after it");
    let h = db.reader().unwrap();
    ss_check(&h, &model, "after the error");
    drop(h);
    copy_live(&db, &d, &crash);
    drop(db);
    let db = Db::open(&crash, opts).expect("the store opens after a kill");
    ss_check(&db, &model, "reopened after a kill");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A store whose `sync` handed its live table to a seal without a freeze
/// (`Options::adaptive_shape`), and whose seal queue then stopped: the next
/// write replaces the handed table first. With room in the frozen list the
/// table is frozen as any table is and the write staged, and its commit is
/// refused, as every call after the failure is (`Db::lost`); with none,
/// and none to come, the write is dropped, in no table, and every call
/// after it answers the failure until the store is reopened. The frozen
/// list is filled before the failure, behind seals held before they write
/// (`Db::hold_seal_landing`), since no commit after it fills it.
fn ss_handed_over_a_stopped_queue(tag: &str, full: bool) {
    let d = scratch(&format!("dur-ss-handed-{tag}"));
    let crash = scratch(&format!("dur-ss-handed-{tag}-crash"));
    let opts = Options {
        seal_bytes: 64 << 20,
        l0_trigger: 1000,
        adaptive_shape: true,
        ..base()
    };
    let cause = "a test failed this landing";
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    for t in 0..if full { 3u32 } else { 0 } {
        for k in (0..100u32).rev() {
            ss_put(&mut db, &mut model, &ss_key(1000 * (t + 1) + k), "f");
        }
        db.commit().unwrap();
        db.seal().unwrap();
    }
    assert_eq!(
        db.frozen_tables() == 3,
        full,
        "{tag}: the premise, the list full or not"
    );
    // A hashed table, below every key, synced and handed to a seal.
    for k in (0..50u32).rev() {
        ss_put(&mut db, &mut model, &ss_key(500 + k), "s");
    }
    db.commit().unwrap();
    db.sync().unwrap();
    assert!(db.table_handed(), "{tag}: the sync handed the live table");
    // The first landing fails: the frozen list's front, or the handed
    // table's own.
    db.fail_next_landing();
    db.hold_seal_landing(false);
    wait_for("the failed landing", || db.seals_wedged());
    assert!(
        db.table_handed(),
        "{tag}: no landing replaced the handed table"
    );
    if !full {
        // The failure taken by a commit first, so that the write below
        // meets the stopped queue and not the error left for the writer,
        // which a write that meets it drops as well.
        ss_wedged(
            Err(ss_commit_answer(&mut db)),
            cause,
            &format!("{tag}: the commit after the failure"),
        );
    }
    db.append(&ss_key(7), b"next");
    if full {
        // Dropped, not written into the handed table: not even the
        // writer's own reads, which honour no watermark, see it.
        assert!(
            read_vec(&db, &ss_key(7)).is_empty(),
            "{tag}: the dropped write is in no table"
        );
    } else {
        assert!(!db.table_handed(), "{tag}: the handed table was frozen");
    }
    for (what, r) in [
        ("a commit", db.commit()),
        ("a sync", db.sync()),
        ("a flush", db.flush()),
        ("a settle", db.settle()),
        ("a commit after", db.commit()),
    ] {
        ss_wedged(r, cause, &format!("{tag}: {what} after the write"));
    }
    let h = db.reader().unwrap();
    ss_check(&h, &model, &format!("{tag}: after the failure"));
    drop(h);
    copy_live(&db, &d, &crash);
    drop(db);
    let db = Db::open(&crash, opts).expect("the store opens after a kill");
    ss_check(&db, &model, &format!("{tag}: reopened after a kill"));
    assert!(
        read_vec(&db, &ss_key(7)).is_empty(),
        "{tag}: the write after the failure, refused"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_write_after_a_hand_off_over_a_stopped_queue_with_room_is_refused_by_its_commit() {
    ss_handed_over_a_stopped_queue("room", false);
}

#[test]
fn a_write_after_a_hand_off_over_a_stopped_queue_without_room_is_answered_until_reopen() {
    ss_handed_over_a_stopped_queue("full", true);
}

/// A run open, acknowledged, when a seal behind it fails and the queue
/// stops, with room in the frozen list: a write that ends the run is
/// staged and the run closes, its segment one more that never lands.
/// Inline the wait for room is the queue's own join, which answers the
/// stopped queue every time it is asked, so the close goes on where there
/// is room. The failure is kept (`Db::lost`): the write's commit is
/// refused, and every commit, `sync`, `flush` and `settle` after it, and a
/// reopen after a kill reads every commit acknowledged before the failure.
#[test]
fn a_write_that_ends_a_run_over_a_stopped_queue_with_room_is_refused_by_its_commit() {
    for background in [false, true] {
        let tag = if background { "background" } else { "inline" };
        let d = scratch(&format!("dur-ss-wedgeroom-{tag}"));
        let crash = scratch(&format!("dur-ss-wedgeroom-{tag}-crash"));
        let opts = Options {
            seal_bytes: 64 << 20,
            l0_trigger: 1000,
            publish_in_background: background,
            ..base()
        };
        let cause = "a test failed this landing";
        let mut model = SsModel::new();
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for k in (0..300u32).rev() {
            ss_put(&mut db, &mut model, &ss_key(k), "h");
        }
        db.commit().unwrap();
        // The hashed table's seal held before it writes, and a run opened
        // above it and acknowledged before the seal fails.
        db.hold_seal_landing(true);
        db.seal().unwrap();
        for k in 0..300u32 {
            ss_put(&mut db, &mut model, &ss_key(100_000 + k), "r");
        }
        db.commit()
            .unwrap_or_else(|e| panic!("{tag}: the commit of the run's batch: {e}"));
        assert!(db.run_synced_bytes().is_some(), "{tag}: a run is open");
        db.fail_next_landing();
        db.hold_seal_landing(false);
        if background {
            wait_for("the failed landing", || db.seals_wedged());
            ss_wedged(
                Err(ss_commit_answer(&mut db)),
                cause,
                &format!("{tag}: the commit after the failure"),
            );
        } else {
            ss_wedged(db.settle(), cause, &format!("{tag}: the settle meets it"));
        }
        assert!(db.seals_wedged(), "{tag}: the queue stopped");
        assert!(db.frozen_tables() < 3, "{tag}: the frozen list has room");
        assert!(db.run_synced_bytes().is_some(), "{tag}: the run is open");
        db.append(&ss_key(7), b"low");
        assert!(db.run_synced_bytes().is_none(), "{tag}: the run closed");
        ss_wedged(db.commit(), cause, &format!("{tag}: the write's commit"));
        let h = db.reader().unwrap();
        assert_eq!(
            read_vec(&h, &ss_key(7)),
            vec![b"h".to_vec()],
            "{tag}: the refused commit committed nothing, and the key reads as its \
             last commit left it"
        );
        drop(h);
        ss_put(&mut db, &mut model.clone(), &ss_key(8), "after");
        for (what, r) in [
            ("a commit after", db.commit()),
            ("a sync", db.sync()),
            ("a flush", db.flush()),
            ("a settle", db.settle()),
            ("the flush after", db.flush()),
        ] {
            ss_wedged(r, cause, &format!("{tag}: {what}"));
        }
        let h = db.reader().unwrap();
        ss_check(&h, &model, &format!("{tag}: after the failure"));
        drop(h);
        copy_live(&db, &d, &crash);
        drop(db);
        let db = Db::open(&crash, opts).expect("the store opens after a kill");
        ss_check(&db, &model, &format!("{tag}: reopened after a kill"));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&crash);
    }
}

/// A watchdog for a test whose writer would wait on a seal or a merge the
/// test holds: past `secs` it lifts the holds from a handle, so the
/// writer's call returns and the test fails at its own assertion rather
/// than hanging. `done` ends it.
struct SsWatchdog {
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SsWatchdog {
    fn new(db: &Db, secs: u64) -> SsWatchdog {
        let h = db.reader().unwrap();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let d = done.clone();
        let thread = std::thread::spawn(move || {
            let t = std::time::Instant::now();
            while !d.load(std::sync::atomic::Ordering::Acquire) {
                if t.elapsed() > std::time::Duration::from_secs(secs) {
                    h.lift_landing_holds_from_handle();
                    return;
                }
                // Kept (tests/data/sleeps.txt): a watchdog: wall time past its
                // bound is its quantity, lifting the holds so a stuck writer
                // returns to fail at its own assertion.
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });
        SsWatchdog {
            done,
            thread: Some(thread),
        }
    }

    fn end(mut self) {
        self.done.store(true, std::sync::atomic::Ordering::Release);
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
    }
}

/// A run's close whose presync fails on the writer while its seal has not
/// yet been published -- the seal thread held before its finish
/// (`Db::hold_seal_landing`) -- stops the queue on the writer's side, and
/// the segment work holds every manifest from there as it does for a
/// failure it met itself: the merge in flight finishes and is held, the
/// newest slot is the one that stood at the failure, and the close writes
/// none after it.
#[test]
fn a_presync_that_fails_before_its_seals_publish_stops_every_manifest() {
    let d = scratch("dur-ss-presync-early");
    let mut model = SsModel::new();
    // The records' presync is the close on the seal thread's, where a run
    // is not closed readable on the writer (`Options::close_readable_inline`).
    let base = Options {
        close_readable_inline: false,
        ..base()
    };
    let (mut db, opts) =
        ss_store_with_a_merge_due(&d, base, &mut model, |db| db.hold_merge_landing(true));
    wait_for("the merge at its landing hold", || {
        db.merge_waits_at_landing()
    });
    // An ordered run above every key the store holds.
    for k in 500_000..503_000u32 {
        ss_put(&mut db, &mut model, &ss_key(k), "run");
        if k % 300 == 299 {
            db.commit().unwrap();
        }
    }
    assert!(db.run_synced_bytes().is_some(), "premise: a run is open");
    let (seq, covered, names) = ss_newest(&d).expect("a manifest");
    db.hold_seal_landing(true);
    db.fail_next_presync();
    let cause = "the records' sync failed (injected)";
    // A flush that waited for the held seal would wait for good.
    let watchdog = SsWatchdog::new(&db, 60);
    let flushed = db.flush();
    watchdog.end();
    match flushed {
        Ok(()) => panic!("the flush answered Ok over its records' failed sync"),
        Err(e) => assert!(
            e.to_string().contains(cause),
            "the flush answers the records' failed sync: {e}"
        ),
    }
    assert!(db.seals_wedged(), "premise: the presync stopped the queue");
    let held = db.seal_waits().held_landings;
    db.hold_merge_landing(false);
    // Held at every look of the segment work, or landed with a slot.
    wait_for("the merge's hold or its slot", || {
        db.seal_waits().held_landings > held + 1 || ss_newest(&d).is_some_and(|(s, _, _)| s != seq)
    });
    let now = ss_newest(&d).expect("a manifest");
    assert_eq!(
        (now.0, now.1),
        (seq, covered),
        "a manifest was written after the seal queue stopped: {:?} against {names:?}",
        now.2
    );
    assert!(
        db.in_flight().1,
        "the merge landed after the seal queue stopped"
    );
    db.hold_seal_landing(false);
    ss_check(&db, &model, "after the failure");
    let sync_ans = db.sync();
    let answers = [
        ("a flush after the failure", db.flush()),
        ("a settle after the failure", db.settle()),
    ];
    drop(db);
    let now = ss_newest(&d).expect("a manifest");
    assert_eq!(
        (now.0, now.1, &now.2),
        (seq, covered, &names),
        "the close wrote a manifest after the seal queue stopped"
    );
    let db = Db::open(&d, opts).expect("the store opens");
    ss_check(&db, &model, "reopened");
    drop(db);
    ss_wedged(sync_ans, cause, "a sync after the failure");
    for (what, r) in answers {
        ss_wedged(r, cause, what);
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The same with the segment work inline (`Options::publish_in_background`
/// off), where the writer lands the merge a flush scheduled
/// (`Options::flush_schedules`) at its next commit: a run's presync that
/// fails on the writer stops the queue before the run's seal has landed
/// even readable, and is kept (`Db::lost`): the commit after the merge has
/// finished is refused before it looks at anything, so nothing lands it --
/// the slot stands where it stood at the failure, the merge stays in
/// flight, and the close writes no slot after it.
#[test]
fn a_presync_that_fails_before_its_seals_publish_stops_every_manifest_inline() {
    let d = scratch("dur-ss-presync-early-inline");
    let opts = Options {
        publish_in_background: false,
        close_readable_inline: false,
        partition_on_flush: false,
        flush_schedules: true,
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 20),
        l0_trigger: 1000,
        ..base()
    };
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..400_000 {
        ss_put(&mut db, &mut model, &ss_key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "premise: one partition over every key");
    // A piece over keys the partition holds, which a flush cannot promote:
    // the flush schedules a merge of the range and leaves it in flight,
    // held before its landing.
    for i in 0..10 {
        ss_put(&mut db, &mut model, &ss_key(1000 + i), "a");
        ss_put(&mut db, &mut model, &ss_between(1000, i), "a");
    }
    db.commit().unwrap();
    db.hold_merge_landing(true);
    db.flush().unwrap();
    assert!(
        db.in_flight().1,
        "premise: the flush left a merge in flight"
    );
    wait_for("the merge at its landing hold", || {
        db.merge_waits_at_landing()
    });
    // An ordered run above every key the store holds.
    for k in 500_000..503_000u32 {
        ss_put(&mut db, &mut model, &ss_key(k), "run");
        if k % 300 == 299 {
            db.commit().unwrap();
        }
    }
    assert!(db.run_synced_bytes().is_some(), "premise: a run is open");
    let (seq, covered, names) = ss_newest(&d).expect("a manifest");
    db.fail_next_presync();
    let cause = "the records' sync failed (injected)";
    // A flush that joined the held merge would wait for good.
    let watchdog = SsWatchdog::new(&db, 60);
    let flushed = db.flush();
    watchdog.end();
    match flushed {
        Ok(()) => panic!("the flush answered Ok over its records' failed sync"),
        Err(e) => assert!(
            e.to_string().contains(cause),
            "the flush answers the records' failed sync: {e}"
        ),
    }
    assert!(db.seals_wedged(), "premise: the presync stopped the queue");
    // The merge let go and given time to finish: the next commit is the
    // look that would land it.
    db.hold_merge_landing(false);
    wait_for("the merge past its landing hold", || {
        !db.merge_waits_at_landing()
    });
    // Kept (tests/data/sleeps.txt): the merge thread's return past its hold has
    // no seam (`merge_waits_at_landing` reads the hold's end, not the return
    // the next look collects).
    std::thread::sleep(std::time::Duration::from_millis(500));
    ss_put(&mut db, &mut model.clone(), &ss_key(9), "after");
    ss_wedged(db.commit(), cause, "a commit under the threshold");
    let now = ss_newest(&d).expect("a manifest");
    assert_eq!(
        (now.0, now.1),
        (seq, covered),
        "a manifest was written after the seal queue stopped: {:?} against {names:?}",
        now.2
    );
    assert!(
        db.in_flight().1,
        "the merge landed after the seal queue stopped"
    );
    ss_check(&db, &model, "after the failure");
    ss_wedged(db.sync(), cause, "a sync after the failure");
    ss_wedged(db.flush(), cause, "a flush after the failure");
    ss_wedged(db.settle(), cause, "a settle after the failure");
    drop(db);
    let now = ss_newest(&d).expect("a manifest");
    assert_eq!(
        (now.0, now.1, &now.2),
        (seq, covered, &names),
        "the close wrote a manifest after the seal queue stopped"
    );
    let db = Db::open(&d, opts).expect("the store opens");
    ss_check(&db, &model, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// With the segment work inline (`Options::publish_in_background` off) the
/// writer lands its seals itself: the settle that meets a seal's failure
/// answers it in the seal's own words, and the failure is kept
/// (`Db::lost`): every `Db::seal`, commit, `sync`, `flush` and `settle`
/// after it answers it, and a commit is refused before anything of its
/// batch reaches the log, its batch dropped. A reopen reads every commit
/// acknowledged before the failure and none after it. Once the commits
/// under the threshold answered `Ok` behind the stopped queue, and a commit
/// at the threshold wrote its batch to the log and then answered the
/// failure.
#[test]
fn a_stopped_queue_is_answered_by_every_call_inline() {
    let d = scratch("dur-ss-inline-answers");
    let opts = Options {
        direct_ingest: false,
        publish_in_background: false,
        seal_bytes: 1 << 20,
        l0_trigger: 1000,
        ..base()
    };
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let value = "v".repeat(400);
    let batch = |db: &mut Db, model: &mut SsModel, from: u32, n: u32| {
        for k in from..from + n {
            ss_put(db, model, &ss_key(k), &value);
        }
        db.commit()
    };
    batch(&mut db, &mut model, 0, 100).unwrap();
    db.fail_next_seal_sync();
    db.seal().unwrap();
    let cause = "a test failed this seal's fsync";
    ss_wedged(db.settle(), cause, "the settle that lands the failed seal");
    assert!(
        db.seals_wedged(),
        "premise: the seal's failure stopped the queue"
    );
    // Every commit after it is refused before its batch reaches the log,
    // and its batch is dropped: none of them is in the model.
    for (from, n, what) in [
        (1000, 10, "a commit under the threshold"),
        (2000, 3000, "a commit past the threshold"),
        (6000, 10, "the commit after that"),
    ] {
        let mut refused = model.clone();
        let (_, _, log) = db.wal_durable();
        ss_wedged(batch(&mut db, &mut refused, from, n), cause, what);
        assert_eq!(
            db.wal_durable().2,
            log,
            "{what}: refused with nothing of its batch in the log"
        );
        assert!(
            read_vec(&db, &ss_key(from)).is_empty(),
            "{what}: nor staged"
        );
    }
    ss_wedged(db.seal(), cause, "a seal after the failure");
    ss_wedged(db.sync(), cause, "a sync after the failure");
    ss_wedged(db.settle(), cause, "a settle after the failure");
    ss_wedged(db.flush(), cause, "a flush after the failure");
    ss_check(&db, &model, "after the failure");
    let crash = d.with_extension("crash");
    copy_live(&db, &d, &crash);
    drop(db);
    let db = Db::open(&crash, opts).expect("the store opens after a kill");
    ss_check(&db, &model, "reopened after a kill");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// Two failures, the log's and then a seal's, and one kept: the store
/// keeps the first it met (`Db::lost`), and every call after both answers
/// it, of its kind, and not the one after it. The log's fdatasync fails at
/// a commit while a seal is held between its phases; the seal's fsync then
/// fails and stops the queue, which the writer reads as the failure it
/// keeps already. Once a commit after a seal's failure took a batch, and a
/// run's presync failed after it, answered once and then not again.
#[test]
fn a_store_keeps_the_first_of_two_failures() {
    let d = scratch("dur-ss-first-cause");
    let mut model = SsModel::new();
    let mut db = Db::create(&d, base()).unwrap();
    // High to low, so the seal is the memtable's.
    for k in (0..3000u32).rev() {
        ss_put(&mut db, &mut model, &ss_key(k), "v");
    }
    db.commit().unwrap();
    db.hold_seal_sync(true);
    db.seal().unwrap();
    wait_for("the seal before its fsync", || {
        db.seals_at_landing_hold() > 0
    });
    let first = "injected: the log's fdatasync failed";
    db.fail_next_wal_sync();
    // Below the greatest key, so the log and not a run takes it.
    let mut refused = model.clone();
    ss_put(&mut db, &mut refused, &ss_between(1500, 1), "lost");
    kept_for(db.commit(), first, "the commit whose sync failed");
    db.fail_next_seal_sync();
    db.hold_seal_sync(false);
    wait_for("the seal's failure", || db.seals_wedged());
    let second = "a test failed this seal's fsync";
    for (what, r) in [
        ("a commit after both", db.commit()),
        ("a sync after both", db.sync()),
        ("a flush after both", db.flush()),
        ("a settle after both", db.settle()),
        ("a commit after those", db.commit()),
    ] {
        let e = r.expect_err(what);
        let s = e.to_string();
        assert!(
            s.contains(KEPT) && s.contains(first) && !s.contains(second),
            "{what}: answers the first failure, not the one after it: {s:?}"
        );
        assert_eq!(e.kind(), supdb::ErrorKind::Kept, "{what}: kept");
        assert_eq!(
            e.as_io().kind(),
            std::io::ErrorKind::StorageFull,
            "{what}: of the first failure's kind"
        );
    }
    ss_check(&db, &model, "after both failures");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A seal fails on the segment work's own turn while an error of the
/// work's that no call has answered waits for the writer -- a merge's, say
/// (`Db::put_segment_work_err`): the seal's failure takes its place, so the
/// first commit after it answers the kept failure and so does every call
/// after that. Once the stop was left only where nothing waited, and the
/// commits after the one that answered the waiting error answered `Ok`.
#[test]
fn a_seal_failure_behind_a_waiting_error_is_kept() {
    let d = scratch("dur-ss-behind-waiting");
    let mut model = SsModel::new();
    let mut db = Db::create(&d, base()).unwrap();
    // High to low, so the seal is the memtable's.
    for k in (0..3000u32).rev() {
        ss_put(&mut db, &mut model, &ss_key(k), "v");
    }
    db.commit().unwrap();
    // The seal handed and held before its fsync, then the error left
    // waiting, then the fsync failed.
    db.hold_seal_sync(true);
    db.seal().unwrap();
    wait_for("the seal before its fsync", || {
        db.seals_at_landing_hold() > 0
    });
    db.put_segment_work_err("a test's error of the segment work");
    db.fail_next_seal_sync();
    db.hold_seal_sync(false);
    wait_for("the seal's failure", || {
        db.seals_wedged() && !db.in_flight().0
    });
    let cause = "a test failed this seal's fsync";
    for (what, r) in [
        ("the first commit", db.commit()),
        ("a commit after", db.commit()),
        ("a sync", db.sync()),
        ("a flush", db.flush()),
        ("a settle", db.settle()),
    ] {
        ss_wedged(r, cause, what);
    }
    ss_check(&db, &model, "after the failure");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A merge in a store of files whose own fdatasync of its output fails --
/// the helper thread's behind the writer (`HelperFault`), whose error the
/// finish answers -- is kept as a seal's failed step is (`Db::lost`): the
/// queue stops, no manifest names the merge's output, and every commit,
/// `sync`, `flush` and `settle` answers the failure, in its own words, until
/// the store is reopened, which holds every acknowledged commit. Once a
/// merge's failure was answered once and the store went on.
#[test]
fn a_merge_whose_fdatasync_fails_in_a_store_of_files_is_kept() {
    let d = scratch("dur-ss-merge-fsync");
    let fault = std::sync::Arc::new(HelperFault::default());
    let opts = common::files(Options {
        seal_bytes: 64 << 10,
        partition_bytes: Some(64 << 20),
        l0_trigger: 2,
        segment: SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            helper_fault: Some(fault.clone()),
            ..Default::default()
        },
        ..base()
    });
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..3000u32 {
        ss_put(&mut db, &mut model, &ss_key(k), &"p".repeat(100));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // Two pieces over keys the partition holds, landed, and the merge they
    // make due held at its start.
    db.hold_merge_start(true);
    for r in 0..2u32 {
        let pieces = db.levels().1;
        for k in (0..3000u32).rev().step_by(2) {
            ss_put(&mut db, &mut model, &ss_key(k), &format!("{r}").repeat(100));
        }
        db.commit().unwrap();
        db.seal().unwrap();
        wait_for("the piece's landing", || {
            db.levels().1 > pieces && !db.in_flight().0
        });
    }
    wait_for("the merge held at its start", || db.in_flight().1);
    let levels = db.levels();
    let failed = fault.failed();
    fault.arm(true);
    db.hold_merge_start(false);
    // The settle joins the merge, whose finish answers its helper's error.
    let settled = db.settle();
    fault.arm(false);
    assert!(
        fault.failed() > failed,
        "premise: the merge's helper sync failed"
    );
    assert!(db.seals_wedged(), "the merge's failed sync stops the queue");
    let cause = "compact finish";
    let mut refused = model.clone();
    ss_put(&mut db, &mut refused, &ss_key(7), "after");
    for (what, r) in [
        ("the settle that joins it", settled),
        ("a commit", db.commit()),
        ("a sync", db.sync()),
        ("a flush", db.flush()),
        ("a settle", db.settle()),
    ] {
        kept_for(r, cause, what);
    }
    assert_eq!(db.levels(), levels, "the merge's inputs stand");
    ss_check(&db, &model, "after the failure");
    drop(db);
    let db = Db::open(&d, opts).expect("the store opens");
    assert_eq!(db.levels(), levels, "no manifest names the merge's output");
    ss_check(&db, &model, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The log's failed fdatasync is kept (`Db::lost`) where nothing of the
/// segment work failed: the seal queue goes on, and every commit, `sync`,
/// `flush` and `settle` answers the log's failure all the same, of its
/// kind, until the store is reopened -- a settle among them, which once
/// waited for what was in flight and answered `Ok`.
#[test]
fn a_settle_after_the_logs_failed_sync_answers_it() {
    let d = scratch("dur-ss-settle-lost");
    let mut model = SsModel::new();
    let mut db = Db::create(&d, base()).unwrap();
    for k in (0..3000u32).rev() {
        ss_put(&mut db, &mut model, &ss_key(k), "v");
    }
    db.commit().unwrap();
    db.fail_next_wal_sync();
    ss_put(&mut db, &mut model.clone(), &ss_between(1500, 1), "lost");
    let first = "injected: the log's fdatasync failed";
    kept_for(db.commit(), first, "the commit whose sync failed");
    assert!(!db.seals_wedged(), "premise: no seal failed");
    for (what, r) in [
        ("a settle", db.settle()),
        ("a commit", db.commit()),
        ("a sync", db.sync()),
        ("a flush", db.flush()),
        ("a settle after", db.settle()),
    ] {
        let e = r.expect_err(what);
        assert_eq!(e.kind(), supdb::ErrorKind::Kept, "{what}: {e}");
        assert_eq!(
            e.as_io().kind(),
            std::io::ErrorKind::StorageFull,
            "{what}: {e}"
        );
        kept_for(Err(e), first, what);
    }
    ss_check(&db, &model, "after the failure");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// One look of the segment work that meets a seal's failure and a merge
/// finished beside it -- the seal's readable landing failing at its
/// directory fsync, the poll held until both are due
/// (`Db::hold_readable_landing`) -- holds the merge: the window is read
/// after the seal's landing has stopped the queue, not before it.
#[test]
fn a_merge_finished_beside_a_failing_seal_is_held_in_the_same_look() {
    let d = scratch("dur-ss-same-look");
    let mut model = SsModel::new();
    let (mut db, opts) =
        ss_store_with_a_merge_due(&d, base(), &mut model, |db| db.hold_merge_landing(true));
    wait_for("the merge at its landing hold", || {
        db.merge_waits_at_landing()
    });
    let pieces_before = seg_names(&d);
    let (seq, covered, names) = ss_newest(&d).expect("a manifest");
    db.hold_readable_landing(true);
    db.fail_next_seal_dir_sync();
    ss_third(&mut db, &mut model);
    let polls = db.seal_waits().readable_held;
    db.seal().unwrap();
    common::wait_past(
        "the third piece renamed into place",
        pieces_before.len() as u64,
        || seg_names(&d).len() as u64,
    );
    let third = ss_new_piece(&d, &pieces_before);
    // The merge let go only once a poll has met the seal's readable phase
    // under the hold: the rename comes before the seal thread says its
    // segments are readable, and a merge let go between the two landed,
    // manifest and all, in a poll that held nothing, ahead of the failure
    // -- once in a run of the binary four at a time.
    common::wait_past("the seal's readable phase held", polls, || {
        db.seal_waits().readable_held
    });
    db.hold_merge_landing(false);
    wait_for("the merge past its hold", || !db.merge_waits_at_landing());
    // The merge thread returns its outputs once let go; given its moment.
    // Kept (tests/data/sleeps.txt): the merge thread's return past its hold has
    // no seam (`merge_waits_at_landing` reads the hold's end, not the return
    // the next look collects).
    std::thread::sleep(std::time::Duration::from_millis(300));
    let held = db.seal_waits().held_landings;
    db.hold_readable_landing(false);
    wait_for("the seal's failure", || db.seals_wedged());
    // The look that met the failure: it held the merge, or wrote a
    // manifest, which the assertions below tell apart.
    wait_for("the look that met the seal's failure", || {
        db.seal_waits().held_landings > held || ss_newest(&d).is_none_or(|(s, _, _)| s != seq)
    });
    let now = ss_newest(&d).expect("a manifest");
    assert_eq!(
        (now.0, now.1),
        (seq, covered),
        "a manifest was written in the look that met the seal's failure: {:?} against {names:?}",
        now.2
    );
    assert!(
        db.seal_waits().held_landings > held,
        "the merge finished beside the failure was not held"
    );
    let answers = [("a flush after the failure", db.flush())];
    ss_check(&db, &model, "after the failure");
    drop(db);
    ss_named_by_no_manifest(&d, &third, "directory fsync");
    let db = Db::open(&d, opts).expect("the store opens");
    ss_check(&db, &model, "reopened");
    drop(db);
    for (what, r) in answers {
        ss_wedged(r, "directory fsync", what);
    }
    let _ = std::fs::remove_dir_all(&d);
}

// ---------------------------------------------------------------------
// slot-choice: the manifest's two slots are written in place, and a
// publish never writes over the slot that holds the newest manifest known
// durable while no other slot is: not while a drain's slot is owed its
// fdatasync, and not at the
// first publish after an open whose slot a process kill left in the page
// cache alone. Each test watches every slot write the segment work makes
// (`Db::watch_slot_writes`) and, at each, builds what a power cut during
// that write may leave: the store's files as the page cache holds them,
// the slot being written torn, and the other slot as the device holds it
// -- its last write where an fdatasync of that file covered it, otherwise
// what the file held at its last sync, or that torn by the unsynced write.
// Every commit is made under `SyncPolicy::Always` and acknowledged before
// the flush the states are taken in, so every state must open and read
// every key back.
// ---------------------------------------------------------------------

/// The manifest's two slot files, in the index order `SlotWrite::slot` uses.
const OS_SLOTS: [&str; 2] = ["manifest", "manifest.alt"];

/// The publish sequence a slot file's bytes carry, in the clear in both
/// forms -- the plain manifest's header, and under a cipher the sealed
/// slot's, where the tag binds it -- or `None` for an empty or
/// unrecognised one.
fn os_seq_of(bytes: &[u8]) -> Option<u64> {
    let plain = bytes.len() >= 25 && &bytes[..8] == b"SUPDBMAN" && matches!(bytes[8], 2..=4);
    let sealed =
        bytes.len() >= 21 && (&bytes[..9] == b"SUPDBMAE\x02" || &bytes[..9] == b"SUPDBMAE\x01");
    if !(plain || sealed) {
        return None;
    }
    Some(u64::from_le_bytes(bytes[9..17].try_into().unwrap()))
}

/// The write of `seq` torn over `held`, what the device held: its header's
/// sequence landed and the body did not, which the slot's checksum -- or
/// under a cipher its tag, which covers the sequence -- refuses.
fn os_torn(held: &[u8], seq: u64) -> Vec<u8> {
    let mut t = held.to_vec();
    if t.len() < 25 {
        t = b"SUPDBMAN\x04".to_vec();
        t.extend_from_slice(&seq.to_le_bytes());
        t.extend_from_slice(&[0u8; 8]);
    }
    t[9..17].copy_from_slice(&seq.to_le_bytes());
    t
}

/// Every file of `src` copied into a fresh `dst`, never panicking: it runs
/// on the segment work's thread. A file gone between the listing and the
/// copy is one being renamed or retired, and no slot this test builds
/// names it.
fn os_copy(src: &Path, dst: &Path) {
    let _ = std::fs::remove_dir_all(dst);
    let _ = std::fs::create_dir_all(dst);
    if let Ok(rd) = std::fs::read_dir(src) {
        for e in rd.flatten() {
            if e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                // A file gone between the listing and the copy is one the
                // store removed; any other failure is the copy's, and a
                // state with a file missing for it -- the disk full, four
                // binaries at once -- reads as a store that refuses to
                // open for want of its log.
                match std::fs::copy(e.path(), dst.join(e.file_name())) {
                    Err(x) if x.kind() != std::io::ErrorKind::NotFound => {
                        panic!("copying {} for a crash state: {x}", e.path().display())
                    }
                    _ => {}
                }
            }
        }
    }
}

/// One slot write as the watch saw it.
#[derive(Clone, Copy, Debug)]
struct OsWrite {
    seq: u64,
    slot: usize,
    deferred: bool,
    armed: bool,
    /// Per slot file, the sequence its last fdatasync covered when this
    /// write was about to be made.
    synced: [u64; 2],
}

/// What the watch keeps: per slot file the bytes the device holds, the
/// writes seen, and the crash states built while armed -- while the writer
/// waits in a flush, so every commit of the model was acknowledged before
/// the state's instant.
struct OsTracker {
    store: PathBuf,
    root: PathBuf,
    durable: [Vec<u8>; 2],
    armed: bool,
    writes: Vec<OsWrite>,
    /// A crash state and what it is.
    crashes: Vec<(PathBuf, String)>,
    /// A process kill before a write that followed a deferred one whose
    /// sync was still owed: the page cache as it is, the bytes the device
    /// held for each slot, and the owed sequence the newest slot carries.
    kills: Vec<(PathBuf, [Vec<u8>; 2], u64)>,
    /// The armed writes at which the other slot, as the device holds it,
    /// held no manifest: a tear there leaves the store none.
    bare: Vec<u64>,
}

type OsShared = std::sync::Arc<std::sync::Mutex<OsTracker>>;

impl OsTracker {
    /// Started over a store whose slot files the test has just fsynced, or
    /// whose device bytes it knows (`durable`).
    fn new(store: &Path, root: &Path, durable: [Vec<u8>; 2]) -> OsShared {
        std::fs::create_dir_all(root).unwrap();
        std::sync::Arc::new(std::sync::Mutex::new(OsTracker {
            store: store.to_path_buf(),
            root: root.to_path_buf(),
            durable,
            armed: false,
            writes: Vec::new(),
            crashes: Vec::new(),
            kills: Vec::new(),
            bare: Vec::new(),
        }))
    }

    fn arm(t: &OsShared, on: bool) {
        t.lock().unwrap_or_else(|e| e.into_inner()).armed = on;
    }

    /// Whether, while armed, the window was met: a deferred write of N,
    /// then the write of N+1 while N's fdatasync was still owed.
    /// `deferred` says of the second write whether it was deferred too
    /// (two seals landed by one drain) or synced (a merge's or a
    /// promotion's publish in the same drain). Which slot either went to is
    /// the engine's choice, and not asked.
    fn reached(&self, deferred: bool) -> bool {
        self.writes.windows(2).any(|w| {
            let (a, b) = (w[0], w[1]);
            a.armed
                && b.armed
                && a.deferred
                && b.seq == a.seq + 1
                && b.deferred == deferred
                && b.synced[a.slot] != a.seq
        })
    }

    fn taken(t: OsShared) -> OsTracker {
        std::sync::Arc::try_unwrap(t)
            .ok()
            .expect("the watch released")
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
    }
}

/// The watch: never panics, since it runs on the segment work's thread and
/// a panic there leaves the flush waiting for an answer.
fn os_watcher(t: OsShared) -> supdb::db::SlotWatch {
    std::sync::Arc::new(move |w: &supdb::db::SlotWrite| {
        let mut t = t.lock().unwrap_or_else(|e| e.into_inner());
        let cur: [Vec<u8>; 2] =
            [0, 1].map(|j| std::fs::read(t.store.join(OS_SLOTS[j])).unwrap_or_default());
        // A slot file whose last write an fdatasync covered holds it on
        // the device; otherwise the device holds what it held at the
        // file's last sync, which `durable` already has.
        for (j, c) in cur.iter().enumerate() {
            if let Some(s) = os_seq_of(c) {
                if s != 0 && w.synced[j] == s {
                    t.durable[j] = c.clone();
                }
            }
        }
        let (i, o) = (w.slot, 1 - w.slot);
        let prev = t.writes.last().copied();
        let armed = t.armed;
        t.writes.push(OsWrite {
            seq: w.seq,
            slot: w.slot,
            deferred: w.deferred,
            armed,
            synced: w.synced,
        });
        if !armed {
            return;
        }
        let other_unsynced = cur[o] != t.durable[o];
        if os_seq_of(&t.durable[o]).is_none() {
            t.bare.push(w.seq);
        }
        let n = t.crashes.len();
        // (a) This write torn; the other slot as the device holds it.
        let a = t.root.join(format!("crash-{n}"));
        os_copy(&t.store, &a);
        let _ = std::fs::write(a.join(OS_SLOTS[i]), os_torn(&t.durable[i], w.seq));
        let _ = std::fs::write(a.join(OS_SLOTS[o]), &t.durable[o]);
        let what = format!(
            "publish {} into {} torn{}, {} holding seq {:?} (its last write, seq {:?}, {})",
            w.seq,
            OS_SLOTS[i],
            if w.deferred { " (deferred)" } else { "" },
            OS_SLOTS[o],
            os_seq_of(&t.durable[o]),
            os_seq_of(&cur[o]),
            if other_unsynced {
                "never synced"
            } else {
                "synced"
            },
        );
        t.crashes.push((a, what));
        if other_unsynced {
            // (b) The other slot's unsynced write landed in part as well.
            if let Some(s) = os_seq_of(&cur[o]) {
                let b = t.root.join(format!("crash-{n}-both"));
                os_copy(&t.store, &b);
                let _ = std::fs::write(b.join(OS_SLOTS[i]), os_torn(&t.durable[i], w.seq));
                let _ = std::fs::write(b.join(OS_SLOTS[o]), os_torn(&t.durable[o], s));
                let what = format!(
                    "publish {} torn and the unsynced publish {s} before it torn too",
                    w.seq
                );
                t.crashes.push((b, what));
            }
        }
        // A process kill here, before this write: the deferred write
        // before it in the page cache with its sync still owed, and the
        // device under it as `durable` says.
        if let Some(p) = prev {
            if p.deferred && p.seq + 1 == w.seq && w.synced[p.slot] != p.seq {
                let k = t.root.join(format!("kill-{}", t.kills.len()));
                os_copy(&t.store, &k);
                let d = t.durable.clone();
                t.kills.push((k, d, p.seq));
            }
        }
    })
}

/// The bytes of both slot files made durable by the test's own fsync,
/// whatever the engine synced: from here they are what the device holds.
fn os_sync_slots(d: &Path) -> [Vec<u8>; 2] {
    [0, 1].map(|j| {
        let p = d.join(OS_SLOTS[j]);
        std::fs::File::open(&p).unwrap().sync_all().unwrap();
        std::fs::read(&p).unwrap()
    })
}

/// Small seals and log files, so the rounds below seal, rotate the log,
/// retire closed log files and merge in the background as a larger store
/// does; partitions small enough that a flush's piece merges.
fn os_opts(base: &Options) -> Options {
    Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 10),
        ..base.clone()
    }
}

const OS_KEYS: u32 = 20_000;

fn os_key(i: u32) -> Vec<u8> {
    format!("key-{:06}", (i.wrapping_mul(7919)) % OS_KEYS).into_bytes()
}

/// `count` puts over the key space, committed every 500 under the default
/// policy (`SyncPolicy::Always`): each commit that returned is durable.
fn os_round(db: &mut Db, model: &mut BTreeMap<Vec<u8>, Vec<u8>>, tag: &str, from: u32, count: u32) {
    for i in from..from + count {
        let k = os_key(i);
        let v = format!("{tag}-{i:08}-{}", "x".repeat(80)).into_bytes();
        db.put(&k, &v);
        model.insert(k, v);
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
}

/// `count` puts of keys above every key `os_round` writes and every key an
/// earlier tail wrote, from `from` up, high to low so that the log and not
/// a run takes them, committed every 500. A drain's piece of them lies
/// above the store's last partition's last key, so the drain promotes it
/// by link and merges nothing: the publish after a drain's owed slot that
/// a merge's start no longer makes, since it syncs the slot first
/// (`Maint::inputs_named_durable`).
fn os_tail_round(
    db: &mut Db,
    model: &mut BTreeMap<Vec<u8>, Vec<u8>>,
    tag: &str,
    from: u32,
    count: u32,
) {
    for (n, i) in (from..from + count).rev().enumerate() {
        let k = format!("tail-{i:010}").into_bytes();
        let v = format!("{tag}-{i:08}-{}", "x".repeat(80)).into_bytes();
        db.put(&k, &v);
        model.insert(k, v);
        if n % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
}

/// `os_tail_round` that stops at the first commit the store refuses, as
/// `os_round_until_refused` does.
fn os_tail_round_until_refused(
    db: &mut Db,
    model: &mut BTreeMap<Vec<u8>, Vec<u8>>,
    tag: &str,
    from: u32,
    count: u32,
) -> supdb::Result<()> {
    let mut batch = Vec::new();
    for (n, i) in (from..from + count).rev().enumerate() {
        let k = format!("tail-{i:010}").into_bytes();
        let v = format!("{tag}-{i:08}-{}", "x".repeat(80)).into_bytes();
        db.put(&k, &v);
        batch.push((k, v));
        if n % 500 == 499 || i == from {
            db.commit()?;
            model.extend(batch.drain(..));
        }
    }
    Ok(())
}

/// A round of puts: `os_round` or `os_tail_round`.
type OsRound = fn(&mut Db, &mut BTreeMap<Vec<u8>, Vec<u8>>, &str, u32, u32);

/// Every crash state opened, and every acknowledged key read back with its
/// last acknowledged value. The failures, not the first.
fn os_check_all(
    crashes: &[(PathBuf, String)],
    model: &BTreeMap<Vec<u8>, Vec<u8>>,
    opts: &Options,
) -> Vec<String> {
    let mut failures = Vec::new();
    for (path, what) in crashes {
        match Db::open(path, opts.clone()) {
            Err(e) => failures.push(format!("{what}: the open refused: {e}")),
            Ok(db) => {
                let mut wrong = 0usize;
                let mut first = None;
                for (k, v) in model {
                    let mut got = Vec::new();
                    let _ = db.read_all(k, vf(&mut |x| got.push(x.to_vec())));
                    if got != vec![v.clone()] {
                        wrong += 1;
                        first.get_or_insert_with(|| {
                            format!(
                                "{}: {} value(s), first {:?}",
                                String::from_utf8_lossy(k),
                                got.len(),
                                got.first()
                                    .map(|g| String::from_utf8_lossy(&g[..16.min(g.len())])
                                        .into_owned())
                            )
                        });
                    }
                }
                if wrong > 0 {
                    failures.push(format!(
                        "{what}: {wrong} of {} acknowledged keys wrong, e.g. {}",
                        model.len(),
                        first.unwrap()
                    ));
                }
            }
        }
        let _ = std::fs::remove_dir_all(path);
    }
    failures
}

/// A store loaded, flushed and settled, its slots fsynced by the test, and
/// the watch on: the start of each test below.
fn os_start(name: &str, opts: &Options) -> (PathBuf, Db, BTreeMap<Vec<u8>, Vec<u8>>, OsShared) {
    let d = scratch(name);
    let root = scratch(&format!("{name}-crashes"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    os_round(&mut db, &mut model, "r0", 0, OS_KEYS);
    db.flush().unwrap();
    db.settle().unwrap();
    let t = OsTracker::new(&d, &root, os_sync_slots(&d));
    db.watch_slot_writes(Some(os_watcher(t.clone())));
    (d, db, model, t)
}

/// The crash states the watch built since the last call, checked against
/// what had been acknowledged when they were built: the model as it stands
/// after the flush they were taken in.
fn os_check_built(
    t: &OsShared,
    model: &BTreeMap<Vec<u8>, Vec<u8>>,
    opts: &Options,
) -> (usize, Vec<String>) {
    let built = std::mem::take(&mut t.lock().unwrap_or_else(|e| e.into_inner()).crashes);
    (built.len(), os_check_all(&built, model, opts))
}

/// A flush's seal writes its slot with the fdatasync owed, and a promotion
/// in the same drain publishes the next slot before that sync -- a merge
/// syncs the owed slot before it starts -- so each round's keys are a tail
/// the drain promotes (`os_tail_round`): a power cut during that write
/// must leave a store that opens with every acknowledged commit. Four
/// drains, each after the last one's owed sync, so a slot a sync made
/// durable is the one each next drain must keep.
fn a_publish_after_an_owed_slot(tag: &str, base: Options) {
    a_publish_after_a_slot(tag, base, OS_KEYS / 4, os_tail_round, |t| t.reached(false));
}

/// Drains, each after a round of `count` puts and each a seal's slot and
/// whatever the drain publishes after it, every slot write's crash states
/// built and opened; `reached` says the window the arm is for was met.
fn a_publish_after_a_slot(
    tag: &str,
    base: Options,
    count: u32,
    round: OsRound,
    reached: fn(&OsTracker) -> bool,
) {
    let opts = os_opts(&base);
    let (d, mut db, mut model, t) = os_start(&format!("os-merge-{tag}"), &opts);
    let (mut states, mut failures) = (0, Vec::new());
    for r in 1..=4u32 {
        // Under the default a quarter of the keys, under `seal_bytes`, so
        // nothing seals before the flush: the drain's one seal defers its
        // slot, and the piece it leaves is merged, or promoted where the
        // round is a tail, in the same drain (`partition_on_flush`).
        round(&mut db, &mut model, &format!("r{r}"), r * OS_KEYS, count);
        OsTracker::arm(&t, true);
        db.flush().unwrap();
        OsTracker::arm(&t, false);
        db.settle().unwrap();
        let (n, f) = os_check_built(&t, &model, &opts);
        states += n;
        failures.extend(f);
    }
    db.watch_slot_writes(None);
    drop(db);
    let t = OsTracker::taken(t);
    assert!(
        reached(&t),
        "{tag}: the window was not met; the case was not reached: {:?}",
        t.writes
    );
    assert!(states > 0, "{tag}: no crash state was built");
    assert!(
        failures.is_empty(),
        "{tag}: {} of {states} crash states lost acknowledged commits:\n{}\nslot writes: {:?}",
        failures.len(),
        failures.join("\n"),
        t.writes
    );
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&t.root);
}

#[test]
fn a_publish_after_a_drains_owed_slot_never_overwrites_the_last_durable_slot() {
    a_publish_after_an_owed_slot("plain", base());
}

/// The same under a cipher, whose slots are sealed and written through the
/// vault's door.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_publish_after_a_drains_owed_slot_never_overwrites_the_last_durable_slot_under_a_cipher() {
    a_publish_after_an_owed_slot("cipher", under_cipher());
}

/// The arm that writes the slots another way: the seal's publish made inline
/// (`publish_in_background` off).
#[test]
fn a_publish_made_inline_keeps_the_last_durable_slot() {
    a_publish_after_a_slot(
        "inline",
        Options {
            publish_in_background: false,
            ..common::files(base())
        },
        OS_KEYS / 4,
        os_tail_round,
        |t| t.reached(false),
    );
}

/// Two seals landed by one drain each write their slot with the fdatasync
/// owed, and the second's sync waits until after the flush has answered: a
/// power cut while the second is written, or after the flush returned Ok
/// and before that sync, must leave every acknowledged commit.
#[test]
fn a_second_seal_landed_by_a_drain_never_overwrites_the_last_durable_slot() {
    let opts = os_opts(&base());
    let (d, mut db, mut model, t) = os_start("os-two-seals", &opts);
    // A seal in flight when the flush's own seal is handed: the drain
    // lands both (`join_seal(true)`). The first is kept in flight by the
    // hold on the poll's landings (`Db::hold_readable_landing`), which the
    // drain's own joins are not held by, and waited for by the count a
    // poll leaves where it met the seal's readable phase and landed
    // nothing (`a_torn_second_seal_slot`). The round before it is settled
    // first and the hold set after: a seal of the round's own at
    // `seal_bytes` is landed by the writer's join past the hold.
    let n = OS_KEYS;
    os_round(&mut db, &mut model, "a", n, OS_KEYS / 2);
    db.settle().unwrap();
    os_round(&mut db, &mut model, "a2", n + OS_KEYS / 2, 100);
    let polls = db.seal_waits().readable_held;
    db.hold_readable_landing(true);
    db.seal().unwrap();
    assert!(db.in_flight().0, "the seal held is in flight");
    common::wait_past("the first seal's readable phase held", polls, || {
        db.seal_waits().readable_held
    });
    os_round(&mut db, &mut model, "b", n + OS_KEYS / 2 + 100, 100);
    OsTracker::arm(&t, true);
    db.flush().unwrap();
    OsTracker::arm(&t, false);
    db.hold_readable_landing(false);
    db.settle().unwrap();
    let (states, failures) = os_check_built(&t, &model, &opts);
    db.watch_slot_writes(None);
    drop(db);
    let t = OsTracker::taken(t);
    assert!(
        t.reached(true),
        "no drain landed two seals with their slots deferred; the case was not reached: {:?}",
        t.writes
    );
    assert!(
        failures.is_empty(),
        "{} of {states} crash states lost acknowledged commits:\n{}\nslot writes: {:?}",
        failures.len(),
        failures.join("\n"),
        t.writes
    );
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&t.root);
}

/// A process killed with a drain's slot written and its fdatasync owed
/// leaves that slot in the page cache only. The open takes it as the store;
/// the reopened store's first publish must not leave the store without a
/// durable slot that names it: the open makes the slot it read durable, or
/// the publish keeps off the one that is.
fn an_open_over_an_owed_slot(tag: &str, base: Options) {
    let opts = os_opts(&base);
    let (d, mut db, mut model, t) = os_start(&format!("os-reopen-{tag}"), &opts);
    for r in 1..=6u32 {
        os_round(&mut db, &mut model, &format!("r{r}"), r * OS_KEYS, OS_KEYS);
        OsTracker::arm(&t, true);
        db.flush().unwrap();
        OsTracker::arm(&t, false);
        db.settle().unwrap();
        if !t.lock().unwrap().kills.is_empty() {
            break;
        }
    }
    db.watch_slot_writes(None);
    drop(db);
    let mut t = OsTracker::taken(t);
    assert!(
        !t.kills.is_empty(),
        "{tag}: no write followed a deferred slot whose sync was owed; the case was not \
         reached: {:?}",
        t.writes
    );
    let (kill, device, owed) = t.kills.remove(0);
    // Every acknowledged commit is in the model: the kill state is taken
    // while the writer waits in its flush.
    let mut db = Db::open(&kill, opts.clone()).expect("the kill state opens");
    assert_eq!(
        db.manifest_seq(),
        owed,
        "{tag}: the open took the unsynced slot as the store and published nothing"
    );
    let root2 = kill.with_file_name(format!(
        "{}-reopened",
        kill.file_name().unwrap().to_str().unwrap()
    ));
    // The device as the kill left it; what the open syncs, the watch is
    // told of by the sequences it carries (`SlotWrite::synced`).
    let t2 = OsTracker::new(&kill, &root2, device);
    db.watch_slot_writes(Some(os_watcher(t2.clone())));
    // Small enough to seal nothing before the flush, so the reopened
    // store's first publish is the flush's.
    os_round(&mut db, &mut model, "after-kill", 50 * OS_KEYS, 2000);
    OsTracker::arm(&t2, true);
    db.flush().unwrap();
    OsTracker::arm(&t2, false);
    db.settle().unwrap();
    db.watch_slot_writes(None);
    drop(db);
    let t2 = OsTracker::taken(t2);
    assert_eq!(
        t2.writes.first().map(|w| w.seq),
        Some(owed + 1),
        "{tag}: the reopened store's first publish was watched"
    );
    let failures = os_check_all(&t2.crashes, &model, &opts);
    assert!(
        failures.is_empty(),
        "{tag}: {} of {} crash states lost acknowledged commits:\n{}\nslot writes before the \
         kill: {:?}\nafter the reopen: {:?}",
        failures.len(),
        t2.crashes.len(),
        failures.join("\n"),
        t.writes,
        t2.writes
    );
    for (p, _) in &t.crashes {
        let _ = std::fs::remove_dir_all(p);
    }
    for (p, _, _) in &t.kills {
        let _ = std::fs::remove_dir_all(p);
    }
    let _ = std::fs::remove_dir_all(&kill);
    let _ = std::fs::remove_dir_all(&root2);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&t.root);
}

#[test]
fn an_open_that_takes_an_unsynced_slot_never_overwrites_the_durable_one() {
    an_open_over_an_owed_slot("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn an_open_that_takes_an_unsynced_slot_never_overwrites_the_durable_one_under_a_cipher() {
    an_open_over_an_owed_slot("cipher", under_cipher());
}

/// Whether the kernel's word on a page -- its flags (`os_page_unwritten`),
/// or the page cache's drop of clean pages (`os_page_kept_unwritten`) --
/// tells a page the device holds from one it does not, in the filesystem
/// the tests' stores are made in: asked once of a file the probe writes
/// and fsyncs itself, whose page has to read as written back. On a
/// filesystem with no device behind it (tmpfs, where `TMPDIR` may be) a
/// page written is dirty for good and stays in the cache, and an fsync
/// returns with it so: both words read every page unwritten, and say
/// nothing of what an fsync made durable. There the instruments answer
/// `None`, as where the kernel does not say, and the tests that read them
/// hold the open's calls alone, saying so.
#[cfg(target_os = "linux")]
fn os_pages_track_the_device() -> bool {
    static TRACK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACK.get_or_init(|| {
        use std::io::Write;
        // In a scratch directory of its own, on the filesystem the
        // stores are made in: the temp directory, its parent.
        let at = scratch("os-probe");
        let root = at
            .parent()
            .expect("a scratch directory's parent")
            .to_path_buf();
        let p = at.join("page");
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(&[0x5a; 4096]).unwrap();
        f.sync_all().unwrap();
        drop(f);
        let flags = os_page_flags_unwritten(&p);
        let cache = os_page_cache_kept_unwritten(&p);
        let _ = std::fs::remove_dir_all(&at);
        let track = flags != Some(true) && cache != Some(true);
        if !track {
            eprintln!(
                "premise: {} keeps a page it fsynced as unwritten (page flags {flags:?}, \
                 kept by a drop {cache:?}): no device behind it, so the kernel's word on a \
                 page says nothing of what an fsync made durable there",
                root.display()
            );
        }
        track
    })
}

/// The probe above, held to the filesystem's own name for itself: a probe
/// that answered no device everywhere would let every test that reads the
/// kernel's word skip it on a disk, and one that answered a device
/// everywhere would fail them on tmpfs by an instrument and not the store.
#[cfg(target_os = "linux")]
#[test]
fn the_page_probe_reads_a_device_where_the_filesystem_has_one() {
    use std::os::unix::ffi::OsStrExt;
    // The filesystem the probe reads: the temp directory, a scratch
    // directory's parent.
    let at = scratch("os-statfs");
    let root = at
        .parent()
        .expect("a scratch directory's parent")
        .to_path_buf();
    let _ = std::fs::remove_dir_all(&at);
    let d = std::ffi::CString::new(root.as_os_str().as_bytes()).unwrap();
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: a path this function owns and a struct it owns.
    assert_eq!(unsafe { libc::statfs(d.as_ptr(), &mut st) }, 0);
    // ramfs's, which the libc crate does not name (linux/magic.h).
    const RAMFS_MAGIC: libc::c_long = 0x8584_58f6;
    let memory = [libc::TMPFS_MAGIC, RAMFS_MAGIC].contains(&st.f_type);
    assert_eq!(
        os_pages_track_the_device(),
        !memory,
        "the probe of {} (filesystem {:#x})",
        root.display(),
        st.f_type
    );
}

/// Whether the page cache holds the first page of `path` dirty or under
/// writeback -- not yet what the device holds -- read from the kernel
/// (`/proc/self/pagemap` over a mapping of the file, then
/// `/proc/kpageflags` at its frame); `None` where the kernel does not say,
/// which it does only to a privileged reader -- and, with
/// `SUPDB_TEST_UNPRIVILEGED` set, to nobody, so that a privileged run can
/// show what the tests hold where the gate runs without the privilege.
#[cfg(target_os = "linux")]
fn os_page_unwritten(path: &Path) -> Option<bool> {
    if !os_pages_track_the_device() {
        return None;
    }
    os_page_flags_unwritten(path)
}

/// `os_page_unwritten`'s reading, whatever the filesystem.
#[cfg(target_os = "linux")]
fn os_page_flags_unwritten(path: &Path) -> Option<bool> {
    use std::io::{Read, Seek, SeekFrom};
    if std::env::var_os("SUPDB_TEST_UNPRIVILEGED").is_some() {
        return None;
    }
    let f = std::fs::File::open(path).ok()?;
    let m = unsafe { memmap2::Mmap::map(&f) }.ok()?;
    std::hint::black_box(m.first().copied()?);
    let word = |file: &str, at: u64| -> Option<u64> {
        let mut h = std::fs::File::open(file).ok()?;
        h.seek(SeekFrom::Start(at * 8)).ok()?;
        let mut b = [0u8; 8];
        h.read_exact(&mut b).ok()?;
        Some(u64::from_le_bytes(b))
    };
    let e = word("/proc/self/pagemap", m.as_ptr() as u64 / 4096)?;
    let pfn = e & ((1 << 55) - 1);
    if e >> 63 == 0 || pfn == 0 {
        return None;
    }
    let flags = word("/proc/kpageflags", pfn)?;
    // KPF_DIRTY and KPF_WRITEBACK.
    Some(flags & (1 << 4 | 1 << 8) != 0)
}

/// Whether the first page of `path` held bytes the device had not been
/// given, asked of the page cache with no privilege: the file's clean
/// pages dropped (`POSIX_FADV_DONTNEED`, which starts the writeback of a
/// dirty page and leaves it, and a page under writeback, in the cache),
/// then whether the page is still there (`mincore` over a mapping made
/// after the drop and never touched). The drop starts the writeback, so a
/// file is asked once, after the state it is asked of. `None` where a
/// call fails.
#[cfg(target_os = "linux")]
fn os_page_kept_unwritten(path: &Path) -> Option<bool> {
    if !os_pages_track_the_device() {
        return None;
    }
    os_page_cache_kept_unwritten(path)
}

/// `os_page_kept_unwritten`'s reading, whatever the filesystem.
#[cfg(target_os = "linux")]
fn os_page_cache_kept_unwritten(path: &Path) -> Option<bool> {
    use std::os::fd::AsRawFd;
    let f = std::fs::File::open(path).ok()?;
    // SAFETY: an advice on a descriptor this function owns.
    let r = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    if r != 0 {
        return None;
    }
    let m = unsafe { memmap2::Mmap::map(&f) }.ok()?;
    let mut v = [0u8; 1];
    // SAFETY: the mapping is at least a page long and lives across the call.
    let r = unsafe { libc::mincore(m.as_ptr() as *mut libc::c_void, 1, v.as_mut_ptr()) };
    if r != 0 {
        return None;
    }
    Some(v[0] & 1 != 0)
}

/// An open makes both slots durable as the page cache holds them before
/// anything can write over either: the slot it takes, which a process kill
/// may have left in the page cache alone, and the other, which a kill may
/// have left torn in the cache over a record the device still holds whole.
/// Held by the calls themselves (`Db::trace_dir_io`), wherever the test
/// runs, and by the kernel's own word on each slot file's page -- its page
/// flags where the process may read them, the page cache's drop of clean
/// pages where it may not (`os_page_kept_unwritten`) -- with a file the
/// open never touches, written the same way, the control that the
/// instrument sees a page not yet written back. The kernel's word says
/// a page was written back, never by whom: a sync of the whole machine's
/// beside the test (another process's, a drop's) writes the slots back
/// too. The control is written before the slots, so that any writeback
/// after their writes reaches it as well, and the kernel's word is judged
/// only while the control still reads not written back; where it does
/// not, the test says so and the calls are the test.
fn an_open_syncs_its_slot(tag: &str, base: Options) {
    use std::os::unix::fs::FileExt;
    let opts = os_opts(&base);
    let d = scratch(&format!("os-open-sync-{tag}"));
    let control = d.with_extension("control");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    os_round(&mut db, &mut model, "r0", 0, 4000);
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    let bytes: [Vec<u8>; 2] = [0, 1].map(|j| std::fs::read(d.join(OS_SLOTS[j])).unwrap());
    let seqs = [0, 1].map(|j| os_seq_of(&bytes[j]));
    let newest = if seqs[0] > seqs[1] { 0 } else { 1 };
    assert!(seqs[newest].is_some(), "{tag}: a slot: {seqs:?}");
    // The control first: a writeback after the slots' writes is after
    // its write too.
    std::fs::write(&control, &bytes[newest]).unwrap();
    // Both slots written again as they are, so neither is on the device
    // until something syncs it: what a kill after their writes leaves.
    for j in 0..2 {
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(d.join(OS_SLOTS[j]))
            .unwrap();
        f.write_all_at(&bytes[j], 0).unwrap();
    }
    #[cfg(target_os = "linux")]
    let before = [0, 1].map(|j| os_page_unwritten(&d.join(OS_SLOTS[j])));
    let from = Db::trace_dir_io(&d, true).len();
    let db = Db::open(&d, opts.clone()).unwrap();
    let calls = osl_calls(&d, from);
    Db::trace_dir_io(&d, false);
    // The calls: an fdatasync of each slot file that returned.
    for slot in OS_SLOTS {
        assert!(
            calls
                .iter()
                .any(|(what, p)| *what == "sync_slot" && *p == d.join(slot)),
            "{tag}: the open fdatasynced {slot}: {calls:?}"
        );
    }
    // Without the kernel's page flags, the page cache asked whether each
    // page was written, which is Linux's alone (a drop of clean pages and
    // `mincore` after it); elsewhere the calls' record above is the test.
    #[cfg(target_os = "linux")]
    let foreign = |control: Option<bool>| {
        // Written before the slots and synced by nobody here, the control
        // read as written back is a writeback this test did not cause,
        // after the slots' writes: the kernel's word cannot tell the
        // open's fdatasync from it.
        let foreign = control == Some(false);
        if foreign {
            eprintln!(
                "{tag}: a writeback beside the test reached the control; the calls are the test"
            );
        }
        foreign
    };
    #[cfg(target_os = "linux")]
    if !os_pages_track_the_device() {
        eprintln!("{tag}: the kernel's word on a page says nothing of the device here");
    } else if before.iter().any(|b| b.is_none()) {
        // Without the kernel's page flags, the page cache asked whether
        // each page was written: the control, written and synced by
        // nobody, has to read as not written, or the instrument read
        // nothing.
        let after = [0, 1].map(|j| os_page_kept_unwritten(&d.join(OS_SLOTS[j])));
        let control_kept = os_page_kept_unwritten(&control);
        if !foreign(control_kept) {
            assert_eq!(
                control_kept,
                Some(true),
                "{tag}: the control, a file the open does not touch, is still not written back"
            );
            assert_eq!(
                after,
                [Some(false), Some(false)],
                "{tag}: both slots (the open took {}) are on the device once the open has returned",
                OS_SLOTS[newest]
            );
        }
    } else {
        let after = [0, 1].map(|j| os_page_unwritten(&d.join(OS_SLOTS[j])));
        let control_waits = os_page_unwritten(&control);
        if !foreign(control_waits) {
            assert_eq!(
                control_waits,
                Some(true),
                "{tag}: the control, a file the open does not touch, still waits for writeback"
            );
            assert_eq!(
                before,
                [Some(true), Some(true)],
                "{tag}: the instrument sees the slots just written as not on the device"
            );
            assert_eq!(
                after,
                [Some(false), Some(false)],
                "{tag}: both slots (the open took {}) are on the device once the open has returned",
                OS_SLOTS[newest]
            );
        }
    }
    for (k, v) in model.iter().step_by(97) {
        assert_eq!(read_vec(&db, k), vec![v.clone()], "{tag}");
    }
    drop(db);
    let _ = std::fs::remove_file(&control);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_open_makes_the_slot_it_takes_durable() {
    an_open_syncs_its_slot("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn an_open_makes_the_slot_it_takes_durable_under_a_cipher() {
    an_open_syncs_its_slot("cipher", under_cipher());
}

/// Drains that publish nothing after the seal's slot -- no merge, no
/// promotion, no partitioning at the flush -- each seal rotating the log
/// (`seal_rotates_wal`), so each slot's owed fdatasync runs on its own
/// after the answer and retires the log file behind it, and the next
/// drain's slot must keep off the one that sync made durable: the slot
/// before it covers less than the log that is left.
fn drains_after_an_owed_sync(tag: &str, base: Options) {
    a_publish_after_a_slot(
        tag,
        Options {
            compact: false,
            promote: false,
            partition_on_flush: false,
            seal_rotates_wal: true,
            ..base
        },
        OS_KEYS / 4,
        os_round,
        |t| {
            t.writes.windows(2).any(|w| {
                let (a, b) = (w[0], w[1]);
                a.armed && b.armed && a.deferred && b.seq == a.seq + 1 && b.synced[a.slot] == a.seq
            })
        },
    );
}

#[test]
fn a_drain_after_an_owed_slot_was_synced_keeps_that_slot() {
    drains_after_an_owed_sync("synced", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_drain_after_an_owed_slot_was_synced_keeps_that_slot_under_a_cipher() {
    drains_after_an_owed_sync("synced-cipher", under_cipher());
}

/// A drain's slot is written with its fdatasync owed, and the publish
/// after it in the same drain -- a promotion's or a second seal's, each
/// round's keys a tail the drain promotes (`os_tail_round`), since a merge
/// syncs the owed slot before it starts -- writes the same slot file, since the slot the last durable
/// publish did not write is the one the owed slot is in. That write fails
/// part way (`Db::tear_next_slot_write`: half the image, then an error, as
/// a device out of space would). The owed fdatasync, run after it, would
/// cover the torn bytes and not the manifest it was owed for: the slot it
/// names durable is one that does not parse, the log files behind it
/// retire, and the next publish writes over the only valid slot. The
/// failed write is kept (`Db::lost`): every commit, `sync`, `flush` and
/// `settle` after it answers it, no slot is written after it, and the
/// store as the failure left it opens with every acknowledged commit.
/// Once the drains after it went on, and their crash states were built.
fn a_torn_write_over_an_owed_slot(tag: &str, base: Options) {
    // The seal rotates the log, so what waits behind the owed slot is a
    // closed log file the slot's sync would retire.
    let opts = os_opts(&Options {
        seal_rotates_wal: true,
        ..base
    });
    let d = scratch(&format!("os-tear-{tag}"));
    let c = scratch(&format!("os-tear-{tag}-copy"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    os_round(&mut db, &mut model, "r0", 0, OS_KEYS);
    db.flush().unwrap();
    db.settle().unwrap();
    let mut torn = false;
    let mut answers = Vec::new();
    // Every slot write seen, unarmed: which write the seam tore.
    let seen = OsTracker::new(
        &d,
        &scratch(&format!("os-tear-{tag}-seen")),
        Default::default(),
    );
    db.watch_slot_writes(Some(os_watcher(seen.clone())));
    let words = "a test tore this manifest slot write";
    for r in 1..=6u32 {
        db.tear_next_slot_write();
        answers.push(
            os_tail_round_until_refused(
                &mut db,
                &mut model,
                &format!("r{r}"),
                r * OS_KEYS,
                OS_KEYS / 4,
            )
            .err()
            .map(|e| e.to_string()),
        );
        answers.push(db.flush().err().map(|e| e.to_string()));
        answers.push(db.settle().err().map(|e| e.to_string()));
        // A commit with nothing staged answers whatever the segment work
        // left for the writer.
        answers.push(db.commit().err().map(|e| e.to_string()));
        torn = answers.iter().flatten().any(|e| e.contains(words));
        if torn {
            break;
        }
    }
    // Every answer from the first that says the failure is it, kept.
    let first = answers
        .iter()
        .position(|a| a.as_ref().is_some_and(|e| e.contains(words)));
    for a in &answers[first.unwrap_or(answers.len())..] {
        assert!(
            a.as_ref()
                .is_some_and(|e| e.contains(KEPT) && e.contains(words)),
            "{tag}: an answer after the torn write is not the kept failure: {answers:?}"
        );
    }
    assert!(
        torn,
        "{tag}: no slot write was made over an owed slot; the case was not reached: {answers:?}"
    );
    db.watch_slot_writes(None);
    let seen = OsTracker::taken(seen);
    let _ = std::fs::remove_dir_all(&seen.root);
    // Nothing in flight after the settle: the store's files as they stand
    // are a state a power cut may leave, the torn slot and the slots the
    // owed sync would have named durable among them.
    copy_live(&db, &d, &c);
    // The control: the write left a slot the open refuses, a sequence
    // newer than the store it opens as.
    let newest = OS_SLOTS
        .iter()
        .filter_map(|s| os_seq_of(&std::fs::read(c.join(s)).unwrap_or_default()))
        .max();
    {
        let o = scratch(&format!("os-tear-{tag}-control"));
        copy_live(&db, &c, &o);
        let db = Db::open(&o, opts.clone()).expect("the store after the tear opens");
        assert!(
            newest.is_some_and(|n| db.manifest_seq() < n),
            "{tag}: the slot write was not left torn: the open took {} of slots up to {newest:?}",
            db.manifest_seq()
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&o);
    }
    // The write torn is the newest slot's, and it was made over a drain's
    // slot whose fdatasync was still owed: the write before it deferred,
    // and not covered by a sync when the torn one began -- the case the
    // seam is for, not the first slot write it happened to meet.
    let at = seen
        .writes
        .iter()
        .position(|w| Some(w.seq) == newest)
        .expect("the torn write was watched");
    assert!(
        at > 0 && {
            let (p, w) = (seen.writes[at - 1], seen.writes[at]);
            p.deferred && p.seq + 1 == w.seq && w.synced[p.slot] != p.seq
        },
        "{tag}: the write torn, seq {newest:?}, was not over an owed slot: {:?}",
        seen.writes
    );
    let failures = os_check_all(&[(c.clone(), "after the torn write".into())], &model, &opts);
    assert!(
        failures.is_empty(),
        "{tag}: the store after a torn slot write over an owed slot: {failures:?}; answers \
         {answers:?}"
    );
    // From the failure on, every call answers it and no slot is written:
    // the store's slots after them are the ones the failure left.
    let slots = |d: &Path| OS_SLOTS.map(|s| std::fs::read(d.join(s)).unwrap_or_default());
    let left = slots(&d);
    let mut refused = model.clone();
    kept_for(
        os_round_until_refused(&mut db, &mut refused, "r7", 7 * OS_KEYS, OS_KEYS / 4),
        words,
        &format!("{tag}: a round after the failure"),
    );
    assert_eq!(
        refused, model,
        "{tag}: a batch after the failure was acknowledged"
    );
    kept_for(db.sync(), words, &format!("{tag}: a sync"));
    kept_for(db.flush(), words, &format!("{tag}: a flush"));
    kept_for(db.settle(), words, &format!("{tag}: a settle"));
    drop(db);
    assert!(
        slots(&d) == left,
        "{tag}: a slot was written after the torn write"
    );
    let failures = os_check_all(&[(d.clone(), "reopened".into())], &model, &opts);
    assert!(failures.is_empty(), "{tag}: {failures:?}");
}

#[test]
fn a_slot_write_torn_over_an_owed_slot_is_kept_and_named_durable_by_nothing() {
    a_torn_write_over_an_owed_slot("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_slot_write_torn_over_an_owed_slot_is_kept_and_named_durable_by_nothing_under_a_cipher() {
    a_torn_write_over_an_owed_slot("cipher", under_cipher());
}

/// Every file of a store directory and its bytes.
fn os_files(d: &Path) -> BTreeMap<String, Vec<u8>> {
    os_files_but(d, |e| panic!("a file of a store nothing runs on: {e}"))
}

/// `os_files` of a store that still runs, whose own work renames and removes
/// files between the directory's read and theirs: one that is gone is passed
/// over.
fn os_files_running(d: &Path) -> BTreeMap<String, Vec<u8>> {
    os_files_but(d, |e| {
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{e}")
    })
}

/// Every file of `d` that reads, and `not` asked of each that does not.
fn os_files_but(d: &Path, not: impl Fn(std::io::Error)) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|e| {
            let bytes = std::fs::read(e.path()).map_err(&not).ok()?;
            Some((e.file_name().to_string_lossy().into_owned(), bytes))
        })
        .collect()
}

/// A process killed between a merge's or a promotion's slot write and its
/// fdatasync: the slot in the page cache names fewer files than the slot
/// before it, and the files it no longer names -- the merge's inputs, the
/// promotion's old names -- are still on disk, since they go only after
/// the publish. The open takes that slot, and makes it durable before it
/// sweeps those files: swept first, a power cut or a failed sync before
/// the slot's fdatasync leaves the device's other slot naming files that
/// are gone. A failed fdatasync there (`Options::fail_open_slot_sync`) is
/// the open's answer, and the directory is left as the open found it.
fn an_open_whose_slot_sync_fails(tag: &str, base: Options) {
    // A store of files: it lists the files the open removes.
    let base = common::files(base);
    let under = common::is_cipher(&base);
    let opts = os_opts(&base);
    let reopen = opts.clone();
    let d = scratch(&format!("os-opensync-{tag}"));
    let k = scratch(&format!("os-opensync-{tag}-kill"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    os_round(&mut db, &mut model, "r0", 0, OS_KEYS);
    db.flush().unwrap();
    db.settle().unwrap();
    // At a synced publish's write, the store as it is just before it.
    type Seen = std::sync::Arc<std::sync::Mutex<Option<(u64, usize)>>>;
    let seen: Seen = Default::default();
    let watch: supdb::db::SlotWatch = {
        let (seen, d, k) = (seen.clone(), d.clone(), k.clone());
        std::sync::Arc::new(move |w: &supdb::db::SlotWrite| {
            let mut s = seen.lock().unwrap_or_else(|e| e.into_inner());
            if s.is_none() && !w.deferred {
                os_copy(&d, &k);
                *s = Some((w.seq, w.slot));
            }
        })
    };
    db.watch_slot_writes(Some(watch));
    for r in 1..=4u32 {
        os_round(
            &mut db,
            &mut model,
            &format!("r{r}"),
            r * OS_KEYS,
            OS_KEYS / 4,
        );
        db.flush().unwrap();
        if seen.lock().unwrap().is_some() {
            break;
        }
    }
    db.watch_slot_writes(None);
    let (seq, slot) = seen
        .lock()
        .unwrap()
        .expect("a drain published a merge or a promotion; the case was not reached");
    // The kill state: the files as they were before the write, the slot
    // as the write left it, and every file written since the copy that
    // the slot may name (under a cipher, the envelopes its manifest image
    // wrote) -- not the files the publish went on to remove.
    let now = os_files_running(&d);
    let bytes = now
        .get(OS_SLOTS[slot])
        .cloned()
        .expect("the slot file the publish wrote");
    assert_eq!(
        os_seq_of(&bytes),
        Some(seq),
        "{tag}: the slot still holds the publish watched"
    );
    std::fs::write(k.join(OS_SLOTS[slot]), &bytes).unwrap();
    let before_copy = os_files(&k);
    for (name, b) in &now {
        if !before_copy.contains_key(name) {
            std::fs::write(k.join(name), b).unwrap();
        }
    }
    db.settle().unwrap();
    drop(db);
    if under {
        // A seal's envelope finished and never published, as a crash
        // leaves one: the kill state's envelope neither slot names. The
        // merge's publish over a drain's owed slot left one -- the drain's
        // piece -- until a merge synced the owed slot before it started
        // (`Maint::inputs_named_durable`), and no publish a drain makes
        // now does; the copy of a segment's envelope, `x-` and its token,
        // under a token no slot names stands in for it.
        let src = os_files(&k)
            .into_keys()
            .find(|n| n.len() == 34 && n.starts_with("x-"))
            .expect("a segment's envelope in the kill state");
        std::fs::copy(k.join(&src), k.join(format!("x-{}", "f".repeat(32)))).unwrap();
    }
    let found = os_files(&k);
    // The files the slot before the publish names: what a store opened
    // from that slot alone leaves of the kill state.
    let named: std::collections::BTreeSet<String> = {
        let o = scratch(&format!("os-opensync-{tag}-older"));
        copy_closed(&k, &o);
        std::fs::write(o.join(OS_SLOTS[slot]), &found[OS_SLOTS[1 - slot]]).unwrap();
        drop(Db::open(&o, opts.clone()).expect("the slot before the publish opens"));
        let left = os_files(&o);
        let _ = std::fs::remove_dir_all(&o);
        found
            .keys()
            .filter(|n| left.contains_key(*n))
            .cloned()
            .collect()
    };
    let refused = match Db::open(
        &k,
        Options {
            fail_open_slot_sync: true,
            ..reopen.clone()
        },
    ) {
        Ok(_) => panic!("{tag}: the open answered Ok over a failed fdatasync of its slot"),
        Err(e) => e.to_string(),
    };
    assert!(
        refused.contains("a test failed the open's fdatasync of its manifest slot"),
        "{tag}: the open refused for another reason: {refused}"
    );
    // The sync was of the slot the open took, the one the publish wrote --
    // not of the other, which the device holds already: the seam names the
    // inode of the file it failed for.
    let ino = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(k.join(OS_SLOTS[slot])).unwrap().ino()
    };
    assert!(
        refused.ends_with(&format!("(inode {ino})")),
        "{tag}: the open's fdatasync was not for the slot it took, {} (inode {ino}): {refused}",
        OS_SLOTS[slot]
    );
    let left = os_files(&k);
    // Nothing removed, changed or made: under a cipher too, where the
    // envelopes neither slot names -- a crash's leftovers whichever slot
    // the device holds -- are swept only once the slot taken is durable.
    let gone: Vec<_> = found.keys().filter(|n| !left.contains_key(*n)).collect();
    let changed: Vec<_> = found
        .iter()
        .filter(|(n, b)| left.get(*n).is_some_and(|l| l != *b))
        .map(|(n, _)| n)
        .collect();
    let made: Vec<_> = left.keys().filter(|n| !found.contains_key(*n)).collect();
    assert!(
        gone.is_empty() && changed.is_empty() && made.is_empty(),
        "{tag}: the open that failed its slot's fdatasync changed the directory: removed \
         {gone:?}, changed {changed:?}, made {made:?}"
    );
    // The control: the open that succeeds removes files the slot before
    // the publish names (`named`), the ones a power cut before the slot's
    // fdatasync would have left that slot without, so the failed open had
    // something to leave; and under a cipher it sweeps envelopes neither
    // slot names, which the failed open left too.
    let db = Db::open(&k, reopen.clone()).expect("the kill state opens");
    drop(db);
    let after = os_files(&k);
    assert!(
        named.iter().any(|n| !after.contains_key(n)),
        "{tag}: the kill state held no file the slot before the publish names that the open \
         removes; the case was not reached"
    );
    if under {
        assert!(
            found.keys().any(|n| !named.contains(n)
                && n != OS_SLOTS[0]
                && n != OS_SLOTS[1]
                && !after.contains_key(n)),
            "{tag}: the kill state held no envelope the open sweeps; the case was not reached"
        );
    }
    let failures = os_check_all(&[(k.clone(), "the kill state".into())], &model, &reopen);
    assert!(failures.is_empty(), "{tag}: {failures:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_open_whose_slot_sync_fails_leaves_the_directory_as_it_found_it() {
    an_open_whose_slot_sync_fails("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn an_open_whose_slot_sync_fails_leaves_the_directory_as_it_found_it_under_a_cipher() {
    an_open_whose_slot_sync_fails("cipher", under_cipher());
}

/// `os_round` that stops at the first commit the store refuses: the model
/// takes a batch only once its commit is acknowledged, and the refusal is
/// the answer.
fn os_round_until_refused(
    db: &mut Db,
    model: &mut BTreeMap<Vec<u8>, Vec<u8>>,
    tag: &str,
    from: u32,
    count: u32,
) -> supdb::Result<()> {
    let mut batch = Vec::new();
    for i in from..from + count {
        let k = os_key(i);
        let v = format!("{tag}-{i:08}-{}", "x".repeat(80)).into_bytes();
        db.put(&k, &v);
        batch.push((k, v));
        if i % 500 == 499 || i + 1 == from + count {
            db.commit()?;
            model.extend(batch.drain(..));
        }
    }
    Ok(())
}

/// A slot's fdatasync fails -- a drain's owed one, run after its answer,
/// or the synced publish after it in the same drain, whichever the drain
/// reaches first -- after the test made both slots durable itself. The
/// slot whose sync failed is not one the device is known to hold, nor is
/// the other slot where it was written since, and a sync of it again
/// answers `Ok` over pages Linux marked clean: the failure is kept
/// (`Db::lost`). Every commit, `sync`, `flush` and `settle` after it
/// answers it, no slot is written after it, and a power cut that tears
/// every slot written since the test's own sync leaves the slots the test
/// synced, over the logs that hold every commit acknowledged before the
/// failure. Once the first slot write after the failure went into the
/// failed slot again, and the store went on.
fn a_failed_slot_sync(tag: &str, base: Options, owed_only: bool) {
    // `owed_only`: drains that publish nothing after the seal's slot, so
    // the sync that fails is the owed one, run after the answer; otherwise
    // a merge or a promotion publishes over the owed slot and its own sync
    // is the one that fails.
    let base = if owed_only {
        Options {
            compact: false,
            promote: false,
            partition_on_flush: false,
            ..base
        }
    } else {
        base
    };
    let opts = os_opts(&Options {
        seal_rotates_wal: true,
        ..base
    });
    let d = scratch(&format!("os-syncfail-{tag}"));
    let root = scratch(&format!("os-syncfail-{tag}-crashes"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Every slot write the store makes from the failure on, told to the
    // test (`SlotWrite`).
    let seen: std::sync::Arc<std::sync::Mutex<Vec<u64>>> = Default::default();
    let looking = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watch: supdb::db::SlotWatch = {
        let (seen, looking) = (seen.clone(), looking.clone());
        std::sync::Arc::new(move |w: &supdb::db::SlotWrite| {
            if looking.load(std::sync::atomic::Ordering::Acquire) {
                seen.lock().unwrap_or_else(|e| e.into_inner()).push(w.seq);
            }
        })
    };
    db.watch_slot_writes(Some(watch));
    let mut model = BTreeMap::new();
    os_round(&mut db, &mut model, "r0", 0, OS_KEYS);
    db.flush().unwrap();
    db.settle().unwrap();
    // Both slots on the device, each by an fdatasync of the engine's own
    // that returned: the drain's owed one has run by the settle.
    let synced = os_sync_slots(&d);
    db.fail_next_slot_sync();
    let words = "a test failed this manifest slot's fdatasync";
    let mut answers = vec![(
        "a round",
        os_round_until_refused(&mut db, &mut model, "r1", OS_KEYS, OS_KEYS / 4),
    )];
    answers.push(("a flush", db.flush()));
    answers.push(("a settle", db.settle()));
    let first = answers
        .iter()
        .position(|(_, r)| r.as_ref().is_err_and(|e| e.to_string().contains(words)))
        .unwrap_or_else(|| {
            panic!("{tag}: no slot sync failed; the case was not reached: {answers:?}")
        });
    assert!(
        answers[..first].iter().all(|(_, r)| r.is_ok()),
        "{tag}: a call failed ahead of the failure's answer: {answers:?}"
    );
    // From the failure on: every call answers it, and no slot is written.
    looking.store(true, std::sync::atomic::Ordering::Release);
    answers.push(("a commit", db.commit()));
    let mut refused = model.clone();
    answers.push((
        "a round after",
        os_round_until_refused(&mut db, &mut refused, "r2", 2 * OS_KEYS, OS_KEYS / 4),
    ));
    answers.push(("a sync", db.sync()));
    answers.push(("a flush after", db.flush()));
    answers.push(("a settle after", db.settle()));
    for (what, r) in answers.drain(first..) {
        kept_for(r, words, &format!("{tag}: {what}"));
    }
    assert_eq!(
        refused, model,
        "{tag}: a batch after the failure was acknowledged"
    );
    drop(db);
    let written = std::mem::take(&mut *seen.lock().unwrap());
    assert!(
        written.is_empty(),
        "{tag}: slots were written after the failure: {written:?}"
    );
    // The crash states: the store as the close left it, and every slot
    // written since the test's own sync torn.
    let left = root.join("left");
    os_copy(&d, &left);
    let torn = root.join("torn");
    os_copy(&d, &torn);
    let mut tore = 0;
    for j in 0..2 {
        let cur = std::fs::read(d.join(OS_SLOTS[j])).unwrap_or_default();
        if cur != synced[j] {
            std::fs::write(
                torn.join(OS_SLOTS[j]),
                os_torn(&cur, os_seq_of(&cur).unwrap_or(0)),
            )
            .unwrap();
            tore += 1;
        }
    }
    assert!(
        tore > 0,
        "{tag}: premise: a slot was written after the test's sync"
    );
    let failures = os_check_all(
        &[
            (left, format!("{tag}: the store as the close left it")),
            (
                torn,
                format!("{tag}: every slot written since the test's sync torn"),
            ),
        ],
        &model,
        &opts,
    );
    assert!(
        failures.is_empty(),
        "{tag}: after a failed slot sync: {failures:?}"
    );
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&root);
}

/// Under the slots a seal's own publish whose slot fdatasync fails is kept
/// (`Db::lost`): the slot was never known durable, and a sync of it again
/// answers `Ok` over pages Linux marked clean, so no slot is written after
/// it; every commit, `sync`, `flush` and `settle` answers it, a batch
/// after it is refused, and the store reopens with every write
/// acknowledged before it. Once the next publish wrote the slot again,
/// whole, and the store went on.
fn a_seal_publish_slot_sync_fails_under_the_slots(tag: &str, base: Options) {
    let opts = os_opts(&Options {
        compact: false,
        promote: false,
        partition_on_flush: false,
        ..base
    });
    let d = scratch(&format!("os-sealsyncfail-{tag}"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    os_round(&mut db, &mut model, "r0", 0, OS_KEYS / 4);
    db.flush().unwrap();
    db.settle().unwrap();
    os_round(&mut db, &mut model, "r1", OS_KEYS, OS_KEYS / 8);
    db.fail_next_slot_sync();
    let words = "a test failed this manifest slot's fdatasync";
    let sealed = db.seal();
    let settled = db.settle();
    let answers = [("a seal", sealed), ("a settle", settled)];
    let first = answers
        .iter()
        .position(|(_, r)| r.as_ref().is_err_and(|e| e.to_string().contains(words)))
        .unwrap_or_else(|| {
            panic!("{tag}: premise: the seal's publish failed its slot sync: {answers:?}")
        });
    for (what, r) in answers.into_iter().skip(first) {
        kept_for(r, words, &format!("{tag}: {what}"));
    }
    let mut refused = model.clone();
    kept_for(
        os_round_until_refused(&mut db, &mut refused, "r2", 2 * OS_KEYS, OS_KEYS / 8),
        words,
        &format!("{tag}: a round after the failure"),
    );
    assert_eq!(
        refused, model,
        "{tag}: a batch after the failure was acknowledged"
    );
    kept_for(db.sync(), words, &format!("{tag}: a sync"));
    kept_for(db.flush(), words, &format!("{tag}: a flush"));
    kept_for(db.settle(), words, &format!("{tag}: a settle"));
    drop(db);
    let failures = os_check_all(
        &[(
            d.clone(),
            format!("{tag}: reopened after a seal's slot sync failed"),
        )],
        &model,
        &opts,
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_seals_publish_whose_slot_sync_fails_is_kept_under_the_slots() {
    a_seal_publish_slot_sync_fails_under_the_slots("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_seals_publish_whose_slot_sync_fails_is_kept_under_the_slots_and_a_cipher() {
    a_seal_publish_slot_sync_fails_under_the_slots("cipher", under_cipher());
}

#[test]
fn a_slot_whose_fdatasync_failed_is_kept_and_no_slot_is_written_after_it() {
    a_failed_slot_sync("plain", base(), false);
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_slot_whose_fdatasync_failed_is_kept_and_no_slot_is_written_after_it_under_a_cipher() {
    a_failed_slot_sync("cipher", under_cipher(), false);
}

#[test]
fn a_slot_whose_owed_fdatasync_failed_is_kept_and_no_slot_is_written_after_it() {
    a_failed_slot_sync("owed-plain", base(), true);
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_slot_whose_owed_fdatasync_failed_is_kept_and_no_slot_is_written_after_it_under_a_cipher() {
    a_failed_slot_sync("owed-cipher", under_cipher(), true);
}

/// The same tear at a drain that lands two seals: the first seal's slot is
/// written with its fdatasync owed, and the second seal's slot, deferred
/// too, goes into the same file and fails part way. With no merge, no
/// promotion and no partitioning at the flush, the second seal's is the
/// only write that can meet the owed slot. The owed fdatasync, run after
/// the answer, would cover the torn bytes and retire the log behind the
/// first seal.
fn a_torn_second_seal_slot(tag: &str, base: Options) {
    let opts = os_opts(&Options {
        seal_rotates_wal: true,
        compact: false,
        promote: false,
        partition_on_flush: false,
        ..base
    });
    let d = scratch(&format!("os-tear2-{tag}"));
    let c = scratch(&format!("os-tear2-{tag}-copy"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    os_round(&mut db, &mut model, "r0", 0, OS_KEYS);
    db.flush().unwrap();
    db.settle().unwrap();
    // A seal in flight when the flush's own seal is handed, held there
    // through the seam rather than met by timing: the segment work's poll
    // lands no seal while the hold stands, and the drain's own join is
    // not held, so the drain lands both. The first seal is waited for
    // until a poll has met its readable phase under the hold, which is
    // the shape a slow runner leaves: a seal finished before the flush.
    // The round may reach `seal_bytes` and hand a seal of its own, which
    // a writer's join (room for the next freeze) lands past the hold: it is
    // landed before the hold, and the seal held is the one `seal` hands of
    // a table a few more keys keep from reading empty.
    let n = OS_KEYS;
    os_round(&mut db, &mut model, "a", n, OS_KEYS / 2);
    db.settle().unwrap();
    os_round(&mut db, &mut model, "a2", n + OS_KEYS / 2, 100);
    let polls = db.seal_waits().readable_held;
    db.hold_readable_landing(true);
    db.seal().unwrap();
    assert!(db.in_flight().0, "{tag}: the seal held is in flight");
    common::wait_past("the first seal's readable phase held", polls, || {
        db.seal_waits().readable_held
    });
    os_round(&mut db, &mut model, "b", n + OS_KEYS / 2 + 100, 100);
    db.tear_next_slot_write();
    let answers = [
        db.flush().err().map(|e| e.to_string()),
        db.settle().err().map(|e| e.to_string()),
    ];
    db.hold_readable_landing(false);
    // The tear fires only at a slot written while a drain's slot is owed
    // its fdatasync, and a drain leaves one owed only at its own landing:
    // a tear means the drain wrote two slots, one per seal.
    assert!(
        answers
            .iter()
            .flatten()
            .any(|e| e.contains("a test tore this manifest slot write")),
        "{tag}: no drain landed a second seal over an owed slot; the case was not reached: \
         {answers:?}"
    );
    copy_live(&db, &d, &c);
    drop(db);
    let failures = os_check_all(&[(c.clone(), "after the torn write".into())], &model, &opts);
    assert!(
        failures.is_empty(),
        "{tag}: the store after a torn second seal's slot over an owed slot: {failures:?}; \
         answers {answers:?}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_second_seals_slot_torn_over_an_owed_slot_is_not_named_durable_by_the_owed_sync() {
    a_torn_second_seal_slot("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_second_seals_slot_torn_over_an_owed_slot_is_not_named_durable_by_the_owed_sync_under_a_cipher()
{
    a_torn_second_seal_slot("cipher", under_cipher());
}

/// A store of format 2 (v0.1.0's) opens with both slots rewritten in this
/// version, the newest first, so the slot the store was read from
/// stands until the other is durable and a write the device tears leaves
/// it for the next open. Built with the other slot torn already -- a
/// publish of the older writer a power cut cut short -- so the slot read
/// is the only manifest on the device. Plain only: a store under a cipher
/// seals its slots and has none from before the flags.
#[test]
fn an_upgrade_never_writes_first_over_the_slot_the_store_was_read_from() {
    // A store of files: it writes slots naming segments by their files.
    let opts = os_opts(&common::files(base()));
    let d = scratch("os-upgrade-torn");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    os_round(&mut db, &mut model, "r0", 0, OS_KEYS);
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    let bytes: [Vec<u8>; 2] = [0, 1].map(|j| std::fs::read(d.join(OS_SLOTS[j])).unwrap());
    let seqs = [0, 1].map(|j| os_seq_of(&bytes[j]).unwrap_or(0));
    let newest = if seqs[0] > seqs[1] { 0 } else { 1 };
    let v3 = common::manifest_v3_of(&bytes[newest], seqs[newest] + 1);
    std::fs::write(d.join(OS_SLOTS[newest]), &v3).unwrap();
    std::fs::write(
        d.join(OS_SLOTS[1 - newest]),
        os_torn(&bytes[1 - newest], seqs[newest] + 2),
    )
    .unwrap();
    let refused = match Db::open(
        &d,
        Options {
            tear_open_slot_write: true,
            ..opts.clone()
        },
    ) {
        Ok(_) => panic!("the open answered Ok over a torn slot write"),
        Err(e) => e.to_string(),
    };
    assert!(
        refused.contains("a test tore this manifest slot write"),
        "the open failed for another reason: {refused}"
    );
    assert!(
        std::fs::read(d.join(OS_SLOTS[newest])).unwrap() == v3,
        "the slot the store was read from was written over before the other was durable"
    );
    let db = Db::open(&d, opts.clone()).expect("the store opens after the torn upgrade");
    for (k, v) in model.iter().step_by(37) {
        assert_eq!(read_vec(&db, k), vec![v.clone()], "after the torn upgrade");
    }
    drop(db);
    for slot in OS_SLOTS {
        assert_eq!(
            std::fs::read(d.join(slot)).unwrap()[8],
            4,
            "{slot} rewritten in this version"
        );
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A store's first publishes after a create or an open that wrote a slot
/// of its own, every slot write's crash states built and opened, and none
/// of them over the only manifest the device holds. `db` is that store, as
/// the create or the open handed it over, and `device` what the device held
/// of its slots before the open.
fn os_after_open(
    tag: &str,
    mut db: Db,
    k: &Path,
    device: [Vec<u8>; 2],
    mut model: BTreeMap<Vec<u8>, Vec<u8>>,
    opts: &Options,
) {
    let root = k.with_file_name(format!(
        "{}-crashes",
        k.file_name().unwrap().to_str().unwrap()
    ));
    let t = OsTracker::new(k, &root, device);
    db.watch_slot_writes(Some(os_watcher(t.clone())));
    let (mut states, mut failures) = (0, Vec::new());
    for r in 0..2u32 {
        os_round(
            &mut db,
            &mut model,
            &format!("after-{r}"),
            (60 + r) * OS_KEYS,
            OS_KEYS / 4,
        );
        OsTracker::arm(&t, true);
        db.flush().unwrap();
        OsTracker::arm(&t, false);
        db.settle().unwrap();
        let (n, f) = os_check_built(&t, &model, opts);
        states += n;
        failures.extend(f);
    }
    db.watch_slot_writes(None);
    drop(db);
    let t = OsTracker::taken(t);
    assert!(states > 0, "{tag}: no slot write was watched");
    assert!(
        t.bare.is_empty(),
        "{tag}: publishes {:?} were written over the only manifest the device held: {:?}",
        t.bare,
        t.writes
    );
    assert!(
        failures.is_empty(),
        "{tag}: {} of {states} crash states lost acknowledged commits:\n{}\nslot writes: {:?}",
        failures.len(),
        failures.join("\n"),
        t.writes
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A created store's slot is the one its first publishes keep off: the
/// other slot is an empty file until a publish writes it.
fn the_first_publish_after_create(tag: &str, base: Options) {
    let opts = os_opts(&base);
    let d = scratch(&format!("os-create-{tag}"));
    let db = Db::create(&d, opts.clone()).unwrap();
    let device = os_sync_slots(&d);
    assert!(
        os_seq_of(&device[0]).is_some() && os_seq_of(&device[1]).is_none(),
        "{tag}: a created store holds one manifest, in the first slot (the premise)"
    );
    os_after_open(tag, db, &d, device, BTreeMap::new(), &opts);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_first_publish_after_create_keeps_off_the_slot_create_wrote() {
    the_first_publish_after_create("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn the_first_publish_after_create_keeps_off_the_slot_create_wrote_under_a_cipher() {
    the_first_publish_after_create("cipher", under_cipher());
}

/// A process killed with an ordered run open leaves the run's temp file,
/// and the open rewrites its acknowledged batches as a piece, names it in
/// a slot and removes the temp file: that slot is the one the store's first
/// publishes keep off, since nothing else on the device holds the run.
/// Plain only: under a cipher a run's commits are in the log and its file
/// is never in the directory.
#[test]
fn an_open_that_recovers_a_run_keeps_the_slot_that_names_it() {
    let opts = os_opts(&base());
    let d = scratch("os-recover");
    let k = scratch("os-recover-kill");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    os_round(&mut db, &mut model, "r0", 0, OS_KEYS);
    db.flush().unwrap();
    db.settle().unwrap();
    // Above every key the store holds: an ordered run, its commits synced
    // in its own file under the default policy.
    for i in 0..4_000u32 {
        let key = format!("run-{i:06}").into_bytes();
        let v = format!("run-{i:08}-{}", "y".repeat(80)).into_bytes();
        db.append(&key, &v);
        model.insert(key, v);
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    os_copy(&d, &k);
    drop(db);
    assert!(
        open_run(&k),
        "the kill state holds the run's temp file (the premise)"
    );
    let device = os_sync_slots(&k);
    let db = Db::open(&k, opts.clone()).expect("the kill state opens");
    assert!(
        !open_run(&k),
        "the open recovered the run and removed its temp file (the premise)"
    );
    assert_eq!(
        read_vec(&db, b"run-003999"),
        vec![model[b"run-003999".as_slice()].clone()],
        "the run was recovered (the premise)"
    );
    os_after_open("recover", db, &k, device, model, &opts);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&k);
}

// ---------------------------------------------------------------------
// open-order: an open removes nothing until it has chosen the manifest
// slot that is the store and checked it against the directory, and it
// refuses, by name and with every file left as it found it, where what
// that slot names cannot be the store: a name the directory does not
// hold, no readable slot beside partitions only a manifest names, or a
// fall back past a slot that failed its check onto one beside a segment
// whose records neither it nor the log holds. Every state a crash leaves
// still opens -- a torn publish's slot is the one the open passes over,
// and what it named is swept as it always was.
// ---------------------------------------------------------------------

/// The words of each refusal, which a refusal further in -- a segment the
/// open fails to find once it has swept -- does not carry.
const OO_GONE: &str = "is missing from the directory";
const OO_KEYS: &str = "holds keys nothing the slot names";
const OO_NO_SLOT: &str = "no manifest slot can be read";

const OO_SLOTS: [&str; 2] = ["manifest", "manifest.alt"];

/// A slot's publish sequence, for either a plain or a sealed slot: both
/// carry it in the clear behind a nine-byte magic.
fn oo_seq(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < 25 || !bytes.starts_with(b"SUPDBMA") {
        return None;
    }
    Some(u64::from_le_bytes(bytes[9..17].try_into().unwrap()))
}

/// A plain slot's covered sequence and names, each with its pending flag,
/// of this version (`common::plain_slot`).
fn oo_names(bytes: &[u8]) -> (u64, Vec<(String, bool)>) {
    assert_eq!(&bytes[..9], b"SUPDBMAN\x04", "a plain slot of this version");
    let m = common::plain_slot(bytes).expect("a whole slot");
    (m.covered, m.names)
}

/// The two slots' paths, newest first by their sequence.
fn oo_by_age(d: &Path) -> [PathBuf; 2] {
    let seq = |s: &str| std::fs::read(d.join(s)).ok().and_then(|b| oo_seq(&b));
    if seq(OO_SLOTS[0]) >= seq(OO_SLOTS[1]) {
        [d.join(OO_SLOTS[0]), d.join(OO_SLOTS[1])]
    } else {
        [d.join(OO_SLOTS[1]), d.join(OO_SLOTS[0])]
    }
}

/// One byte of a slot changed inside what its check covers: the covered
/// sequence of a plain slot, a byte of a sealed one's ciphertext.
fn oo_damage(slot: &Path) {
    let mut b = std::fs::read(slot).unwrap();
    let at = if b.starts_with(b"SUPDBMAN") { 25 } else { 40 };
    b[at] ^= 0x5A;
    std::fs::write(slot, &b).unwrap();
}

/// The window a publish torn by a crash leaves, staged by hand: the slot
/// that does not hold the newest manifest written with the newest's bytes
/// under the next sequence, which its check refuses.
fn oo_tear_next(d: &Path) {
    let [newest, other] = oo_by_age(d);
    let mut b = std::fs::read(&newest).unwrap();
    let seq = oo_seq(&b).unwrap() + 1;
    b[9..17].copy_from_slice(&seq.to_le_bytes());
    std::fs::write(&other, &b).unwrap();
}

/// The open of `d` refused with `words`, every file left as it was.
fn oo_refused(d: &Path, opts: &Options, words: &str, tag: &str) {
    let before = files_of(d);
    match Db::open(d, opts.clone()) {
        Ok(_) => panic!("{tag}: the open answered Ok where it had to refuse ({words})"),
        Err(e) => assert!(
            e.to_string().contains(words),
            "{tag}: the refusal says why ({words}): {e}"
        ),
    }
    let after = files_of(d);
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>(),
        "{tag}: a refused open leaves the directory's names as they were"
    );
    assert!(
        before == after,
        "{tag}: a refused open leaves every file's bytes as they were"
    );
}

/// Every key of `model` reads its values, in `db`.
fn oo_holds(db: &Reader, model: &BTreeMap<Vec<u8>, Vec<Vec<u8>>>, tag: &str) {
    for (k, want) in model {
        assert_eq!(
            &read_vec(db, k),
            want,
            "{tag}: acknowledged key {} reads back",
            String::from_utf8_lossy(k)
        );
    }
}

/// An ordered load goes into a direct run and never into the log; the
/// flush closes it, the slot naming its segment is synced, and the run's
/// temp name is retired behind it. With that slot damaged, the slot
/// before it -- the birth slot -- names nothing, and the run's segment,
/// the only copy of its records, holds keys nothing it names holds. The
/// open refuses, and the store whose slot is put back opens whole.
///
/// And the same with the run's first key, or its last, written again after
/// the flush, by a commit the log holds and the store killed after it: the
/// replayed log holds that key, and is no holder of a run's records, which
/// in the clear never go to it. And the same over a segment flushed
/// before the run, which the slot before names: a segment that holds
/// keys, and none of them the run's. And a run of one key, whose segment
/// is no less the only copy of its record for holding one.
#[test]
fn a_flushed_run_is_not_lost_when_the_newest_slot_is_damaged_after_its_temp_retired() {
    for again in [None, Some(0), Some(1999)] {
        a_damaged_slot_over_a_flushed_run(again, false, 2000);
    }
    a_damaged_slot_over_a_flushed_run(None, true, 2000);
    a_damaged_slot_over_a_flushed_run(None, false, 1);
}

/// A run whose id stands below a segment the slot before names -- here the
/// creation's spare, id zero, which the run opens on after a shuffled load
/// was sealed under a higher id (`Options::run_spare`) -- landed durable by
/// the newest slot, its temp name retired. With that slot damaged the open
/// takes the slot before, which names the load's segment and not the run,
/// and the run's piece is the only holder of its records. The check of an
/// unnamed segment passed over every id below the slot's highest, and the
/// open answered `Ok` without the run; it refuses now.
#[test]
fn a_run_below_the_slots_ids_is_not_lost_when_the_newest_slot_is_damaged() {
    let d = scratch("oo-run-lowid");
    let c = scratch("oo-run-lowid-kill");
    // The run's flush leaves its segment a piece, so every file the slot
    // before names stands under the name that slot gives it.
    let opts = Options {
        partition_on_flush: false,
        flush_schedules: false,
        drain_names_partition: false,
        // A store of files: it reads which segments a slot names by their files.
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    // Shuffled, so the load goes through the log and a hashed table, and
    // its seal draws an id past the spare's.
    for i in 0..2000u32 {
        let k = format!("a-{:06}", (i * 7919) % 2000).into_bytes();
        db.put(&k, b"shuffled");
        model.insert(k, vec![b"shuffled".to_vec()]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // Ordered above every key: a run, on the spare made at the creation.
    for k in 0..2000u32 {
        db.append(key(k).as_bytes(), b"run");
        model.insert(key(k).into_bytes(), vec![b"run".to_vec()]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.close().unwrap();
    copy_closed(&d, &c);
    assert!(!open_run(&c), "premise: the run's temp name retired");
    let [newest, older] = oo_by_age(&c);
    let named = |p: &Path| oo_names(&std::fs::read(p).unwrap()).1;
    let old_names: Vec<String> = named(&older).into_iter().map(|(n, _)| n).collect();
    let low = seg_names(&c)
        .into_iter()
        .find(|n| !old_names.contains(n))
        .expect("premise: a segment only the newest slot names");
    let id = |n: &str| u64::from_str_radix(&n[4..12], 16).unwrap_or(u64::MAX);
    assert!(
        old_names.iter().any(|n| id(n) > id(&low)),
        "premise: the slot before names a segment above the run's id: {low} beside {old_names:?}"
    );
    let saved = std::fs::read(&newest).unwrap();
    oo_damage(&newest);
    oo_refused(&c, &opts, OO_KEYS, "run below");
    std::fs::write(&newest, &saved).unwrap();
    let db = Db::open(&c, opts).expect("the store with its slot put back opens");
    oo_holds(&db, &model, "run below, repaired");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&c);
}

/// The same run taken by an open after a crash and not by its own life's
/// close: the piece the open makes of it is named by the sequence the slot
/// before covers, which it goes on covering, and starts there. With the
/// slot that named it damaged, the piece is the only holder of its records
/// again, at that sequence and not past it, under an id below the ids the
/// slot names, and the log's gap is noted as a piece's (`cov-`). It is
/// refused by its last key; and once a merge has folded it in and a crash
/// left it behind, it is swept.
///
/// The piece stands over the last partition's range, as a run its own life
/// closed does.
#[test]
fn a_run_an_open_took_is_not_lost_when_that_opens_slot_is_damaged() {
    let d = scratch("oo-run-taken");
    let c = scratch("oo-run-taken-kill");
    let opts = Options {
        // Nothing publishes past the open's own slot.
        promote: false,
        flush_schedules: false,
        l0_trigger: 1000,
        // Two partitions of the load, so that the last begins at a key.
        partition_bytes: Some(64 << 10),
        ..common::files(base())
    };
    let merging = Options {
        flush_schedules: true,
        l0_trigger: 1,
        ..opts.clone()
    };
    let mut db = Db::create(&d, merging.clone()).unwrap();
    let mut model = BTreeMap::new();
    for i in 0..2000u32 {
        let k = format!("a-{:06}", (i * 7919) % 2000).into_bytes();
        db.put(&k, &[b's'; 100]);
        model.insert(k, vec![vec![b's'; 100]]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "premise: {:?}", db.levels());
    for k in 0..2000u32 {
        db.append(key(k).as_bytes(), b"run");
        model.insert(key(k).into_bytes(), vec![b"run".to_vec()]);
    }
    db.commit().unwrap();
    db.crash();
    assert!(open_run(&d), "premise: the run is a crash's");
    Db::open(&d, opts.clone()).unwrap().crash();
    copy_closed(&d, &c);
    assert!(!open_run(&c), "premise: the open took the run");
    assert!(
        files_of(&c).keys().any(|n| n.starts_with("cov-")),
        "premise: the run's range is noted"
    );
    let [newest, older] = oo_by_age(&c);
    let (cov, old_names) = oo_names(&std::fs::read(&older).unwrap());
    let old_names: Vec<String> = old_names.into_iter().map(|(n, _)| n).collect();
    let segs = seg_names(&c);
    let taken: Vec<&String> = segs.iter().filter(|n| !old_names.contains(n)).collect();
    let [taken] = taken[..] else {
        panic!("premise: one segment the older slot does not name: {taken:?}")
    };
    let field = |n: &str, i: usize| {
        n.trim_end_matches(".sup")
            .split('-')
            .nth(i)
            .unwrap()
            .to_string()
    };
    let num = |n: &str, i| field(n, i).parse::<u64>().unwrap();
    assert!(
        num(taken, 2) == cov && old_names.iter().any(|n| num(n, 1) > num(taken, 1)),
        "premise: {taken} ends where the slot before does, {cov}, below {old_names:?}"
    );
    let last = old_names.iter().find(|n| field(n, 4).is_empty()).unwrap();
    assert!(
        taken.starts_with("pcs-")
            && field(taken, 3) == field(last, 3)
            && field(taken, 4).is_empty(),
        "{taken} stands over the last range, {last}"
    );
    let saved = std::fs::read(&newest).unwrap();
    oo_damage(&newest);
    oo_refused(&c, &opts, OO_KEYS, "run taken");
    std::fs::write(&newest, &saved).unwrap();
    let db = Db::open(&c, opts.clone()).expect("the store with its slot put back opens");
    oo_holds(&db, &model, "run taken, repaired");
    drop(db);
    // Folded in by a merge, and its file back as a crash before the unlink
    // leaves it.
    let piece = std::fs::read(c.join(taken)).unwrap();
    let mut db = Db::open(&c, merging).unwrap();
    db.put(b"z", b"z");
    model.insert(b"z".to_vec(), vec![b"z".to_vec()]);
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    assert!(!c.join(taken).exists(), "premise: the merge took {taken}");
    std::fs::write(c.join(taken), piece).unwrap();
    let db = Db::open(&c, opts).expect("a merge's input left behind is no loss");
    assert!(!c.join(taken).exists(), "{taken} is swept");
    oo_holds(&db, &model, "run taken, merged");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&c);
}

/// A store under `opts`, of one batch of `n` shuffled keys that passes
/// `seal_bytes`, sealed behind the writer and its landing's slot on the
/// device; the keys' values are `v`, and `model` takes them.
fn oo_sealed_behind(db: &mut Db, d: &Path, n: u32, v: u8, model: &mut SsModel) {
    let covered = || {
        let newest = std::fs::read(&oo_by_age(d)[0]).unwrap();
        // A sealed slot tells its own sequence alone.
        let sealed = || oo_seq(&newest).unwrap_or(0);
        common::plain_slot(&newest).map_or_else(sealed, |m| m.covered)
    };
    let was = covered();
    for i in 0..n {
        let k = key((i * 7919) % n).into_bytes();
        db.put(&k, &[v; 100]);
        model.insert(k, vec![vec![v; 100]]);
    }
    db.commit().unwrap();
    common::wait_past("the seal's slot", was, covered);
    wait_for("the landing past its slot's sync", || !db.in_flight().0);
}

/// A log that holds its commits drops the ones a landing's slot covers,
/// and a `sync` after it promises them with nothing in the log to say so:
/// the call leaves the log's last page naming the sequence that slot
/// covers (`Wal::name_covered`). With that slot damaged, the slot before
/// covers none of them and the seal's segment reads as one a crash left
/// ahead of its slot; the open refuses, where it answered the store
/// without the synced commits and removed the segment. Over a store of one
/// seal, and over updates of a load a flush put down. A `flush` needs no
/// such word: its drain leaves both slots covering what it promised, or
/// the slot before naming a file the drain retired, so the open that passes
/// the newest over holds every key or refuses.
///
/// In the clear and under a cipher, whose log's pages carry the word in the
/// clear too. The write of the word that fails is that `sync`'s error and
/// no later one's: nothing the log holds was changed, and the next `sync`
/// writes it.
#[test]
fn what_a_sync_promised_of_a_held_log_is_not_lost_when_the_newest_slot_is_damaged() {
    const N: u32 = 20_000;
    for case in [
        ("held-new", false, false, true),
        ("held-over", true, false, true),
        ("held-flush-new", false, true, true),
        ("held-flush", true, true, true),
        ("held-flush-shaped-new", false, true, false),
        ("held-flush-shaped", true, true, false),
    ]
    .into_iter()
    .flat_map(|case| {
        std::iter::once(("clear", base()))
            .chain(cipher_arm())
            .map(move |arm| (case, arm))
    }) {
        let ((tag, loaded, flush, quiet), (arm, base)) = case;
        let sealed = arm != "clear";
        let tag = &format!("{tag}-{arm}");
        let d = scratch(&format!("oo-{tag}"));
        let c = scratch(&format!("oo-{tag}-kill"));
        let opts = Options {
            sync: SyncPolicy::Explicit,
            direct_ingest: false,
            seal_bytes: 1 << 20,
            l0_trigger: 1000,
            // Nothing renames what the slot before names.
            promote: !quiet,
            flush_schedules: !quiet,
            ..common::files(base)
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut model = BTreeMap::new();
        if loaded {
            oo_sealed_behind(&mut db, &d, N, b'a', &mut model);
            db.flush().unwrap();
            db.settle().unwrap();
        }
        if flush {
            for i in (0..N).step_by(7) {
                db.put(key(i).as_bytes(), b"f");
                model.insert(key(i).into_bytes(), vec![b"f".to_vec()]);
            }
            db.commit().unwrap();
            db.flush().unwrap();
        } else {
            oo_sealed_behind(&mut db, &d, N, b'b', &mut model);
            db.fail_next_wal_write(5);
            let e = db.sync().unwrap_err();
            assert!(e.to_string().contains("log's write failed"), "{tag}: {e}");
            db.sync().expect("a failure of the word alone is not kept");
        }
        copy_live(&db, &d, &c);
        if flush {
            drop(db);
            oo_damage(&oo_by_age(&c)[0]);
            let found = files_of(&c);
            match Db::open(&c, opts) {
                Ok(db) => oo_holds(&db, &model, tag),
                Err(e) => {
                    assert!(e.to_string().contains("nothing was removed"), "{tag}: {e}");
                    assert!(files_of(&c) == found, "{tag}: a refusal leaves the files");
                }
            }
            continue;
        }
        let dropped = db.wal_held().dropped;
        assert!(dropped >= 100 * u64::from(N), "{tag}: premise: {dropped}");
        drop(db);
        let [newest, older] = oo_by_age(&c);
        if !sealed {
            let (cov_new, _) = oo_names(&std::fs::read(&newest).unwrap());
            let (cov_old, old_names) = oo_names(&std::fs::read(&older).unwrap());
            assert!(
                cov_old < cov_new
                    && old_names.is_empty() != loaded
                    && old_names.iter().all(|(n, _)| c.join(n).exists()),
                "{tag}: premise: the slot before covers less, its files in place: \
                 {old_names:?} at {cov_old} beside {cov_new}"
            );
        }
        let saved = std::fs::read(&newest).unwrap();
        oo_damage(&newest);
        oo_refused(&c, &opts, "was on the device", tag);
        std::fs::write(&newest, &saved).unwrap();
        let db = Db::open(&c, opts).expect("the store with its slot put back opens");
        oo_holds(&db, &model, tag);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&c);
    }
}

/// The forms a store takes that a test of a damaged slot runs over: of
/// files and in one file, each in the clear and under a cipher.
fn oo_forms() -> Vec<(String, Options)> {
    let arms = std::iter::once(("clear", base())).chain(cipher_arm());
    arms.flat_map(|(arm, o)| {
        [("files", false), ("one", true)].map(|(form, one_file)| {
            let o = Options {
                one_file,
                ..o.clone()
            };
            (format!("{arm}-{form}"), o)
        })
    })
    .collect()
}

/// The newest slot of `d` damaged: the open is refused with `words`, and
/// the store opens whole once the slot is put back.
fn oo_refused_then_whole(d: &Path, opts: &Options, words: &str, model: &SsModel, tag: &str) {
    let newest = &oo_by_age(d)[0];
    let saved = std::fs::read(newest).unwrap();
    oo_damage(newest);
    oo_refused(d, opts, words, tag);
    std::fs::write(newest, &saved).unwrap();
    let db = Db::open(d, opts.clone()).expect("the store with its slot put back opens");
    oo_holds(&db, model, tag);
    db.crash();
}

/// The newest slot of `d` damaged: the open answers the store whole, where
/// the commits stand without that slot, or is refused, and the store opens
/// whole once the slot is put back.
fn oo_refused_or_whole(d: &Path, opts: &Options, model: &SsModel, tag: &str) {
    let newest = &oo_by_age(d)[0];
    let saved = std::fs::read(newest).unwrap();
    oo_damage(newest);
    let db = Db::open(d, opts.clone()).unwrap_or_else(|_| {
        std::fs::write(newest, &saved).unwrap();
        Db::open(d, opts.clone()).expect("the store with its slot put back opens")
    });
    oo_holds(&db, model, tag);
    db.crash();
}

/// The word a `sync` leaves in the log of what the slot covers
/// (`Wal::name_covered`) is left whatever stands between the seal and the
/// `sync`: a reopen, whose life takes the slot as what is covered and has
/// written nothing, or a commit of a frame of its own, which moves what the
/// log's syncs cover past the slot.
#[test]
fn a_sync_after_a_reopen_or_a_later_commit_names_what_the_slot_covers() {
    for (form, base) in oo_forms() {
        for reopened in [true, false] {
            let tag = &format!("word-{form}-{reopened}");
            let d = scratch(&format!("oo-{tag}"));
            let opts = Options {
                sync: SyncPolicy::Explicit,
                direct_ingest: false,
                promote: false,
                flush_schedules: false,
                ..base.clone()
            };
            let mut db = Db::create(&d, opts.clone()).unwrap();
            let mut model = SsModel::new();
            let mut put = |db: &mut Db, i: u32| {
                db.put(key(i).as_bytes(), b"synced");
                model.insert(key(i).into_bytes(), vec![b"synced".to_vec()]);
            };
            for i in (0..13).rev() {
                put(&mut db, i);
            }
            db.commit().unwrap();
            db.seal().unwrap();
            db.settle().unwrap();
            if reopened {
                db.crash();
                db = Db::open(&d, opts.clone()).unwrap();
            } else {
                put(&mut db, 13);
                db.commit().unwrap();
            }
            db.sync().unwrap();
            db.crash();
            // A commit's own frame stands past a gap where the slot before
            // is taken, which is refused before the page's word is asked.
            let words = ["wal sequence gap", "was on the device"][usize::from(reopened)];
            oo_refused_then_whole(&d, &opts, words, &model, tag);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// Every call whose `Ok` is durability leaves in the log what the slot on
/// the device covers (`Wal::name_covered`): with that slot damaged the one
/// before it is refused, and not answered without the commits, the records
/// of a run of ordered ingest among them, which no log file holds and whose
/// temp name retired. Over a store that goes on after a reopen too, and over
/// a drop after the call, which promises nothing and takes nothing back.
#[test]
fn a_call_that_promises_durability_names_what_the_slot_covers() {
    for (form, base) in oo_forms() {
        for call in ["sync", "flush", "close", "checkpoint"] {
            if call == "checkpoint" && !form.starts_with("clear") {
                continue;
            }
            for (at, sync) in [SyncPolicy::Explicit, SyncPolicy::EveryN(1000)]
                .into_iter()
                .enumerate()
            {
                for (direct_puts, reopened) in
                    [(true, false), (true, true), (false, false), (false, true)]
                {
                    let tag = &format!("promise-{form}-{call}-{at}-{direct_puts}-{reopened}");
                    let root = scratch(&format!("oo-{tag}"));
                    std::fs::create_dir_all(&root).unwrap();
                    let d = root.join("store");
                    let opts = Options {
                        sync,
                        direct_puts,
                        ..base.clone()
                    };
                    let mut db = Db::create(&d, opts.clone()).unwrap();
                    let mut model = SsModel::new();
                    let mut put = |db: &mut Db, is: std::ops::Range<u32>| {
                        for i in is {
                            db.put(key(i).as_bytes(), b"kept");
                            model.insert(key(i).into_bytes(), vec![b"kept".to_vec()]);
                        }
                        db.commit().unwrap();
                    };
                    put(&mut db, 0..17);
                    if reopened {
                        db.close().unwrap();
                        db = Db::open(&d, opts.clone()).unwrap();
                        put(&mut db, 17..34);
                    }
                    match call {
                        "sync" => db.sync().unwrap(),
                        "flush" => db.flush().unwrap(),
                        "checkpoint" => db.checkpoint(root.join("copy")).unwrap(),
                        _ => {}
                    }
                    if call == "close" {
                        db.close().unwrap();
                    } else {
                        drop(db);
                    }
                    let stores = [
                        Some(&d),
                        (call == "checkpoint").then_some(&root.join("copy")),
                    ]
                    .map(|p| p.cloned());
                    for d in stores.into_iter().flatten() {
                        oo_refused_or_whole(&d, &opts, &model, tag);
                    }
                    let _ = std::fs::remove_dir_all(&root);
                }
            }
        }
    }
}

/// A run an open took into a piece, noted by its range, whose temp name
/// stands beside both: a kill between the note and the name's unlink, or a
/// cut that lost the unlink. The slot that names the piece damaged, the slot
/// before it names none, and the range is no answer to where the run is: it
/// is taken again from its temp name, by that open and the ones after it.
/// Where the temp name is gone, or holds less than the range says, the open
/// is refused with every file as found; and with no slot damaged the store
/// opens whole, the run in it once.
#[test]
fn a_run_taken_by_an_open_is_taken_again_where_the_slot_taken_names_none_of_it() {
    use std::os::unix::fs::MetadataExt;
    for one_file in [false, true] {
        for sync in [SyncPolicy::Always, SyncPolicy::EveryN(1000)] {
            for case in ["again", "gone", "swept", "short", "whole"] {
                let tag = &format!("range-{one_file}-{}-{case}", sync == SyncPolicy::Always);
                let d = scratch(&format!("oo-{tag}"));
                let opts = Options {
                    sync,
                    direct_puts: true,
                    one_file,
                    ..base()
                };
                let mut db = Db::create(&d, opts.clone()).unwrap();
                let mut model = SsModel::new();
                for i in 0..17 {
                    db.put(key(i).as_bytes(), b"kept");
                    model.insert(key(i).into_bytes(), vec![b"kept".to_vec()]);
                }
                db.commit().unwrap();
                db.sync().unwrap();
                db.crash();
                let of = |p: &str, e: &str| -> Vec<String> {
                    let mut v: Vec<String> = std::fs::read_dir(&d)
                        .unwrap()
                        .map(|f| f.unwrap().file_name().into_string().unwrap())
                        .filter(|n| n.starts_with(p) && n.ends_with(e))
                        .filter(|n| std::fs::metadata(d.join(n)).unwrap().len() > 0)
                        .collect();
                    v.sort();
                    v
                };
                let runs = of("direct-", ".tmp");
                assert_eq!(runs.len(), 1, "{tag}: premise: {runs:?}");
                let tmp = d.join(&runs[0]);
                let inode = std::fs::metadata(&tmp).unwrap().ino();
                Db::open(&d, opts.clone()).unwrap().crash();
                let covs = of("cov-", "");
                assert_eq!(covs.len(), 1, "{tag}: premise: {covs:?}");
                assert!(!tmp.exists(), "{tag}: premise: the open took it");
                // The run's own file, finished: what the temp name whose
                // unlink never landed is a name of.
                let segs = of("seg-", ".sup");
                assert_eq!(segs.len(), 1, "{tag}: premise: {segs:?}");
                let now = std::fs::metadata(d.join(&segs[0])).unwrap().ino();
                assert_eq!(now, inode, "{tag}: premise: finished where it lay");
                if case == "swept" && !one_file {
                    std::fs::remove_file(d.join(&segs[0])).unwrap();
                }
                if !["gone", "swept"].contains(&case) {
                    std::fs::hard_link(d.join(&segs[0]), &tmp).unwrap();
                }
                if case == "short" {
                    let (a, b) = covs[0][4..].split_once('-').unwrap();
                    let (a, b): (u64, u64) = (a.parse().unwrap(), b.parse().unwrap());
                    let to = format!("cov-{a:016}-{:016}", b + 5);
                    std::fs::rename(d.join(&covs[0]), d.join(to)).unwrap();
                }
                if case != "whole" {
                    oo_damage(&oo_by_age(&d)[0]);
                }
                match case {
                    "swept" if !one_file => oo_refused(&d, &opts, "holds 0 of its 17 records", tag),
                    "gone" | "swept" => {
                        oo_refused(&d, &opts, "neither does a run's temp name", tag)
                    }
                    "short" => oo_refused(&d, &opts, "holds 17 of its 22 records", tag),
                    _ => {
                        for _ in 0..3 {
                            let db = Db::open(&d, opts.clone()).expect(tag);
                            oo_holds(&db, &model, tag);
                            db.crash();
                            assert!(!tmp.exists(), "{tag}: the temp name goes");
                            assert_eq!(of("cov-", ""), covs, "{tag}: the range is noted");
                        }
                    }
                }
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
}

/// And under a cipher, where a run's file is in memory and no open finds one
/// to take or a range to note: what the run held is in the log as well. The
/// slot that names the run's segment damaged, killed at once or after an
/// open, the slot before it names none, and the store opens whole from the
/// log, by that open and the ones after it.
#[test]
#[cfg(target_os = "linux")]
#[cfg(feature = "cipher")]
fn a_run_under_a_cipher_is_read_from_the_log_where_the_slot_taken_names_none_of_it() {
    for one_file in [false, true] {
        for sync in [SyncPolicy::Always, SyncPolicy::EveryN(1000)] {
            for opened in [false, true] {
                let tag = &format!("sealed-{one_file}-{}-{opened}", sync == SyncPolicy::Always);
                let d = scratch(&format!("oo-range-{tag}"));
                let opts = Options {
                    sync,
                    direct_puts: true,
                    one_file,
                    ..under_cipher()
                };
                let mut db = Db::create(&d, opts.clone()).unwrap();
                let mut model = SsModel::new();
                for i in 0..17 {
                    db.put(key(i).as_bytes(), b"kept");
                    model.insert(key(i).into_bytes(), vec![b"kept".to_vec()]);
                }
                db.commit().unwrap();
                assert_eq!(db.direct_runs().0, 1, "{tag}: premise: a run");
                db.flush().unwrap();
                db.settle().unwrap();
                db.crash();
                if opened {
                    Db::open(&d, opts.clone()).unwrap().crash();
                }
                let runs = |n: &&String| n.starts_with("direct-") || n.starts_with("cov-");
                let files = files_of(&d);
                assert_eq!(files.keys().find(runs), None, "{tag}: premise");
                let [newest, older] = oo_by_age(&d);
                let len = |p: &Path| std::fs::metadata(p).unwrap().len();
                assert!(len(&newest) > len(&older), "{tag}: premise: it names more");
                oo_damage(&newest);
                for _ in 0..3 {
                    let db = Db::open(&d, opts.clone()).expect(tag);
                    assert_eq!(db.levels(), (0, 0), "{tag}: premise: no segment");
                    oo_holds(&db, &model, tag);
                    db.crash();
                }
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
}

/// A slot written before any log file had retired needs the store's first
/// one: with the slot that retired it damaged, the slot before is refused
/// and not answered without the commits a `sync` had covered in that file.
/// Over a slot a seal wrote, over a checkpoint's, which is written before
/// the store has a log file at all, and over the slots an open writes in
/// place of an older release's, whose store had retired some. And the same
/// stores loaded in runs of ordered ingest, which are refused or whole.
#[test]
fn a_slot_from_before_a_log_file_retired_is_not_taken_past_it() {
    for (form, base) in oo_forms() {
        for (from, runs) in ["seal", "checkpoint", "upgrade"]
            .into_iter()
            .flat_map(|f| [(f, false), (f, true)])
        {
            // A checkpoint is of a store in the clear alone, and the older
            // release's slot built here is of files.
            if from == "checkpoint" && !form.starts_with("clear")
                || from == "upgrade" && form != "clear-files"
            {
                continue;
            }
            let tag = &format!("retired-{form}-{from}-{runs}");
            let root = scratch(&format!("oo-{tag}"));
            std::fs::create_dir_all(&root).unwrap();
            let mut d = root.join("store");
            let opts = Options {
                sync: SyncPolicy::EveryN(1000),
                direct_ingest: runs,
                direct_puts: runs,
                seal_rotates_wal: true,
                seal_bytes: 40 << 10,
                l0_trigger: 1000,
                promote: false,
                flush_schedules: false,
                recycle_wal: false,
                ..base.clone()
            };
            let mut db = Db::create(&d, opts.clone()).unwrap();
            let mut model = SsModel::new();
            let mut put = |db: &mut Db, is: std::ops::Range<u32>| {
                let n = is.len();
                for j in 0..n as u32 {
                    let i = if runs { is.start + j } else { is.end - 1 - j };
                    db.put(key(i).as_bytes(), &[b'v'; 100]);
                    model.insert(key(i).into_bytes(), vec![vec![b'v'; 100]]);
                }
                db.commit().unwrap();
            };
            put(&mut db, 0..20);
            db.seal().unwrap();
            db.settle().unwrap();
            if from == "checkpoint" {
                db.checkpoint(root.join("copy")).unwrap();
                d = root.join("copy");
            }
            db.crash();
            if from == "upgrade" {
                let [newest, other] = oo_by_age(&d);
                let b = std::fs::read(&newest).unwrap();
                let v3 = common::manifest_v3_of(&b, oo_seq(&b).unwrap());
                std::fs::write(&newest, v3).unwrap();
                std::fs::remove_file(other).unwrap();
            }
            let mut db = Db::open(&d, opts.clone()).unwrap();
            put(&mut db, 20..70);
            db.sync().unwrap();
            let first = wal_names(&d);
            db.crash();
            let mut db = Db::open(&d, opts.clone()).expect("a store no slot of which is damaged");
            assert!(runs || first.len() == 1, "{tag}: premise: {first:?}");
            put(&mut db, 70..700);
            db.seal().unwrap();
            db.settle().unwrap();
            db.crash();
            if runs {
                // What a run held is in no log file: its piece says it.
                oo_refused_or_whole(&d, &opts, &model, tag);
                let _ = std::fs::remove_dir_all(&root);
                continue;
            }
            let left = wal_names(&d);
            assert!(!left.contains(&first[0]), "{tag}: premise: {left:?}");
            oo_refused_then_whole(&d, &opts, OO_LOG, &model, tag);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}

/// What a handle wrote into a shared table is in no log, and is durable by
/// the `flush` or the `sync` that seals it alone: with the slot that seal
/// wrote damaged, the open holds every key or refuses, with every file as
/// found, over a store of nothing else and over a load.
#[test]
fn what_a_handle_wrote_is_not_lost_when_the_newest_slot_is_damaged() {
    for (tag, loaded, sync) in [
        ("handle-flush-new", false, false),
        ("handle-flush", true, false),
        ("handle-sync-new", false, true),
        ("handle-sync", true, true),
    ] {
        let d = scratch(&format!("oo-{tag}"));
        let c = scratch(&format!("oo-{tag}-kill"));
        let opts = Options {
            sync: SyncPolicy::Unlogged,
            direct_ingest: false,
            atomicity: Atomicity::Write,
            shared_writers: true,
            scan_block_cache: false,
            upkeep: supdb::Upkeep::Inline,
            promote: false,
            flush_schedules: false,
            ..common::files(base())
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut model = BTreeMap::new();
        if loaded {
            for i in 0..500u32 {
                db.put(key(i).as_bytes(), b"load");
                model.insert(key(i).into_bytes(), vec![b"load".to_vec()]);
            }
            db.commit().unwrap();
            db.flush().unwrap();
        }
        let h = db.reader().unwrap();
        for i in (0..500u32).step_by(3) {
            assert!(h.put(key(i).as_bytes(), b"handle").unwrap(), "{tag}: room");
            model.insert(key(i).into_bytes(), vec![b"handle".to_vec()]);
        }
        if sync {
            db.sync().unwrap();
        } else {
            db.flush().unwrap();
        }
        drop(h);
        copy_live(&db, &d, &c);
        drop(db);
        let whole = scratch(&format!("oo-{tag}-whole"));
        copy_closed(&c, &whole);
        let db = Db::open(&whole, opts.clone()).unwrap();
        oo_holds(&db, &model, tag);
        drop(db);
        oo_damage(&oo_by_age(&c)[0]);
        let found = files_of(&c);
        match Db::open(&c, opts) {
            Ok(db) => oo_holds(&db, &model, tag),
            Err(e) => {
                eprintln!("{tag}: {e}");
                assert!(files_of(&c) == found, "{tag}: a refusal leaves the files");
            }
        }
        for d in [&d, &c, &whole] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// A fall back whose log has a gap where the newer slot covered it is
/// refused before the open removes the segment that fills the gap, under
/// the policies that sync nothing at an open too: the first log file
/// retired, which the creation's slot needs (`Db::log_refusal`), and the
/// first log file standing with the frames a held log dropped missing from
/// it, which the walk ahead of the sweep meets
/// (`Db::log_named_past_runs`). Each refused with every file as found, and
/// whole once the slot is put back. The retired file's refusal does not
/// need the later file to hold a frame, which leaves no gap to meet.
#[test]
fn a_fallback_over_a_gap_in_the_log_is_refused_before_anything_is_removed() {
    for case in ["retired", "retired-empty", "dropped"] {
        let d = scratch(&format!("oo-gap-{case}"));
        let c = scratch(&format!("oo-gap-{case}-kill"));
        let opts = Options {
            sync: if case == "dropped" {
                SyncPolicy::Explicit
            } else {
                SyncPolicy::EveryN(u32::MAX)
            },
            direct_ingest: false,
            recycle_wal: false,
            seal_bytes: 1 << 20,
            l0_trigger: 1000,
            promote: false,
            ..common::files(base())
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut model = BTreeMap::new();
        oo_sealed_behind(&mut db, &d, 20_000, b'a', &mut model);
        let first = |d: &Path| d.join("wal-00000000").exists();
        if case != "dropped" {
            wait_for("the first log file's retirement", || !first(&d));
        }
        if case != "retired-empty" {
            for i in 0..3u32 {
                let k = format!("late-{i}").into_bytes();
                db.put(&k, b"l");
                db.commit().unwrap();
                model.insert(k, vec![b"l".to_vec()]);
            }
        }
        if case == "dropped" {
            db.sync().unwrap();
        }
        copy_live(&db, &d, &c);
        drop(db);
        assert_eq!(first(&c), case == "dropped", "{case}: premise");
        let [newest, older] = oo_by_age(&c);
        let older = std::fs::read(&older).unwrap();
        assert_eq!(oo_seq(&older), Some(0), "{case}: premise: the creation's");
        let saved = std::fs::read(&newest).unwrap();
        oo_damage(&newest);
        let words = if case == "dropped" {
            "wal sequence gap"
        } else {
            OO_LOG
        };
        oo_refused(&c, &opts, words, case);
        std::fs::write(&newest, &saved).unwrap();
        let db = Db::open(&c, opts).expect("the store with its slot put back opens");
        oo_holds(&db, &model, case);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&c);
    }
}

/// A store whose ordered load goes into a run and whose flush's drain,
/// with nothing to promote by link (`Options::promote` off), merges the
/// run's piece into the store's partitions, and the slots that drain
/// leaves: the slot the drain left owed its fdatasync synced before the
/// merge starts, so the slot before the merge's landing names the run's
/// piece, and the merge's landing retires its temp name.
/// What `oo_merged_run` leaves: the closed store's copy, its options, the
/// bytes of the slot it was born with, and every key it acknowledged.
struct OoMerged {
    c: PathBuf,
    opts: Options,
    birth: Vec<u8>,
    model: BTreeMap<Vec<u8>, Vec<Vec<u8>>>,
}

fn oo_merged_run(tag: &str) -> OoMerged {
    let d = scratch(&format!("oo-merge-run-{tag}"));
    let c = scratch(&format!("oo-merge-run-{tag}-kill"));
    let opts = Options {
        promote: false,
        // A store of files: it lists the segments by their names and reads
        // and damages the slot files.
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let [birth, _] = oo_by_age(&d);
    let birth = std::fs::read(birth).unwrap();
    let mut model = BTreeMap::new();
    for k in 0..2000u32 {
        db.append(key(k).as_bytes(), b"acked");
        model.insert(key(k).into_bytes(), vec![b"acked".to_vec()]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.close().unwrap();
    copy_closed(&d, &c);
    let _ = std::fs::remove_dir_all(&d);
    assert!(!open_run(&c), "premise: the run's temp name retired");
    let segs = seg_names(&c);
    assert!(
        !segs.is_empty()
            && segs
                .iter()
                .all(|n| SegmentWriter::merge_end_of(&c.join(n)).unwrap().is_some()),
        "premise: every segment is a merge's output: {segs:?}"
    );
    OoMerged {
        c,
        opts,
        birth,
        model,
    }
}

/// The sequence each merge's output in `d` says it covers, by name.
fn oo_merge_ends(d: &Path) -> Vec<(String, u64)> {
    seg_names(d)
        .into_iter()
        .filter_map(|n| {
            SegmentWriter::merge_end_of(&d.join(&n))
                .unwrap()
                .map(|e| (n, e))
        })
        .collect()
}

/// A merge starts only over segments a slot on the device names durable,
/// so no merge's output stands past what the slot before its landing
/// covers. The flush's merge here folds a run's piece that only the slot
/// the drain left owed its fdatasync named; the merge's landing wrote over
/// that slot and retired the run's temp name behind its own, and with
/// that slot damaged the slot before -- the birth slot -- named nothing,
/// the merge's output, the only copy of the run's records, stood past it,
/// and the open swept it as a seal's and answered `Ok` over an empty
/// store. The drain's slot is synced before the merge now: the slot before
/// covers the output's sequence and names the run's piece, which the merge
/// removed, and the open refuses by that name.
#[test]
fn a_merge_over_a_run_starts_only_once_a_slot_on_the_device_names_the_run() {
    let OoMerged { c, opts, model, .. } = oo_merged_run("named");
    let [newest, older] = oo_by_age(&c);
    let (covered, names) = oo_names(&std::fs::read(&older).unwrap());
    let ends = oo_merge_ends(&c);
    assert!(
        ends.iter().all(|(_, e)| *e <= covered),
        "no merge's output stands past the slot before its landing, covering {covered}: {ends:?}"
    );
    assert!(
        names.iter().any(|(n, _)| !c.join(n).exists()),
        "the slot before names the run's piece, which the merge removed: {names:?}"
    );
    let saved = std::fs::read(&newest).unwrap();
    oo_damage(&newest);
    oo_refused(&c, &opts, OO_GONE, "merge over a run");
    std::fs::write(&newest, &saved).unwrap();
    let db = Db::open(&c, opts).expect("the store with its slot put back opens");
    oo_holds(&db, &model, "merge over a run, repaired");
    drop(db);
    let _ = std::fs::remove_dir_all(&c);
}

/// The drain's owed slot, synced at the merge's start, fails its
/// fdatasync: the flush answers it, the merge does not start, and the
/// failure is kept (`Db::lost`): the slot was never known durable, and a
/// sync of it again answers `Ok` over pages Linux marked clean, so no
/// merge starts over the run's piece and no slot is written from there.
/// Every flush, commit, `sync` and `settle` after it answers it, and the
/// store as the close leaves it opens with every acknowledged commit --
/// over the failed slot as the page cache holds it, and over the slot
/// before it where the failed one is damaged. Once the next flush wrote
/// the slot again and merged the run.
#[test]
fn a_failed_owed_slot_sync_at_a_merges_start_is_kept_and_starts_no_merge() {
    a_failed_owed_slot_sync_at_a_merges_start("files", common::files(base()));
}

/// The same failure, read for what a `sync` answers after it (`Db::sync`):
/// the failure, as every call after it answers, and a commit after it is
/// refused whole; the store as a crash leaves it, the slot whose sync
/// failed damaged as the device may have left it, opens to every commit
/// acknowledged before the failure, since nothing was retired behind that
/// slot. Once a slot's failed fdatasync was read as reaching nothing a
/// sync promises, and the commits and the sync after it answered `Ok`.
#[test]
fn a_sync_after_a_failed_owed_slot_sync_at_a_merges_start_answers_it() {
    a_failed_owed_slot_sync_at_a_merges_start("default", base());
}

fn a_failed_owed_slot_sync_at_a_merges_start(tag: &str, base: Options) {
    let d = scratch(&format!("oo-merge-failsync-{tag}"));
    let c = scratch(&format!("oo-merge-failsync-{tag}-kill"));
    let opts = Options {
        promote: false,
        ..base
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    assert_eq!(
        db.stats().one.is_some(),
        opts.one_file,
        "premise: the store is kept in one file exactly where its options say"
    );
    let mut model = BTreeMap::new();
    for k in 0..2000u32 {
        db.append(key(k).as_bytes(), b"acked");
        model.insert(key(k).into_bytes(), vec![b"acked".to_vec()]);
    }
    db.commit().unwrap();
    db.fail_next_slot_sync();
    let words = "a test failed this manifest slot's fdatasync";
    kept_for(
        db.flush(),
        words,
        &format!("{tag}: the flush whose merge would start"),
    );
    assert!(
        oo_merge_ends(&d).is_empty(),
        "{tag}: premise: no merge started over the failed slot: {:?}",
        seg_names(&d)
    );
    // Below the run's keys, through the log: refused whole.
    for k in 0..100u32 {
        db.put(format!("after-{k:06}").as_bytes(), b"later");
    }
    kept_for(db.commit(), words, &format!("{tag}: a commit after it"));
    kept_for(db.sync(), words, &format!("{tag}: a sync after it"));
    kept_for(db.flush(), words, &format!("{tag}: a flush after it"));
    kept_for(db.settle(), words, &format!("{tag}: a settle after it"));
    assert!(
        oo_merge_ends(&d).is_empty(),
        "{tag}: a merge started after the failure: {:?}",
        seg_names(&d)
    );
    drop(db);
    copy_closed(&d, &c);
    let db = Db::open(&c, opts.clone()).expect("the store opens over the failed slot");
    oo_holds(
        &db,
        &model,
        &format!("{tag}: the store as the close left it"),
    );
    for k in [0u32, 99] {
        assert!(
            read_vec(&db, format!("after-{k:06}").as_bytes()).is_empty(),
            "{tag}: a write refused after the failure reads"
        );
    }
    drop(db);
    copy_closed(&d, &c);
    let [newest, _] = oo_by_age(&c);
    oo_damage(&newest);
    let db = Db::open(&c, opts).expect("the store opens over the damaged slot");
    oo_holds(&db, &model, &format!("{tag}: the failed slot damaged"));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&c);
}

/// The crash window of a merge over a run: the flush's drain leaves its
/// merge to the background (`Options::partition_on_flush` off), the
/// merge's outputs are written and renamed into place and its landing
/// held, and the store is copied there. The drain's slot, which alone
/// names the run's piece, is synced before the merge starts and not left
/// owed for after the answer, the test's hold of an owed slot counting
/// none; so the slot on the device covers every merge output the copy
/// holds, no output stands past it, and the open takes the run whole.
#[test]
fn an_open_finds_no_merge_in_the_crash_window_past_its_slot() {
    let d = scratch("oo-merge-window");
    let c = scratch("oo-merge-window-kill");
    let opts = Options {
        promote: false,
        partition_on_flush: false,
        flush_schedules: true,
        // A store of files: it copies the directory's files and lists the
        // merge's outputs by their names.
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    for k in 0..2000u32 {
        db.append(key(k).as_bytes(), b"acked");
        model.insert(key(k).into_bytes(), vec![b"acked".to_vec()]);
    }
    db.commit().unwrap();
    db.hold_owed_slot(true);
    db.hold_merge_landing(true);
    db.flush().unwrap();
    // Read, and the hold let go before anything is asserted of it: a slot
    // left owed parks the segment work at the hold.
    let owed = db.owed_slots_held();
    db.hold_owed_slot(false);
    wait_for("the merge's outputs written, its landing held", || {
        db.merge_waits_at_landing()
    });
    copy_live(&db, &d, &c);
    db.hold_merge_landing(false);
    db.close().unwrap();
    assert_eq!(
        owed, 0,
        "the slot naming the merge's run is on the device before the merge starts"
    );
    let ends = oo_merge_ends(&c);
    assert!(
        !ends.is_empty(),
        "premise: the copy holds the merge's outputs"
    );
    let [newest, _] = oo_by_age(&c);
    let (covered, names) = oo_names(&std::fs::read(&newest).unwrap());
    assert!(
        ends.iter().all(|(n, _)| !names.iter().any(|(m, _)| m == n)),
        "premise: no slot names the unlanded merge's outputs: {names:?}"
    );
    assert!(
        ends.iter().all(|(_, e)| *e <= covered),
        "no merge's output stands past the slot, covering {covered}: {ends:?}"
    );
    let db = Db::open(&c, opts).expect("the merge's crash window opens");
    oo_holds(&db, &model, "merge's crash window");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&c);
}

/// The open holds a merge's output past the slot it takes to the output's
/// last key, as it holds a run's piece, where a seal's is swept: no crash
/// leaves one there, so the slot fell back past the one that named it.
/// The state the engine left before a merge waited for its inputs to be
/// named durable, built by hand: the merge over a run above, the slot
/// before its landing as it stood at the store's birth, naming nothing,
/// and the newest slot damaged. The open refuses by the output's keys. The
/// note is what it reads: the same outputs with their notes taken out --
/// a merge's output an engine from before the note wrote -- are a seal's to
/// it, and what refuses is the word the flush left in the log.
#[test]
fn a_merge_output_past_the_slot_is_held_by_its_last_key() {
    let OoMerged {
        c,
        opts,
        birth,
        model,
    } = oo_merged_run("past");
    let [newest, older] = oo_by_age(&c);
    std::fs::write(&older, &birth).unwrap();
    let (covered, _) = oo_names(&birth);
    let ends = oo_merge_ends(&c);
    assert!(
        ends.iter().all(|(_, e)| *e > covered),
        "premise: every merge's output stands past the birth slot's {covered}: {ends:?}"
    );
    let saved = std::fs::read(&newest).unwrap();
    oo_damage(&newest);
    oo_refused(&c, &opts, OO_KEYS, "merge output past the slot");
    // The control: the notes out, each output a seal's to the open.
    let k = scratch("oo-merge-run-past-nonote");
    copy_closed(&c, &k);
    for (n, _) in &ends {
        let mut b = std::fs::read(k.join(n)).unwrap();
        b[2048..2048 + 24].fill(0);
        std::fs::write(k.join(n), &b).unwrap();
    }
    oo_refused(
        &k,
        &opts,
        "the log's history ends",
        "outputs without a note",
    );
    let _ = std::fs::remove_dir_all(&k);
    std::fs::write(&newest, &saved).unwrap();
    let db = Db::open(&c, opts).expect("the store with its slot put back opens");
    oo_holds(&db, &model, "merge output past the slot, repaired");
    drop(db);
    let _ = std::fs::remove_dir_all(&c);
}

fn a_damaged_slot_over_a_flushed_run(again: Option<u32>, below: bool, n: u32) {
    let d = scratch(&format!("oo-run-{again:?}-{below}-{n}"));
    let c = scratch(&format!("oo-run-{again:?}-{below}-{n}-kill"));
    // Below, the run's flush leaves its segment a piece, so the partition
    // the slot before names stands under the name that slot gives it.
    let opts = Options {
        partition_on_flush: !below,
        flush_schedules: !below,
        drain_names_partition: !below,
        // A store of files: it reads which segments a slot names by their files.
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    if below {
        for k in 0..2000u32 {
            let k = format!("a-{k:06}").into_bytes();
            db.append(&k, b"below");
            model.insert(k, vec![b"below".to_vec()]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    }
    for k in 0..n {
        db.append(key(k).as_bytes(), b"acked");
        model.insert(key(k).into_bytes(), vec![b"acked".to_vec()]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    if let Some(k) = again {
        db.settle().unwrap();
        db.put(key(k).as_bytes(), b"again");
        model.insert(key(k).into_bytes(), vec![b"again".to_vec()]);
        db.commit().unwrap();
        copy_live(&db, &d, &c);
        drop(db);
    } else {
        db.close().unwrap();
        copy_closed(&d, &c);
    }
    let first = d;
    let d = c;
    assert!(!open_run(&d), "premise: the run's temp name retired");
    let [newest, older] = oo_by_age(&d);
    let named = |p: &Path| oo_names(&std::fs::read(p).unwrap()).1;
    let segs = seg_names(&d);
    assert!(
        segs.iter()
            .any(|n| !named(&older).iter().any(|(o, _)| o == n)),
        "premise: a segment only the newest slot names: {segs:?}"
    );
    assert!(
        !below || !named(&older).is_empty(),
        "premise: the slot before names the segment below the run"
    );
    let saved = std::fs::read(&newest).unwrap();
    oo_damage(&newest);
    oo_refused(&d, &opts, OO_KEYS, "run");
    std::fs::write(&newest, &saved).unwrap();
    let db = Db::open(&d, opts).expect("the store with its slot put back opens");
    oo_holds(&db, &model, "run, repaired");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&first);
}

/// A refusal made once the log is replayed leaves the log as it found it.
/// A buffered store's log in three files, each rotation leaving the file
/// before it loose, and a power cut that took the first file's frames, so
/// replay ends where the second begins and the third holds a tail the cut
/// came before; beside it a flushed run whose slot is damaged, which the
/// open refuses. The files after the end of the log are removed only once
/// the open has decided the store is what it reads.
#[test]
fn a_refused_open_leaves_the_log_files_its_replay_ended_before() {
    let d = scratch("oo-loose");
    let c = scratch("oo-loose-kill");
    let opts = rotating();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..200u32 {
        db.append(key(k).as_bytes(), b"acked");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(!open_run(&d), "premise: the run's temp name retired");
    // Frames far larger than what they put in the table, so the log
    // rotates twice before the table is a seal's worth.
    let mut i = 0u32;
    while db.seal_waits().wal_rotations < 2 {
        put_commit(&mut db, &format!("r{i:07}"), "x").unwrap();
        i += 1;
        assert!(i < 100_000, "the log rotated twice");
    }
    put_commit(&mut db, "s0000000", "x").unwrap();
    copy_live(&db, &d, &c);
    drop(db);
    let wals = wal_names(&c);
    assert_eq!(wals.len(), 3, "premise: three log files: {wals:?}");
    let [newest, older] = oo_by_age(&c);
    let (_, new_names) = oo_names(&std::fs::read(&newest).unwrap());
    let (_, old_names) = oo_names(&std::fs::read(&older).unwrap());
    assert!(
        new_names.iter().any(|n| !old_names.contains(n)),
        "premise: the run's segment only the newest slot names: {new_names:?} beside {old_names:?}"
    );
    // The power cut: the first file's frames, which no sync covered, gone.
    std::fs::OpenOptions::new()
        .write(true)
        .open(c.join(&wals[0]))
        .unwrap()
        .set_len(WAL_HEAD)
        .unwrap();
    oo_damage(&newest);
    oo_refused(&c, &opts, OO_KEYS, "loose");
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&c);
}

/// The same three log files and the same cut, with the slot whole: the
/// open takes the store, the log ends where the second file begins, and
/// the third file, whose records continue a tail the cut took, is removed
/// once the open has decided, so the open after a commit reads no gap.
#[test]
fn an_open_removes_the_log_files_after_the_end_it_replayed_to() {
    let d = scratch("oo-loose-ok");
    let c = scratch("oo-loose-ok-kill");
    let opts = rotating();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut i = 0u32;
    while db.seal_waits().wal_rotations < 2 {
        put_commit(&mut db, &format!("r{i:07}"), "x").unwrap();
        i += 1;
        assert!(i < 100_000, "the log rotated twice");
    }
    put_commit(&mut db, "s0000000", "x").unwrap();
    copy_live(&db, &d, &c);
    drop(db);
    let wals = wal_names(&c);
    assert_eq!(wals.len(), 3, "premise: three log files: {wals:?}");
    std::fs::OpenOptions::new()
        .write(true)
        .open(c.join(&wals[0]))
        .unwrap()
        .set_len(WAL_HEAD)
        .unwrap();
    let mut db = Db::open(&c, opts.clone()).expect("the cut store opens");
    let after = wal_names(&c);
    assert!(
        !after.contains(&wals[2]),
        "the log file after the end the replay reached is removed: {after:?}"
    );
    put_commit(&mut db, "t0000000", "x").unwrap();
    db.sync().unwrap();
    drop(db);
    let db = Db::open(&c, opts).expect("the store opens again after a commit");
    assert_eq!(read_vec(&db, b"t0000000"), vec![b"x".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&c);
}

/// A store that recycled its log killed with a spare standing, then
/// opened recycling none: the spare is nobody's pool and the open removes
/// it, once it has decided the store is what it reads.
#[test]
fn an_open_that_recycles_no_log_removes_the_spare_it_finds() {
    let d = scratch("oo-spare");
    let opts = Options {
        recycle_wal: true,
        seal_bytes: 32 << 10,
        l0_trigger: 2,
        ..base()
    };
    let spares = |d: &Path| -> Vec<String> {
        files_of(d)
            .into_keys()
            .filter(|n| n.starts_with("spare-"))
            .collect()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut i = 0u32;
    while spares(&d).is_empty() {
        for _ in 0..400 {
            db.append(format!("k{:06}", i % 5000).as_bytes(), b"v");
            i += 1;
        }
        db.commit().unwrap();
        db.settle().unwrap();
        assert!(i < 2_000_000, "premise: a retired log kept as a spare");
    }
    db.crash();
    assert!(!spares(&d).is_empty(), "premise: the kill leaves the spare");
    let db = Db::open(
        &d,
        Options {
            recycle_wal: false,
            ..opts
        },
    )
    .unwrap();
    assert!(
        spares(&d).is_empty(),
        "an open that recycles nothing removes the spare: {:?}",
        spares(&d)
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A partition, then every key rewritten by commits through the log until
/// it rotates, and the close: its drain seals the rewrites and its merge
/// folds them into a new partition, unlinking the files the slot before
/// it names. With the newest slot damaged the open falls back to a slot
/// that names files the directory does not hold, and refuses before it
/// removes anything -- not at a segment it fails to find once it has
/// swept the newest slot's partition away.
fn a_fallback_onto_a_slot_naming_files_gone(tag: &str, base: Options) {
    a_fallback_past_a_merges_landing(tag, common::files(base));
}

/// The same store and the same damage, as a store of files or in one
/// file, by `base`. A store of files (`common::files`) has unlinked what
/// the slot fallen back to names and refuses. A store in one file opens
/// with every key: the merge started only once the slot naming its inputs
/// was on the device (`Maint::inputs_named_durable`), so that slot covers
/// what the newest does, and its own table names the inputs' bytes in the
/// data file, which nothing has written over -- room is given away only
/// behind a slot on the device that no longer lists it, and nothing was
/// written after the landing's. Room since written over is refused
/// (`tests/onefile.rs`, `a_slot_that_names_room_since_written_over_is_refused`).
fn a_fallback_past_a_merges_landing(tag: &str, base: Options) {
    let one = base.one_file;
    let d = scratch(&format!("oo-gone-{tag}"));
    let opts = Options {
        direct_ingest: false,
        seal_bytes: 256 << 10,
        // The landing's slot is the last one written: a form file a store in
        // one file keeps is listed by a slot of its own, after which the
        // older slot is the landing's.
        zpages: supdb::ZPages::Off,
        ..base
    };
    let k12 = |k: u32| format!("key-{k:012}").into_bytes();
    let val = |k: u32, round: u32| format!("{round:04}-{k:0>96}").into_bytes();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for k in 0..2000 {
        db.put(&k12(k), &val(k, 0));
        model.insert(k12(k), vec![val(k, 0)]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let rotations = db.seal_waits().wal_rotations;
    let (mut k, mut round) = (0u32, 1u32);
    while db.seal_waits().wal_rotations == rotations {
        for _ in 0..100 {
            db.put(&k12(k), &val(k, round));
            model.insert(k12(k), vec![val(k, round)]);
            k += 1;
            if k == 2000 {
                k = 0;
                round += 1;
            }
        }
        db.commit().unwrap();
    }
    db.close().unwrap();
    let [newest, older] = oo_by_age(&d);
    if one {
        // The premise: the slot fallen back to is the one synced before the
        // merge started, covering what the landing's covers and naming the
        // merge's inputs, which the newest does not name.
        let (covered, now) = oo_names(&std::fs::read(&newest).unwrap());
        let (covered_before, then) = oo_names(&std::fs::read(&older).unwrap());
        assert_eq!(
            covered_before, covered,
            "premise: the slot before the landing covers what the landing's does"
        );
        assert!(
            then.len() > 1 && then.iter().all(|n| !now.contains(n)),
            "premise: the older slot names the merge's inputs: {then:?} against {now:?}"
        );
        assert!(
            then.iter().all(|(n, _)| !d.join(n).exists()),
            "premise: no segment is a file of the directory"
        );
        oo_damage(&newest);
        let db = Db::open(&d, opts)
            .unwrap_or_else(|e| panic!("{tag}: the fall back in one file opens: {e}"));
        oo_holds(&db, &model, &format!("{tag}, fallen back"));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        return;
    }
    if tag == "plain" {
        let gone: Vec<String> = oo_names(&std::fs::read(&older).unwrap())
            .1
            .into_iter()
            .map(|(n, _)| n)
            .filter(|n| !d.join(n).exists())
            .collect();
        assert!(!gone.is_empty(), "premise: the older slot names files gone");
    }
    let saved = std::fs::read(&newest).unwrap();
    oo_damage(&newest);
    oo_refused(&d, &opts, OO_GONE, tag);
    std::fs::write(&newest, &saved).unwrap();
    let db = Db::open(&d, opts).expect("the store with its slot put back opens");
    oo_holds(&db, &model, &format!("{tag}, repaired"));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// In one file the same fall back opens with every key
/// (`a_fallback_past_a_merges_landing`).
#[test]
fn a_fallback_past_a_merges_landing_opens_a_store_in_one_file_with_every_key() {
    a_fallback_past_a_merges_landing(
        "onefile",
        Options {
            one_file: true,
            ..common::defaults()
        },
    );
}

#[test]
fn a_fallback_onto_a_slot_naming_files_gone_is_refused_before_anything_is_removed() {
    a_fallback_onto_a_slot_naming_files_gone("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_fallback_onto_a_slot_naming_files_gone_is_refused_under_a_cipher() {
    a_fallback_onto_a_slot_naming_files_gone("cipher", under_cipher());
}

/// The newest slot whole and the slot before it whole too, no fall back at
/// all, and a segment the newest names removed from the directory: damage
/// from outside the engine, which removes nothing a durable slot names.
/// The open refuses by the missing name and removes nothing, and the store
/// whose file is put back opens whole.
#[test]
fn an_open_whose_newest_slot_names_a_file_gone_refuses_and_leaves_every_file() {
    let d = scratch("oo-gone-newest");
    // A store of files: it removes a named segment's file.
    let opts = oo_slot_opts(common::files(base()));
    let model = oo_populated(&d, &opts, 5_000);
    let [newest, older] = oo_by_age(&d);
    let names = oo_names(&std::fs::read(&newest).unwrap()).1;
    assert!(
        oo_seq(&std::fs::read(&older).unwrap()).is_some(),
        "premise: the slot before the newest reads too"
    );
    let gone = names
        .iter()
        .map(|(n, _)| n.clone())
        .find(|n| n.starts_with("pcs-"))
        .expect("premise: the newest slot names a piece");
    let saved = std::fs::read(d.join(&gone)).unwrap();
    std::fs::remove_file(d.join(&gone)).unwrap();
    oo_refused(&d, &opts, OO_GONE, "newest");
    std::fs::write(d.join(&gone), &saved).unwrap();
    let db = Db::open(&d, opts).expect("the store with its file put back opens");
    oo_holds(&db, &model, "newest, repaired");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The windows a fall back has to open through, each staged as a crash
/// leaves it -- the store's files copied with a job held at its landing --
/// and then the publish after it torn: a seal's segments renamed into
/// place and unnamed, with the log that holds their writes; a run's
/// segment linked under its piece name beside its temp name; a merge's
/// outputs renamed into place beside the inputs the slot before names; and
/// a merge's inputs left beside the outputs a durable slot names, their
/// first and last keys among those the merge dropped, and the same beside
/// an older partition the merge left alone; and under a buffered
/// policy, a seal's segments synced beside a log whose frames for them a
/// power cut took, the publish of their landing torn -- the store as it
/// was before those writes, which no sync acknowledged; a run's segment
/// whose superblock the power cut took, under both its names, so that
/// neither opens as a segment; and a merge's output of no record, every
/// key of its partition deleted. Each opens with every acknowledged
/// write, the unnamed files swept.
#[test]
fn the_windows_a_torn_publish_leaves_open_through_the_slot_before() {
    for case in [
        "seal",
        "run",
        "run-torn",
        "merge",
        "empty",
        "inputs",
        "inputs-old",
        "buffered",
    ] {
        let d = scratch(&format!("oo-win-{case}"));
        let c = scratch(&format!("oo-win-{case}-kill"));
        let opts = Options {
            partition_on_flush: case == "seal" || case.starts_with("run") || case == "buffered",
            sync: if case == "buffered" {
                SyncPolicy::EveryN(u32::MAX)
            } else {
                SyncPolicy::Always
            },
            flush_schedules: case == "merge" || case == "empty" || case.starts_with("inputs"),
            seal_bytes: 1 << 20,
            l0_trigger: 1000,
            // A store of files: it lists the segments no slot names.
            ..common::files(base())
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
        fn put(db: &mut Db, model: &mut BTreeMap<Vec<u8>, Vec<Vec<u8>>>, k: Vec<u8>, v: &[u8]) {
            db.put(&k, v);
            model.insert(k, vec![v.to_vec()]);
        }
        if case == "inputs-old" {
            // A partition below the rest, older than every segment after
            // it and left alone by the merge below.
            for k in (0..2000u32).rev() {
                put(&mut db, &mut model, format!("a-{k:06}").into_bytes(), b"a");
            }
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
        }
        // A partition first, from writes through the log.
        for k in (0..2000u32).rev() {
            put(&mut db, &mut model, key(k).into_bytes(), b"v0");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let before = seg_names(&d);
        // The log as the flush left it durable, for the buffered case's cut.
        let logged: Vec<(String, u64)> = wal_names(&d)
            .into_iter()
            .map(|w| {
                let n = std::fs::metadata(d.join(&w)).unwrap().len();
                (w, n)
            })
            .collect();
        match case {
            "seal" => {
                for k in (0..2000u32).step_by(3) {
                    put(
                        &mut db,
                        &mut model,
                        format!("new-{k:06}").into_bytes(),
                        b"s",
                    );
                    put(&mut db, &mut model, key(k).into_bytes(), b"v1");
                }
                db.commit().unwrap();
                db.hold_seal_durable(true);
                db.seal().unwrap();
                wait_for("the seal's segments in place", || {
                    seg_names(&d).iter().any(|n| !before.contains(n))
                });
            }
            "buffered" => {
                // Writes no sync covers, sealed: the seal's segments synced,
                // and the publish of their landing the one a power cut tore.
                for k in (0..2000u32).step_by(3) {
                    db.put(format!("new-{k:06}").as_bytes(), b"s");
                    db.put(key(k).as_bytes(), b"v1");
                }
                db.commit().unwrap();
                db.hold_seal_durable(true);
                db.seal().unwrap();
                wait_for("the seal's segments in place", || {
                    seg_names(&d).iter().any(|n| !before.contains(n))
                });
            }
            "run" | "run-torn" => {
                for k in 0..3000u32 {
                    let k = format!("run-{k:06}").into_bytes();
                    db.append(&k, b"r");
                    model.insert(k, vec![b"r".to_vec()]);
                }
                db.commit().unwrap();
                assert!(open_run(&d), "premise: an ordered run is open");
                db.hold_seal_durable(true);
                db.seal().unwrap();
                wait_for("the run's segment in place", || {
                    seg_names(&d).iter().any(|n| !before.contains(n))
                });
                assert!(open_run(&d), "premise: the run's temp name stands");
            }
            _ => {
                if case == "merge" {
                    for k in (0..2000u32).step_by(3) {
                        put(&mut db, &mut model, key(k).into_bytes(), b"v1");
                    }
                } else if case == "empty" {
                    // Every key of the partition deleted: the merge's
                    // output is a partition of no record.
                    for k in 0..2000u32 {
                        db.delete(key(k).as_bytes());
                        model.insert(key(k).into_bytes(), Vec::new());
                    }
                } else {
                    // The partition's first and last keys deleted, which the
                    // merge drops from its outputs with what they masked.
                    for k in [0u32, 1999] {
                        db.delete(key(k).as_bytes());
                        model.insert(key(k).into_bytes(), Vec::new());
                    }
                }
                db.commit().unwrap();
                db.hold_merge_landing(true);
                db.flush().unwrap();
                wait_for("the merge at its landing hold", || {
                    db.merge_waits_at_landing()
                });
            }
        }
        copy_live(&db, &d, &c);
        db.hold_seal_durable(false);
        db.hold_merge_landing(false);
        if case.starts_with("inputs") {
            // The merge landed durable and the crash before it unlinked
            // its inputs: its outputs named, and the inputs put back from
            // the copy taken while it was held.
            db.settle().unwrap();
            let b = scratch("oo-win-inputs-landed");
            copy_live(&db, &d, &b);
            for (n, bytes) in files_of(&c) {
                let seg = ["par-", "pcs-", "seg-", "ord-"]
                    .iter()
                    .any(|p| n.starts_with(p));
                if seg && !b.join(&n).exists() {
                    std::fs::write(b.join(&n), bytes).unwrap();
                }
            }
            let _ = std::fs::remove_dir_all(&c);
            std::fs::rename(&b, &c).unwrap();
        }
        drop(db);
        let unnamed: Vec<String> = {
            let (_, names) = oo_names(&std::fs::read(&oo_by_age(&c)[0]).unwrap());
            seg_names(&c)
                .into_iter()
                .filter(|n| !names.iter().any(|(m, _)| m == n))
                .collect()
        };
        assert!(
            !unnamed.is_empty(),
            "{case}: premise: segments no slot names stand"
        );
        if case == "buffered" {
            // The power cut: the log's frames past the flush never synced.
            for w in wal_names(&c) {
                let n = logged.iter().find(|(l, _)| *l == w).map_or(8, |l| l.1);
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(c.join(&w))
                    .unwrap()
                    .set_len(n)
                    .unwrap();
            }
        }
        if case == "run-torn" {
            // The power cut before the close's fsync: the run's segment is
            // its temp file under a second name, and its superblock, written
            // at the close, never reached the device. Neither name opens as
            // a segment; the temp name's records, synced at each commit, are
            // the run. The page's two sectors the run's note is on (at 2048
            // and 3072) were synced with its first commit, and the close
            // wrote the same note there: a power cut leaves them, and only
            // damage takes them.
            let torn: Vec<String> = unnamed
                .iter()
                .cloned()
                .chain(
                    std::fs::read_dir(&c)
                        .unwrap()
                        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                        .filter(|n| common::is_run_file(&c, n)),
                )
                .collect();
            assert!(
                torn.len() >= 2,
                "{case}: premise: the run's two names: {torn:?}"
            );
            for n in &torn {
                use std::os::unix::fs::FileExt;
                let f = std::fs::OpenOptions::new()
                    .write(true)
                    .open(c.join(n))
                    .unwrap();
                for (at, len) in [(0usize, 2048usize), (2560, 512), (3584, 512)] {
                    f.write_all_at(&vec![0u8; len], at as u64).unwrap();
                }
            }
        }
        oo_tear_next(&c);
        let db = Db::open(&c, opts.clone())
            .unwrap_or_else(|e| panic!("{case}: the window refused: {e}"));
        oo_holds(&db, &model, case);
        if case == "buffered" {
            assert!(
                read_vec(&db, b"new-000000").is_empty(),
                "{case}: the store as it was before the writes no sync covered"
            );
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&c);
    }
}

/// Small partitions, so a load of tens of thousands of keys is several
/// `par-` files.
fn oo_slot_opts(base: Options) -> Options {
    Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 10),
        ..base
    }
}

/// A store of partitions and a level-0 piece: an ordered load flushed into
/// partitions, then every seventh key replaced through the log and sealed
/// into a piece, every write acknowledged. Dropped, not closed, so the
/// piece stands. Returns what every key reads.
fn oo_populated(d: &Path, opts: &Options, n: u32) -> BTreeMap<Vec<u8>, Vec<Vec<u8>>> {
    let mut model = BTreeMap::new();
    let mut db = Db::create(d, opts.clone()).unwrap();
    for k in 0..n {
        db.append(key(k).as_bytes(), b"v0");
        model.insert(key(k).into_bytes(), vec![b"v0".to_vec()]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    for k in (0..n).step_by(7) {
        db.put(key(k).as_bytes(), b"v1");
        model.insert(key(k).into_bytes(), vec![b"v1".to_vec()]);
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    drop(db);
    model
}

/// Both slots emptied, or removed, in a store whose data is in `par-` and
/// `pcs-` files -- damage from outside the engine, which never empties a
/// slot: an open reads no manifest, and refuses the store as one whose
/// manifest is gone, not as one from before manifests. Every file left; the store whose slots
/// are put back opens whole. And the same with the partitions gone too,
/// so a piece alone beside the empty slots is what the refusal sees.
#[test]
fn an_open_with_no_readable_slot_beside_partitions_refuses_and_leaves_every_file() {
    for how in ["emptied", "removed", "pieces"] {
        let d = scratch(&format!("oo-noslot-{how}"));
        // A store of files: it lists and removes the partitions' files.
        let opts = oo_slot_opts(common::files(base()));
        let model = oo_populated(&d, &opts, 20_000);
        let names = seg_names(&d);
        assert!(
            names.iter().any(|n| n.starts_with("par-"))
                && names.iter().any(|n| n.starts_with("pcs-")),
            "{how}: premise: partitions and a piece: {names:?}"
        );
        let saved: Vec<Vec<u8>> = OO_SLOTS
            .iter()
            .map(|s| std::fs::read(d.join(s)).unwrap())
            .collect();
        for s in OO_SLOTS {
            match how {
                "removed" => std::fs::remove_file(d.join(s)).unwrap(),
                _ => std::fs::write(d.join(s), b"").unwrap(),
            }
        }
        if how == "pieces" {
            for n in names.iter().filter(|n| n.starts_with("par-")) {
                std::fs::remove_file(d.join(n)).unwrap();
            }
        }
        oo_refused(&d, &opts, OO_NO_SLOT, how);
        if how != "pieces" {
            for (s, b) in OO_SLOTS.iter().zip(&saved) {
                std::fs::write(d.join(s), b).unwrap();
            }
            let db = Db::open(&d, opts).expect("the store with its slots put back opens");
            oo_holds(&db, &model, how);
            drop(db);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Control, as the open always did: both slots zeroes, which fail their
/// magic, are refused before anything is listed.
#[test]
fn an_open_with_both_slots_zeroed_refuses_and_leaves_every_file() {
    let d = scratch("oo-zeroed");
    let opts = oo_slot_opts(base());
    let model = oo_populated(&d, &opts, 20_000);
    let saved: Vec<Vec<u8>> = OO_SLOTS
        .iter()
        .map(|s| std::fs::read(d.join(s)).unwrap())
        .collect();
    for (s, b) in OO_SLOTS.iter().zip(&saved) {
        std::fs::write(d.join(s), vec![0u8; b.len().max(64)]).unwrap();
    }
    oo_refused(&d, &opts, "manifest magic is wrong", "zeroed");
    for (s, b) in OO_SLOTS.iter().zip(&saved) {
        std::fs::write(d.join(s), b).unwrap();
    }
    let db = Db::open(&d, opts).expect("the store with its slots put back opens");
    oo_holds(&db, &model, "zeroed");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Under a cipher a slot is the only place a segment's envelope is named
/// and keyed, and an open sweeps every envelope no slot it read names:
/// with both slots emptied, every envelope of the store. Refused, every
/// file left.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn an_open_with_no_readable_slot_beside_envelopes_refuses_under_a_cipher() {
    let d = scratch("oo-noslot-cipher");
    // A store of files: it lists the envelopes' files.
    let opts = oo_slot_opts(common::files(under_cipher()));
    let model = oo_populated(&d, &opts, 5_000);
    let saved: Vec<Vec<u8>> = OO_SLOTS
        .iter()
        .map(|s| std::fs::read(d.join(s)).unwrap())
        .collect();
    assert!(
        files_of(&d).keys().any(|n| n.starts_with("x-")),
        "premise: envelopes"
    );
    for s in OO_SLOTS {
        std::fs::write(d.join(s), b"").unwrap();
    }
    oo_refused(&d, &opts, OO_NO_SLOT, "cipher");
    for (s, b) in OO_SLOTS.iter().zip(&saved) {
        std::fs::write(d.join(s), b).unwrap();
    }
    let db = Db::open(&d, opts).expect("the store with its slots put back opens");
    oo_holds(&db, &model, "cipher");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

// ---------------------------------------------------------------------
// other-slot: an open makes the manifest slot it does not take durable
// as the page cache holds it, beside the one it takes, before it removes
// or writes anything. A publish into a slot with its fdatasync owed (a
// drain's), then the next publish into the same slot -- the other holds
// the newest manifest known durable -- killed part way through its write:
// the page cache holds that slot torn, and the device may hold the owed
// publish in it whole, its writeback having run before the torn write
// dirtied the page again. The reopen passes over the torn slot, takes the
// other and sweeps what it does not name; a power cut before anything
// writes the torn image back must not leave the device's whole record the
// newest slot the next open reads.
// ---------------------------------------------------------------------

/// The calls the record kept for `d` holds from `from` on for files of
/// `d`: what an open of `d` made (`Db::trace_dir_io`).
fn osl_calls(d: &Path, from: usize) -> Vec<(&'static str, PathBuf)> {
    Db::trace_dir_io(d, true)
        .split_off(from)
        .into_iter()
        .filter(|(_, p)| p.parent() == Some(d))
        .collect()
}

/// The file names of `d` whose bytes differ, are gone or were made against
/// `found`.
fn osl_changed(found: &BTreeMap<String, Vec<u8>>, d: &Path) -> Vec<String> {
    let left = os_files(d);
    let mut out: Vec<String> = found
        .iter()
        .filter(|(n, b)| left.get(*n) != Some(*b))
        .map(|(n, _)| n.clone())
        .collect();
    out.extend(left.keys().filter(|n| !found.contains_key(*n)).cloned());
    out
}

fn a_torn_publish_over_an_owed_slot(tag: &str, base: Options) {
    // A store of files: it forges slots over the segments' files.
    let base = common::files(base);
    let opts = os_opts(&base);
    let (d, mut db, mut model, t) = os_start(&format!("osl-torn-{tag}"), &opts);
    for r in 1..=6u32 {
        os_round(&mut db, &mut model, &format!("r{r}"), r * OS_KEYS, OS_KEYS);
        OsTracker::arm(&t, true);
        db.flush().unwrap();
        OsTracker::arm(&t, false);
        db.settle().unwrap();
        if !t.lock().unwrap().kills.is_empty() {
            break;
        }
    }
    db.watch_slot_writes(None);
    drop(db);
    let mut t = OsTracker::taken(t);
    for (p, _) in std::mem::take(&mut t.crashes) {
        let _ = std::fs::remove_dir_all(p);
    }
    assert!(
        !t.kills.is_empty(),
        "{tag}: no write followed a deferred slot whose sync was owed; the case was not \
         reached: {:?}",
        t.writes
    );
    let (k, _, owed) = t.kills.remove(0);
    // The owed publish's slot, and the next publish's: the same, since the
    // other holds the newest manifest known durable.
    let slot_of = |seq: u64| t.writes.iter().find(|w| w.seq == seq).map(|w| w.slot);
    let b = slot_of(owed).expect("the owed publish was watched");
    assert_eq!(
        slot_of(owed + 1),
        Some(b),
        "{tag}: premise: the publish after the owed one writes the same slot: {:?}",
        t.writes
    );
    let a = 1 - b;
    let whole = std::fs::read(k.join(OS_SLOTS[b])).unwrap();
    assert_eq!(
        os_seq_of(&whole),
        Some(owed),
        "{tag}: premise: the cache holds the owed publish whole in {}",
        OS_SLOTS[b]
    );
    let a_seq = os_seq_of(&std::fs::read(k.join(OS_SLOTS[a])).unwrap())
        .expect("premise: the other slot holds a manifest");
    assert!(a_seq < owed, "{tag}: premise: {a_seq} before {owed}");
    // The publish after it, killed part way through its write: the page
    // cache holds the slot torn.
    let torn = os_torn(&whole, owed + 1);
    std::fs::write(k.join(OS_SLOTS[b]), &torn).unwrap();

    // A copy for the second sync's failure, below.
    let k2 = scratch(&format!("osl-torn-{tag}-fail"));
    copy_closed(&k, &k2);

    // The reopen, the slot written torn passed over.
    let from = Db::trace_dir_io(&k, true).len();
    let mut db = Db::open(&k, opts.clone()).expect("the kill state opens");
    let calls = osl_calls(&k, from);
    db.hold_merge_landing(true);
    db.hold_seal_landing(true);
    assert_eq!(
        db.manifest_seq(),
        a_seq,
        "{tag}: premise: the open took {} and published nothing",
        OS_SLOTS[a]
    );
    // Commits acknowledged on the reopened store, too few to seal, so
    // nothing publishes and the torn slot stays as the kill left it.
    os_round(&mut db, &mut model, "after", 60 * OS_KEYS, 2000);
    assert_eq!(
        std::fs::read(k.join(OS_SLOTS[b])).unwrap(),
        torn,
        "{tag}: premise: nothing rewrote {} since the open",
        OS_SLOTS[b]
    );
    assert_eq!(
        db.manifest_seq(),
        a_seq,
        "{tag}: premise: nothing published"
    );
    // The power cut, the landings held across the copy: every file as the
    // page cache holds it, the slot taken as the open synced it, and the
    // other as the device may hold it -- the owed publish whole where no
    // fdatasync of that file ran since the kill, the torn image where the
    // open's did.
    let cut = scratch(&format!("osl-torn-{tag}-cut"));
    copy_live(&db, &k, &cut);
    db.hold_seal_landing(false);
    db.hold_merge_landing(false);
    let b_synced = calls
        .iter()
        .any(|(what, p)| *what == "sync_slot" && *p == k.join(OS_SLOTS[b]));
    if !b_synced {
        std::fs::write(cut.join(OS_SLOTS[b]), &whole).unwrap();
    }
    // The first slot the store opens for writing after the reopen, read
    // off the calls by its path in the filesystem as the syncs are, comes
    // after both slots' fdatasyncs.
    db.flush().unwrap();
    db.settle().unwrap();
    let later = osl_calls(&k, from);
    Db::trace_dir_io(&k, false);
    drop(db);
    let failures = os_check_all(
        &[(
            cut.clone(),
            format!(
                "a power cut after the reopen, {} holding {}",
                OS_SLOTS[b],
                if b_synced {
                    "the torn image the open synced"
                } else {
                    "the owed publish whole"
                }
            ),
        )],
        &model,
        &opts,
    );
    assert!(failures.is_empty(), "{tag}: {failures:?}");
    // Both slots fdatasynced by the open, read off the calls.
    for s in OS_SLOTS {
        assert!(
            calls
                .iter()
                .any(|(what, p)| *what == "sync_slot" && *p == k.join(s)),
            "{tag}: the open fdatasynced {s}: {calls:?}"
        );
    }
    let write = later
        .iter()
        .position(|(what, _)| *what == "open_slot")
        .unwrap_or_else(|| panic!("{tag}: the flush after the reopen wrote a slot: {later:?}"));
    for s in OS_SLOTS {
        assert!(
            later[..write]
                .iter()
                .any(|(what, p)| *what == "sync_slot" && *p == k.join(s)),
            "{tag}: {s} fdatasynced before the first slot was written: {later:?}"
        );
    }
    // The second sync's failure is the open's answer, and the open that
    // gives it has removed and written nothing; the failure names the
    // inode of the slot the open did not take.
    let found = os_files(&k2);
    let from2 = Db::trace_dir_io(&k2, true).len();
    let refused = match Db::open(
        &k2,
        Options {
            fail_open_other_slot_sync: true,
            ..opts.clone()
        },
    ) {
        Ok(_) => panic!("{tag}: the open answered Ok over a failed fdatasync of its other slot"),
        Err(e) => e.to_string(),
    };
    assert!(
        refused.contains("a test failed the open's fdatasync of the manifest slot it did not take"),
        "{tag}: the open refused for another reason: {refused}"
    );
    let ino = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(k2.join(OS_SLOTS[b])).unwrap().ino()
    };
    assert!(
        refused.ends_with(&format!("(inode {ino})")),
        "{tag}: the sync that failed was not of the slot the open passed over, {} (inode \
         {ino}): {refused}",
        OS_SLOTS[b]
    );
    let changed = osl_changed(&found, &k2);
    assert!(
        changed.is_empty(),
        "{tag}: the open that failed its other slot's fdatasync changed the directory: \
         {changed:?}"
    );
    // The call that records an fdatasync once it returns records the taken
    // slot's and not the one that failed.
    let failed_calls = osl_calls(&k2, from2);
    Db::trace_dir_io(&k2, false);
    let synced_of = |s: &str| {
        failed_calls
            .iter()
            .any(|(what, p)| *what == "sync_slot" && *p == k2.join(s))
    };
    assert!(
        synced_of(OS_SLOTS[a]) && !synced_of(OS_SLOTS[b]),
        "{tag}: the record holds the taken slot's fdatasync and not the failed one: \
         {failed_calls:?}"
    );
    // The control: the open that succeeds removes something here (what
    // the owed publish named), so the failed open had something to leave.
    drop(Db::open(&k2, opts.clone()).expect("the kill state opens"));
    assert!(
        found.keys().any(|n| !k2.join(n).exists()),
        "{tag}: the open removed nothing from the kill state; the case was not reached"
    );
    let _ = std::fs::remove_dir_all(&k2);

    for (p, _, _) in &t.kills {
        let _ = std::fs::remove_dir_all(p);
    }
    let _ = std::fs::remove_dir_all(&k);
    let _ = std::fs::remove_dir_all(&cut);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&t.root);
}

#[test]
fn a_torn_publish_over_an_owed_slot_survives_a_power_cut_after_the_reopen() {
    a_torn_publish_over_an_owed_slot("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_torn_publish_over_an_owed_slot_survives_a_power_cut_after_the_reopen_under_a_cipher() {
    a_torn_publish_over_an_owed_slot("cipher", under_cipher());
}

/// A closed store under the slots made the state a life under the
/// manifest's rename shape left, before the slots: one slot file,
/// `manifest`, holding the newest manifest, and no `manifest.alt`.
fn osl_one_slot_file(d: &Path) {
    let [a, b] = OS_SLOTS.map(|s| std::fs::read(d.join(s)).unwrap());
    let newest = if os_seq_of(&b) > os_seq_of(&a) { b } else { a };
    std::fs::write(d.join(OS_SLOTS[0]), &newest).unwrap();
    std::fs::remove_file(d.join(OS_SLOTS[1])).unwrap();
}

/// A store whose other slot file is not there -- what a life under the
/// manifest's rename shape left -- is opened without the open making it
/// where the open refuses: the directory is left as the open found it,
/// the file still absent. An open that answers Ok makes it.
fn an_absent_other_slot(tag: &str, base: Options) {
    // A store of files: it removes a slot's file, which a store in one file refuses to open without.
    let base = common::files(base);
    let slots = os_opts(&base);
    let d = scratch(&format!("osl-absent-{tag}"));
    let mut db = Db::create(&d, slots.clone()).unwrap();
    let mut model = BTreeMap::new();
    os_round(&mut db, &mut model, "r0", 0, OS_KEYS);
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    osl_one_slot_file(&d);
    // A segment the manifest names taken away, so the open refuses at its
    // check of the slot against the directory, after its slot syncs.
    let found = os_files(&d);
    let seg = found
        .iter()
        .filter(|(n, _)| {
            !n.starts_with("manifest") && !n.starts_with("wal-") && !n.starts_with("spare-")
        })
        .max_by_key(|(_, b)| b.len())
        .map(|(n, _)| n.clone())
        .expect("a segment");
    std::fs::remove_file(d.join(&seg)).unwrap();
    let mut gone = found.clone();
    gone.remove(&seg);
    let refused = match Db::open(&d, slots.clone()) {
        Ok(_) => panic!("{tag}: the open answered Ok without {seg}"),
        Err(e) => e.to_string(),
    };
    assert!(
        refused.contains("which is missing from the directory"),
        "{tag}: the open refused for another reason: {refused}"
    );
    let changed = osl_changed(&gone, &d);
    assert!(
        changed.is_empty(),
        "{tag}: the open that refused changed the directory: {changed:?}"
    );
    std::fs::write(d.join(&seg), &found[&seg]).unwrap();
    let db = Db::open(&d, slots.clone()).expect("the store opens");
    for (k, v) in model.iter().step_by(97) {
        assert_eq!(read_vec(&db, k), vec![v.clone()], "{tag}");
    }
    drop(db);
    assert!(
        d.join(OS_SLOTS[1]).exists(),
        "{tag}: the open that answered Ok made no {}",
        OS_SLOTS[1]
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_open_makes_no_slot_file_it_does_not_find() {
    an_absent_other_slot("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn an_open_makes_no_slot_file_it_does_not_find_under_a_cipher() {
    an_absent_other_slot("cipher", under_cipher());
}

/// The open of a store with one slot file -- what a life under the
/// manifest's rename shape left, whose renames may stand in the page cache
/// alone -- fsyncs the directory before it makes the slot file it lacks
/// and again after, before it removes anything. Where the fsync after
/// fails (`Options::fail_open_dir_sync`), the open answers it having made
/// the one fsync before the file and removed nothing.
fn a_crossing_slots_open(tag: &str, base: Options) {
    let slots = os_opts(&base);
    let d = scratch(&format!("osl-cross-{tag}"));
    let mut db = Db::create(&d, slots.clone()).unwrap();
    let mut model = BTreeMap::new();
    for r in 0..3u32 {
        os_round(&mut db, &mut model, &format!("r{r}"), r * OS_KEYS, OS_KEYS);
        db.flush().unwrap();
        db.settle().unwrap();
    }
    drop(db);
    osl_one_slot_file(&d);
    let calls = |d: &Path, from: usize| -> Vec<(&'static str, PathBuf)> {
        Db::trace_dir_io(d, false)
            .split_off(from)
            .into_iter()
            .filter(|(_, q)| q.starts_with(d))
            .collect()
    };
    let made = |calls: &[(&str, PathBuf)]| {
        calls
            .iter()
            .position(|(what, q)| *what == "open_slot" && q.ends_with(OS_SLOTS[1]))
    };
    let found = os_files(&d);
    let from = Db::trace_dir_io(&d, true).len();
    let failed = Options {
        fail_open_dir_sync: true,
        ..slots.clone()
    };
    let e = match Db::open(&d, failed) {
        Ok(_) => panic!("{tag}: the open answered no failure"),
        Err(e) => e.to_string(),
    };
    assert!(
        e.contains("a test failed the open's directory fsync"),
        "{tag}: the open refused for another reason: {e}"
    );
    let seen = calls(&d, from);
    let syncs: Vec<usize> = (0..seen.len())
        .filter(|&i| seen[i].0 == "sync_dir")
        .collect();
    assert!(
        syncs.len() == 1 && made(&seen).is_some_and(|m| syncs[0] < m),
        "{tag}: the failed open's directory fsync before it made the slot file, and none \
         after: {seen:?}"
    );
    let gone: Vec<&String> = found.keys().filter(|n| !d.join(n).exists()).collect();
    assert!(
        gone.is_empty(),
        "{tag}: removed by the open that failed: {gone:?}"
    );
    // The file it made removed again, so the next open crosses as well.
    std::fs::remove_file(d.join(OS_SLOTS[1])).unwrap();
    let from = Db::trace_dir_io(&d, true).len();
    let db = Db::open(&d, slots.clone()).expect("the store opens");
    let seen = calls(&d, from);
    let m = made(&seen).unwrap_or_else(|| panic!("{tag}: the open made no slot file: {seen:?}"));
    assert!(
        seen[..m].iter().any(|(what, _)| *what == "sync_dir")
            && seen[m..].iter().any(|(what, _)| *what == "sync_dir"),
        "{tag}: the open's directory fsyncs before the slot file it made and after: {seen:?}"
    );
    for (k, v) in model.iter().step_by(97) {
        assert_eq!(read_vec(&db, k), vec![v.clone()], "{tag}");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_crossing_slots_open_fsyncs_the_directory_around_the_slot_file_it_makes() {
    a_crossing_slots_open("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_crossing_slots_open_fsyncs_the_directory_around_the_slot_file_it_makes_under_a_cipher() {
    a_crossing_slots_open("cipher", under_cipher());
}

// ---------------------------------------------------------------------
// due-log: a run's commit that its policy makes due syncs the log first
// wherever the log owed a sync when the run opened -- frames of a table
// frozen before the run, a file a rotation left loose, frames an open
// replayed -- so a power cut that keeps a run's commit the policy synced
// keeps every commit before it. Before that sync the run's helper thread
// and the kernel's writeback put the run's file on the device unordered
// with the log, which the helper test below holds as the window it is.
// ---------------------------------------------------------------------

/// What the log owes when the run opens: three commits of a hashed table
/// in the live file; commits enough of one to rotate it by size, the
/// closed file loose; or, under `Always` after a reopen, the frames a
/// buffered life left unsynced and the open replayed.
#[derive(Clone, Copy, Debug)]
enum LogOwes {
    Frames,
    Loose,
    Reopen,
}

/// The hashed table's keys of commit `c`: values a byte too long to
/// inline, so every write goes to the log and none opens a run.
fn dl_key(c: u32, k: u32) -> Vec<u8> {
    format!("a-{c}-{k:06}").into_bytes()
}

/// Commits of the run, ten keys each from `*next`, until one is due: the
/// one whose sync moves the run's synced bytes, which are none before the
/// run's first sync. Returns the commits it took.
fn dl_until_due(db: &mut Db, next: &mut u32, what: &str) -> u32 {
    let before = db.run_synced_bytes().unwrap_or(0);
    for n in 1..=64 {
        sr_commits(db, *next, *next + 10, 10);
        *next += 10;
        let synced = db.run_synced_bytes().expect("the run is open");
        if synced != before {
            return n;
        }
    }
    panic!("{what}: no commit of the run was due")
}

/// A power cut of `db`, whose run is open and whose log syncs were traced
/// in `lives`: its files copied from `d` into `crash`, the run's file cut
/// to what its fdatasyncs covered -- the writer's and its helper
/// thread's -- every log file to what its own did.
fn dl_power_cut(db: &Db, d: &Path, crash: &Path, lives: &[&[(PathBuf, Option<u64>)]]) {
    use std::os::unix::fs::MetadataExt;
    let synced = db.run_device_synced().expect("the run is open").0;
    let ino = (open_run(d)).then(|| run_ino(db, d));
    copy_live(db, d, crash);
    if let Some(ino) = ino {
        for e in std::fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            if e.metadata().map(|m| m.ino()).ok() == Some(ino) {
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(crash.join(e.file_name()))
                    .unwrap()
                    .set_len(synced)
                    .unwrap();
            }
        }
    }
    let traced = db.wal_syncs_traced();
    let mut all: Vec<&[(PathBuf, Option<u64>)]> = lives.to_vec();
    all.push(&traced);
    power_cut_logs(crash, &all, WAL_HEAD, &[]);
}

/// What `Db::wal_syncs_traced` records of a life.
type Traced = Vec<(PathBuf, Option<u64>)>;

/// The log made to owe as `owes` says, a hashed table frozen and held
/// between its phases so no manifest names it, then the run's commits until
/// one is due, then a power cut: every key written before that commit,
/// the log's and the run's, reads back once. With `fail_log_sync` the
/// run's second commit is the due one and its log sync fails: the cut
/// keeps nothing of the run unless it keeps the log before it.
fn a_due_commit_beside_a_log_that_owes(
    tag: &str,
    arm: Options,
    owes: LogOwes,
    fail_log_sync: bool,
) {
    let d = scratch(&format!("dur-duelog-{tag}"));
    let crash = scratch(&format!("dur-duelog-{tag}-crash"));
    let big = vec![b'x'; arm.inline_bytes + 1];
    let (mut db, opts, one, logged): (Db, Options, Traced, Vec<Vec<u8>>) = match owes {
        LogOwes::Frames => {
            let opts = sr_opts(SyncPolicy::EveryN(5), arm);
            let mut db = Db::create(&d, opts.clone()).unwrap();
            db.trace_wal_syncs(true);
            let mut logged = Vec::new();
            for c in 0..3u32 {
                for k in 0..50u32 {
                    db.append(&dl_key(c, k), &big);
                    logged.push(dl_key(c, k));
                }
                db.commit().unwrap();
            }
            (db, opts, Vec::new(), logged)
        }
        LogOwes::Loose => {
            // The commits a rotation by size takes, counted on a store
            // of the same writes whose policy never syncs; the store
            // itself syncs every three commits past that many, so none
            // of them is due and the run's third commit is.
            let shape = |sync| Options {
                sync,
                seal_rotates_wal: false,
                seal_bytes: 64 << 10,
                ..sr_opts(SyncPolicy::Always, arm.clone())
            };
            let val = "x".repeat(100);
            let put_until_rotated = |db: &mut Db| {
                let mut i = 0u32;
                while db.seal_waits().wal_rotations == 0 {
                    put_commit(db, &format!("a{i:07}"), &val).unwrap();
                    i += 1;
                    assert!(i < 10_000, "{tag}: the log never rotated");
                }
                i
            };
            let probe = scratch(&format!("dur-duelog-{tag}-probe"));
            let n = put_until_rotated(&mut Db::create(&probe, shape(buffered().sync)).unwrap());
            let _ = std::fs::remove_dir_all(&probe);
            let opts = shape(SyncPolicy::EveryN(n + 3));
            let mut db = Db::create(&d, opts.clone()).unwrap();
            db.trace_wal_syncs(true);
            assert_eq!(
                put_until_rotated(&mut db),
                n,
                "{tag}: the same writes rotate alike"
            );
            assert!(
                db.seal_waits().rotated_unsynced > 0,
                "{tag}: the premise, a loose rotation"
            );
            assert_eq!(db.levels(), (0, 0), "{tag}: the premise, nothing sealed");
            let logged = (0..n).map(|i| format!("a{i:07}").into_bytes()).collect();
            (db, opts, Vec::new(), logged)
        }
        LogOwes::Reopen => {
            let one = life_one(&d, buffered());
            let opts = sr_opts(SyncPolicy::EveryN(1), arm);
            let mut db = life_two(&d, opts.clone());
            db.trace_wal_syncs(true);
            let logged = (0..100)
                .flat_map(|i| [bkey('a', i), bkey('b', i)])
                .collect();
            (db, opts, one, logged)
        }
    };
    // An open syncs what it replayed, and leaves nothing owed.
    let owed = !matches!(owes, LogOwes::Reopen);
    assert_eq!(
        db.wal_unsynced(),
        owed,
        "{tag}: the premise, what the log owes"
    );
    db.hold_seal_durable(true);
    let mut next = 0u32;
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.seal().unwrap();
        assert_eq!(
            db.wal_unsynced(),
            owed,
            "{tag}: the premise, the seal synced nothing of the log"
        );
        if fail_log_sync {
            // The run's first commit is not due under `EveryN(5)`; the
            // second is, and its log sync fails.
            sr_commits(&mut db, 0, 10, 10);
            next = 10;
            db.fail_next_wal_sync();
            let r = sr_commits_answer(&mut db, 10, 20);
            next = 20;
            match r {
                Ok(()) => panic!("{tag}: the due commit answered Ok over a failed log sync"),
                Err(e) => assert!(
                    e.to_string().contains("injected"),
                    "{tag}: the due commit answered another error: {e}"
                ),
            }
        } else {
            let _ = dl_until_due(&mut db, &mut next, tag);
        }
        dl_power_cut(&db, &d, &crash, &[&one]);
    }));
    db.hold_seal_durable(false);
    if let Err(p) = caught {
        std::panic::resume_unwind(p);
    }
    drop(db);
    let opened = Db::open(&crash, opts).unwrap_or_else(|e| panic!("{tag}: the cut opens: {e}"));
    let log_missing = logged
        .iter()
        .filter(|k| read_vec(&opened, k).is_empty())
        .count();
    let run_here = (0..next)
        .filter(|&k| read_vec(&opened, &sr_key(k)) == vec![sr_val(k)])
        .count();
    if fail_log_sync {
        assert!(
            log_missing == 0 || run_here == 0,
            "{tag}: the due commit whose log sync failed left {run_here} of the run's {next} keys \
             on the device and lost {log_missing} of the log's {} keys before them",
            logged.len()
        );
    } else {
        assert!(
            log_missing == 0,
            "{tag}: the due commit kept {run_here} of the run's {next} keys and lost {log_missing} \
             of the {} keys committed to the log before the run",
            logged.len()
        );
        assert_eq!(
            run_here, next as usize,
            "{tag}: the run's keys up to its due commit read back"
        );
    }
    drop(opened);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// Keys `from..to` appended to the run in one commit, its answer returned.
fn sr_commits_answer(db: &mut Db, from: u32, to: u32) -> supdb::Result<()> {
    for k in from..to {
        db.append(&sr_key(k), &sr_val(k));
    }
    db.commit()
}

#[test]
fn a_runs_due_commit_syncs_the_log_frames_of_a_table_frozen_before_it() {
    for (tag, arm) in run_arms() {
        a_due_commit_beside_a_log_that_owes(&format!("frames-{tag}"), arm, LogOwes::Frames, false);
    }
}

#[test]
fn a_runs_due_commit_syncs_a_log_file_a_rotation_left_loose_before_it() {
    a_due_commit_beside_a_log_that_owes("loose", base(), LogOwes::Loose, false);
}

#[test]
fn a_runs_commit_due_after_a_reopen_stands_on_the_replayed_log() {
    for (tag, arm) in run_arms() {
        a_due_commit_beside_a_log_that_owes(&format!("reopen-{tag}"), arm, LogOwes::Reopen, false);
    }
}

/// The log's sync comes before the run's: where it fails, the due commit
/// answers the failure and nothing of the run is on the device.
#[test]
fn a_runs_due_commit_whose_log_sync_fails_leaves_the_run_unsynced() {
    a_due_commit_beside_a_log_that_owes("fail", base(), LogOwes::Frames, true);
}

/// A run opened over a log that owes nothing -- synced before the run
/// opens, or after it by a `sync` before its first due commit: the due
/// commits sync the run's file and nothing of the log, under `EveryN` and
/// under `Always`.
#[test]
fn a_runs_due_commit_over_a_log_that_owes_nothing_syncs_no_log() {
    for (p, sync, after) in [
        ("everyn", SyncPolicy::EveryN(5), false),
        ("always", SyncPolicy::Always, false),
        ("everyn-synced-after", SyncPolicy::EveryN(5), true),
    ] {
        let d = scratch(&format!("dur-duelog-clean-{p}"));
        let opts = sr_opts(sync, base());
        let mut db = Db::create(&d, opts).unwrap();
        // A table of the log first, synced by a `sync` before the run
        // opens, or with `after` by one once it has.
        let big = vec![b'x'; base().inline_bytes + 1];
        for k in 0..50u32 {
            db.append(&dl_key(0, k), &big);
        }
        db.commit().unwrap();
        if !after {
            db.sync().unwrap();
        }
        db.hold_seal_durable(true);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            db.seal().unwrap();
            let mut next = 0u32;
            if after {
                assert!(db.wal_unsynced(), "{p}: the premise, the log owes a sync");
                sr_commits(&mut db, 0, 10, 10);
                next = 10;
                assert_eq!(db.run_synced_bytes(), Some(0), "{p}: the premise, not due");
                db.sync().unwrap();
            }
            assert!(!db.wal_unsynced(), "{p}: the premise, the log owes nothing");
            db.trace_wal_syncs(true);
            let opened = db.wal_syncs_traced().len();
            let _ = dl_until_due(&mut db, &mut next, p);
            // The policy's count starts over at a due commit: the next
            // is due `n` commits on, never at once.
            let every = match sync {
                SyncPolicy::EveryN(n) => n,
                SyncPolicy::Always => 1,
                SyncPolicy::Explicit | SyncPolicy::Unlogged => {
                    unreachable!("{p}: a policy with no due commit")
                }
            };
            assert_eq!(
                dl_until_due(&mut db, &mut next, p),
                every,
                "{p}: the run's due commits are the policy's"
            );
            let traced = db.wal_syncs_traced();
            assert_eq!(
                traced.len(),
                opened,
                "{p}: a due commit of the run synced the log, which owed nothing: {traced:?}"
            );
        }));
        db.hold_seal_durable(false);
        if let Err(p) = caught {
            std::panic::resume_unwind(p);
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Under a cipher a run's commits are frames of the log, and a due one
/// syncs the log once, behind them (`Db::log_run`): the frames of the
/// table frozen before the run are covered with it, and nothing syncs the
/// log a second time ahead of the run's own frames.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_runs_due_commit_under_a_cipher_syncs_the_log_once_behind_its_frames() {
    let d = scratch("dur-duelog-cipher");
    let crash = scratch("dur-duelog-cipher-crash");
    let opts = sr_opts(SyncPolicy::EveryN(5), under_cipher());
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.trace_wal_syncs(true);
    let big = vec![b'x'; opts.inline_bytes + 1];
    let mut logged = Vec::new();
    for c in 0..3u32 {
        for k in 0..50u32 {
            db.append(&dl_key(c, k), &big);
            logged.push(dl_key(c, k));
        }
        db.commit().unwrap();
    }
    db.hold_seal_durable(true);
    let mut next = 0u32;
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.seal().unwrap();
        assert!(db.wal_unsynced(), "the premise, the log owes a sync");
        sr_commits(&mut db, 0, 10, 10);
        next = 10;
        let before = db.wal_syncs_traced().len();
        sr_commits(&mut db, 10, 20, 10);
        next = 20;
        let traced = db.wal_syncs_traced();
        let live = db.wal_durable().0;
        let syncs: Vec<_> = traced[before..]
            .iter()
            .filter(|(p, ev)| *p == live && ev.is_some())
            .collect();
        assert_eq!(
            syncs.len(),
            1,
            "the due commit syncs the live log once: {:?}",
            &traced[before..]
        );
        assert!(!db.wal_unsynced(), "the due commit left the log owing");
        let (_, synced, written) = db.wal_durable();
        assert_eq!(synced, written, "the log's every frame is synced");
        copy_live(&db, &d, &crash);
        power_cut_logs(&crash, &[&traced], WAL_HEAD, &[]);
    }));
    db.hold_seal_durable(false);
    if let Err(p) = caught {
        std::panic::resume_unwind(p);
    }
    drop(db);
    let opened = Db::open(&crash, opts).unwrap_or_else(|e| panic!("the cut opens: {e}"));
    let log_missing = logged
        .iter()
        .filter(|k| read_vec(&opened, k).is_empty())
        .count();
    assert_eq!(log_missing, 0, "the log's keys read back after the cut");
    assert!(sr_missing(&opened, next, "the run's keys").is_none());
    drop(opened);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A run long enough for its writer's helper thread to sync it
/// (`SegmentOptions::sync_ahead`, here 64 KiB) before any commit of it is
/// due, beside a hashed table's frames no sync covered: the helper's
/// fdatasyncs are not the policy's, and a power cut that keeps what they
/// covered and loses the log's older frames keeps no run commit either:
/// the run's note says it began with the log unsynced, and the open
/// removes a run whose start lies past where the history it finds ends.
/// The run's first due commit then syncs
/// the log before the run, and a power cut after it keeps every commit.
#[test]
fn a_runs_commits_its_helper_synced_before_a_due_one_outlive_older_log_frames_until_it() {
    let d = scratch("dur-duelog-helper");
    let crash = scratch("dur-duelog-helper-crash");
    let crash2 = scratch("dur-duelog-helper-crash2");
    let every = 1000;
    let opts = Options {
        segment: SegmentOptions {
            sync_ahead: 64 << 10,
            write_piece: 4096,
            ..SegmentOptions::default()
        },
        ..sr_opts(SyncPolicy::EveryN(every), base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.trace_wal_syncs(true);
    let big = vec![b'x'; opts.inline_bytes + 1];
    let mut logged = Vec::new();
    for c in 0..3u32 {
        for k in 0..50u32 {
            db.append(&dl_key(c, k), &big);
            logged.push(dl_key(c, k));
        }
        db.commit().unwrap();
    }
    db.hold_seal_durable(true);
    let mut next = 0u32;
    let mut first = 0u32;
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.seal().unwrap();
        assert!(db.wal_unsynced(), "the premise, the log owes a sync");
        // Commits of twenty keys, none due, until the file is four times
        // the helper's stride; then the helper's first fdatasync waited
        // for by its count, never by a clock.
        let mut commits = 0u32;
        while db.run_written_and_held().map_or(0, |(w, _)| w) < 4 * (64 << 10) {
            sr_commits(&mut db, next, next + 20, 20);
            next += 20;
            commits += 1;
            assert!(commits < every / 2, "the run reached four strides");
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while db.run_device_synced().expect("the run is open").1 == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the helper made no fdatasync"
            );
            std::thread::yield_now();
        }
        assert_eq!(
            db.run_synced_bytes(),
            Some(0),
            "the premise, no commit of the run was due"
        );
        assert!(db.wal_unsynced(), "the premise, the log still owes a sync");
        first = next;
        dl_power_cut(&db, &d, &crash, &[]);
        // Then on to the run's first due commit, and a power cut there.
        let _ = dl_until_due_within(&mut db, &mut next, every + 1);
        dl_power_cut(&db, &d, &crash2, &[]);
    }));
    db.hold_seal_durable(false);
    if let Err(p) = caught {
        std::panic::resume_unwind(p);
    }
    drop(db);
    let count = |at: &Path, run_to: u32| {
        let opened = Db::open(at, opts.clone()).unwrap_or_else(|e| panic!("the cut opens: {e}"));
        let log_missing = logged
            .iter()
            .filter(|k| read_vec(&opened, k).is_empty())
            .count();
        let run_here = (0..run_to)
            .filter(|&k| read_vec(&opened, &sr_key(k)) == vec![sr_val(k)])
            .count();
        (log_missing, run_here)
    };
    let (log_missing, run_here) = count(&crash, first);
    assert_eq!(
        log_missing,
        logged.len(),
        "the premise, the cut loses the log's older frames"
    );
    assert_eq!(
        run_here, 0,
        "a power cut after the helper's fdatasync keeps run commits ({run_here} of {first} keys) \
         past the log's older ones it lost: not a prefix"
    );
    let (log_missing, run_here) = count(&crash2, next);
    assert_eq!(
        log_missing, 0,
        "the run's first due commit, after the helper's syncs, kept {run_here} of the run's {next} \
         keys and lost {log_missing} of the log's {} keys before them",
        logged.len()
    );
    assert_eq!(
        run_here, next as usize,
        "the run's keys up to its due commit read back"
    );
    for at in [&d, &crash, &crash2] {
        let _ = std::fs::remove_dir_all(at);
    }
}

/// `dl_until_due` with a bound of `max` commits, for a policy that makes
/// one due further on than its sixty-four.
fn dl_until_due_within(db: &mut Db, next: &mut u32, max: u32) -> u32 {
    let before = db.run_synced_bytes().unwrap_or(0);
    for n in 1..=max {
        sr_commits(db, *next, *next + 20, 20);
        *next += 20;
        if db.run_synced_bytes().expect("the run is open") != before {
            return n;
        }
    }
    panic!("no commit of the run was due in {max}")
}

/// A run that closes before any commit of it is due, beside a hashed
/// table's frames no sync covered and that table's seal held between its
/// phases (`hold_seal_durable`), so no manifest names its segment: the
/// flush that closes the run syncs the run's records on the writer's
/// thread and the run's seal job would sync the
/// whole file on its own, neither ordered behind the log. A power cut that
/// keeps what the presync covered -- the records on the file when the run
/// closed -- and the log as its own syncs left it loses the log's older
/// frames and keeps no run commit past them: the run's note says it began
/// with the log unsynced, and the open removes a run whose start lies past
/// where the history it finds ends. The copy is taken while every seal is
/// held between its phases, so nothing lands inside it.
#[test]
fn a_runs_commits_its_close_synced_before_a_due_one_outlive_older_log_frames() {
    use std::os::unix::fs::MetadataExt;
    let d = scratch("dur-duelog-close");
    let crash = scratch("dur-duelog-close-crash");
    let opts = Options {
        segment: SegmentOptions {
            write_piece: 4096,
            ..SegmentOptions::default()
        },
        ..sr_opts(SyncPolicy::EveryN(10), base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.trace_wal_syncs(true);
    let big = vec![b'x'; opts.inline_bytes + 1];
    let mut logged = Vec::new();
    for c in 0..3u32 {
        for k in 0..50u32 {
            db.append(&dl_key(c, k), &big);
            logged.push(dl_key(c, k));
        }
        db.commit().unwrap();
    }
    db.hold_seal_durable(true);
    db.seal().unwrap();
    assert!(db.wal_unsynced(), "the premise, the log owes a sync");
    // Two commits of the run, neither due.
    sr_commits(&mut db, 0, 100, 50);
    let next = 100u32;
    assert_eq!(
        db.run_synced_bytes(),
        Some(0),
        "the premise, no commit of the run was due"
    );
    let (upto, _) = db.run_written_and_held().expect("the run is open");
    assert!(upto > 0, "the premise, the run's records are on its file");
    let ino = run_ino(&db, &d);
    let tmp = run_tmp_name(&db, &d);
    let traced = db.wal_syncs_traced();
    let h = db.reader().unwrap();
    let (dd, cc) = (d.clone(), crash.clone());
    // The flush waits on the held seal and the lifter on the run's link;
    // a flush that answered first lets the lifter stop waiting, and the
    // flush's own answer is read before the lifter's, since it is why.
    let answered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flush_done = answered.clone();
    let lifter = std::thread::spawn(move || {
        // Released on the lifter's own failure as well, so the flush the
        // hold keeps waiting goes on to the test's failure.
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // The run's seal job links its file under a piece's name before
            // its readable signal; from there the run is closed and its
            // records presynced or about to be, and the hold keeps every
            // landing out of the copy.
            let linked = |at: &Path| {
                std::fs::read_dir(at).unwrap().any(|e| {
                    let e = e.unwrap();
                    e.file_name() != tmp && e.metadata().map(|m| m.ino()).ok() == Some(ino)
                })
            };
            // Given up on, the threads say who waits on whom: the writer
            // in its flush, the segment work, the seals' threads.
            common::wait_for_with(
                || linked(&dd) || flush_done.load(std::sync::atomic::Ordering::Acquire),
                || {
                    format!(
                        "the closed run's link: the case was not reached; the levels {:?}; \
                         the threads:\n{}",
                        h.levels(),
                        thread_states()
                    )
                },
            );
            assert!(
                linked(&dd),
                "the flush answered with the closed run's file linked under no name: {:?}",
                std::fs::read_dir(&dd)
                    .unwrap()
                    .map(|e| {
                        let e = e.unwrap();
                        (e.file_name(), e.metadata().map(|m| m.ino()).ok())
                    })
                    .collect::<Vec<_>>()
            );
            // The seal held between its phases (`hold_seal_durable`) lands
            // nothing, and the writer waits in its flush for it.
            copy_held(&dd, &cc);
            // The presync's extent of the run's file under its temp name; the
            // link's entry is the directory's, which no fsync covered.
            for e in std::fs::read_dir(&dd).unwrap() {
                let e = e.unwrap();
                if e.metadata().map(|m| m.ino()).ok() != Some(ino) {
                    continue;
                }
                let at = cc.join(e.file_name());
                if e.file_name() == tmp {
                    std::fs::OpenOptions::new()
                        .write(true)
                        .open(&at)
                        .unwrap()
                        .set_len(upto)
                        .unwrap();
                } else {
                    std::fs::remove_file(&at).unwrap();
                }
            }
        }));
        h.hold_seal_durable_from_handle(false);
        if let Err(p) = caught {
            std::panic::resume_unwind(p);
        }
    });
    let flushed = db.flush();
    answered.store(true, std::sync::atomic::Ordering::Release);
    let lifted = lifter.join();
    if let Err(e) = &flushed {
        panic!(
            "the flush answered {e} with the run's seal held (waits {:?})",
            db.seal_waits()
        );
    }
    lifted.expect("the lifter");
    assert_eq!(
        db.wal_syncs_traced().len(),
        traced.len(),
        "the premise, the flush synced nothing of the log before the copy"
    );
    power_cut_logs(&crash, &[&traced], WAL_HEAD, &[]);
    drop(db);
    let opened = Db::open(&crash, opts).unwrap_or_else(|e| panic!("the cut opens: {e}"));
    let log_missing = logged
        .iter()
        .filter(|k| read_vec(&opened, k).is_empty())
        .count();
    let run_here = (0..next)
        .filter(|&k| read_vec(&opened, &sr_key(k)) == vec![sr_val(k)])
        .count();
    assert_eq!(
        log_missing,
        logged.len(),
        "the premise, the cut loses the log's older frames"
    );
    assert_eq!(
        run_here, 0,
        "a power cut after the closing run's presync keeps run commits ({run_here} of {next} \
         keys) past the log's older ones it lost: not a prefix"
    );
    drop(opened);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// Under a cipher a run's commits are frames of the log, and a run opened
/// beside a file a rotation left loose notes nothing: its due commit syncs
/// the loose file and the live one behind the run's frames (`Db::log_run`),
/// and a power cut after it keeps every commit before it.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_runs_due_commit_under_a_cipher_beside_a_loose_log_file_syncs_it_behind_its_frames() {
    a_due_commit_beside_a_log_that_owes("loose-cipher", under_cipher(), LogOwes::Loose, false);
}

/// The closed log files of `d`: every `wal-` name but the live one's.
fn dl_closed_logs(d: &Path, db: &Db) -> Vec<PathBuf> {
    // The names are read while no seal is in flight: a seal's landing
    // retires a closed log file at a time nothing here waits for.
    assert!(
        !db.in_flight().0,
        "premise: no seal in flight at the read of the log's names"
    );
    let live = std::fs::canonicalize(db.wal_durable().0).ok();
    std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("wal-"))
                && std::fs::canonicalize(p).ok() != live
        })
        .collect()
}

/// How many syncs of `files` the store's trace holds.
fn dl_synced_of(db: &Db, files: &[PathBuf]) -> usize {
    let names: Vec<_> = files
        .iter()
        .filter_map(|f| std::fs::canonicalize(f).ok())
        .collect();
    db.wal_syncs_traced()
        .iter()
        .filter(|(p, _)| {
            std::fs::canonicalize(p)
                .ok()
                .is_some_and(|c| names.contains(&c))
        })
        .count()
}

/// A store whose log rotated by size with its commits unsynced: the older
/// file loose, and the `due`-th commit after the rotation the first its
/// policy syncs. The policy is `EveryN` of the commits a rotation takes,
/// counted on a store of the same writes, and `due`. The segments' write
/// piece is `piece` bytes. Returns the store, its options and the keys
/// committed.
fn dl_rotated_loose(d: &Path, piece: usize, due: u32) -> (Db, Options, Vec<Vec<u8>>) {
    let shape = |sync| Options {
        sync,
        seal_rotates_wal: false,
        seal_bytes: 64 << 10,
        segment: SegmentOptions {
            write_piece: piece,
            ..SegmentOptions::default()
        },
        ..sr_opts(SyncPolicy::Always, base())
    };
    let val = "x".repeat(100);
    let put_until_rotated = |db: &mut Db| {
        let mut i = 0u32;
        while db.seal_waits().wal_rotations == 0 {
            put_commit(db, &format!("a{i:07}"), &val).unwrap();
            i += 1;
            assert!(i < 10_000, "the log never rotated");
        }
        i
    };
    let probe = d.with_extension("probe");
    let n = put_until_rotated(&mut Db::create(&probe, shape(buffered().sync)).unwrap());
    let _ = std::fs::remove_dir_all(&probe);
    let opts = shape(SyncPolicy::EveryN(n + due));
    let mut db = Db::create(d, opts.clone()).unwrap();
    db.trace_wal_syncs(true);
    assert_eq!(
        put_until_rotated(&mut db),
        n,
        "the same writes rotate alike"
    );
    assert!(
        db.seal_waits().rotated_unsynced > 0,
        "the premise, a loose rotation"
    );
    assert_eq!(db.levels(), (0, 0), "the premise, nothing sealed");
    let logged = (0..n).map(|i| format!("a{i:07}").into_bytes()).collect();
    (db, opts, logged)
}

/// Behind a log that rotated with its commits unsynced, a run's first
/// commit is due and syncs the log first; where that sync cannot write the
/// live file's header to say that nothing before it is loose
/// (`Wal::chain`) -- a write that failed, which nothing keeps -- the
/// commit answers it with nothing of the run synced and its batch
/// dropped, the run gone with it; the next batch in order commits, a
/// sync acknowledges it, the log first, and a power cut after it keeps every
/// key of that batch and of the log before it and none of the dropped one.
#[test]
fn a_runs_due_commit_whose_log_sync_could_not_chain_the_live_file_drops_its_batch() {
    let d = scratch("dur-duelog-unopened-always");
    let crash = scratch("dur-duelog-unopened-always-crash");
    let (mut db, opts, logged) = dl_rotated_loose(&d, SegmentOptions::default().write_piece, 1);
    let loose = dl_closed_logs(&d, &db);
    assert!(!loose.is_empty(), "the premise, a closed log file");
    assert!(db.wal_unsynced(), "the premise, the log owes a sync");
    let live = [db.wal_durable().0];
    db.hold_seal_durable(true);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.seal().unwrap();
        db.fail_next_wal_header();
        let e = sr_commits_answer(&mut db, 0, 10)
            .expect_err("the due commit answers the header that would not write");
        assert!(
            e.to_string()
                .contains("injected: the log's header was not written"),
            "the premise, the header's write and nothing kept: {e}"
        );
        assert_eq!(
            db.run_synced_bytes(),
            None,
            "the run that held no commit is gone with the batch dropped"
        );
        assert_eq!(
            dl_synced_of(&db, &live),
            0,
            "the premise, the live file unsynced"
        );
        let h = db.reader().unwrap();
        assert!(
            (0..10).all(|k| read_vec(&h, &sr_key(k)).is_empty()),
            "a handle reads the batch of the due commit that failed"
        );
        drop(h);
        db.commit()
            .unwrap_or_else(|e| panic!("a commit of nothing after: {e}"));
        sr_commits_answer(&mut db, 10, 20)
            .unwrap_or_else(|e| panic!("the next batch in order: {e}"));
        db.sync()
            .unwrap_or_else(|e| panic!("a sync acknowledges it: {e}"));
        assert!(
            dl_synced_of(&db, &loose) > 0,
            "no sync covered the loose file before it"
        );
        dl_power_cut(&db, &d, &crash, &[]);
    }));
    db.hold_seal_durable(false);
    if let Err(p) = caught {
        std::panic::resume_unwind(p);
    }
    drop(db);
    let opened = Db::open(&crash, opts).unwrap_or_else(|e| panic!("the cut opens: {e}"));
    let log_missing = logged
        .iter()
        .filter(|k| read_vec(&opened, k).is_empty())
        .count();
    assert_eq!(
        log_missing,
        0,
        "the commit after the failure lost {log_missing} of the {} keys the log held before it",
        logged.len()
    );
    assert!(
        (0..10).all(|k| read_vec(&opened, &sr_key(k)).is_empty()),
        "the batch whose commit answered the failure"
    );
    assert!(
        (10..20).all(|k| !read_vec(&opened, &sr_key(k)).is_empty()),
        "the batch committed after it"
    );
    drop(opened);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

/// A batch of the run from key `from`: ten keys and `DW_PADS` more whose
/// values hold `pad` bytes between them past one each, none longer than
/// a run's record takes, so that the batch's length moves by a byte for a
/// byte of `pad`.
fn dw_batch(db: &mut Db, from: u32, pad: usize) -> supdb::Result<()> {
    for k in from..from + 10 {
        db.append(&sr_key(k), &sr_val(k));
    }
    let mut left = pad;
    for k in from + 10..from + 10 + DW_PADS {
        let n = left.min(96);
        left -= n;
        db.append(&sr_key(k), &vec![b'p'; 1 + n]);
    }
    assert_eq!(left, 0, "the pads hold a write piece between them");
    db.commit()
}

/// The keys `dw_batch` pads its batch with.
const DW_PADS: u32 = 45;

/// The write piece of `dw_whole_batch_cut`'s stores.
const DW_PIECE: u64 = 4096;

/// A run's batch that reaches the file whole, its marker with it, and
/// whose commit then fails at a step nothing keeps: the batch ends on a
/// write piece's boundary, so the writer has written all of it before the
/// due commit's sync of the log, which cannot write the live file's
/// header again (`Wal::chain`). `before` batches of the run are committed first, under a policy
/// that syncs none of them, so the run holds a commit (`n > 0`) or none.
/// The batch is dropped (`Db::unwrite_run_batch`): the run's file cut to
/// its last commit behind a sync, or, with none, emptied behind one
/// before its name goes, since that unlink is behind no barrier. The next
/// batch is acknowledged by a sync, and then a power cut, read from the
/// calls the store made and not from its word: the log to what its syncs
/// covered (`dl_power_cut`), and the dropped run's file under its name --
/// put back where it was unlinked, as no barrier covered the unlink --
/// holding what the last fdatasync of it that returned covered, or, with
/// none since the batch was written, every byte of it: the bytes a twin
/// store that made the same commits and no failure holds. The open reads
/// every acknowledged batch and nothing of the dropped one.
fn dw_whole_batch_cut(tag: &str, due: u32, before: u32) {
    let d = scratch(&format!("dur-dw-{tag}"));
    let crash = scratch(&format!("dur-dw-{tag}-crash"));
    let to = before * 10;
    let twin = |pad: usize, n: &str| {
        let t = scratch(&format!("dur-dw-{tag}-twin-{n}"));
        let (mut db, _, _) = dl_rotated_loose(&t, DW_PIECE as usize, due);
        db.hold_seal_durable(true);
        db.seal().unwrap();
        if to > 0 {
            sr_commits(&mut db, 0, to, 10);
        }
        dw_batch(&mut db, to, pad).unwrap();
        let name = run_tmp_name(&db, &t);
        let bytes = std::fs::read(t.join(&name)).unwrap();
        db.hold_seal_durable(false);
        drop(db);
        let _ = std::fs::remove_dir_all(&t);
        (name, bytes)
    };
    let (_, b) = twin(0, "a");
    let pad = ((DW_PIECE - b.len() as u64 % DW_PIECE) % DW_PIECE) as usize;
    let (name, whole) = twin(pad, "b");
    assert_eq!(
        whole.len() as u64 % DW_PIECE,
        0,
        "{tag}: the premise, the batch and its marker end on a write piece's boundary"
    );
    let (mut db, opts, logged) = dl_rotated_loose(&d, DW_PIECE as usize, due);
    assert!(
        !dl_closed_logs(&d, &db).is_empty(),
        "{tag}: the premise, a closed log file"
    );
    // The trace is kept by the path the store was given, not the
    // filesystem's name for it, which differ where a temp directory
    // stands behind a link.
    let real_d = d.clone();
    db.hold_seal_durable(true);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.seal().unwrap();
        if to > 0 {
            sr_commits(&mut db, 0, to, 10);
            assert_eq!(
                run_tmp_name(&db, &d),
                name,
                "{tag}: the premise, the twin's run"
            );
        }
        let dropped = db.seal_waits().batches_dropped;
        let _ = Db::trace_dir_io(&real_d, true);
        db.fail_next_wal_header();
        let e = dw_batch(&mut db, to, pad)
            .expect_err("the due commit answers the header that would not write");
        assert!(
            e.to_string()
                .contains("injected: the log's header was not written"),
            "{tag}: the premise, the header's write and nothing kept: {e}"
        );
        assert_eq!(
            db.seal_waits().batches_dropped,
            dropped + 1,
            "{tag}: the premise, the batch dropped and nothing kept"
        );
        assert_eq!(
            d.join(&name).exists(),
            to > 0,
            "{tag}: the premise, a run with a commit stands and one without is gone"
        );
        // One write failed, and not the header's next, by which a run closed
        // with a commit is told of: nothing is owed.
        db.commit()
            .unwrap_or_else(|e| panic!("{tag}: a commit of nothing after: {e}"));
        sr_commits_answer(&mut db, 1000, 1010)
            .unwrap_or_else(|e| panic!("{tag}: the next batch in order: {e}"));
        db.sync()
            .unwrap_or_else(|e| panic!("{tag}: a sync acknowledges it: {e}"));
        let synced = Db::traced_log_syncs(&real_d)
            .into_iter()
            .filter(|(p, _)| p.file_name() == Some(name.as_os_str()))
            .map(|(_, len)| len)
            .next_back();
        let _ = Db::trace_dir_io(&real_d, false);
        dl_power_cut(&db, &d, &crash, &[]);
        let held = match synced {
            Some(len) => {
                let now = std::fs::read(d.join(&name)).unwrap_or_default();
                assert!(
                    now.len() as u64 >= len || now.is_empty(),
                    "{tag}: the file holds what its sync covered"
                );
                whole[..len as usize].to_vec()
            }
            None => whole.clone(),
        };
        std::fs::write(crash.join(&name), held).unwrap();
    }));
    db.hold_seal_durable(false);
    if let Err(p) = caught {
        std::panic::resume_unwind(p);
    }
    drop(db);
    let opened =
        Db::open(&crash, opts).unwrap_or_else(|e| panic!("{tag}: the power cut opens: {e}"));
    let log_missing = logged
        .iter()
        .filter(|k| read_vec(&opened, k).is_empty())
        .count();
    assert_eq!(
        log_missing, 0,
        "{tag}: the keys the log held before the run"
    );
    assert!(
        (0..to).all(|k| read_vec(&opened, &sr_key(k)) == vec![sr_val(k)]),
        "{tag}: the run's commits before the failure"
    );
    assert!(
        (to..to + 10 + DW_PADS).all(|k| read_vec(&opened, &sr_key(k)).is_empty()),
        "{tag}: the batch whose commit answered the failure"
    );
    assert!(
        (1000..1010).all(|k| read_vec(&opened, &sr_key(k)) == vec![sr_val(k)]),
        "{tag}: the batch acknowledged after it"
    );
    drop(opened);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn a_runs_first_batch_on_the_file_whole_is_cut_before_its_name_goes() {
    dw_whole_batch_cut("first", 1, 0);
}

#[test]
fn a_runs_batch_on_the_file_whole_is_cut_back_behind_a_sync() {
    dw_whole_batch_cut("later", 3, 2);
}

/// Run A, under `EveryN`, closed into a seal by `Db::seal` before any
/// commit of it was due, its seal held before it writes anything
/// (`hold_seal_landing`), so its commits are on its file and synced by
/// nothing when it closes; then run B above it, to its first due commit.
/// A closed loose, so B's due commit syncs A's file before its own
/// (`Db::sync_wal`, the loose runs), and a power cut after it keeps both
/// runs' commits: a prefix. The copy is taken while every seal is held
/// before its write, so nothing lands inside it.
#[test]
fn a_runs_due_commit_after_a_run_closed_into_a_held_seal_outlives_that_runs_commits() {
    use std::os::unix::fs::MetadataExt;
    let d = scratch("dur-duelog-closed-run");
    let crash = scratch("dur-duelog-closed-run-crash");
    let opts = Options {
        segment: SegmentOptions {
            write_piece: 4096,
            ..SegmentOptions::default()
        },
        ..sr_opts(SyncPolicy::EveryN(5), base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.sync().unwrap();
    db.trace_wal_syncs(true);
    // Run A: two commits of batches longer than a write piece, neither
    // due, so their pieces are on A's file and synced by nothing.
    let a_keys = 100u32;
    sr_commits(&mut db, 0, a_keys, 50);
    assert_eq!(db.run_synced_bytes(), Some(0), "the premise, A not due");
    let (a_written, _) = db.run_written_and_held().expect("A is open");
    assert!(a_written > 0, "the premise, A's records are on its file");
    let a_ino = run_ino(&db, &d);
    let a_tmp = d.join(run_tmp_name(&db, &d));
    let a_len = std::fs::metadata(&a_tmp).unwrap().len();
    let a_synced = db.run_device_synced().expect("A is open").0;
    assert!(!db.wal_unsynced(), "the premise, the log owes nothing");
    db.hold_seal_landing(true);
    let mut next = a_keys;
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.seal().unwrap();
        let loose_before = db.seal_waits().loose_synced;
        // Run B: commits from A's greatest up, until one is due.
        let _ = dl_until_due(&mut db, &mut next, "run B");
        assert!(
            db.seal_waits().loose_synced > loose_before,
            "B's due commit synced A, which closed loose"
        );
        let inos: Vec<u64> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| common::is_run_file(&d, &e.file_name().to_string_lossy()))
            .map(|e| e.metadata().unwrap().ino())
            .collect();
        assert!(
            inos.contains(&a_ino),
            "the premise, A's temp name stays until a manifest names it"
        );
        let b_ino = *inos
            .iter()
            .find(|&&i| i != a_ino)
            .expect("the premise, B is a run of its own");
        assert_eq!(
            std::fs::metadata(&a_tmp).unwrap().len(),
            a_len,
            "the premise, A's seal held before it writes anything: A's file is what its \
             commits wrote, synced whole by B's due commit"
        );
        let b_synced = db.run_device_synced().expect("B is open").0;
        assert!(b_synced > 0, "the premise, B's due commit synced its file");
        let traced = db.wal_syncs_traced();
        copy_live(&db, &d, &crash);
        // Each run's file, under every name it has, cut to what its syncs
        // covered; the log to what its own did.
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            let ino = e.metadata().map(|m| m.ino()).ok();
            let keep = if ino == Some(a_ino) {
                a_len.max(a_synced)
            } else if ino == Some(b_ino) {
                b_synced
            } else {
                continue;
            };
            std::fs::OpenOptions::new()
                .write(true)
                .open(crash.join(e.file_name()))
                .unwrap()
                .set_len(keep)
                .unwrap();
        }
        power_cut_logs(&crash, &[&traced], WAL_HEAD, &[]);
    }));
    db.hold_seal_landing(false);
    if let Err(p) = caught {
        std::panic::resume_unwind(p);
    }
    drop(db);
    let opened = Db::open(&crash, opts).unwrap_or_else(|e| panic!("the cut opens: {e}"));
    let a_here = (0..a_keys)
        .filter(|&k| read_vec(&opened, &sr_key(k)) == vec![sr_val(k)])
        .count();
    let b_here = (a_keys..next)
        .filter(|&k| read_vec(&opened, &sr_key(k)) == vec![sr_val(k)])
        .count();
    assert!(
        b_here == (next - a_keys) as usize && a_here == a_keys as usize,
        "a power cut after run B's due commit keeps B's commits ({b_here} of {}) and run A's \
         older ones ({a_here} of {a_keys})",
        next - a_keys
    );
    drop(opened);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

// ---------------------------------------------------------------------
// helper-race: the helper thread behind a segment's writer syncs the file
// on an open file description of its own, so a writeback error its
// fdatasync meets is reported to the writer's own fdatasync as well, and
// a commit whose sync returns in the instant before the helper stores its
// error is not acknowledged over it. And the helper's failed sync at a
// seal's finish and at a merge's is the landing's failure.

/// Lets a held helper go when the test ends, on its own failure as well:
/// a writer's drop joins its helper.
struct ReleaseHelper(std::sync::Arc<HelperFault>);

impl Drop for ReleaseHelper {
    fn drop(&mut self) {
        self.0.hold_store(false);
    }
}

fn helper_seam(armed: bool, hold: bool) -> std::sync::Arc<HelperFault> {
    let f = std::sync::Arc::new(HelperFault::default());
    f.arm(armed);
    f.hold_store(hold);
    f
}

/// The trace "1 B B Y": a batch written, the helper's fdatasync and the
/// commit's begun, the device's error reported to the helper's, and the
/// commit's returning before the helper stores the error. The commit is
/// the failure's, and every call after it keeps it.
fn a_run_commit_beside_a_helper_sync_that_met_an_error(tag: &str, base: Options) {
    let d = scratch(&format!("dur-hrace-{tag}"));
    let fault = helper_seam(true, true);
    let opts = Options {
        sync: SyncPolicy::EveryN(2),
        segment: SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            helper_fault: Some(fault.clone()),
            ..Default::default()
        },
        ..base
    };
    let mut db = Db::create(&d, opts).unwrap();
    let _release = ReleaseHelper(fault.clone());
    // Ascending into an empty store: a direct run.
    for k in 0..3000u32 {
        db.append(&hkey(k), &hval(k));
    }
    db.commit().unwrap(); // the policy's first of two: no sync
    wait_for(
        "the helper's failed fdatasync, its error not yet stored",
        || fault.in_window(),
    );
    assert!(db.run_synced_bytes().is_some(), "the run is open");
    db.append(&hkey(3000), &hval(3000));
    let due = db.commit();
    fault.hold_store(false);
    assert!(
        due.is_err(),
        "{tag}: the policy's sync, returning while the helper held a writeback error it had \
         not stored, is not answered Ok"
    );
    wait_count_fault(&fault, "the helper's error stored");
    kept(db.commit(), "a commit of nothing after");
    kept(db.sync(), "a sync after");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

fn wait_count_fault(f: &HelperFault, what: &str) {
    wait_for(what, || f.failed() >= 1);
}

#[test]
fn a_run_commit_beside_a_helper_sync_that_met_an_error_answers_it() {
    a_run_commit_beside_a_helper_sync_that_met_an_error("plain", base());
}

/// Under a cipher the run's file is a memory file, which has no writeback
/// to fail and whose commits are frames of the log; the helper syncs it on
/// a description of its own all the same, and a seam's error there is the
/// commit's.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_run_commit_beside_a_helper_sync_that_met_an_error_answers_it_under_a_cipher() {
    a_run_commit_beside_a_helper_sync_that_met_an_error("cipher", under_cipher());
}

/// The same at the writer: a marked segment's `sync` returning while its
/// helper holds a failed fdatasync's error unstored answers the error,
/// whether the seam was armed before the writer was made or after.
#[test]
fn a_marked_segments_sync_beside_its_helpers_failed_sync_answers_it() {
    let d = scratch("dur-hrace-writer");
    for armed_at_create in [true, false] {
        let fault = helper_seam(armed_at_create, true);
        let opts = SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            helper_fault: Some(fault.clone()),
            ..Default::default()
        };
        let mut w =
            SegmentWriter::create(d.join(format!("run-{armed_at_create}.sup")), &opts).unwrap();
        fault.arm(true);
        let release = ReleaseHelper(fault.clone());
        w.set_inline_max(256);
        w.set_marks(true);
        for k in 0..3000u32 {
            w.begin(&hkey(k)).unwrap();
            w.value(&hval(k));
            w.end_with(false).unwrap();
        }
        w.mark().unwrap();
        wait_for(
            "the helper's failed fdatasync, its error not yet stored",
            || fault.in_window(),
        );
        let first = w.sync();
        drop(release);
        assert!(
        first.is_err(),
        "armed at create {armed_at_create}: a sync returning while the helper held a writeback \
         error it had not stored is not answered Ok"
    );
        assert!(w.sync().is_err(), "nor is the sync after it");
        drop(w);
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The helper's own open of the file failing -- no `/proc` -- leaves the
/// writer with no helper: the segment is written, synced by the writer and
/// finished whole, and no helper sync is made to fail.
///
/// Both kinds of writer: a marked one, which hashes its row's pieces on
/// its own thread whatever the helper does, and an unmarked one, which
/// would hand its row over to the helper and keeps it instead.
///
/// And at two strides: at the smaller the helper would be spawned before
/// the section's first whole piece, and at the larger with the writer's
/// row holding several of them, which the fallback keeps where it would
/// have handed them over.
#[test]
fn a_writer_whose_helper_cannot_open_its_file_writes_without_one() {
    let d = scratch("dur-hrace-noproc");
    for (marked, ahead) in [(true, 16384), (false, 16384), (true, 98304), (false, 98304)] {
        let fault = helper_seam(true, false);
        fault.refuse_reopen(true);
        let opts = SegmentOptions {
            write_piece: 4096,
            sync_ahead: ahead,
            helper_fault: Some(fault.clone()),
            ..Default::default()
        };
        let path = d.join(format!("seg-{marked}-{ahead}.sup"));
        let mut w = SegmentWriter::create(&path, &opts).unwrap();
        w.set_inline_max(256);
        w.set_marks(marked);
        for k in 0..3000u32 {
            w.begin(&hkey(k)).unwrap();
            w.value(&hval(k));
            w.end_with(false).unwrap();
        }
        if marked {
            w.mark().unwrap();
            w.sync().expect("the writer's sync, with no helper");
        }
        w.finish(1).expect("the finish, with no helper");
        assert_eq!(
            fault.failed(),
            0,
            "marked {marked}: no helper ran to fail a sync"
        );
        assert_eq!(
            fault.refused(),
            1,
            "marked {marked}: the writer asks for the helper's open once, and goes on without one"
        );
        // The open verifies the key section's checksum row.
        let blob = supdb::Blob::open(unsafe { supdb::bytes::MmapBytes::open(&path) }.unwrap())
            .unwrap_or_else(|e| panic!("marked {marked}: the segment opens whole: {e}"));
        assert_eq!(blob.count(&hkey(0)).unwrap(), 1);
        assert_eq!(blob.count(&hkey(2999)).unwrap(), 1);
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A helper that begins only once the finish has asked it to stop takes
/// the sync that is due at the stop, as an armed helper does whatever its
/// timing, and the finish answers that sync's failure: the stop is the
/// path the seal's and the merge's tests reach whenever their writer
/// outruns the helper's first turn.
#[test]
fn a_finish_answers_a_helper_sync_taken_at_the_stop() {
    let d = scratch("dur-hrace-atstop");
    let fault = helper_seam(true, false);
    fault.start_after_stop(true);
    let opts = SegmentOptions {
        write_piece: 4096,
        sync_ahead: 16384,
        helper_fault: Some(fault.clone()),
        ..Default::default()
    };
    let path = d.join("seg.sup");
    let mut w = SegmentWriter::create(&path, &opts).unwrap();
    w.set_inline_max(256);
    for k in 0..3000u32 {
        w.begin(&hkey(k)).unwrap();
        w.value(&hval(k));
        w.end_with(false).unwrap();
    }
    assert_eq!(
        fault.failed(),
        0,
        "the helper has not begun before the stop"
    );
    let r = w.finish(1);
    assert!(
        r.is_err(),
        "the finish answers the helper's sync that failed at the stop"
    );
    assert_eq!(
        fault.failed(),
        1,
        "the helper took the one sync due at the stop"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// A run whose refused batch could not be cut out of it for a failed sync, its
/// helper's, which the cut joins, is made a segment by no write after: the next
/// sync of its file may answer `Ok` over what that one lost, and a manifest would
/// name the segment. Every call answers what was kept, and the run's commits are
/// read from its table.
#[test]
fn a_run_cut_behind_a_failed_sync_is_made_no_segment() {
    let d = scratch("dur-hrace-cut");
    let fault = helper_seam(true, false);
    fault.start_after_stop(true);
    let opts = Options {
        sync: SyncPolicy::EveryN(100),
        segment: SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            helper_fault: Some(fault.clone()),
            ..Default::default()
        },
        ..base()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..3000u32 {
        db.append(&hkey(k), &hval(k));
    }
    db.commit().unwrap();
    assert_eq!(fault.failed(), 0, "premise: no sync of the helper's yet");
    db.fail_next_run_write();
    for k in 3000..3100u32 {
        db.append(&hkey(k), &hval(k));
    }
    kept(db.commit(), "the batch, and the sync the cut met");
    assert_eq!(fault.failed(), 1, "premise: the helper's, at the cut");
    fault.arm(false);
    for k in 4000..4002u32 {
        db.append(&hkey(k), &hval(k));
        kept(db.commit(), "a write after");
        run_stands(&db);
    }
    assert_eq!(read_vec(&db, &hkey(2999)), [hval(2999)]);
    assert!(read_vec(&db, &hkey(3000)).is_empty(), "the refused batch");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Two test seams on one writer: a helper's writeback seam, which sets
/// the writer to ask at every sync whether a helper's error reaches it, and
/// a failed fdatasync armed on the same writer. The armed failure is the
/// sync's answer, whether or not a helper sync has failed; the store's
/// run the same (`Db::fail_next_run_sync` beside `SegmentOptions::helper_fault`).
#[test]
fn a_sync_failed_by_a_test_beside_a_helper_seam_answers_the_failure() {
    let d = scratch("dur-hrace-twoseams");
    for helper_failed in [false, true] {
        let fault = helper_seam(helper_failed, false);
        let opts = SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            helper_fault: Some(fault.clone()),
            ..Default::default()
        };
        let path = d.join(format!("run-{helper_failed}.sup"));
        let mut w = SegmentWriter::create(&path, &opts).unwrap();
        w.set_inline_max(256);
        w.set_marks(true);
        // Records the mark leaves below the helper's stride: the helper
        // syncs once the file is `sync_ahead` past what is synced, and a
        // hundred of them marked left it at 16384 bytes, the stride
        // itself, so a helper that looked before the count below took a
        // sync, failed it where armed, and the count read 1.
        for k in 0..50u32 {
            w.begin(&hkey(k)).unwrap();
            w.value(&hval(k));
            w.end_with(false).unwrap();
        }
        w.mark().unwrap();
        let on_file = std::fs::metadata(d.join(format!("run-{helper_failed}.sup")))
            .unwrap()
            .len();
        assert!(
            on_file < opts.sync_ahead,
            "the premise: the marked file, {on_file} bytes, is below the helper's stride"
        );
        assert_eq!(fault.failed(), 0, "no helper runs below its stride");
        w.fail_next_sync();
        assert!(
            w.sync().is_err(),
            "helper armed {helper_failed}: the sync a test failed is answered the failure"
        );
        drop(w);
    }
    let fault = helper_seam(false, false);
    let opts = Options {
        sync: SyncPolicy::Always,
        segment: SegmentOptions {
            helper_fault: Some(fault.clone()),
            ..Default::default()
        },
        ..base()
    };
    let st = d.join("store");
    let mut db = Db::create(&st, opts).unwrap();
    db.append(&hkey(0), &hval(0));
    db.commit().unwrap();
    assert!(db.run_synced_bytes().is_some(), "the run is open");
    db.fail_next_run_sync();
    db.append(&hkey(1), &hval(1));
    assert!(
        db.commit().is_err(),
        "the run's commit whose fdatasync a test failed, beside a helper seam, answers it"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A helper's sync that failed is not tried again: the range it was for
/// counts as the helper's, its failure kept as every later sync's and the
/// finish's answer, so a sync falls due again only over what lands after
/// it -- at the stop as well, where an armed helper takes a sync that is
/// due. A retry would be answered `Ok` by the kernel over pages it marked
/// clean; here a helper that retried would retry at its stop for good, so
/// the finish is held to returning.
#[test]
fn a_helpers_failed_sync_is_not_tried_again() {
    let d = scratch("dur-hrace-noretry");
    let fault = helper_seam(true, false);
    let opts = SegmentOptions {
        write_piece: 4096,
        sync_ahead: 16384,
        helper_fault: Some(fault.clone()),
        ..Default::default()
    };
    let mut w = SegmentWriter::create(d.join("seg.sup"), &opts).unwrap();
    w.set_inline_max(256);
    w.set_marks(true);
    for k in 0..3000u32 {
        w.begin(&hkey(k)).unwrap();
        w.value(&hval(k));
        w.end_with(false).unwrap();
    }
    w.mark().unwrap();
    wait_count_fault(&fault, "the helper's due sync, failed");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = w.finish(1);
        let _ = tx.send(r.is_err());
    });
    let err = rx
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the finish returns: the helper takes no sync at its stop over a failed range");
    assert!(err, "the finish answers the helper's failed sync");
    let _ = std::fs::remove_dir_all(&d);
}

/// The descriptors this process holds open on `path`.
#[cfg(target_os = "linux")]
fn fds_on(path: &Path) -> Vec<i32> {
    let want = std::fs::canonicalize(path).unwrap();
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc/self/fd").unwrap().flatten() {
        let Ok(fd) = e.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if std::fs::read_link(e.path()).is_ok_and(|t| t == want) {
            out.push(fd);
        }
    }
    out
}

/// A descriptor's open flags, as `/proc/self/fdinfo` reads them.
#[cfg(target_os = "linux")]
fn fd_flags(fd: i32) -> u32 {
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).unwrap();
    let line = info
        .lines()
        .find_map(|l| l.strip_prefix("flags:"))
        .expect("a flags line");
    u32::from_str_radix(line.trim(), 8).unwrap()
}

/// The open flags of `path` opened read-only by the standard library
/// (`O_RDONLY | O_CLOEXEC`), as `/proc/self/fdinfo` reads them with what
/// the kernel adds to every open (`O_LARGEFILE`): what the helper's own
/// open of the file reads as, flag for flag.
#[cfg(target_os = "linux")]
fn open_flags(path: &Path) -> u32 {
    use std::os::unix::io::AsRawFd;
    let f = std::fs::File::open(path).unwrap();
    let flags = fd_flags(f.as_raw_fd());
    assert_eq!(
        flags & (libc::O_ACCMODE | libc::O_CLOEXEC) as u32,
        (libc::O_RDONLY | libc::O_CLOEXEC) as u32,
        "the reference open is read-only and closed on exec"
    );
    flags
}

/// Whether two of this process's descriptors are one open file
/// description.
#[cfg(target_os = "linux")]
fn one_description(a: i32, b: i32) -> bool {
    let pid = std::process::id() as libc::pid_t;
    // SAFETY: compares two of this process's descriptors; no memory.
    let r = unsafe { libc::syscall(libc::SYS_kcmp, pid, pid, 0, a, b) };
    assert!(r >= 0, "kcmp: {}", std::io::Error::last_os_error());
    r == 0
}

/// The helper's description is the writer's file opened again, readable,
/// closed on exec, and another description than the writer's, whatever
/// the width of the writer's descriptor's number, which names the file
/// the helper opens (`/proc/self/fd/<n>`); and the writer's sync answers
/// the error the helper met there before the helper stores it. Each width
/// is built by holding descriptors open below it until the writer's file
/// is given a number of that width, never a palindrome, so a number read
/// backwards is another number. The body runs in a process of its own,
/// this binary run again for this test alone: the descriptor table is the
/// process's, and the tests beside it in this one hold and free numbers
/// of their own, every two-digit one at times, so that no writer here
/// could be given one.
#[cfg(target_os = "linux")]
#[test]
fn a_helpers_description_is_its_own_at_every_width_of_the_writers_descriptor() {
    const ALONE: &str = "SUPDB_TEST_DESCRIPTOR_WIDTHS";
    if std::env::var_os(ALONE).is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_helpers_description_is_its_own_at_every_width_of_the_writers_descriptor",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(ALONE, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && text.contains("1 passed"),
            "the test in a process of its own: {text}"
        );
        return;
    }
    use std::os::unix::io::AsRawFd;
    let d = scratch("dur-hrace-width");
    let mut held: Vec<std::fs::File> = Vec::new();
    for width in [2u32, 3, 4] {
        let (lo, hi) = (10i32.pow(width - 1), 10i32.pow(width));
        let palindrome = |n: i32| {
            let s = n.to_string();
            s.chars().rev().collect::<String>() == s
        };
        let fault = helper_seam(true, true);
        let opts = SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            helper_fault: Some(fault.clone()),
            ..Default::default()
        };
        let path = d.join(format!("run-{width}.sup"));
        let mut built = None;
        for _ in 0..1000 {
            while held.last().is_none_or(|f| f.as_raw_fd() < lo) {
                held.push(std::fs::File::open("/dev/null").unwrap());
            }
            let w = SegmentWriter::create(&path, &opts).unwrap();
            let fds = fds_on(&path);
            assert_eq!(fds.len(), 1, "the writer alone holds its new file: {fds:?}");
            if (lo..hi).contains(&fds[0]) && !palindrome(fds[0]) {
                built = Some((w, fds[0]));
                break;
            }
            drop(w);
            let _ = std::fs::remove_file(&path);
            // The number just given back is held, so the next is another.
            held.push(std::fs::File::open("/dev/null").unwrap());
        }
        let (mut w, wfd) =
            built.unwrap_or_else(|| panic!("a writer's descriptor of {width} digits"));
        // Dropped before the writer, whose drop joins the held helper.
        let release = ReleaseHelper(fault.clone());
        w.set_inline_max(256);
        w.set_marks(true);
        for k in 0..3000u32 {
            w.begin(&hkey(k)).unwrap();
            w.value(&hval(k));
            w.end_with(false).unwrap();
        }
        w.mark().unwrap();
        wait_for(
            &format!("width {width}: the helper's failed fdatasync, its error not yet stored"),
            || fault.in_window(),
        );
        let fds = fds_on(&path);
        let others: Vec<i32> = fds
            .iter()
            .copied()
            .filter(|&fd| !one_description(fd, wfd))
            .collect();
        assert!(
            !others.is_empty(),
            "width {width}: the helper holds a description of the writer's file of its own              (writer's fd {wfd}, every fd on the file {fds:?})"
        );
        for &fd in &fds {
            assert!(
                fd_flags(fd) & libc::O_CLOEXEC as u32 != 0,
                "width {width}: fd {fd} on the segment's file is closed on exec"
            );
        }
        let want = open_flags(&path);
        for &fd in &others {
            assert_eq!(
                fd_flags(fd),
                want,
                "width {width}: the helper's fd {fd} is the file opened read-only and closed on \
                 exec, and nothing else"
            );
        }
        let first = w.sync();
        drop(release);
        assert!(
            first.is_err(),
            "width {width}: a sync returning while the helper held a writeback error it had not \
             stored is not answered Ok"
        );
        drop(w);
    }
    drop(held);
    let _ = std::fs::remove_dir_all(&d);
}

/// A writer with no test's seam -- every store's writer -- gives its
/// helper the file opened again: a description of the helper's own,
/// read-only and closed on exec, held while the helper runs and closed
/// with it at the finish. Both kinds of writer, as the helper's row is
/// handed over by one and not the other.
#[cfg(target_os = "linux")]
#[test]
fn a_helper_with_no_seam_syncs_on_a_description_of_its_own() {
    let d = scratch("dur-hrace-noseam");
    for marked in [true, false] {
        let opts = SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            ..Default::default()
        };
        let path = d.join(format!("seg-{marked}.sup"));
        let mut w = SegmentWriter::create(&path, &opts).unwrap();
        let fds = fds_on(&path);
        assert_eq!(
            fds.len(),
            1,
            "marked {marked}: the writer alone holds its new file: {fds:?}"
        );
        let wfd = fds[0];
        w.set_inline_max(256);
        w.set_marks(marked);
        for k in 0..3000u32 {
            w.begin(&hkey(k)).unwrap();
            w.value(&hval(k));
            w.end_with(false).unwrap();
        }
        // A marked writer's records go to the file at its mark.
        if marked {
            w.mark().unwrap();
        }
        let fds = fds_on(&path);
        let others: Vec<i32> = fds.iter().copied().filter(|&fd| fd != wfd).collect();
        assert_eq!(
            others.len(),
            1,
            "marked {marked}: a helper runs and holds one descriptor on the file \
             (writer's fd {wfd}, every fd on the file {fds:?})"
        );
        let h = others[0];
        assert!(
            !one_description(h, wfd),
            "marked {marked}: the helper's fd {h} is a description of its own, not the writer's"
        );
        assert_eq!(
            fd_flags(h),
            open_flags(&path),
            "marked {marked}: the helper's fd {h} is the file opened read-only and closed on \
             exec, and nothing else"
        );
        assert!(
            fd_flags(h) & libc::O_CLOEXEC as u32 != 0,
            "marked {marked}: the helper's fd {h} is closed on exec"
        );
        if marked {
            w.sync().expect("the writer's sync");
        }
        w.finish(1).expect("the finish");
        assert!(
            fds_on(&path).is_empty(),
            "marked {marked}: the helper's description is closed with it: {:?}",
            fds_on(&path)
        );
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A seal whose output's helper fdatasync failed: the finish joins the
/// helper and takes its error before the segment is renamed into place, so
/// the seal fails before its readable landing. No segment is on disk under
/// a live name, no manifest names one or covers the writes, and the flush
/// answers the failure; the reopen replays the log.
/// The flush is one that waits for its seal's sync, since the seal of one
/// answered before it has no helper.
#[test]
fn a_seal_whose_helper_sync_failed_is_named_by_no_manifest() {
    let d = scratch("dur-hrace-seal");
    let fault = helper_seam(true, false);
    let opts = Options {
        direct_ingest: false,
        drain_answers_readable: false,
        segment: SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            helper_fault: Some(fault.clone()),
            ..Default::default()
        },
        ..base()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = SsModel::new();
    for k in (0..3000u32).rev() {
        let v = String::from_utf8(hval(k)).unwrap();
        ss_put(&mut db, &mut model, &hkey(k), &v);
    }
    db.commit().unwrap();
    let flushed = db.flush();
    let settled = db.settle();
    assert!(fault.failed() >= 1, "the seal's helper met its failure");
    assert!(
        seg_names(&d).is_empty(),
        "no segment of the failed seal is under a live name: {:?}",
        seg_names(&d)
    );
    let (_, covered, names) = ss_newest(&d).expect("a manifest");
    assert!(names.is_empty(), "a manifest names {names:?}");
    assert_eq!(
        covered, 0,
        "a manifest covers the writes of the failed seal"
    );
    ss_check(&db, &model, "after the failure");
    for (what, r) in [("the flush", flushed), ("a settle after it", settled)] {
        match r {
            Ok(()) => panic!("{what}: answered Ok over the seal's failed helper sync"),
            Err(e) => assert!(
                e.to_string().contains("Input/output error"),
                "{what}: answered with an error that is not the helper's: {e}"
            ),
        }
    }
    assert!(db.seals_wedged(), "the seal's failure stops the queue");
    drop(db);
    let reopen = Options {
        segment: SegmentOptions::default(),
        ..opts
    };
    let db = Db::open(&d, reopen).expect("the store opens");
    ss_check(&db, &model, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A merge whose output's helper fdatasync failed: the finish takes the
/// helper's error before the piece is renamed into place, the merge lands
/// nothing, the store's segments and its manifest are as they were, and
/// the commit after it answers the failure.
#[test]
fn a_merge_whose_helper_sync_failed_lands_nothing() {
    let d = scratch("dur-hrace-merge");
    let fault = helper_seam(false, false);
    let base = Options {
        segment: SegmentOptions {
            write_piece: 64 << 10,
            sync_ahead: 256 << 10,
            helper_fault: Some(fault.clone()),
            ..Default::default()
        },
        ..base()
    };
    let mut model = SsModel::new();
    let armed = fault.clone();
    let (mut db, opts) = ss_store_with_a_merge_due(&d, base, &mut model, move |db| {
        armed.arm(true);
        db.hold_merge_landing(true)
    });
    db.hold_merge_landing(false);
    wait_for("the merge's end", || !db.in_flight().1);
    assert!(fault.failed() >= 1, "the merge's helper met its failure");
    let e = ss_commit_answer(&mut db);
    assert!(
        e.to_string().contains("Input/output error"),
        "the commit after the merge answers its helper's failure: {e}"
    );
    let on_disk = seg_names(&d);
    let mut named = ss_names(&d);
    named.sort();
    let mut disk = on_disk.clone();
    disk.sort();
    assert_eq!(
        disk, named,
        "a segment of the failed merge is under a live name"
    );
    assert_eq!(
        db.levels(),
        (1, 2),
        "the partition and its two pieces stand"
    );
    ss_check(&db, &model, "after the failure");
    fault.arm(false);
    drop(db);
    let db = Db::open(&d, opts).expect("the store opens");
    ss_check(&db, &model, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

// ---------------------------------------------------------------------
// drain-order: a drain's run job, which lands durable only at the
// writer's ask after its presync (`SealJob::awaits_writer`), is named
// durable by the flush that closed the run, before the flush answers; and
// the presync's test seams, one byte loaded once, hold and fail apart.

/// A flush that closes an ordered run hands its seal a job that waits for
/// the writer's word, and the word is the flush's own ask: when the flush
/// answers `Ok`, the newest slot names the run's segment durable, with
/// nothing after the flush to land it. `inline` runs the segment work on
/// the writer's thread (`Options::publish_in_background` off). `strict`
/// answers no drain at its seal's readable landing
/// (`Options::drain_answers_readable` off), and `presync` closes the run
/// on the seal thread with its records synced on the writer
/// (`Options::close_readable_inline` off), whose job waits for the word.
/// A drain answered early gives the word with its ask, and its slot
/// follows in the loop.
fn do_drain_lands_its_run(tag: &str, inline: bool, strict: bool, presync: bool) {
    let d = scratch(&format!("dur-do-lands-{tag}"));
    let opts = Options {
        publish_in_background: !inline,
        drain_answers_readable: !strict,
        close_readable_inline: !presync,
        ..base()
    };
    let early = !inline && !strict;
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..3000u32 {
        db.append(&ss_key(k), &ss_val(k));
        if k % 300 == 299 {
            db.commit().unwrap();
        }
    }
    // Where the drain may answer early, its seal held between its phases
    // across the flush: the early answer is the one at the seal's readable
    // landing, and a seal thread that returned before the segment work
    // took that landing left nothing to answer early -- the drain was
    // answered at the durable landing, no later, and one run in thirteen
    // beside four busy loops read `drains_early` 0. Lifted once the flush
    // answers, or after a minute, so a flush that waits for the durable
    // landing ends red and not parked.
    let lifter = early.then(|| {
        let h = db.reader().unwrap();
        h.hold_seal_durable_from_handle(true);
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let t = std::thread::spawn(move || {
            let _ = rx.recv_timeout(std::time::Duration::from_secs(60));
            h.hold_seal_durable_from_handle(false);
        });
        (tx, t)
    });
    db.flush().unwrap();
    let answered_held = db.seal_waits().drains_early;
    if let Some((tx, t)) = lifter {
        drop(tx);
        t.join().expect("the lifter");
    }
    assert_eq!(
        answered_held,
        u64::from(early),
        "{tag}: the drain answered early where it may"
    );
    if early {
        db.settle().unwrap();
    }
    let (_, _, names) = ss_newest(&d).expect("a manifest");
    assert!(
        !names.is_empty() && names.iter().all(|(_, pending)| !pending),
        "{tag}: the flush answered with its run's segment not named durable: {names:?}"
    );
    let on_disk = seg_names(&d);
    for (n, _) in &names {
        assert!(
            on_disk.contains(n),
            "{tag}: the slot names {n}, not in {on_disk:?}"
        );
    }
    for k in [0u32, 1499, 2999] {
        assert_eq!(read_vec(&db, &ss_key(k)), vec![ss_val(k)], "{tag}");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_drain_names_its_runs_segment_durable_before_it_answers() {
    do_drain_lands_its_run("background", false, true, false);
    do_drain_lands_its_run("background-presync", false, false, true);
    do_drain_lands_its_run("background-strict-presync", false, true, true);
    do_drain_lands_its_run("background-early", false, false, false);
}

#[test]
fn a_drain_names_its_runs_segment_durable_before_it_answers_inline() {
    do_drain_lands_its_run("inline", true, false, false);
    do_drain_lands_its_run("inline-presync", true, false, true);
}

/// Under a cipher the run's job awaits the writer as in the clear; the
/// slot is sealed, so the flush's work is read back by a reopen.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_drain_lands_its_run_under_a_cipher() {
    let d = scratch("dur-do-lands-cipher");
    let opts = under_cipher();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..3000u32 {
        db.append(&ss_key(k), &ss_val(k));
        if k % 300 == 299 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    assert_ne!(db.levels(), (0, 0), "premise: the run's segment is live");
    db.settle().unwrap();
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    for k in [0u32, 1499, 2999] {
        assert_eq!(read_vec(&db, &ss_key(k)), vec![ss_val(k)], "reopened");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store for the presync seams' tests: an ordered load under a policy
/// that leaves the run's records to the presync, written in small pieces,
/// whose drain answers behind its slot, so that the loop publishes the run's
/// segment while the presync is held.
fn ps_opts() -> Options {
    Options {
        sync: SyncPolicy::EveryN(1_000_000),
        segment: SegmentOptions {
            write_piece: 4096,
            ..Default::default()
        },
        drain_syncs_beside: false,
        ..base()
    }
}

/// An ordered run of three thousand keys from `from`, committed in
/// batches of three hundred.
fn ps_run(db: &mut Db, from: u32) {
    for k in from..from + 3000 {
        db.append(&ss_key(k), &ss_val(k));
        if k % 300 == 299 {
            db.commit().unwrap();
        }
    }
}

/// A watchdog over a flush held at its presync: should the flush not
/// have answered within `secs`, it lifts the hold itself, so a test whose
/// lift never comes fails at its own assertion instead of hanging, and
/// answers whether it had to; should its own lift not free the flush
/// either, it ends the process, on its own stderr.
fn ps_watchdog(
    h: Reader,
    flushed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    secs: u64,
) -> std::thread::JoinHandle<bool> {
    std::thread::spawn(move || {
        let answered = |limit: u64| {
            let t = std::time::Instant::now();
            while !flushed.load(std::sync::atomic::Ordering::Acquire) {
                if t.elapsed() > std::time::Duration::from_secs(limit) {
                    return false;
                }
                // Kept (tests/data/sleeps.txt): a watchdog: wall time past its
                // bound is its quantity, lifting the hold so a flush that never
                // answers fails at its own assertion.
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            true
        };
        if answered(secs) {
            return false;
        }
        h.hold_presync(false);
        if !answered(20) {
            use std::io::Write;
            if let Ok(mut e) = std::fs::OpenOptions::new().write(true).open("/dev/stderr") {
                let _ = writeln!(e, "watchdog: a lifted presync hold still holds the flush");
            }
            std::process::exit(101);
        }
        true
    })
}

/// The presync's hold (`Reader::hold_presync`) lifted as the thread that is
/// to lift it ends, a wait of its that failed included, so that the flush
/// the writer is held in returns and the test says what failed.
struct LiftPresync<'a>(&'a Reader);

impl Drop for LiftPresync<'_> {
    fn drop(&mut self) {
        self.0.hold_presync(false);
    }
}

/// Waits, from a test's thread, for the writer's presync to be waiting
/// at the hold -- the presync says so itself, so a presync that never
/// waited fails here and not by a race with a sleep -- and then for the
/// run's segment to be published while the writer stays held there.
fn ps_wait_held(h: &Reader) {
    wait_for("the writer's presync waiting at the hold", || {
        h.presync_hold_state().1
    });
    wait_for("the run's segment published", || h.levels() != (0, 0));
}

/// The presync's seams share one byte: a hold with no failure armed waits
/// and then syncs, and the flush answers `Ok` with nothing injected; a
/// failure armed and a hold lifted before the flush fails it without a
/// wait. Each seam's bit is taken apart from the other's.
#[test]
fn the_presync_seams_hold_and_fail_apart() {
    let d = scratch("dur-do-seams");
    let mut db = Db::create(&d, ps_opts()).unwrap();
    ps_run(&mut db, 0);
    let h = db.reader().unwrap();
    db.hold_presync(true);
    let held = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flushed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watchdog = ps_watchdog(db.reader().unwrap(), flushed.clone(), 30);
    let (seen, done) = (held.clone(), flushed.clone());
    let lifter = std::thread::spawn(move || {
        // The writer waiting at its presync, the run's segment published
        // meanwhile, and the flush still not answered a while after: the
        // hold holds it there until it is lifted.
        ps_wait_held(&h);
        // Kept (tests/data/sleeps.txt): an absence over a window: the flush has
        // not answered a while after the writer is held, and no count marks an
        // answer that did not come.
        std::thread::sleep(std::time::Duration::from_millis(100));
        let waited = !done.load(std::sync::atomic::Ordering::Acquire);
        seen.store(waited, std::sync::atomic::Ordering::Release);
        h.hold_presync(false);
    });
    db.flush().unwrap();
    flushed.store(true, std::sync::atomic::Ordering::Release);
    lifter.join().unwrap();
    assert!(
        !watchdog.join().unwrap(),
        "the hold was lifted by the watchdog, not by the test's lift"
    );
    assert!(
        held.load(std::sync::atomic::Ordering::Acquire),
        "the flush answered with the presync's hold still on"
    );
    assert_eq!(
        db.failed_presync_extent(),
        None,
        "a hold armed alone injected a failure"
    );
    assert_eq!(
        db.presync_hold_state(),
        (false, false),
        "the held presync still says it waits after it answered"
    );
    // A failure armed alone: the next flush's presync fails, and no hold
    // left from the first keeps it waiting.
    ps_run(&mut db, 3000);
    db.fail_next_presync();
    let e = db
        .flush()
        .expect_err("the flush answers its armed presync failure");
    assert!(
        e.to_string()
            .contains("the records' sync failed (injected)"),
        "the flush answers the injected presync: {e}"
    );
    assert!(
        db.failed_presync_extent().is_some(),
        "the failure was injected"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A failure armed and then a hold: the hold arms beside the failure
/// without clearing it, the writer waits before it takes the failure --
/// nothing injected while it is held -- and the failure fires once the
/// hold is lifted.
#[test]
fn a_held_presync_takes_the_failure_armed_before_the_hold_after_its_lift() {
    let d = scratch("dur-do-seams-both");
    let mut db = Db::create(&d, ps_opts()).unwrap();
    ps_run(&mut db, 0);
    db.fail_next_presync();
    db.hold_presync(true);
    let h = db.reader().unwrap();
    let flushed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watchdog = ps_watchdog(db.reader().unwrap(), flushed.clone(), 30);
    let done = flushed.clone();
    let lifter = std::thread::spawn(move || {
        ps_wait_held(&h);
        // Kept (tests/data/sleeps.txt): an absence over a window: the flush has
        // not answered a while after the writer is held, and no count marks an
        // answer that did not come.
        std::thread::sleep(std::time::Duration::from_millis(100));
        let answered = done.load(std::sync::atomic::Ordering::Acquire);
        let injected = h.failed_presync_extent();
        h.hold_presync(false);
        (answered, injected)
    });
    let r = db.flush();
    flushed.store(true, std::sync::atomic::Ordering::Release);
    let (answered, injected) = lifter.join().unwrap();
    assert!(
        !watchdog.join().unwrap(),
        "the hold was lifted by the watchdog, not by the test's lift"
    );
    assert!(!answered, "the flush answered with the presync's hold on");
    assert_eq!(
        injected, None,
        "the armed failure was taken while the presync was held"
    );
    let e = r.expect_err("the failure armed before the hold fires after the lift");
    assert!(
        e.to_string()
            .contains("the records' sync failed (injected)"),
        "the flush answers the injected presync: {e}"
    );
    assert!(
        db.failed_presync_extent().is_some(),
        "the failure was injected"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// An injected presync failure is taken once, and kept (`Db::lost`): the
/// store refuses every commit and flush after it before any run closes,
/// so nothing presyncs again -- with nothing armed the first failure's
/// record stands, and armed again, no presync takes it. Once a store whose
/// queue the failure stopped closed a later run and presynced it, and the
/// failure armed again failed the new run's file.
fn ps_failure_taken_once(tag: &str) {
    let d = scratch(&format!("dur-do-seams-once-{tag}"));
    let mut db = Db::create(&d, ps_opts()).unwrap();
    let more = |db: &mut Db, from: u32| {
        for k in from..from + 3000 {
            db.append(&ss_key(k), &ss_val(k));
            if k % 300 == 299 {
                kept_for(
                    db.commit(),
                    "the records' sync failed (injected)",
                    &format!("{tag}: a commit after the failure"),
                );
            }
        }
    };
    ps_run(&mut db, 0);
    db.fail_next_presync();
    db.flush()
        .expect_err("the flush answers its armed presync failure");
    let first = db
        .failed_presync_extent()
        .expect("the failure was injected");
    more(&mut db, 3000);
    kept_for(
        db.flush(),
        "the records' sync failed (injected)",
        &format!("{tag}: a flush after the failure"),
    );
    assert_eq!(
        db.failed_presync_extent(),
        Some(first),
        "{tag}: a failure armed once failed a second presync"
    );
    more(&mut db, 6000);
    db.fail_next_presync();
    kept_for(
        db.flush(),
        "the records' sync failed (injected)",
        &format!("{tag}: a flush with a failure armed again"),
    );
    assert_eq!(
        db.failed_presync_extent(),
        Some(first),
        "{tag}: a store that keeps a failure presynced a later run"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_injected_presync_failure_is_taken_once_and_kept() {
    ps_failure_taken_once("writer");
}

/// A failure armed while the writer's presync is held is that presync's:
/// the hold is before the presync looks at what is armed, so the flush
/// answers the failure once the hold is lifted.
#[test]
fn a_failure_armed_under_a_held_presync_is_taken_at_its_lift() {
    let d = scratch("dur-do-seams-during");
    let mut db = Db::create(&d, ps_opts()).unwrap();
    ps_run(&mut db, 0);
    db.hold_presync(true);
    let h = db.reader().unwrap();
    let flushed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watchdog = ps_watchdog(db.reader().unwrap(), flushed.clone(), 30);
    let done = flushed.clone();
    let lifter = std::thread::spawn(move || {
        ps_wait_held(&h);
        // Kept (tests/data/sleeps.txt): an absence over a window: the flush has
        // not answered a while after the writer is held, and no count marks an
        // answer that did not come.
        std::thread::sleep(std::time::Duration::from_millis(100));
        let answered = done.load(std::sync::atomic::Ordering::Acquire);
        h.fail_next_presync();
        h.hold_presync(false);
        answered
    });
    let r = db.flush();
    flushed.store(true, std::sync::atomic::Ordering::Release);
    let answered = lifter.join().unwrap();
    assert!(
        !watchdog.join().unwrap(),
        "the hold was lifted by the watchdog, not by the test's lift"
    );
    assert!(!answered, "the flush answered with the presync's hold on");
    let e = r.expect_err("the failure armed under the hold fires at the lift");
    assert!(
        e.to_string()
            .contains("the records' sync failed (injected)"),
        "the flush answers the injected presync: {e}"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

// ---------------------------------------------------------------------
// open-cost: what an open reads to make its checks, counted through the
// record kept for the store's directory of the open's own reads (`Db::trace_dir_io`): each
// manifest slot file opened once, read and made durable through the one
// descriptor; a plain store's named segments looked for in the listing the
// open makes anyway, never one by one (under a cipher, where the listing
// is of the store's names and not of what the directory holds, one by
// one); an unnamed segment's last key looked up in the segments whose
// fences hold it, not in every segment; and an open that refuses a slot
// at its checks replays no log first.
// ---------------------------------------------------------------------

/// The entries of the record kept for `d` from `from` on of kind `what` for a
/// file under `d` (a store under a cipher records a kept file under the
/// store's marker), by file name.
fn oc_calls(d: &Path, from: usize, what: &str) -> Vec<String> {
    Db::trace_dir_io(d, true)
        .split_off(from)
        .into_iter()
        .filter(|(w, p)| *w == what && p.starts_with(d))
        .map(|(_, p)| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

/// What each key of a store reads: its values in order.
type OcModel = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

/// A store of several flushes, each landing a slot, so both slot files
/// stand, closed cleanly.
fn oc_store(tag: &str, base: Options) -> (PathBuf, Options, OcModel) {
    let d = scratch(&format!("oc-{tag}"));
    let opts = Options {
        flush_schedules: true,
        ..base
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model = BTreeMap::new();
    for r in 0..3u32 {
        for k in (0..1500u32).rev() {
            let k = format!("{r}-{}", key(k)).into_bytes();
            db.put(&k, b"v");
            model.insert(k, vec![b"v".to_vec()]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    }
    db.close().unwrap();
    for s in OO_SLOTS {
        assert!(
            d.join(s).exists(),
            "{tag}: premise: the slot file {s} stands"
        );
    }
    (d, opts, model)
}

fn an_open_reads_each_slot_once(tag: &str, base: Options) {
    let (d, opts, model) = oc_store(&format!("slots-{tag}"), base);
    let from = Db::trace_dir_io(&d, true).len();
    let db = Db::open(&d, opts).unwrap();
    let mut read = oc_calls(&d, from, "read_slot");
    read.sort();
    assert_eq!(
        read,
        OO_SLOTS.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        "{tag}: the open opened each slot file once, to read it and to make it durable"
    );
    let synced = oc_calls(&d, from, "sync_slot");
    assert_eq!(
        synced.len(),
        2,
        "{tag}: both slot files made durable by the open: {synced:?}"
    );
    // Each slot file's fdatasync made through the descriptor its read
    // opened: the same number, and the same open file description, whose
    // offset the read left at the file's end where a second open of the
    // file starts at nothing.
    let desc: Vec<_> = Db::trace_slot_descriptors(&d)
        .into_iter()
        .filter(|(_, p, _, _)| p.starts_with(&d))
        .collect();
    Db::trace_dir_io(&d, false);
    for s in OO_SLOTS {
        let of = |what: &str| -> Vec<(i32, u64)> {
            desc.iter()
                .filter(|(w, p, _, _)| {
                    *w == what && p.file_name().unwrap() == std::ffi::OsStr::new(s)
                })
                .map(|&(_, _, fd, at)| (fd, at))
                .collect()
        };
        let (read, sync) = (of("read_slot"), of("sync_slot"));
        let len = std::fs::metadata(d.join(s)).unwrap().len();
        assert!(len > 0, "{tag}: premise: the slot file {s} holds a slot");
        assert_eq!(
            (read.len(), sync.len()),
            (1, 1),
            "{tag}: {s} read once and synced once: {desc:?}"
        );
        assert_eq!(
            read[0],
            (read[0].0, len),
            "{tag}: {s} read whole through its descriptor"
        );
        assert_eq!(
            sync[0], read[0],
            "{tag}: {s} made durable through the descriptor its read opened, not a second open \
             of the file"
        );
    }
    oo_holds(&db, &model, tag);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_open_opens_each_slot_file_once() {
    an_open_reads_each_slot_once("plain", base());
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn an_open_opens_each_slot_file_once_under_a_cipher() {
    an_open_reads_each_slot_once("cipher", under_cipher());
}

fn an_open_looks_for_named_segments(tag: &str, base: Options, one_by_one: bool) {
    let (d, opts, model) = oc_store(&format!("named-{tag}"), base);
    let from = Db::trace_dir_io(&d, true).len();
    let db = Db::open(&d, opts).unwrap();
    let looked = oc_calls(&d, from, "on_device");
    Db::trace_dir_io(&d, false);
    // What the slot taken names: the store's segments as it opened.
    let named = db.segments();
    assert!(
        named >= 2,
        "{tag}: premise: the slot names several segments: {named}"
    );
    if one_by_one {
        let mut once = looked.clone();
        once.sort();
        once.dedup();
        assert_eq!(
            (looked.len(), once.len()),
            (named, named),
            "{tag}: each named segment's envelope looked for once: {looked:?}"
        );
    } else {
        assert!(
            looked.is_empty(),
            "{tag}: the open looked for named segments one by one where its listing says \
             which are there: {looked:?}"
        );
    }
    oo_holds(&db, &model, tag);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_plain_open_finds_its_named_segments_in_its_listing() {
    an_open_looks_for_named_segments("plain", base(), false);
}

/// Under a cipher the listing is of the store's own names, which the slot
/// read gave it; whether each envelope is in the directory is asked of the
/// directory, one by one. Held, not fixed: it passes before and after.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn an_open_under_a_cipher_looks_for_each_named_envelope() {
    an_open_looks_for_named_segments("cipher", under_cipher(), true);
}

/// The two fences a segment's name carries, `None` where it carries none
/// (a `seg-` name, whose range is the store's).
fn oc_fence(name: &str) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let rest = name
        .strip_prefix("par-")
        .or_else(|| name.strip_prefix("pcs-"))?
        .strip_suffix(".sup")?;
    let f: Vec<&str> = rest.split('-').collect();
    let unhex = |s: &str| -> Vec<u8> {
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
            .collect()
    };
    Some((unhex(f[2]), (!f[3].is_empty()).then(|| unhex(f[3]))))
}

/// A store of three partitions, then a merge over the middle one held at
/// its landing and the store copied there: the copy's slot names the
/// three partitions, and the merge's outputs stand unnamed beside them,
/// newer than every named segment and within what the slot covers. The
/// open holds the outputs' last keys to what the slot names, and reads
/// for it only the segments whose fences take in the middle range.
#[test]
fn an_open_after_a_crash_reads_only_the_segments_over_an_unnamed_segments_keys() {
    let d = scratch("oc-route");
    let c = scratch("oc-route-kill");
    let opts = Options {
        partition_on_flush: false,
        flush_schedules: true,
        seal_bytes: 1 << 20,
        l0_trigger: 1000,
        // A store of files: it lists the merge's unnamed outputs.
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for p in ["a", "m", "z"] {
        for k in (0..2000u32).rev() {
            let k = format!("{p}-{k:06}").into_bytes();
            db.put(&k, b"v0");
            model.insert(k, vec![b"v0".to_vec()]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    }
    for k in (0..2000u32).step_by(3) {
        let k = format!("m-{k:06}").into_bytes();
        db.put(&k, b"v1");
        model.insert(k, vec![b"v1".to_vec()]);
    }
    db.commit().unwrap();
    db.hold_merge_landing(true);
    db.flush().unwrap();
    wait_for("the merge at its landing hold", || {
        db.merge_waits_at_landing()
    });
    copy_live(&db, &d, &c);
    db.hold_merge_landing(false);
    drop(db);
    let named: Vec<String> = oo_names(&std::fs::read(&oo_by_age(&c)[0]).unwrap())
        .1
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let unnamed: Vec<String> = seg_names(&c)
        .into_iter()
        .filter(|n| !named.contains(n))
        .collect();
    assert!(
        !unnamed.is_empty(),
        "premise: the merge's outputs stand unnamed: {named:?}"
    );
    // What a key of the middle range may lie in, by the names' fences.
    let over = |n: &String| match oc_fence(n) {
        None => true,
        Some((lo, hi)) => {
            lo.as_slice() <= b"m-999999".as_slice()
                && hi.is_none_or(|h| h.as_slice() > b"m-000000".as_slice())
        }
    };
    assert!(
        named.iter().any(|n| !over(n)),
        "premise: a named segment whose fences leave the middle range out: {named:?}"
    );
    let from = Db::trace_dir_io(&c, true).len();
    let db = Db::open(&c, opts).expect("the window opens");
    let read = oc_calls(&c, from, "open_holder");
    Db::trace_dir_io(&c, false);
    assert!(
        !read.is_empty(),
        "premise: the open read segments for the outputs' keys"
    );
    for n in &read {
        assert!(
            named.contains(n) && over(n),
            "the open read {n}, whose fences leave the outputs' keys out, for them \
             (named {named:?}, read {read:?})"
        );
    }
    oo_holds(&db, &model, "route");
    drop(db);
    let _ = std::fs::remove_dir_all(&c);
    let _ = std::fs::remove_dir_all(&d);
}

/// A flushed run whose slot is damaged after its temp name retired, with
/// a write after the flush in the log: the open refuses at its checks of
/// the slot, and replays no log file before it does.
#[test]
fn an_open_that_refuses_an_unnamed_segment_replays_no_log_first() {
    let d = scratch("oc-noreplay");
    let c = scratch("oc-noreplay-kill");
    let opts = Options {
        partition_on_flush: true,
        flush_schedules: true,
        drain_names_partition: true,
        ..base()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..2000u32 {
        db.append(key(k).as_bytes(), b"acked");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.put(key(0).as_bytes(), b"again");
    db.commit().unwrap();
    copy_live(&db, &d, &c);
    drop(db);
    assert!(!open_run(&c), "premise: the run's temp name retired");
    assert!(
        wal_names(&c)
            .iter()
            .any(|w| std::fs::metadata(c.join(w)).unwrap().len() > 64),
        "premise: the log holds the write after the flush"
    );
    oo_damage(&oo_by_age(&c)[0]);
    let from = Db::trace_dir_io(&c, true).len();
    oo_refused(&c, &opts, OO_KEYS, "noreplay");
    let replayed = oc_calls(&c, from, "replay");
    Db::trace_dir_io(&c, false);
    assert!(
        replayed.is_empty(),
        "an open that refuses at its checks of the slot replayed {replayed:?} first"
    );
    let _ = std::fs::remove_dir_all(&c);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store that has not partitioned yet: its segments are `seg-` pieces,
/// whose names carry no fences and so take in every key. The first merge,
/// held at its landing and the store copied there, leaves its outputs
/// unnamed beside the pieces; the open holds their last keys to the
/// pieces, which it may not pass over for want of fences.
#[test]
fn an_open_after_a_crash_holds_an_unnamed_segments_keys_to_pieces_without_fences() {
    let d = scratch("oc-seg");
    let c = scratch("oc-seg-kill");
    let opts = Options {
        partition_on_flush: false,
        l0_trigger: 3,
        // A store of files: it lists the merge's unnamed outputs.
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for r in 0..3u32 {
        for k in (0..1500u32).rev() {
            let k = format!("{:06}-{r}", k).into_bytes();
            db.put(&k, b"v");
            model.insert(k, vec![b"v".to_vec()]);
        }
        db.commit().unwrap();
        if r == 2 {
            db.hold_merge_landing(true);
        }
        db.seal().unwrap();
        if r < 2 {
            db.settle().unwrap();
        }
    }
    wait_for("the merge at its landing hold", || {
        db.merge_waits_at_landing()
    });
    copy_live(&db, &d, &c);
    db.hold_merge_landing(false);
    drop(db);
    let named: Vec<String> = oo_names(&std::fs::read(&oo_by_age(&c)[0]).unwrap())
        .1
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let unnamed: Vec<String> = seg_names(&c)
        .into_iter()
        .filter(|n| !named.contains(n))
        .collect();
    assert!(
        !named.is_empty() && named.iter().all(|n| n.starts_with("seg-")),
        "premise: the slot names pieces without fences alone: {named:?}"
    );
    assert!(
        !unnamed.is_empty(),
        "premise: the merge's outputs stand unnamed: {named:?}"
    );
    let from = Db::trace_dir_io(&c, true).len();
    let db = Db::open(&c, opts).expect("the window opens");
    let read = oc_calls(&c, from, "open_holder");
    Db::trace_dir_io(&c, false);
    assert!(
        !read.is_empty() && read.iter().all(|n| n.starts_with("seg-")),
        "premise: the open read the pieces for the outputs' keys: {read:?}"
    );
    oo_holds(&db, &model, "seg");
    drop(db);
    let _ = std::fs::remove_dir_all(&c);
    let _ = std::fs::remove_dir_all(&d);
}

/// The same window with pieces standing beside the partitions: a piece
/// over the first range, under its partition's last key, and one over the
/// middle range with a key past its partition's last, so that the merge's
/// output over the middle range ends at a key only that piece holds. The
/// open reads, for each output's last key, only segments whose names'
/// fences take that key in: a piece's name has fences as a partition's
/// does, and the piece over the first range is not read for the middle
/// range's key.
#[test]
fn an_open_after_a_crash_reads_no_piece_whose_fences_leave_an_unnamed_segments_key_out() {
    let d = scratch("oc-pcs");
    let c = scratch("oc-pcs-kill");
    let opts = Options {
        partition_on_flush: false,
        flush_schedules: true,
        seal_bytes: 1 << 20,
        l0_trigger: 2,
        // A store of files: it lists the merge's unnamed outputs.
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for p in ["a", "m", "z"] {
        for k in (0..2000u32).rev() {
            let k = format!("{p}-{k:06}").into_bytes();
            db.put(&k, b"v0");
            model.insert(k, vec![b"v0".to_vec()]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    }
    // A piece over the first range, below its partition's last key.
    for k in (0..20u32).rev() {
        let k = format!("a-{k:06}").into_bytes();
        db.put(&k, b"v1");
        model.insert(k, vec![b"v1".to_vec()]);
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    // Two over the middle range, each under its partition's last key and
    // past it, so that neither is promoted: the second's landing makes the
    // range due, and its merge is held at its landing.
    for (r, hi) in [(1u32, 5010u32), (2, 5020)] {
        for k in (hi - 10..hi).rev().chain([r]) {
            let k = format!("m-{k:06}").into_bytes();
            db.put(&k, b"v1");
            model.insert(k, vec![b"v1".to_vec()]);
        }
        db.commit().unwrap();
        if r == 2 {
            db.hold_merge_landing(true);
        }
        db.seal().unwrap();
        if r == 1 {
            db.settle().unwrap();
        }
    }
    wait_for("the merge at its landing hold", || {
        db.merge_waits_at_landing()
    });
    copy_live(&db, &d, &c);
    db.hold_merge_landing(false);
    drop(db);
    let named: Vec<String> = oo_names(&std::fs::read(&oo_by_age(&c)[0]).unwrap())
        .1
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let unnamed: Vec<String> = seg_names(&c)
        .into_iter()
        .filter(|n| !named.contains(n))
        .collect();
    assert!(
        named.iter().filter(|n| n.starts_with("pcs-")).count() >= 2,
        "premise: the slot names the pieces: {named:?}"
    );
    // Each unnamed output's last key: the greatest key of the store in
    // its fences.
    let ends: Vec<Vec<u8>> = unnamed
        .iter()
        .filter_map(|n| {
            let (lo, hi) = oc_fence(n)?;
            model
                .range(lo..)
                .filter(|(k, _)| hi.as_ref().is_none_or(|h| *k < h))
                .map(|(k, _)| k.clone())
                .next_back()
        })
        .collect();
    assert!(
        ends.iter().any(|k| k.as_slice() == b"m-005019")
            && ends.iter().all(|k| k.as_slice() > b"m".as_slice()),
        "premise: the outputs are over the middle range alone, and one ends at a key only the \
         second piece over it holds: {unnamed:?} {ends:?}"
    );
    let takes = |n: &String, k: &[u8]| match oc_fence(n) {
        None => true,
        Some((lo, hi)) => lo.as_slice() <= k && hi.is_none_or(|h| k < h.as_slice()),
    };
    let from = Db::trace_dir_io(&c, true).len();
    let db = Db::open(&c, opts).expect("the window opens");
    let read = oc_calls(&c, from, "open_holder");
    Db::trace_dir_io(&c, false);
    assert!(
        read.iter().any(|n| n.starts_with("pcs-")),
        "premise: the open read a piece for an output's key: {read:?}"
    );
    for n in &read {
        assert!(
            named.contains(n) && ends.iter().any(|k| takes(n, k)),
            "the open read {n}, whose fences take in no output's last key (ends {ends:?}, \
             read {read:?})"
        );
    }
    oo_holds(&db, &model, "pcs");
    drop(db);
    let _ = std::fs::remove_dir_all(&c);
    let _ = std::fs::remove_dir_all(&d);
}

/// The same window where the merge's output ends at its range's lower
/// fence: a partition of one key, a key short enough that the fence cut
/// from it is the key itself, and a piece over that range writing the key
/// again, merged and held at its landing. The output's last key is the
/// lower fence of every named segment that holds it, and a name's fences
/// take in their lower bound.
#[test]
fn an_open_after_a_crash_holds_an_unnamed_segments_key_at_its_ranges_lower_fence() {
    let d = scratch("oc-lo");
    let c = scratch("oc-lo-kill");
    let opts = Options {
        partition_on_flush: false,
        flush_schedules: true,
        seal_bytes: 1 << 20,
        l0_trigger: 1000,
        // A store of files: it lists the merge's unnamed outputs.
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for (p, n) in [("a-", 2000u32), ("m", 1), ("z-", 2000)] {
        for k in (0..n).rev() {
            let k = if n == 1 {
                p.as_bytes().to_vec()
            } else {
                format!("{p}{k:06}").into_bytes()
            };
            db.put(&k, b"v0");
            model.insert(k, vec![b"v0".to_vec()]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    }
    db.put(b"m", b"v1");
    model.insert(b"m".to_vec(), vec![b"v1".to_vec()]);
    db.commit().unwrap();
    db.hold_merge_landing(true);
    db.flush().unwrap();
    wait_for("the merge at its landing hold", || {
        db.merge_waits_at_landing()
    });
    copy_live(&db, &d, &c);
    db.hold_merge_landing(false);
    drop(db);
    let named: Vec<String> = oo_names(&std::fs::read(&oo_by_age(&c)[0]).unwrap())
        .1
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let unnamed: Vec<String> = seg_names(&c)
        .into_iter()
        .filter(|n| !named.contains(n))
        .collect();
    // Each unnamed output's last key: the greatest key of the store in
    // its fences.
    let ends: Vec<Vec<u8>> = unnamed
        .iter()
        .filter_map(|n| {
            let (lo, hi) = oc_fence(n)?;
            model
                .range(lo..)
                .filter(|(k, _)| hi.as_ref().is_none_or(|h| *k < h))
                .map(|(k, _)| k.clone())
                .next_back()
        })
        .collect();
    assert!(
        ends.iter().any(|k| k.as_slice() == b"m"),
        "premise: an unnamed output ends at the key m: {named:?} {unnamed:?} {ends:?}"
    );
    let holders: Vec<&String> = named
        .iter()
        .filter(|n| {
            oc_fence(n).is_some_and(|(lo, hi)| {
                lo.as_slice() <= b"m".as_slice()
                    && hi.is_none_or(|h| b"m".as_slice() < h.as_slice())
            })
        })
        .collect();
    assert!(
        !holders.is_empty()
            && holders
                .iter()
                .all(|n| oc_fence(n).is_some_and(|(lo, _)| lo.as_slice() == b"m".as_slice())),
        "premise: every named segment whose fences take m in has m for its lower fence: \
         {named:?}"
    );
    let from = Db::trace_dir_io(&c, true).len();
    let db = Db::open(&c, opts).expect("the window opens");
    let read = oc_calls(&c, from, "open_holder");
    Db::trace_dir_io(&c, false);
    assert!(
        read.iter().any(|n| holders.contains(&n)),
        "the open read no segment whose lower fence is the output's last key: {read:?}"
    );
    oo_holds(&db, &model, "lo");
    drop(db);
    let _ = std::fs::remove_dir_all(&c);
    let _ = std::fs::remove_dir_all(&d);
}

// ---------------------------------------------------------------------
// tests-tidy: what the live store answers after a run's kept error left a
// frozen table nothing lands, and a fall back past a slot whose log file
// has retired.
// ---------------------------------------------------------------------

/// A run whose fdatasync failed, left by a write below its greatest: the
/// close refuses to finish the run's file, its seal fails before anything
/// is published, the seal queue stops, and the run's table stays frozen
/// with nothing to land it. The live store goes on reading -- the run's
/// acknowledged commit through the writer and through a handle -- answers
/// the kept error, the first failure, to every commit, sync, flush and
/// settle, and publishes no manifest, until it is reopened (which
/// `a_run_whose_fdatasync_failed_is_not_closed_into_a_named_segment`
/// holds).
#[test]
fn a_write_that_leaves_a_run_whose_sync_failed_leaves_the_store_reading_and_refusing() {
    for (tag, o) in run_arms() {
        let d = scratch(&format!("dur-tidy-leave-{tag}"));
        let mut db = Db::create(&d, o.clone()).unwrap();
        db.append(b"k1", b"v1");
        db.commit().unwrap();
        let slots_before: Vec<Option<Vec<u8>>> = ["manifest", "manifest.alt"]
            .iter()
            .map(|s| std::fs::read(d.join(s)).ok())
            .collect();
        db.fail_next_run_sync();
        db.append(b"k2", b"v2");
        assert!(db.commit().is_err(), "{tag}: the failed fdatasync");
        db.put(b"a", b"A");
        kept(
            db.commit(),
            &format!("{tag}: the commit of the write that left"),
        );
        assert!(db.run_synced_bytes().is_none(), "{tag}: the run was left");
        wait_for(&format!("{tag}: the run's seal stops the queue"), || {
            db.seals_wedged()
        });
        assert_eq!(
            db.frozen_tables(),
            1,
            "{tag}: the run's table stays frozen, nothing to land it"
        );
        reads(&db, "k1", "v1", &format!("{tag}: the writer, live"));
        let h = db.reader().unwrap();
        reads(&h, "k1", "v1", &format!("{tag}: a handle, live"));
        drop(h);
        kept(db.commit(), &format!("{tag}: a commit of nothing"));
        db.put(b"b", b"B");
        kept(db.commit(), &format!("{tag}: a commit after"));
        kept(db.sync(), &format!("{tag}: a sync"));
        kept(db.flush(), &format!("{tag}: a flush"));
        // A settle answers the one kept failure, the run's fdatasync, and
        // not the seal it stopped after it.
        kept_for(
            db.settle(),
            "the run's fdatasync failed (injected)",
            &format!("{tag}: a settle"),
        );
        assert_eq!(db.frozen_tables(), 1, "{tag}: still nothing landed");
        let slots_after: Vec<Option<Vec<u8>>> = ["manifest", "manifest.alt"]
            .iter()
            .map(|s| std::fs::read(d.join(s)).ok())
            .collect();
        assert!(
            slots_after == slots_before,
            "{tag}: a manifest slot was written after the run's sync failed"
        );
        reads(&db, "k1", "v1", &format!("{tag}: the writer, after"));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The words the refusal below answers in: the open's word for a log file
/// the slot it would fall back to needs and the directory does not hold.
const OO_LOG: &str = "needs the log file";

/// A partition, then a seal of rewrites into a piece over it whose log
/// file retires at the piece's durable landing (`seal_rotates_wal`), and
/// nothing after. With the newest slot damaged, the slot before it names
/// the partition alone, every file in place, and covers less of the log
/// than the piece; the log that held the rewrites is gone, so the open
/// that took the slot before would answer every rewritten key's first
/// value. It refuses: a slot names the first log file it needs
/// (`Manifest::needs_log`, `Db::log_refusal`), and that one is gone.
#[test]
fn a_fallback_past_a_slot_whose_log_retired_is_refused() {
    let d = scratch("oo-log");
    let c = scratch("oo-log-kill");
    let opts = Options {
        direct_ingest: false,
        seal_rotates_wal: true,
        seal_bytes: 1 << 20,
        l0_trigger: 1000,
        // A retired log removed, not kept as the next file's: a recycled
        // one holds its last life's frames behind a new header.
        recycle_wal: false,
        // A store of files: it reads which files the older slot names.
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for k in 0..2000u32 {
        db.put(key(k).as_bytes(), b"v0");
        model.insert(key(k).into_bytes(), vec![b"v0".to_vec()]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    for k in (0..2000u32).step_by(7) {
        db.put(key(k).as_bytes(), b"v1");
        model.insert(key(k).into_bytes(), vec![b"v1".to_vec()]);
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    copy_live(&db, &d, &c);
    drop(db);
    let [newest, older] = oo_by_age(&c);
    let (cov_new, new_names) = oo_names(&std::fs::read(&newest).unwrap());
    let (cov_old, old_names) = oo_names(&std::fs::read(&older).unwrap());
    let new_names: Vec<String> = new_names.into_iter().map(|(n, _)| n).collect();
    assert!(
        cov_old < cov_new
            && old_names.iter().all(|(n, _)| c.join(n).exists())
            && new_names
                .iter()
                .any(|n| !old_names.iter().any(|(o, _)| o == n)),
        "premise: the older slot covers less, names files in place, and \
         not the piece: {old_names:?} at {cov_old} beside {new_names:?} at {cov_new}"
    );
    for w in wal_names(&c) {
        assert_eq!(
            std::fs::metadata(c.join(&w)).unwrap().len(),
            WAL_HEAD,
            "premise: {w} holds nothing, the file the rewrites were in retired"
        );
    }
    let saved = std::fs::read(&newest).unwrap();
    oo_damage(&newest);
    oo_refused(&c, &opts, OO_LOG, "log");
    std::fs::write(&newest, &saved).unwrap();
    let db = Db::open(&c, opts).expect("the store with its slot put back opens");
    oo_holds(&db, &model, "log, repaired");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&c);
}

/// A store of three commits in its first log file and nothing sealed, as a
/// crash leaves it: the options it was made with.
fn young(d: &Path) -> Options {
    let opts = common::files(base());
    let mut db = Db::create(d, opts.clone()).unwrap();
    for k in 0..3u32 {
        db.put(key(k).as_bytes(), b"v0");
        db.commit().unwrap();
    }
    db.crash();
    opts
}

/// The files of `d` with their bytes, the lock's aside.
fn log_dir_of(d: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap())
        .map(|e| (e.file_name().into_string().unwrap(), e.path()))
        .filter(|(n, _)| n != "LOCK")
        .map(|(n, p)| (n, std::fs::read(p).unwrap()))
        .collect()
}

/// The log is the one copy of a young store's commits. With its only file
/// gone the open began another and answered an empty store; the creation's
/// slot says a log stands, and the open refuses. A checkpoint's slot says
/// none does, so it opens, and once a life of its own has written a slot
/// its log is missed as any store's is.
#[test]
fn a_store_whose_only_log_file_is_gone_is_refused() {
    let d = scratch("log-gone");
    let opts = young(&d);
    std::fs::remove_file(d.join("wal-00000000")).unwrap();
    let before = log_dir_of(&d);
    let e = Db::open(&d, opts.clone()).err().expect("refused");
    assert!(e.to_string().contains("holds no log file"), "{e}");
    assert_eq!(log_dir_of(&d), before, "the refusal changed the directory");

    let (d, c) = (scratch("log-gone-of"), scratch("log-gone-cp"));
    let opts = young(&d);
    let mut db = Db::open(&d, opts.clone()).unwrap();
    let _ = std::fs::remove_dir(&c);
    db.checkpoint(&c).unwrap();
    drop(db);
    assert!(!log_dir_of(&c).keys().any(|n| n.starts_with("wal-")));
    // Opened and gone before it wrote a slot: still a store with no log to
    // miss, though a file was begun.
    Db::open(&c, opts.clone()).unwrap().crash();
    for n in log_dir_of(&c).keys().filter(|n| n.starts_with("wal-")) {
        std::fs::remove_file(c.join(n)).unwrap();
    }
    let mut db = Db::open(&c, opts.clone()).unwrap();
    assert_eq!(db.count(key(2).as_bytes()).unwrap(), 1);
    db.put(key(9).as_bytes(), b"v0");
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.crash();
    for n in log_dir_of(&c).keys().filter(|n| n.starts_with("wal-")) {
        std::fs::remove_file(c.join(n)).unwrap();
    }
    let e = Db::open(&c, opts).err().expect("refused");
    let e = e.to_string();
    assert!(e.contains("holds no log file") || e.contains(OO_LOG), "{e}");
    for d in [d, c] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A file whose name is not one the store writes is a stranger's, whatever
/// it begins with: `wal-0` beside `wal-00000000` was read as the same log a
/// second time, and the retirement of the one removed the other; a copy with
/// an ending of its own refused every open in words that named no file; and
/// one that began as an index, a segment or a temp name does was removed. Each
/// is passed over and left as it is, a directory or a link as a file, and the
/// store reads and writes on.
#[test]
fn a_file_beside_the_log_under_a_name_the_store_does_not_write_is_left_alone() {
    let strangers = [
        "wal-0",
        "wal-000000000",
        "wal-+0000000",
        "wal-00000000.bak",
        "wal-00000003 copy",
        "spare-0",
        "spare-00000001.bak",
        "direct-0.tmp",
        "direct-old.tmp",
        "direct-00000000.tmp.bak",
        "cov-0-9",
        "cov-0000000000000000-0000000000000009.bak",
        "seg-old.sup",
        "seg-00000001-0000000000000009-.sup",
        "par-00000001-0000000000000009-61.sup",
        "pcs-00000001-0000000000000009-6-.sup",
        "ord-notes",
        "ord-1-2.oidx",
        "ord-00000001-0000000000000009.oidx.bak",
        "zpg-old.zpg",
        "zpg-dead-1.zpg",
        "seal-notes.tmp",
        "seal-1.tmp",
        "compact-list.tmp",
        "manifest.prev-mine",
    ];
    let dirs = ["wal-old", "direct-x.tmp", "ord-mine.oidx", "compact-x.tmp"];
    for one_file in [false, true] {
        let d = scratch("strangers");
        let made = young(&d);
        let opts = Options { one_file, ..made };
        if one_file {
            std::fs::remove_dir_all(&d).unwrap();
            let mut db = Db::create(&d, opts.clone()).unwrap();
            for k in 0..3u32 {
                db.put(key(k).as_bytes(), b"v0");
            }
            db.commit().unwrap();
            db.crash();
        }
        let log = std::fs::read(d.join("wal-00000000")).unwrap();
        for n in strangers {
            std::fs::write(d.join(n), &log).unwrap();
        }
        for n in dirs {
            std::fs::create_dir(d.join(n)).unwrap();
            std::fs::write(d.join(n).join("kept"), b"theirs").unwrap();
        }
        std::os::unix::fs::symlink("wal-0", d.join("wal-archive")).unwrap();
        for life in 0..3u32 {
            let tag = format!("one file {one_file}, life {life}");
            let mut db = Db::open(&d, opts.clone()).unwrap_or_else(|e| panic!("{tag}: {e}"));
            for k in 0..3 + life {
                assert_eq!(db.count(key(k).as_bytes()).unwrap(), 1, "{tag}: {k}");
            }
            db.put(key(3 + life).as_bytes(), b"v0");
            db.commit().unwrap();
            // The second life retires the log the names are near.
            if life == 1 {
                db.flush().unwrap();
                db.settle().unwrap();
            }
            db.crash();
            for n in strangers {
                let left = std::fs::read(d.join(n)).unwrap_or_else(|e| panic!("{tag}: {n}: {e}"));
                assert!(left == log, "{tag}: {n}");
            }
            for n in dirs {
                let left = std::fs::read(d.join(n).join("kept"));
                assert!(left.is_ok_and(|b| b == b"theirs"), "{tag}: {n}");
            }
            let link = std::fs::read_link(d.join("wal-archive"));
            assert!(link.is_ok_and(|l| l == Path::new("wal-0")), "{tag}: a link");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Every bit of a log file's name and kind, changed one at a time under a
/// young store: the open refuses with the directory as found, or reads
/// every commit. The bit that says the file is in pages, cleared, had the
/// file read as holding nothing and cut to its header.
#[test]
fn a_changed_bit_in_a_logs_first_bytes_loses_no_commit() {
    let d = scratch("head-bits");
    let opts = young(&d);
    let good = log_dir_of(&d);
    let (mut refused, mut read) = (0, 0);
    for bit in 0..64 {
        for (n, b) in &good {
            std::fs::write(d.join(n), b).unwrap();
        }
        let mut log = good["wal-00000000"].clone();
        log[bit / 8] ^= 1 << (bit % 8);
        std::fs::write(d.join("wal-00000000"), &log).unwrap();
        let before = log_dir_of(&d);
        match Db::open(&d, opts.clone()) {
            Err(_) => {
                assert_eq!(log_dir_of(&d), before, "bit {bit}: the refusal wrote");
                refused += 1;
            }
            Ok(db) => {
                for k in 0..3u32 {
                    assert_eq!(db.count(key(k).as_bytes()).unwrap(), 1, "bit {bit}: {k}");
                }
                db.crash();
                read += 1;
            }
        }
    }
    // Chained read as either loose kind says less of what came before the
    // file, and nothing came before this one.
    assert_eq!((refused, read), (62, 2));
    let _ = std::fs::remove_dir_all(&d);
}

/// Lives of one commit and of several, each left without a close: damage to
/// any commit but the store's last is refused at the open, whatever the policy.
/// The first page header a life writes names every commit its open replayed
/// and synced; it named what the headers before it did, so a store of one
/// commit a life had no commit named, and one bit in the first record
/// opened it empty.
#[test]
fn a_commit_of_a_life_with_no_close_is_named_by_the_life_after() {
    use common::MidLife::*;
    for sync in [
        SyncPolicy::Always,
        SyncPolicy::EveryN(1000),
        SyncPolicy::Explicit,
    ] {
        let opts = |recycle_wal: bool, one_file: bool| Options {
            sync,
            direct_ingest: false,
            seal_rotates_wal: true,
            recycle_wal,
            one_file,
            ..base()
        };
        let files = || opts(false, false);
        let one = || opts(false, true);
        let recycled = || opts(true, false);
        common::lives_in_a_log("lives-drop", &files, (30, 1), false, Commits);
        common::lives_in_a_log("lives-kill", &files, (30, 1), true, Commits);
        common::lives_in_a_log("lives-one", &one, (10, 1), true, Commits);
        common::lives_in_a_log("lives-rotated", &files, (10, 1), true, Rotates);
        common::lives_in_a_log("lives-recycled", &recycled, (10, 1), true, Recycles);
        common::lives_in_a_log("lives-longer", &files, (4, 4), false, Commits);
    }
}

/// The pause a live store's copy is taken under (`copy_live`): while the
/// segment work is paused nothing lands, so a merge let go under it
/// finishes and waits, its slot unwritten and its inputs in place, and it
/// lands once the pause ends.
#[test]
fn a_paused_segment_work_lands_nothing_until_it_goes_on() {
    let d = scratch("dur-tidy-pause");
    let mut model = SsModel::new();
    let (db, _) =
        ss_store_with_a_merge_due(&d, base(), &mut model, |db| db.hold_merge_landing(true));
    wait_for("the merge at its landing hold", || {
        db.merge_waits_at_landing()
    });
    let slots = || ["manifest", "manifest.alt"].map(|s| std::fs::read(d.join(s)).ok());
    let (before, segs) = (slots(), seg_names(&d));
    let paused = db
        .pause_segment_work()
        .expect("the segment work has a thread of its own");
    db.hold_merge_landing(false);
    wait_for("the merge past its landing hold", || {
        !db.merge_waits_at_landing()
    });
    // The merge's thread has nothing left but to return; a landing beside
    // the pause would have written its slot and removed its inputs here.
    let t = std::time::Instant::now();
    while t.elapsed() < std::time::Duration::from_millis(300) {
        assert!(db.in_flight().1, "the merge landed under the pause");
        assert!(slots() == before, "a slot was written under the pause");
        // Kept (tests/data/sleeps.txt): an absence over a window: a landing
        // under the pause would show in it, and no count marks a landing that
        // did not happen.
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // By the store's names, a store in one file's among them.
    let now = common::store_names(&d);
    assert!(
        segs.iter().all(|n| now.contains(n)),
        "an input was removed under the pause"
    );
    drop(paused);
    wait_for("the merge's landing once the pause ended", || {
        !db.in_flight().1 && slots() != before
    });
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The record of a store's calls (`Db::trace_dir_io`) is kept for the
/// directory a test asks for and for nothing else -- another store's
/// calls beside it are not in it -- and asked off it is handed back and
/// let go, so the next ask starts from nothing: the record holds the calls
/// of the tests reading it while they read it.
#[test]
fn the_call_record_holds_the_directory_asked_for_until_it_is_let_go() {
    let d = scratch("dur-tidy-trace");
    let other = scratch("dur-tidy-trace-other");
    assert!(Db::trace_dir_io(&d, true).is_empty(), "a fresh record");
    let db = Db::create(&d, base()).unwrap();
    let db2 = Db::create(&other, base()).unwrap();
    drop(db2);
    let rec = Db::trace_dir_io(&d, true);
    assert!(
        rec.iter().any(|(what, p)| *what == "sync_dir" && p == &d),
        "premise: the creation fsynced its directory: {rec:?}"
    );
    assert!(
        rec.iter().all(|(_, p)| p.starts_with(&d)),
        "the record holds calls on another directory: {rec:?}"
    );
    drop(db);
    let all = Db::trace_dir_io(&d, false);
    assert!(all.len() >= rec.len(), "asked off, the record handed back");
    assert!(
        Db::trace_dir_io(&d, true).is_empty(),
        "asked again, the record starts from nothing"
    );
    Db::trace_dir_io(&d, false);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&other);
}

/// A pause asked while the segment work is inside a landing returns only
/// once that landing has ended, so nothing a copy taken under it reads
/// is half a landing: the landing is held at its slot write (the watch
/// runs on the segment work's thread and waits there), the pause asked,
/// and the landing let go a moment later from another thread.
#[test]
fn a_pause_asked_inside_a_landing_returns_after_it() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let d = scratch("dur-tidy-pause-inside");
    let mut model = SsModel::new();
    let (db, _) =
        ss_store_with_a_merge_due(&d, base(), &mut model, |db| db.hold_merge_landing(true));
    wait_for("the merge at its landing hold", || {
        db.merge_waits_at_landing()
    });
    let (inside, go) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let watch: supdb::db::SlotWatch = {
        let (inside, go) = (inside.clone(), go.clone());
        Arc::new(move |_: &supdb::db::SlotWrite| {
            inside.store(true, Ordering::Release);
            let t = std::time::Instant::now();
            while !go.load(Ordering::Acquire) && t.elapsed() < std::time::Duration::from_secs(60) {
                // Kept (tests/data/sleeps.txt): a bounded hold on the segment
                // work's own thread, silent at its bound so a failed test
                // leaves no thread parked for good.
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        })
    };
    db.watch_slot_writes(Some(watch));
    db.hold_merge_landing(false);
    wait_for("the merge's landing at its slot write", || {
        inside.load(Ordering::Acquire)
    });
    let lifter = {
        let go = go.clone();
        std::thread::spawn(move || {
            // Kept (tests/data/sleeps.txt): orders the lift after the pause is
            // asked: the pause blocks inside its call and no seam counts it
            // asked.
            std::thread::sleep(std::time::Duration::from_millis(200));
            go.store(true, Ordering::Release);
        })
    };
    let paused = db
        .pause_segment_work()
        .expect("the segment work has a thread of its own");
    assert!(
        go.load(Ordering::Acquire),
        "the pause returned while the landing it was asked inside was still writing its slot"
    );
    drop(paused);
    lifter.join().unwrap();
    db.watch_slot_writes(None);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A merge's fsync of the directory that names its outputs is made through
/// the merge's own description, held from before its first output: a
/// barrier of the writer's that fails, and is guarded, while the merge's
/// outputs are named and their fsync not made reaches the merge, whose
/// fsync may be over the entries the failed one dropped. The merge fails,
/// its failure is the next settle's answer, and the store reopens whole.
fn sy_merge() {
    let tag = "partition";
    let d = scratch(&format!("dur-sy-merge-{tag}"));
    let opts = Options {
        sync: SyncPolicy::EveryN(1_000_000),
        run_spare: false,
        seal_bytes: 1 << 20,
        partition_bytes: Some(64 << 20),
        l0_trigger: 2,
        ..base()
    };
    let mut model = SsModel::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    assert_eq!(
        db.stats().one.is_some(),
        opts.one_file,
        "premise: the store is kept in one file exactly where its options say"
    );
    for k in 0..400_000 {
        ss_put(&mut db, &mut model, &ss_key(k), "p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "{tag}: one partition over every key");
    db.hold_merge_sync(true);
    for (tag, base) in [("a", 1000u32), ("b", 2000u32)] {
        for i in 0..10 {
            ss_put(&mut db, &mut model, &ss_key(base + i), tag);
            ss_put(&mut db, &mut model, &ss_between(base, i), tag);
        }
        db.commit().unwrap();
        db.seal().unwrap();
        wait_for("the seal's landing", || !db.in_flight().0);
    }
    wait_for("the merge at its directory fsync", || {
        db.merge_waits_at_sync()
    });
    // A run above every key, its temp name owed a barrier, and the barrier
    // failed and guarded.
    let guards = db.dir_guards();
    for k in 500_000..500_100 {
        ss_put(&mut db, &mut model, &ss_key(k), "run");
    }
    db.commit().unwrap();
    db.fail_next_dir_barrier();
    sy_ok(
        db.sync(),
        &format!("{tag}: the sync whose barrier failed and was guarded"),
    );
    assert!(
        db.dir_guards() > guards,
        "{tag}: the barrier failed and guarded its names"
    );
    db.hold_merge_sync(false);
    match db.settle() {
        Ok(()) => panic!(
            "{tag}: the merge named its outputs over a failed fsync of the directory it never \
             heard of"
        ),
        Err(e) => assert!(
            e.to_string()
                .contains("a sync of this directory failed through another description"),
            "{tag}: the merge's failure: {e}"
        ),
    }
    ss_check(&db, &model, &format!("{tag}: after the failure"));
    drop(db);
    let db = Db::open(&d, opts).expect("the store opens");
    ss_check(&db, &model, &format!("{tag}: reopened"));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_merge_hears_of_a_failed_barrier_made_while_its_outputs_were_named() {
    sy_merge();
}

/// What a store opened at the end of `forty_batches` holds: the keys of
/// the first `n` batches, and none after.
#[cfg(feature = "cipher")]
#[cfg(target_os = "linux")]
fn holds_the_first(db: &Db, n: u32, what: &str) {
    for i in 0..40u32 {
        let k = format!("k{i:04}");
        let got = read_vec(db, k.as_bytes());
        assert_eq!(got.len(), usize::from(i < n), "{what}: {k}");
    }
}

/// Under a cipher, with a seal behind the first twenty batches -- the log
/// not rotated by it, so its covered records stand before the rest -- a
/// changed byte in a covered record: the open reads the log from the place
/// the slot says its coverage ends, and holds all forty. A byte changed
/// past the seal is in a record the open would apply: refused where a
/// raised header names it, and the log's end, as at a torn write, at the
/// last commit, which no header names yet.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_sealed_log_with_a_covered_record_changed_opens_whole() {
    let d = scratch("dur-sealed-covered");
    let opts = Options {
        direct_ingest: false,
        seal_rotates_wal: false,
        ..under_cipher()
    };
    let mut db = Db::create(made(&d), opts.clone()).unwrap();
    for i in 0..40u32 {
        put_commit(&mut db, &format!("k{i:04}"), &"v".repeat(100)).unwrap();
        if i == 19 {
            db.flush().unwrap();
            db.settle().unwrap();
        }
    }
    let wal = live_wal_name(&db);
    assert_eq!(
        wal_names(&d.with_extension("made")).len(),
        1,
        "premise: one log, the seal behind its frames"
    );
    killed(db, &d);
    let log = d.join(&wal);
    let pristine = std::fs::read(&log).unwrap();
    // The sealed header, then forty records of one batch each, in the
    // log's stream (`log_stream`: the page headers taken out).
    let (head, record) = (log_head(&pristine), 4 + 12 + 167 + 16);
    let (mut stream, _) = common::log_stream(&pristine);
    assert_eq!(
        stream.len(),
        head + 40 * record,
        "premise: the records' size"
    );
    // A byte of the sixth record's ciphertext: covered by the seal.
    stream[head + 5 * record + 40] ^= 1;
    std::fs::write(&log, common::log_unstream(&pristine, &stream)).unwrap();
    let db = Db::open(&d, opts.clone()).expect("a sealed log read past a covered record");
    holds_the_first(&db, 40, "all forty, past the changed record");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    // Past the seal: the thirtieth record's byte, a commit a later
    // commit's raised header names, is refused, the directory as found;
    // the fortieth's, the last commit, which no header names yet, reads as
    // the log's end -- the contract's limit.
    let mut db = Db::create(made(&d), opts.clone()).unwrap();
    for i in 0..40u32 {
        put_commit(&mut db, &format!("k{i:04}"), &"v".repeat(100)).unwrap();
        if i == 19 {
            db.flush().unwrap();
            db.settle().unwrap();
        }
    }
    let wal = live_wal_name(&db);
    killed(db, &d);
    let log = d.join(&wal);
    let pristine = files_of(&d);
    let file = std::fs::read(&log).unwrap();
    let (stream, _) = common::log_stream(&file);
    for (n, refused) in [(29usize, true), (39, false)] {
        for (name, bytes) in &pristine {
            std::fs::write(d.join(name), bytes).unwrap();
        }
        let mut bad = stream.clone();
        bad[head + n * record + 40] ^= 1;
        std::fs::write(&log, common::log_unstream(&file, &bad)).unwrap();
        let found = files_of(&d);
        match (Db::open(&d, opts.clone()), refused) {
            (Err(e), true) => {
                assert!(
                    e.to_string().contains("a durable commit is missing"),
                    "record {n}: refused in the headers' words: {e}"
                );
                assert_eq!(files_of(&d), found, "record {n}: the directory as found");
            }
            (Ok(db), false) => holds_the_first(&db, 39, "to the last record, changed"),
            (Ok(_), true) => panic!("record {n}: a commit a header names, changed, opened"),
            (Err(e), false) => panic!("record {n}: the last commit, changed, refused: {e}"),
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The seed a log file's CRCs are seeded with: splitmix64's finalizer of
/// the file's id, which anyone who can guess the id can compute.
fn file_seed(id: u64) -> u32 {
    let mut z = id.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (z ^ (z >> 31)) as u32
}

/// A commit frame of sequence `seq` whose own CRC verifies under `seed`,
/// its batch CRC `batch`: length, CRC, sequence, kind 2, batch CRC.
fn forged_commit(seq: u64, batch: u32, seed: u32) -> Vec<u8> {
    let mut body = seq.to_le_bytes().to_vec();
    body.push(2);
    body.extend_from_slice(&batch.to_le_bytes());
    let mut f = 13u32.to_le_bytes().to_vec();
    f.extend_from_slice(&(common::crc32c_from(0, &body) ^ seed).to_le_bytes());
    f.extend_from_slice(&body);
    f
}

/// Forty-two bytes a caller can put in a value that read, under the seed
/// of the file `id`, as a whole batch of that file's:
/// a commit frame, and an empty batch closed by a second whose batch CRC
/// is the empty input's under the seed.
fn forged_batch(id: u64) -> Vec<u8> {
    let seed = file_seed(id);
    let mut b = forged_commit(1 << 62, 0, seed);
    b.extend_from_slice(&forged_commit((1 << 62) + 1, seed, seed));
    b
}

fn file_id(wal: &str) -> u64 {
    wal.strip_prefix("wal-").unwrap().parse().unwrap()
}

/// A value can hold bytes that read, under the file's seed, as a whole
/// batch of the file's own (`forged_batch`): an open never refuses a store
/// over them. Under `Always`, a commit whose value holds them, cut short
/// by a kill mid-write -- never acknowledged -- reads as a torn tail: the
/// open reads the log to the three commits before (the second review of
/// the scan past a torn tail, item 1 (a), where that scan refused it).
#[test]
fn a_value_that_holds_a_forged_batch_in_a_torn_commit_does_not_refuse_the_store() {
    let d = scratch("dur-forged-torn");
    let opts = Options {
        direct_ingest: false,
        ..common::defaults()
    };
    let mut db = Db::create(made(&d), opts.clone()).unwrap();
    for k in ["a", "b", "c"] {
        put_commit(&mut db, k, "small").unwrap();
    }
    let wal = live_wal_name(&db);
    let forged = forged_batch(file_id(&wal));
    let mut value = vec![b'v'; 100];
    value.extend_from_slice(&forged);
    value.resize(8192, b'w');
    db.put(b"d", &value);
    db.commit().unwrap();
    killed(db, &d);
    let log = d.join(&wal);
    let mut bytes = std::fs::read(&log).unwrap();
    let at = bytes
        .windows(forged.len())
        .position(|w| w == forged)
        .expect("premise: the forged bytes in the log");
    bytes.truncate(at + forged.len() + 100);
    std::fs::write(&log, &bytes).unwrap();
    let db = Db::open(&d, opts).expect("a torn commit's value refused the store");
    for k in ["a", "b", "c"] {
        reads(&db, k, "small", "the three before");
    }
    assert!(read_vec(&db, b"d").is_empty(), "the torn commit");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Under the default options (`Always`, `recycle_wal`, `seal_rotates_wal`
/// off), a value of a recycled file's last life holding a batch forged for
/// the id the file is recycled under stands behind the live file's tail:
/// the store, closed cleanly, opens whole, and again (item 1 (b) of that
/// review).
#[test]
fn a_last_lifes_value_that_holds_a_forged_batch_does_not_refuse_a_store_closed_cleanly() {
    let d = scratch("dur-forged-recycled");
    let opts = Options {
        direct_ingest: false,
        seal_bytes: 64 << 10,
        seal_max_pct: 0,
        ..common::defaults()
    };
    let mut value = Vec::new();
    for id in 0..48 {
        value.extend_from_slice(&forged_batch(id));
    }
    value.resize(2400, b'x');
    let mut db = Db::create(made(&d), opts.clone()).unwrap();
    let mut i = 0u32;
    while db.seal_waits().wal_rotations < 6 {
        db.put(format!("r{i:07}").as_bytes(), &value);
        db.commit().unwrap();
        i += 1;
        assert!(i < 100_000, "the log never rotated");
    }
    // On until the live file is a recycled one with its last life's
    // values behind its own frames.
    let made = d.with_extension("made");
    loop {
        db.put(format!("r{i:07}").as_bytes(), &value);
        db.commit().unwrap();
        i += 1;
        let (live, _, written) = db.wal_durable();
        let file = std::fs::read(made.join(live.file_name().unwrap())).unwrap_or_default();
        let id = file_id(live.file_name().unwrap().to_str().unwrap());
        let forged = forged_batch(id);
        if file.len() as u64 > written
            && file[written as usize..]
                .windows(forged.len())
                .any(|w| w == forged)
        {
            break;
        }
        assert!(i < 6_000, "the live file never was a recycled one");
    }
    drop(db);
    std::fs::rename(&made, &d).unwrap();
    let db = Db::open(&d, opts.clone()).expect("a store closed cleanly refused");
    assert_eq!(
        read_vec(&db, format!("r{:07}", i - 1).as_bytes()),
        vec![value.clone()],
        "the last commit"
    );
    drop(db);
    let db = Db::open(&d, opts).expect("and at the next open");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Forty anchors forged in a value, each a commit frame with a record frame
/// behind it whose length runs to one common forged commit frame, in a
/// torn last batch: the open reads the log to the commits before, under
/// `Always` and `EveryN` alike (item 1 (c) of that review, where the scan
/// past the tail spent its budget and refused).
#[test]
fn forged_anchors_in_a_torn_value_do_not_refuse_the_store() {
    for (tag, sync) in [
        ("always", SyncPolicy::Always),
        ("every", SyncPolicy::EveryN(u32::MAX)),
    ] {
        let d = scratch(&format!("dur-forged-budget-{tag}"));
        let opts = Options {
            direct_ingest: false,
            sync,
            ..common::defaults()
        };
        let mut db = Db::create(made(&d), opts.clone()).unwrap();
        for k in ["a", "b", "c"] {
            put_commit(&mut db, k, "small").unwrap();
        }
        let wal = live_wal_name(&db);
        let seed = file_seed(file_id(&wal));
        let len = 256 << 10;
        let common_at = len - 64;
        let mut value = vec![b'z'; len];
        for n in 0..40usize {
            let a = n * 64;
            let anchor = forged_commit((1 << 62) + n as u64, 0, seed);
            value[a..a + 21].copy_from_slice(&anchor);
            let r = a + 21;
            let frame = (common_at - r - 8) as u32;
            value[r..r + 4].copy_from_slice(&frame.to_le_bytes());
            value[r + 4..r + 8].fill(0);
            value[r + 16] = 0;
        }
        value[common_at..common_at + 21].copy_from_slice(&forged_commit(1 << 63, 0, seed));
        db.put(b"d", &value);
        db.commit().unwrap();
        db.sync().unwrap();
        killed(db, &d);
        let log = d.join(&wal);
        let mut bytes = std::fs::read(&log).unwrap();
        let tail = forged_commit(1 << 63, 0, seed);
        let at = bytes
            .windows(tail.len())
            .position(|w| w == tail)
            .expect("premise: the common commit frame in the log");
        bytes.truncate(at + tail.len() + 16);
        std::fs::write(&log, &bytes).unwrap();
        let db = Db::open(&d, opts).unwrap_or_else(|e| panic!("{tag}: refused: {e}"));
        for k in ["a", "b", "c"] {
            reads(&db, k, "small", tag);
        }
        assert!(read_vec(&db, b"d").is_empty(), "{tag}: the torn commit");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

// ---------------------------------------------------------------------
// The paged log's honest power cuts, by model (`release/findings/
// wal-pages.md` at `1c46db23`): from the writes and the
// syncs as the store issued them, every state a power cut may leave at
// each cut point, under each policy, across seals, rotations, recycled
// files and a resume; each opens and holds every commit a returned sync
// covered, and of the rest a prefix in commit order.
//
// The model takes the log's bytes from snapshots of the store's files and
// its syncs from the store's traces: the writer's of the log
// (`Db::trace_wal_syncs`), and the fsyncs of the directory and of the
// segments' files as they returned, whichever thread made them
// (`Db::trace_dir_io`). A snapshot is a moment both sides are still at, so
// a seal lands where the model can see it (`CutLanding`): held before its
// first write while a step commits and syncs (`Db::hold_seal_landing`),
// and then landed with the writer quiet before the next step, or parked
// part way -- between its phases, or before its slot's write -- while the
// next step commits and syncs beside it, a snapshot on each side of every
// hold. Left to land where the machine put it, a landing made the model
// build two states no device holds. One that
// fell after a step's snapshot and before the next step's write of the
// log: the cut before that step's syncs paired the slot from before the
// landing with a page of the log written after it, which under
// `SyncPolicy::Explicit` leaves out the held batches the landed slot
// covers, and the open refused a sequence gap. One that fell between a
// step's commit and its snapshot: the cut after the step's syncs paired
// the landed slot, which needs the log file the commit's rotation began,
// with that file gone as one no sync had named, where the landing's fsync
// of the directory had carried its name, and the open refused a slot
// whose log is missing.
// ---------------------------------------------------------------------

/// Every file of a running store by name with its bytes, as `files_of`, but
/// a file removed between the listing and its read is one the store no
/// longer had at the read: a retired log's removal is not held by a pause
/// of the segment work.
fn files_now(d: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            match std::fs::read(e.path()) {
                Ok(b) => Some((name, b)),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) => panic!("{name}: {err}"),
            }
        })
        .collect()
}

/// The page a power cut keeps or loses whole: the filesystem's block,
/// within which the device may still tear at a sector.
const CUT_PAGE: usize = 4096;
const CUT_SECTOR: usize = 512;
/// The tears besides a sector count: the first sector of an older version
/// over the rest of the newest, and the newest with its header's bytes
/// neither version's -- what a power cut during a header's rewrite in
/// place leaves (`Wal::raise`).
const TEAR_OLD_FIRST: usize = 100;
const TEAR_HEADER_NOISE: usize = 200;

/// A deterministic draw (xorshift), so a failing state is named by its seed.
struct Draw(u64);
impl Draw {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// What a cut may leave of one log file. `snaps` are the file's bytes in
/// the page cache at each step from the step its last returned sync
/// covered (the first) to the cut (the last), `None` where it did not
/// exist; `durable` is the length that sync covered, every byte below
/// which is on the device as the last snapshot holds it, but for the
/// kind byte where the header was rewritten chained after the sync,
/// which may still be as the first snapshot holds it. Every page past
/// `durable` is any of its versions in `snaps`, or zeroes; `pick` names
/// one version a page, and `tear` a page torn at a sector between two of
/// its versions.
struct LogCut<'a> {
    snaps: Vec<Option<&'a [u8]>>,
    durable: usize,
    chained_after: bool,
    /// The kind byte as it stood before the step's syncs, where the cut
    /// is before them and the step's `sync_wal` rewrote it chained (after
    /// syncing the files before it): the rewrite is not on the device
    /// while those syncs are not.
    kind_before: Option<Vec<u8>>,
    /// The file's name is on the device whatever of its bytes is: an
    /// fsync of the directory returned after a moment that held the file
    /// and before the cut (`Db::trace_dir_io`), a landing's among them,
    /// which is what a rotation leaves its new file's name to
    /// (`Db::rotate_wal_as`). A slot may need this file
    /// (`Manifest::needs_log`), so a cut that keeps none of its pages
    /// leaves it empty and not gone.
    named: bool,
}

impl LogCut<'_> {
    /// The pages past what the sync covered, and each page's versions:
    /// the distinct contents it had in `snaps`, and zeroes.
    fn pages(&self) -> Vec<Vec<Vec<u8>>> {
        let longest = self
            .snaps
            .iter()
            .flatten()
            .map(|b| b.len())
            .max()
            .unwrap_or(0);
        let first = self.durable / CUT_PAGE;
        let last = longest.div_ceil(CUT_PAGE);
        (first..last)
            .map(|p| {
                let mut vs: Vec<Vec<u8>> = vec![Vec::new()];
                for b in self.snaps.iter().flatten() {
                    let lo = (p * CUT_PAGE).min(b.len());
                    let hi = ((p + 1) * CUT_PAGE).min(b.len());
                    let v = b[lo..hi].to_vec();
                    if !vs.contains(&v) {
                        vs.push(v);
                    }
                }
                vs
            })
            .collect()
    }

    /// The file a choice of versions leaves: `None` for no file, where no
    /// sync covered any of it, no landing carried its name and the choice
    /// keeps nothing.
    fn state(&self, pick: &[usize], tear: Option<(usize, usize, usize)>) -> Option<Vec<u8>> {
        let pages = self.pages();
        let base = self
            .snaps
            .iter()
            .rev()
            .flatten()
            .next()
            .copied()
            .unwrap_or(&[]);
        let mut out = base[..self.durable.min(base.len())].to_vec();
        if self.chained_after && out.len() > 7 {
            if let Some(Some(old)) = self.snaps.first() {
                if old.len() > 7 {
                    out[7] = old[7];
                }
            }
        }
        let first = self.durable / CUT_PAGE;
        let mut file = out;
        for (i, versions) in pages.iter().enumerate() {
            let p = first + i;
            let mut page = versions[pick[i]].clone();
            if let Some((tp, k, other)) = tear {
                if tp == i {
                    let o = &versions[other];
                    if k == TEAR_OLD_FIRST {
                        // The page's first sector as `other` holds it, the
                        // rest as written last: a header raised in place
                        // whose sector the cut kept as it was.
                        let cut = CUT_SECTOR.min(page.len().max(o.len()));
                        let mut torn: Vec<u8> = o.iter().copied().take(cut).collect();
                        torn.resize(cut, 0);
                        torn.extend(page.iter().copied().skip(cut));
                        page = torn;
                    } else if k == TEAR_HEADER_NOISE {
                        // The header's sixteen bytes neither the old nor the
                        // new: a sector the cut tore inside the rewrite.
                        let at = if p == 0 { log_head(base) } else { 0 };
                        for (n, b) in page.iter_mut().skip(at).take(16).enumerate() {
                            *b ^= 0xa5 ^ n as u8;
                        }
                    } else {
                        let cut = (k * CUT_SECTOR).min(page.len().max(o.len()));
                        let mut torn: Vec<u8> = page.iter().copied().take(cut).collect();
                        torn.resize(cut, 0);
                        torn.extend(o.iter().copied().skip(cut));
                        page = torn;
                    }
                }
            }
            let at = p * CUT_PAGE;
            // Below `durable` the page is the sync's, whatever is picked.
            let keep = self.durable.saturating_sub(at);
            if file.len() < at {
                file.resize(at, 0);
            }
            let mut whole = file[at.min(file.len())..].to_vec();
            whole.truncate(keep);
            whole.extend(page.iter().copied().skip(keep));
            file.truncate(at);
            file.extend(whole);
        }
        // A tail of zeroes past what the sync covered is a file the device
        // never grew there.
        while file.len() > self.durable && file.last() == Some(&0) {
            file.pop();
        }
        if file.is_empty() && self.durable == 0 && self.snaps.first() == Some(&None) && !self.named
        {
            return None;
        }
        // What `chain` rewrites: the kind byte, and under a cipher the key
        // wrapped as of it, which follows it to the sealed header's end.
        if let Some(k) = &self.kind_before {
            if file.len() >= 7 + k.len()
                && (file.starts_with(b"SUPDBWL")
                    || file.starts_with(b"SUPDBWE")
                    || file.starts_with(b"SUPDBWF"))
            {
                file[7..7 + k.len()].copy_from_slice(k);
            }
        }
        Some(file)
    }
}

/// The policy a run of the matrix takes, and whether its commit `i` (from
/// zero) was acknowledged durable when it returned, or by a `sync` the
/// run issues after it.
#[derive(Clone, Copy, Debug)]
enum CutPolicy {
    Always,
    EveryN(u32),
    Explicit(u32),
}

/// Where a run of the matrix lets the seal a step's commit began land.
#[derive(Clone, Copy, Debug, PartialEq)]
enum CutLanding {
    /// In the step's own window, with the writer quiet.
    Quiet,
    /// Parked between its phases (`Db::hold_seal_durable`) while the next
    /// step commits and syncs: its segments renamed into place, published
    /// and named by the directory's fsync, no byte of them fsynced and no
    /// slot written.
    Readable,
    /// Parked before its slot's write (`Db::watch_slot_writes`) while the
    /// next step commits and syncs: its segments fsynced by the seal's own
    /// thread and the directory by the landing, the slot before it still
    /// the one on the device.
    Slot,
    /// Parked before its slot's write as `Slot` parks it, and let go from
    /// inside the next step's sync (`Db::watch_log_sync`): the step's
    /// frames written, the files before the live one synced, and the slot
    /// written and synced before the live file's fdatasync is issued. A
    /// step that syncs nothing runs beside the park as under `Slot`.
    Inside,
}

/// What a moment of the matrix is of.
#[derive(Clone, Copy, Debug, PartialEq)]
enum CutMoment {
    /// A step's commit and its syncs, returned.
    Step,
    /// A step's window: its landing, or a seal let go as far as its park.
    Window,
    /// Inside a step's sync, the writer waiting before the live file's
    /// fdatasync and the seal still at its slot's gate.
    Held,
    /// Inside the same sync, the seal let go there and its slot landed.
    Landed,
}

/// A moment the watch of the log's sync took: the store's files, the log's
/// syncs traced this life, and how far the trace of the other fsyncs had
/// come.
type Taken = (
    BTreeMap<String, Vec<u8>>,
    Vec<(PathBuf, Option<u64>)>,
    usize,
);

/// What the watch of the log's sync (`Db::watch_log_sync`) did in one
/// step of a run that lets its seals go inside a sync.
#[derive(Default)]
struct InsideSync {
    /// Set by a step that has a seal at its slot's gate: the next sync of
    /// the live file is the one the seal is let go inside.
    armed: bool,
    /// The moments on each side of the landing, where the watch ran armed.
    held: Option<Taken>,
    landed: Option<Taken>,
    /// The premises, read at the hold: the seal stood at its gate, and
    /// frames of the live file were behind no sync.
    parked: bool,
    unsynced: bool,
}

/// What lets a parked seal go, taken by whoever runs it first.
type Lift = std::sync::Arc<std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>>;

/// A park's end, whatever becomes of the test's own thread: `lift` run
/// once, by the test where it lets the seal go, by a thread of its own
/// past `secs`, where a call the test made waits on what it parked, or by
/// the drop, where the test failed beside it.
struct Park {
    lift: Lift,
    overdue: std::sync::Arc<std::sync::atomic::AtomicBool>,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Park {
    fn new(secs: u64, lift: impl FnOnce() + Send + 'static) -> Park {
        use std::sync::atomic::{AtomicBool, Ordering};
        let lift: Lift = std::sync::Arc::new(std::sync::Mutex::new(Some(Box::new(lift))));
        let overdue = std::sync::Arc::new(AtomicBool::new(false));
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let (l, o, dn) = (lift.clone(), overdue.clone(), done.clone());
        let thread = std::thread::spawn(move || {
            let t = std::time::Instant::now();
            while !dn.load(Ordering::Acquire) {
                if t.elapsed() > std::time::Duration::from_secs(secs) {
                    let f = l.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(f) = f {
                        o.store(true, Ordering::Release);
                        f();
                    }
                    return;
                }
                // Kept (tests/data/sleeps.txt): a watchdog: wall time past its
                // bound is its quantity, lifting what the test parked so a call
                // waiting on it returns.
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });
        Park {
            lift,
            overdue,
            done,
            thread: Some(thread),
        }
    }

    /// Whether the park stands as the test made it: nothing lifted it
    /// behind the test's back.
    fn stands(&self) -> bool {
        !self.overdue.load(std::sync::atomic::Ordering::Acquire)
    }

    fn lift(&mut self) {
        self.done.store(true, std::sync::atomic::Ordering::Release);
        let f = self.lift.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(f) = f {
            f();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Park {
    fn drop(&mut self) {
        self.lift();
    }
}

/// The slot watch's gate: armed, the segment work's thread waits in its
/// callback before the next slot it writes, says so, and goes on at the
/// release.
#[derive(Default)]
struct SlotGate {
    at: std::sync::Mutex<u8>,
    moved: std::sync::Condvar,
}

const GATE_OPEN: u8 = 0;
const GATE_ARMED: u8 = 1;
const GATE_PARKED: u8 = 2;

impl SlotGate {
    fn set(&self, to: u8) {
        *self.at.lock().unwrap_or_else(|e| e.into_inner()) = to;
        self.moved.notify_all();
    }

    /// The callback's: on the segment work's thread, before a slot write.
    fn at_slot_write(&self) {
        let mut at = self.at.lock().unwrap_or_else(|e| e.into_inner());
        if *at != GATE_ARMED {
            return;
        }
        *at = GATE_PARKED;
        self.moved.notify_all();
        while *at == GATE_PARKED {
            at = self.moved.wait(at).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Whether the segment work stands at the gate now.
    fn parked(&self) -> bool {
        *self.at.lock().unwrap_or_else(|e| e.into_inner()) == GATE_PARKED
    }

    /// Whether the segment work came to stand at the gate within `secs`.
    fn parked_within(&self, secs: u64) -> bool {
        let at = self.at.lock().unwrap_or_else(|e| e.into_inner());
        let (at, _) = self
            .moved
            .wait_timeout_while(at, std::time::Duration::from_secs(secs), |at| {
                *at != GATE_PARKED
            })
            .unwrap_or_else(|e| e.into_inner());
        *at == GATE_PARKED
    }
}

/// How long a park of the matrix may stand before it is lifted behind the
/// test, which then fails at its premise.
const CUT_PARK_SECS: u64 = 60;

fn cut_matrix(tag: &str, base: Options, policy: CutPolicy, landing: CutLanding, seed: u64) {
    let d = scratch(&format!("dur-pages-{tag}"));
    let crash = scratch(&format!("dur-pages-{tag}-cut"));
    let opts = Options {
        sync: match policy {
            CutPolicy::Always => SyncPolicy::Always,
            CutPolicy::EveryN(n) => SyncPolicy::EveryN(n),
            CutPolicy::Explicit(_) => SyncPolicy::Explicit,
        },
        // Small enough to seal, rotate and recycle the log several times.
        seal_bytes: 48 << 10,
        recycle_wal: true,
        ..base
    };
    let steps: u32 = 64;
    let resume_at = 32;
    // Commits of one key to 360: the largest spans three pages.
    let size = |i: u32| [9u32, 3, 120, 21, 360, 6, 45][(i % 7) as usize];
    let batches: Vec<(char, u32)> = (0..steps)
        .map(|i| (char::from_u32(0x100 + i).unwrap(), size(i)))
        .collect();
    let _ = Db::trace_dir_io(&d, true);
    let gate = std::sync::Arc::new(SlotGate::default());
    let gated = matches!(landing, CutLanding::Slot | CutLanding::Inside);
    let inside = std::sync::Arc::new(std::sync::Mutex::new(InsideSync::default()));
    let watch_slots = |db: &mut Db| {
        if gated {
            let g = gate.clone();
            db.watch_slot_writes(Some(std::sync::Arc::new(
                move |_: &supdb::db::SlotWrite| g.at_slot_write(),
            )));
        }
        if landing == CutLanding::Inside {
            // On the writer's thread, inside the sync: the moment at the
            // hold, the seal at its gate, which holds the segment work's
            // thread so that nothing is paused; the seal let go; and the
            // moment with its slot landed, taken once the segment work has
            // left the landing it stood in, which is when it answers a
            // pause.
            let (g, taken, at) = (gate.clone(), inside.clone(), d.clone());
            db.watch_log_sync(Some(std::sync::Arc::new(move |db: &Db| {
                let mut t = taken.lock().unwrap_or_else(|e| e.into_inner());
                if !std::mem::take(&mut t.armed) {
                    return;
                }
                let take = |db: &Db| {
                    let files = files_now(&at);
                    let io = Db::trace_dir_io(&at, true).len();
                    (files, db.wal_syncs_traced(), io)
                };
                t.parked = g.parked();
                t.unsynced = db.wal_unsynced();
                t.held = Some(take(db));
                g.set(GATE_OPEN);
                let paused = db.pause_segment_work();
                t.landed = paused.is_some().then(|| take(db));
                drop(paused);
            })));
        }
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.trace_wal_syncs(true);
    watch_slots(&mut db);
    // Two moments a step: the step's own, its commit and its syncs with
    // whatever seal the commit began held before its first write, and its
    // window's, the writer quiet: the seal landed and the store settled,
    // or, in a run that parks its seals, the seal let go as far as its
    // park, to be landed in the next step's window. Per moment: every file
    // of the store, the log's syncs traced so far (both lives), how far
    // the trace of the other fsyncs had come, the commits acknowledged by
    // then, and whether everything the segment work wrote was landed.
    let mut snaps: Vec<BTreeMap<String, Vec<u8>>> = Vec::new();
    let mut traces: Vec<Vec<(PathBuf, Option<u64>)>> = Vec::new();
    let mut ios: Vec<usize> = Vec::new();
    let mut settled: Vec<bool> = Vec::new();
    let mut acked: Vec<usize> = Vec::new();
    // And what each moment is of, and its step's number.
    let mut kinds: Vec<(CutMoment, usize)> = Vec::new();
    let mut life_before: Vec<(PathBuf, Option<u64>)> = Vec::new();
    let mut ack = 0usize;
    let mut pages_laid = 0u64;
    let mut landings = 0u64;
    let mut parks = 0u64;
    let mut let_go_inside = 0u64;
    // The segment work paused over the copy, but where the test's own gate
    // holds its thread, which a pause would wait for.
    let moment = |db: &Db, life_before: &[(PathBuf, Option<u64>)], pause: bool| {
        let paused = pause.then(|| db.pause_segment_work()).flatten();
        let files = files_now(&d);
        let io = Db::trace_dir_io(&d, true).len();
        drop(paused);
        let mut t = life_before.to_vec();
        t.extend(db.wal_syncs_traced());
        (files, t, io)
    };
    let mut park: Option<Park> = None;
    for (i, &(b, n)) in batches.iter().enumerate() {
        let i32_ = i as u32;
        if i32_ == resume_at {
            assert!(park.is_none(), "{tag}: premise: nothing parked at the kill");
            pages_laid += db.wal_held().pages;
            life_before.extend(db.wal_syncs_traced());
            // A kill: the files as the page cache holds them, the store
            // dropped (a store under a cipher is one open a process), and
            // the copy opened in its place.
            let killed_at = d.with_extension("killed");
            let _ = std::fs::remove_dir_all(&killed_at);
            copy_live(&db, &d, &killed_at);
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
            copy_files(&killed_at, &d);
            let _ = std::fs::remove_dir_all(&killed_at);
            db = Db::open(&d, opts.clone()).unwrap();
            // The open made what it replayed durable: a moment of its own,
            // every commit before it behind a sync.
            db.trace_wal_syncs(true);
            assert!(
                !db.wal_syncs_traced().is_empty(),
                "{tag}: premise: the open synced the log"
            );
            watch_slots(&mut db);
            ack = i;
            let (files, t, io) = moment(&db, &life_before, true);
            snaps.push(files);
            traces.push(t);
            ios.push(io);
            settled.push(!db.in_flight().0);
            acked.push(ack);
            kinds.push((CutMoment::Window, i));
        }
        let published = db.seal_waits().publishes;
        db.hold_seal_landing(true);
        // A seal at its slot's gate is let go inside this step's sync,
        // where the step makes one.
        let ack_before = ack;
        inside.lock().unwrap_or_else(|e| e.into_inner()).armed =
            landing == CutLanding::Inside && park.is_some();
        let log_syncs = db.wal_syncs_traced().len();
        put_batch(&mut db, b, n);
        // `EveryN` counts the commits since its last sync, an open's sync of
        // what it replayed among them: held step by step to the log's syncs
        // the store made.
        let since_ack = (i + 1 - ack) as u32;
        if let CutPolicy::EveryN(k) = policy {
            let synced = db.wal_syncs_traced()[log_syncs..]
                .iter()
                .any(|(_, len)| len.is_some());
            let due = since_ack == k;
            assert!(
                synced || !due,
                "{tag}: step {i}'s commit is the {k}th behind no sync and synced no file of the log"
            );
            assert!(
                due || !synced,
                "{tag}: step {i}'s commit synced the log with {since_ack} commits behind no sync: \
                 the engine synced sooner than the count of unsynced commits says"
            );
        }
        match policy {
            CutPolicy::Always => ack = i + 1,
            CutPolicy::EveryN(k) if since_ack == k => ack = i + 1,
            CutPolicy::Explicit(k) if (i32_ + 1).is_multiple_of(k) => {
                db.sync().unwrap();
                ack = i + 1;
            }
            _ => {}
        }
        let took = {
            let mut t = inside.lock().unwrap_or_else(|e| e.into_inner());
            t.armed = false;
            t.held
                .take()
                .map(|h| (h, t.landed.take(), t.parked, t.unsynced))
        };
        let landed_inside = took.is_some();
        if let Some((held, landed, parked, unsynced)) = took {
            let mut p = park.take().expect("armed over a park");
            p.lift();
            assert!(
                p.stands() && parked,
                "{tag}: premise: the seal parked before step {i} stood at its gate until the \
                 step's sync held"
            );
            assert!(
                unsynced,
                "{tag}: premise: step {i}'s sync held with frames of the live file behind no sync"
            );
            let landed = landed.unwrap_or_else(|| {
                panic!("{tag}: premise: the segment work answered a pause inside step {i}'s sync")
            });
            assert_ne!(
                held.0, landed.0,
                "{tag}: premise: the seal let go inside step {i}'s sync wrote its slot there"
            );
            for ((files, t, io), kind, whole) in [
                (held, CutMoment::Held, false),
                (landed, CutMoment::Landed, true),
            ] {
                let mut trace = life_before.clone();
                trace.extend(t);
                snaps.push(files);
                traces.push(trace);
                ios.push(io);
                settled.push(whole);
                acked.push(ack_before);
                kinds.push((kind, i));
            }
            let_go_inside += 1;
        }
        let at_gate = gated && park.is_some();
        let (files, t, io) = moment(&db, &life_before, !at_gate);
        // A landing inside the step plans its merges, which may land
        // beside the rest of it.
        assert!(
            landed_inside || db.seal_waits().publishes == published,
            "{tag}: premise: nothing lands beside step {i}'s commit and its syncs"
        );
        if let Some(p) = &park {
            assert!(
                p.stands() && db.in_flight().0,
                "{tag}: premise: the seal parked before step {i} stood parked through its commit \
                 and its syncs"
            );
        }
        snaps.push(files);
        traces.push(t);
        ios.push(io);
        settled.push(park.is_none());
        acked.push(ack);
        kinds.push((CutMoment::Step, i));
        // The window. A seal this step's commit began is parked part way
        // where the run parks its seals and the next step is one that can
        // run beside it: let go as far as the park, and the moment taken
        // there, the seal's own writes so far in it.
        let next = i32_ + 1;
        // A seal at its gate through a step that synced nothing stays
        // there for the next step, until one lets it go inside its sync;
        // a seal this step's commit began waits behind it, held before
        // its first write.
        if landing == CutLanding::Inside && park.is_some() && next < steps && next != resume_at {
            continue;
        }
        if landing != CutLanding::Quiet
            && park.is_none()
            && !landed_inside
            && db.in_flight().0
            && next < steps
            && next != resume_at
        {
            match landing {
                CutLanding::Readable => {
                    let h = db.reader().unwrap();
                    db.hold_seal_durable(true);
                    park = Some(Park::new(CUT_PARK_SECS, move || {
                        h.hold_seal_durable_from_handle(false)
                    }));
                    let before = db.levels();
                    db.hold_seal_landing(false);
                    wait_for("the seal's readable landing", || db.levels() != before);
                }
                CutLanding::Slot | CutLanding::Inside => {
                    let g = gate.clone();
                    gate.set(GATE_ARMED);
                    park = Some(Park::new(CUT_PARK_SECS, move || g.set(GATE_OPEN)));
                    db.hold_seal_landing(false);
                    assert!(
                        gate.parked_within(CUT_PARK_SECS / 2),
                        "{tag}: premise: the seal step {i} began came to its slot's write"
                    );
                }
                CutLanding::Quiet => unreachable!(),
            }
            // A pause waits out the readable landing the segment work is
            // in, its fsync of the directory with it.
            let (files, t, io) = moment(&db, &life_before, !gated);
            assert!(
                park.as_ref().is_some_and(Park::stands) && db.in_flight().0,
                "{tag}: premise: the seal step {i} began stands parked"
            );
            // A publish is counted where it begins, ahead of the watch of
            // its slot's write.
            let begun = db.seal_waits().publishes - published;
            assert_eq!(
                begun,
                u64::from(gated),
                "{tag}: premise: the seal step {i} began is parked short of its slot"
            );
            landings += begun;
            parks += 1;
            snaps.push(files);
            traces.push(t);
            ios.push(io);
            settled.push(false);
            acked.push(ack);
            kinds.push((CutMoment::Window, i));
            continue;
        }
        // The landing's moment, a parked seal's too. A landing plans the
        // merges its segments make due, and a settle joins what is in
        // flight when it looks: settled until a settle lands nothing.
        if let Some(mut p) = park.take() {
            p.lift();
            assert!(
                p.stands(),
                "{tag}: premise: the park stood until step {i}'s window"
            );
        }
        db.hold_seal_landing(false);
        loop {
            let before = db.seal_waits();
            db.settle().unwrap();
            let now = db.seal_waits();
            if (now.publishes, now.merges) == (before.publishes, before.merges) {
                break;
            }
        }
        landings += db.seal_waits().publishes - published;
        let (files, t, io) = moment(&db, &life_before, true);
        snaps.push(files);
        traces.push(t);
        ios.push(io);
        settled.push(true);
        acked.push(ack);
        kinds.push((CutMoment::Window, i));
    }
    pages_laid += db.wal_held().pages;
    drop(db);
    let io = Db::trace_dir_io(&d, false);
    assert!(pages_laid > 0, "{tag}: premise: the log laid page headers");
    assert!(landings > 0, "{tag}: premise: seals landed");
    assert_eq!(
        parks > 0,
        landing != CutLanding::Quiet,
        "{tag}: premise: seals parked beside a step where the run parks them"
    );
    assert_eq!(
        let_go_inside > 0,
        landing == CutLanding::Inside,
        "{tag}: premise: seals let go inside a step's sync where the run lets them go there"
    );
    if landing == CutLanding::Inside {
        assert_eq!(
            let_go_inside, parks,
            "{tag}: premise: every parked seal is let go inside a sync"
        );
    }
    let mut draw = Draw(seed | 1);
    let (mut states, mut enumerated, mut drawn, mut tore) = (0u64, 0u64, 0u64, 0u64);
    let (mut cuts_made, mut unsynced_cut) = (0u64, 0u64);
    // The fsyncs of the directory that returned, each by its place in the
    // trace: the log's files are in the one directory the trace names.
    let dir_synced: Vec<usize> = io
        .iter()
        .enumerate()
        .filter(|(_, (what, _))| *what == "sync_dir")
        .map(|(at, _)| at)
        .collect();
    // The store's own directory, by its path or by the name a store under
    // a cipher or in one file gives it: a file of the directory
    // (`vault::sync_dir`).
    let dirs: std::collections::BTreeSet<&PathBuf> = io
        .iter()
        .filter(|(what, _)| *what == "sync_dir")
        .map(|(_, p)| p)
        .collect();
    assert!(
        !dirs.is_empty()
            && dirs
                .iter()
                .all(|p| **p == d || (p.parent() == Some(d.as_path()) && p.is_file())),
        "{tag}: premise: every directory fsynced is the store's own: {dirs:?}"
    );
    // Two cuts in each step, its writes in the page cache (moment c, a
    // step's). Before its first sync: the syncs that returned before the
    // moment before it (trace c - 1), and none of the files the step began
    // since, as a step begins a file only after its commit's sync (a
    // rotation's, a seal's) and the file's header names what that sync
    // covered. After its last sync: the step's syncs too (trace c), every
    // file the snapshot holds. And one cut after every other moment whose
    // files are not the moment before's: a window's, with what the landing
    // wrote and retired, or what a parked seal had written by its park;
    // and the two a sync was held for, the step's frames written and the
    // syncs before the live file's returned, with the seal at its slot's
    // gate and then with its slot landed. The cuts inside a landing's own
    // steps are its own tests'.
    for (c, after) in (1..snaps.len()).flat_map(|c| [(c, false), (c, true)]) {
        let (kind, step) = kinds[c];
        let window = kind != CutMoment::Step;
        if window && (!after || snaps[c] == snaps[c - 1]) {
            continue;
        }
        cuts_made += 1;
        let now = &snaps[c];
        let synced_by = if after { &traces[c] } else { &traces[c - 1] };
        // The moment the store's other files are taken at, how far the
        // trace of their fsyncs had come by the cut, and the last moment
        // at or before it with every seal landed.
        let at = if after { c } else { c - 1 };
        let io_by = ios[at];
        let landed = (0..=at).rev().find(|&m| settled[m]);
        let names: Vec<String> = now
            .keys()
            .chain(snaps[c - 1].keys())
            .filter(|n| n.starts_with("wal-"))
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut cuts: Vec<(String, LogCut)> = Vec::new();
        for name in &names {
            let mut durable = 0u64;
            let mut chained_after = false;
            for (p, ev) in synced_by {
                if p.file_name().map(|f| f.to_string_lossy() == name.as_str()) != Some(true) {
                    continue;
                }
                match ev {
                    Some(len) => {
                        durable = durable.max(*len);
                        chained_after = false;
                    }
                    None => chained_after = true,
                }
            }
            // The step the sync that covered `durable` returned in: the
            // file held no more than that then, so a page past it is any
            // of its versions from that step to the cut, or zeroes. With
            // no sync of it, every step's.
            let of_name = |t: &[(PathBuf, Option<u64>)]| {
                t.iter().any(|(p, ev)| {
                    *ev == Some(durable)
                        && p.file_name().map(|f| f.to_string_lossy() == name.as_str()) == Some(true)
                })
            };
            let s0 = if durable == 0 {
                0
            } else {
                (0..=c).find(|&s| of_name(&traces[s])).unwrap_or(0)
            };
            let begun_here = !after && !snaps[c - 1].contains_key(name);
            let snaps_of: Vec<Option<&[u8]>> = if begun_here {
                vec![None]
            } else {
                (s0..=c)
                    .map(|s| snaps[s].get(name).map(|b| b.as_slice()))
                    .collect()
            };
            // Before the step's syncs, a kind its `sync_wal` rewrote is as
            // it stood: the step's own trace names the rewrite (`None`).
            let rewritten_here = !after
                && traces[c][traces[c - 1].len()..].iter().any(|(p, ev)| {
                    ev.is_none()
                        && p.file_name().map(|f| f.to_string_lossy() == name.as_str()) == Some(true)
                });
            let kind_before = rewritten_here
                .then(|| {
                    snaps[c - 1].get(name).and_then(|b| {
                        let end = log_head(b);
                        b.get(7..end).map(<[u8]>::to_vec)
                    })
                })
                .flatten();
            // An fsync of the directory that returned before the cut and
            // after a moment that held the file carried its name.
            let named = (0..at).any(|m| {
                snaps[m].contains_key(name) && dir_synced.iter().any(|&s| ios[m] <= s && s < io_by)
            });
            cuts.push((
                name.clone(),
                LogCut {
                    snaps: snaps_of,
                    durable: durable as usize,
                    chained_after,
                    kind_before,
                    named,
                },
            ));
        }
        let pages: Vec<Vec<Vec<Vec<u8>>>> = cuts.iter().map(|(_, l)| l.pages()).collect();
        let space: f64 = pages.iter().flatten().map(|v| v.len() as f64).product();
        // Every choice where there are few; a draw of them otherwise, and
        // a torn page in each drawn state.
        let enumerate = space <= 64.0;
        let n_states = if enumerate { space as usize } else { 48 };
        // And every cut's torn pages: in each file, the last page with two
        // versions or more, its newest version torn at each sector against
        // zeroes and against its oldest, every other page its newest.
        let mut torn: Vec<(usize, usize, usize, usize)> = Vec::new();
        for (j, f) in pages.iter().enumerate() {
            if let Some(p) = (0..f.len()).rev().find(|&p| f[p].len() > 2) {
                for k in 1..CUT_PAGE / CUT_SECTOR {
                    for other in [0, 1] {
                        torn.push((j, p, k, other));
                    }
                }
                torn.push((j, p, TEAR_OLD_FIRST, 1));
                torn.push((j, p, TEAR_HEADER_NOISE, 0));
            }
        }
        for k in 0..n_states + torn.len() {
            let mut picks: Vec<Vec<usize>> = Vec::new();
            let mut tears: Vec<Option<(usize, usize, usize)>> = Vec::new();
            let mut rest = k;
            for (j, f) in pages.iter().enumerate() {
                let mut pick = Vec::new();
                for versions in f {
                    if k >= n_states {
                        pick.push(versions.len() - 1);
                    } else if enumerate {
                        pick.push(rest % versions.len());
                        rest /= versions.len();
                    } else {
                        pick.push(draw.below(versions.len()));
                    }
                }
                let tear = if k >= n_states {
                    let (tj, tp, tk, other) = torn[k - n_states];
                    (tj == j).then_some((tp, tk, other))
                } else {
                    (!enumerate && !f.is_empty()).then(|| {
                        let p = draw.below(f.len());
                        (
                            p,
                            1 + draw.below(CUT_PAGE / CUT_SECTOR - 1),
                            draw.below(f[p].len()),
                        )
                    })
                };
                picks.push(pick);
                tears.push(tear);
            }
            let _ = std::fs::remove_dir_all(&crash);
            std::fs::create_dir_all(&crash).unwrap();
            // The store's other files as they stood at the cut: before the
            // step's syncs, as the step before left them. A file a seal
            // not yet landed had made, with no fsync of it in the trace by
            // the cut, is any part of itself: whole, empty, cut short at a
            // page, or with a page that never reached the device. The
            // seal's own fsync of its segments is in no trace, so a seal
            // parked before its slot's write has its files cut as one
            // parked between its phases has: the slot before the seal's
            // names none of them, and opens whatever they hold.
            let before_seal = landed.map(|m| &snaps[m]);
            let mut cut_short: Vec<&String> = Vec::new();
            for (name, bytes) in snaps[at].iter().filter(|(n, _)| !n.starts_with("wal-")) {
                let unsynced = !settled[at]
                    && !OS_SLOTS.contains(&name.as_str())
                    && before_seal.and_then(|s| s.get(name)).is_none()
                    && !io[landed.map_or(0, |m| ios[m])..io_by]
                        .iter()
                        .any(|(what, p)| {
                            *what == "sync_file"
                                && p.file_name().map(|f| f.to_string_lossy() == name.as_str())
                                    == Some(true)
                        });
                let pages = bytes.len().div_ceil(CUT_PAGE);
                let left = match (unsynced && pages > 0).then(|| draw.below(4)) {
                    Some(1) => Vec::new(),
                    Some(2) => bytes[..draw.below(pages) * CUT_PAGE].to_vec(),
                    Some(3) => {
                        let p = draw.below(pages) * CUT_PAGE;
                        let mut b = bytes.clone();
                        b[p..(p + CUT_PAGE).min(bytes.len())].fill(0);
                        b
                    }
                    _ => bytes.clone(),
                };
                if left != *bytes {
                    cut_short.push(name);
                }
                std::fs::write(crash.join(name), left).unwrap();
            }
            unsynced_cut += u64::from(!cut_short.is_empty());
            for (j, (name, cut)) in cuts.iter().enumerate() {
                if let Some(bytes) = cut.state(&picks[j], tears[j]) {
                    std::fs::write(crash.join(name), bytes).unwrap();
                }
            }
            let what = format!(
                "{tag}: cut {} step {}'s {}, state {k} ({}), seed {seed:#x}",
                if after { "after" } else { "before" },
                step,
                match (kind, settled[c]) {
                    (CutMoment::Step, _) => "syncs",
                    (CutMoment::Window, true) => "landing",
                    (CutMoment::Window, false) => "park",
                    (CutMoment::Held, _) => "sync held before the live file's",
                    (CutMoment::Landed, _) => "slot landed inside its sync",
                },
                if k >= n_states {
                    "torn"
                } else if enumerate {
                    "enumerated"
                } else {
                    "drawn"
                }
            );
            let db = match Db::open(&crash, opts.clone()) {
                Ok(db) => db,
                Err(e) => {
                    let kept = crash.with_extension("failed");
                    let _ = std::fs::remove_dir_all(&kept);
                    copy_files(&crash, &kept);
                    for (j, (name, cut)) in cuts.iter().enumerate() {
                        eprintln!(
                            "  {name}: durable {} chained_after {} named {} snaps {:?} pick {:?} \
                             tear {:?}",
                            cut.durable,
                            cut.chained_after,
                            cut.named,
                            cut.snaps
                                .iter()
                                .map(|b| b.map(|b| b.len()))
                                .collect::<Vec<_>>(),
                            picks[j],
                            tears[j]
                        );
                    }
                    eprintln!("  traced to the cut: {synced_by:?}");
                    eprintln!("  cut short, as a seal not yet landed left them: {cut_short:?}");
                    panic!("{what}: an honest power cut refused: {e}; the state kept in {kept:?}");
                }
            };
            let ack = if after { acked[c] } else { acked[c - 1] };
            every_key_of(&db, &batches[..ack], &what);
            let shown = a_prefix_of(&db, &batches[..=step], &what);
            assert!(
                shown >= ack,
                "{what}: {shown} batches of {ack} acknowledged"
            );
            drop(db);
            states += 1;
            if k >= n_states {
                tore += 1;
            } else if enumerate {
                enumerated += 1;
            } else {
                drawn += 1;
            }
        }
    }
    assert!(
        landing != CutLanding::Quiet || unsynced_cut == 0,
        "{tag}: premise: with every seal landed at every moment, no file is cut short"
    );
    eprintln!(
        "cutmatrix {tag}: {states} states over {cuts_made} cuts past {landings} landings, \
         {parks} of them parked beside a step and {let_go_inside} let go inside one's sync, \
         {unsynced_cut} states with a file cut short, \
         {enumerated} enumerated, {drawn} drawn (seed {seed:#x}), {tore} torn at a sector, \
         {pages_laid} page headers laid"
    );
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn every_honest_power_cut_of_a_paged_log_opens_under_always() {
    cut_matrix(
        "always",
        base(),
        CutPolicy::Always,
        CutLanding::Quiet,
        0x5a6e_0001,
    );
}

#[test]
fn every_honest_power_cut_of_a_paged_log_opens_under_every_n() {
    cut_matrix(
        "every3",
        base(),
        CutPolicy::EveryN(3),
        CutLanding::Quiet,
        0x5a6e_0003,
    );
}

#[test]
fn every_honest_power_cut_of_a_paged_log_opens_under_explicit() {
    cut_matrix(
        "explicit4",
        base(),
        CutPolicy::Explicit(4),
        CutLanding::Quiet,
        0x5a6e_0004,
    );
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn every_honest_power_cut_of_a_paged_log_opens_under_a_cipher() {
    cut_matrix(
        "cipher",
        under_cipher(),
        CutPolicy::Always,
        CutLanding::Quiet,
        0x5a6e_0005,
    );
    cut_matrix(
        "cipher-explicit",
        under_cipher(),
        CutPolicy::Explicit(4),
        CutLanding::Quiet,
        0x5a6e_0006,
    );
}

/// The matrix with each seal parked between its phases while the step
/// after the one that began it commits and syncs: the log written and
/// synced beside segments published and named with no byte of them
/// fsynced, under the slot from before the seal.
#[test]
fn every_honest_power_cut_of_a_paged_log_opens_beside_a_seal_between_its_phases() {
    for (tag, policy, seed) in [
        ("always-readable", CutPolicy::Always, 0x5a6e_0011),
        ("every3-readable", CutPolicy::EveryN(3), 0x5a6e_0013),
        ("explicit4-readable", CutPolicy::Explicit(4), 0x5a6e_0014),
    ] {
        cut_matrix(tag, base(), policy, CutLanding::Readable, seed);
    }
}

/// The matrix with each seal parked before its slot's write while the step
/// after the one that began it commits and syncs: the log written and
/// synced beside a seal whose segments and names are on the device and
/// whose slot is not, which is then written over a log the seal never saw.
#[test]
fn every_honest_power_cut_of_a_paged_log_opens_beside_a_seal_before_its_slot() {
    for (tag, policy, seed) in [
        ("always-slot", CutPolicy::Always, 0x5a6e_0021),
        ("every3-slot", CutPolicy::EveryN(3), 0x5a6e_0023),
        ("explicit4-slot", CutPolicy::Explicit(4), 0x5a6e_0024),
    ] {
        cut_matrix(tag, base(), policy, CutLanding::Slot, seed);
    }
}

/// The matrix with each seal parked before its slot's write and let go
/// from inside the sync of the step after the one that began it: a slot
/// written and synced between a commit's write of the log and its sync,
/// and under `Explicit` between the write of the batches the log held and
/// the sync that acknowledges them.
#[test]
fn every_honest_power_cut_of_a_paged_log_opens_with_a_slot_landed_inside_a_sync() {
    for (tag, policy, seed) in [
        ("always-inside", CutPolicy::Always, 0x5a6e_0031),
        ("every3-inside", CutPolicy::EveryN(3), 0x5a6e_0033),
        ("explicit4-inside", CutPolicy::Explicit(4), 0x5a6e_0034),
    ] {
        cut_matrix(tag, base(), policy, CutLanding::Inside, seed);
    }
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn every_honest_power_cut_of_a_paged_log_opens_beside_a_parked_seal_under_a_cipher() {
    for (tag, policy, landing, seed) in [
        (
            "cipher-readable",
            CutPolicy::Always,
            CutLanding::Readable,
            0x5a6e_0015,
        ),
        (
            "cipher-explicit-slot",
            CutPolicy::Explicit(4),
            CutLanding::Slot,
            0x5a6e_0026,
        ),
        (
            "cipher-explicit-inside",
            CutPolicy::Explicit(4),
            CutLanding::Inside,
            0x5a6e_0036,
        ),
    ] {
        cut_matrix(tag, under_cipher(), policy, landing, seed);
    }
}

/// Every byte of a synced paged log with a bit changed, in a store of each
/// kind (plain, in one file, under a cipher): the open refuses, or reads
/// every commit, or reads a prefix that reaches every sequence a page
/// header names -- the contract's limit: damage to a commit no header
/// names, the one that began the last page written and every one after
/// it, reads as the log's end, and no damage elsewhere does. The open that
/// takes no account of the headers reads the damage short behind a header
/// that names more, which the assert below refuses.
fn damage_matrix(tag: &str, base: Options) {
    let d = scratch(&format!("dur-damage-{tag}"));
    let opts = Options {
        sync: SyncPolicy::Always,
        // One file, no seal: every commit is in the log the bits are
        // changed in.
        seal_bytes: 1 << 30,
        recycle_wal: false,
        ..base
    };
    let size = |i: u32| [9u32, 3, 40, 21, 60, 6][(i % 6) as usize];
    let batches: Vec<(char, u32)> = (0..30)
        .map(|i| (char::from_u32(0x200 + i).unwrap(), size(i)))
        .collect();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for &(b, n) in &batches {
        put_batch(&mut db, b, n);
    }
    let log = {
        let (p, _, _) = db.wal_durable();
        p.file_name().unwrap().to_string_lossy().into_owned()
    };
    let paused = db.pause_segment_work();
    let was = files_now(&d);
    drop(paused);
    drop(db);
    let file = was[&log].clone();
    assert!(
        file.len() > 3 * CUT_PAGE,
        "{tag}: premise: a log of four pages or more"
    );
    // The sequence after each batch: a `put` logs a delete and an append
    // (`Db::put_pinned`), two numbers, and the commit one.
    let mut ends = vec![0u64];
    for &(_, n) in &batches {
        ends.push(ends.last().unwrap() + 2 * n as u64 + 1);
    }
    // The greatest sequence a header of the pristine file names, read off
    // its pages by their magic.
    let head = log_head(&file);
    let named = std::iter::once(head)
        .chain((1..file.len().div_ceil(CUT_PAGE)).map(|k| k * CUT_PAGE))
        .filter(|&at| file.get(at..at + 4) == Some(b"SUPG".as_slice()))
        .map(|at| u64::from_le_bytes(file[at + 4..at + 12].try_into().unwrap()))
        .max()
        .unwrap();
    assert!(
        named > ends[batches.len() / 2],
        "{tag}: premise: headers name most of the log"
    );
    let crash = scratch(&format!("dur-damage-{tag}-cut"));
    let (mut refused, mut whole, mut short) = (0u64, 0u64, 0u64);
    for b in 0..file.len() {
        let _ = std::fs::remove_dir_all(&crash);
        std::fs::create_dir_all(&crash).unwrap();
        for (name, bytes) in &was {
            std::fs::write(crash.join(name), bytes).unwrap();
        }
        let mut f = file.clone();
        f[b] ^= 1 << (b % 8);
        std::fs::write(crash.join(&log), &f).unwrap();
        let what = format!("{tag}: byte {b} of {} changed", file.len());
        match Db::open(&crash, opts.clone()) {
            Err(_) => refused += 1,
            Ok(db) => {
                let shown = a_prefix_of(&db, &batches, &what);
                if shown == batches.len() {
                    whole += 1;
                } else {
                    short += 1;
                    assert!(
                        ends[shown] >= named,
                        "{what}: read short to sequence {}, where a page header names {named}",
                        ends[shown]
                    );
                }
            }
        }
    }
    eprintln!(
        "damagematrix {tag}: {} bytes: {refused} refused, {whole} read whole, {short} read short \
         (the commits no header names); headers name to {named} of {}",
        file.len(),
        ends[batches.len()]
    );
    assert!(
        refused > 0 && short > 0,
        "{tag}: premise: damage both refused and past every header"
    );
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn damage_to_a_paged_log_is_refused_where_a_header_names_it() {
    damage_matrix(
        "plain",
        Options {
            one_file: false,
            ..base()
        },
    );
}

#[test]
fn damage_to_a_paged_log_is_refused_where_a_header_names_it_in_one_file() {
    damage_matrix(
        "onefile",
        Options {
            one_file: true,
            ..base()
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn damage_to_a_paged_log_is_refused_where_a_header_names_it_under_a_cipher() {
    damage_matrix("cipher", under_cipher());
}

/// Every sector of each log file of a sealed store zeroed in turn, and a
/// bit changed at a hundred and fifty places of each: the open refuses, or
/// reads every commit, or reads short of what nothing can name. That is
/// the store's last commit, in the last page the log wrote, and where that
/// page's own first sector is the one lost, the commits of that page: no
/// page is written after it to say they were there.
fn damage_past_a_seal(tag: &str, base: Options) {
    let (sealed, after) = (40u32, 60u32);
    let opts = Options {
        sync: SyncPolicy::Always,
        ..base
    };
    let d = scratch(&format!("dur-past-seal-{tag}"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Keys in no order, so that the log takes every commit.
    let k = |i: u32| format!("k{:08x}", i.wrapping_mul(0x9E37_79B9));
    let v = |i: u32| format!("v{i:06}").repeat(28);
    for i in 0..sealed + after {
        db.put(k(i).as_bytes(), v(i).as_bytes());
        db.commit().unwrap();
        if i + 1 == sealed {
            db.seal().unwrap();
            db.settle().unwrap();
        }
    }
    db.crash();
    let was = files_now(&d);
    let logs: Vec<&String> = was.keys().filter(|n| n.starts_with("wal-")).collect();
    let live = *logs.last().expect("premise: a log");
    assert!(
        was[live].len() > 2 * CUT_PAGE,
        "{tag}: premise: a log of three pages or more"
    );
    let crash = scratch(&format!("dur-past-seal-{tag}-cut"));
    let (mut refused, mut whole, mut short) = (0, 0, 0);
    for &log in &logs {
        let file = &was[log];
        let last_page = (file.len() - 1) / CUT_PAGE * CUT_PAGE;
        let zeroes = (0..file.len()).step_by(512).map(|at| (at, true));
        let flips = (0..file.len())
            .step_by((file.len() / 150).max(1))
            .map(|at| (at, false));
        for (at, zero) in zeroes.chain(flips) {
            let mut f = file.clone();
            if zero {
                let end = (at + 512).min(f.len());
                f[at..end].fill(0);
            } else {
                f[at] ^= 0x10;
            }
            let _ = std::fs::remove_dir_all(&crash);
            std::fs::create_dir_all(&crash).unwrap();
            for (name, bytes) in &was {
                let bytes = if name == log { &f } else { bytes };
                std::fs::write(crash.join(name), bytes).unwrap();
            }
            let what = format!(
                "{tag}: {log} of {} bytes, {} {at}",
                file.len(),
                if zero { "sector" } else { "a bit of byte" }
            );
            let Ok(db) = Db::open(&crash, opts.clone()) else {
                refused += 1;
                continue;
            };
            let holds = |i: u32| read_vec(&db, k(i).as_bytes()) == [v(i).as_bytes()];
            let held = (0..sealed + after).take_while(|&i| holds(i)).count() as u32;
            for i in held..sealed + after {
                assert!(
                    read_vec(&db, k(i).as_bytes()).is_empty(),
                    "{what}: commit {i} is there and commit {held} is not"
                );
            }
            let lost = sealed + after - held;
            if lost == 0 {
                whole += 1;
                continue;
            }
            short += 1;
            let page = log == live && at >= last_page;
            assert!(
                page && (lost == 1 || (zero && at == last_page)),
                "{what}: opened without the last {lost} commits"
            );
        }
    }
    println!(
        "{tag}: {} logs: {refused} refused, {whole} whole, {short} short",
        logs.len()
    );
    assert!(
        refused > 0 && short > 0,
        "{tag}: premise: damage of both kinds"
    );
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&crash);
}

#[test]
fn damage_to_a_log_behind_a_seal_is_refused_or_loses_what_nothing_names() {
    for (tag, seal_rotates_wal) in [("kept", false), ("rotated", true)] {
        let o = Options {
            seal_rotates_wal,
            ..base()
        };
        damage_past_a_seal(tag, o.clone());
        #[cfg(all(feature = "cipher", target_os = "linux"))]
        damage_past_a_seal(&format!("cipher-{tag}"), ciphered(common::files(o)));
    }
}

/// A spare whose pages are another life's -- here another store's live
/// log, paged, written under id 0 and naming sequences far past anything
/// this store reaches -- recycled into this store's next log: the pages
/// this life has not reached keep that life's headers, which are checked
/// as of their own file's id and fail as this file's, so the store opens
/// with every commit it acknowledged. No store makes such a spare (every
/// spare is older than the life it is recycled into, and names less), so
/// the test builds it, as a liar; a check not tied to the file's life, or
/// a header counted without its check, reads those pages as this file's
/// and refuses an honest store.
#[test]
fn a_spare_from_another_life_names_nothing_in_the_log_it_becomes() {
    let liar_dir = scratch("dur-liar-source");
    let mut liar_store = Db::create(
        &liar_dir,
        Options {
            sync: SyncPolicy::Always,
            seal_bytes: 1 << 30,
            ..base()
        },
    )
    .unwrap();
    for i in 0..300 {
        put_batch(&mut liar_store, char::from_u32(0x300 + i).unwrap(), 12);
    }
    let liar = std::fs::read(liar_store.wal_durable().0).unwrap();
    drop(liar_store);
    let d = scratch("dur-liar");
    let opts = Options {
        sync: SyncPolicy::Always,
        seal_bytes: 16 << 10,
        recycle_wal: true,
        wal_ahead_bytes: 0,
        ..base()
    };
    drop(Db::create(&d, opts.clone()).unwrap());
    let spare = d.join("spare-00000000");
    assert!(spare.exists(), "premise: the store made its spare");
    assert!(
        liar.len() > 4 * CUT_PAGE && liar.starts_with(b"SUPDBWL\x14"),
        "premise: a paged liar"
    );
    std::fs::write(&spare, &liar).unwrap();
    let mut db = Db::open(&d, opts.clone()).unwrap();
    let mut batches = Vec::new();
    let mut i = 0;
    // Until the spare is the live log, and a page into it.
    while !(db.wal_durable().0.ends_with("wal-00000001") && db.wal_durable().2 > CUT_PAGE as u64) {
        let b = (char::from_u32(0x400 + i).unwrap(), 5);
        put_batch(&mut db, b.0, b.1);
        batches.push(b);
        i += 1;
        assert!(i < 2000, "premise: a rotation took the spare");
    }
    let live = std::fs::read(db.wal_durable().0).unwrap();
    assert!(
        live.len() >= liar.len().min(16 << 10),
        "premise: the recycled log kept the liar's pages"
    );
    let crash = scratch("dur-liar-cut");
    copy_live(&db, &d, &crash);
    drop(db);
    let db = Db::open(&crash, opts).expect("a spare's last life names nothing here");
    every_key_of(&db, &batches, "the liar's spare");
    drop(db);
    for p in [&liar_dir, &d, &crash] {
        let _ = std::fs::remove_dir_all(p);
    }
}

// ---------------------------------------------------------------------
// The commit's contract (`Db::commit`): `Err` is none of the batch
// committed and none of it staged, a batch is read by no other handle
// before the sync its commit makes has returned, and `rollback` drops
// what is staged.
// ---------------------------------------------------------------------

/// The contract's stores: every write through the log, so that a test
/// says where it wants a run of ordered ingest.
fn logged() -> Options {
    Options {
        direct_ingest: false,
        ..base()
    }
}

/// Every key the store reads with its values, by a scan of the whole of
/// it: what a batch dropped must leave exactly as it was.
fn whole(r: &Reader) -> BTreeMap<Vec<u8>, Vec<Vec<u8>>> {
    let mut out: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    r.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| out.entry(k.to_vec()).or_default().push(v.to_vec())),
    )
    .unwrap();
    out
}

/// `whole`, and every key of `keys` held to it by a point read and a
/// count: a chain a drop left wrong is a point read's to find where the
/// scan's snapshot was made before it.
fn whole_checked(r: &Reader, keys: &[&[u8]], what: &str) -> BTreeMap<Vec<u8>, Vec<Vec<u8>>> {
    let all = whole(r);
    for k in keys {
        let want = all.get(*k).cloned().unwrap_or_default();
        assert_eq!(
            read_vec(r, k),
            want,
            "{what}: {:?} by a point read",
            show(k)
        );
        assert_eq!(
            r.count(k).unwrap(),
            want.len() as u64,
            "{what}: {:?} by its count",
            show(k)
        );
    }
    all
}

fn show(k: &[u8]) -> String {
    String::from_utf8_lossy(&k[..k.len().min(24)]).into_owned()
}

/// A table of every shape a chain takes, committed: a key appended to
/// once and several times, a put, a put over appends, a delete, an append
/// after a delete, a put after a put, the empty value and the empty key.
/// The keys it wrote.
fn committed_shapes(db: &mut Db) -> Vec<&'static [u8]> {
    db.append(b"one", b"1");
    db.append(b"many", b"a");
    db.append(b"many", b"b");
    db.put(b"put", b"p0");
    db.append(b"put-over", b"x");
    db.append(b"gone", b"g");
    db.append(b"back", b"old");
    db.commit().unwrap();
    db.append(b"many", b"c");
    db.put(b"put-over", b"p1");
    db.delete(b"gone");
    db.delete(b"back");
    db.append(b"back", b"new");
    db.put(b"put", b"p1");
    db.put(b"put", b"p2");
    db.append(b"empty-value", b"");
    db.append(b"", b"empty-key");
    db.commit().unwrap();
    vec![
        b"one",
        b"many",
        b"put",
        b"put-over",
        b"gone",
        b"back",
        b"empty-value",
        b"",
    ]
}

/// A batch over `committed_shapes`' keys and new ones, staged and not
/// committed: an append to a key the table holds and to one it does not,
/// a put over each kind, a delete of each kind. The new keys it names.
fn staged_shapes(db: &mut Db) -> Vec<&'static [u8]> {
    db.append(b"one", b"staged");
    db.append(b"many", b"staged");
    db.put(b"put", b"staged");
    db.delete(b"put-over");
    db.append(b"gone", b"staged");
    db.delete(b"back");
    db.put(b"", b"staged");
    db.append(b"new-append", b"staged");
    db.append(b"new-append", b"staged-2");
    db.put(b"new-put", b"staged");
    db.delete(b"new-delete");
    vec![b"new-append", b"new-put", b"new-delete"]
}

/// The store reopened from `at` holds exactly `want`.
fn reopens_as(at: &Path, opts: &Options, want: &BTreeMap<Vec<u8>, Vec<Vec<u8>>>, what: &str) {
    let db = Db::open(at, opts.clone()).unwrap_or_else(|e| panic!("{what}: opens: {e}"));
    assert_eq!(&whole(&db), want, "{what}: the store reopened");
    drop(db);
}

/// A commit whose log write the device refuses commits nothing and leaves
/// nothing staged: the batch reads back through no handle and not through
/// the writer, the next commit carries none of it, and neither a kill's
/// copy nor the closed store holds it. The batch stayed staged once, and
/// the next commit, of another key, committed it.
fn a_failed_log_write_drops_its_batch(tag: &str, opts: Options, after: usize) {
    let d = scratch(&format!("dur-contract-write-{tag}"));
    let crash = scratch(&format!("dur-contract-write-{tag}-crash"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut keys = committed_shapes(&mut db);
    let h = db.reader().unwrap();
    let before = whole_checked(&db, &keys, tag);
    assert_eq!(
        whole(&h),
        before,
        "{tag}: premise, a handle reads the commits"
    );
    let dropped = db.seal_waits().batches_dropped;
    keys.extend(staged_shapes(&mut db));
    db.fail_next_wal_write(after);
    let e = db
        .commit()
        .expect_err("the injected write failure is the commit's answer");
    assert!(
        e.to_string().contains("the log's write failed"),
        "{tag}: the commit's answer is the write's: {e}"
    );
    assert_eq!(
        db.seal_waits().batches_dropped,
        dropped + 1,
        "{tag}: the batch was dropped out of the table"
    );
    assert_eq!(
        whole_checked(&db, &keys, &format!("{tag}, the writer after the failure")),
        before,
        "{tag}: the writer reads none of the failed batch"
    );
    assert_eq!(
        whole_checked(&h, &keys, &format!("{tag}, a handle after the failure")),
        before,
        "{tag}: a handle reads none of the failed batch"
    );
    // The next commit, of a key of its own, carries nothing else.
    db.append(b"unrelated", b"y");
    db.commit().unwrap();
    keys.push(b"unrelated");
    let mut want = before.clone();
    want.insert(b"unrelated".to_vec(), vec![b"y".to_vec()]);
    for (r, who) in [(&*db, "the writer"), (&h, "a handle")] {
        assert_eq!(
            whole_checked(r, &keys, &format!("{tag}, {who} after the next commit")),
            want,
            "{tag}: the next commit carried only its own batch, through {who}"
        );
    }
    // And a batch over the same keys commits whole after it.
    staged_shapes(&mut db);
    db.commit().unwrap();
    let after_all = whole_checked(&db, &keys, &format!("{tag}, the batch staged again"));
    assert_eq!(read_vec(&db, b"new-put"), vec![b"staged".to_vec()], "{tag}");
    assert_eq!(
        whole(&h),
        after_all,
        "{tag}: a handle reads the batch staged again"
    );
    drop(h);
    copy_live(&db, &d, &crash);
    drop(db);
    reopens_as(&crash, &opts, &after_all, &format!("{tag}, a kill's copy"));
    reopens_as(&d, &opts, &after_all, &format!("{tag}, the closed store"));
    for p in [&d, &crash] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn a_commit_whose_log_write_fails_commits_nothing_and_stages_nothing() {
    a_failed_log_write_drops_its_batch("whole", logged(), 0);
    a_failed_log_write_drops_its_batch("short", logged(), 5);
    a_failed_log_write_drops_its_batch(
        "everyn",
        Options {
            sync: SyncPolicy::EveryN(4),
            ..logged()
        },
        0,
    );
    a_failed_log_write_drops_its_batch(
        "inline",
        Options {
            upkeep: supdb::Upkeep::Inline,
            publish_in_background: false,
            ..logged()
        },
        7,
    );
}

/// The shape as it was found: a failed batch of one key, and the next
/// commit of another key. The failed batch's key is in the store neither
/// live nor after a crash.
#[test]
fn the_commit_after_a_failed_one_does_not_carry_its_batch() {
    let d = scratch("dur-contract-carried");
    let crash = scratch("dur-contract-carried-crash");
    let opts = logged();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.append(b"zz-first", b"1");
    db.commit().unwrap();
    db.append(b"aa-from-failed-batch", b"x");
    db.fail_next_wal_write(0);
    db.commit().expect_err("the injected failure");
    db.append(b"bb-unrelated", b"y");
    db.commit().unwrap();
    assert_eq!(db.count(b"aa-from-failed-batch").unwrap(), 0, "live");
    copy_live(&db, &d, &crash);
    drop(db);
    for at in [&crash, &d] {
        let db = Db::open(at, opts.clone()).unwrap();
        assert_eq!(
            db.count(b"aa-from-failed-batch").unwrap(),
            0,
            "the failed batch's key after the reopen of {}",
            at.display()
        );
        assert_eq!(db.count(b"bb-unrelated").unwrap(), 1);
        assert_eq!(db.count(b"zz-first").unwrap(), 1);
        drop(db);
    }
    for p in [&d, &crash] {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// A batch with a write the store refuses for its size commits nothing:
/// the commit answers the refusal, none of the batch's other writes is
/// committed by it or by the commit after, and none is in a reopened
/// store. The other writes were committed by the next commit once, which
/// the caller made with nothing staged.
fn a_refused_write_fails_its_whole_batch(tag: &str, opts: Options, refuse: impl Fn(&mut Db)) {
    let d = scratch(&format!("dur-contract-refused-{tag}"));
    let crash = scratch(&format!("dur-contract-refused-{tag}-crash"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut keys = committed_shapes(&mut db);
    let before = whole_checked(&db, &keys, tag);
    db.append(b"a1", b"x");
    keys.extend(staged_shapes(&mut db));
    refuse(&mut db);
    db.append(b"a3", b"x");
    keys.extend([&b"a1"[..], b"a3"]);
    let e = db.commit().expect_err("a refused write fails its commit");
    assert_eq!(
        e.kind(),
        supdb::ErrorKind::Refused,
        "{tag}: the refusal is the answer: {e}"
    );
    assert_eq!(
        whole_checked(&db, &keys, &format!("{tag}, after the refusal")),
        before,
        "{tag}: none of the refused batch is read"
    );
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: a commit of nothing after the refusal: {e}"));
    assert_eq!(
        whole_checked(&db, &keys, &format!("{tag}, after a commit of nothing")),
        before,
        "{tag}: the commit after the refusal carried nothing"
    );
    let h = db.reader().unwrap();
    assert_eq!(whole(&h), before, "{tag}: nor does a handle read any of it");
    drop(h);
    copy_live(&db, &d, &crash);
    drop(db);
    reopens_as(&crash, &opts, &before, &format!("{tag}, a kill's copy"));
    reopens_as(&d, &opts, &before, &format!("{tag}, the closed store"));
    for p in [&d, &crash] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn a_batch_with_a_refused_write_commits_nothing() {
    let long = vec![b'k'; 70_000];
    for (tag, opts) in [("logged", logged()), ("default", base())] {
        let k = long.clone();
        a_refused_write_fails_its_whole_batch(&format!("{tag}-append"), opts.clone(), move |db| {
            db.append(&k, b"x")
        });
        let k = long.clone();
        a_refused_write_fails_its_whole_batch(&format!("{tag}-put"), opts.clone(), move |db| {
            db.put(&k, b"x")
        });
        let k = long.clone();
        a_refused_write_fails_its_whole_batch(&format!("{tag}-delete"), opts.clone(), move |db| {
            db.delete(&k)
        });
        let k = long.clone();
        a_refused_write_fails_its_whole_batch(
            &format!("{tag}-append-batch"),
            opts.clone(),
            move |db| db.append_batch(&[(b"in-batch", b"x"), (&k, b"x")]),
        );
        let k = long.clone();
        a_refused_write_fails_its_whole_batch(&format!("{tag}-put-batch"), opts, move |db| {
            db.put_batch(&[(b"in-batch", b"x"), (&k, b"x")])
        });
    }
}

/// Under a policy that syncs at the commit, a handle reads nothing of a
/// batch whose sync failed, and neither does the writer: the mark follows
/// the barrier. The failure is kept, every commit after it answers it,
/// and the reopened store holds what the device kept, which here is
/// nothing of the batch. The batch was marked before its sync once, and a
/// handle read a key no device held.
fn a_failed_sync_shows_no_handle_its_batch(tag: &str, opts: Options, commits_before: usize) {
    let d = scratch(&format!("dur-contract-sync-{tag}"));
    let crash = scratch(&format!("dur-contract-sync-{tag}-crash"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut keys = committed_shapes(&mut db);
    // Everything so far behind a sync: what the device keeps once the
    // failed sync has lost what no sync covered (`Db::fail_next_wal_sync`).
    db.sync().unwrap();
    let synced = whole_checked(&db, &keys, tag);
    // And the commits the policy leaves unsynced before the one that is
    // due, which the failed sync was to cover with its own.
    let (_, was_synced, _) = db.wal_durable();
    for i in 0..commits_before {
        db.append(b"filler", format!("{i}").as_bytes());
        db.commit().unwrap();
    }
    keys.push(b"filler");
    assert_eq!(
        db.wal_durable().1,
        was_synced,
        "{tag}: premise, the commits before the due one synced nothing"
    );
    let before = whole_checked(&db, &keys, tag);
    let rd = db.reader().unwrap();
    let dirty = db.reader().unwrap();
    dirty.set_isolation(supdb::Isolation::Dirty);
    db.fail_next_wal_sync();
    keys.extend(staged_shapes(&mut db));
    db.append(b"never-durable", b"x");
    keys.push(b"never-durable");
    let e = db.commit().expect_err("the injected sync failure");
    assert_eq!(e.kind(), supdb::ErrorKind::Kept, "{tag}: kept: {e}");
    assert_eq!(
        e.as_io().kind(),
        std::io::ErrorKind::StorageFull,
        "{tag}: the commit's answer is the sync's: {e}"
    );
    assert_eq!(
        rd.count(b"never-durable").unwrap(),
        0,
        "{tag}: a handle reads a batch whose sync failed"
    );
    for (r, who) in [
        (&rd, "a handle"),
        (&dirty, "a dirty handle"),
        (&*db, "the writer"),
    ] {
        assert_eq!(
            whole_checked(r, &keys, &format!("{tag}, {who} after the failed sync")),
            before,
            "{tag}: {who} reads none of the batch"
        );
    }
    // Kept: nothing is committed after it.
    db.append(b"after", b"y");
    let e2 = db.commit().expect_err("a commit after a failed sync");
    assert_eq!(e2.kind(), supdb::ErrorKind::Kept, "{tag}: {e2}");
    assert_eq!(
        e2.as_io().kind(),
        std::io::ErrorKind::StorageFull,
        "{tag}: {e2}"
    );
    assert_eq!(
        rd.count(b"after").unwrap(),
        0,
        "{tag}: nor is the batch after it read"
    );
    assert_eq!(db.count(b"after").unwrap(), 0, "{tag}: nor staged");
    drop(rd);
    drop(dirty);
    copy_live(&db, &d, &crash);
    drop(db);
    reopens_as(&crash, &opts, &synced, &format!("{tag}, a kill's copy"));
    for p in [&d, &crash] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn a_handle_reads_no_batch_before_its_commits_sync_returned() {
    a_failed_sync_shows_no_handle_its_batch("always", logged(), 0);
    // The third commit of every four is the one that syncs: the batch
    // that fails is the due one.
    a_failed_sync_shows_no_handle_its_batch(
        "everyn-due",
        Options {
            sync: SyncPolicy::EveryN(4),
            ..logged()
        },
        3,
    );
    a_failed_sync_shows_no_handle_its_batch(
        "inline",
        Options {
            upkeep: supdb::Upkeep::Inline,
            publish_in_background: false,
            ..logged()
        },
        0,
    );
}

/// The same of the calls that commit what is staged on their way: a
/// `sync`, a `flush` and a `seal` whose log sync fails leave no handle
/// reading the batch they were to commit.
#[test]
fn a_sync_a_flush_and_a_seal_show_no_handle_a_batch_whose_sync_failed() {
    for (tag, call) in [
        ("sync", (|db| db.sync()) as fn(&mut Db) -> supdb::Result<()>),
        ("flush", |db| db.flush()),
        ("seal", |db| db.seal()),
    ] {
        let d = scratch(&format!("dur-contract-staged-sync-{tag}"));
        let mut db = Db::create(&d, logged()).unwrap();
        let keys = committed_shapes(&mut db);
        let before = whole_checked(&db, &keys, tag);
        let rd = db.reader().unwrap();
        db.fail_next_wal_sync();
        db.append(b"never-durable", b"x");
        call(&mut db).expect_err("the injected sync failure");
        assert_eq!(rd.count(b"never-durable").unwrap(), 0, "{tag}: a handle");
        assert_eq!(whole(&rd), before, "{tag}: a handle");
        assert_eq!(whole(&db), before, "{tag}: the writer");
        drop(rd);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// An ordered run's commit under a policy that syncs: a handle reads
/// nothing of a batch whose sync of the run's file failed. The run's
/// table was marked before the sync.
#[test]
fn a_handle_reads_no_batch_of_a_run_before_its_sync_returned() {
    let d = scratch("dur-contract-run-sync");
    let opts = base();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for i in 0..8u32 {
        db.append(format!("run-{i:04}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    assert!(
        db.run_attends().is_some(),
        "premise: a run of ordered ingest"
    );
    let rd = db.reader().unwrap();
    let before = whole(&rd);
    assert_eq!(before.len(), 8, "premise");
    db.fail_next_run_sync();
    for i in 8..16u32 {
        db.append(format!("run-{i:04}").as_bytes(), b"v");
    }
    db.commit()
        .expect_err("the injected sync failure of the run's file");
    assert_eq!(
        whole(&rd),
        before,
        "a handle reads a batch of the run whose sync failed"
    );
    db.append(b"run-9999", b"v");
    db.commit().expect_err("kept: no commit after it");
    assert_eq!(whole(&rd), before, "nor the batch after it");
    drop(rd);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// `rollback` drops what is staged and nothing else, whatever shapes the
/// batch and the table under it hold: the store reads as its last commit
/// left it, through the writer and through handles under each isolation,
/// the next commit carries nothing of the dropped batch, and a reopened
/// store holds none of it.
fn a_rollback_drops_what_is_staged(tag: &str, opts: Options) {
    let d = scratch(&format!("dur-contract-rollback-{tag}"));
    let crash = scratch(&format!("dur-contract-rollback-{tag}-crash"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Nothing staged, nothing committed: nothing to drop.
    db.rollback().unwrap();
    let mut keys = committed_shapes(&mut db);
    let before = whole_checked(&db, &keys, tag);
    db.rollback().unwrap();
    assert_eq!(
        db.seal_waits().batches_dropped,
        0,
        "{tag}: a rollback of nothing leaves the table"
    );
    let latest = db.reader().unwrap();
    let snap = db.reader().unwrap();
    snap.snapshot();
    let dirty = db.reader().unwrap();
    dirty.set_isolation(supdb::Isolation::Dirty);
    for round in 0..3 {
        keys.extend(staged_shapes(&mut db));
        assert_ne!(
            whole(&db),
            before,
            "{tag}: premise, the writer reads its batch"
        );
        assert_ne!(
            whole(&dirty),
            before,
            "{tag}: premise, a dirty handle reads it"
        );
        assert_eq!(whole(&latest), before, "{tag}: premise, a handle does not");
        db.rollback().unwrap();
        assert_eq!(
            db.seal_waits().batches_dropped,
            round + 1,
            "{tag}: the batch was dropped out of the table"
        );
        for (r, who) in [
            (&*db, "the writer"),
            (&latest, "a handle"),
            (&snap, "a snapshot"),
            (&dirty, "a dirty handle"),
        ] {
            assert_eq!(
                whole_checked(r, &keys, &format!("{tag}, {who}, round {round}")),
                before,
                "{tag}: {who} reads the last commit after the rollback, round {round}"
            );
        }
    }
    // The next commit carries only what was staged after the rollback.
    db.append(b"after-rollback", b"y");
    db.commit().unwrap();
    keys.push(b"after-rollback");
    let mut want = before.clone();
    want.insert(b"after-rollback".to_vec(), vec![b"y".to_vec()]);
    assert_eq!(
        whole_checked(&db, &keys, tag),
        want,
        "{tag}: the next commit"
    );
    assert_eq!(
        whole(&latest),
        want,
        "{tag}: a handle after the next commit"
    );
    assert_eq!(whole(&snap), before, "{tag}: the snapshot stands");
    drop((latest, snap, dirty));
    // What a kill keeps under a log that holds its commits.
    db.sync().unwrap();
    copy_live(&db, &d, &crash);
    drop(db);
    reopens_as(&crash, &opts, &want, &format!("{tag}, a kill's copy"));
    reopens_as(&d, &opts, &want, &format!("{tag}, the closed store"));
    for p in [&d, &crash] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn a_rollback_drops_the_staged_batch_and_nothing_else() {
    a_rollback_drops_what_is_staged("logged", logged());
    a_rollback_drops_what_is_staged("default", base());
    a_rollback_drops_what_is_staged(
        "everyn",
        Options {
            sync: SyncPolicy::EveryN(8),
            ..logged()
        },
    );
    a_rollback_drops_what_is_staged(
        "held",
        Options {
            sync: SyncPolicy::Explicit,
            ..logged()
        },
    );
    a_rollback_drops_what_is_staged(
        "inline",
        Options {
            upkeep: supdb::Upkeep::Inline,
            publish_in_background: false,
            ..logged()
        },
    );
}

/// A rollback forgets a write the dropped batch was refused: the commit
/// after it answers `Ok` and commits what was staged after the rollback.
#[test]
fn a_rollback_forgets_the_refusal_of_a_write_it_drops() {
    let d = scratch("dur-contract-rollback-refusal");
    let mut db = Db::create(&d, logged()).unwrap();
    db.append(b"a1", b"x");
    db.append(&vec![b'k'; 70_000], b"x");
    db.rollback().unwrap();
    db.append(b"a2", b"y");
    db.commit()
        .expect("the refusal went with the batch it was of");
    assert_eq!(db.count(b"a1").unwrap(), 0);
    assert_eq!(db.count(b"a2").unwrap(), 1);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A pass of the upkeep thread that fails fails no commit: what it files
/// are copies of what the store holds, so every commit beside it is taken,
/// and every batch stands when the store is opened again.
#[test]
fn a_failed_pass_of_the_upkeep_thread_fails_no_commit() {
    let d = scratch("dur-contract-upkeep-pass");
    let opts = Options {
        upkeep: supdb::Upkeep::Background(1),
        ..logged()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let key = |i: u32| format!("up-{i:04}").into_bytes();
    db.put(&key(0), b"v");
    db.commit().unwrap();
    assert!(
        db.fail_next_upkeep_pass(),
        "premise: a thread keeps the upkeep"
    );
    // Commits, each lending a pass, until one has failed, and some after.
    let mut i = 0u32;
    let mut one_more = |db: &mut Db| {
        i += 1;
        db.put(&key(i), b"v");
        db.commit().expect("a commit beside the pass that failed");
        i
    };
    wait_for("the pass that fails", || {
        one_more(&mut db);
        db.forms_not_made() > 0
    });
    let mut last = 0;
    for _ in 0..20 {
        last = one_more(&mut db);
    }
    db.sync().expect("and a sync");
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    for i in 0..=last {
        assert_eq!(read_vec(&db, &key(i)), vec![b"v".to_vec()], "{i}");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A rollback takes its batch out of the live table where it lies: no table
/// is made again, however much the table holds committed, and every reader,
/// whatever it had read of the table before, reads the last commit. The
/// batch's keys are written again after it, sealed, merged and reopened,
/// and one no commit ever wrote is in no source.
fn a_rollback_costs_its_batch(tag: &str, opts: Options) {
    let d = scratch(&format!("dur-contract-rollback-where-{tag}"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Older sources under the table: two of the batch's new keys are in a
    // segment, one with a value and one ended.
    db.append(b"new-append", b"sealed");
    db.append(b"new-delete", b"sealed");
    db.append(b"new-put", b"sealed");
    db.delete(b"new-put");
    db.commit().unwrap();
    db.seal().unwrap();
    let mut keys = committed_shapes(&mut db);
    for i in 0..3000u32 {
        db.append(format!("bulk-{:04}", i * 7 % 3000).as_bytes(), b"value");
    }
    db.commit().unwrap();
    let latest = db.reader().unwrap();
    let snap = db.reader().unwrap();
    snap.snapshot();
    let dirty = db.reader().unwrap();
    dirty.set_isolation(supdb::Isolation::Dirty);
    let before = whole_checked(&db, &keys, tag);
    let remade = db.seal_waits().tables_remade;
    let new: [&[u8]; 3] = [b"never-a", b"never-b", b"zz-never"];
    for round in 0..6u64 {
        // The batch read, or not, before it is dropped: by the writer's own
        // forms, by a dirty handle's, by both and by none.
        keys.extend(staged_shapes(&mut db));
        for k in new {
            db.append(k, b"staged");
        }
        keys.extend(new);
        if round & 1 != 0 {
            assert_ne!(whole(&db), before, "{tag}: premise, the writer reads it");
        }
        if round & 2 != 0 {
            assert_ne!(whole(&dirty), before, "{tag}: premise, a dirty handle too");
        }
        db.rollback().unwrap();
        for (r, who) in [
            (&*db, "the writer"),
            (&latest, "a handle"),
            (&snap, "a snapshot"),
            (&dirty, "a dirty handle"),
        ] {
            assert_eq!(
                whole_checked(r, &keys, &format!("{tag}, {who}, round {round}")),
                before,
                "{tag}: {who} reads the last commit, round {round}"
            );
        }
    }
    assert_eq!(
        db.seal_waits().tables_remade,
        remade,
        "{tag}: no table made again for a batch of a few keys"
    );
    assert_eq!(
        db.seal_waits().batches_dropped,
        6,
        "{tag}: dropped each time"
    );
    // Written again: a key a dropped batch brought, over what it left.
    let mut want = before.clone();
    db.append(b"never-a", b"at last");
    db.append(b"new-append", b"again");
    db.append(b"many", b"d");
    db.commit().unwrap();
    want.insert(b"never-a".to_vec(), vec![b"at last".to_vec()]);
    want.entry(b"new-append".to_vec())
        .or_default()
        .push(b"again".to_vec());
    want.get_mut(&b"many"[..]).unwrap().push(b"d".to_vec());
    for (r, who) in [(&*db, "the writer"), (&latest, "a handle")] {
        assert_eq!(whole_checked(r, &keys, tag), want, "{tag}: {who} after");
    }
    // Frozen, sealed and merged: each source counts what it holds.
    db.seal().unwrap();
    assert_eq!(whole_checked(&latest, &keys, tag), want, "{tag}: sealed");
    db.flush().unwrap();
    assert_eq!(whole_checked(&db, &keys, tag), want, "{tag}: flushed");
    assert_eq!(whole(&snap), before, "{tag}: the snapshot stands");
    drop((latest, snap, dirty, db));
    reopens_as(&d, &opts, &want, tag);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_rollback_takes_its_batch_out_where_it_lies() {
    a_rollback_costs_its_batch("logged", logged());
    a_rollback_costs_its_batch("default", base());
    a_rollback_costs_its_batch(
        "inline",
        Options {
            upkeep: supdb::Upkeep::Inline,
            publish_in_background: false,
            ..logged()
        },
    );
}

/// The forms that took a dropped batch's values are corrected and kept: over
/// a partition whose blocks the writer's scans and a dirty handle's have
/// built with the batch in them, each scan after the rollback is the last
/// commit's, and a key of the batch written again is read as written.
#[test]
fn a_rollback_corrects_the_forms_that_took_its_batch() {
    for (tag, upkeep) in [
        ("inline", supdb::Upkeep::Inline),
        ("background", base().upkeep),
    ] {
        let d = scratch(&format!("dur-contract-rollback-forms-{tag}"));
        let opts = Options { upkeep, ..logged() };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in 0..4000u32 {
            db.append(format!("p-{:05}", i * 2).as_bytes(), b"sealed");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        // Waited for: a flush can answer before its partition is there, and
        // a scan until then has no blocks to build.
        assert_eq!(db.levels(), (1, 0), "{tag}: premise, a partition");
        for i in 0..500u32 {
            db.append(format!("p-{:05}", i * 16).as_bytes(), b"live");
        }
        db.commit().unwrap();
        let latest = db.reader().unwrap();
        let dirty = db.reader().unwrap();
        dirty.set_isolation(supdb::Isolation::Dirty);
        let near = |r: &Reader, i: u32| {
            let mut out: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
            r.scan(
                format!("p-{:05}", i * 2).as_bytes(),
                12,
                kv(&mut |k, v| out.entry(k.to_vec()).or_default().push(v.to_vec())),
            )
            .unwrap();
            out
        };
        // The blocks built and read from, before any batch.
        let mut want = whole(&db);
        for _ in 0..4 {
            for i in 0..200 {
                for r in [&*db, &latest, &dirty] {
                    near(r, i * 20);
                }
            }
        }
        let built = db.blocks_built().0;
        assert!(built > 0, "{tag}: premise, blocks are built");
        for round in 0..12u32 {
            let i = 40 + round * 300;
            let key = |j: u32| format!("p-{:05}", i * 2 + j);
            // An append, a put, a delete and a key of no source, side by
            // side in one block.
            db.append(key(2).as_bytes(), b"staged");
            db.put(key(4).as_bytes(), b"staged");
            db.delete(key(6).as_bytes());
            db.append(key(7).as_bytes(), b"staged");
            let held = |r: &Reader| {
                let got = near(r, i);
                got.contains_key(key(7).as_bytes()) && !got.contains_key(key(6).as_bytes())
            };
            for _ in 0..3 {
                assert!(held(&db) && held(&dirty), "{tag}: premise, scans take it");
                assert!(!held(&latest), "{tag}: premise, and a handle's do not");
            }
            db.rollback().unwrap();
            // Every other round a key of the batch is then written.
            if round & 1 == 1 {
                db.append(key(7).as_bytes(), b"kept");
                db.commit().unwrap();
                want.insert(key(7).into_bytes(), vec![b"kept".to_vec()]);
            }
            let there: BTreeMap<_, _> = want
                .range(format!("p-{:05}", i * 2).into_bytes()..)
                .take(12)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (r, who) in [(&*db, "writer"), (&latest, "handle"), (&dirty, "dirty")] {
                for _ in 0..3 {
                    // By the keys both hold: a scan's limit counts values.
                    for (k, v) in near(r, i) {
                        assert_eq!(
                            Some(&v),
                            there.get(&k),
                            "{tag}, round {round}, {who}: {:?}",
                            show(&k)
                        );
                    }
                }
            }
        }
        assert_eq!(db.seal_waits().tables_remade, 0, "{tag}: the table stands");
        for r in [&*db, &latest, &dirty] {
            assert_eq!(whole(r), want, "{tag}: whole");
        }
        drop((latest, dirty, db));
        reopens_as(&d, &opts, &want, tag);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A key only a dropped batch wrote, over an older source that holds it
/// ended or over none, is held by nothing: each way of reading it answers
/// so, a condition of no value holds over it and one of the dropped value
/// does not, and a transaction reads and writes it as any key.
#[test]
fn a_key_a_dropped_batch_brought_is_as_it_was_to_every_call() {
    let d = scratch("dur-contract-rollback-key");
    let mut db = Db::create(&d, logged()).unwrap();
    for i in 0..2000u32 {
        db.append(format!("m-{i:04}").as_bytes(), b"v");
    }
    db.append(b"k-ended", b"old");
    db.commit().unwrap();
    db.flush().unwrap();
    // The table over them with something of its own, so that what the
    // batches leave is less than what it holds.
    db.delete(b"k-ended");
    db.commit().unwrap();
    db.seal().unwrap();
    db.append(b"live", &[b'l'; 4000]);
    db.commit().unwrap();
    let h = db.reader().unwrap();
    for key in [&b"k-ended"[..], b"k-nowhere"] {
        let none = |r: &Reader, what: &str| {
            assert_eq!(read_vec(r, key), Vec::<Vec<u8>>::new(), "{what}");
            assert_eq!(r.count(key).unwrap(), 0, "{what}");
            let mut near = 0;
            r.scan_prefix(b"k-", 9, kv(&mut |_, _| near += 1)).unwrap();
            assert_eq!(near, 0, "{what}: by a scan");
            let mut c = r.cursor(b"k-", 1);
            let first = c.next_value().unwrap().map(|(k, _)| k.to_vec());
            assert_eq!(first, Some(b"live".to_vec()), "{what}: by a cursor");
        };
        for stage in 0..3 {
            match stage {
                0 => db.append(key, b"dropped"),
                1 => db.put(key, b"dropped"),
                _ => db.delete(key),
            }
            db.rollback().unwrap();
            none(&db, "the writer");
            none(&h, "a handle");
        }
        assert!(!db.put_if(key, Some(b"dropped"), b"no").unwrap());
        assert!(!db.delete_if(key, Some(b"dropped")).unwrap());
        assert!(db.put_if(key, None, b"staged").unwrap());
        assert_eq!(read_vec(&db, key), [b"staged".to_vec()]);
        db.rollback().unwrap();
        none(&db, "after a put on condition was dropped");
        let mut t = db.begin();
        assert_eq!(t.count(key).unwrap(), 0);
        t.append(key, b"a");
        t.abort();
        none(&db, "after a transaction given up");
        let mut t = db.begin();
        assert!(t.put_if(key, None, b"b").unwrap());
        t.append(key, b"c");
        t.commit().unwrap();
        let both = vec![b"b".to_vec(), b"c".to_vec()];
        assert_eq!(read_vec(&h, key), both);
        assert_eq!(h.count(key).unwrap(), 2);
        db.delete(key);
        db.commit().unwrap();
        none(&h, "deleted again");
    }
    assert_eq!(
        db.seal_waits().tables_remade,
        0,
        "premise: out where it lay"
    );
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A host that tries and gives up a thousand times between two commits, over
/// a table that holds more than it tries: the table is not made again, its
/// charge is what was staged into it and no more, and the commit after
/// carries its own writes alone.
#[test]
fn a_thousand_rollbacks_between_two_commits_leave_a_table_standing() {
    let d = scratch("dur-contract-rollback-thousand");
    let mut db = Db::create(&d, logged()).unwrap();
    for i in 0..3000u32 {
        db.append(format!("m-{:04}", i * 7 % 3000).as_bytes(), &[b'v'; 100]);
    }
    db.commit().unwrap();
    let h = db.reader().unwrap();
    let mut want = whole(&db);
    let (charged, builds) = (db.live_table_bytes(), db.snapshot_builds());
    for i in 0..1000u32 {
        for j in 0..3 {
            db.put(
                format!("m-{:04}", (i + j * 900) % 3000).as_bytes(),
                b"tried",
            );
        }
        db.rollback().unwrap();
        if i % 50 == 0 {
            assert_eq!(whole(&h), want, "round {i}");
        }
    }
    db.put(b"m-0001", b"done");
    db.commit().unwrap();
    want.insert(b"m-0001".to_vec(), vec![b"done".to_vec()]);
    assert_eq!(db.seal_waits().tables_remade, 0);
    assert_eq!(
        db.live_table_bytes() - charged,
        3000 * (6 + 16 + 6 + 5) + (6 + 16 + 6 + 4),
        "each staged put charged, as a put is"
    );
    assert!(
        db.snapshot_builds() - builds <= 1,
        "no snapshot built from the start for a batch dropped"
    );
    for r in [&*db, &h] {
        assert_eq!(whole(r), want);
    }
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The bytes a store keeps for a reader pinned before they were replaced.
fn kept_for_readers(db: &Db) -> u64 {
    db.memory_census()
        .into_iter()
        .filter(|(k, _)| k.contains("retired") && !k.ends_with("_n"))
        .map(|(_, v)| v)
        .sum()
}

/// A snapshot held beside a writer that commits and rolls back keeps nothing
/// the size of the live table: no table is made again for a batch dropped.
#[test]
fn a_snapshot_held_beside_rollbacks_keeps_no_table() {
    let d = scratch("dur-contract-rollback-held");
    let opts = Options {
        seal_bytes: 256 << 20,
        seal_max_pct: 0,
        ..logged()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let live = 20 << 20;
    for i in 0..live / 1000 {
        db.append(format!("m-{:05}", i * 7 % 20_971).as_bytes(), &[b'v'; 1000]);
    }
    db.commit().unwrap();
    let held = db.reader().unwrap();
    held.snapshot();
    let want = whole(&held);
    let r = db.reader().unwrap();
    let before = kept_for_readers(&db);
    for i in 0..300u32 {
        for j in 0..3 {
            db.put(format!("m-{:05}", i + j * 700).as_bytes(), &[b'c'; 100]);
        }
        db.commit().unwrap();
        for j in 0..3 {
            db.put(format!("m-{:05}", i + j * 700).as_bytes(), &[b'x'; 100]);
        }
        db.rollback().unwrap();
        let mut n = 0;
        r.scan(b"m-00500", 20, kv(&mut |_, _| n += 1)).unwrap();
        assert_eq!(n, 20);
    }
    let kept = kept_for_readers(&db) - before;
    assert!(
        kept < live as u64 / 2,
        "{kept} bytes kept for one snapshot past 300 rollbacks"
    );
    assert_eq!(whole(&held), want, "the snapshot stands");
    drop((held, r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A table made again without a dropped batch keeps the one it replaced for
/// no look of the upkeep's, which has no form to carry over it.
#[test]
fn a_table_made_again_is_kept_for_no_look() {
    let d = scratch("dur-contract-remade-look");
    let mut db = Db::create(&d, base()).unwrap();
    for i in 0..5_000u32 {
        db.append(format!("m-{i:05}").as_bytes(), b"old");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.append(b"k", b"one");
    db.commit().unwrap();
    let want = whole(&db);
    // The commit's upkeep joined: a pass under way pins the table a rollback
    // replaces, and the next is then dropped where it lies.
    db.settle().unwrap();
    let made = db.seal_waits();
    for i in 0..10u32 {
        // More keys than may stand in a hole over the partitions.
        for j in 0..60 {
            db.put(format!("z-{i}-{j}").as_bytes(), &[b'x'; 100]);
        }
        db.put(b"m-00100", b"dropped");
        db.rollback().unwrap();
        assert_eq!(db.stats().replaced_kept, 0, "after {i}");
    }
    let now = db.seal_waits();
    assert_eq!(now.remakes_put_off, made.remakes_put_off, "premise");
    assert!(now.tables_remade > made.tables_remade + 5, "premise");
    db.append(b"l", b"two");
    db.commit().unwrap();
    db.settle().unwrap();
    let mut want = want;
    want.insert(b"l".to_vec(), vec![b"two".to_vec()]);
    assert_eq!(
        whole(&db),
        want,
        "and the forms made after read no dropped write"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Where what dropped batches left outweighs the table, one table is made
/// again and no other while a read in progress keeps the one it replaced,
/// and would keep the next. A snapshot, and a cursor that stands, keep what
/// they were made over and none after: beside one a table is put off by a
/// thread of the store's own alone, for as long as that thread's operation
/// is, and is made while the snapshot or the cursor still stands.
#[test]
fn a_read_in_progress_keeps_one_table_made_again_at_the_most() {
    for (name, opts) in std::iter::once(("clear", base())).chain(cipher_arm()) {
        keeps_one_table_made_again(name, opts);
    }
}

fn keeps_one_table_made_again(name: &str, opts: Options) {
    let d = scratch(&format!("dur-contract-rollback-one-{name}"));
    let mut db = Db::create(&d, opts).unwrap();
    db.append(b"k-2", b"two");
    db.append(b"k-1", b"one");
    db.commit().unwrap();
    let held = db.reader().unwrap();
    let want = whole(&held);
    let dropped = |db: &mut Db, i: u32| {
        db.put(format!("z-{i}").as_bytes(), &[b'x'; 100]);
        db.rollback().unwrap();
    };
    // `lasts`: whether what puts a table off is there to the end.
    let tries = |db: &mut Db, lasts: bool| {
        let from = db.seal_waits();
        for i in 0..100u32 {
            let was = db.seal_waits();
            dropped(db, i);
            if !lasts && db.seal_waits().remakes_put_off > was.remakes_put_off {
                common::wait_for("a table put off to be made", || {
                    dropped(db, i);
                    db.seal_waits().tables_remade > was.tables_remade
                });
            }
        }
        assert_eq!(whole(db), want);
        let now = db.seal_waits();
        (
            now.tables_remade - from.tables_remade,
            now.remakes_put_off - from.remakes_put_off,
        )
    };
    let mut inside = None;
    held.scan(
        b"",
        10,
        kv(&mut |_, _| {
            inside.get_or_insert_with(|| tries(&mut db, true));
        }),
    )
    .unwrap();
    let (made, put_off) = inside.unwrap();
    assert_eq!(made, 1, "{name}: inside a scan");
    assert!(put_off > 10, "each due after it put off: {put_off}");
    let mut cursor = held.cursor(b"", 10);
    let (made, _) = tries(&mut db, false);
    assert!(made > 10, "{name}: while a cursor stands: {made}");
    let mut read = BTreeMap::new();
    while let Some((k, v)) = cursor.next_value().unwrap() {
        read.insert(k.to_vec(), vec![v.to_vec()]);
    }
    assert_eq!(read, want, "by the cursor");
    drop(cursor);
    held.snapshot();
    for when in ["while a snapshot is held", "once it is let go"] {
        let (made, _) = tries(&mut db, false);
        assert!(made > 10, "{when}: {made}");
        assert_eq!(whole(&held), want, "{when}");
        held.release();
    }
    drop(held);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store whose device has failed refuses every commit, and neither
/// a snapshot nor a cursor held beside a writer that goes on keeps anything
/// of the batches refused.
#[test]
fn batches_refused_beside_a_snapshot_or_a_cursor_leave_no_bytes() {
    for snapshot in [true, false] {
        refused_beside(snapshot);
    }
}

fn refused_beside(snapshot: bool) {
    let d = scratch("dur-contract-refused-held");
    let mut db = Db::create(&d, base()).unwrap();
    db.append(b"k-2", b"two");
    db.append(b"k-1", b"one");
    db.commit().unwrap();
    let held = db.reader().unwrap();
    let want = whole(&held);
    let cursor = match snapshot {
        true => {
            held.snapshot();
            None
        }
        false => Some(held.cursor(b"", 10)),
    };
    let charged = |db: &Db| {
        let of = |(k, v): (String, u64)| (k == "mem_charged").then_some(v as usize);
        db.memory_census().into_iter().find_map(of).unwrap()
    };
    let before = charged(&db);
    db.fail_next_wal_sync();
    let batch = 1 << 20;
    let mut most = 0;
    for i in 0..200u32 {
        for j in 0..batch / 1000 {
            db.append(format!("z-{i}-{j}").as_bytes(), &[b'x'; 1000]);
        }
        assert!(db.commit().is_err(), "refused");
        most = most.max(charged(&db));
    }
    assert!(
        most < before + 32 * batch,
        "{most} bytes of tables past {before}, for 200 batches of {batch}, a snapshot: {snapshot}"
    );
    assert_eq!(whole(&held), want);
    drop(cursor);
    assert_eq!(whole(&db), want);
    drop((held, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A table with entries of dropped batches in it, one dropped right before its
/// freeze, seals what was committed beside them and nothing more: no key of a
/// dropped batch, and the log let go. One with nothing else in it is not
/// frozen: no segment of no key.
#[test]
fn a_table_frozen_behind_a_dropped_batch_seals_its_commits_alone() {
    let d = scratch("dur-contract-rollback-freeze");
    let mut db = Db::create(&d, logged()).unwrap();
    db.append(b"0", b"kept");
    db.commit().unwrap();
    db.flush().unwrap();
    // Counted by the thread that landed it, which the flush may return before.
    wait_for("the first table's landing counted", || {
        db.seal_waits().publishes == 1
    });
    // Batches dropped as a read is in progress from before the one table that
    // is made again, so that those after it stay where they lie.
    let held = db.reader().unwrap();
    let drops = |db: &mut Db| {
        let was = db.seal_waits();
        held.scan(
            b"",
            1,
            kv(&mut |_, _| {
                for i in 0..20u32 {
                    for j in 0..5 {
                        db.put(format!("gone-{}", (i + j) % 7).as_bytes(), b"dropped");
                    }
                    db.rollback().unwrap();
                }
            }),
        )
        .unwrap();
        let now = db.seal_waits();
        assert_eq!(now.tables_remade - was.tables_remade, 1, "premise: once");
        assert!(
            now.remakes_put_off > was.remakes_put_off,
            "premise: left in place"
        );
    };
    drops(&mut db);
    assert_eq!(whole(&db).len(), 1);
    // Settled at both ends: a flush need not wait for its last manifest.
    db.settle().unwrap();
    let publishes = db.seal_waits().publishes;
    db.seal().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(db.seal_waits().publishes, publishes, "nothing frozen");
    assert_eq!(db.segments(), 1, "no segment of no key");
    assert_eq!(whole(&db).len(), 1);
    // Committed keys beside the dropped ones, one of them a dropped key, and
    // of more bytes than the drops left, so that the table stands at the
    // batch dropped last.
    drops(&mut db);
    let kept = [b'x'; 4000];
    db.append(b"b", &kept);
    db.append(b"a", &kept);
    db.append(b"gone-3", &kept);
    db.commit().unwrap();
    db.put(b"a", b"dropped");
    db.put(b"gone-9", b"dropped");
    db.delete(b"b");
    let remade = db.seal_waits().tables_remade;
    db.rollback().unwrap();
    assert_eq!(
        db.seal_waits().tables_remade,
        remade,
        "premise: the entries of dropped keys are in the table"
    );
    let want = whole(&db);
    assert_eq!(want.len(), 4);
    db.seal().unwrap();
    assert_eq!(whole(&db), want, "while its seal stands");
    for k in [&b"a"[..], b"b", b"gone-3"] {
        assert_eq!(db.count(k).unwrap(), 1, "counted from its entry");
    }
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.seal_waits().publishes > publishes, "premise: sealed");
    assert_eq!(whole(&db), want, "sealed");
    assert_eq!(whole(&held), want, "through a handle");
    drop(held);
    drop(db);
    reopens_as(&d, &logged(), &want, "reopened");
    let _ = std::fs::remove_dir_all(&d);
}

/// Reads of the staged batch (`Isolation::Dirty`) beside a writer that
/// stages and rolls back answer a key's committed values or what the batch
/// makes of them -- those with the staged one after them, or the staged put
/// alone -- and never fewer than the committed, by every way of reading,
/// over a key the live table holds, one an older source does and one both do.
#[test]
fn a_dirty_read_beside_rollbacks_answers_the_commit_or_the_batch() {
    let d = scratch("dur-contract-rollback-dirty");
    let mut db = Db::create(&d, logged()).unwrap();
    for i in 0..500u32 {
        db.append(format!("m-{i:04}").as_bytes(), b"old");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    for i in 0..500u32 {
        db.append(format!("n-{i:04}").as_bytes(), b"old");
    }
    db.append(b"live", b"old");
    db.commit().unwrap();
    // One key appended to and one put over, each in the table and in the
    // segment: a put's tombstone ends what the older sources hold.
    db.append(b"put", b"old");
    db.append(b"m-0300", b"old2");
    db.commit().unwrap();
    let appended = [&b"live"[..], b"m-0250"];
    let put = [&b"put"[..], b"m-0350", b"m-0300"];
    let h = db.reader().unwrap();
    h.set_isolation(supdb::Isolation::Dirty);
    std::thread::scope(|s| {
        let reads = s.spawn(move || {
            let old = b"old".to_vec();
            let of = |vs: &[&[u8]]| vs.iter().map(|v| v.to_vec()).collect::<Vec<_>>();
            let mut staged = 0;
            for _ in 0..10_000 {
                for k in appended.iter().chain(&put).copied() {
                    let one = match k {
                        b"m-0300" => of(&[&old, b"old2"]),
                        _ => of(&[&old]),
                    };
                    let two = match put.contains(&k) {
                        true => of(&[b"new"]),
                        false => of(&[&old, b"new"]),
                    };
                    let got = read_vec(&h, k);
                    assert!(got == one || got == two, "read_all: {got:?}");
                    staged += (got == two) as u64;
                    let n = h.count(k).unwrap() as usize;
                    assert!(n == one.len() || n == two.len(), "count: {n}");
                    let mut got = Vec::new();
                    h.scan(
                        k,
                        2,
                        kv(&mut |at, v| {
                            if at == k {
                                got.push(v.to_vec());
                            }
                        }),
                    )
                    .unwrap();
                    assert!(got == one || got == two, "scan: {got:?}");
                }
            }
            staged
        });
        while !reads.is_finished() {
            for k in appended {
                db.append(k, b"new");
            }
            for k in put {
                db.put(k, b"new");
            }
            db.rollback().unwrap();
        }
        assert!(reads.join().unwrap() > 0, "premise: a staged value read");
    });
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A dropped batch that did not raise the store's greatest key asks nothing
/// of the segments and the tables about it, whether it goes where it lies or
/// its table is made again, and a run dropped knows what stood before it.
#[test]
fn a_rollback_counts_the_greatest_key_only_where_its_batch_raised_it() {
    let d = scratch("dur-contract-rollback-greatest");
    let mut db = Db::create(&d, logged()).unwrap();
    for i in 0..100u32 {
        db.append(format!("m-{i:04}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let from = db.seal_waits();
    // Over an empty live table, which is made again each time.
    for i in 0..10u32 {
        db.put(format!("m-{i:04}").as_bytes(), b"x");
        db.rollback().unwrap();
    }
    // And over one with more in it than the batches leave.
    db.append(b"live", &[b'l'; 4000]);
    db.commit().unwrap();
    for i in 0..10u32 {
        db.put(format!("a-{i:04}").as_bytes(), b"x");
        db.rollback().unwrap();
    }
    let now = db.seal_waits();
    assert!(now.tables_remade > from.tables_remade, "premise");
    assert!(
        now.batches_dropped - from.batches_dropped > now.tables_remade - from.tables_remade,
        "premise"
    );
    assert_eq!(now.max_key_counts, from.max_key_counts);
    db.close().unwrap();

    // Runs of ordered ingest, dropped whole and in part.
    let mut db = Db::open(&d, base()).unwrap();
    let from = db.seal_waits().max_key_counts;
    for i in 0..10u32 {
        db.append(format!("z-{i:04}").as_bytes(), b"dropped");
        db.append(format!("z-{:04}", i + 50).as_bytes(), b"dropped");
        db.rollback().unwrap();
        db.append(format!("z-{i:04}").as_bytes(), b"kept");
        db.commit().unwrap();
        assert!(
            db.run_attends().is_some(),
            "round {i}: a run opens at the key"
        );
        db.append(format!("z-{:04}", i + 60).as_bytes(), b"dropped");
        db.rollback().unwrap();
    }
    assert_eq!(db.seal_waits().max_key_counts, from);
    assert_eq!(whole(&db).len(), 111);

    // What a run cut leaves is its last commit's key, over which alone the
    // next one opens: a key below it goes the hashed way.
    db.append(b"zz-10", b"kept");
    db.append(b"zz-20", b"kept");
    db.commit().unwrap();
    db.append(b"zz-30", b"dropped");
    db.rollback().unwrap();
    db.append(b"zz-15", b"kept");
    db.commit().unwrap();
    assert!(
        db.run_attends().is_none(),
        "a run under a key the store holds"
    );
    db.flush().unwrap();
    // And a batch that raised it from a hashed table, made again, is no bar
    // to a run of keys it named.
    db.put(b"a-first", b"dropped");
    db.append(b"zz-90", b"dropped");
    let made = db.seal_waits().tables_remade;
    db.rollback().unwrap();
    assert_eq!(db.seal_waits().tables_remade, made + 1, "premise");
    db.append(b"zz-50", b"kept");
    db.commit().unwrap();
    assert!(
        db.run_attends().is_some(),
        "a run at a key above the store's"
    );
    db.close().unwrap();

    // A run dropped whole leaves what stood before it: over one partition,
    // where a run may open at any key above the greatest.
    let _ = std::fs::remove_dir_all(&d);
    let mut db = Db::create(&d, base()).unwrap();
    db.append(b"b", b"kept");
    db.append(b"m", b"kept");
    db.commit().unwrap();
    db.flush().unwrap();
    db.append(b"z", b"dropped");
    db.rollback().unwrap();
    db.append(b"f", b"kept");
    db.commit().unwrap();
    assert!(
        db.run_attends().is_none(),
        "a run under a key the store holds"
    );
    assert_eq!(whole(&db).len(), 3);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A table whose every batch was dropped where it lay holds nothing: the next
/// keys in order open a run as over an empty one, the dropped batch's own keys
/// and those between it and the store's greatest among them. The forms and the
/// snapshot the writer made over the dropped entries are not the run's, a
/// cursor from before reads what it began over, and a sync or a flush of such
/// a table starts no seal.
#[test]
fn a_table_of_dropped_batches_alone_takes_a_run_and_no_seal() {
    for upkeep in [supdb::Upkeep::Inline, supdb::Upkeep::Background(1)] {
        let d = scratch(&format!("dur-contract-bare-{upkeep:?}").replace(['(', ')'], ""));
        let opts = Options {
            seal_bytes: 16 << 20,
            seal_max_pct: 0,
            direct_ingest: true,
            adaptive_shape: true,
            upkeep,
            ..logged()
        };
        let mut db = Db::create(&d, opts).unwrap();
        for i in 0..5_000u32 {
            db.append(format!("m-{i:05}").as_bytes(), b"kept");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        assert!(db.levels().0 > 0, "premise: partitions, {:?}", db.levels());
        let (r, o) = (db.reader().unwrap(), db.reader().unwrap());
        let mut want = whole(&db);
        let remade = db.seal_waits().tables_remade;
        // Keys within the partitions and above them, read by the writer and
        // by a handle before they are dropped and after.
        let drop_one = |db: &mut Db, n: usize, round: u32| {
            for i in 0..4 {
                db.append(format!("m-{:05}-x", round * 100 + i).as_bytes(), b"gone");
                db.append(format!("n-{i}").as_bytes(), b"gone");
            }
            assert!(!db.live_ordered(), "premise: a batch of the hashed table");
            assert_eq!(whole(db).len(), n + 8);
            db.rollback().unwrap();
        };
        for round in 0..3u32 {
            drop_one(&mut db, want.len(), round);
            assert_eq!(whole(&db), want, "round {round}");
            assert_eq!(
                db.seal_waits().tables_remade,
                remade,
                "premise: dropped where it lay"
            );
            // The same batch once more, its keys' entries in the table by now.
            if round == 2 {
                drop_one(&mut db, want.len(), round);
            }
            // Nothing to seal in it: a sync leaves it, and a drain replaces
            // it with an empty one, which the run of one round opens over.
            let before = db.seal_waits().publishes;
            db.sync().unwrap();
            db.settle().unwrap();
            assert!(db.live_table_bytes() > 0, "premise: the table stands");
            if round == 1 {
                db.flush().unwrap();
                db.settle().unwrap();
            }
            assert_eq!(db.seal_waits().publishes, before, "a seal of nothing");
            // Of the writer's forms: a handle's go at each new table, which
            // is their one refusal to be carried (`rebase_refusals`).
            let forms_dropped = |db: &Db| db.forms_events()[1] - db.stats().rebase_refusals[1];
            let dropped = forms_dropped(&db);
            let mut at = r.cursor(b"", usize::MAX);
            let first = at
                .next_value()
                .unwrap()
                .map(|(k, v)| (k.to_vec(), v.to_vec()));
            // Below the dropped batch's greatest key.
            let keys: Vec<_> = (0..40)
                .map(|i| format!("n-0{round}-{i:02}").into_bytes())
                .collect();
            for key in &keys {
                db.append(key, b"run");
                assert!(db.live_ordered(), "no run opened, round {round}");
            }
            let charged: usize = keys.iter().map(|k| k.len() + b"run".len()).sum();
            assert_eq!(db.live_table_bytes(), charged, "of the run alone");
            // The forms published over the dropped entries are at a place
            // in their log, not in the run's: read before the upkeep has
            // published into the run's state.
            db.hold_upkeep_pass(true);
            db.commit().unwrap();
            want.extend(keys.into_iter().map(|k| (k, vec![b"run".to_vec()])));
            assert_eq!(whole(&o), want, "before the upkeep, round {round}");
            db.hold_upkeep_pass(false);
            assert_eq!(first, Some((b"m-00000".to_vec(), b"kept".to_vec())));
            let mut n = 1;
            while at.next_value().unwrap().is_some() {
                n += 1;
            }
            assert_eq!(n + 40, want.len(), "a cursor from before the run");
            drop(at);
            assert_eq!(whole(&db), want, "round {round}");
            assert_eq!(whole(&r), want, "a handle, round {round}");
            assert_eq!(forms_dropped(&db), dropped, "the writer's forms dropped");
            db.flush().unwrap();
            db.settle().unwrap();
        }
        // A delete alone is something the table holds.
        db.delete(b"m-00000");
        db.commit().unwrap();
        want.remove(b"m-00000".as_slice());
        drop_one(&mut db, want.len(), 0);
        let before = db.seal_waits().publishes;
        db.append(b"o", b"hashed");
        assert!(!db.live_ordered(), "a run over a delete the table holds");
        db.rollback().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        assert_eq!(db.seal_waits().publishes, before + 1);
        assert_eq!(whole(&db), want);
        drop((r, o));
        drop(db);
        assert_eq!(whole(&Db::open(&d, logged()).unwrap()), want);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A drain leaves the live table empty where nothing but dropped batches lay
/// in it, by a rollback or by a commit refused, over partitions or beside a
/// scan in progress that keeps the table the first was made again from: a checkpoint,
/// a flush, a settle, a seal, a snapshot and a close each find the store as
/// it was committed.
#[test]
fn a_drain_after_a_dropped_batch_leaves_an_empty_table() {
    for (inside, refused) in [(false, false), (false, true), (true, false), (true, true)] {
        let d = scratch(&format!("dur-contract-drain-{inside}-{refused}"));
        let copies = scratch(&format!("dur-contract-drain-{inside}-{refused}-copies"));
        std::fs::create_dir_all(&copies).unwrap();
        // The default store, and one of the hashed table alone for the
        // scan's, over too few keys for a hole to stand.
        let opts = match inside {
            true => logged(),
            false => Options::default(),
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let keys = if inside { 4 } else { 2_000u32 };
        for i in 0..keys {
            db.append(format!("m-{i:05}").as_bytes(), b"kept");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let want = whole(&db);
        assert_eq!(want.len(), keys as usize);
        let other = db.reader().unwrap();
        // The batches of one round, the last left where it lay.
        let drops = |db: &mut Db, round: u32| {
            let was = db.seal_waits();
            for i in 0..3u32 {
                if refused {
                    db.fail_next_wal_write(0);
                }
                db.put(format!("m-{:05}-x", round * 10 + i).as_bytes(), b"gone");
                match refused {
                    true => assert!(db.commit().is_err(), "premise: refused"),
                    false => db.rollback().unwrap(),
                }
            }
            let now = db.seal_waits();
            assert_eq!(now.batches_dropped - was.batches_dropped, 3);
            assert!(
                now.tables_remade - was.tables_remade <= 1,
                "premise: left where it lay, round {round}"
            );
            assert!(db.live_table_bytes() > 0, "premise: charged for it");
        };
        type Drain = fn(&mut Db, &Path);
        let drains: [(&str, Drain); 5] = [
            ("checkpoint", |db, to| db.checkpoint(to).unwrap()),
            ("flush", |db, _| db.flush().unwrap()),
            ("settle", |db, _| {
                db.flush().unwrap();
                db.settle().unwrap()
            }),
            ("seal", |db, _| db.seal().unwrap()),
            ("snapshot", |db, _| {
                let held = db.reader().unwrap();
                held.snapshot();
                let before = whole(&held);
                db.flush().unwrap();
                assert_eq!(whole(&held), before, "a snapshot from before the drain");
            }),
        ];
        let tries = |db: &mut Db| {
            for (n, (what, drain)) in drains.iter().enumerate() {
                let what = format!("{what}, inside a scan {inside}, refused {refused}");
                drops(db, n as u32);
                let publishes = db.seal_waits().publishes;
                let to = copies.join(n.to_string());
                drain(db, &to);
                assert_eq!(db.live_table_bytes(), 0, "{what}: what the drop left");
                assert_eq!(db.seal_waits().publishes, publishes, "{what}: a seal");
                assert_eq!(whole(db), want, "{what}: by the writer");
                assert_eq!(whole(&other), want, "{what}: by a handle");
                if to.exists() {
                    reopens_as(&to, &opts, &want, &what);
                }
            }
            // And at every try, with an empty commit between.
            drops(db, 7);
            for n in 10..12 {
                db.checkpoint(copies.join(n.to_string())).unwrap();
                db.commit().unwrap();
            }
        };
        // Where `inside`, all of it as another handle's scan of the store
        // from before the drops is at its first key: one of a few keys, whose
        // pin keeps what is replaced, as a longer one's does not
        // (`Reader::scan`).
        match inside {
            false => tries(&mut db),
            true => {
                let (held, mut n) = (db.reader().unwrap(), 0);
                held.scan(
                    b"",
                    want.len(),
                    kv(&mut |_, _| {
                        if n == 0 {
                            tries(&mut db);
                        }
                        n += 1;
                    }),
                )
                .unwrap();
                assert_eq!(n, want.len(), "by the scan");
                assert!(db.seal_waits().remakes_put_off > 0, "premise: put off");
            }
        }
        drop(other);
        // With no scan the few keys' table is made again at every drop.
        if !inside {
            drops(&mut db, 8);
        }
        db.close().unwrap();
        reopens_as(&d, &opts, &want, "closed over a dropped batch");
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&copies);
    }
}

/// Over partitions a table made again drops the forms of every block of them,
/// so holes that are small beside the partitions stand in a table that holds
/// less: by the keys that hold nothing and by the holes' bytes, each counted
/// over every batch dropped since the table was made. Over none the table's
/// own content is the measure.
#[test]
fn a_hole_small_beside_the_partitions_stands_in_an_empty_table() {
    const KEYS: u32 = 5_000;
    let d = scratch("dur-contract-rollback-hole");
    let opts = Options {
        seal_bytes: 16 << 20,
        seal_max_pct: 0,
        ..logged()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for i in 0..KEYS {
        db.append(format!("m-{i:05}").as_bytes(), b"kept");
    }
    db.commit().unwrap();
    let remade = |db: &Db| db.seal_waits().tables_remade;
    let batch = |db: &mut Db, bytes: usize| {
        db.append(b"new", &vec![b'x'; bytes]);
        db.rollback().unwrap();
    };
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.levels().0 > 0, "premise: partitions, {:?}", db.levels());
    let want = whole(&db);
    let from = remade(&db);
    // A key at a time: each batch brings keys of its own.
    let one = |db: &mut Db, i: u32| {
        db.append(format!("one-{i:05}").as_bytes(), b"x");
        db.rollback().unwrap();
    };
    for i in 0..KEYS / 100 {
        one(&mut db, i);
    }
    assert_eq!(remade(&db), from, "a hundredth of the partitions' keys");
    assert_eq!(whole(&db), want);
    one(&mut db, KEYS);
    assert_eq!(remade(&db), from + 1, "and one more");
    // The bytes of one key's values, a sixteenth of the threshold in all.
    for _ in 0..3 {
        batch(&mut db, 256 << 10);
    }
    assert_eq!(remade(&db), from + 1, "three quarters of a sixteenth");
    batch(&mut db, 300 << 10);
    assert_eq!(remade(&db), from + 2, "past it");
    assert_eq!(whole(&db), want);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);

    let d = scratch("dur-contract-rollback-hole-none");
    let mut db = Db::create(&d, logged()).unwrap();
    let from = remade(&db);
    db.put(b"a", b"x");
    db.rollback().unwrap();
    assert_eq!(remade(&db), from + 1, "over no partition");
    db.put(b"a", b"x");
    db.commit().unwrap();
    db.put(b"a", &[b'x'; 1000]);
    db.rollback().unwrap();
    assert_eq!(
        remade(&db),
        from + 2,
        "nor for a batch of no key of its own"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What rollbacks leave in a table is bounded by what the table holds: a
/// store that drops every batch makes its table again once in as many
/// batches as wrote its size, and the greatest key a dropped batch raised
/// bars no run of ordered ingest once the table is empty.
#[test]
fn a_store_that_only_rolls_back_keeps_its_table_bounded() {
    let d = scratch("dur-contract-rollback-bounded");
    let mut db = Db::create(&d, base()).unwrap();
    db.append(b"k-2", b"two");
    db.append(b"k-1", &[b'v'; 4000]);
    db.commit().unwrap();
    let want = whole(&db);
    let rounds = 400;
    for i in 0..rounds {
        db.append(format!("z-{i}").as_bytes(), &[b'x'; 100]);
        db.rollback().unwrap();
    }
    let w = db.seal_waits();
    assert_eq!(w.batches_dropped, rounds);
    assert!(
        (5..=40).contains(&w.tables_remade),
        "a table made again once in about forty batches: {} of {rounds}",
        w.tables_remade
    );
    assert_eq!(whole(&db), want);
    // Raised to a key above every one, by a batch the table was not made
    // again for, and dropped.
    let remade = w.tables_remade;
    while db.seal_waits().tables_remade == remade {
        db.append(b"zz", &[b'x'; 100]);
        db.rollback().unwrap();
    }
    db.append(b"zz", b"dropped");
    db.rollback().unwrap();
    assert_eq!(db.seal_waits().tables_remade, remade + 1, "premise");
    db.seal().unwrap();
    db.append(b"k-3", b"three");
    db.append(b"k-4", b"four");
    db.commit().unwrap();
    assert!(
        db.run_attends().is_some(),
        "a run opens above what the store holds, under the key dropped"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What dropped batches leave is held to the table's content by all they
/// leave of it: keys with no value's bytes leave their entries, their places
/// in the index and their words in the log.
#[test]
fn dropped_keys_of_no_value_are_held_to_the_tables_bytes() {
    let d = scratch("dur-contract-rollback-entries");
    let opts = Options {
        seal_bytes: 256 << 20,
        seal_max_pct: 0,
        ..base()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let live = 16 << 20;
    db.append(b"k", &vec![b'v'; live]);
    db.commit().unwrap();
    let charged = |db: &Db| {
        let of = |(k, v): (String, u64)| (k == "mem_charged").then_some(v as usize);
        db.memory_census().into_iter().find_map(of).unwrap()
    };
    let (before, mut most) = (charged(&db), 0);
    let mut n = 0u32;
    for _ in 0..1000 {
        for _ in 0..2000 {
            db.append(format!("z-{:06}", n % 1_000_000).as_bytes(), b"");
            n = n.wrapping_add(7);
        }
        db.rollback().unwrap();
        most = most.max(charged(&db));
    }
    assert!(before >= live, "premise: the value's bytes are counted");
    assert!(db.seal_waits().tables_remade > 1, "premise: made again");
    assert!(
        most < before + 2 * live,
        "{most} bytes of tables for {before} committed"
    );
    assert_eq!(whole(&db).len(), 1);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A rollback counts the store's greatest key again, and the count takes
/// the keys the live table holds committed: a key below one of them is
/// no key for a run of ordered ingest, which is of keys above every key
/// the store holds.
#[test]
fn a_rollback_counts_the_live_tables_committed_keys_into_the_greatest() {
    let d = scratch("dur-contract-rollback-greatest");
    let opts = base();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Out of order, so the table is the log's and holds both committed.
    db.append(b"k-9", b"nine");
    db.append(b"k-1", b"one");
    db.commit().unwrap();
    assert!(db.run_attends().is_none(), "premise: no run of these");
    db.append(b"k-5", b"dropped");
    db.rollback().unwrap();
    // The table sealed, so a run could open: nothing is written between
    // the count and the keys below, and the count is what holds them out.
    db.seal().unwrap();
    // In order, and below `k-9`.
    db.append(b"k-7", b"seven");
    db.append(b"k-8", b"eight");
    db.commit().unwrap();
    assert!(
        db.run_attends().is_none(),
        "no run opens under a key the live table holds committed"
    );
    let want: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = [
        (&b"k-1"[..], &b"one"[..]),
        (b"k-7", b"seven"),
        (b"k-8", b"eight"),
        (b"k-9", b"nine"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_vec(), vec![v.to_vec()]))
    .collect();
    assert_eq!(whole(&db), want);
    db.sync().unwrap();
    drop(db);
    reopens_as(&d, &opts, &want, "the closed store");
    let _ = std::fs::remove_dir_all(&d);
}

/// A rollback under ordered ingest: a run's staged batch is dropped with
/// the run closed over what it had committed, and a run with nothing
/// committed is dropped whole. The keys come back in order after it, into
/// a run or the log, and the store reads them once.
#[test]
fn a_rollback_drops_a_runs_staged_batch() {
    let d = scratch("dur-contract-rollback-run");
    let crash = scratch("dur-contract-rollback-run-crash");
    let opts = base();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let key = |i: u32| format!("run-{i:04}").into_bytes();
    // A run with nothing committed.
    for i in 0..8 {
        db.append(&key(i), b"dropped");
    }
    let rd = db.reader().unwrap();
    db.rollback().unwrap();
    assert!(
        whole(&db).is_empty(),
        "nothing of the run that never committed"
    );
    assert!(whole(&rd).is_empty());
    // A run with a batch committed and one staged: the keys the rollback
    // dropped, which are no bar to a run of them.
    for i in 0..8 {
        db.append(&key(i), b"kept");
    }
    db.commit().unwrap();
    assert!(
        db.run_attends().is_some(),
        "the keys a rollback dropped go to a run when they come again"
    );
    let before = whole(&db);
    assert_eq!(before.len(), 8, "premise");
    for i in 8..16 {
        db.append(&key(i), b"dropped");
    }
    assert_eq!(whole(&db).len(), 16, "premise: the writer reads its batch");
    db.rollback().unwrap();
    for (r, who) in [(&*db, "the writer"), (&rd, "a handle")] {
        assert_eq!(whole(r), before, "{who} reads the run's commit alone");
    }
    // The same keys again, committed.
    for i in 8..16 {
        db.append(&key(i), b"again");
    }
    db.commit().unwrap();
    let want = whole(&db);
    assert_eq!(want.len(), 16);
    assert_eq!(
        want[&key(8)],
        vec![b"again".to_vec()],
        "once, and the value staged again"
    );
    assert_eq!(whole(&rd), want);
    drop(rd);
    db.sync().unwrap();
    copy_live(&db, &d, &crash);
    drop(db);
    reopens_as(&crash, &opts, &want, "a kill's copy");
    reopens_as(&d, &opts, &want, "the closed store");
    for p in [&d, &crash] {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// A commit that answers a failure the store kept for it -- a merge's or
/// a seal's the segment work met, what a commit before did after its
/// batch was committed -- commits nothing and stages nothing; and a store
/// whose seal queue has stopped refuses a commit at its threshold before
/// any of the batch reaches the log. Every batch whose commit answered
/// `Ok` is in the reopened store and none whose commit answered `Err`.
/// Every one of them was in the log once, whatever its commit answered.
fn a_stopped_seal_queue_refuses_whole_batches(tag: &str, opts: Options, fail: fn(&Db)) {
    let d = scratch(&format!("dur-contract-wedged-{tag}"));
    let crash = scratch(&format!("dur-contract-wedged-{tag}-crash"));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    fail(&db);
    let val = vec![b'v'; 256];
    let (mut oks, mut errs) = (Vec::new(), Vec::new());
    let mut refused_at_the_door = 0;
    for i in 0..400u32 {
        // Shuffled, so that every batch goes through the log.
        let k = format!("k-{:08x}", i.wrapping_mul(0x9E37_79B9));
        db.put(k.as_bytes(), &val);
        let log = db.wal_durable().2;
        match db.commit() {
            Ok(()) => oks.push(k),
            Err(_) => {
                if db.seals_wedged() && db.wal_durable().2 == log {
                    refused_at_the_door += 1;
                }
                assert_eq!(
                    db.count(k.as_bytes()).unwrap(),
                    0,
                    "{tag}: a batch whose commit failed is not staged: {k}"
                );
                errs.push(k);
            }
        }
    }
    assert!(db.seals_wedged(), "{tag}: premise, the seal queue stopped");
    assert!(
        errs.len() > 8 && oks.len() > 8,
        "{tag}: premise, commits answered both ways: {} ok, {} refused",
        oks.len(),
        errs.len()
    );
    assert!(
        refused_at_the_door > 8,
        "{tag}: a stopped queue's commits are refused with nothing in the log: \
         {refused_at_the_door} of {}",
        errs.len()
    );
    for k in &oks {
        assert_eq!(
            db.count(k.as_bytes()).unwrap(),
            1,
            "{tag}: live, committed: {k}"
        );
    }
    for k in &errs {
        assert_eq!(
            db.count(k.as_bytes()).unwrap(),
            0,
            "{tag}: live, refused: {k}"
        );
    }
    copy_live(&db, &d, &crash);
    drop(db);
    for (at, what) in [(&crash, "a kill's copy"), (&d, "the closed store")] {
        let db = Db::open(at, opts.clone()).unwrap_or_else(|e| panic!("{tag}, {what}: {e}"));
        for k in &oks {
            assert_eq!(
                db.count(k.as_bytes()).unwrap(),
                1,
                "{tag}, {what}: a batch whose commit answered Ok: {k}"
            );
        }
        for k in &errs {
            assert_eq!(
                db.count(k.as_bytes()).unwrap(),
                0,
                "{tag}, {what}: a batch whose commit answered Err: {k}"
            );
        }
        drop(db);
    }
    for p in [&d, &crash] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn a_commit_that_answers_err_behind_a_stopped_seal_queue_committed_nothing() {
    let small = Options {
        seal_bytes: 8 << 10,
        ..logged()
    };
    // The seal's own fsync, and the landing after it: the step a commit
    // makes after its batch is committed, inline, and the segment work's
    // own on its thread.
    type Fault = (&'static str, fn(&Db));
    let faults: [Fault; 2] = [
        ("sync", |db| db.fail_next_seal_sync()),
        ("landing", |db| db.fail_next_landing()),
    ];
    for (what, fail) in faults {
        a_stopped_seal_queue_refuses_whole_batches(
            &format!("inline-{what}"),
            Options {
                publish_in_background: false,
                ..small.clone()
            },
            fail,
        );
        a_stopped_seal_queue_refuses_whole_batches(&format!("away-{what}"), small.clone(), fail);
    }
}

/// A transaction aborted leaves the store as `begin` found it, what the
/// writer had staged before it included.
#[test]
fn an_aborted_transaction_leaves_what_was_staged_before_it() {
    let d = scratch("dur-contract-abort");
    let mut db = Db::create(&d, logged()).unwrap();
    db.append(b"committed", b"1");
    db.commit().unwrap();
    db.append(b"staged-before", b"2");
    let mut t = db.begin();
    t.append(b"in-txn", b"3");
    t.delete(b"committed");
    assert_eq!(
        t.count(b"in-txn").unwrap(),
        1,
        "the transaction reads its own"
    );
    t.abort();
    assert_eq!(db.count(b"in-txn").unwrap(), 0);
    assert_eq!(db.count(b"committed").unwrap(), 1);
    assert_eq!(db.count(b"staged-before").unwrap(), 1, "still staged");
    db.commit().unwrap();
    let h = db.reader().unwrap();
    assert_eq!(h.count(b"staged-before").unwrap(), 1);
    assert_eq!(h.count(b"in-txn").unwrap(), 0);
    drop(h);
    // And a transaction whose commit fails drops what it applied.
    db.fail_next_wal_write(0);
    let mut t = db.begin();
    t.append(b"txn-failed", b"4");
    t.delete(b"committed");
    t.commit().expect_err("the injected failure");
    assert_eq!(db.count(b"txn-failed").unwrap(), 0);
    assert_eq!(db.count(b"committed").unwrap(), 1);
    db.commit().unwrap();
    assert_eq!(db.count(b"txn-failed").unwrap(), 0);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Under the held log a commit that fails at the spill its cap asks for
/// drops its batch too, with the batches held before it left held.
#[test]
fn a_held_logs_failed_commit_drops_its_batch() {
    let d = scratch("dur-contract-held");
    let crash = scratch("dur-contract-held-crash");
    let opts = Options {
        sync: SyncPolicy::Explicit,
        wal_hold_bytes: 4 << 10,
        ..logged()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut keys = committed_shapes(&mut db);
    let before = whole_checked(&db, &keys, "held");
    keys.extend(staged_shapes(&mut db));
    // Past the cap, so that the commit spills, and the spill's write fails.
    db.append(b"big", &vec![b'b'; 8 << 10]);
    keys.push(b"big");
    db.fail_next_wal_write(0);
    db.commit().expect_err("the spill's injected failure");
    assert_eq!(
        whole_checked(&db, &keys, "held, after the failure"),
        before,
        "the failed batch is dropped"
    );
    db.append(b"after", b"y");
    db.commit().unwrap();
    db.sync().unwrap();
    let mut want = before.clone();
    want.insert(b"after".to_vec(), vec![b"y".to_vec()]);
    assert_eq!(whole(&db), want);
    copy_live(&db, &d, &crash);
    drop(db);
    reopens_as(&crash, &opts, &want, "held, a kill's copy");
    reopens_as(&d, &opts, &want, "held, the closed store");
    for p in [&d, &crash] {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// A batch whose puts replaced committed values is dropped, those values
/// read again: over a live table whose commits went to several files of the
/// log, one a size rotation closed among them, and to batches the log holds
/// unwritten, with nothing of what a seal took out of the table read twice.
/// By a rollback and by a commit whose spill failed, in the clear and under
/// a cipher; the store goes on, and reopens to what it read.
#[test]
fn a_batch_that_replaced_committed_values_is_dropped_and_they_are_read_again() {
    for (tag, cipher) in [
        ("clear", false),
        ("cipher", cfg!(all(target_os = "linux", feature = "cipher"))),
    ] {
        let d = scratch(&format!("dur-contract-in-place-{tag}"));
        let o = Options {
            sync: SyncPolicy::Explicit,
            wal_hold_bytes: 2 << 10,
            seal_bytes: 16 << 10,
            ..logged()
        };
        let opts = ciphered_if(cipher, o);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        // Values a seal took out of the live table, which a replay from
        // anywhere before the table began would make again in it.
        for i in 0..40u32 {
            db.append(format!("s{i:03}").as_bytes(), &[b's'; 600]);
            db.commit().unwrap();
        }
        db.seal().unwrap();
        let rotations = db.seal_waits().wal_rotations;
        // Commits enough that the held log spills and the size rotation
        // closes a file with the live table's frames in it.
        let mut i = 0u32;
        while db.seal_waits().wal_rotations == rotations || i < 200 {
            db.put(
                format!("k{:03}", i % 97).as_bytes(),
                format!("v{i:07}").as_bytes(),
            );
            db.append(b"multi", format!("m{i:07}").as_bytes());
            if i.is_multiple_of(13) {
                db.delete(format!("k{:03}", (i + 5) % 97).as_bytes());
            }
            db.commit().unwrap();
            i += 1;
            assert!(i < 20_000, "the log never rotated");
        }
        assert_eq!(
            db.seal_waits().wal_rotations,
            rotations + 1,
            "premise: one rotation inside the live table, no seal"
        );
        // Commits the held log keeps unwritten, which the table made
        // again takes from the log's memory and not its files.
        // By the log's own count: the directory's `wal-*` lengths move when
        // the seal the rotation started lands and retires the closed file,
        // which nothing here waits for.
        let spilled = db.wal_held();
        for j in 0..5u32 {
            db.put(format!("h{j}").as_bytes(), b"held");
            db.commit().unwrap();
        }
        let held = db.wal_held();
        assert!(
            held.held > spilled.held
                && (held.spilled, held.spills, held.dropped)
                    == (spilled.spilled, spilled.spills, spilled.dropped),
            "{tag}: premise: the last commits held unwritten: {spilled:?}, then {held:?}"
        );
        let before = whole(&db);
        // Dropped by a rollback.
        db.put(b"k001", b"vXXXXXXX");
        db.append(b"new", b"x");
        db.rollback().unwrap();
        assert_eq!(whole(&db), before, "{tag}: the rollback");
        // Dropped by a commit that failed before its batch committed.
        db.put(b"k002", b"vYYYYYYY");
        db.append(b"big", &vec![b'b'; 4 << 10]);
        db.fail_next_wal_write(0);
        db.commit().expect_err("the spill's injected failure");
        assert_eq!(whole(&db), before, "{tag}: the failed commit");
        // The store goes on.
        db.put(b"k003", b"vZZZZZZZ");
        db.commit().unwrap();
        db.sync().unwrap();
        let after = whole(&db);
        assert_eq!(read_vec(&db, b"k003"), vec![b"vZZZZZZZ".to_vec()]);
        drop(db);
        let mut db = Db::open(&d, opts).unwrap();
        assert_eq!(whole(&db), after, "{tag}: the reopened store");
        // And dropped where the live table is the open's, made by its
        // replay from where the manifest left off.
        db.put(b"k003", b"vWWWWWWW");
        db.rollback().unwrap();
        assert_eq!(whole(&db), after, "{tag}: the rollback after the open");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A segment's last key damaged on its file after the open is still the
/// greatest the store counts from (`Db::recount_max_key`), at the open and
/// where a seal published it, and past a promotion, which opens the file
/// again: past a dropped batch, a put of a key the
/// store holds replaces its values. Counted from the file, the store took a
/// lower key as its greatest and laid the put in an ordered run, as an
/// append.
#[test]
fn a_put_past_a_dropped_batch_and_a_damaged_last_key_replaces() {
    for how in ["reopened", "published", "promoted"] {
        let d = scratch("dur-recount-damaged");
        let opts = Options {
            sync: SyncPolicy::Always,
            direct_puts: true,
            ..common::files(base())
        };
        let key = |i: u32| format!("key-{i:05}").into_bytes();
        let mut db = Db::create(&d, opts.clone()).unwrap();
        // Above a partition a drain promotes a piece by its name alone.
        let from = if how == "promoted" { 1_000 } else { 0 };
        if from > 0 {
            for i in 0..from {
                db.append(&key(i), format!("again-{i:05}").as_bytes());
            }
            db.commit().unwrap();
            db.flush().unwrap();
        }
        for i in from..3_000 {
            db.append(&key(i), format!("again-{i:05}").as_bytes());
        }
        db.commit().unwrap();
        if how == "promoted" {
            db.seal().unwrap();
            db.settle().unwrap();
        } else {
            db.flush().unwrap();
        }
        if how == "reopened" {
            drop(db);
            db = Db::open(&d, opts).unwrap();
        }
        // A flush may answer before its landing has opened the segment
        // (`Options::drain_answers_readable`), and the damage is of a file
        // whose last key the store has: a report of the segments waits for it.
        let landed = db.segments();
        assert_eq!(landed, if from > 0 { 2 } else { 1 }, "premise: {how}");
        let mut segs = common::seg_names(&d);
        if how == "promoted" {
            segs.retain(|n| !n.starts_with("par-"));
        }
        assert_eq!(segs.len(), 1, "premise: one segment: {segs:?}");
        let bytes = std::fs::read(d.join(&segs[0])).unwrap();
        let mut hit = 0;
        for at in 0..bytes.len() - 9 {
            if bytes[at..at + 9] == *key(2_999) {
                use std::os::unix::fs::FileExt;
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(d.join(&segs[0]))
                    .unwrap()
                    .write_at(b"aaa", at as u64)
                    .unwrap();
                hit += 1;
            }
        }
        assert!(hit > 0, "premise: the last key damaged");
        if how == "promoted" {
            db.flush().unwrap();
            assert_eq!(db.promotions().0, 1, "premise: promoted");
        }
        db.put(&key(9_999), b"dropped");
        db.rollback().unwrap();
        db.put(&key(2_500), b"new");
        db.commit().unwrap();
        assert_eq!(read_vec(&db, &key(2_500)), vec![b"new".to_vec()], "{how}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A batch dropped in a store opened over a run of ordered ingest between
/// frames of the log, whose numbers the log does not hold: the open's
/// table, which holds both sides of the run, is sealed at the open, and the
/// table made again begins behind it. The store goes on.
#[test]
fn a_batch_is_dropped_in_a_store_opened_over_a_run() {
    let d = scratch("dur-in-place-run");
    let opts = Options {
        sync: SyncPolicy::Explicit,
        wal_hold_bytes: 0,
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    for k in ["b", "a"] {
        db.append(k.as_bytes(), b"logged-1");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.append(b"m", b"of-a-run");
    db.commit().unwrap();
    assert!(db.runs_unsynced().0.is_some(), "premise: a run");
    // Under the greatest key: the log again, behind the run.
    db.put(b"c", b"logged-2");
    db.commit().unwrap();
    assert!(db.runs_unsynced().0.is_none(), "premise: the run closed");
    db.sync().unwrap();
    db.crash();
    assert!(
        open_run(&d),
        "premise: the run's file is the open's to take"
    );
    let mut db = Db::open(&d, opts.clone()).unwrap();
    let before = whole(&db);
    assert_eq!(before.len(), 4, "premise: both sides of the run");
    db.put(b"d", b"in-place");
    db.commit().unwrap();
    let before = {
        assert_eq!(whole(&db).len(), before.len() + 1);
        whole(&db)
    };
    // Values the open replayed, and one written since, which lies in the
    // table and is overwritten there.
    for k in ["a", "c", "m", "d"] {
        db.put(k.as_bytes(), b"XXXXXXXX");
    }
    db.rollback().unwrap();
    assert_eq!(whole(&db), before, "the rollback");
    db.put(b"a", b"after---");
    db.commit().unwrap();
    db.sync().unwrap();
    let after = whole(&db);
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(whole(&db), after, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The same over a run with no frame of the log beside it: the open's table
/// is empty, and begins behind the run.
#[test]
fn a_batch_is_dropped_in_a_store_opened_over_a_run_alone() {
    let d = scratch("dur-in-place-run-alone");
    let opts = Options {
        sync: SyncPolicy::Explicit,
        wal_hold_bytes: 0,
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    db.append(b"m", b"of-a-run");
    db.commit().unwrap();
    assert!(db.runs_unsynced().0.is_some(), "premise: a run");
    db.sync().unwrap();
    db.crash();
    assert!(
        open_run(&d),
        "premise: the run's file is the open's to take"
    );
    let mut db = Db::open(&d, opts).unwrap();
    db.put(b"d", b"in-place");
    db.commit().unwrap();
    let before = whole(&db);
    assert_eq!(before.len(), 2, "premise: the run and the log");
    db.put(b"d", b"XXXXXXXX");
    db.rollback().unwrap();
    assert_eq!(whole(&db), before, "the rollback");
    db.put(b"d", b"after---");
    db.commit().unwrap();
    db.sync().unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The same where the live table is the open's and the log file it
/// replayed from also holds frames a seal took before it: the table made
/// again begins where the manifest left off, and nothing the segments
/// hold is made again in it.
#[test]
fn a_batch_after_an_open_is_dropped_down_to_what_the_open_replayed() {
    for (tag, cipher) in [
        ("clear", false),
        ("cipher", cfg!(all(target_os = "linux", feature = "cipher"))),
    ] {
        let d = scratch(&format!("dur-in-place-open-{tag}"));
        let o = Options {
            sync: SyncPolicy::Explicit,
            wal_hold_bytes: 2 << 10,
            seal_bytes: 16 << 10,
            ..logged()
        };
        let opts = ciphered_if(cipher, o);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in 0..40u32 {
            db.append(format!("s{i:03}").as_bytes(), &[b's'; 600]);
            db.commit().unwrap();
        }
        db.seal().unwrap();
        for i in 0..20u32 {
            db.put(format!("k{i:03}").as_bytes(), format!("v{i:07}").as_bytes());
            db.commit().unwrap();
        }
        db.sync().unwrap();
        drop(db);
        let mut db = Db::open(&d, opts.clone()).unwrap();
        let names: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().any(|n| n.starts_with("wal-")),
            "premise: a log file the open replayed: {names:?}"
        );
        let before = whole(&db);
        db.put(b"k001", b"vXXXXXXX");
        db.rollback().unwrap();
        assert_eq!(
            db.seal_waits().wal_rotations,
            0,
            "premise: the live table is the open's"
        );
        assert_eq!(whole(&db), before, "{tag}: the rollback after the open");
        db.put(b"k002", b"vYYYYYYY");
        db.commit().unwrap();
        db.sync().unwrap();
        let after = whole(&db);
        drop(db);
        let db = Db::open(&d, opts).unwrap();
        assert_eq!(whole(&db), after, "{tag}: the reopened store");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// `o` under a cipher.
/// `o` under the test cipher where `cipher`, and as it is otherwise; never
/// under one in a build of the library without the cipher, whose arms
/// pass `false`.
fn ciphered_if(cipher: bool, o: Options) -> Options {
    #[cfg(feature = "cipher")]
    if cipher {
        return ciphered(o);
    }
    assert!(!cipher || cfg!(feature = "cipher"));
    o
}

#[cfg(feature = "cipher")]
fn ciphered(o: Options) -> Options {
    Options {
        encryption: under_cipher().encryption,
        ..o
    }
}

/// The mark follows every step of the barrier a due commit makes, not the
/// live file's fdatasync alone: where the sync of a file a rotation left
/// loose fails, or the directory's fsync the new file's name is owed with
/// its guards, the due commit answers the failure, no handle reads its
/// batch, and the failure is kept. Under `EveryN` at the commit that is
/// due, the count set so that the log rotates loose before it.
#[test]
fn a_due_commits_batch_is_read_by_no_handle_when_a_step_of_its_barrier_fails() {
    let shape = |sync| Options {
        sync,
        ..rotated_loose_opts()
    };
    let val = "x".repeat(100);
    let put_until_rotated = |db: &mut Db| {
        let mut i = 0u32;
        while db.seal_waits().wal_rotations == 0 {
            put_commit(db, &format!("b{i:07}"), &val).unwrap();
            i += 1;
            assert!(i < 10_000, "the log never rotated");
        }
        i
    };
    let probe = scratch("dur-contract-barrier-probe");
    let n =
        put_until_rotated(&mut Db::create(&probe, shape(SyncPolicy::EveryN(u32::MAX))).unwrap());
    let _ = std::fs::remove_dir_all(&probe);
    // The loose file is synced through the description that wrote it
    // (`Db::loose_wals`), not opened again: its sync's failure is the
    // first step, and no open is made to fail.
    type Step = (&'static str, fn(&mut Db));
    let steps: [Step; 2] = [
        ("loose", |db| db.fail_next_loose_wal_sync()),
        ("dir", |db| {
            db.fail_next_wal_dir_sync();
            db.fail_next_dir_guard(true);
        }),
    ];
    for (tag, fail) in steps {
        let d = scratch(&format!("dur-contract-barrier-{tag}"));
        let mut db = Db::create(&d, shape(SyncPolicy::EveryN(n + 2))).unwrap();
        assert_eq!(
            put_until_rotated(&mut db),
            n,
            "{tag}: the same writes rotate alike"
        );
        assert!(
            db.seal_waits().rotated_unsynced > 0,
            "{tag}: premise, a loose rotation"
        );
        put_commit(&mut db, "c-not-due", "v").expect("the commit before the due one");
        let rd = db.reader().unwrap();
        let before = whole(&rd);
        fail(&mut db);
        // The names are read while no seal is in flight: a seal's landing
        // retires a closed log file at a time nothing here waits for.
        assert!(
            !db.in_flight().0,
            "premise: no seal in flight at the read of the log's names"
        );
        let live = db.wal_durable().0;
        let loose: Vec<PathBuf> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("wal-"))
                    && std::fs::canonicalize(p).ok() != std::fs::canonicalize(&live).ok()
            })
            .collect();
        assert_eq!(loose.len(), 1, "{tag}: premise, one closed log file");
        db.put(b"d-due", b"v");
        let e = db.commit().expect_err("the due commit's barrier failed");
        assert!(e.to_string().contains("injected"), "{tag}: {e}");
        assert_eq!(
            rd.count(b"d-due").unwrap(),
            0,
            "{tag}: a handle reads a batch whose barrier failed"
        );
        assert_eq!(whole(&rd), before, "{tag}: a handle after the failure");
        assert_eq!(whole(&db), before, "{tag}: the writer after the failure");
        kept(
            put_commit(&mut db, "e-after", "v"),
            &format!("{tag}: a commit after"),
        );
        assert_eq!(whole(&rd), before, "{tag}: nor the batch after it");
        drop(rd);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A log file's own header's length, by its name: a sealed log's of this
/// layout, with its link (108), v0.1.0's (76), or a plain log's (8).
fn log_head(file: &[u8]) -> usize {
    if file.starts_with(b"SUPDBWF") {
        108
    } else if file.starts_with(b"SUPDBWE") {
        76
    } else {
        8
    }
}

// -- a merge past the flat index's limit -------------------------------------

/// A store whose key sections may take `cap` bytes of records
/// (`SegmentOptions::max_recs`), with seals that stay under it and
/// partitions that would not.
fn capped(cap: usize, bg: bool) -> Options {
    let mut o = Options {
        seal_bytes: 8 << 10,
        partition_bytes: Some(1 << 30),
        l0_trigger: 2,
        publish_in_background: bg,
        sync: SyncPolicy::Always,
        ..base()
    };
    o.segment.max_recs = cap;
    // The merge's cut by the limit off, so that a merge meets the
    // writer's refusal behind it; the cut has a test of its own
    // (`the_smallest_records_are_cut_below_the_limit_and_never_refused`).
    o.merge_past_recs = true;
    o
}

/// The temp names and the files a merge left in `d`, beside the store's.
fn temps(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("compact-") || n.starts_with("seal-"))
        .collect();
    v.sort();
    v
}

/// Rounds of 400 keys, each committed, sealed and settled: the first
/// refusal of each, whichever call was told it.
fn rounds(db: &mut Db, from: u32, n: u32) -> Vec<Result<(), String>> {
    let mut out = Vec::new();
    for round in from..from + n {
        for i in 0..400u32 {
            db.append(
                format!("k{i:05}").as_bytes(),
                format!("v{round}-{i:040}").as_bytes(),
            );
        }
        db.commit().unwrap();
        // The commit hands a seal of its own, and with the segment work on a
        // thread the merge it makes due can be refused before the seal here,
        // which then answers the refusal and seals nothing: asked again.
        let heard = db.seal();
        if heard.is_err() {
            db.seal().unwrap();
        }
        let settled = db.settle();
        out.push(heard.and(settled).map_err(|e| e.to_string()));
    }
    out
}

/// A merge whose output passes the key section's limit is refused once:
/// the settle that lands it answers the refusal, nothing of what it wrote
/// stays, and no later settle or flush plans it again until its inputs
/// change, when it is planned and refused again. The data stays whole and
/// readable throughout, and an open sweeps the temp names a seal or a
/// merge left.
#[test]
fn a_merge_past_the_limit_is_refused_once_until_its_inputs_change() {
    for bg in [false, true] {
        merge_refused(capped(72 << 10, bg), &format!("dur-merge-cap-{bg}"));
    }
}

/// The same under a cipher, whose files are envelopes the door names.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_merge_past_the_limit_under_a_cipher_is_refused_once() {
    let mut o = capped(72 << 10, false);
    o.encryption =
        supdb::Encryption::Cipher(supdb::StoreCipher::new(Gcm::new(&[0x5a; 32]), Gcm::new));
    merge_refused(o, "dur-merge-cap-cipher");
}

fn merge_refused(opts: Options, name: &str) {
    let d = scratch(name);
    let mut db = Db::create(&d, opts.clone()).unwrap();
    // Rounds until the first refusal.
    let mut first: Vec<Result<(), String>> = Vec::new();
    let mut done = 0u32;
    while !first.iter().any(|r| r.is_err()) {
        assert!(done < 12, "no refusal in {done} rounds: {first:?}");
        first.extend(rounds(&mut db, done, 1));
        done += 1;
    }
    assert!(
        first
            .last()
            .unwrap()
            .as_ref()
            .unwrap_err()
            .contains("key section exceeds"),
        "{first:?}"
    );
    assert_eq!(
        temps(&d),
        Vec::<String>::new(),
        "the refused merge's files stay"
    );
    let names = common::seg_names(&d);
    // Not planned again over the same inputs.
    for _ in 0..3 {
        db.settle().unwrap();
        db.flush().unwrap();
    }
    assert_eq!(
        common::seg_names(&d),
        names,
        "a merge ran over the same inputs"
    );
    assert_eq!(temps(&d), Vec::<String>::new());
    // Every value reads.
    for i in [0u32, 99, 199] {
        let mut got = Vec::new();
        db.read_all(
            format!("k{i:05}").as_bytes(),
            vf(&mut |v| got.push(v.to_vec())),
        )
        .unwrap();
        assert_eq!(got.len(), done as usize, "key {i}");
    }
    // A new piece changes the inputs: planned, and refused again.
    let more = rounds(&mut db, done, 1);
    assert!(
        more[0]
            .as_ref()
            .is_err_and(|e| e.contains("key section exceeds")),
        "{more:?}"
    );
    assert_eq!(temps(&d), Vec::<String>::new());
    db.close().unwrap();
    // An open sweeps the temp names a crash left. Under a cipher the
    // directory holds envelopes, and those no slot names go with the
    // vault's own sweep.
    let clear = matches!(opts.encryption, supdb::Encryption::None);
    if clear {
        std::fs::write(d.join("compact-00009999.tmp"), b"left").unwrap();
        std::fs::write(d.join("seal-00009998.tmp"), b"left").unwrap();
    }
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(temps(&d), Vec::<String>::new(), "the open left a temp name");
    let mut got = Vec::new();
    db.read_all(b"k00007", vf(&mut |v| got.push(v.to_vec())))
        .unwrap();
    assert_eq!(got.len(), done as usize + 1);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A batch acknowledged whole whose records pass the key section's limit
/// is one table, and its seal writes it in pieces under the limit, each of
/// a number no other segment has: over an empty store, just past the limit
/// and far past it, and over a partition, by the records laid a batch at a time
/// and one by one, with keys of many values and of none, with the segment
/// work on a thread, in one file, and as the log an open replays. The store
/// takes commits after it, and reads the same through a reopen.
#[test]
fn a_batch_past_the_key_sections_limit_seals_in_pieces_under_it() {
    const CAP: usize = 72 << 10;
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Shape {
        Empty,
        /// Just past the limit: two pieces.
        Barely,
        OverAPartition,
        Chains,
        NoCopy,
        Replayed,
    }
    let base = |bg: bool, lays: bool| {
        let mut o = capped(CAP, bg);
        o.direct_ingest = false;
        o.merge_past_recs = false;
        o.seal_lays_runs = lays;
        o
    };
    let mut cases = vec![
        ("laid", Shape::Empty, base(false, true)),
        ("barely", Shape::Barely, base(false, true)),
        ("one-by-one", Shape::Empty, base(false, false)),
        ("bg", Shape::Empty, base(true, true)),
        ("partition", Shape::OverAPartition, base(false, true)),
        ("chains", Shape::Chains, base(false, true)),
        ("replayed", Shape::Replayed, base(false, true)),
    ];
    // Its seal the commit's own, far from every scan, which copies nothing
    // and walks the table (`Options::seal_snapshot_far`).
    cases.push(("no-copy", Shape::NoCopy, base(false, true)));
    let mut one = base(false, true);
    one.one_file = true;
    cases.push(("one", Shape::Empty, one));
    let key = |i: u32| format!("k{i:05}").into_bytes();
    let dump = |db: &Db| {
        let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        db.scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
        got
    };
    for (name, shape, o) in cases {
        let chains = matches!(shape, Shape::Chains | Shape::NoCopy);
        let d = scratch(&format!("dur-batch-past-{name}"));
        let mut lowered = o.clone();
        if shape == Shape::Replayed {
            // Written under the limit as it is, and opened under the test's.
            lowered.segment.max_recs = Options::default().segment.max_recs;
            lowered.seal_bytes = 1 << 30;
        }
        let mut db = Db::create(&d, lowered).unwrap();
        let mut want = std::collections::BTreeMap::new();
        if shape == Shape::OverAPartition {
            for i in [500, 1500, 2500] {
                db.append(&key(i), b"before");
                want.insert(key(i), vec![b"before".to_vec()]);
            }
            db.flush().unwrap();
            db.settle().unwrap();
            assert_eq!(db.partition_ranges().len(), 1, "{name}: the premise");
        }
        if shape != Shape::NoCopy {
            assert!(dump(&db).len() == want.len(), "{name}: before");
        }
        let n = if shape == Shape::Barely {
            1400
        } else {
            4000u32
        };
        for i in (0..n).rev() {
            let k = key(i);
            let vals: &mut Vec<Vec<u8>> = want.entry(k.clone()).or_default();
            if chains && i % 7 == 0 {
                db.delete(&k);
                continue;
            }
            for j in 0..if chains { 1 + i % 4 } else { 1 } {
                let v = format!("{i:020}{j:020}").into_bytes();
                db.append(&k, &v);
                vals.push(v);
            }
        }
        db.commit()
            .unwrap_or_else(|e| panic!("{name}: the batch: {e}"));
        if shape == Shape::Replayed {
            assert_eq!(common::seg_names(&d).len(), 0, "{name}: the premise");
            drop(db);
            db = Db::open(&d, o.clone()).unwrap();
        }
        // A segment's number is its own over the store's life: with it goes
        // the one sequence it ends at, which a promotion keeps and a later
        // seal's is past.
        let mut numbers = std::collections::BTreeMap::new();
        let mut numbered = |db: &Db| {
            for n in common::seg_names(&d).into_iter().chain(db.piece_names()) {
                let mut parts = n.trim_end_matches(".sup").split('-').skip(1);
                let (id, end) = (parts.next().unwrap(), parts.next().unwrap());
                let of = numbers.entry(id.to_string()).or_insert(end.to_string());
                assert_eq!(of, end, "{name}: the number of {n}, a second time");
            }
        };
        db.flush().unwrap_or_else(|e| panic!("{name}: flush: {e}"));
        numbered(&db);
        db.settle()
            .unwrap_or_else(|e| panic!("{name}: settle: {e}"));
        numbered(&db);
        let copies = db.stats().seal_table_snapshots;
        assert_eq!(copies == 0, shape == Shape::NoCopy, "{name}: the premise");
        let mut flat: Vec<(Vec<u8>, Vec<u8>)> = want
            .iter()
            .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
            .collect();
        assert!(dump(&db) == flat, "{name}: the batch reads");
        assert!(db.segments() > 1, "{name}: the premise, a seal cut");
        for round in 0..2 {
            // Of the first range and the last.
            let first = format!("a{round}").into_bytes();
            db.append(&first, b"after");
            flat.insert(round, (first, b"after".to_vec()));
            let last = key(9000 + round as u32);
            db.append(&last, b"after");
            flat.push((last, b"after".to_vec()));
            db.flush().unwrap_or_else(|e| panic!("{name}: after: {e}"));
            numbered(&db);
            db.settle().unwrap_or_else(|e| panic!("{name}: after: {e}"));
            numbered(&db);
            assert!(dump(&db) == flat, "{name}: and what came after");
            drop(db);
            db = Db::open(&d, o.clone()).unwrap();
            assert!(dump(&db) == flat, "{name}: reopened");
            for (k, v) in flat.iter().step_by(97) {
                let mut got = Vec::new();
                db.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
                assert!(got.contains(v), "{name}: a point read");
            }
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The smallest records -- the empty key, empty values, keys of one and three bytes --
/// under a key section's limit a test lowered: a load, flushes, merges and
/// the splits of partitions grown past it, in the clear, with the segment
/// work on a thread, in one file and under a cipher, with no refusal:
/// every segment is cut below the limit by its records as well as its
/// bytes (the seal's threshold, the merge's count of keys). Its mutant,
/// the merge's cut by the limit taken out, meets the writer's refusal.
#[test]
fn the_smallest_records_are_cut_below_the_limit_and_never_refused() {
    // A cap the table's own bound is read against a block of its log at a
    // time (`MemTable::note_records`): a block's sixty-five thousand
    // writes, at `RECORD_OVERHEAD` each, past a quarter of it stays under
    // it from eight mebibytes on.
    const CAP: usize = 8 << 20;
    let mut forms = vec![("clear", capped(CAP, false)), ("bg", capped(CAP, true))];
    let mut one = capped(CAP, false);
    one.one_file = true;
    forms.push(("one", one));
    #[cfg(all(target_os = "linux", feature = "cipher"))]
    {
        let mut c = capped(CAP, false);
        c.encryption =
            supdb::Encryption::Cipher(supdb::StoreCipher::new(Gcm::new(&[0x5a; 32]), Gcm::new));
        forms.push(("cipher", c));
    }
    for (name, mut opts) in forms {
        opts.seal_bytes = 1 << 20;
        opts.merge_past_recs = false;
        // The cut is the subject, not the commit's durability: the log is
        // written at every commit and synced by the seals alone, where
        // `Always` would add a sync to each of eighteen thousand commits.
        opts.sync = SyncPolicy::EveryN(u32::MAX);
        let d = scratch(&format!("dur-small-recs-{name}"));
        let mut db = Db::create(&d, opts.clone()).unwrap();
        let mut keys: Vec<Vec<u8>> = vec![Vec::new()];
        keys.extend((0u8..=255).map(|b| vec![b]));
        keys.extend((0u32..600_000).map(|i| i.to_be_bytes()[1..].to_vec()));
        let mut n = 0u64;
        for round in 0..3 {
            for (i, k) in keys.iter().enumerate() {
                db.append(k, b"");
                n += 1;
                if i % 100 == 99 {
                    db.commit()
                        .unwrap_or_else(|e| panic!("{name}: commit {round}: {e}"));
                }
            }
            db.commit()
                .unwrap_or_else(|e| panic!("{name}: commit {round}: {e}"));
            if round < 2 {
                db.flush()
                    .unwrap_or_else(|e| panic!("{name}: flush {round}: {e}"));
                db.settle()
                    .unwrap_or_else(|e| panic!("{name}: settle {round}: {e}"));
            }
        }
        db.flush()
            .unwrap_or_else(|e| panic!("{name}: the last flush: {e}"));
        db.settle()
            .unwrap_or_else(|e| panic!("{name}: the last settle: {e}"));
        let parts = db.partition_ranges().len();
        let mut held = 0u64;
        for k in &keys {
            held += db.read_all(k, vf(&mut |_| {})).unwrap();
        }
        assert_eq!(held, n, "{name}: every value reads");
        assert!(
            parts > 1,
            "{name}: premise: the store split, {parts} partitions"
        );
        db.close().unwrap();
        let db = Db::open(&d, opts).unwrap();
        let mut again = 0u64;
        for k in &keys {
            again += db.read_all(k, vf(&mut |_| {})).unwrap();
        }
        assert_eq!(again, n, "{name}: every value reads after a reopen");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A merge from every key -- the first partitioning, and the one planned
/// again where the planner's look found no partition and its start then
/// joined the first -- is cut below the key section's limit by its count
/// of parts: here the plan beside the first partitioning, made in that
/// window by `Db::plan_joins_merge`, writes no partition past the limit.
#[test]
fn a_merge_from_every_key_planned_beside_the_first_is_cut_below_the_limit() {
    const CAP: usize = 8 << 20;
    let mut opts = capped(CAP, false);
    opts.seal_bytes = 1 << 20;
    opts.merge_past_recs = false;
    let d = scratch("dur-small-recs-beside");
    let mut db = Db::create(&d, opts).unwrap();
    let mut keys: Vec<Vec<u8>> = vec![Vec::new()];
    keys.extend((0u8..=255).map(|b| vec![b]));
    keys.extend((0u32..600_000).map(|i| i.to_be_bytes()[1..].to_vec()));
    // The first partitioning, started at the second piece's landing, stays
    // in flight for the whole load.
    db.hold_merge_landing(true);
    for (i, k) in keys.iter().enumerate() {
        db.append(k, b"");
        if i % 100 == 99 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    assert_eq!(
        (db.stats().merges_in_flight, db.levels().0),
        (1, 0),
        "premise: the first partitioning in flight and no partition"
    );
    // From here a start beside it waits for it and joins it; the handle
    // lets it land once the planner is in that wait, past its look. Past a
    // minute it lets it land whatever the planner did, so the flush
    // returns and the premise below fails instead of a hang.
    db.plan_joins_merge(true);
    let h = db.reader().unwrap();
    let from = h.wake_counts().merge.0;
    let lift = std::thread::spawn(move || {
        let t = std::time::Instant::now();
        let mut joined = true;
        while h.wake_counts().merge.0 <= from {
            if t.elapsed() > std::time::Duration::from_secs(60) {
                joined = false;
                break;
            }
            std::thread::yield_now();
        }
        h.lift_landing_holds_from_handle();
        joined
    });
    let flushed = db.flush();
    db.plan_joins_merge(false);
    assert!(
        lift.join().unwrap(),
        "premise: the planner joined the first partitioning before it planned"
    );
    flushed.unwrap_or_else(|e| panic!("the flush: {e}"));
    db.settle().unwrap();
    let parts = db.partition_ranges().len();
    assert!(parts > 1, "premise: the store split, {parts} partitions");
    let mut held = 0u64;
    for k in &keys {
        held += db.read_all(k, vf(&mut |_| {})).unwrap();
    }
    assert_eq!(held, keys.len() as u64, "every value reads");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A merge's outputs are cut below the key section's limit where its
/// records are not of one size: a range of keys whose values sit inline in
/// their records beside a range of the smallest records, the mean record
/// over the whole merge well under the large range's, so that the merge's
/// count of keys a slice lets one output in the large range hold more
/// records than the limit takes. The merge ends that output ahead of the
/// key whose record could pass the limit and goes on in a new one
/// (`Emitter::cut`), counted, and each output's id is its own: in the
/// narrow form, partitions a quarter mebibyte, the slices of a fence
/// outnumbered the ids a merge reserved ahead, and no two live segments
/// share one. In the blocks-first layout (`inline_bytes` 0) the records
/// are of two sizes by their keys', and the cut reaches it as well, its
/// writer counting each record as it is written. The outputs are read by
/// the three readers against one another, and every key through the
/// store. A seal needs no such cut:
/// its table is held below the limit by its records
/// (`MemTable::recs_bound`).
#[test]
fn a_merge_over_records_of_two_sizes_is_cut_below_the_limit() {
    const CAP: usize = 8 << 20;
    // The blocks-first layout (`inline_bytes` 0) holds no value in a
    // record, so its records are of two sizes by their keys': the large
    // range's are 200 bytes long.
    for (name, pb, inline) in [
        ("wide", 1usize << 30, 256),
        ("narrow", 256 << 10, 256),
        ("blocks", 1 << 30, 0),
    ] {
        let mut opts = capped(CAP, false);
        opts.seal_bytes = 1 << 20;
        opts.partition_bytes = Some(pb);
        opts.inline_bytes = inline;
        opts.merge_past_recs = false;
        opts.sync = SyncPolicy::EveryN(u32::MAX);
        // The outputs' files read here: a store of files.
        opts.one_file = false;
        let d = scratch(&format!("dur-two-sizes-{name}"));
        let mut db = Db::create(&d, opts).unwrap();
        let small: Vec<Vec<u8>> = (0u32..600_000)
            .map(|i| i.to_be_bytes()[1..].to_vec())
            .collect();
        // Each round's keys of the large range past the last round's, so
        // that they fall in the partition open above and grow it by keys.
        let large = |round: u32| -> Vec<Vec<u8>> {
            (round * 40_000..(round + 1) * 40_000)
                .map(|i| {
                    let mut k = vec![0xff];
                    k.extend_from_slice(&i.to_be_bytes()[1..]);
                    if inline == 0 {
                        k.resize(200, b'p');
                    }
                    k
                })
                .collect()
        };
        let value = [b'v'; 200];
        // The narrow form's first flush is where a fence's slices
        // outnumbered the ids reserved ahead, and its second drains pieces
        // over all of its partitions.
        let rounds = 4u32;
        let mut want: BTreeMap<Vec<u8>, u64> = BTreeMap::new();
        for round in 0..rounds {
            let big = large(round);
            // In no order, so that every key goes through the merges over
            // the partitions' fences rather than a run of ordered ingest.
            let mut all: Vec<(&Vec<u8>, &[u8])> = small
                .iter()
                .map(|k| (k, &b""[..]))
                .chain(big.iter().map(|k| (k, &value[..])))
                .collect();
            let mut x = 0x9e37_79b9_u64 + u64::from(round);
            for at in (1..all.len()).rev() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                all.swap(at, (x % (at as u64 + 1)) as usize);
            }
            for (i, (k, v)) in all.into_iter().enumerate() {
                db.append(k, v);
                *want.entry(k.clone()).or_default() += 1;
                if (i + 1).is_multiple_of(100) {
                    db.commit()
                        .unwrap_or_else(|e| panic!("{name}: commit {round}: {e}"));
                }
            }
            db.commit().unwrap();
            db.flush().unwrap_or_else(|e| {
                panic!(
                    "{name}: flush {round}: {e} (cuts {}, partitions {})",
                    db.merge_cap_cuts(),
                    db.partition_ranges().len()
                )
            });
            db.settle()
                .unwrap_or_else(|e| panic!("{name}: settle {round}: {e}"));
        }
        if name != "narrow" {
            assert!(
                db.merge_cap_cuts() > 0,
                "{name}: premise: a merge cut an output at the limit"
            );
        }
        // No two live segments share an id.
        let names = seg_names(&d);
        let mut ids: Vec<u64> = names
            .iter()
            .filter_map(|n| n.get(4..12).and_then(|x| x.parse().ok()))
            .collect();
        let live = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(
            ids.len(),
            live,
            "{name}: two live segments share an id: {names:?}"
        );
        // The outputs by the three readers, against one another.
        let mut read = 0usize;
        for n in names.iter().filter(|n| n.starts_with("par-")) {
            let path = d.join(n);
            let raw = std::fs::read(&path).unwrap();
            fn by<B: supdb::Bytes>(b: &supdb::Blob<B>) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
                (0..b.keys())
                    .map(|r| {
                        let k = b.key_at(r).unwrap().to_vec();
                        let mut vs = Vec::new();
                        b.read_all(&k, |v| vs.push(v.to_vec())).unwrap();
                        (k, vs)
                    })
                    .collect()
            }
            // SAFETY: the file is this test's, written above and not
            // written again while the mapping lives.
            let mapped =
                by(&supdb::Blob::open(unsafe { supdb::MmapBytes::open(&path) }.unwrap()).unwrap());
            let copying = by(&supdb::Blob::open(common::Copying(raw.clone())).unwrap());
            let sparse_blob = supdb::SparseBlob::open(supdb::VecBytes(raw)).unwrap();
            let mut sparse = Vec::new();
            sparse_blob
                .dictionary_walk(b"", None, |k, exts, tail| {
                    let mut vs = Vec::new();
                    sparse_blob
                        .read_exts(exts, tail, |v| vs.push(v.to_vec()))
                        .unwrap();
                    sparse.push((k.to_vec(), vs));
                    true
                })
                .unwrap();
            assert_eq!(mapped, copying, "{name}: {n}: mapped against copying");
            assert_eq!(mapped, sparse, "{name}: {n}: mapped against sparse");
            read += mapped.len();
        }
        assert!(read > 0, "{name}: premise: the outputs held keys");
        for (k, n) in &want {
            let got = db.read_all(k, vf(&mut |_| {})).unwrap();
            assert_eq!(got, *n, "{name}: key {k:02x?}");
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Two merges planned at one landing (`plan_merges`, one due range each
/// under `merge_bytes_cap`) run beside each other with ids of their own:
/// held at their start until both are in flight, the first over a range
/// whose new keys slice it into more outputs than a reservation of four
/// ids a part held, then let go together. No two segments share an id,
/// every key reads, and so does a reopen.
#[test]
fn two_merges_beside_each_other_take_ids_of_their_own() {
    let mut opts = capped(8 << 20, true);
    opts.seal_bytes = 1 << 20;
    opts.partition_bytes = Some(256 << 10);
    opts.merge_past_recs = false;
    opts.merge_bytes_cap = 1;
    opts.promote = false;
    opts.sync = SyncPolicy::EveryN(u32::MAX);
    opts.one_file = false;
    let d = scratch("dur-two-merges-ids");
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let mut want: BTreeMap<Vec<u8>, u64> = BTreeMap::new();
    let mut put = |db: &mut Db, keys: &mut Vec<Vec<u8>>, seed: u64| {
        let mut x = seed;
        for at in (1..keys.len()).rev() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            keys.swap(at, (x % (at as u64 + 1)) as usize);
        }
        for (i, k) in keys.iter().enumerate() {
            db.append(k, b"");
            *want.entry(k.clone()).or_default() += 1;
            if (i + 1).is_multiple_of(100) {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
    };
    let mut small: Vec<Vec<u8>> = (0u32..600_000)
        .map(|i| i.to_be_bytes()[1..].to_vec())
        .collect();
    put(&mut db, &mut small, 0x9e37_79b9);
    db.flush().unwrap();
    db.settle().unwrap();
    let parts = db.partition_ranges().len();
    assert!(parts > 8, "premise: the store split, {parts} partitions");
    // Dense keys inside two fences, each under one key of the first load.
    db.hold_merge_start(true);
    let mut dense: Vec<Vec<u8>> = Vec::new();
    for base in [[0u8, 0, 5], [5, 0, 0]] {
        for i in 0u32..80_000 {
            let mut k = base.to_vec();
            k.extend_from_slice(&i.to_be_bytes()[1..]);
            dense.push(k);
        }
    }
    let mut x = 0x1234_5678u64;
    let mut at = 0;
    while db.stats().merges_in_flight < 2 {
        assert!(at < 40, "premise: two merges in flight beside each other");
        let mut batch = dense.clone();
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        put(&mut db, &mut batch, x | 1);
        at += 1;
    }
    let held = db.stats().merges_in_flight;
    db.hold_merge_start(false);
    db.flush()
        .unwrap_or_else(|e| panic!("the flush after {held} merges held: {e}"));
    db.settle().unwrap();
    let names = seg_names(&d);
    let mut ids: Vec<u64> = names
        .iter()
        .filter_map(|n| n.get(4..12).and_then(|x| x.parse().ok()))
        .collect();
    let live = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), live, "two live segments share an id: {names:?}");
    for (k, n) in &want {
        assert_eq!(db.read_all(k, vf(&mut |_| {})).unwrap(), *n, "key {k:02x?}");
    }
    db.close().unwrap();
    let db = Db::open(&d, opts).unwrap();
    for (k, n) in &want {
        assert_eq!(
            db.read_all(k, vf(&mut |_| {})).unwrap(),
            *n,
            "after a reopen: key {k:02x?}"
        );
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store whose one largest record -- the longest key, one extent and
/// `inline_bytes` inline -- passes the key section's limit is refused where
/// it is made and where it is opened: a merge of such records could write
/// a key no output holds alone, which no cut ahead of a key helps, and
/// every flush and close after it answered the refusal over data that was
/// durable. Refused by its words, the directory left as found.
#[test]
fn a_records_limit_no_largest_record_fits_is_refused_at_create_and_open() {
    let listing = |d: &Path| -> Vec<(String, Vec<u8>)> {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(d)
            .unwrap()
            .flatten()
            .map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                (n, std::fs::read(e.path()).unwrap_or_default())
            })
            .collect();
        v.sort();
        v
    };
    let words = "past the key section's limit of 200 bytes";
    let d = scratch("dur-recs-limit-refused");
    let e = Db::create(&d, capped(200, false))
        .err()
        .expect("the create of a store no largest record fits");
    assert!(e.to_string().contains(words), "{e}");
    assert!(
        e.to_string().contains("inline_bytes 256"),
        "the refusal names the option: {e}"
    );
    assert_eq!(listing(&d), Vec::new(), "the refused create left files");
    // A store made under a limit that fits, opened under one that does not.
    let mut db = Db::create(&d, capped(72 << 10, false)).unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    db.close().unwrap();
    let before = listing(&d);
    let e = Db::open(&d, capped(200, false))
        .err()
        .expect("the open under a limit no largest record fits");
    assert!(e.to_string().contains(words), "{e}");
    assert_eq!(
        listing(&d),
        before,
        "the refused open changed the directory"
    );
    // The same limit with nothing inline is refused too: the longest key
    // and its extent alone pass it.
    let mut o = capped(200, false);
    o.inline_bytes = 0;
    let e = Db::open(&d, o).err().expect("the open with nothing inline");
    assert!(e.to_string().contains(words), "{e}");
    assert_eq!(listing(&d), before);
    let db = Db::open(&d, capped(72 << 10, false)).unwrap();
    assert_eq!(read_vec(&db, b"k"), vec![b"v".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A merge's cut ahead of a key under a cipher whose cache holds a
/// fraction of the store: the output the cut ends is finished before the
/// key is written, while the walk holds that key lent from the cache, and
/// the waits that rest the walk -- the output's envelope and its form file
/// (`MergeRest::unheld`) -- are owed to its next rest. Rested at the cut,
/// they let the cache evict the bytes the key stood in, and the merge
/// wrote another key in its place, outside the new output's fence. Every
/// key and value reads, and a scan of the store walks them in order.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_cut_under_a_cipher_whose_cache_holds_little_writes_the_key_it_cut_ahead_of() {
    let mut opts = base();
    opts.encryption = supdb::Encryption::Cipher(
        supdb::StoreCipher::new(Gcm::new(&[0x5a; 32]), Gcm::new).cache_bytes(16 << 10),
    );
    opts.seal_bytes = 8 << 10;
    opts.partition_bytes = Some(16 << 10);
    opts.l0_trigger = 2;
    opts.sync = SyncPolicy::EveryN(u32::MAX);
    // Seals many a round: each seal's pieces are cut at the fences that
    // stood as its table froze, a merge's cuts replace those fences two
    // kibibytes at a time, and a flush drains the pieces left over ranges
    // they were not cut at.
    let d = scratch("dur-cut-cipher-cache");
    let mut db = Db::create(&d, opts).unwrap();
    db.set_merge_cut_bytes(Some(2 << 10));
    let mut want: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    let mut x = 0x2545_f491_u64;
    for round in 0..4u32 {
        let mut keys: Vec<u32> = (0..3000).collect();
        for at in (1..keys.len()).rev() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            keys.swap(at, (x % (at as u64 + 1)) as usize);
        }
        for (i, k) in keys.into_iter().enumerate() {
            let key = format!("key-{k:08}-{}", "p".repeat(24)).into_bytes();
            let v = format!("{round}:{k}").into_bytes();
            db.append(&key, &v);
            want.entry(key).or_default().push(v);
            if (i + 1).is_multiple_of(50) {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap_or_else(|e| panic!("flush {round}: {e}"));
        db.settle().unwrap();
    }
    assert!(db.merge_cap_cuts() > 0, "premise: a merge cut an output");
    for (k, vs) in &want {
        assert_eq!(&read_vec(&db, k), vs, "key {}", String::from_utf8_lossy(k));
    }
    let mut seen: Vec<Vec<u8>> = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, _| {
            if seen.last().is_none_or(|l| l.as_slice() != k) {
                seen.push(k.to_vec());
            }
        }),
    )
    .unwrap();
    assert_eq!(
        seen,
        want.keys().cloned().collect::<Vec<_>>(),
        "the scan's keys"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A staged batch a `sync` commits under `EveryN` is marked readable only
/// after the policy's sync, where one is due, has returned
/// (`Db::commit_staged`): where that sync fails, the batch is dropped and
/// never read, and the `sync` answers the failure. Without the due sync the
/// batch is marked first and the call's own sync fails after it, a batch
/// read that its call answered as failed.
#[test]
fn a_staged_batch_whose_due_sync_fails_is_never_read() {
    let d = scratch("dur-staged-due-sync");
    let opts = Options {
        sync: SyncPolicy::EveryN(2),
        ..logged()
    };
    let mut db = Db::create(&d, opts).unwrap();
    db.append(b"a-first", b"A");
    db.commit().unwrap();
    assert!(db.wal_unsynced(), "premise: the first commit left unsynced");
    db.append(b"b-staged", b"B");
    db.fail_next_wal_sync();
    assert!(db.sync().is_err(), "the failed sync answered Ok");
    assert_eq!(
        read_vec(&db, b"b-staged"),
        Vec::<Vec<u8>>::new(),
        "a batch whose due sync failed was read"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The live table a landing installs, where the table it retires was
/// still the live one (a `sync` that handed it), is bound by its records
/// as a frozen or created one is (`MemTable::recs_bound`): with a seal's
/// bytes past what the key section's limit holds of the smallest records,
/// the table seals at the bound and no seal is refused.
#[test]
fn a_table_a_landing_installs_is_bound_by_its_records() {
    const CAP: usize = 8 << 20;
    // The segment work on a thread of its own, where a sync hands the
    // live table (`hand_tail`).
    let mut opts = capped(CAP, true);
    opts.seal_bytes = 2 << 20;
    opts.merge_past_recs = false;
    opts.adaptive_shape = true;
    opts.sync = SyncPolicy::EveryN(u32::MAX);
    let d = scratch("dur-landing-table-bound");
    let mut db = Db::create(&d, opts).unwrap();
    // An unordered table, handed by the sync and replaced by its landing.
    for k in [&b"z-handed"[..], b"y-handed"] {
        db.append(k, b"H");
    }
    db.commit().unwrap();
    let before = db.seal_waits().landing_tables;
    db.sync().unwrap();
    common::wait_past("the handed table's landing", before, || {
        db.seal_waits().landing_tables
    });
    assert_eq!(
        db.seal_waits().landing_tables - before,
        1,
        "premise: the landing installed the live table"
    );
    let mut keys: Vec<Vec<u8>> = vec![Vec::new()];
    keys.extend((0u8..=255).map(|b| vec![b]));
    keys.extend((0u32..600_000).map(|i| i.to_be_bytes()[1..].to_vec()));
    for (i, k) in keys.iter().enumerate() {
        db.append(k, b"");
        if i % 100 == 99 {
            db.commit().unwrap_or_else(|e| panic!("commit {i}: {e}"));
        }
    }
    db.commit().unwrap();
    db.flush().unwrap_or_else(|e| panic!("the flush: {e}"));
    db.settle().unwrap();
    let mut held = 0u64;
    for k in &keys {
        held += db.read_all(k, vf(&mut |_| {})).unwrap();
    }
    assert_eq!(held, keys.len() as u64, "every value reads");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The first table of a created store is bound by its records as every
/// later table is (`MemTable::recs_bound`): with a seal's bytes past what
/// the key section's limit holds of the smallest records, the table seals
/// at the bound and no seal is refused.
#[test]
fn a_created_stores_first_table_is_bound_by_its_records() {
    const CAP: usize = 8 << 20;
    let mut opts = capped(CAP, false);
    opts.seal_bytes = 2 << 20;
    opts.merge_past_recs = false;
    opts.sync = SyncPolicy::EveryN(u32::MAX);
    let d = scratch("dur-first-table-bound");
    let mut db = Db::create(&d, opts).unwrap();
    let mut keys: Vec<Vec<u8>> = vec![Vec::new()];
    keys.extend((0u8..=255).map(|b| vec![b]));
    keys.extend((0u32..600_000).map(|i| i.to_be_bytes()[1..].to_vec()));
    for (i, k) in keys.iter().enumerate() {
        db.append(k, b"");
        if i % 100 == 99 {
            db.commit().unwrap_or_else(|e| panic!("commit {i}: {e}"));
        }
    }
    db.commit().unwrap();
    db.flush().unwrap_or_else(|e| panic!("the flush: {e}"));
    db.settle().unwrap();
    let mut held = 0u64;
    for k in &keys {
        held += db.read_all(k, vf(&mut |_| {})).unwrap();
    }
    assert_eq!(held, keys.len() as u64, "every value reads");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A store kept in one file whose held log builds no frames
/// (`SyncPolicy::Unlogged`), a manifest slot's fdatasync failed after
/// a put: the failure is kept, no slot is written after it, and the
/// reopen holds what the slot that failed names, which the page cache
/// holds whole. Where that slot is the flush's seal of the put, it covers
/// the put (`SlotWrite::covered`) and the put reads back; where it is a
/// merge's, whose landing was held until the put was committed
/// (`Db::hold_merge_landing`), it covers the flush ahead alone, no frame
/// holds the put, and the reopen reads the value before it. Each
/// prediction from the watch is read beside the reopen's measurement.
#[test]
fn a_kept_slot_failure_with_no_frames_reopens_to_the_failed_slot() {
    a_kept_slot_failure_with_no_frames(false);
}

#[test]
fn a_kept_merge_slot_failure_with_no_frames_reopens_to_the_flush_ahead() {
    a_kept_slot_failure_with_no_frames(true);
}

fn a_kept_slot_failure_with_no_frames(merge: bool) {
    let tag = if merge { "merge" } else { "seal" };
    let d = scratch(&format!("dur-kept-slot-noframes-{tag}"));
    let opts = Options {
        one_file: true,
        sync: SyncPolicy::Unlogged,
        promote: false,
        // The flush's drain leaves its merge to the background, which a
        // held landing would otherwise park the flush behind.
        partition_on_flush: false,
        flush_schedules: true,
        ..common::defaults()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    assert!(
        db.stats().one.is_some(),
        "{tag}: premise: the store is kept in one file"
    );
    let writes: std::sync::Arc<std::sync::Mutex<Vec<supdb::db::SlotWrite>>> = Default::default();
    {
        let writes = writes.clone();
        db.watch_slot_writes(Some(std::sync::Arc::new(
            move |w: &supdb::db::SlotWrite| writes.lock().unwrap().push(*w),
        )));
    }
    for k in 0..2000u32 {
        db.append(key(k).as_bytes(), b"before");
    }
    db.commit().unwrap();
    db.hold_merge_landing(merge);
    db.flush().unwrap();
    if merge {
        wait_for("the merge's outputs written, its landing held", || {
            db.merge_waits_at_landing()
        });
    } else {
        db.settle().unwrap();
    }
    let ahead = db.next_seq();
    db.put(key(7).as_bytes(), b"after");
    db.commit().unwrap();
    let put_end = db.next_seq();
    let seen = writes.lock().unwrap().len();
    db.fail_next_slot_sync();
    db.hold_merge_landing(false);
    if merge {
        // The merge's slot written before the flush is asked, so the
        // flush's drain, which the segment work takes after the landing it
        // is in, writes none: whichever came first took the failure.
        common::wait_past("the merge's landing wrote its slot", seen as u64, || {
            writes.lock().unwrap().len() as u64
        });
    }
    let words = "a test failed this manifest slot's fdatasync";
    kept_for(
        db.flush(),
        words,
        &format!("{tag}: the flush after the put"),
    );
    kept_for(db.sync(), words, &format!("{tag}: a sync after it"));
    db.watch_slot_writes(None);
    let writes = writes.lock().unwrap().clone();
    let failed = *writes
        .last()
        .unwrap_or_else(|| panic!("{tag}: premise: the watch saw the slot that failed"));
    let held = failed.covered >= put_end;
    eprintln!(
        "{tag}: slot writes (seq, covered) {:?}; the flush ahead at {ahead}, the put's end \
         {put_end}; predicted the put held: {held}",
        writes
            .iter()
            .map(|w| (w.seq, w.covered))
            .collect::<Vec<_>>()
    );
    assert!(
        held || failed.covered <= ahead,
        "{tag}: the slot that failed covers {} of the put's {ahead}..{put_end}",
        failed.covered
    );
    assert_eq!(
        held,
        !merge,
        "{tag}: premise: the slot that failed is {}",
        if merge {
            "the merge's"
        } else {
            "the put's seal"
        }
    );
    drop(db);
    let db = Db::open(&d, opts).expect("the store opens over the failed slot");
    let got = read_vec(&db, key(7).as_bytes());
    eprintln!("{tag}: the put's key reads {got:?} after the reopen");
    let want: &[u8] = if held { b"after" } else { b"before" };
    assert_eq!(
        got,
        vec![want.to_vec()],
        "{tag}: the reopen holds what the slot that failed names"
    );
    for k in (0..2000u32).filter(|&k| k != 7) {
        assert_eq!(
            read_vec(&db, key(k).as_bytes()),
            vec![b"before".to_vec()],
            "{tag}: key {k}"
        );
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A creation asks the system which directories above the store's are there,
/// once each at most, and answers the system's error where it says nothing:
/// read as "not there", every answer refused sent the walk above the root
/// and round again until the memory was gone. Nothing is made.
#[test]
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
fn a_creation_that_may_not_ask_what_is_there_is_refused() {
    let root = scratch("may-not-ask");
    std::fs::create_dir_all(&root).unwrap();
    let d = root.join("a").join("store");
    let refused = std::thread::scope(|s| {
        s.spawn(|| {
            // Every ask of a path's attributes answers `EACCES`, on this
            // thread and those it starts.
            let op = |code, k, jt, jf| libc::sock_filter { code, jt, jf, k };
            let (answer, eacces) = (0x06, 0x0005_0000 | libc::EACCES as u32);
            let mut filter = [
                op(0x20, 0, 0, 0),
                op(0x15, libc::SYS_statx as u32, 1, 0),
                op(0x15, libc::SYS_newfstatat as u32, 0, 1),
                op(answer, eacces, 0, 0),
                op(answer, 0x7fff_0000, 0, 0),
            ];
            let prog = libc::sock_fprog {
                len: filter.len() as u16,
                filter: filter.as_mut_ptr(),
            };
            // SAFETY: the two calls read `prog` and the filter it points at,
            // which stand while they run, and change what this thread may
            // ask.
            unsafe {
                assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
                let rc = libc::syscall(libc::SYS_seccomp, 1, 0, &prog);
                assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
            }
            std::fs::metadata("/").expect_err("premise: the ask is refused");
            Db::create(&d, base()).map(drop)
        })
        .join()
        .unwrap()
    });
    let e = refused.expect_err("the system said nothing of the path");
    let mut under = std::error::Error::source(&e);
    let mut said = format!("{e}");
    while let Some(u) = under {
        said += &format!(": {u}");
        under = u.source();
    }
    assert!(said.contains("Permission denied"), "{said}");
    assert!(!root.join("a").exists(), "nothing made");
    drop(Db::create(&d, base()).unwrap());
    let _ = std::fs::remove_dir_all(&root);
}

/// A merge's inputs a cut brought back, beside an output that is damaged:
/// the open is refused and leaves the inputs, the one whole copy of the
/// merge's records. With the output whole they go.
#[test]
fn an_open_removes_no_merges_input_before_its_output_has_opened() {
    let d = scratch("dur-inputs-kept");
    let opts = Options {
        l0_trigger: 1000,
        publish_in_background: false,
        ..common::files(base())
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for part in 0..2 {
        for i in (0..200).rev() {
            db.put(key(i * 2 + part).as_bytes(), &[7; 100]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    let inputs = seg_names(&d);
    let kept = d.with_extension("kept");
    let _ = std::fs::remove_dir_all(&kept);
    std::fs::create_dir_all(&kept).unwrap();
    for n in &inputs {
        std::fs::copy(d.join(n), kept.join(n)).unwrap();
    }
    db.close().unwrap();
    let merging = Options {
        l0_trigger: 1,
        ..opts.clone()
    };
    let mut db = Db::open(&d, merging).unwrap();
    db.put(key(0).as_bytes(), &[7; 100]);
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.crash();
    let outputs = seg_names(&d);
    assert!(
        !inputs.is_empty() && inputs.iter().all(|n| !outputs.contains(n)),
        "premise: {inputs:?} merged into {outputs:?}"
    );
    for n in &inputs {
        std::fs::copy(kept.join(n), d.join(n)).unwrap();
    }
    let out = d.join(&outputs[0]);
    let whole = std::fs::read(&out).unwrap();
    let mut torn = whole.clone();
    torn[4096..8192].fill(0);
    std::fs::write(&out, &torn).unwrap();
    assert!(
        Db::open(&d, opts.clone()).is_err(),
        "premise: a damaged output is refused"
    );
    let left = seg_names(&d);
    assert!(inputs.iter().all(|n| left.contains(n)), "{left:?}");
    std::fs::write(&out, &whole).unwrap();
    let db = Db::open(&d, opts).unwrap();
    for i in 0..400 {
        assert_eq!(read_vec(&db, key(i).as_bytes()), [[7; 100]], "{i}");
    }
    assert_eq!(seg_names(&d), outputs, "nobody's segments go");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&kept);
}

/// A merge's inputs, left standing by a crash before their unlink, are the
/// one whole copy of its records where its output is damaged: at an open that
/// is to remove them a byte changed in any page of the output refuses the
/// store with its directory as found, or is one no record needs. In the
/// clear and under a cipher, the values held in the records and in blocks.
#[test]
fn an_open_removes_no_merges_input_before_its_output_has_read() {
    for (cipher, value) in [(false, 100), (false, 3000), (true, 100), (true, 3000)] {
        if cipher && cipher_arm().is_none() {
            continue;
        }
        for check in [supdb::KeyCheck::AtOpen, supdb::KeyCheck::AtFirstRead] {
            an_output_reads_before_its_inputs_go(cipher, value, check);
        }
    }
}

/// So with an output whose block table is damaged, which has no checksum of
/// its own, by damage that leaves every checksum there is standing: zeroes over
/// the file's end, one entry of the table, a block's lengths, how many blocks
/// there are, and where one lies, which without the blocks' checksums the
/// entry's own alone says. A merge of one block and of several, with the blocks' checksums
/// and without.
#[test]
fn an_open_removes_no_merges_input_over_an_output_whose_table_is_damaged() {
    for (n, blocks) in [(16u32, 1..2), (140, 6..8)] {
        for sums in [true, false] {
            for check in [supdb::KeyCheck::AtOpen, supdb::KeyCheck::AtFirstRead] {
                a_table_answers_for_its_records_before_the_inputs_go(n, &blocks, sums, check);
            }
        }
    }
}

fn a_table_answers_for_its_records_before_the_inputs_go(
    n: u32,
    blocks: &std::ops::Range<usize>,
    sums: bool,
    check: supdb::KeyCheck,
) {
    type Files = std::collections::BTreeMap<String, Vec<u8>>;
    let d = scratch("dur-inputs-table");
    let opts = |l0_trigger: usize| {
        let mut o = Options {
            l0_trigger,
            publish_in_background: false,
            key_check: check,
            ..common::files(base())
        };
        o.segment.checksums = sums;
        o
    };
    let files = || -> Files {
        std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect()
    };
    let lay = |to: &Files| {
        for n in files().keys() {
            std::fs::remove_file(d.join(n)).unwrap();
        }
        for (n, b) in to {
            std::fs::write(d.join(n), b).unwrap();
        }
    };
    let whole = |db: &Db| {
        (0..n).all(|i| {
            let mut read = Vec::new();
            db.read_all(key(i).as_bytes(), |v| read.push(v.to_vec()))
                .is_ok()
                && read == [vec![i as u8; 3000]]
        })
    };
    let mut db = Db::create(&d, opts(1000)).unwrap();
    for part in 0..2 {
        for i in (0..n / 2).rev() {
            let i = i * 2 + part;
            db.put(key(i).as_bytes(), &[i as u8; 3000]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    let mut inputs = files();
    inputs.retain(|n, _| n.ends_with(".sup") || n.ends_with(".oidx"));
    db.close().unwrap();
    let mut db = Db::open(&d, opts(1)).unwrap();
    db.put(key(0).as_bytes(), &[0; 3000]);
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    let merged = files();
    let what = format!("{n} records, checksums {sums}, {check:?}");
    let out: Vec<&String> = merged.keys().filter(|n| n.ends_with(".sup")).collect();
    assert!(
        !inputs.is_empty() && inputs.keys().all(|n| !merged.contains_key(n)) && out.len() == 1,
        "premise, {what}: the inputs merged into one: {out:?}"
    );
    let file = &merged[out[0]];
    let word = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().unwrap()) as usize;
    let table = word(48);
    let held = word(table + 8);
    assert!(blocks.contains(&held), "premise, {what}: {held} blocks");
    assert_eq!(
        table + 16 + 96 * held,
        file.len(),
        "premise, {what}: at the end"
    );
    let entry = table + 16 + 32 * (held / 2);
    let cut = 4096u32.to_le_bytes();
    let zeroed = |a: usize, b: usize| (a, vec![0; b - a]);
    let end = file.len();
    let mut damages = vec![
        ("the last sector", vec![zeroed(end - 512, end)]),
        ("the entry in the middle", vec![zeroed(entry, entry + 32)]),
        (
            "both its lengths",
            vec![(entry + 8, cut.to_vec()), (entry + 12, cut.to_vec())],
        ),
        (
            "one block fewer",
            vec![(table + 8, (held as u64 - 1).to_le_bytes().to_vec())],
        ),
        ("no block", vec![zeroed(table + 8, table + 16)]),
    ];
    // Where the blocks are several these are of their rows alone, which a
    // store without checksums does not read.
    if held == 1 || sums {
        damages.push(("the last 88 bytes", vec![zeroed(end - 88, end)]));
    }
    let places: Vec<(String, usize, i64)> =
        [("first", 0), ("middle", held / 2), ("last", held - 1)]
            .iter()
            .flat_map(|&(which, i)| {
                [1, 8, -8].map(|by| (format!("the {which} block moved by {by}"), i, by))
            })
            .collect();
    for (damage, i, by) in &places {
        let at = table + 16 + 32 * i;
        let off = (word(at) as u64).wrapping_add_signed(*by);
        damages.push((damage, vec![(at, off.to_le_bytes().to_vec())]));
    }
    for (damage, edits) in damages {
        let what = format!("{what}, {damage}");
        let mut torn = merged.clone();
        let file = torn.get_mut(out[0]).unwrap();
        for (at, bytes) in edits {
            file[at..at + bytes.len()].copy_from_slice(&bytes);
        }
        lay(&torn);
        if let Ok(db) = Db::open(&d, opts(1000)) {
            assert!(!whole(&db), "premise, {what}: a record the damage takes");
        }
        torn.extend(inputs.clone());
        lay(&torn);
        let e = match Db::open(&d, opts(1000)) {
            Ok(db) => panic!("{what}: opened, every record there: {}", whole(&db)),
            Err(e) => e.to_string(),
        };
        assert!(e.contains("were not removed"), "{what}: {e}");
        assert!(
            files() == torn,
            "{what}: the refused open changed the store"
        );
    }
    // As written, and as the release v0.1.0 wrote it, whose entries have no
    // checksum of their own: the flag clear and the row zero.
    let mut older = merged.clone();
    let file = older.get_mut(out[0]).unwrap();
    for i in 0..held {
        let flags = table + 16 + 32 * i + 24;
        assert_eq!(
            file[flags] & 8 != 0,
            !sums,
            "premise, {what}: an entry's own"
        );
        if !sums {
            file[flags] &= !8;
            file[table + 16 + 32 * held + 64 * i..][..4].fill(0);
        }
    }
    for whose in [&merged, &older] {
        let mut both = whose.clone();
        both.extend(inputs.clone());
        lay(&both);
        let db = Db::open(&d, opts(1000)).unwrap();
        assert!(whole(&db), "{what}");
        drop(db);
        let left = files();
        assert!(
            inputs.keys().all(|n| !left.contains_key(n)),
            "{what}: the inputs go once the output has read"
        );
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// The segments an open reads before it removes a merge's inputs are that
/// merge's outputs: the partitions beside them, written before or after, hold
/// none of the inputs' keys, and one of theirs that is damaged neither refuses
/// the open nor is read by it.
#[test]
fn an_open_reads_no_segment_that_holds_none_of_what_it_removes() {
    for cipher in [false, true] {
        if cipher && cipher_arm().is_none() {
            continue;
        }
        let d = scratch("dur-inputs-beside");
        let opts = || Options {
            l0_trigger: 1,
            seal_bytes: 256 << 10,
            partition_bytes: Some(256 << 10),
            publish_in_background: false,
            direct_ingest: false,
            ..common::files(match cipher {
                true => cipher_arm().expect("run where there is one").1,
                false => base(),
            })
        };
        let segment = |n: &str| (n.starts_with("x-") && !n.ends_with(".o")) || n.ends_with(".sup");
        let segs = || -> std::collections::BTreeMap<String, Vec<u8>> {
            std::fs::read_dir(&d)
                .unwrap()
                .map(|e| e.unwrap())
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .filter(|(n, _)| segment(n))
                .map(|(n, p)| (n, std::fs::read(p).unwrap()))
                .collect()
        };
        let mut db = Db::create(&d, opts()).unwrap();
        for i in 0..400 {
            db.put(key(i).as_bytes(), &[7; 3000]);
            if i % 50 == 49 {
                db.commit().unwrap();
            }
        }
        db.flush().unwrap();
        db.settle().unwrap();
        let before = segs();
        assert!(before.len() > 3, "premise: partitions: {}", before.len());
        // One of the middle written again.
        db.put(key(200).as_bytes(), &[8; 3000]);
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        db.crash();
        let after = segs();
        let new: Vec<&String> = after.keys().filter(|n| !before.contains_key(*n)).collect();
        let gone: Vec<&String> = before.keys().filter(|n| !after.contains_key(*n)).collect();
        assert_eq!(gone.len(), 1, "premise: one partition merged: {gone:?}");
        for n in &gone {
            std::fs::write(d.join(n), &before[*n]).unwrap();
        }
        // A byte of every other partition's values changed.
        for (n, b) in after.iter().filter(|(n, _)| before.contains_key(*n)) {
            let mut b = b.clone();
            let at = b.len() / 2;
            b[at] ^= 1;
            std::fs::write(d.join(n), b).unwrap();
        }
        let db = Db::open(&d, opts()).unwrap();
        let written: u64 = new.iter().map(|n| after[*n].len() as u64).sum();
        let read = db.seal_waits().open_read_whole;
        assert!(
            read <= written && read * 4 > written * 3,
            "cipher {cipher}: {read} bytes read before one input went, of {written} the merge wrote"
        );
        assert!(!d.join(gone[0]).exists(), "cipher {cipher}: the input goes");
        db.crash();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A segment's file, and an ordered index's, by its name.
fn is_segment(n: &str) -> bool {
    (n.starts_with("x-") && !n.ends_with(".o")) || n.ends_with(".sup")
}

fn is_index(n: &str) -> bool {
    n.ends_with(".o") || n.ends_with(".oidx")
}

fn inputs_kept(cipher: bool, check: supdb::KeyCheck, l0_trigger: usize) -> Options {
    Options {
        l0_trigger,
        publish_in_background: false,
        key_check: check,
        ..common::files(match cipher {
            true => cipher_arm().expect("run where there is one").1,
            false => base(),
        })
    }
}

fn inputs_keys(value: usize) -> u32 {
    match value {
        0..100 => 4000,
        100..1000 => 400,
        _ => 80,
    }
}

/// The store in `d` made to be the files `to`.
fn lay_files(d: &Path, to: &Files) {
    for n in files_of(d).keys() {
        std::fs::remove_file(d.join(n)).unwrap();
    }
    for (n, b) in to {
        std::fs::write(d.join(n), b).unwrap();
    }
}

/// A store's files by name, with their bytes (`files_of`).
type Files = BTreeMap<String, Vec<u8>>;

/// A store in `d` whose pieces merged into one segment, crashed, and a log
/// file of its first life retired beside it: the merge's inputs, the store's files without
/// them, and the segment's name.
fn merged_store(
    d: &Path,
    cipher: bool,
    value: usize,
    check: supdb::KeyCheck,
) -> (Files, Files, String) {
    let n = inputs_keys(value);
    let mut db = Db::create(d, inputs_kept(cipher, check, 1000)).unwrap();
    for part in 0..2 {
        for i in (0..n / 2).rev() {
            db.put(key(i * 2 + part).as_bytes(), &vec![7; value]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    let mut inputs = files_of(d);
    let log = inputs.iter().find(|(n, _)| n.starts_with("wal-"));
    let log = log.expect("a log file").1.clone();
    inputs.retain(|n, _| is_segment(n) || is_index(n));
    db.close().unwrap();
    let mut db = Db::open(d, inputs_kept(cipher, check, 1)).unwrap();
    db.put(key(0).as_bytes(), &vec![7; value]);
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.crash();
    let mut merged = files_of(d);
    merged.insert("spare-00000001".into(), log);
    let what = format!("cipher {cipher}, values of {value}, {check:?}");
    let out: Vec<&String> = merged.keys().filter(|n| is_segment(n)).collect();
    assert!(
        !inputs.is_empty() && inputs.keys().all(|n| !merged.contains_key(n)),
        "premise, {what}: the inputs merged into {out:?}"
    );
    assert_eq!(out.len(), 1, "premise, {what}: one output: {out:?}");
    let out = out[0].clone();
    (inputs, merged, out)
}

/// Under a cipher a chunk of the output that holds nothing but rows of the
/// blocks' checksums is read before the inputs go: no read of a value fails
/// by it, a block being held to its own checksum where its row is not lent.
#[test]
fn an_output_reads_to_its_last_checksum_row_before_its_inputs_go() {
    if cipher_arm().is_none() {
        return;
    }
    for check in [supdb::KeyCheck::AtOpen, supdb::KeyCheck::AtFirstRead] {
        last_rows_read_before_inputs_go(check);
    }
}

fn last_rows_read_before_inputs_go(check: supdb::KeyCheck) {
    let mut met = 0;
    for value in (2000..2600).step_by(8) {
        let d = scratch("dur-inputs-last-rows");
        let (inputs, merged, out) = merged_store(&d, true, value, check);
        // The rows stand last, sixty-four bytes a block, and the chunk's
        // tag behind them.
        let len = merged[&out].len();
        if (17..=80).contains(&(len % 4096)) {
            met += 1;
            let mut torn = merged.clone();
            torn.extend(inputs);
            let at = len - len % 4096;
            torn.get_mut(&out).unwrap()[at] ^= 1;
            lay_files(&d, &torn);
            let e = Db::open(&d, inputs_kept(true, check, 1000))
                .err()
                .unwrap_or_else(|| {
                    panic!("{check:?}, values of {value}: opened over byte {at} of {len}")
                })
                .to_string();
            assert!(e.contains("were not removed"), "values of {value}: {e}");
            assert!(
                files_of(&d) == torn,
                "values of {value}: the refused open changed the store"
            );
        }
        let _ = std::fs::remove_dir_all(&d);
    }
    assert!(met > 0, "premise: an output whose last chunk is rows");
}

/// An open that has nothing to hold a merge's output to reads none of it
/// before the inputs go: under `KeyCheck::Never`, and of plain blocks opened
/// with `SegmentOptions::checksums` off. The control reads it.
#[test]
fn an_open_reads_no_output_it_has_nothing_to_hold_to() {
    use supdb::KeyCheck::{AtOpen, Never};
    for (check, checksums, reads) in [
        (AtOpen, true, true),
        (Never, true, false),
        (AtOpen, false, false),
    ] {
        let d = scratch("dur-inputs-unheld");
        let value = 3000;
        let (inputs, merged, _) = merged_store(&d, false, value, check);
        let mut both = merged.clone();
        both.extend(inputs.clone());
        lay_files(&d, &both);
        let mut opts = inputs_kept(false, check, 1000);
        opts.segment.checksums = checksums;
        let db = Db::open(&d, opts).unwrap();
        let what = format!("{check:?}, checksums {checksums}");
        let read = db.seal_waits().open_read_whole;
        assert_eq!(read > 0, reads, "{what}: {read} bytes read");
        for i in 0..inputs_keys(value) {
            let mut n = 0;
            db.read_all(key(i).as_bytes(), |v| n += usize::from(v == vec![7; value]))
                .unwrap();
            assert_eq!(n, 1, "{what}: key {i}");
        }
        drop(db);
        let left = files_of(&d);
        assert!(
            inputs.keys().all(|n| !left.contains_key(n)),
            "{what}: the inputs go"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Under a cipher the read of a merge's output before its inputs go takes in
/// no ordered index: one that is damaged past what an open reads of it is
/// derived from its segment, whose records all read, and refuses no open.
#[test]
fn a_damaged_index_refuses_no_open_that_removes_a_merges_inputs() {
    if cipher_arm().is_none() {
        return;
    }
    for check in [supdb::KeyCheck::AtOpen, supdb::KeyCheck::AtFirstRead] {
        let d = scratch("dur-inputs-index-damaged");
        let value = 1;
        let (inputs, merged, out) = merged_store(&d, true, value, check);
        let index = format!("{out}.o");
        let len = merged[&index].len();
        assert!(len > 12 << 10, "premise: an index of {len} bytes");
        for at in (8 << 10..len).step_by(4096).chain([len - 1]) {
            let mut torn = merged.clone();
            torn.extend(inputs.clone());
            torn.get_mut(&index).unwrap()[at] ^= 1;
            lay_files(&d, &torn);
            let what = format!("{check:?}, byte {at} of {len}");
            let db = Db::open(&d, inputs_kept(true, check, 1000))
                .unwrap_or_else(|e| panic!("{what}: refused: {e}"));
            assert!(db.seal_waits().open_read_whole > 0, "{what}: read whole");
            for i in 0..inputs_keys(value) {
                let mut read = Vec::new();
                db.read_all(key(i).as_bytes(), |v| read.push(v.to_vec()))
                    .unwrap_or_else(|e| panic!("{what}: key {i}: {e}"));
                assert_eq!(read, [vec![7; value]], "{what}: key {i}");
            }
            drop(db);
            let left = files_of(&d);
            assert!(
                inputs.keys().all(|n| !left.contains_key(n)),
                "{what}: the inputs go"
            );
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

fn an_output_reads_before_its_inputs_go(cipher: bool, value: usize, check: supdb::KeyCheck) {
    let d = scratch("dur-inputs-kept-whole");
    let opts = |l0_trigger| inputs_kept(cipher, check, l0_trigger);
    let files = || files_of(&d);
    let lay = |to: &Files| lay_files(&d, to);
    let n = inputs_keys(value);
    let whole = |db: &Db| {
        (0..n).all(|i| {
            let mut read = Vec::new();
            db.read_all(key(i).as_bytes(), |v| read.push(v.to_vec()))
                .is_ok()
                && read == [vec![7; value]]
        })
    };
    let what = format!("cipher {cipher}, values of {value}, {check:?}");
    let (inputs, merged, out) = merged_store(&d, cipher, value, check);
    // A byte of each page, and the last of the file, whose page is short.
    let len = merged[&out].len();
    let places: Vec<usize> = (8..len).step_by(4096).chain([len - 1]).collect();
    let (mut refused, mut silent) = (0, 0);
    for &at in &places {
        let what = format!("{what}, byte {at} of {len}");
        let mut torn = merged.clone();
        torn.get_mut(&out).unwrap()[at] ^= 1;
        // Nothing to go: the reads answer for what the open left unread.
        lay(&torn);
        if let Ok(db) = Db::open(&d, opts(1000)) {
            assert_eq!(db.seal_waits().open_read_whole, 0, "{what}: none is to go");
            silent += usize::from(!whole(&db));
        }
        torn.extend(inputs.clone());
        lay(&torn);
        match Db::open(&d, opts(1000)) {
            Ok(db) => assert!(whole(&db), "{what}: opened, a record lost with the inputs"),
            Err(e) => {
                let e = e.to_string();
                assert!(e.contains("were not removed"), "{what}: {e}");
                refused += 1;
                assert!(
                    files() == torn,
                    "{what}: the refused open changed the store"
                );
            }
        }
    }
    assert!(
        refused * 4 > places.len() * 3,
        "premise, {what}: {refused} of {}",
        places.len()
    );
    // The one form whose every page an open reads whatever it removes.
    let read_whole = !cipher && value < 1000 && check == supdb::KeyCheck::AtOpen;
    assert!(
        read_whole || silent > 0,
        "premise, {what}: an open that removes nothing leaves pages unread"
    );
    let mut both = merged.clone();
    both.extend(inputs.clone());
    lay(&both);
    let db = Db::open(&d, opts(1000)).unwrap();
    assert!(whole(&db), "{what}");
    let (read, len) = (db.seal_waits().open_read_whole, len as u64);
    let held = cipher || value > 1000;
    assert!(
        read <= len && (read * 4 > len * 3) == held && (read > 0) == held,
        "{what}: {read} bytes read of an output of {len}"
    );
    drop(db);
    let mut left = files();
    left.retain(|n, _| is_segment(n) || is_index(n));
    assert!(
        inputs.keys().all(|n| !left.contains_key(n)),
        "{what}: the inputs go once the output has read"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// What a creation by the release v0.1.0 left that was killed ahead of its
/// first slot, which made no temp name to say so: no store to an open, and
/// taken by a creation. With a byte of a store's in any of its files it is
/// a store, refused by the creation and left as found.
#[test]
fn a_creation_v010_never_finished_is_no_store() {
    #[cfg(all(feature = "cipher", target_os = "linux"))]
    let sealed: &[bool] = &[false, true];
    #[cfg(not(all(feature = "cipher", target_os = "linux")))]
    let sealed: &[bool] = &[false];
    for (one_file, sealed) in [false, true]
        .into_iter()
        .flat_map(|o| sealed.iter().map(move |&s| (o, s)))
    {
        #[cfg_attr(
            not(all(feature = "cipher", target_os = "linux")),
            allow(unused_mut, reason = "a cipher is set on Linux alone")
        )]
        let mut opts = Options { one_file, ..base() };
        #[cfg(all(feature = "cipher", target_os = "linux"))]
        if sealed {
            opts.encryption = Encryption::Cipher(StoreCipher::new(Gcm::new(&[0x5a; 32]), Gcm::new));
        }
        let d = scratch(&format!("dur-bare-create-{one_file}-{sealed}"));
        Db::create(&d, opts.clone()).unwrap().crash();
        for n in ["manifest", "manifest.alt"] {
            std::fs::remove_file(d.join(n)).unwrap();
        }
        let made: Vec<String> = common::store_names(&d);
        assert!(made.contains(&"wal-00000000".to_string()), "{made:?}");
        assert_eq!(made.contains(&"store.one".to_string()), one_file);
        assert_eq!(made.contains(&"supdb.cipher".to_string()), sealed);
        // Where the log's page 0 begins: behind the file's own header, whose
        // sealed form is longer.
        let first = std::fs::read(d.join("wal-00000000")).unwrap();
        let page = first.windows(4).position(|w| w == b"SUPG").expect("paged");
        assert_eq!(page > 8, sealed);
        let state = |what: &str| {
            let c = scratch(&format!("dur-bare-{one_file}-{sealed}-{what}"));
            std::fs::create_dir_all(&c).unwrap();
            for n in &made {
                std::fs::copy(d.join(n), c.join(n)).unwrap();
            }
            c
        };
        for what in ["log", "slot", "prewritten", "no-log", "mark"] {
            let c = state(what);
            let log = c.join("wal-00000000");
            match what {
                "slot" => std::fs::write(c.join("manifest"), []).unwrap(),
                "prewritten" => {
                    let mut b = std::fs::read(&log).unwrap();
                    b.resize(1 << 18, 0);
                    std::fs::write(&log, b).unwrap();
                }
                "mark" => std::fs::write(c.join("dir-lost"), []).unwrap(),
                "no-log" => std::fs::write(&log, []).unwrap(),
                _ => {}
            }
            let e = Db::open(&c, opts.clone()).err().expect(what);
            assert_eq!(e.kind(), supdb::ErrorKind::NoStore, "{what}: {e}");
            let mut db = Db::create(&c, opts.clone()).expect(what);
            db.put(b"k", b"v");
            db.commit().unwrap();
            db.close().unwrap();
            let db = Db::open(&c, opts.clone()).unwrap();
            assert_eq!(read_vec(&db, b"k"), [b"v".to_vec()], "{what}");
            drop(db);
            let _ = std::fs::remove_dir_all(&c);
        }
        // A log whose page says that something in it was durable, and holds
        // nothing: its frames were lost.
        let c = state("word");
        let log = c.join("wal-00000000");
        let mut b = std::fs::read(&log).unwrap();
        b[page + 4] ^= 1;
        std::fs::write(&log, &b).unwrap();
        let e = Db::create(&c, opts.clone()).err().expect("word");
        assert!(e.to_string().contains("holds a store"), "word: {e}");
        assert_eq!(std::fs::read(&log).unwrap(), b, "word: left");
        let _ = std::fs::remove_dir_all(&c);
        let files = [
            "wal-00000000",
            "direct-00000000.tmp",
            "manifest",
            "store.one",
        ];
        for n in files.into_iter().filter(|n| one_file || *n != "store.one") {
            let c = state(&format!("held-{n}"));
            let mut b = std::fs::read(c.join(n)).unwrap_or_default();
            b.push(1);
            std::fs::write(c.join(n), &b).unwrap();
            let e = Db::create(&c, opts.clone()).err().expect(n);
            assert!(e.to_string().contains("holds a store"), "{n}: {e}");
            assert_eq!(std::fs::read(c.join(n)).unwrap(), b, "{n}: left");
            let _ = std::fs::remove_dir_all(&c);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
