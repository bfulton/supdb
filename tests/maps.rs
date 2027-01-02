//! A block the kernel or the allocator will not give a store -- a mapping
//! refused with memory free (`vm.max_map_count`, `RLIMIT_AS`, the
//! overcommit policy), or an allocator's null -- is an error and never a
//! panic: the writer's batch is refused whole by its commit, a handle's
//! write answers it and so does a conditional write of the writer's, and the
//! store reads before and after a reopen as it did before the batch, or the
//! write. Each site is met through the store's own refusal
//! (`Db::refuse_blocks`), so no other store of the binary meets it; each
//! test holds the refusal to having fired (`Db::blocks_refused`) before it
//! reads a verdict.

use std::collections::BTreeMap;

use supdb::db::BlockSite;
use supdb::{Db, Options, Reader};

mod common;
use common::{kv, vf};

type Store = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

/// Every key the store reads and its values, in order.
fn all(r: &Reader) -> Store {
    let mut out = Store::new();
    r.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| out.entry(k.to_vec()).or_default().push(v.to_vec())),
    )
    .unwrap();
    out
}

fn read_vec(r: &Reader, key: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    r.read_all(key, vf(&mut |v| out.push(v.to_vec()))).unwrap();
    out
}

/// The options the writer's tests build on: the seal's threshold past
/// anything they write, so every write stays in the one live table whose
/// growth the test arms.
fn opts() -> Options {
    Options {
        seal_bytes: 1 << 30,
        seal_max_pct: 100,
        ..common::options()
    }
}

/// A batch `write` makes over a store `prep` filled and committed, with the
/// store's next `asks` for a block at `site` refused: a refusal fired; the
/// commit answers it, of the kernel's kind; nothing of the batch is staged --
/// the writer and a handle read the store as before it, its keys included, a
/// commit of nothing is `Ok`, and the next batch carries nothing of it; and the
/// store reopened reads as before it and the next batch.
fn a_refused_batch(
    tag: &str,
    o: Options,
    site: BlockSite,
    asks: u64,
    prep: &dyn Fn(&mut Db, &std::path::Path),
    write: &dyn Fn(&mut Db),
    batch_keys: &[&[u8]],
) {
    let d = common::scratch(tag);
    let mut db = Db::create(&d, o.clone()).unwrap();
    prep(&mut db, &d);
    db.commit().unwrap();
    let before = all(&db);
    let h = db.reader().unwrap();
    db.refuse_blocks(site, 0, asks);
    write(&mut db);
    let refused = db.blocks_refused() as u64;
    assert!(
        (1..=asks).contains(&refused),
        "{tag}: the premise, a block refused: {refused}"
    );
    let e = db.commit().expect_err("the refusal is the commit's answer");
    db.refuse_blocks(site, 0, 0);
    assert_eq!(
        e.kind(),
        supdb::ErrorKind::Io,
        "{tag}: the kernel's kind: {e}"
    );
    assert_eq!(
        all(&db),
        before,
        "{tag}: the writer reads the store as before"
    );
    assert_eq!(all(&h), before, "{tag}: a handle reads it as before");
    for k in batch_keys {
        assert_eq!(
            read_vec(&db, k),
            before.get(*k).cloned().unwrap_or_default(),
            "{tag}: the writer reads {k:?} as before"
        );
    }
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: a commit of nothing after: {e}"));
    db.put(b"after", b"next");
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: the next batch: {e}"));
    let mut expect = before.clone();
    expect.insert(b"after".to_vec(), vec![b"next".to_vec()]);
    assert_eq!(all(&db), expect, "{tag}: the next batch alone is added");
    drop(h);
    drop(db);
    let db = Db::open(&d, o).unwrap_or_else(|e| panic!("{tag}: reopens: {e}"));
    assert_eq!(all(&db), expect, "{tag}: the store reopened reads the same");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Whether the store has a run of ordered ingest open: its file, under
/// its temp name.
fn run_open(d: &std::path::Path) -> bool {
    std::fs::read_dir(d).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("direct-")
    })
}

fn puts(db: &mut Db, n: usize) {
    for i in 0..n {
        db.put(format!("key-{i:06}").as_bytes(), b"v");
    }
}

/// The value arena's next block, refused at a put that does not fit the
/// tail's: the room is made before the log's append (`MemTable::room`).
#[test]
fn a_refused_arena_block_refuses_the_batch() {
    let big = vec![7u8; 3 << 20];
    a_refused_batch(
        "arena",
        opts(),
        BlockSite::ArenaTail,
        1,
        &|db, _| puts(db, 100),
        &|db| {
            db.put(b"big-a", &big);
            db.put(b"big-b", &big);
            db.delete(b"key-000001");
        },
        &[b"big-a", b"big-b", b"key-000001"],
    );
}

/// The entry slab's next block, refused at the write past its first:
/// 65,536 entries a block.
#[test]
fn a_refused_slab_block_refuses_the_batch() {
    a_refused_batch(
        "slab",
        opts(),
        BlockSite::SlabCell,
        1,
        &|db, _| puts(db, 65_535),
        &|db| {
            db.put(b"z-1", b"one");
            db.put(b"z-2", b"two");
            db.append(b"z-3", b"three");
        },
        &[b"z-1", b"z-2", b"z-3"],
    );
}

/// The hash index's doubling, refused at the entry past half load: 512 of
/// a table's first 1,024 slots.
#[test]
fn a_refused_index_doubling_refuses_the_batch() {
    a_refused_batch(
        "index",
        opts(),
        BlockSite::IndexDoubling,
        1,
        &|db, _| puts(db, 512),
        &|db| {
            db.put(b"key-000003", b"over");
            db.put(b"new", b"n");
        },
        &[b"key-000003", b"new"],
    );
}

/// The allocator's null, at the same doubling: an index of 2,048 slots is
/// a block under the mapping's threshold.
#[test]
fn a_null_from_the_allocator_refuses_the_batch() {
    a_refused_batch(
        "heap",
        opts(),
        BlockSite::Heap,
        1,
        &|db, _| puts(db, 512),
        &|db| {
            db.delete(b"key-000003");
            db.delete(b"gone");
        },
        &[b"key-000003", b"gone"],
    );
}

/// A run of ordered ingest's stream, refused its next block: the run's file
/// is the table's log, and the record is taken back before anything names
/// it (`MemTable::append_ordered`). Values small enough to go direct
/// (`Options::inline_bytes`), two megabytes and more of them, so the stream
/// steps to a block of its own. Refused twice: a writer that makes that block
/// ahead of its need, as one does on an AMD processor, asks again there.
#[test]
fn a_refused_stream_block_refuses_a_runs_batch() {
    let val = vec![3u8; 200];
    a_refused_batch(
        "stream",
        opts(),
        BlockSite::ArenaTail,
        2,
        &|db, d| {
            for i in 0..10 {
                db.append(format!("run-{i:05}").as_bytes(), b"v");
            }
            db.commit().unwrap();
            assert!(run_open(d), "the premise, a run");
        },
        &|db| {
            for i in 10..12010 {
                db.append(format!("run-{i:05}").as_bytes(), &val);
            }
        },
        &[b"run-00010", b"run-12009"],
    );
}

/// A run left for a value too large to go direct, refused a block as the
/// batch's records move into the hashed table (`Db::leave_direct`, each
/// record's room made before it moves): the write that ended the run is
/// refused, the run and its batch as they stood.
#[test]
fn a_refused_block_as_a_run_is_left_refuses_the_batch() {
    let val = vec![3u8; 300 << 10];
    a_refused_batch(
        "leave",
        opts(),
        BlockSite::ArenaTail,
        1,
        &|db, d| {
            for i in 0..10 {
                db.append(format!("run-{i:04}").as_bytes(), b"v");
            }
            db.commit().unwrap();
            assert!(run_open(d), "the premise, a run");
        },
        &|db| {
            for i in 10..15 {
                db.append(format!("run-{i:04}").as_bytes(), b"v");
            }
            db.append(b"run-0015", &val);
        },
        &[b"run-0010", b"run-0015"],
    );
}

/// A batch that a run's end is refused the memory to move is refused once: no
/// write of it behind the first tries the move again, which copies everything
/// staged in the run. The commit that drops it starts the next one afresh.
#[test]
fn a_batch_a_run_cannot_be_left_with_is_moved_once() {
    let d = common::scratch("leave-once");
    let mut db = Db::create(&d, opts()).unwrap();
    for i in 0..10 {
        db.append(format!("run-{i:04}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    assert!(run_open(&d), "the premise, a run");
    for i in 10..15 {
        db.append(format!("run-{i:04}").as_bytes(), b"v");
    }
    db.refuse_blocks(BlockSite::ArenaTail, 0, u64::MAX);
    db.delete(b"a0");
    let once = db.blocks_refused();
    assert!(once > 0, "the premise, a move refused");
    for i in 1..10 {
        db.delete(format!("a{i}").as_bytes());
    }
    assert_eq!(db.blocks_refused(), once, "the move tried again");
    db.refuse_blocks(BlockSite::ArenaTail, 0, 0);
    let e = db.commit().expect_err("the refusal is the commit's answer");
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "the kernel's kind: {e}");
    assert!(read_vec(&db, b"run-0010").is_empty(), "the batch dropped");
    db.append(b"run-0010", b"again");
    db.delete(b"run-0000");
    db.commit().unwrap();
    assert!(!run_open(&d) || read_vec(&db, b"run-0000").is_empty());
    assert_eq!(read_vec(&db, b"run-0010"), [b"again".to_vec()]);
    assert_eq!(read_vec(&db, b"run-0009"), [b"v".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A run left for a put, the hashed table it moves to refused its index
/// (`Db::leave_direct`, the fresh table made before anything of the run
/// is taken): the put is refused, the run as it stood.
#[test]
fn a_refused_fresh_table_as_a_run_is_left_refuses_the_batch() {
    a_refused_batch(
        "leave-fresh",
        opts(),
        BlockSite::IndexDoubling,
        1,
        &|db, d| {
            for i in 0..10 {
                db.append(format!("run-{i:04}").as_bytes(), b"v");
            }
            db.commit().unwrap();
            assert!(run_open(d), "the premise, a run");
        },
        &|db| {
            db.put(b"put-0000", b"p");
        },
        &[b"put-0000"],
    );
}

/// The writes a block of a table's log names, one word each.
const LOG_BLOCK: usize = 1 << 16;

/// A batch whose drop is refused its blocks: heavy enough to have its table
/// made again, the fresh table is refused (`Db::drop_staged`), and the
/// table's log stands at the end of a block, so that the words that would
/// take the batch out where it lies are refused theirs. The batch cannot be
/// dropped from the table, so the failure is kept: every commit after answers it;
/// the writer's own reads, a handle's and the store reopened all read the
/// store as before the batch -- the log unstaged it first, and the writer's
/// reads are bound to the table's last commit. `how` is the way into the
/// drop: a write refused, `rollback`, a commit whose log write fails.
fn a_refused_drop_keeps_the_failure(tag: &str, how: &dyn Fn(&mut Db) -> supdb::Result<()>) {
    let d = common::scratch(tag);
    let o = opts();
    let mut db = Db::create(&d, o.clone()).unwrap();
    // The batch below is three writes, and takes three words to take out.
    for _ in 0..LOG_BLOCK / 512 - 1 {
        puts(&mut db, 512);
    }
    puts(&mut db, 512 - 3);
    db.commit().unwrap();
    let before = all(&db);
    let h = db.reader().unwrap();
    // A write staged first, which the drop must take out of the table, and
    // one that outweighs all that is committed.
    db.put(b"staged", b"s");
    db.put(b"weight", &vec![b'w'; 4 << 20]);
    db.put(b"key-000007", b"over");
    db.refuse_blocks(BlockSite::Any, 0, u64::MAX);
    how(&mut db).expect_err("the failure is the answer");
    assert!(
        db.blocks_refused() >= 1,
        "{tag}: the premise, the drop's block refused"
    );
    let reads_before = |db: &Db, when: &str| {
        for k in [&b"staged"[..], b"weight", b"key-000007"] {
            assert_eq!(
                read_vec(db, k),
                before.get(k).cloned().unwrap_or_default(),
                "{tag}, {when}: the writer reads {k:?} as before the batch"
            );
        }
        assert_eq!(all(db), before, "{tag}, {when}: the writer's scan");
    };
    reads_before(&db, "the drop refused");
    assert_eq!(all(&h), before, "{tag}: a handle reads the store as before");
    // Still refused, so the drop the next commit makes is refused too.
    assert!(db.commit().is_err(), "{tag}: the failure is kept");
    reads_before(&db, "a second drop refused");
    db.refuse_blocks(BlockSite::Any, 0, 0);
    assert!(db.commit().is_err(), "{tag}: and kept once a drop is made");
    reads_before(&db, "a drop made");
    assert_eq!(all(&h), before, "{tag}: a handle reads the store as before");
    drop(h);
    drop(db);
    let db = Db::open(&d, o).unwrap();
    assert_eq!(
        all(&db),
        before,
        "{tag}: reopened, the store before the batch"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A batch dropped with every block refused: the drop where it lies asks for
/// none but where its words begin a block of the table's log, so it is made
/// and nothing is kept as lost. So is one that outweighs its table, `heavy`,
/// once the table that would be made again is refused a block past so many.
/// The store reads as before the batch, and the next batch commits, under the
/// same refusal, and is there reopened. `how` is the way into the drop, with
/// what it answers its own to assert.
fn a_drop_is_made_with_no_block(tag: &str, heavy: Option<u64>, how: &dyn Fn(&mut Db)) {
    let d = common::scratch(tag);
    let o = opts();
    let mut db = Db::create(&d, o.clone()).unwrap();
    puts(&mut db, 512);
    db.commit().unwrap();
    let mut want = all(&db);
    let h = db.reader().unwrap();
    db.put(b"staged", b"s");
    db.put(b"key-000007", b"over");
    if heavy.is_some() {
        db.put(b"weight", &vec![b'w'; 2 << 20]);
    }
    db.refuse_blocks(BlockSite::Any, heavy.unwrap_or(0), u64::MAX);
    let dropped = db.seal_waits().batches_dropped;
    how(&mut db);
    let w = db.seal_waits();
    assert_eq!(w.batches_dropped, dropped + 1, "{tag}: the batch dropped");
    assert_eq!(w.tables_remade, 0, "{tag}: where it lies");
    assert_eq!(all(&db), want, "{tag}: the writer reads as before");
    assert_eq!(all(&h), want, "{tag}: a handle reads as before");
    db.put(b"key-000007", b"next");
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: the next commit: {e}"));
    db.sync()
        .unwrap_or_else(|e| panic!("{tag}: nothing is kept: {e}"));
    want.insert(b"key-000007".to_vec(), vec![b"next".to_vec()]);
    assert_eq!(all(&db), want, "{tag}: the next batch read");
    db.refuse_blocks(BlockSite::Any, 0, 0);
    drop(h);
    drop(db);
    let db = Db::open(&d, o).unwrap();
    assert_eq!(all(&db), want, "{tag}: reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_refused_writes_light_batch_is_dropped_with_no_block() {
    a_drop_is_made_with_no_block("light-write", None, &|db| {
        db.put(b"new", &vec![1u8; 5 << 20]);
        db.commit().expect_err("the refused write is the answer");
        assert!(db.blocks_refused() >= 1, "the premise, the write refused");
    });
}

#[test]
fn a_light_batch_is_rolled_back_with_no_block() {
    a_drop_is_made_with_no_block("light-rollback", None, &|db| {
        db.rollback().unwrap();
        assert_eq!(db.blocks_refused(), 0, "none asked for");
    });
}

#[test]
fn a_failed_commits_light_batch_is_dropped_with_no_block() {
    a_drop_is_made_with_no_block("light-commit", None, &|db| {
        db.fail_next_wal_write(0);
        db.commit().expect_err("the failed write is the answer");
        assert_eq!(db.blocks_refused(), 0, "none asked for");
    });
}

/// Refused as the table is made, and as the committed writes are copied into
/// it.
#[test]
fn a_heavy_batch_whose_table_is_refused_is_dropped_where_it_lies() {
    for granted in 0..2 {
        a_drop_is_made_with_no_block("heavy-rollback", Some(granted), &|db| {
            db.rollback().unwrap();
            assert_eq!(db.blocks_refused(), 1, "the premise, the table refused");
        });
        a_drop_is_made_with_no_block("heavy-commit", Some(granted), &|db| {
            db.fail_next_wal_write(0);
            db.commit().expect_err("the failed write is the answer");
            assert_eq!(db.blocks_refused(), 1, "the premise, the table refused");
        });
    }
}

/// The drop of a batch with a write refused its block.
#[test]
fn a_refused_write_whose_drop_is_refused_keeps_the_failure() {
    a_refused_drop_keeps_the_failure("drop-write", &|db| {
        db.put(b"new", &vec![1u8; 5 << 20]);
        db.commit()
    });
}

/// The drop `rollback` makes.
#[test]
fn a_rollback_refused_keeps_the_failure() {
    a_refused_drop_keeps_the_failure("drop-rollback", &|db| db.rollback());
}

/// The drop of a commit whose log write failed.
#[test]
fn a_failed_commits_drop_refused_keeps_the_failure() {
    a_refused_drop_keeps_the_failure("drop-commit", &|db| {
        db.fail_next_wal_write(0);
        db.commit()
    });
}

/// A seal whose fresh live table is refused its index: the freeze makes
/// the table first, so the flush answers the refusal with nothing frozen,
/// the batch it was to seal committed and read, and the next flush seals
/// it.
#[test]
fn a_refused_fresh_table_fails_the_flush_and_freezes_nothing() {
    let d = common::scratch("freeze");
    let o = opts();
    let mut db = Db::create(&d, o.clone()).unwrap();
    puts(&mut db, 100);
    db.commit().unwrap();
    let before = all(&db);
    db.refuse_blocks(BlockSite::IndexDoubling, 0, 1);
    let e = db.flush().expect_err("the refusal is the flush's answer");
    assert_eq!(db.blocks_refused(), 1, "the premise, a block refused");
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "{e}");
    assert_eq!(all(&db), before, "the store reads as before");
    db.flush().unwrap_or_else(|e| panic!("the next flush: {e}"));
    assert_eq!(all(&db), before, "and after the seal");
    drop(db);
    let db = Db::open(&d, o).unwrap();
    assert_eq!(all(&db), before, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The options of a store whose handles write a shared live table
/// (`Options::shared_writers`), whose blocks of `HUGE` bytes or more are
/// mapped on huge pages.
fn shared_opts() -> Options {
    Options {
        sync: supdb::SyncPolicy::Unlogged,
        scan_block_cache: false,
        upkeep: supdb::Upkeep::Inline,
        direct_ingest: false,
        atomicity: supdb::Atomicity::Write,
        shared_writers: true,
        ..common::options()
    }
}

/// A handle's write into a shared live table refused a block at `site`:
/// the write answers the refusal, of the kernel's kind, and a conditional
/// write beside it too, while the table stands; nothing of either is read;
/// the writer's commit seals the table the refusal filled, and the writes
/// after it land; the store flushed and reopened reads as before and the
/// writes after.
fn a_refused_shared_write(tag: &str, site: BlockSite) {
    let d = common::scratch(tag);
    let o = shared_opts();
    let mut db = Db::create(&d, o.clone()).unwrap();
    let h = db.writer().unwrap();
    assert!(h.put(b"first", b"one").unwrap(), "{tag}: a write before");
    db.commit().unwrap();
    db.flush().unwrap();
    let before = all(&db);
    db.refuse_blocks(site, 0, 1);
    let e = h
        .put(b"second", b"two")
        .expect_err("the refusal is the write's answer");
    assert_eq!(
        db.blocks_refused(),
        1,
        "{tag}: the premise, a block refused"
    );
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "{tag}: {e}");
    let e = h
        .put_if(b"third", None, b"three")
        .expect_err("a write that finds the table full for a refusal answers it");
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "{tag}: {e}");
    let e = h
        .rmw(b"first", b"four", |_| {})
        .expect_err("and so does a read-modify-write");
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "{tag}: {e}");
    // The writer's own write into the table the refusal filled answers it
    // too, through its commit, and is not written to a table sealed in
    // its place (`Db::write_shared_own`).
    db.put(b"own", b"mine");
    let e = db
        .commit()
        .expect_err("the writer's write answers the refusal");
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "{tag}: {e}");
    assert_eq!(
        all(&h),
        before,
        "{tag}: the handle reads the store as before"
    );
    assert_eq!(all(&db), before, "{tag}: the writer too");
    db.commit()
        .unwrap_or_else(|e| panic!("{tag}: the commit after: {e}"));
    let mut w = h.put(b"second", b"two").unwrap();
    for _ in 0..8 {
        if w {
            break;
        }
        db.commit().unwrap();
        w = h.put(b"second", b"two").unwrap();
    }
    assert!(w, "{tag}: the write lands in the table after");
    let mut expect = before.clone();
    expect.insert(b"second".to_vec(), vec![b"two".to_vec()]);
    assert_eq!(all(&h), expect, "{tag}: the write after is read");
    drop(h);
    db.flush().unwrap();
    drop(db);
    let db = Db::open(&d, o).unwrap();
    assert_eq!(all(&db), expect, "{tag}: reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A block refused to a shared live table refuses the one write that met it,
/// which the next commit answers, or the next rollback, and no call after: the
/// write beside it and those after go into a table of their own, with the
/// memory there. In a store whose table is shared for its writer alone, and in
/// one a handle writes.
#[test]
fn a_refusal_in_a_shared_table_is_answered_once_and_of_one_write() {
    for (tag, handle) in [("own", false), ("handle", true)] {
        for rolled in [false, true] {
            let what = format!("{tag}, rolled back {rolled}");
            let d = common::scratch(&format!("shared-answered-{tag}-{rolled}"));
            let mut db = Db::create(&d, shared_opts()).unwrap();
            let h = handle.then(|| db.writer().unwrap());
            if let Some(h) = &h {
                assert!(h.put(b"first", b"one").unwrap(), "{what}");
            }
            db.flush().unwrap();
            db.refuse_blocks(BlockSite::Huge, 0, 1);
            db.put(b"refused", b"v");
            assert_eq!(db.blocks_refused(), 1, "{what}, premise: refused");
            db.put(b"beside", b"v");
            assert_eq!(read_vec(&db, b"beside"), [b"v".to_vec()], "{what}");
            let e = commit_or_roll(&mut db, rolled).expect_err("the refusal is the answer");
            assert_eq!(e.kind(), supdb::ErrorKind::Io, "{what}: {e}");
            for i in 0..20 {
                db.put(format!("after{i:02}").as_bytes(), b"v");
                db.commit()
                    .unwrap_or_else(|e| panic!("{what}, batch {i} after: {e}"));
            }
            let got = all(&db);
            assert_eq!(got.len(), 21 + usize::from(handle), "{what}: {got:?}");
            assert!(!got.contains_key(b"refused".as_slice()), "{what}");
            // A second refusal is the next commit's to answer.
            db.flush().unwrap();
            db.refuse_blocks(BlockSite::Huge, 0, 1);
            db.put(b"again", b"v");
            assert_eq!(db.blocks_refused(), 2, "{what}, premise: refused again");
            db.commit().expect_err("the second refusal is answered too");
            db.put(b"last", b"v");
            db.commit().unwrap_or_else(|e| panic!("{what}: {e}"));
            drop(h);
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// The next commit, or a rollback in its place.
fn commit_or_roll(db: &mut Db, rolled: bool) -> supdb::Result<()> {
    if rolled {
        db.rollback()
    } else {
        db.commit()
    }
}

/// A store of a shared live table whose next block is refused, with nothing
/// yet written to the table.
fn block_refused_next(name: &str) -> (std::path::PathBuf, Db) {
    let d = common::scratch(name);
    let mut db = Db::create(&d, shared_opts()).unwrap();
    db.flush().unwrap();
    db.refuse_blocks(BlockSite::Huge, 0, 1);
    (d, db)
}

/// A conditional write of the store's own keeps the rule of a put
/// (`a_refusal_in_a_shared_table_is_answered_once_and_of_one_write`): a refusal
/// a commit has answered is not answered again by it.
#[test]
fn a_conditional_write_answers_no_refusal_a_commit_answered() {
    let (d, mut db) = block_refused_next("shared-if-after");
    db.put(b"refused", b"v");
    assert_eq!(db.blocks_refused(), 1, "premise: refused");
    db.commit().expect_err("the refusal is the answer");
    assert!(db.put_if(b"after", None, b"v").unwrap());
    db.commit().unwrap();
    assert!(db.delete_if(b"after", Some(b"v")).unwrap());
    db.commit().unwrap();
    assert!(all(&db).is_empty());
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A refusal a conditional write of the store's own answers is that write's,
/// and is not told again to the put after it.
#[test]
fn a_refusal_a_conditional_write_answered_refuses_no_put_after_it() {
    let (d, mut db) = block_refused_next("shared-if-first");
    db.put_if(b"refused", None, b"v")
        .expect_err("the refusal is this write's answer");
    assert_eq!(db.blocks_refused(), 1, "premise: refused");
    db.put(b"after", b"v");
    db.commit().unwrap();
    assert_eq!(all(&db).into_keys().collect::<Vec<_>>(), [b"after"]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A write refused for its length is that write's alone in a store that takes
/// each write by itself: a write after it, `conditional` or a put, that finds
/// the shared table full is made in the table after, and the refusal is told
/// once, by the next commit, or by the next rollback, as the write is in
/// neither.
fn a_write_past_a_refusal_meets_a_full_table(conditional: bool, rolled: bool) {
    let long = vec![b'k'; supdb::MAX_KEY_LEN + 1];
    let (d, mut db) = block_refused_next(&format!("shared-long-{conditional}-{rolled}"));
    db.put(b"refused", b"v");
    assert_eq!(db.blocks_refused(), 1, "premise: refused");
    // Answered, and the table full still.
    db.commit().expect_err("the block's refusal is the answer");
    db.put(&long, b"v");
    if conditional {
        assert!(db.put_if(b"beside", None, b"v").unwrap());
    } else {
        db.put(b"beside", b"v");
    }
    assert_eq!(read_vec(&db, b"beside"), [b"v".to_vec()], "as made");
    let e = commit_or_roll(&mut db, rolled).expect_err("the refusal is told");
    assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{e}");
    commit_or_roll(&mut db, rolled).expect("and told once");
    db.put(b"after", b"v");
    db.commit().unwrap();
    let keys: Vec<_> = all(&db).into_keys().collect();
    assert_eq!(keys, [b"after".to_vec(), b"beside".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_rollback_answers_a_refusal_past_a_put_into_a_full_table() {
    a_write_past_a_refusal_meets_a_full_table(false, true);
}

#[test]
fn a_commit_answers_a_refusal_past_a_put_into_a_full_table() {
    a_write_past_a_refusal_meets_a_full_table(false, false);
}

#[test]
fn a_rollback_answers_a_refusal_past_a_conditional_write_into_a_full_table() {
    a_write_past_a_refusal_meets_a_full_table(true, true);
}

#[test]
fn a_commit_answers_a_refusal_past_a_conditional_write_into_a_full_table() {
    a_write_past_a_refusal_meets_a_full_table(true, false);
}

/// As `a_write_past_a_refusal_meets_a_full_table`, of tables the writes after
/// the refusal fill to their cap, each sealed by the write that finds it full.
fn writes_past_a_refusal_fill_tables(conditional: bool, rolled: bool) {
    let d = common::scratch(&format!("shared-cap-{conditional}-{rolled}"));
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 256 << 10,
            seal_max_pct: 0,
            ..shared_opts()
        },
    )
    .unwrap();
    // Several tables' worth, in values of a kilobyte.
    const N: usize = 2048;
    let value = [b'v'; 1 << 10];
    let write = |db: &mut Db, i: usize| {
        if conditional {
            db.put_if(format!("k{i:04}").as_bytes(), None, &value)
        } else {
            db.put(format!("k{i:04}").as_bytes(), &value);
            Ok(true)
        }
    };
    for i in 0..N {
        assert!(write(&mut db, i).unwrap());
    }
    db.commit().unwrap();
    assert!(db.levels().0 + db.levels().1 > 0, "premise: writes seal");
    db.flush().unwrap();
    let sealed = db.seal_waits().joins;
    db.put(&vec![b'k'; supdb::MAX_KEY_LEN + 1], b"v");
    for i in N..2 * N {
        assert!(write(&mut db, i).unwrap(), "write {i} past the refusal");
    }
    assert!(
        db.seal_waits().joins > sealed + 1,
        "premise: writes past the refusal seal"
    );
    let e = commit_or_roll(&mut db, rolled).expect_err("the refusal is told");
    assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{e}");
    commit_or_roll(&mut db, rolled).expect("and told once");
    db.put(b"last", b"v");
    db.commit().unwrap();
    let got = all(&db);
    assert_eq!(got.len(), 2 * N + 1, "every write but the one refused");
    assert!(got.contains_key(b"last".as_slice()));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_rollback_answers_a_refusal_past_puts_that_fill_tables() {
    writes_past_a_refusal_fill_tables(false, true);
}

#[test]
fn a_commit_answers_a_refusal_past_puts_that_fill_tables() {
    writes_past_a_refusal_fill_tables(false, false);
}

#[test]
fn a_rollback_answers_a_refusal_past_conditional_writes_that_fill_tables() {
    writes_past_a_refusal_fill_tables(true, true);
}

#[test]
fn a_commit_answers_a_refusal_past_conditional_writes_that_fill_tables() {
    writes_past_a_refusal_fill_tables(true, false);
}

/// A store that takes each write by itself (`Atomicity::Write`), by the
/// documented options alone.
fn by_write() -> Options {
    Options {
        sync: supdb::SyncPolicy::Unlogged,
        atomicity: supdb::Atomicity::Write,
        ..opts()
    }
}

/// A store that takes each write by itself, whose puts of keys in order begin a
/// run of ordered ingest.
fn by_write_in_order() -> Options {
    Options {
        direct_puts: true,
        ..by_write()
    }
}

/// The `i`th key of such a run.
fn run_key(i: usize) -> Vec<u8> {
    format!("{i:06}").into_bytes()
}

/// Every key the store reads and its value's length, in order.
fn lengths(r: &Reader) -> Vec<(Vec<u8>, usize)> {
    let mut n = Vec::new();
    let mut each = |k: &[u8], v: &[u8]| n.push((k.to_vec(), v.len()));
    r.scan(b"", usize::MAX, kv(&mut each)).unwrap();
    n
}

/// A store whose run's stream is refused its next block from `before` committed
/// writes on, one more staged.
fn run_out_of_blocks(tag: &str, before: usize) -> (std::path::PathBuf, Db) {
    let d = common::scratch(tag);
    let mut db = Db::create(&d, by_write_in_order()).unwrap();
    for i in 0..before {
        db.append(&run_key(i), b"v");
    }
    db.commit().unwrap();
    let open = db.run_attends().is_some();
    assert_eq!(open, before > 0, "premise: a run");
    db.append(&run_key(before), b"first");
    db.refuse_blocks(BlockSite::ArenaTail, 0, u64::MAX);
    (d, db)
}

/// The lengths of the values that fill that block, halved: what is left of it
/// takes no record more, and no marker.
fn lengths_that_fill(before: usize) -> Vec<usize> {
    let (d, mut db) = run_out_of_blocks("marker-fill", before);
    let mut lens = Vec::new();
    for len in (0..=10).rev().map(|p| 1usize << p).chain([0]) {
        loop {
            let k = run_key(before + 1 + lens.len());
            db.append(&k, &vec![7; len]);
            if read_vec(&db, &k).is_empty() {
                break;
            }
            lens.push(len);
        }
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    lens
}

/// A store whose run is to be refused the commit of a block's worth of writes,
/// `lens`, behind `before` committed: its marker's place where `marker` says so,
/// and otherwise its bytes on the file. With what the store then holds.
fn run_to_refuse(
    before: usize,
    lens: &[usize],
    marker: bool,
    what: &str,
) -> (std::path::PathBuf, Db, Vec<(Vec<u8>, usize)>) {
    let (d, mut db) = run_out_of_blocks("marker", before);
    let mut want: Vec<_> = (0..before).map(|i| (run_key(i), 1)).collect();
    want.push((run_key(before), 5));
    for (i, &len) in lens.iter().enumerate() {
        db.append(&run_key(before + 1 + i), &vec![7; len]);
        want.push((run_key(before + 1 + i), len));
    }
    assert!(lengths(&db) == want, "{what}: premise: each write taken");
    if !marker {
        db.refuse_blocks(BlockSite::ArenaTail, 0, 0);
        db.fail_next_run_write();
    }
    (d, db, want)
}

/// A commit of a run of ordered ingest in a store that takes each write by
/// itself, refused the block that its marker alone needs, or the write of a run's
/// first bytes: the writes stand, each as it was made, and the commit after writes
/// them to their run, which goes on. The file of either is one that a store
/// dropped with its run open and one closed reopen whole from. In a run with a
/// commit before it and in one the commit begins.
#[test]
fn a_commit_refused_its_marker_or_its_first_bytes_is_made_by_the_next() {
    for before in [0, 10] {
        let lens = lengths_that_fill(before);
        for (refused, closed) in [(true, true), (true, false), (false, true), (false, false)] {
            let what = format!("{before} before, its marker: {refused}, closed: {closed}");
            let (d, mut db, mut want) = run_to_refuse(before, &lens, refused, &what);
            for turn in 0..if refused { 2 } else { 1 } {
                let e = db.commit().expect_err("the commit was refused");
                if refused {
                    assert_eq!(e.kind(), supdb::ErrorKind::Io, "{what}, {turn}: {e}");
                } else {
                    assert!(e.to_string().contains("injected"), "{what}: {e}");
                }
                assert!(lengths(&db) == want, "{what}, {turn}: refused");
            }
            assert!(refused || !db.fail_no_run_write(), "{what}: premise");
            db.refuse_blocks(BlockSite::ArenaTail, 0, 0);
            db.commit()
                .unwrap_or_else(|e| panic!("{what}: with the memory there: {e}"));
            assert!(db.run_attends().is_some(), "{what}: its run goes on");
            let last = before + 1 + lens.len();
            db.append(&run_key(last), b"last");
            want.push((run_key(last), 4));
            db.commit().unwrap();
            db.sync().unwrap();
            assert!(lengths(&db) == want, "{what}: made");
            if closed {
                db.close().unwrap();
            } else {
                db.crash();
            }
            let db = Db::open(&d, by_write_in_order()).unwrap();
            assert!(lengths(&db) == want, "{what}: reopened");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A run whose commit was refused its marker's place or the write of its bytes,
/// ended by a write below them in place of a commit made again: every write of it
/// stands but the one deleted, in the store and in one opened from its files. Of a
/// run with a commit before, and of one with none, which has nothing of its own
/// to close: it stands where its writer took nothing, and begins again where the
/// device refused its first bytes.
#[test]
fn a_run_refused_its_commit_is_ended_by_a_write_below_it() {
    for before in [0, 10] {
        let lens = lengths_that_fill(before);
        for marker in [true, false] {
            let what = format!("{before} before, its marker: {marker}");
            let (d, mut db, mut want) = run_to_refuse(before, &lens, marker, &what);
            db.commit().expect_err("the commit was refused");
            let stands = before > 0 || marker;
            assert_eq!(db.run_attends().is_some(), stands, "{what}: premise: a run");
            db.refuse_blocks(BlockSite::ArenaTail, 0, 0);
            db.delete(&run_key(before));
            want.remove(before);
            db.commit()
                .unwrap_or_else(|e| panic!("{what}: with the memory there: {e}"));
            assert!(db.run_attends().is_none(), "{what}: premise: ended");
            assert!(lengths(&db) == want, "{what}: ended");
            db.flush().unwrap();
            assert!(lengths(&db) == want, "{what}: flushed");
            db.close().unwrap();
            let db = Db::open(&d, by_write_in_order()).unwrap();
            assert!(lengths(&db) == want, "{what}: reopened");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A conditional write of the store's own that is refused its memory answers
/// the refusal itself and leaves the store and the staged batch as they were:
/// no later call answers it, the batch beside it commits, and the same write is
/// made once the memory is there. In a store that commits batches and in one
/// that takes each write by itself; of a put into a table with no block yet,
/// of a put whose value takes a block of its own, and of a delete.
#[test]
fn a_conditional_write_refused_its_memory_is_answered_by_its_call_alone() {
    for (mode, o) in [("batches", opts()), ("by write", by_write())] {
        for (i, len) in [Some(3000), Some(40 << 20), None].into_iter().enumerate() {
            let what = format!("{mode}, of {len:?}");
            let d = common::scratch(&format!("cond-refused-{}-{i}", mode.len()));
            let mut db = Db::create(&d, o.clone()).unwrap();
            db.append(b"k", b"old");
            db.append(b"z", b"z");
            db.commit().unwrap();
            db.flush().unwrap();
            let value = len.map(|n| vec![b'n'; n]);
            let write = |db: &mut Db| match &value {
                Some(v) => db.put_if(b"k", Some(b"old"), v),
                None => db.delete_if(b"k", Some(b"old")),
            };
            // A batch beside the write whose value needs a block whatever
            // the table holds.
            let beside = len.is_some_and(|n| n > 1 << 20);
            if beside {
                db.append(b"beside", b"v");
            }
            db.refuse_blocks(BlockSite::Any, 0, u64::MAX);
            let e = write(&mut db).expect_err("the refusal is the write's answer");
            assert_eq!(e.kind(), supdb::ErrorKind::Io, "{what}: {e}");
            assert!(db.blocks_refused() > 0, "{what}, premise: a block refused");
            db.refuse_blocks(BlockSite::Any, 0, 0);
            assert_eq!(read_vec(&db, b"k"), [b"old".to_vec()], "{what}");
            db.commit()
                .unwrap_or_else(|e| panic!("{what}: a later call answers it: {e}"));
            let want = if beside { vec![b"v".to_vec()] } else { vec![] };
            assert_eq!(read_vec(&db, b"beside"), want, "{what}: the batch");
            assert!(write(&mut db).unwrap(), "{what}: with the memory there");
            db.commit().unwrap();
            let want: Vec<Vec<u8>> = value.clone().into_iter().collect();
            assert!(read_vec(&db, b"k") == want, "{what}: made");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A conditional write that meets two things on its way: the failure of a step
/// it is made past, which the next commit answers, and then the refusal of its own
/// memory, which is its answer. It ends a run of ordered ingest, of which the log
/// cannot be told, and a block is refused at each step behind that, and at each
/// before: it answers `Ok` exactly where the key reads the value it wrote, and a
/// refusal exactly where the key reads the value it had. In a store that
/// commits batches and in one that takes each write by itself.
#[test]
fn a_conditional_write_refused_behind_a_failure_it_met_answers_the_refusal() {
    let batches = Options {
        sync: supdb::SyncPolicy::EveryN(1000),
        ..opts()
    };
    let log = "the log's write failed";
    let value = vec![b'n'; 40 << 20];
    for (mode, o) in [("batches", batches), ("by write", by_write())] {
        let (mut ahead, mut behind) = (0, 0);
        for n in 0.. {
            assert!(n < 200, "{mode}, premise: a write with its blocks there");
            let what = format!("{mode}, {n} blocks made");
            let d = common::scratch("cond-behind");
            let mut db = Db::create(&d, o.clone()).unwrap();
            db.append(b"k", b"old");
            db.append(b"z", b"z");
            db.commit().unwrap();
            assert!(run_open(&d), "{what}, premise: a run");
            // Held, since the log has nothing to be told of a run landed.
            db.hold_seal_landing(true);
            db.fail_next_wal_write(0);
            db.refuse_blocks(BlockSite::Any, n, u64::MAX);
            let answer = db.put_if(b"k", Some(b"old"), &value);
            db.refuse_blocks(BlockSite::Any, 0, 0);
            db.hold_seal_landing(false);
            let met = !db.fail_no_wal_write();
            let now = read_vec(&db, b"k");
            let made = match &answer {
                Ok(made) => {
                    assert!(made, "{what}: on the key's value");
                    assert!(met, "{what}, premise: the log's step was refused");
                    true
                }
                Err(e) => {
                    assert!(!e.to_string().contains(log), "{what}: {e}");
                    ahead += u32::from(!met);
                    behind += u32::from(met);
                    false
                }
            };
            let want: &[u8] = if made { &value } else { b"old" };
            assert!(now.len() == 1 && now[0] == want, "{what}: {made}");
            match db.commit() {
                Ok(()) => assert!(!met, "{what}: the log's failure is told"),
                Err(e) => assert!(met && e.to_string().contains(log), "{what}: {e}"),
            }
            db.commit()
                .unwrap_or_else(|e| panic!("{what}: told again: {e}"));
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
            if made {
                break;
            }
        }
        assert!(
            ahead > 0 && behind > 0,
            "{mode}: {ahead} ahead, {behind} behind"
        );
    }
}

/// A write after a `sync` that handed the live table to a seal, where the
/// fresh table in its place is refused its memory: the write is refused with
/// its batch, which the commit answers once, and the call returns, with the
/// seal still in flight. The batch after it is made into a fresh table, and the
/// store reopened reads every batch but the one refused.
#[test]
fn a_write_after_a_sync_is_refused_with_its_batch_where_no_table_can_be_made() {
    let _w = common::Watchdog::arm("a write after a sync waited a minute");
    let d = common::scratch("handed-refused");
    let o = Options {
        adaptive_shape: true,
        ..opts()
    };
    let mut db = Db::create(&d, o.clone()).unwrap();
    db.hold_seal_landing(true);
    puts(&mut db, 50);
    db.commit().unwrap();
    db.sync().unwrap();
    assert!(db.table_handed(), "premise: the sync handed the live table");
    let before = all(&db);
    db.refuse_blocks(BlockSite::Any, 0, u64::MAX);
    db.put(b"refused", b"v");
    db.append(b"refused-too", b"v");
    assert!(db.blocks_refused() > 0, "premise: a block refused");
    assert!(db.table_handed(), "premise: no fresh table");
    assert!(db.put_if(b"refused", None, b"v").is_err());
    let e = db.commit().expect_err("the batch is short of its writes");
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "{e}");
    assert_eq!(all(&db), before, "the store as before the batch");
    db.refuse_blocks(BlockSite::Any, 0, 0);
    db.commit().expect("answered once");
    db.put(b"after", b"v");
    db.commit().unwrap();
    assert!(!db.table_handed(), "a fresh table in its place");
    db.hold_seal_landing(false);
    let mut want = before.clone();
    want.insert(b"after".to_vec(), vec![b"v".to_vec()]);
    assert_eq!(all(&db), want);
    db.close().unwrap();
    let db = Db::open(&d, o).unwrap();
    assert_eq!(all(&db), want, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The shared table's value arena block, mapped on huge pages.
#[test]
fn a_refused_huge_block_refuses_a_handles_write() {
    a_refused_shared_write("shared-huge", BlockSite::Huge);
}

/// The shared table's entry slab, whose block is made before the entry's
/// number is claimed (`MemTable::claim_shared`).
#[test]
fn a_refused_shared_slab_block_refuses_a_handles_write() {
    a_refused_shared_write("shared-slab", BlockSite::SlabCell);
}

/// The published snapshot, extended by the keys a scan finds since, is
/// refused its arena's next block by the kernel and by the allocator, and
/// the scan after extends the same arena with the block mapped: the block is
/// given back as it was made, when the seal lets the snapshot go.
#[test]
fn a_snapshots_block_refused_once_is_made_and_given_back() {
    let d = common::scratch("snapshot-once");
    let o = opts();
    let mut db = Db::create(&d, o.clone()).unwrap();
    // Keys of twenty bytes, so that the snapshot's first block is as long as
    // the shortest one mapped, and its second twice that.
    let key = |i: usize| format!("key-{i:016}").into_bytes();
    let h = db.reader().unwrap();
    let mut expect = Store::new();
    for batch in [0..6_000, 6_000..9_000] {
        for i in batch.clone() {
            db.put(&key(i), b"v");
            expect.insert(key(i), vec![b"v".to_vec()]);
        }
        db.commit().unwrap();
        if batch.start != 0 {
            db.refuse_blocks(BlockSite::Snapshot, 0, 2);
            h.scan(b"", usize::MAX, kv(&mut |_, _| {}))
                .expect_err("the premise: the second block refused both ways");
        }
        assert_eq!(all(&h), expect);
    }
    drop(h);
    db.flush().unwrap();
    assert_eq!(all(&db), expect);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle's read-modify-write of a key the table holds, by a value of
/// another length that needs a block of the value arena's, each refused: the
/// refusal is its answer, its closure is not called, and the key holds what
/// it held.
#[test]
fn a_refused_block_refuses_a_handles_read_modify_write() {
    let d = common::scratch("rmw-refused");
    let mut db = Db::create(&d, shared_opts()).unwrap();
    let h = db.writer().unwrap();
    assert!(h.put(b"held", b"one").unwrap());
    db.refuse_blocks(BlockSite::Huge, 0, u64::MAX);
    let mut puts = 0u32;
    while h.put(&puts.to_be_bytes(), &[b'v'; 4096]).is_ok() {
        puts += 1;
        assert!(puts < 1 << 16, "the premise, a block refused");
    }
    assert!(db.blocks_refused() > 0, "the premise, a block refused");
    let mut called = 0;
    let e = h
        .rmw(b"held", &[b'l'; 8192], |_| called += 1)
        .expect_err("the refusal is the write's answer");
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "{e}");
    assert_eq!(called, 0, "a closure of a put not made");
    assert_eq!(read_vec(&h, b"held"), [b"one".to_vec()]);
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A scan whose snapshot of the unsealed keys is refused its arena's block,
/// mapped and then from the allocator: the scan answers the refusal, of
/// the kernel's kind and in its words, with no snapshot made; once the
/// refusal is spent the scan answers right, and the store reopened reads
/// the same.
#[test]
fn a_scan_refused_its_snapshot_answers_the_refusal() {
    let d = common::scratch("snapshot");
    let o = opts();
    let mut db = Db::create(&d, o.clone()).unwrap();
    puts(&mut db, 200);
    db.commit().unwrap();
    db.flush().unwrap();
    let h = db.reader().unwrap();
    // Refused from before the keys the snapshot holds are written, so no
    // pass of the store's own made one that a scan could adopt.
    db.refuse_blocks(BlockSite::Snapshot, 0, u64::MAX);
    for i in 0..50 {
        db.put(format!("late-{i:04}").as_bytes(), b"l");
    }
    db.commit().unwrap();
    let mut expect = Store::new();
    for i in 0..200 {
        expect.insert(format!("key-{i:06}").into_bytes(), vec![b"v".to_vec()]);
    }
    for i in 0..50 {
        expect.insert(format!("late-{i:04}").into_bytes(), vec![b"l".to_vec()]);
    }
    let e = h
        .scan(b"", usize::MAX, kv(&mut |_, _| {}))
        .expect_err("the refusal is the scan's answer");
    assert!(
        db.blocks_refused() >= 2,
        "the premise: the mapping and the allocator's block refused"
    );
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "{e}");
    assert!(
        e.to_string().contains("(injected)"),
        "the refusal's own words: {e}"
    );
    db.refuse_blocks(BlockSite::Snapshot, 0, 0);
    assert_eq!(all(&h), expect, "the scan after, right");
    assert_eq!(all(&db), expect, "the writer's too");
    drop(h);
    drop(db);
    let db = Db::open(&d, o).unwrap();
    assert_eq!(all(&db), expect, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
