//! `Db::checkpoint`: a store as of the call made a store of its own.
//!
//! What a checkpoint is held to: it reads back exactly what the store read
//! at the call -- every commit before it, what was staged committed with
//! it, nothing after -- whatever the store held unsealed, in a direct run or
//! in flight at the time; it is opened beside the live store, under a lock
//! of its own, and neither sees what the other writes after; it outlives
//! the merges that retire the segments the two share; and its path is
//! absent or a whole store at every instant, so a path that exists is
//! refused and a half-made one is never left under the name.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use supdb::{Db, Options};

mod common;
use common::{kv, seg_names, vf};

/// A fresh directory for a store, and beside it the path a checkpoint of
/// it goes to, which does not exist.
fn dirs(name: &str) -> (PathBuf, PathBuf) {
    let root = common::scratch(&format!("checkpoint-{name}"));
    std::fs::create_dir_all(root.join("store")).unwrap();
    (root.join("store"), root.join("checkpoint"))
}

fn root_of(store: &Path) -> &Path {
    store.parent().unwrap()
}

/// Every key and value a scan of the whole store answers, in order.
fn dump(db: &Db) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| out.push((k.to_vec(), v.to_vec()))),
    )
    .unwrap();
    out
}

fn values(db: &Db, key: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    db.read_all(key, vf(&mut |v| out.push(v.to_vec()))).unwrap();
    out
}

fn key(i: u32) -> Vec<u8> {
    format!("key-{i:06}").into_bytes()
}

/// Options that seal and merge at a few tens of kilobytes, so a store of a
/// few thousand keys has partitions, pieces and merges; the segment work on
/// a thread of its own or inline.
fn small(background: bool) -> Options {
    Options {
        seal_bytes: 32 << 10,
        partition_bytes: Some(32 << 10),
        l0_trigger: 2,
        publish_in_background: background,
        ..common::machine_options()
    }
}

/// A store with every kind of thing a checkpoint has to carry: an ordered
/// stretch (a direct run), a shuffled one (the log and the memtable),
/// keys with several values, deletes, replaced values, sealed segments
/// behind them and a last batch still unsealed.
fn a_store_with_everything(d: &Path, opts: Options) -> Db {
    let mut db = Db::create(d, opts).unwrap();
    for i in 0..3000u32 {
        db.append(&key(i), format!("v{i}").as_bytes());
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    // Shuffled, below and among the ordered keys, with second values.
    for j in 0..2000u32 {
        let i = (j * 7919) % 3000;
        db.append(&key(i), format!("w{j}").as_bytes());
        if j % 300 == 299 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    for i in (0..3000u32).step_by(7) {
        db.delete(&key(i));
    }
    for i in (3..3000u32).step_by(11) {
        db.put(&key(i), b"replaced");
    }
    db.commit().unwrap();
    // Unsealed at the call: a batch in the memtable, and keys above the
    // store's greatest in a run of ordered ingest.
    for i in 3000..3200u32 {
        db.append(&key(i), b"tail");
    }
    db.commit().unwrap();
    db
}

#[test]
fn a_checkpoint_reads_what_the_store_read_at_the_call_and_is_a_store_of_its_own() {
    for background in [true, false] {
        let (d, c) = dirs(&format!("whole-{background}"));
        let mut db = a_store_with_everything(&d, small(background));
        // Staged and not committed: a checkpoint commits it, as a flush
        // does, so it is in both stores.
        db.append(b"staged", b"at the call");
        db.checkpoint(&c).unwrap();
        let at_call = dump(&db);
        assert!(
            at_call.iter().any(|(k, _)| k == b"staged"),
            "what was staged is committed by the checkpoint"
        );
        assert_eq!(values(&db, &key(0)), Vec::<Vec<u8>>::new(), "a deleted key");
        assert_eq!(values(&db, &key(3)), vec![b"replaced".to_vec()]);
        assert_eq!(values(&db, &key(3100)), vec![b"tail".to_vec()]);

        // The store runs on: new keys, a delete and a replacement of keys
        // the checkpoint holds, and a drain that seals them.
        for i in 5000..5400u32 {
            db.append(&key(i), b"after");
        }
        db.delete(&key(1));
        db.put(&key(2), b"after");
        db.commit().unwrap();
        db.flush().unwrap();

        // Opened beside the live store, under its own lock.
        let mut ck = Db::open(&c, small(background)).unwrap();
        assert_eq!(dump(&ck), at_call, "background {background}");
        assert_eq!(values(&ck, &key(5000)), Vec::<Vec<u8>>::new());
        assert_eq!(
            ck.count(&key(1)).unwrap(),
            values(&ck, &key(1)).len() as u64
        );
        assert!(!values(&ck, &key(1)).is_empty(), "deleted after the call");
        assert_ne!(values(&ck, &key(2)), vec![b"after".to_vec()]);
        assert_eq!(ck.unsealed_keys(), 0, "a checkpoint has no log to replay");

        // And written on its own: the live store sees none of it.
        ck.append(b"only-in-the-checkpoint", b"x");
        ck.delete(&key(4));
        ck.commit().unwrap();
        ck.close().unwrap();
        let ck = Db::open(&c, small(background)).unwrap();
        assert_eq!(values(&ck, b"only-in-the-checkpoint"), vec![b"x".to_vec()]);
        assert!(values(&ck, &key(4)).is_empty());
        assert!(values(&db, b"only-in-the-checkpoint").is_empty());
        assert!(!values(&db, &key(4)).is_empty());
        assert_eq!(values(&db, &key(5000)), vec![b"after".to_vec()]);
        assert_eq!(values(&db, &key(2)), vec![b"after".to_vec()]);
        drop(ck);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(root_of(&d));
    }
}

/// A checkpoint opened beside its live store, which has every file of both
/// mapped, copies none: each ordered index is the live store's file before
/// the open and after it, and none is made again.
#[test]
fn a_checkpoint_opened_beside_its_store_shares_every_ordered_index_still() {
    let (d, c) = dirs("shares-indexes");
    let opts = common::files(small(true));
    let mut db = a_store_with_everything(&d, opts.clone());
    db.checkpoint(&c).unwrap();
    let ords = |at: &Path| {
        let mut v = Vec::new();
        for e in std::fs::read_dir(at).unwrap() {
            let e = e.unwrap();
            let n = e.file_name().into_string().unwrap();
            if n.starts_with("ord-") {
                v.push((n, e.metadata().unwrap().ino()));
            }
        }
        v.sort();
        v
    };
    let linked = ords(&c);
    let live = ords(&d);
    assert!(linked.len() >= 2, "premise: {linked:?}");
    assert!(linked.iter().all(|o| live.contains(o)), "{linked:?}");
    let ck = Db::open(&c, opts).unwrap();
    assert_eq!(dump(&ck), dump(&db));
    assert_eq!(ck.ord_rebuilt(), 0);
    assert_eq!(ords(&c), linked, "opened");
    drop(ck);
    assert_eq!(ords(&c), linked, "and closed");
    drop(db);
    let _ = std::fs::remove_dir_all(root_of(&d));
}

#[test]
fn a_checkpoint_shares_its_segments_and_outlives_the_merges_that_retire_them() {
    let (d, c) = dirs("outlives");
    // One inode under two names: a store of files (`common::files`).
    let mut db = a_store_with_everything(&d, common::files(small(true)));
    db.checkpoint(&c).unwrap();
    let at_call = dump(&db);
    let shared = seg_names(&c);
    assert!(shared.len() >= 2, "a store of several segments: {shared:?}");
    // On one filesystem a segment is linked, not copied: one inode under
    // both names, and the store's files all there under the checkpoint's.
    for name in &shared {
        let (a, b) = (
            std::fs::metadata(d.join(name)).unwrap(),
            std::fs::metadata(c.join(name)).unwrap(),
        );
        assert_eq!((a.dev(), a.ino()), (b.dev(), b.ino()), "{name} is one file");
        assert!(a.nlink() >= 2, "{name} has both names");
    }
    // The store rewrites itself: every key replaced, round after round,
    // drained and settled, until none of the segments the checkpoint
    // shares is the store's any more.
    let t = std::time::Instant::now();
    let mut round = 0u32;
    while shared.iter().any(|n| d.join(n).exists()) {
        assert!(
            t.elapsed().as_secs() < 60,
            "the store's merges never retired {:?}",
            shared
                .iter()
                .filter(|n| d.join(n).exists())
                .collect::<Vec<_>>()
        );
        for i in 0..3200u32 {
            db.put(&key(i), format!("round-{round}").as_bytes());
            if i % 400 == 399 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        round += 1;
    }
    db.close().unwrap();
    // The checkpoint's names are the last on those files, and it reads
    // what the store read at the call.
    for name in &shared {
        assert_eq!(
            std::fs::metadata(c.join(name)).unwrap().nlink(),
            1,
            "{name}"
        );
    }
    let ck = Db::open(&c, small(true)).unwrap();
    assert_eq!(dump(&ck), at_call);
    drop(ck);
    // And the other way: the checkpoint removed, the store is whole.
    std::fs::remove_dir_all(&c).unwrap();
    let db = Db::open(&d, small(true)).unwrap();
    assert_eq!(
        values(&db, &key(10)),
        vec![format!("round-{}", round - 1).into_bytes()]
    );
    drop(db);
    let _ = std::fs::remove_dir_all(root_of(&d));
}

#[test]
fn a_checkpoint_at_a_path_that_exists_is_refused_and_nothing_changes() {
    let (d, c) = dirs("exists");
    let mut db = a_store_with_everything(&d, small(true));
    db.flush().unwrap();
    db.settle().unwrap();
    // The form files a forced form builds behind the landings joined too,
    // as the stride switch has it (`common::options`): a build in flight
    // renames its temp name over the listing below.
    db.zpages_settle().unwrap();
    let before = dump(&db);
    let files = |p: &Path| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(p)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    let store_files = files(&d);
    // An empty directory, a file, a dangling link and a store are each a
    // path that exists.
    std::fs::create_dir(&c).unwrap();
    let file = root_of(&d).join("a-file");
    std::fs::write(&file, b"x").unwrap();
    let dangling = root_of(&d).join("dangling");
    std::os::unix::fs::symlink(root_of(&d).join("nowhere"), &dangling).unwrap();
    for dest in [&c, &file, &dangling, &d] {
        let e = db.checkpoint(dest).unwrap_err();
        assert_eq!(e.kind(), supdb::ErrorKind::Exists, "{dest:?}: {e}");
    }
    assert_eq!(
        files(&c),
        Vec::<String>::new(),
        "the directory was left as it was"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"x");
    assert_eq!(
        files(&d),
        store_files,
        "a refused checkpoint did not drain the store"
    );
    assert_eq!(dump(&db), before);
    // A path with no parent to be made in fails, and leaves nothing.
    let orphan = root_of(&d).join("no-such-parent").join("checkpoint");
    assert!(db.checkpoint(&orphan).is_err());
    assert!(!root_of(&d).join("no-such-parent").exists());
    assert_eq!(dump(&db), before);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(root_of(&d));
}

#[test]
fn a_checkpoint_left_half_made_is_never_under_its_name_and_the_next_removes_it() {
    let (d, c) = dirs("half");
    let mut db = a_store_with_everything(&d, small(true));
    // What a crash inside a checkpoint leaves: the directory it was being
    // built in, under its temp name, with some of a store's segments and
    // no manifest -- which under the checkpoint's own name an open would
    // take for a store of exactly those segments.
    let half = root_of(&d).join("checkpoint.checkpoint-tmp");
    std::fs::create_dir(&half).unwrap();
    std::fs::write(
        half.join("seg-00000099-0000000000000001.sup"),
        b"half a segment",
    )
    .unwrap();
    assert!(!c.exists(), "nothing is under the checkpoint's name");
    assert!(Db::open(&c, small(true)).is_err());
    db.checkpoint(&c).unwrap();
    assert!(!half.exists(), "the half-made directory is gone");
    assert!(!c.join("seg-00000099-0000000000000001.sup").exists());
    let ck = Db::open(&c, small(true)).unwrap();
    assert_eq!(dump(&ck), dump(&db));
    drop(ck);
    // A second checkpoint to another name, of the same store.
    let c2 = root_of(&d).join("checkpoint-2");
    db.append(b"between", b"the two");
    db.commit().unwrap();
    db.checkpoint(&c2).unwrap();
    let ck2 = Db::open(&c2, small(true)).unwrap();
    assert_eq!(values(&ck2, b"between"), vec![b"the two".to_vec()]);
    let ck = Db::open(&c, small(true)).unwrap();
    assert!(values(&ck, b"between").is_empty());
    drop((ck, ck2));
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(root_of(&d));
}

/// A checkpoint beside a handle that writes, its put landing in the table
/// the flush leaves live: the checkpoint holds every write made before the
/// call, the handle's and the writer's, and not the one made during it,
/// which the store keeps. In a store every table of which is shared, and in
/// one that shares a table for the handle that asks.
#[test]
fn a_checkpoint_beside_a_handle_that_writes_is_of_what_stood_at_the_call() {
    let shapes = [
        Options {
            atomicity: supdb::Atomicity::Write,
            shared_writers: true,
            scan_block_cache: false,
            upkeep: supdb::Upkeep::Inline,
            direct_ingest: false,
            ..common::machine_options()
        },
        Options {
            atomicity: supdb::Atomicity::Write,
            ..common::machine_options()
        },
    ];
    for (shape, o) in shapes.into_iter().enumerate() {
        let o = Options {
            sync: supdb::SyncPolicy::Unlogged,
            ..o
        };
        let (d, dest) = dirs(&format!("handles-{shape}"));
        let mut db = Db::create(&d, o.clone()).unwrap();
        for i in 0..2000 {
            db.append(&key(i), b"writer");
        }
        db.commit().unwrap();
        let r = db.reader().unwrap();
        for i in 2000..2100 {
            while !r.put(&key(i), b"handle").unwrap() {
                db.commit().unwrap();
            }
        }
        db.put(b"staged", b"writer");
        let look = db.reader().unwrap();
        look.hold_drain_ask(true);
        let made = std::thread::scope(|s| {
            let made = s.spawn(|| db.checkpoint(&dest));
            common::wait_for("the flush to stand past its freeze", || {
                look.drain_ask_held()
            });
            let put = r.put(b"during", b"handle");
            look.hold_drain_ask(false);
            look.release_drain_ask();
            assert!(put.unwrap(), "{shape}: the premise, a put inside the call");
            made.join().unwrap()
        });
        made.unwrap_or_else(|e| panic!("{shape}: {:?}: {e}", e.kind()));
        assert!(db.unsealed_keys() > 0, "{shape}: the put stands unsealed");
        let mut want = dump(&db);
        assert_eq!(want.len(), 2102, "{shape}");
        want.retain(|(k, _)| k != b"during");
        let ck = Db::open(&dest, o).unwrap();
        assert_eq!(ck.unsealed_keys(), 0, "{shape}: a checkpoint has no log");
        assert_eq!(dump(&ck), want, "{shape}");
        drop((ck, r, look, db));
        let _ = std::fs::remove_dir_all(root_of(&d));
    }
}

/// A second checkpoint to a path one is being made at is refused, naming
/// it, and touches nothing of the first's: the first holds the `LOCK` of
/// the directory it builds in, held here by the test in its place.
#[test]
fn a_checkpoint_beside_another_to_its_path_is_refused_and_leaves_it_alone() {
    let (d, c) = dirs("beside");
    let mut db = a_store_with_everything(&d, small(true));
    let tmp = checkpoint_tmp(&c);
    std::fs::create_dir(&tmp).unwrap();
    std::fs::write(tmp.join("theirs"), b"the other's file").unwrap();
    let lock = std::fs::File::create(tmp.join("LOCK")).unwrap();
    lock.try_lock().unwrap();
    let e = db.checkpoint(&c).unwrap_err();
    assert_eq!(e.kind(), supdb::ErrorKind::Locked, "{e}");
    assert!(e.to_string().contains("is being made elsewhere"), "{e}");
    assert!(!c.exists());
    assert_eq!(
        std::fs::read(tmp.join("theirs")).unwrap(),
        b"the other's file"
    );
    // Given up, as a death gives it up: a leftover, removed.
    drop(lock);
    db.checkpoint(&c).unwrap();
    assert!(!tmp.exists() && !c.join("theirs").exists());
    let ck = Db::open(&c, small(true)).unwrap();
    assert_eq!(dump(&ck), dump(&db));
    drop(ck);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(root_of(&d));
}

/// A checkpoint made inside the store's own directory is no file of the
/// store's: the store reopens as it was, in files and in one file, and the
/// checkpoint is a store beside it.
#[test]
fn a_checkpoint_inside_the_stores_directory_is_no_part_of_the_store() {
    for one_file in [false, true] {
        let (d, _) = dirs(&format!("inside-{one_file}"));
        let opts = || Options {
            one_file,
            ..small(true)
        };
        let mut db = a_store_with_everything(&d, opts());
        let c = d.join("backup");
        db.checkpoint(&c).unwrap();
        let held = dump(&db);
        drop(db);
        let db = Db::open(&d, opts()).unwrap();
        assert_eq!(dump(&db), held, "one file {one_file}");
        let ck = Db::open(&c, small(true)).unwrap();
        assert_eq!(dump(&ck), held, "one file {one_file}: the checkpoint");
        drop((ck, db));
        let _ = std::fs::remove_dir_all(root_of(&d));
    }
}

/// A checkpoint carries on from the store's sequence, which its manifest
/// records as the store's does. Two things read it. The pieces over one
/// range order by the sequence their names carry, so a piece the
/// checkpoint seals has to be named above the ones it was made with, or a
/// read takes the older piece's value for the newest. And a replay skips
/// the records a manifest covers, so the checkpoint's log has to number
/// its records above what its segments' names cover, or a commit made in
/// the checkpoint is skipped at the open after a crash. The store here
/// keeps its pieces unmerged, so the checkpoint is made of pieces.
#[test]
fn a_checkpoint_carries_on_from_the_stores_sequence() {
    let (d, c) = dirs("sequence");
    let opts = || Options {
        seal_bytes: 16 << 10,
        compact: false,
        ..common::machine_options()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    for round in 0..4u32 {
        for j in 0..600u32 {
            // Shuffled, so the batches go through the log and every seal
            // leaves a piece over the whole range.
            let i = (j * 7919 + round) % 600;
            db.put(&key(i), format!("round-{round}").as_bytes());
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    db.checkpoint(&c).unwrap();
    assert!(
        seg_names(&c).len() >= 4,
        "a checkpoint of unmerged pieces: {:?}",
        seg_names(&c)
    );
    db.close().unwrap();

    let mut ck = Db::open(&c, opts()).unwrap();
    for i in 0..600u32 {
        ck.put(&key(i), b"in the checkpoint");
    }
    ck.commit().unwrap();
    ck.flush().unwrap();
    for i in 0..600u32 {
        assert_eq!(
            values(&ck, &key(i)),
            vec![b"in the checkpoint".to_vec()],
            "key {i} after the checkpoint's own seal"
        );
    }
    // Committed and not sealed, then the process gone: the log replays it.
    ck.append(b"after-the-seal", b"replayed");
    ck.put(&key(7), b"replayed");
    ck.commit().unwrap();
    ck.crash();
    let ck = Db::open(&c, opts()).unwrap();
    assert_eq!(values(&ck, b"after-the-seal"), vec![b"replayed".to_vec()]);
    assert_eq!(values(&ck, &key(7)), vec![b"replayed".to_vec()]);
    for i in (0..600u32).filter(|&i| i != 7) {
        assert_eq!(
            values(&ck, &key(i)),
            vec![b"in the checkpoint".to_vec()],
            "key {i} after the reopen"
        );
    }
    drop(ck);
    let _ = std::fs::remove_dir_all(root_of(&d));
}

/// The stores here read the memory of the machine (`machine_options`): the
/// room a table is given (`room_top`) is the reading's, less what this
/// process holds, or none where the others hold too much, and never the one
/// a stated memory gives, which only the kernel's part and a block are taken off.
/// A store that read no memory at all gives no top either, and is told apart by
/// its count of readings.
#[cfg(target_os = "linux")]
#[test]
fn the_stores_here_read_the_machines_memory() {
    let top = |name: &str, o: Options| {
        let (d, _) = dirs(name);
        let db = Db::create(&d, o).unwrap();
        let census = db.memory_census();
        let get = |name: &str| census.iter().find(|(k, _)| k == name).map(|t| t.1);
        // A census leaves a nought out.
        assert!(
            get("room_reads_n").is_some(),
            "{name}: a room was read: {census:?}"
        );
        let top = get("room_top").unwrap_or(0);
        drop(db);
        let _ = std::fs::remove_dir_all(root_of(&d));
        top
    };
    let stated = top("room-stated", common::options());
    // A twentieth of it is the kernel's, and a block is held back for the
    // table that comes to its top.
    let room = (common::ROOM - common::ROOM / 20 - (4 << 20)) / 3;
    assert_eq!(stated, room, "the room of a stated memory");
    assert_ne!(top("room-read", small(true)), stated, "the memory is read");
    assert_ne!(
        top("room-read-inline", small(false)),
        stated,
        "the memory is read"
    );
}

#[test]
fn a_checkpoint_of_an_empty_store_is_an_empty_store() {
    let (d, c) = dirs("empty");
    let mut db = Db::create(&d, common::machine_options()).unwrap();
    db.checkpoint(&c).unwrap();
    let mut ck = Db::open(&c, common::machine_options()).unwrap();
    assert_eq!(dump(&ck), Vec::new());
    ck.append(b"k", b"v");
    ck.commit().unwrap();
    assert_eq!(values(&ck, b"k"), vec![b"v".to_vec()]);
    assert!(values(&db, b"k").is_empty());
    drop(ck);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(root_of(&d));
}

/// Where the checkpoint's path is on another filesystem a link is refused
/// and every file is copied, each copy synced under the temp name before
/// the directory is: `/dev/shm` is one wherever it is a mount of its own,
/// which is every Linux host the checks run on, and a host where it is not
/// fails here, since the test would hold nothing there. Linux alone, which
/// has `/dev/shm`.
#[cfg(target_os = "linux")]
#[test]
fn a_checkpoint_on_another_filesystem_is_a_copy() {
    let (d, _) = dirs("copy");
    let shm = Path::new("/dev/shm");
    let other = shm.is_dir()
        && std::fs::metadata(shm).unwrap().dev() != std::fs::metadata(&d).unwrap().dev();
    assert!(
        other,
        "no second filesystem at /dev/shm beside {}: the copy cannot be tested on this host",
        d.display()
    );
    let c = common::scratch_name_in(shm, "checkpoint-copy");
    // Each file under its name in both directories: a store of files.
    let mut db = a_store_with_everything(&d, common::files(small(true)));
    let _ = Db::trace_dir_io(shm, true);
    db.checkpoint(&c).unwrap();
    let rec = Db::trace_dir_io(shm, false);
    let at_call = dump(&db);
    let tmp = checkpoint_tmp(&c);
    let tmp_sync = rec
        .iter()
        .position(|(w, p)| *w == "sync_dir" && p == &tmp)
        .unwrap_or_else(|| panic!("the temp name's directory was not synced: {rec:?}"));
    for name in seg_names(&c) {
        let synced = rec
            .iter()
            .position(|(w, p)| *w == "sync_file" && p == &tmp.join(&name));
        assert!(
            synced.is_some_and(|i| i < tmp_sync),
            "{name}'s copy is synced before the directory: {rec:?}"
        );
    }
    assert_eq!(
        rec.last(),
        Some(&("sync_dir", shm.to_path_buf())),
        "the parent's entry synced last"
    );
    for name in seg_names(&c) {
        let (a, b) = (
            std::fs::metadata(d.join(&name)).unwrap(),
            std::fs::metadata(c.join(&name)).unwrap(),
        );
        assert_ne!(a.dev(), b.dev(), "{name} is on the other filesystem");
        assert_eq!(a.len(), b.len(), "{name}");
        assert_eq!(a.nlink(), 1, "{name} was copied, not linked");
    }
    db.close().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
    let ck = Db::open(&c, small(true)).unwrap();
    assert_eq!(dump(&ck), at_call);
    drop(ck);
    let _ = std::fs::remove_dir_all(&c);
    let _ = std::fs::remove_dir_all(root_of(&d));
}

/// The temp name a checkpoint at `dest` is built under (`Db::checkpoint`).
fn checkpoint_tmp(dest: &Path) -> PathBuf {
    let mut n = dest.file_name().unwrap().to_os_string();
    n.push(".checkpoint-tmp");
    dest.with_file_name(n)
}

/// The order of a checkpoint's calls that `Db::trace_dir_io` records: its
/// slot opened under the temp name, the temp directory's entries synced
/// behind it, and the parent's last of everything. The rename and the
/// slot's own sync are not in that record; the cut at every step of a
/// checkpoint is tests/power.rs's
/// (`a_checkpoint_cut_at_every_step_is_absent_or_whole_and_whole_once_it_returned`).
#[test]
fn a_checkpoint_is_durable_once_it_returns() {
    let (d, c) = dirs("durable");
    let root = root_of(&d).to_path_buf();
    let mut db = a_store_with_everything(&d, small(true));
    let _ = Db::trace_dir_io(&root, true);
    db.checkpoint(&c).unwrap();
    let rec = Db::trace_dir_io(&root, false);
    let tmp = checkpoint_tmp(&c);
    let slot = rec
        .iter()
        .position(|(w, p)| *w == "open_slot" && p.parent() == Some(tmp.as_path()));
    let tmp_sync = rec.iter().position(|(w, p)| *w == "sync_dir" && p == &tmp);
    let parent_sync = rec
        .iter()
        .rposition(|(w, p)| *w == "sync_dir" && p == &root);
    let (Some(slot), Some(tmp_sync), Some(parent_sync)) = (slot, tmp_sync, parent_sync) else {
        panic!("the checkpoint's slot, its directory's sync and its parent's: {rec:?}");
    };
    assert!(
        slot < tmp_sync && tmp_sync < parent_sync,
        "the slot, then the temp directory, then the parent: {rec:?}"
    );
    assert!(
        rec[parent_sync + 1..]
            .iter()
            .all(|(_, p)| !p.starts_with(&tmp) && !p.starts_with(&c)),
        "the checkpoint did something after its parent's sync: {rec:?}"
    );
    let at_call = dump(&db);
    db.close().unwrap();
    let ck = Db::open(&c, small(true)).unwrap();
    assert_eq!(dump(&ck), at_call);
    drop(ck);
    let _ = std::fs::remove_dir_all(&root);
}

/// A store of a thousand keys, appended and committed durably: in key
/// order, which a run of ordered ingest takes, or out of it, which the
/// table does.
fn appended(d: &Path, opts: Options, step: u32) -> Db {
    let mut db = Db::create(d, opts).unwrap();
    for n in 0..1000 {
        let i = n * step % 1000;
        db.append(&key(i), format!("v{i}").as_bytes());
    }
    db.commit().unwrap();
    db
}

/// A checkpoint's drain is whole where a flush's would be answered with its
/// table still frozen and its segment's sync owed: made in the flush's
/// place, and made after a flush answered so.
#[test]
fn a_checkpoint_of_a_store_whose_flush_is_answered_early_has_every_key() {
    use supdb::SyncPolicy::{Always, EveryN};
    for sync in [Always, EveryN(100)] {
        for one_file in [false, true] {
            for step in [1, 171] {
                let tag = format!("early-{sync:?}-{one_file}-{step}");
                let opts = || Options {
                    sync,
                    one_file,
                    ..common::options()
                };
                let (beside, _) = dirs(&format!("{tag}-flush"));
                let mut db = appended(&beside, opts(), step);
                // Held before its sync: a seal that ended before the drain
                // asked leaves nothing to answer early.
                db.hold_seal_sync(true);
                let _release = db.release_seal_after(std::time::Duration::from_secs(30));
                db.flush().unwrap();
                let answered = db.seal_waits().drains_early;
                assert_eq!(answered, 1, "{tag}: premise");
                db.hold_seal_sync(false);
                let dest = root_of(&beside).join("checkpoint");
                let after = db.checkpoint(&dest);
                assert!(after.is_ok(), "{tag}: after a flush: {after:?}");
                let c = Db::open(&dest, opts()).unwrap();
                assert_eq!(dump(&c), dump(&db), "{tag}: after a flush");
                drop((c, db));

                let (store, dest) = dirs(&tag);
                let mut db = appended(&store, opts(), step);
                let made = db.checkpoint(&dest);
                assert!(made.is_ok(), "{tag}: {made:?}");
                assert_eq!(db.seal_waits().drains_early, 0, "{tag}");
                let c = Db::open(&dest, opts()).unwrap();
                assert_eq!(dump(&c).len(), 1000, "{tag}");
                assert_eq!(dump(&c), dump(&db), "{tag}");
                drop((c, db));
                std::fs::remove_dir_all(root_of(&store)).unwrap();
                std::fs::remove_dir_all(root_of(&beside)).unwrap();
            }
        }
    }
}

/// A checkpoint whose segment's sync fails answers that failure, as every
/// call after it does, and makes nothing: where its own drain meets it, and
/// where a flush before it was answered first.
#[test]
fn a_checkpoint_whose_seal_fails_its_sync_answers_the_failure() {
    for flushed in [false, true] {
        let (store, dest) = dirs(&format!("early-failed-{flushed}"));
        let mut db = appended(&store, common::options(), 171);
        if flushed {
            db.hold_seal_sync(true);
            let _release = db.release_seal_after(std::time::Duration::from_secs(30));
            db.fail_next_seal_sync();
            db.flush().unwrap();
            assert_eq!(db.seal_waits().drains_early, 1, "premise");
            db.hold_seal_sync(false);
        } else {
            db.fail_next_seal_sync();
        }
        let made = db.checkpoint(&dest).unwrap_err().to_string();
        assert!(made.contains("a test failed this seal's fsync"), "{made}");
        let again = db.commit().unwrap_err().to_string();
        assert_eq!(made, again, "the kept failure");
        assert!(!dest.exists(), "nothing at the checkpoint's path");
        assert_eq!(std::fs::read_dir(root_of(&store)).unwrap().count(), 1);
        assert_eq!(dump(&db).len(), 1000, "the table answers");
        drop(db);
        std::fs::remove_dir_all(root_of(&store)).unwrap();
    }
}

/// A checkpoint's files are the checkpoint's own to the end: a run's temp
/// name whose unlink never landed is a second name of the segment the run
/// became, which a checkpoint shares by a link, and an open whose newest slot
/// is damaged takes the slot before it, finds the run under that name and cuts
/// it back to its last marker to finish it again. What it cuts is a copy where
/// the file has another name.
#[test]
fn a_run_finished_again_by_an_open_leaves_a_checkpoints_segment_as_it_was() {
    let (d, c) = dirs("run-again");
    let opts = common::files(Options {
        partition_on_flush: false,
        flush_schedules: false,
        drain_names_partition: false,
        ..small(false)
    });
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for i in 0..500u32 {
        db.append(&key(i), b"run");
    }
    db.commit().unwrap();
    let run = names_of(&d, "direct-")
        .into_iter()
        .max_by_key(|n| std::fs::metadata(d.join(n)).unwrap().len())
        .expect("a run is open");
    db.checkpoint(&c).unwrap();
    let want = dump(&db);
    db.close().unwrap();
    let seg = seg_names(&d);
    assert_eq!(seg.len(), 1, "premise: the run is one segment: {seg:?}");
    assert!(!d.join(&run).exists(), "premise: its temp name went");
    std::fs::hard_link(d.join(&seg[0]), d.join(&run)).unwrap();
    let files = || -> Vec<(String, Vec<u8>)> {
        names_of(&c, "")
            .into_iter()
            .map(|n| (n.clone(), std::fs::read(c.join(&n)).unwrap()))
            .collect()
    };
    let shared = std::fs::metadata(c.join(&seg_names(&c)[0])).unwrap().ino();
    assert_eq!(
        shared,
        std::fs::metadata(d.join(&run)).unwrap().ino(),
        "premise: the checkpoint shares the run's file"
    );
    let before = files();
    // The newest slot damaged, so that the open takes the birth slot.
    let slot = names_of(&d, "manifest")
        .into_iter()
        .max_by_key(|n| {
            let b = std::fs::read(d.join(n)).unwrap();
            u64::from_le_bytes(b[9..17].try_into().unwrap())
        })
        .unwrap();
    let mut b = std::fs::read(d.join(&slot)).unwrap();
    b[25] ^= 0x5a;
    std::fs::write(d.join(&slot), &b).unwrap();
    let written = std::fs::metadata(c.join(&seg_names(&c)[0])).unwrap();
    let written = (written.mtime(), written.mtime_nsec());

    let db = Db::open(&d, opts.clone()).unwrap();
    assert_eq!(dump(&db), want);
    drop(db);
    let now = std::fs::metadata(c.join(&seg_names(&c)[0])).unwrap();
    assert_eq!(
        (now.mtime(), now.mtime_nsec()),
        written,
        "the checkpoint's segment was written"
    );
    assert!(files() == before, "the checkpoint's files changed");
    assert_eq!(dump(&Db::open(&c, opts).unwrap()), want);
    let _ = std::fs::remove_dir_all(root_of(&d));
}

/// The names in `d` that begin with `with`.
fn names_of(d: &Path, with: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with(with))
        .collect();
    v.sort();
    v
}

/// A name the system does not take is answered by words that say so, and with
/// the system's code, before anything is made: a store's own at `Db::create`
/// and `Db::open`, and a checkpoint's, whose half made copy has a longer name
/// than the caller gave. The store a checkpoint was asked of goes on.
#[test]
fn a_name_past_what_the_system_takes_is_refused_before_anything_is_made() {
    let d = common::scratch("long-names");
    std::fs::create_dir_all(&d).unwrap();
    let listed = || {
        let mut n: Vec<_> = std::fs::read_dir(&d)
            .unwrap()
            .map(|f| f.unwrap().file_name().len())
            .collect();
        n.sort_unstable();
        n
    };
    let refused = |what: &str, e: supdb::Error| {
        assert_eq!(e.kind(), supdb::ErrorKind::Io, "{what}: {e}");
        assert_eq!(e.raw_os_error(), Some(libc::ENAMETOOLONG), "{what}: {e}");
        assert!(e.to_string().contains("too long"), "{what}: {e}");
    };
    for len in [256, 300, 5000] {
        let to = d.join("n".repeat(len));
        let made = Db::create(&to, common::machine_options());
        refused("a create", made.err().expect("a store made"));
        let opened = Db::open(&to, common::machine_options());
        refused("an open", opened.err().expect("a store opened"));
        #[cfg(feature = "cipher")]
        assert!(supdb::cipher_key_id(&to).is_err());
        #[cfg(feature = "cipher")]
        assert!(supdb::cipher_store_id(&to).is_err());
        refused("a look", supdb::dirkey::state(&to).unwrap_err());
        let key = supdb::DirKey::new([7; 32]);
        refused(
            "a key given up",
            supdb::dirkey::lock(&to, &key).unwrap_err(),
        );
        assert!(listed().is_empty(), "{len}: {:?}", listed());
    }
    for len in [200, 201, 255] {
        let to = d.join("n".repeat(len));
        let mut db = Db::create(&to, common::machine_options()).unwrap();
        db.put(b"k", b"v");
        db.close().unwrap();
        let db = Db::open(&to, common::machine_options()).unwrap();
        db.close().unwrap();
        std::fs::remove_dir_all(&to).unwrap();
    }
    let mut db = Db::create(d.join("store"), common::machine_options()).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    for len in [241, 255, 256, 300, 5000] {
        let e = db.checkpoint(d.join("n".repeat(len)));
        refused("a checkpoint", e.expect_err("a checkpoint made"));
        assert_eq!(listed(), [5], "{len}");
        db.put(b"after", b"v");
        db.commit().unwrap();
    }
    for len in [200, 201, 240] {
        let to = d.join("n".repeat(len));
        db.checkpoint(&to).unwrap();
        let copy = Db::open(&to, common::machine_options()).unwrap();
        copy.close().unwrap();
        std::fs::remove_dir_all(&to).unwrap();
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}
