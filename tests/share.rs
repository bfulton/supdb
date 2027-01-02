//! The live table shared on demand (`Atomicity::Write`).
//!
//! A store opens with the one writer's table and everything that goes
//! with it. A handle's write asks for a shared table, the writer's next
//! commit installs one, and the store is read as a shared one until the
//! table is settled: frozen by the writer as it leaves it, or closed by
//! the scans once no handle writes it, with no commit. These
//! tests hold the store to every write across each of those changes, and
//! to the form on either side of them.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use supdb::db::BlockSite;
use supdb::{Atomicity, Db, Options, SegmentOptions, SyncPolicy};

mod common;
use common::beside::Beside;
use common::{kv, vf, Watchdog};

/// The held log with no frames, which is where a store shares, and
/// everything else as the engine ships it: the block cache, the upkeep
/// thread and ordered ingest, each of which a shared table stands down.
fn options() -> Options {
    Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        partition_bytes: Some(4 << 10),
        direct_puts: true,
        ..common::machine_options()
    }
}

/// `options` with a run's commits each on its file as it returns.
fn each_written() -> Options {
    Options {
        held_runs_whole: false,
        ..options()
    }
}

/// `options` with the memory stated: for a test that holds a landing while
/// the writer goes on.
fn stated() -> Options {
    Options {
        memory_budget: Some(common::ROOM),
        ..options()
    }
}

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

fn key(i: usize) -> Vec<u8> {
    format!("key-{i:06}").into_bytes()
}

/// Every value of `k`, oldest first, through the writer.
fn values(db: &Db, k: &[u8]) -> Vec<Vec<u8>> {
    let mut got = Vec::new();
    db.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
    got
}

/// Every value of `k`, oldest first, through the handle `r`.
fn handle_values(r: &supdb::Reader, k: &[u8]) -> Vec<Vec<u8>> {
    let mut got = Vec::new();
    r.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
    got
}

/// The store through the writer and through a fresh handle, by point read
/// and by scan, held to `model`: every key's one value, and a scan that
/// lists every key once with it.
fn hold(db: &Db, model: &Model, when: &str) {
    let r = db.reader().unwrap();
    for (k, v) in model {
        assert_eq!(
            values(db, k),
            vec![v.clone()],
            "{when}: the writer's read of {k:?}"
        );
        assert_eq!(
            handle_values(&r, k),
            vec![v.clone()],
            "{when}: a handle's read of {k:?}"
        );
    }
    let want: Vec<(Vec<u8>, Vec<u8>)> = model.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let mut got = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
    )
    .unwrap();
    assert_eq!(got.len(), want.len(), "{when}: the writer's scan");
    assert_eq!(got, want, "{when}: the writer's scan");
    let mut got = Vec::new();
    r.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
    )
    .unwrap();
    assert_eq!(got.len(), want.len(), "{when}: a handle's scan");
    assert_eq!(got, want, "{when}: a handle's scan");
    // And from the middle, a window as a mix's scan takes one.
    if let Some(from) = model.keys().nth(model.len() / 2) {
        let want: Vec<_> = model
            .range(from.clone()..)
            .take(50)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut got = Vec::new();
        r.scan(from, 50, kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))))
            .unwrap();
        assert_eq!(got, want, "{when}: a handle's window");
    }
}

/// A handle's write made, the writer's commit asked wherever it was
/// refused, as a caller's remedy for a full table is.
fn write(db: &mut Db, mut once: impl FnMut() -> supdb::Result<bool>) {
    for _ in 0..8 {
        if once().unwrap() {
            return;
        }
        db.commit().unwrap();
    }
    panic!("a handle's write refused past every commit");
}

/// `v` as `k`'s one value, by the writer's calls that ask for no shared table
/// as its puts do (`Atomicity::Write`): where a test has the one writer's
/// table stand until a handle writes.
fn lay(db: &mut Db, k: &[u8], v: &[u8]) {
    db.delete(k);
    db.append(k, v);
}

/// A store loaded in key order and written out of it, scanned so that its
/// block cache holds forms, and with writes unsealed in its live table.
fn loaded(name: &str, o: Options) -> (PathBuf, Db, Model) {
    let d = common::scratch(name);
    let mut db = Db::create(&d, o).unwrap();
    let mut model = Model::new();
    for i in 0..3000 {
        let (k, v) = (key(i * 2), format!("loaded-{i}").into_bytes());
        db.append(&k, &v);
        model.insert(k, v);
        if i % 100 == 99 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    db.settle().unwrap();
    for i in (0..3000).step_by(7) {
        let (k, v) = (key(i * 2), format!("put-{i}").into_bytes());
        lay(&mut db, &k, &v);
        model.insert(k, v);
    }
    db.commit().unwrap();
    hold(&db, &model, "loaded");
    (d, db, model)
}

/// The whole of it on one thread. A handle's write to the one writer's
/// table is refused and asks; the commit after it installs a shared table,
/// and nothing before it does. Scans beside the handle while it is idle
/// close the table, and its next write shares again. The handle's writes
/// and the writer's own land in it. With the handle gone and the writer's work come to the
/// table's entries, a commit leaves the table, and the store reads through
/// its block cache again once the table has landed. Every read and scan,
/// through the writer and a handle, answers the model at each step, and
/// after a flush and a reopen.
#[test]
fn a_handles_write_shares_the_table_and_the_writer_takes_it_back() {
    let _w = Watchdog::arm("the sharing lifecycle waited a minute");
    let (d, mut db, mut model) = loaded("lifecycle", options());
    assert!(!db.sharing(), "a store opens with the one writer's table");
    assert_eq!(db.share_counts(), [0, 0, 0]);
    // A commit with nothing asked shares nothing.
    db.commit().unwrap();
    assert!(!db.sharing());

    let r = db.reader().unwrap();
    let (k, v) = (key(1), b"handle-first".to_vec());
    assert!(
        !r.put(&k, &v).unwrap(),
        "the one writer's table takes no handle's write"
    );
    assert!(
        !db.sharing(),
        "asking installs nothing: the writer's commit does"
    );
    assert!(values(&db, &k).is_empty(), "a refused write wrote nothing");
    db.commit().unwrap();
    assert!(
        db.sharing(),
        "the commit after a handle asked installs a shared table"
    );
    assert_eq!(db.share_counts(), [1, 0, 0]);
    assert!(r.put(&k, &v).unwrap(), "the shared table takes it");
    model.insert(k, v);
    hold(&db, &model, "shared, one handle's write");
    // The handle alive and idle through the hold's scans, which asked for
    // more than its one entry: they closed the table, and the handle's
    // next write is refused until a commit shares again.
    assert_eq!(
        [r.stats().share_closed, r.stats().share_settled],
        [1, 1],
        "scans beside a handle alive and idle left the table shared"
    );

    // The handle's writes and the writer's own, old keys and new.
    for i in 0..400 {
        let (k, v) = (key(i * 5 + 1), format!("handle-{i}").into_bytes());
        write(&mut db, || r.put(&k, &v));
        model.insert(k, v);
        let (k, v) = (key(i * 6), format!("writer-{i}").into_bytes());
        lay(&mut db, &k, &v);
        model.insert(k, v);
        if i % 50 == 49 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    assert!(db.sharing(), "a handle that writes holds the table shared");
    assert_eq!(
        db.share_counts()[1],
        0,
        "and the writer leaves none while it lives"
    );
    hold(&db, &model, "shared, both writing");
    // A write after the hold's scans puts them beside a handle that writes.
    let (k, v) = (key(3), b"after-the-hold".to_vec());
    write(&mut db, || r.put(&k, &v));
    model.insert(k, v);

    // The handle gone: the writer's work pays the table's rent first.
    drop(r);
    db.commit().unwrap();
    assert!(
        db.sharing(),
        "a commit with no work of the writer's since leaves nothing"
    );
    assert_eq!(db.share_counts()[1], 0);
    for i in 0..8000 {
        let (k, v) = (key(i % 6000), format!("rent-{i}").into_bytes());
        lay(&mut db, &k, &v);
        model.insert(k, v);
        if i % 100 == 99 {
            db.commit().unwrap();
        }
        if db.share_counts()[1] > 0 {
            break;
        }
    }
    assert_eq!(
        db.share_counts()[1],
        1,
        "the writer left the table once its rent was paid"
    );
    assert_eq!(
        db.upkeep_abandon_state().1,
        0,
        "the shared table was kept for a look as it was left"
    );
    db.settle().unwrap();
    assert!(
        !db.sharing(),
        "and the store is the one writer's once the table has landed"
    );
    hold(&db, &model, "after the way back");
    // The block cache serves again: a handle's scans take the block path.
    let r = db.reader().unwrap();
    let (_, block0) = db.reader_scans();
    for i in 0..20 {
        r.scan(&key(i * 100), 50, kv(&mut |_, _| {})).unwrap();
    }
    assert!(
        db.reader_scans().1 > block0,
        "a handle's scans took the merge path with no shared table standing"
    );
    drop(r);
    db.flush().unwrap();
    db.settle().unwrap();
    hold(&db, &model, "after the flush");
    db.close().unwrap();
    let db = Db::open(&d, options()).unwrap();
    hold(&db, &model, "after a reopen");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle's write of a key, asking the writer behind `db` wherever it
/// is refused, from a thread that shares the writer with others.
fn write_locked(db: &Mutex<Db>, mut once: impl FnMut() -> supdb::Result<bool>) {
    for _ in 0..1000 {
        if once().unwrap() {
            return;
        }
        db.lock().unwrap().commit().unwrap();
    }
    panic!("a handle's write refused past every commit");
}

/// The writer's work until the live table is its own again: puts over
/// keys of its own, committed, as the rent asks of it -- or until one of
/// them fills the table, whose seal leaves it too. Every put committed
/// before it returns, since a handle reads the one writer's table to its
/// last commit.
fn pay_rent(db: &mut Db, model: &mut Model, tag: &str) {
    for i in 0..200_000 {
        if !db.live_shared() {
            db.commit().unwrap();
            return;
        }
        let (k, v) = (
            format!("writer-{:05}", i % 2000).into_bytes(),
            format!("{tag}-{i}").into_bytes(),
        );
        lay(db, &k, &v);
        model.insert(k, v);
        if i % 100 == 99 {
            db.commit().unwrap();
        }
    }
    panic!(
        "the writer never left the shared table: {:?}",
        db.share_counts()
    );
}

/// While a shared table stands the store keeps nothing a handle's write
/// could not reach: the writer's block tables go at the flip, no block is
/// built by a scan or a commit, no builder is started, nothing is lent to
/// the upkeep thread, no table is kept for its look, and claiming a handle
/// sorts no snapshot for it. A scan made before a handle overwrites a key
/// and one made after both read what the key holds, which a form built by
/// the first would not. Once the writer has left the table, its freeze has
/// settled it, and the store reads through its block cache over it before
/// it has landed, every write after reaching the forms.
#[test]
fn nothing_is_built_lent_or_kept_while_a_shared_table_stands() {
    stood_down("stood-down", options());
}

/// The same with a builder started ahead at a state's first scan
/// (`Options::ahead_in_core_scans_div` at zero), which reads the state's
/// tables on a thread of its own: none is started over a shared table.
#[test]
fn no_builder_is_started_ahead_over_a_shared_table() {
    stood_down(
        "stood-down-ahead",
        Options {
            ahead_in_core_scans_div: 0,
            scan_cache_ahead_min_blocks: 0,
            forms_settle_backlog_pct: 0,
            commit_forms: true,
            l0_trigger: 64,
            ..options()
        },
    );
}

fn stood_down(name: &str, o: Options) {
    let _w = Watchdog::arm("the stood-down test waited a minute");
    // It holds a landing while the writer freezes: the memory is stated.
    let o = Options {
        memory_budget: Some(common::ROOM),
        ..o
    };
    // Under the stride switch the compact form is forced, a store read out
    // of core, where no builder is started ahead at all: the variant is
    // then the test above.
    let ahead = o.ahead_in_core_scans_div == 0 && !common::stride_switch();
    let (d, mut db, mut model) = loaded(name, o);
    if ahead {
        // A seal beside a handle the forms are for, and the first scan of
        // the state it publishes starts one, in the store as it opens.
        let h = db.reader().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        db.scan(b"", 1, kv(&mut |_, _| {})).unwrap();
        db.settle().unwrap();
        drop(h);
        assert!(
            db.forms_events()[2] > 0,
            "a scan of the sealed store started no builder: the test has none to see stood down"
        );
        db.scan(b"", usize::MAX, kv(&mut |_, _| {})).unwrap();
        for i in (0..3000).step_by(11) {
            let (k, v) = (key(i * 2), format!("again-{i}").into_bytes());
            lay(&mut db, &k, &v);
            model.insert(k, v);
        }
        db.commit().unwrap();
        db.scan(b"", usize::MAX, kv(&mut |_, _| {})).unwrap();
    }
    assert!(
        db.block_cache_bytes() > 0,
        "the loaded store's scans built no block: the test has nothing to see go"
    );
    let r = db.reader().unwrap();
    let (k, v) = (key(3), b"asks".to_vec());
    write(&mut db, || r.put(&k, &v));
    model.insert(k, v);
    assert!(db.sharing());
    assert_eq!(
        db.block_cache_bytes(),
        0,
        "the writer's tables stood through the flip"
    );
    assert_eq!(
        db.upkeep_abandon_state().1,
        0,
        "the table the flip froze was kept for a look that no table waits on"
    );
    let built = db.blocks_built();
    let events = db.forms_events();
    let upkeep = db.upkeep_counts();
    let land = db.zpage_counts().land_bound_walks;
    for round in 0..20 {
        for i in 0..40 {
            // Keys the store holds, overwritten where a scan has read them.
            let (k, v) = (
                key((round * 40 + i) * 2),
                format!("over-{round}-{i}").into_bytes(),
            );
            write(&mut db, || r.put(&k, &v));
            model.insert(k, v);
            let (k, v) = (key(i * 2 + 1), format!("own-{round}-{i}").into_bytes());
            lay(&mut db, &k, &v);
            model.insert(k, v);
        }
        db.commit().unwrap();
        let mut got = Vec::new();
        db.scan(
            &key(round * 80),
            80,
            kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
        let want: Vec<_> = model
            .range(key(round * 80)..)
            .take(80)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert_eq!(got, want, "round {round}: the writer's window");
        let mut got = Vec::new();
        r.scan(
            &key(round * 80),
            80,
            kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))),
        )
        .unwrap();
        assert_eq!(got, want, "round {round}: the handle's window");
    }
    // A seal beside the handle, near the scans above: its landing walks
    // no piece's bounds for tables that do not stand.
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(db.live_shared());
    assert_eq!(
        db.zpage_counts().land_bound_walks,
        land,
        "a landing walked a piece's bounds beside a shared table"
    );
    // A handle claimed over a shared table has nothing sorted for it: new
    // keys since the last scan, and no snapshot built or extended.
    for i in 0..50 {
        let (k, v) = (format!("new-{i:04}").into_bytes(), b"new".to_vec());
        write(&mut db, || r.put(&k, &v));
        model.insert(k, v);
    }
    db.commit().unwrap();
    let snaps = (db.snapshot_builds(), db.snapshot_extends());
    for _ in 0..5 {
        drop(db.reader().unwrap());
    }
    assert_eq!(
        (db.snapshot_builds(), db.snapshot_extends()),
        snaps,
        "a claim sorted the shared table"
    );
    assert!(db.sharing());
    assert_eq!(
        db.blocks_built(),
        built,
        "a block was built over a shared table"
    );
    let now = db.forms_events();
    assert_eq!(
        now[2], events[2],
        "a builder was started over a shared table"
    );
    assert_eq!(
        now[4], events[4],
        "a builder's forms were installed over one"
    );
    assert_eq!(
        (now[6], now[7]),
        (events[6], events[7]),
        "a commit filled forms over one"
    );
    let now = db.upkeep_counts();
    assert_eq!(
        (now[0], now[1]),
        (upkeep[0], upkeep[1]),
        "the upkeep was lent beside a shared table: passes and takes"
    );
    assert_eq!(db.block_cache_bytes(), 0);
    hold(&db, &model, "shared");
    drop(r);
    db.commit().unwrap();
    // The writer leaves the table, whose freeze settles it: nothing writes
    // a frozen table, the shared one's writes all made before any form of
    // the store was, so the store reads through its block cache over the
    // table while it is still on its way to a segment, and every write
    // after reaches the forms as the one writer's do.
    let built = db.blocks_built();
    let ahead_installed = db.forms_events()[4];
    db.hold_seal_landing(true);
    pay_rent(&mut db, &mut model, "rent");
    assert!(
        !db.live_shared() && !db.sharing() && db.frozen_tables() > 0,
        "the table left has landed under its hold, or still stands the cache down: frozen {}",
        db.frozen_tables()
    );
    for i in 0..20 {
        db.scan(&key(i * 200), 50, kv(&mut |_, _| {})).unwrap();
    }
    // Built by the scans, or by a builder ahead whose forms they took.
    assert!(
        db.blocks_built() != built || db.forms_events()[4] != ahead_installed,
        "no block built over a settled shared table on its way to a segment"
    );
    hold(&db, &model, "left, landing held");
    for i in (0..3000).step_by(13) {
        let (k, v) = (key(i * 2), format!("after-{i}").into_bytes());
        lay(&mut db, &k, &v);
        model.insert(k, v);
    }
    db.commit().unwrap();
    hold(&db, &model, "written after the leave, landing held");
    db.hold_seal_landing(false);
    db.settle().unwrap();
    assert!(!db.sharing());
    hold(&db, &model, "back");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A shared table nothing was written into is left without a seal: frozen
/// so that its writers are waited out, found empty and taken off the
/// frozen list, the store the one writer's at once.
#[test]
fn an_empty_shared_table_is_left_without_a_seal() {
    let _w = Watchdog::arm("the empty table's test waited a minute");
    let (d, mut db, model) = loaded("empty", options());
    db.flush().unwrap();
    db.settle().unwrap();
    let r = db.reader().unwrap();
    assert!(!r.put(&key(1), b"never").unwrap());
    db.commit().unwrap();
    assert!(db.sharing());
    assert_eq!(db.share_counts(), [1, 0, 0]);
    drop(r);
    let joins = db.seal_waits().joins;
    // The first look to find no handle starts the rent; the second finds
    // it paid, an empty table's being nothing.
    db.commit().unwrap();
    assert!(db.sharing(), "left at the first look to find no handle");
    db.commit().unwrap();
    assert_eq!(db.share_counts(), [1, 1, 0]);
    assert!(
        !db.sharing(),
        "an empty table left the frozen list at its freeze"
    );
    assert_eq!(
        db.seal_waits().joins,
        joins,
        "a seal was handed for an empty table"
    );
    hold(&db, &model, "left empty");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle whose write takes the shared table as the writer is leaving
/// it -- after the writer's look found no handle, before its freeze has
/// closed the table -- is waited for and its write kept: the table is
/// judged empty only once its writers are out, and one with a write in it
/// is sealed. A write that comes once the table is closed is refused, and
/// made again it asks for a table of its own.
#[test]
fn a_write_that_lands_as_the_writer_leaves_the_table_is_kept() {
    let _w = Watchdog::arm("the late write's test waited a minute");
    let (d, mut db, mut model) = loaded("late", options());
    db.flush().unwrap();
    db.settle().unwrap();
    let r = db.reader().unwrap();
    assert!(!r.put(&key(1), b"never").unwrap());
    db.commit().unwrap();
    assert!(db.sharing());
    drop(r);
    db.commit().unwrap();
    // The handles that will write late: made now, and on no list until
    // they write, so the writer's look finds no handle and leaves the table.
    let late = db.reader().unwrap();
    let later = db.reader().unwrap();
    let gate = db.reader().unwrap();
    db.hold_unshare(true);
    db.hold_shared_closed(true);
    // A handle's write waits between taking the table and writing it.
    db.hold_shared_writes(200_000);
    let (k, v) = (key(7), b"late".to_vec());
    let held = gate.shared_writes_held();
    let (late, later) = std::thread::scope(|s| {
        let leaving = s.spawn(|| db.commit().unwrap());
        while !gate.unshare_holding() {
            assert!(!leaving.is_finished(), "the commit left no table");
            std::thread::yield_now();
        }
        // The table is empty and open: the late write takes it and waits.
        let (lk, lv) = (k.clone(), v.clone());
        let writing = s.spawn(move || {
            assert!(late.put(&lk, &lv).unwrap(), "an open table refused a write");
            late
        });
        while gate.shared_writes_held() == held {
            assert!(!writing.is_finished(), "the late write did not wait");
            std::thread::yield_now();
        }
        // The writer closes the table and waits the write out: the write
        // returns, having landed, and the freeze holds with the table
        // closed and not yet published, where a write is refused.
        gate.release_unshare();
        let late = writing.join().unwrap();
        while !gate.shared_closed_holding() {
            std::thread::yield_now();
        }
        let refused = later.put(&key(9), b"later").unwrap();
        // Settled by the freeze and not yet published frozen: the state
        // still stands the cache down, as it did while the table was open,
        // for whatever reads it in the moment -- a landing that took it
        // for a store no handle wrote walked its pieces' bounds.
        let stood = gate.sharing_read();
        gate.release_shared_closed();
        leaving.join().unwrap();
        assert!(!refused, "a closed table took a write");
        assert!(
            stood,
            "a live table the writer's freeze had settled read as left before the freeze published"
        );
        (late, later)
    });
    db.hold_shared_writes(0);
    model.insert(k.clone(), v.clone());
    assert_eq!(db.share_counts()[1], 1);
    assert_eq!(
        handle_values(&late, &k),
        vec![v.clone()],
        "the late write went with a table taken for an empty one"
    );
    // The refused write made again: it meets the one writer's table and
    // asks, and the commit installs a table for it.
    let (k, v) = (key(9), b"later".to_vec());
    write(&mut db, || later.put(&k, &v));
    model.insert(k, v);
    assert!(db.live_shared());
    hold(&db, &model, "after the late writes");
    drop((late, later, gate));
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(!db.sharing());
    hold(&db, &model, "landed");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A seal makes the next table, so with no handle that writes it makes
/// the one writer's: a flush of a shared store leaves it the writer's
/// with no rent paid, beside a handle alive and idle as beside none.
#[test]
fn a_seal_with_no_handle_writing_makes_the_next_table_the_writers() {
    let _w = Watchdog::arm("the seal's choice waited a minute");
    let (d, mut db, mut model) = loaded("seal", options());
    let r = db.reader().unwrap();
    for i in 0..300 {
        let (k, v) = (key(i * 3 + 1), format!("shared-{i}").into_bytes());
        write(&mut db, || r.put(&k, &v));
        model.insert(k, v);
    }
    assert!(db.sharing());
    // A seal beside a handle that writes keeps the table's kind.
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(
        db.sharing(),
        "a seal beside a writing handle left the shared form"
    );
    assert_eq!(db.share_counts(), [1, 0, 0]);
    let (k, v) = (key(5), b"after-the-seal".to_vec());
    assert!(
        r.put(&k, &v).unwrap(),
        "the table after the seal took no write"
    );
    model.insert(k, v);
    // The commit after the write finds the handle has written; the one
    // after that finds it alive and idle, and a seal beside an idle handle
    // makes the one writer's table as one beside none does.
    db.commit().unwrap();
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(
        db.share_counts(),
        [1, 0, 1],
        "a seal beside a handle alive and idle kept the shared form"
    );
    assert!(!db.sharing());
    // Nor does a commit install a table for a handle that wrote before.
    db.commit().unwrap();
    assert!(
        !db.sharing(),
        "a commit installed a table for a handle alive and idle"
    );
    drop(r);
    hold(&db, &model, "flushed");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle asks while a run of ordered ingest is open with a batch
/// staged: the run is closed with every write of it, the shared table
/// installed, and the writer's keys above the store's greatest go into
/// the shared table beside the handle's, where a run would have taken the
/// live table's place.
#[test]
fn a_run_of_ordered_ingest_closes_for_a_handle_that_asks() {
    let _w = Watchdog::arm("the open run's test waited a minute");
    let d = common::scratch("run");
    let mut db = Db::create(&d, options()).unwrap();
    let mut model = Model::new();
    for i in 0..500 {
        let (k, v) = (key(i), format!("run-{i}").into_bytes());
        db.append(&k, &v);
        model.insert(k, v);
        if i % 100 == 99 && i < 400 {
            db.commit().unwrap();
        }
    }
    let r = db.reader().unwrap();
    assert!(!r.put(b"handle", b"first").unwrap());
    db.commit().unwrap();
    assert!(db.sharing());
    assert!(r.put(b"handle", b"first").unwrap());
    model.insert(b"handle".to_vec(), b"first".to_vec());
    hold(&db, &model, "the run closed");
    assert_eq!(
        r.stats().share_closed,
        1,
        "the hold's scans beside a handle idle through them left the table open"
    );
    for i in 500..800 {
        let (k, v) = (key(i), format!("above-{i}").into_bytes());
        db.append(&k, &v);
        model.insert(k, v);
        // The hold's scans beside the handle, idle through them, closed
        // the table: its first write here is refused and a commit shares
        // again.
        write(&mut db, || {
            r.put(b"handle", format!("beside-{i}").as_bytes())
        });
        model.insert(b"handle".to_vec(), format!("beside-{i}").into_bytes());
    }
    db.commit().unwrap();
    assert!(db.sharing());
    hold(&db, &model, "written above the store");
    drop(r);
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(!db.sharing());
    hold(&db, &model, "flushed");
    db.close().unwrap();
    let db = Db::open(&d, options()).unwrap();
    hold(&db, &model, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle asks, and the run's file refuses the write made since the last
/// commit as the look closes the run: nothing is taken back, since the write
/// was seen as it was made. The commit that looked, a claim's too, goes on with
/// it in the run and answers `Ok`, and the next one the refusal, once. Then the
/// run closes for the handle, and the store reopens with every write.
/// With a commit in the run before it and with none, where the run's first
/// write is the one that fails. Each commit on its file as it returns
/// (`Options::held_runs_whole` off).
#[test]
fn a_write_the_run_refuses_at_the_look_is_the_next_commits_error_and_stays() {
    let _w = Watchdog::arm("the refused write's test waited a minute");
    for (before, claim) in [(true, false), (false, false), (true, true)] {
        let what = format!("a commit before: {before}, a claim: {claim}");
        let d = common::scratch("look-drops");
        let mut db = Db::create(&d, each_written()).unwrap();
        if before {
            db.append(&key(0), b"a");
            db.commit().unwrap();
            assert!(db.run_attends().is_some(), "{what}: a run is open");
        }
        let r = db.reader().unwrap();
        assert!(!r.put(b"handle", b"v").unwrap(), "{what}: refused");
        db.append(&key(1), b"x");
        let was = db.seal_waits().batches_dropped;
        db.fail_next_run_write();
        let got = if claim {
            db.writer().map(drop)
        } else {
            db.commit()
        };
        assert!(!db.fail_no_run_write(), "{what}: the write was failed");
        got.unwrap_or_else(|e| panic!("{what}: the commit that looked: {e}"));
        let first: &[Vec<u8>] = if before { &[b"a".to_vec()] } else { &[] };
        let holds = |db: &Db, at: &str| {
            assert_eq!(values(db, &key(0)), first, "{what}, {at}");
            assert_eq!(values(db, &key(1)), [b"x".to_vec()], "{what}, {at}");
        };
        holds(&db, "refused");
        assert_eq!(handle_values(&r, &key(1)), [b"x".to_vec()], "{what}");
        let e = db.commit().expect_err("the refused write");
        assert_ne!(e.kind(), supdb::ErrorKind::Kept, "{what}: {e}");
        assert_eq!(db.seal_waits().batches_dropped, was, "{what}");
        write(&mut db, || r.put(b"handle", b"v"));
        assert!(db.live_shared(), "{what}: a later look closed it");
        holds(&db, "written beside");
        drop(r);
        db.sync().unwrap();
        db.crash();
        let db = Db::open(&d, each_written()).unwrap();
        holds(&db, "reopened");
        assert_eq!(values(&db, b"handle"), [b"v".to_vec()], "{what}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A handle asks, and the run's file refuses what the run's commits left for
/// a whole piece (`Options::held_runs_whole`) as the look closes it: the
/// batch staged behind it is committed, and with the one before it stays in
/// the run, which the look leaves open. The commit that looked, a claim's
/// too, answers `Ok`, and the next one the refusal, once. Nothing is lost:
/// the run closes at a later look, and the store reopens with every batch.
#[test]
fn a_held_runs_tail_refused_at_the_look_is_the_next_commits_error() {
    let _w = Watchdog::arm("the refused tail's test waited a minute");
    for claim in [false, true] {
        let d = common::scratch("look-tail");
        let mut db = Db::create(&d, options()).unwrap();
        db.append(&key(0), b"a");
        db.commit().unwrap();
        assert!(db.run_attends().is_some(), "premise: a run is open");
        let r = db.reader().unwrap();
        assert!(!r.put(b"handle", b"v").unwrap(), "premise: refused");
        db.append(&key(1), b"x");
        let was = db.seal_waits().batches_dropped;
        db.fail_next_run_write();
        let got = if claim {
            db.writer().map(drop)
        } else {
            db.commit()
        };
        assert!(!db.fail_no_run_write(), "claim {claim}: the write failed");
        got.expect("the batch is committed in the run");
        db.commit().expect_err("the refused write");
        assert_eq!(db.seal_waits().batches_dropped, was, "claim {claim}");
        assert!(db.run_attends().is_some(), "claim {claim}: the run is open");
        let holds = |db: &Db, at: &str| {
            assert_eq!(values(db, &key(0)), [b"a".to_vec()], "{at}: {claim}");
            assert_eq!(values(db, &key(1)), [b"x".to_vec()], "{at}: {claim}");
        };
        holds(&db, "refused");
        write(&mut db, || r.put(b"handle", b"v"));
        assert!(db.live_shared(), "claim {claim}: a later look closed it");
        drop(r);
        db.sync().unwrap();
        db.crash();
        let db = Db::open(&d, options()).unwrap();
        holds(&db, "reopened");
        assert_eq!(values(&db, b"handle"), [b"v".to_vec()], "claim {claim}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A handle asks, and the look's close of the run meets a failure the store
/// keeps, once the batch written behind it is in the run: the batch it
/// committed is committed, which the commit answers, and the calls after it
/// answer what is kept.
#[test]
fn a_batch_the_look_commits_is_answered_ok_beside_a_failure_the_store_keeps() {
    let _w = Watchdog::arm("the committed batch's test waited a minute");
    let d = common::scratch("look-commits");
    let mut db = Db::create(&d, each_written()).unwrap();
    db.append(&key(0), b"a");
    db.commit().unwrap();
    assert!(db.run_attends().is_some(), "premise: a run is open");
    let r = db.reader().unwrap();
    assert!(!r.put(b"handle", b"v").unwrap(), "premise: refused");
    db.append(&key(1), b"x");
    let was = db.seal_waits().batches_dropped;
    // The run's file gone from its name: its close is lost.
    for e in std::fs::read_dir(&d).unwrap() {
        let p = e.unwrap().path();
        if p.to_string_lossy().contains("direct") {
            std::fs::remove_file(p).unwrap();
        }
    }
    db.commit().expect("the batch is committed in the run");
    assert_eq!(db.seal_waits().batches_dropped, was);
    assert_eq!(values(&db, &key(1)), [b"x".to_vec()]);
    for _ in 0..2 {
        db.append(&key(2), b"y");
        db.commit().expect_err("the kept failure");
    }
    // Seen as they were made, for all that no commit answers them.
    assert_eq!(values(&db, &key(2)), [b"y".to_vec(), b"y".to_vec()]);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle asks, and the look's close of the run meets a failure the store
/// keeps before the batch written behind it is in the run, its thread's sync of
/// the run's file: no file will have the batch, so the commit answers the failure,
/// as every call after it does.
#[test]
fn a_batch_the_look_could_not_commit_is_answered_by_the_failure_the_store_keeps() {
    let _w = Watchdog::arm("the batch in no run's test waited a minute");
    let failed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let d = common::scratch("look-kept");
    let o = Options {
        segment: SegmentOptions {
            write_piece: 4096,
            sync_ahead: 16384,
            fail_helper_syncs: Some(failed.clone()),
            ..SegmentOptions::default()
        },
        ..each_written()
    };
    let mut db = Db::create(&d, o).unwrap();
    for i in 0..3000 {
        db.append(&key(i), b"a");
    }
    db.commit().unwrap();
    assert!(db.run_attends().is_some(), "premise: a run is open");
    let r = db.reader().unwrap();
    assert!(!r.put(b"handle", b"v").unwrap(), "premise: refused");
    common::wait_for("the run's thread to fail a sync", || {
        failed.load(std::sync::atomic::Ordering::Acquire) > 0
    });
    db.append(&key(3000), b"x");
    for _ in 0..2 {
        let e = db.commit().expect_err("a batch in no file");
        assert_eq!(e.kind(), supdb::ErrorKind::Kept, "{e}");
    }
    assert_eq!(values(&db, &key(3000)), [b"x".to_vec()], "as it was made");
    drop((r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A store that commits batches (`Atomicity::Batch`, the default) refuses a
/// handle's write, whether it logs them or not.
#[test]
fn a_store_that_commits_batches_shares_nothing() {
    for (name, o) in [
        ("logged", common::machine_options()),
        (
            "unlogged",
            Options {
                sync: SyncPolicy::Unlogged,
                ..common::machine_options()
            },
        ),
    ] {
        let d = common::scratch(name);
        let mut db = Db::create(&d, o).unwrap();
        let r = db.reader().unwrap();
        assert!(
            r.put(b"k", b"v").is_err(),
            "{name}: a handle's write was taken"
        );
        db.commit().unwrap();
        assert!(!db.sharing(), "{name}");
        assert_eq!(db.share_counts(), [0, 0, 0], "{name}");
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Round after round: handles on three threads write keys of their own and
/// keys in common while a fourth reads and scans and the writer, behind
/// its lock, writes and scans beside them, under a table small enough to
/// freeze many times a round; then the handles go, the writer pays the
/// table's rent and the store is the one writer's again, with its block
/// cache, until the next round's first write. Each thread reads its own
/// writes back as it makes them; every value a read or a scan meets is
/// one write's whole; and after each round, shared and back, every key
/// reads what its last write left, by point read and by scan, through the
/// writer and a handle.
#[test]
fn handles_share_the_table_and_the_writer_takes_it_back_round_after_round() {
    const THREADS: usize = 3;
    const OWN: usize = 600;
    const COMMON: usize = 200;
    const ROUNDS: usize = 3;
    let _w = Watchdog::arm("the rounds of sharing waited a minute");
    let o = Options {
        seal_bytes: 96 << 10,
        seal_max_pct: 0,
        ..options()
    };
    let (d, db, mut model) = loaded("rounds", o.clone());
    let db = Mutex::new(db);
    let own_key = |t: usize, i: usize| format!("own-{t}-{i:05}").into_bytes();
    let common_key = |i: usize| format!("common-{i:05}").into_bytes();
    let mut common_written = false;
    for round in 0..ROUNDS {
        let handles: Vec<supdb::Reader> = {
            let db = db.lock().unwrap();
            (0..THREADS + 1).map(|_| db.reader().unwrap()).collect()
        };
        let shares0 = db.lock().unwrap().share_counts();
        assert!(!db.lock().unwrap().sharing(), "round {round} began shared");
        let stop = AtomicBool::new(false);
        let beside = Beside::new(1);
        std::thread::scope(|s| {
            // The reader stopped however this thread leaves the scope: a
            // failure here would otherwise wait on it for ever.
            let _stop = StopOnDrop(&stop);
            let mut handles = handles.into_iter();
            let reader = handles.next().unwrap();
            let watcher = {
                let (stop, beside) = (&stop, &beside);
                s.spawn(move || {
                    let _reading = beside.reader(0, stop);
                    let mut seen = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        for i in 0..COMMON {
                            reader
                                .read_all(
                                    &common_key(i),
                                    vf(&mut |v| {
                                        assert!(v.starts_with(b"common-"), "a value torn: {v:?}");
                                        seen += 1;
                                    }),
                                )
                                .unwrap();
                        }
                        let mut last: Option<Vec<u8>> = None;
                        reader
                            .scan(
                                b"common-",
                                COMMON,
                                kv(&mut |k, v| {
                                    assert!(
                                        last.as_deref().is_none_or(|l| l < k),
                                        "a scan out of order or twice at {k:?}"
                                    );
                                    last = Some(k.to_vec());
                                    if k.starts_with(b"common-") {
                                        assert!(v.starts_with(b"common-"), "a scanned value torn");
                                    }
                                }),
                            )
                            .unwrap();
                        beside.read(0, seen);
                    }
                    seen
                })
            };
            let writers: Vec<_> = handles
                .enumerate()
                .map(|(t, r)| {
                    let (db, beside) = (&db, &beside);
                    s.spawn(move || {
                        for i in 0..OWN {
                            let k = own_key(t, i);
                            let first = format!("{round}-{t}-{i}-first").into_bytes();
                            let second = format!("{round}-{t}-{i}-second").into_bytes();
                            write_locked(db, || r.put(&k, &first));
                            assert_eq!(handle_values(&r, &k), vec![first.clone()], "its put");
                            write_locked(db, || r.put(&k, &second));
                            assert_eq!(handle_values(&r, &k), vec![second.clone()], "its second");
                            let c = common_key((i * 7 + t) % COMMON);
                            write_locked(db, || {
                                r.put(&c, format!("common-{round}-{t}-{i}").as_bytes())
                            });
                            if (i + 1).is_multiple_of(OWN / 4) {
                                beside.through();
                            }
                        }
                    })
                })
                .collect();
            // The writer beside them: its own keys, committed, and scans.
            let mut own = Vec::new();
            for i in 0..300 {
                let (k, v) = (
                    format!("writer-{:05}", i % 2000).into_bytes(),
                    format!("beside-{round}-{i}").into_bytes(),
                );
                let mut db = db.lock().unwrap();
                lay(&mut db, &k, &v);
                own.push((k, v));
                if i % 20 == 19 {
                    db.commit().unwrap();
                    db.scan(&key(i * 10), 30, kv(&mut |_, _| {})).unwrap();
                }
            }
            let done: Vec<_> = writers.into_iter().map(|h| h.join()).collect();
            stop.store(true, Ordering::Relaxed);
            let seen = watcher.join();
            for d in done {
                if let Err(p) = d {
                    std::panic::resume_unwind(p);
                }
            }
            match seen {
                Ok(n) => assert!(n > 0, "round {round}: the watcher read nothing"),
                Err(p) => std::panic::resume_unwind(p),
            }
            for (k, v) in own {
                model.insert(k, v);
            }
        });
        common_written = true;
        for t in 0..THREADS {
            for i in 0..OWN {
                model.insert(
                    own_key(t, i),
                    format!("{round}-{t}-{i}-second").into_bytes(),
                );
            }
        }
        let mut db = db.lock().unwrap();
        db.commit().unwrap();
        assert!(
            db.share_counts()[0] > shares0[0],
            "round {round}: no table installed for the handles"
        );
        // Shared still, or left already: the writer's commits beside the
        // last of the handles' writes may have found none of them alive.
        hold_with_common(
            &db,
            &model,
            COMMON,
            common_written,
            &format!("round {round}, written"),
        );
        pay_rent(&mut db, &mut model, &format!("rent-{round}"));
        db.settle().unwrap();
        assert!(!db.sharing(), "round {round}: the store stayed shared");
        hold_with_common(
            &db,
            &model,
            COMMON,
            common_written,
            &format!("round {round}, back"),
        );
    }
    let mut db = db.into_inner().unwrap();
    assert!(
        db.seal_waits().joins >= 8,
        "the rounds froze {} tables, too few to cross a freeze beside the handles",
        db.seal_waits().joins
    );
    db.flush().unwrap();
    db.settle().unwrap();
    hold_with_common(&db, &model, COMMON, common_written, "flushed");
    db.close().unwrap();
    let db = Db::open(&d, o).unwrap();
    hold_with_common(&db, &model, COMMON, common_written, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store's keys, each with its values, oldest first.
type Lists = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

/// A life's choices, from its seed.
struct Draw(u64);

impl Draw {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn of<T: Copy>(&mut self, these: &[T]) -> T {
        these[self.next() as usize % these.len()]
    }

    /// The empty key, one at either end of the order, a long one, or one of
    /// ninety.
    fn key(&mut self) -> Vec<u8> {
        let n = self.next() as usize;
        match self.next() % 16 {
            0 => Vec::new(),
            1 => vec![0xff; 1 + n % 4],
            2 => vec![0; 1 + n % 4],
            3 => [&[b'L'; 3000][..], &[n as u8 % 4]].concat(),
            4..=7 => format!("u{}", n % 40).into_bytes(),
            _ => (n as u32 % 50).to_be_bytes().to_vec(),
        }
    }

    /// The empty value, one about a length a record or a table turns on, or
    /// a plain one.
    fn value(&mut self) -> Vec<u8> {
        let len = self.of(&[0, 1, 7, 8, 9, 127, 128, 1000, 5000, 92, 92, 92, 92, 92]);
        let with = self.next().to_le_bytes();
        (0..len).map(|i| with[i % 8] ^ (i / 8) as u8).collect()
    }
}

/// How often the lives of a test met what it is for.
#[derive(Debug, Default)]
struct Met {
    /// Handles' writes made, and the times one waited for room.
    writes: usize,
    refused: usize,
    /// Of those made, the ones inside a scan's callback and beside a cursor.
    inside: usize,
    beside: usize,
    /// Snapshots taken inside a scan's callback or beside a cursor.
    snapshots: usize,
    /// The writer's appends with a run of ordered ingest open.
    runs: usize,
    /// Tables installed for the handles, and the stores opened again.
    shared: usize,
    reopened: usize,
}

/// `k` read by `r`, held to `lists`: its values, and their count.
fn reads(r: &supdb::Reader, lists: &Lists, k: &[u8], what: &str) {
    let want = lists.get(k).map_or(&[][..], Vec::as_slice);
    let got = handle_values(r, k);
    assert_eq!(got.len(), want.len(), "{what}: the values of {k:?}");
    assert!(got == want, "{what}: {k:?} holds other values");
    assert_eq!(r.count(k).unwrap(), want.len() as u64, "{what}: {k:?}");
}

/// A walk `g` draws by `r`, held to `lists`: a scan, a range, its pages or a
/// cursor.
fn walks(r: &supdb::Reader, lists: &Lists, g: &mut Draw, what: &str) {
    let from = if g.of(&[true, false]) {
        Vec::new()
    } else {
        g.key()
    };
    let mut limit = g.of(&[usize::MAX, 20, 60]);
    let mut to = None;
    let mut got = Vec::new();
    let mut take = |k: &[u8], v: &[u8]| got.push((k.to_vec(), v.to_vec()));
    let how = g.of(&["a scan", "a range", "pages", "a cursor"]);
    match how {
        "a scan" => r.scan(&from, limit, kv(&mut take)).map(|_| ()).unwrap(),
        "a range" => {
            let end = g.key();
            r.scan_range(&from, &end, limit, kv(&mut take)).unwrap();
            to = Some(end);
        }
        "pages" => {
            limit = usize::MAX;
            let mut next = Some(from.clone());
            while let Some(at) = next {
                next = r.scan_page(&at, 7, kv(&mut take)).unwrap().next;
            }
        }
        _ => {
            let mut c = r.cursor(&from, limit);
            while let Some((k, v)) = c.next_value().unwrap() {
                take(k, v);
            }
        }
    }
    let want: Vec<_> = lists
        .range(from.clone()..)
        .take_while(|(k, _)| to.as_ref().is_none_or(|to| *k < to))
        .take(limit)
        .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
        .collect();
    assert_eq!(got.len(), want.len(), "{what}: {how} from {from:?}");
    assert!(got == want, "{what}: {how} from {from:?} met other values");
}

/// One write `g` draws, by the handle `r` and into `lists`, made again for as
/// long as `room` makes some: its key, or none where it was not made.
fn writes(
    r: &supdb::Reader,
    lists: &mut Lists,
    g: &mut Draw,
    mut room: impl FnMut() -> bool,
) -> Option<Vec<u8>> {
    use supdb::CondWrite::{Applied, Full, Refused};
    let (k, v, how) = (g.key(), g.value(), g.next() % 12);
    let was = lists.get(&k).cloned().unwrap_or_default();
    let newest = was.last().map(Vec::as_slice);
    let not_it = [newest.unwrap_or_default(), b"+"].concat();
    loop {
        let made = match how {
            0..=3 => r.put(&k, &v).unwrap(),
            4 | 5 => r.append(&k, &v).unwrap(),
            6 => r.delete(&k).unwrap(),
            7 | 8 => {
                let mut old = Vec::new();
                let mut keep = |o: &[u8]| old.push(o.to_vec());
                let made = r.rmw(&k, &v, vf(&mut keep)).unwrap();
                let want = if made { &was[..] } else { &[] };
                assert!(old == want, "what an rmw of {k:?} replaced");
                made
            }
            9 | 10 => {
                let refused = r.put_if(&k, Some(&not_it), &v).unwrap();
                assert_ne!(refused, Applied, "{k:?} does not hold it");
                let made = r.put_if(&k, newest, &v).unwrap();
                assert_ne!(made, Refused, "{k:?} holds it");
                made != Full
            }
            _ => {
                let made = r.delete_if(&k, newest).unwrap();
                assert_ne!(made, Refused, "{k:?} holds it");
                made != Full
            }
        };
        if made {
            match how {
                4 | 5 => lists.entry(k.clone()).or_default().push(v),
                6 | 11 => drop(lists.remove(&k)),
                _ => drop(lists.insert(k.clone(), vec![v])),
            }
            return Some(k);
        }
        if !room() {
            return None;
        }
    }
}

/// `calls` calls of a store and of two handles of it, drawn by `seed`.
fn lives(seed: u64, calls: usize, met: &mut Met) {
    use supdb::{Upkeep, ZPages};
    let g = &mut Draw(seed);
    let d = common::scratch("lives");
    let o = Options {
        seal_bytes: g.of(&[64 << 10, 256 << 10, 2 << 20]),
        shared_table_bytes: g.of(&[0, 64 << 10, 1 << 20]),
        shared_index_slots: g.of(&[0, 16, 256]),
        inline_bytes: g.of(&[256, 0, 8, 4096]),
        l0_trigger: g.of(&[4, 1, 2, 8]),
        partition_bytes: g.of(&[None, Some(4 << 10), Some(64 << 10)]),
        upkeep: g.of(&[Upkeep::Inline, Upkeep::Background(1)]),
        zpages: g.of(&[ZPages::Auto, ZPages::Always, ZPages::Off]),
        ..options()
    };
    let hands = |db: &mut Db| vec![db.writer().unwrap(), db.reader().unwrap()];
    let mut db = Db::create(&d, o.clone()).unwrap();
    let mut hs = hands(&mut db);
    let mut lists = Lists::new();
    let mut held: Vec<(supdb::Reader, Lists)> = Vec::new();
    let mut top = 0u32;
    for call in 0..calls {
        let what = &format!("seed {seed}, call {call}");
        let (h, other) = g.of(&[(0, 1), (1, 0)]);
        match g.next() % 40 {
            // A handle's write, the writer's commits making its room.
            0..=13 => {
                let made = writes(&hs[h], &mut lists, g, || {
                    met.refused += 1;
                    db.commit().is_ok()
                });
                let k = made.expect("the writer's commits make room");
                met.writes += 1;
                for r in [&hs[h], &hs[other], &*db] {
                    reads(r, &lists, &k, what);
                }
            }
            // The writer's own.
            14..=18 => {
                let (k, v) = (g.key(), g.value());
                let list = lists.entry(k.clone()).or_default();
                let newest = list.last().map(Vec::as_slice);
                let how = g.next() % 6;
                match how {
                    0 | 1 => db.put(&k, &v),
                    2 => db.append(&k, &v),
                    3 => db.delete(&k),
                    4 => assert!(db.put_if(&k, newest, &v).unwrap(), "{what}"),
                    _ => assert!(db.delete_if(&k, newest).unwrap(), "{what}"),
                }
                if how != 2 {
                    list.clear();
                }
                if how == 3 || how == 5 {
                    lists.remove(&k);
                } else {
                    list.push(v);
                }
                reads(&db, &lists, &k, what);
                reads(&hs[h], &lists, &k, what);
            }
            // A load in key order over every other key, which is a run of
            // ordered ingest where no handle writes beside it.
            19..=21 => {
                let alone = g.of(&[true, false]);
                if alone {
                    hs.clear();
                    db.flush().unwrap();
                }
                for _ in 0..g.next() % 30 {
                    top += 1;
                    let k = [&[0xff; 5][..], &top.to_be_bytes()].concat();
                    let v = g.value();
                    db.append(&k, &v);
                    lists.insert(k.clone(), vec![v]);
                    met.runs += usize::from(db.run_attends().is_some());
                    // A run is open from its first commit on.
                    if g.next().is_multiple_of(4) {
                        db.commit().unwrap();
                    }
                    if g.next().is_multiple_of(8) {
                        reads(&db, &lists, &k, what);
                    }
                }
                if alone {
                    hs = hands(&mut db);
                }
                walks(&hs[h], &lists, g, what);
            }
            // Writes inside the handle's own scan.
            22..=24 => {
                let (r, from) = (&hs[h], g.key());
                let mut left = 3;
                let mut write = |_: &[u8], _: &[u8]| {
                    if left == 0 {
                        return;
                    }
                    left -= 1;
                    if let Some(k) = writes(r, &mut lists, g, || false) {
                        met.inside += 1;
                        reads(r, &lists, &k, what);
                        walks(r, &lists, g, what);
                    }
                };
                r.scan(&from, 3, kv(&mut write)).unwrap();
            }
            // Writes beside a cursor of the handle's own, whose every value is
            // one its key held since the cursor was made.
            25..=27 => {
                let (r, from) = (&hs[h], g.key());
                let mut was = vec![lists.clone()];
                let mut c = r.cursor(&from, 20);
                for _ in 0..3 {
                    let made = writes(r, &mut lists, g, || db.commit().is_ok());
                    met.beside += usize::from(made.is_some());
                    walks(r, &lists, g, what);
                    was.push(lists.clone());
                    if let Some((k, v)) = c.next_value().unwrap() {
                        let then = |l: &Lists| l.get(k).is_some_and(|vs| vs.iter().any(|x| x == v));
                        assert!(was.iter().any(then), "{what}: a cursor's value of {k:?}");
                    }
                }
            }
            // A snapshot of another handle's: inside its own scan, beside its
            // own cursor, or with no read under way.
            28..=30 if held.len() < 3 => {
                let r = db.reader().unwrap();
                match g.next() % 3 {
                    0 if !lists.is_empty() => {
                        r.scan(b"", 1, kv(&mut |_, _| r.snapshot())).unwrap();
                        met.snapshots += 1;
                    }
                    1 => {
                        let c = r.cursor(b"", 10);
                        r.snapshot();
                        drop(c);
                        met.snapshots += 1;
                    }
                    _ => r.snapshot(),
                }
                held.push((r, lists.clone()));
            }
            31..=33 if !held.is_empty() => {
                let i = g.next() as usize % held.len();
                let (r, then) = &held[i];
                reads(r, then, &g.key(), what);
                walks(r, then, g, what);
                if g.of(&[true, false]) {
                    let (r, _) = held.swap_remove(i);
                    r.release();
                    walks(&r, &lists, g, what);
                }
            }
            34 => db.commit().unwrap(),
            35 => db.seal().unwrap(),
            36 => match g.next() % 3 {
                0 => db.flush().unwrap(),
                1 => db.sync().unwrap(),
                _ => db.settle().unwrap(),
            },
            // Scans with no write between them, which close a table no handle
            // writes.
            37 => (0..4).for_each(|_| walks(&hs[h], &lists, g, what)),
            38 if g.next().is_multiple_of(6) => {
                hs.clear();
                held.clear();
                met.shared += db.share_counts()[0] as usize;
                db.close().unwrap();
                db = Db::open(&d, o.clone()).unwrap();
                hs = hands(&mut db);
                lists.keys().for_each(|k| reads(&db, &lists, k, what));
                met.reopened += 1;
            }
            _ => walks(&db, &lists, g, what),
        }
    }
    met.shared += db.share_counts()[0] as usize;
    drop((held, hs, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// Lives of a store that takes each write by itself, each drawn by its seed:
/// the store's options, then the calls of its writer and of two handles --
/// writes of every kind, by themselves, inside a scan's callback and beside a
/// cursor, a run of ordered ingest, snapshots, reads by key, scans, ranges, pages
/// and cursors, commits, seals, flushes and reopenings. Every answer is the
/// model's, which takes each write as it is made.
#[test]
fn every_call_beside_two_handles_that_write_answers_the_model() {
    let _w = Watchdog::arm("the modelled lives waited a minute");
    let mut met = Met::default();
    for seed in 0..10 {
        lives(seed, 250, &mut met);
    }
    eprintln!("{met:?}");
    let writes = [met.writes, met.refused, met.inside, met.beside];
    let rest = [met.snapshots, met.runs, met.shared, met.reopened];
    assert!(
        writes.iter().chain(&rest).all(|&n| n > 0),
        "premise: {met:?}"
    );
}

struct StopOnDrop<'a>(&'a AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// `hold` for a store with keys several threads put in common, each of
/// which holds one whole value some thread put: the model's keys by point
/// read and by scan through the writer and a handle, the common keys one
/// value each, and nothing else in a scan.
fn hold_with_common(db: &Db, model: &Model, common: usize, written: bool, when: &str) {
    let r = db.reader().unwrap();
    for (k, v) in model {
        assert_eq!(
            values(db, k),
            vec![v.clone()],
            "{when}: the writer's read of {k:?}"
        );
        assert_eq!(
            handle_values(&r, k),
            vec![v.clone()],
            "{when}: a handle's read of {k:?}"
        );
    }
    let commons = if written { common } else { 0 };
    for i in 0..commons {
        let k = format!("common-{i:05}").into_bytes();
        for vs in [values(db, &k), handle_values(&r, &k)] {
            assert_eq!(vs.len(), 1, "{when}: common key {i}: {vs:?}");
            assert!(vs[0].starts_with(b"common-"), "{when}: common key {i}");
        }
    }
    for by in ["writer", "handle"] {
        let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut f = |k: &[u8], v: &[u8]| got.push((k.to_vec(), v.to_vec()));
        if by == "writer" {
            db.scan(b"", usize::MAX, kv(&mut f)).unwrap();
        } else {
            r.scan(b"", usize::MAX, kv(&mut f)).unwrap();
        }
        let (c, rest): (Vec<_>, Vec<_>) = got
            .into_iter()
            .partition(|(k, _)| k.starts_with(b"common-"));
        assert_eq!(
            c.len(),
            commons,
            "{when}: the {by}'s scan of the common keys"
        );
        assert!(
            c.iter().all(|(_, v)| v.starts_with(b"common-")),
            "{when}: the {by}'s scan read a common value torn"
        );
        let want: Vec<_> = model.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        assert_eq!(rest.len(), want.len(), "{when}: the {by}'s scan");
        assert_eq!(rest, want, "{when}: the {by}'s scan");
    }
}

/// A handle's read-modify-write of a key asks as its put does: refused by
/// the one writer's table with nothing read or written, and after the
/// commit it reads what the key held, from the segments and then from the
/// shared table, and puts its value.
#[test]
fn a_handles_read_modify_write_asks_as_its_put_does() {
    let _w = Watchdog::arm("the read-modify-write's test waited a minute");
    let (d, mut db, mut model) = loaded("rmw", options());
    let r = db.reader().unwrap();
    let k = key(40);
    let was = model[&k].clone();
    let mut read = Vec::new();
    assert!(
        !r.rmw(&k, b"first", vf(&mut |v| read.push(v.to_vec())))
            .unwrap(),
        "the one writer's table took a handle's read-modify-write"
    );
    assert!(read.is_empty(), "a refused read-modify-write read the key");
    assert_eq!(values(&db, &k), vec![was.clone()], "and it wrote nothing");
    db.commit().unwrap();
    assert!(db.live_shared());
    assert!(r
        .rmw(&k, b"first", vf(&mut |v| read.push(v.to_vec())))
        .unwrap());
    assert_eq!(read, vec![was], "the first read what the store held");
    read.clear();
    assert!(r
        .rmw(&k, b"again", vf(&mut |v| read.push(v.to_vec())))
        .unwrap());
    assert_eq!(
        read,
        vec![b"first".to_vec()],
        "the second read the first's value"
    );
    model.insert(k, b"again".to_vec());
    hold(&db, &model, "after the read-modify-writes");
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle that asked and was dropped before the writer's commit shares
/// nothing: no table installed, nothing sealed, and the writer's block
/// tables left as they were.
#[test]
fn a_handle_that_asked_and_went_shares_nothing() {
    let _w = Watchdog::arm("the gone handle's test waited a minute");
    let (d, mut db, model) = loaded("gone", options());
    let (joins, cache) = (db.seal_waits().joins, db.block_cache_bytes());
    assert!(cache > 0);
    let r = db.reader().unwrap();
    assert!(!r.put(&key(1), b"never").unwrap());
    drop(r);
    db.commit().unwrap();
    assert!(!db.sharing() && !db.live_shared());
    assert_eq!(db.share_counts(), [0, 0, 0]);
    assert_eq!(
        db.seal_waits().joins,
        joins,
        "a table was sealed for a handle that had gone"
    );
    assert_eq!(
        db.block_cache_bytes(),
        cache,
        "the writer's tables went for it"
    );
    hold(&db, &model, "nothing shared");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A write refused for its size (`write_fits`) is refused before the
/// handle's count of the writes it asks (`Reader::may_write_shared`): it is
/// no write the table could take, so it neither asks the one writer's
/// table for a shared one nor holds a shared table against the scans --
/// through `put`, `put_if` and `rmw` alike, each an error.
#[test]
fn a_write_refused_for_its_size_is_no_write_the_handle_asked() {
    let _w = Watchdog::arm("the oversized write's test waited a minute");
    let (d, mut db, mut model) = loaded("oversized", options());
    let long = vec![b'k'; supdb::MAX_KEY_LEN + 1];
    let r = db.reader().unwrap();
    let refused = |r: &supdb::Reader| {
        assert!(r.put(&long, b"v").is_err(), "an oversized put took");
        assert!(
            r.put_if(&long, None, b"v").is_err(),
            "an oversized put_if took"
        );
        assert!(
            r.rmw(&long, b"v", |_| {}).is_err(),
            "an oversized read-modify-write took"
        );
    };
    refused(&r);
    db.commit().unwrap();
    assert!(
        !db.live_shared() && db.share_counts() == [0, 0, 0],
        "a write refused for its size asked for a shared table"
    );
    // Over a shared table the handle wrote once: refused writes between
    // every two scans hold it no more than none would.
    let (k, v) = (key(1), b"once".to_vec());
    write(&mut db, || r.put(&k, &v));
    model.insert(k, v);
    assert!(db.live_shared());
    let s = db.reader().unwrap();
    let mut scans = 0;
    while s.stats().share_closed == 0 {
        assert!(
            scans < 50,
            "refused writes held the table against the scans"
        );
        s.scan(&key(0), 50, kv(&mut |_, _| {})).unwrap();
        refused(&r);
        scans += 1;
    }
    hold(&db, &model, "after the refused writes");
    drop((r, s));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The rent of the shared form is the writer's own work with no handle
/// writing: its writes into the table and the entries its scans ask for,
/// counted from the first commit to find no handle, and started over by a
/// handle that writes. Scans alone pay it.
#[test]
fn the_rent_is_the_writers_work_beside_no_handle() {
    let _w = Watchdog::arm("the rent's test waited a minute");
    let (d, mut db, mut model) = loaded("rent", options());
    let r = db.reader().unwrap();
    for i in 0..500 {
        let (k, v) = (key(i * 4 + 1), format!("shared-{i}").into_bytes());
        write(&mut db, || r.put(&k, &v));
        model.insert(k, v);
    }
    // Work beside a handle that writes pays nothing, however much.
    for round in 0..5 {
        for i in 0..400 {
            let (k, v) = (key(i * 4 + 3), format!("beside-{round}-{i}").into_bytes());
            db.put(&k, &v);
            model.insert(k, v);
        }
        db.scan(b"", usize::MAX, kv(&mut |_, _| {})).unwrap();
        // The handle writes after the writer's work, every round.
        let (k, v) = (key(round * 4 + 1), format!("round-{round}").into_bytes());
        write(&mut db, || r.put(&k, &v));
        model.insert(k, v);
        db.commit().unwrap();
    }
    assert!(
        db.live_shared(),
        "the writer left a table a handle was writing"
    );
    drop(r);
    // The first commit to find no handle starts the rent at nothing, the
    // work before it done beside one.
    db.commit().unwrap();
    assert!(db.live_shared(), "work beside a handle paid the rent");
    // Short of the table's entries, about nine hundred: nothing.
    for i in 0..100 {
        let (k, v) = (key(i * 4 + 3), format!("short-{i}").into_bytes());
        db.put(&k, &v);
        model.insert(k, v);
    }
    db.commit().unwrap();
    assert!(
        db.live_shared(),
        "a hundred writes paid for nine hundred entries"
    );
    // A handle that writes starts it over: the hundred are forgotten, and
    // so is the writer's work beside the handle, however much it is and
    // though the look before it found none.
    let r = db.reader().unwrap();
    let (k, v) = (key(5), b"again".to_vec());
    assert!(r.put(&k, &v).unwrap());
    model.insert(k, v);
    db.commit().unwrap();
    for i in 0..3000 {
        let (k, v) = (
            key(i % 1000 * 4 + 3),
            format!("beside-again-{i}").into_bytes(),
        );
        db.put(&k, &v);
        model.insert(k, v);
    }
    let (k, v) = (key(5), b"again-after".to_vec());
    assert!(r.put(&k, &v).unwrap());
    model.insert(k, v);
    drop(r);
    db.commit().unwrap();
    assert!(
        db.live_shared(),
        "work beside a handle that came back paid the rent"
    );
    for _ in 0..8 {
        for i in 0..100 {
            let (k, v) = (key(i * 4 + 3), format!("over-{i}").into_bytes());
            db.put(&k, &v);
            model.insert(k, v);
        }
        db.commit().unwrap();
    }
    assert!(
        db.live_shared(),
        "eight hundred writes paid for more entries than that"
    );
    // And scans pay it: windows of fifty until their entries come to it.
    let mut scans = 0;
    while db.live_shared() {
        assert!(scans < 200, "the writer's scans never paid the rent");
        db.scan(&key(scans * 30), 50, kv(&mut |_, _| {})).unwrap();
        db.commit().unwrap();
        scans += 1;
    }
    assert!(
        scans >= 2,
        "the first window paid for a table of hundreds of entries"
    );
    assert_eq!(db.share_counts()[1], 1);
    db.settle().unwrap();
    hold(&db, &model, "left by scans");
    // A table shared again after a leave starts its rent as the first did:
    // the writer's work beside the handle that asked for it pays nothing.
    let r = db.reader().unwrap();
    let (k, v) = (key(9), b"second-table".to_vec());
    write(&mut db, || r.put(&k, &v));
    model.insert(k, v);
    assert!(db.live_shared());
    for i in 0..3000 {
        let (k, v) = (key(i % 1000 * 4 + 3), format!("second-{i}").into_bytes());
        db.put(&k, &v);
        model.insert(k, v);
    }
    drop(r);
    db.commit().unwrap();
    assert!(db.live_shared(), "a second table's rent began paid");
    hold(&db, &model, "shared again");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A shared table's piece reads newer than the pieces sealed before it:
/// the one writer's table a handle's first write froze holds a key's
/// values, the shared table after it the handle's put of the key, and the
/// store read after a close and a reopen answers the put. A shared table's
/// writes take no number of the store's sequence as they are made, and
/// the two tables sealed under one number, the older piece's values read
/// over the put.
#[test]
fn a_shared_tables_piece_reads_newer_than_the_piece_before_it() {
    let _w = Watchdog::arm("the pieces' order waited a minute");
    for flushed in [false, true] {
        let d = common::scratch(if flushed { "order-flushed" } else { "order" });
        let o = Options {
            // Pieces that stay pieces: nothing merges them before the read.
            l0_trigger: 64,
            ..options()
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        let mut model = Model::new();
        // Partitions first, so that what follows seals as pieces.
        for i in 0..2000 {
            let (k, v) = (key(i), format!("loaded-{i}").into_bytes());
            db.append(&k, &v);
            model.insert(k, v);
        }
        db.flush().unwrap();
        db.settle().unwrap();
        // The one writer's table: several values of each key, and a delete.
        for i in (0..2000).step_by(3) {
            db.put(&key(i), b"older-a");
            db.append(&key(i), b"older-b");
            model.insert(key(i), b"older-b".to_vec());
        }
        db.delete(&key(1));
        model.remove(&key(1));
        db.commit().unwrap();
        // A handle's puts over the same keys, in the shared table.
        let r = db.reader().unwrap();
        for i in (0..2000).step_by(6) {
            let v = format!("newer-{i}").into_bytes();
            write(&mut db, || r.put(&key(i), &v));
            model.insert(key(i), v);
        }
        write(&mut db, || r.put(&key(1), b"back"));
        model.insert(key(1), b"back".to_vec());
        drop(r);
        if flushed {
            db.flush().unwrap();
            db.settle().unwrap();
        }
        let appended: Vec<Vec<u8>> = (0..2000)
            .step_by(3)
            .filter(|i| i % 6 != 0)
            .map(key)
            .collect();
        let check = |db: &Db, when: &str| {
            for (k, v) in &model {
                let got = values(db, k);
                if appended.contains(k) {
                    assert_eq!(
                        got,
                        vec![b"older-a".to_vec(), b"older-b".to_vec()],
                        "{when}: {k:?}"
                    );
                } else {
                    assert_eq!(got, vec![v.clone()], "{when}: {k:?}");
                }
            }
        };
        check(&db, "before the close");
        db.close().unwrap();
        let db = Db::open(&d, o).unwrap();
        check(&db, "after the reopen");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A run of ordered ingest opens only above every key the store holds,
/// the keys handles wrote into a shared table among them: the writer's
/// keys above its own greatest and below a handle's go to its table as
/// any write does, and the store flushes, merges and reopens with every
/// key. Judged against the writer's own greatest alone, the run was a
/// piece open above over keys the shared table's pieces held beside it.
#[test]
fn a_run_of_ordered_ingest_opens_only_above_the_keys_handles_wrote() {
    let _w = Watchdog::arm("the run above a handle's keys waited a minute");
    for landed in [false, true] {
        let (d, mut db, mut model) =
            loaded(if landed { "above-landed" } else { "above" }, stated());
        db.flush().unwrap();
        db.settle().unwrap();
        let r = db.reader().unwrap();
        // Far above the writer's greatest, key-005998.
        for i in 0..200 {
            let (k, v) = (
                format!("zz-{i:05}").into_bytes(),
                format!("handle-{i}").into_bytes(),
            );
            write(&mut db, || r.put(&k, &v));
            model.insert(k, v);
        }
        drop(r);
        // The shared table left at a seal: still on its way to a segment,
        // or landed, when the writer's ascending keys come.
        if landed {
            db.flush().unwrap();
            db.settle().unwrap();
        } else {
            db.hold_seal_landing(true);
            db.seal().unwrap();
        }
        assert!(!db.live_shared());
        // Above the writer's greatest, below the handle's, in key order.
        for i in 0..300 {
            let (k, v) = (
                format!("m-{i:05}").into_bytes(),
                format!("between-{i}").into_bytes(),
            );
            db.append(&k, &v);
            model.insert(k, v);
            assert!(
                db.runs_unsynced().0.is_none(),
                "a run of ordered ingest opened under keys a handle wrote"
            );
            if i % 50 == 49 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.hold_seal_landing(false);
        db.flush().unwrap();
        db.settle().unwrap();
        hold(&db, &model, "between the writer's keys and a handle's");
        // And above the handle's keys a run opens as it always did.
        for i in 0..300 {
            let (k, v) = (
                format!("zzz-{i:05}").into_bytes(),
                format!("above-{i}").into_bytes(),
            );
            db.append(&k, &v);
            model.insert(k, v);
        }
        db.commit().unwrap();
        assert!(
            db.runs_unsynced().0.is_some(),
            "no run opened above every key"
        );
        db.flush().unwrap();
        db.settle().unwrap();
        hold(&db, &model, "above them all");
        db.close().unwrap();
        let db = Db::open(&d, options()).unwrap();
        hold(&db, &model, "reopened");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The writer's put over a key a handle wrote above the writer's greatest
/// replaces the handle's value, while the handle's table is on its way to
/// a segment and once it has landed: a put above the writer's own greatest
/// is written as an append only where the store holds nothing there.
#[test]
fn a_put_over_a_handles_key_above_the_writers_replaces_it() {
    let _w = Watchdog::arm("the put over a handle's keys waited a minute");
    for landed in [false, true] {
        let name = if landed { "put-landed" } else { "put-frozen" };
        let (d, mut db, mut model) = loaded(name, stated());
        let r = db.reader().unwrap();
        for i in 0..50 {
            let k = format!("zz-{i:05}").into_bytes();
            write(&mut db, || r.put(&k, b"the handle's"));
            model.insert(k, b"the handle's".to_vec());
        }
        drop(r);
        if landed {
            db.flush().unwrap();
            db.settle().unwrap();
        } else {
            db.hold_seal_landing(true);
            db.seal().unwrap();
        }
        assert!(!db.live_shared(), "the premise, the writer's own table");
        for i in 0..50 {
            let k = format!("zz-{i:05}").into_bytes();
            lay(&mut db, &k, b"the writer's");
            assert_eq!(values(&db, &k), [b"the writer's".to_vec()], "{name}: {i}");
            model.insert(k, b"the writer's".to_vec());
        }
        db.commit().unwrap();
        db.hold_seal_landing(false);
        hold(&db, &model, name);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A crash keeps nothing of the history past its first loss: a shared
/// table whose seal never landed is lost with the process, and the run of
/// ordered ingest the writer began after it, whose commits reached its
/// file, is not served without it. The table takes a number of the store's
/// sequence at its freeze and counts as a commit no manifest covers, so
/// the run starts past what the store can vouch for and says so.
#[test]
fn a_run_begun_after_a_shared_table_is_not_served_without_it() {
    let _w = Watchdog::arm("the crash past a shared table waited a minute");
    let (d, mut db, mut model) = loaded("crash", stated());
    db.flush().unwrap();
    db.settle().unwrap();
    let durable = model.clone();
    let r = db.reader().unwrap();
    for i in 0..200 {
        let (k, v) = (key(i * 2 + 1), format!("handle-{i}").into_bytes());
        write(&mut db, || r.put(&k, &v));
        model.insert(k, v);
    }
    drop(r);
    db.hold_seal_landing(true);
    db.seal().unwrap();
    assert!(!db.live_shared());
    for i in 0..300 {
        let (k, v) = (
            format!("zz-{i:05}").into_bytes(),
            format!("run-{i}").into_bytes(),
        );
        db.append(&k, &v);
        model.insert(k, v);
        if i % 50 == 49 {
            db.commit().unwrap();
        }
    }
    assert!(
        db.runs_unsynced().0.is_some(),
        "the writer's keys above the store opened no run: the test has no run to lose"
    );
    hold(&db, &model, "before the crash");
    db.crash();
    let db = Db::open(&d, options()).expect("the store opens past a shared table it lost");
    // The shared table's writes went with the process, and so did the run
    // begun after them: the store is what its last flush left.
    hold(&db, &durable, "after the crash");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store that takes each write by itself (`Atomicity::Write`): the
/// writer's puts ask for the shared table themselves, with no handle anywhere,
/// where loads and appends ask for none. Over a live table that holds nothing
/// the first put installs it and is its first write, with nothing sealed; over
/// one with writes the commit after the put does. Every put is seen as it is
/// made, by the writer, by a handle claimed over one staged and by one that
/// reads under `Isolation::Dirty`, and a rollback drops none the shared table
/// took. A handle's writes go to the same table. Once the writer only appends,
/// for as much as leaving costs, the table is its own again. The store answers
/// the model at each step and after a reopen.
#[test]
fn a_writer_that_overwrites_asks_for_the_shared_table_itself() {
    let _w = Watchdog::arm("the overwrites and the sharing waited a minute");
    let o = options;
    let d = common::scratch("in-place");
    let mut db = Db::create(&d, o()).unwrap();
    let mut model = Model::new();
    for i in 0..3000 {
        let (k, v) = (key(i * 2), format!("loaded-{i:04}").into_bytes());
        db.append(&k, &v);
        model.insert(k, v);
        if i % 100 == 99 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    assert_eq!(db.share_counts(), [0; 3], "a load asks for no shared table");
    // Values of one length over the same keys, a batch a round.
    let round = |db: &mut Db, model: &mut Model, n: usize| {
        for i in 0..200 {
            let (k, v) = (key(i * 2), format!("round-{n:03}-{i:04}").into_bytes());
            db.put(&k, &v);
            model.insert(k, v);
        }
    };
    // The first put into an empty table installs the shared one under itself,
    // and nothing of the round is sealed on the way.
    let below = db.levels();
    let (k, v) = (key(0), b"round-000-0000".to_vec());
    db.put(&k, &v);
    model.insert(k.clone(), v.clone());
    assert!(db.live_shared(), "by the put");
    assert_eq!(values(&db, &k), vec![v], "and in it");
    round(&mut db, &mut model, 1);
    db.commit().unwrap();
    db.settle().unwrap();
    assert_eq!(db.levels(), below, "nothing sealed for it");
    assert_eq!(db.puts_in_place(), 1, "the first put's key alone was there");
    hold(&db, &model, "installed");
    round(&mut db, &mut model, 2);
    assert_eq!(db.puts_in_place(), 201, "over what the round before laid");
    // Nothing is staged: the writes are seen with no commit, and stay.
    let r = db.reader().unwrap();
    r.set_isolation(supdb::Isolation::Dirty);
    assert_eq!(handle_values(&r, &key(0)), vec![model[&key(0)].clone()]);
    db.rollback().unwrap();
    hold(&db, &model, "after a rollback");
    let (k, v) = (key(0), b"round-003-0000".to_vec());
    db.put(&k, &v);
    assert_eq!(handle_values(&r, &k), vec![v.clone()], "before its commit");
    model.insert(k, v);
    db.commit().unwrap();
    // A handle's writes land beside the writer's, with no other table asked.
    for i in 0..300 {
        let (k, v) = (key(i * 4), format!("handle-{i}").into_bytes());
        assert!(r.put(&k, &v).unwrap(), "the table is there");
        model.insert(k, v);
    }
    round(&mut db, &mut model, 4);
    db.commit().unwrap();
    hold(&db, &model, "beside a handle");
    assert_eq!(db.share_counts()[0], 1, "one table, installed once");
    drop(r);

    // Left by a writer that has stopped putting.
    let mut n = 0;
    while db.live_shared() {
        assert!(n < 200_000, "a writer that only appends never left it");
        for _ in 0..100 {
            let (k, v) = (format!("later-{n:06}").into_bytes(), b"appended".to_vec());
            db.append(&k, &v);
            model.insert(k, v);
            n += 1;
        }
        db.commit().unwrap();
    }
    db.settle().unwrap();
    assert!(!db.sharing());
    hold(&db, &model, "the writer's again");

    // Over a table with writes a put is laid down as any is, is seen and
    // kept as one in the shared table is, and has the commit install that.
    db.append(b"beneath", b"it");
    model.insert(b"beneath".to_vec(), b"it".to_vec());
    db.commit().unwrap();
    round(&mut db, &mut model, 5);
    assert!(!db.live_shared(), "the premise: the writer's own table");
    db.rollback().unwrap();
    hold(&db, &model, "a rollback drops nothing");
    let before = db.puts_in_place();
    round(&mut db, &mut model, 6);
    round(&mut db, &mut model, 7);
    assert_eq!(db.puts_in_place(), before, "laid down, not over");
    db.commit().unwrap();
    assert!(db.live_shared(), "the commit after the puts installs it");
    hold(&db, &model, "installed again");
    db.close().unwrap();
    let db = Db::open(&d, o()).unwrap();
    hold(&db, &model, "after a reopen");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The first put over an empty table asks for the shared one's memory, and
/// where it is refused the put is not taken: the commit answers it, nothing of
/// it is read, no shared table stands, and the store goes on where it stood.
#[test]
fn a_first_put_refused_its_shared_table_is_the_commits_to_answer() {
    let _w = Watchdog::arm("the refused table waited a minute");
    let d = common::scratch("in-place-refused");
    let mut db = Db::create(&d, options()).unwrap();
    let mut model = Model::new();
    for i in 0..500 {
        let (k, v) = (key(i), format!("loaded-{i:04}").into_bytes());
        db.append(&k, &v);
        model.insert(k, v);
    }
    db.flush().unwrap();
    db.settle().unwrap();
    db.refuse_blocks(BlockSite::Any, 0, u64::MAX);
    db.put(&key(3), b"refused");
    db.refuse_blocks(BlockSite::Any, 0, 0);
    assert!(!db.live_shared(), "the premise: no table to be had");
    let e = db.commit().unwrap_err();
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "the kernel's: {e}");
    hold(&db, &model, "the put not taken");
    assert_eq!(db.share_counts(), [0; 3]);
    let (k, v) = (key(3), b"taken".to_vec());
    db.put(&k, &v);
    model.insert(k, v);
    assert!(db.live_shared(), "with memory again");
    db.commit().unwrap();
    hold(&db, &model, "and taken after");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store opened to share every table (`Options::shared_writers`) goes on
/// sharing it with no handle writing: the choice is not the writer's to take
/// back, with no handle writing or with nothing in the table.
#[test]
fn a_store_that_shares_every_table_goes_on_with_no_handle_writing() {
    let d = common::scratch("always");
    let mut db = Db::create(
        &d,
        Options {
            atomicity: Atomicity::Write,
            shared_writers: true,
            scan_block_cache: false,
            upkeep: supdb::Upkeep::Inline,
            direct_ingest: false,
            ..options()
        },
    )
    .unwrap();
    let r = db.reader().unwrap();
    assert!(r.put(b"k", b"v").unwrap());
    drop(r);
    for i in 0..50 {
        db.put(format!("w-{i}").as_bytes(), b"v");
        db.commit().unwrap();
    }
    db.seal().unwrap();
    db.settle().unwrap();
    db.commit().unwrap();
    db.commit().unwrap();
    assert!(
        db.live_shared(),
        "a store that shares every table left the shared form"
    );
    assert_eq!(db.share_counts(), [0, 0, 0]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle claimed to write (`Db::writer`) writes at once: the claim
/// installs the shared table, where a handle from `reader` has its first
/// write refused until the writer's next commit, and a second claim
/// installs nothing more. With the handles gone and the rent paid the
/// writer leaves the table, and the next claim installs one again. Every
/// read answers the model at each step, and after a flush and a reopen.
#[test]
fn a_handle_claimed_to_write_writes_at_once() {
    let _w = Watchdog::arm("a claim to write waited a minute");
    let (d, mut db, mut model) = loaded("writer", options());
    assert!(!db.live_shared());
    let w = db.writer().unwrap();
    assert!(db.live_shared(), "the claim installs the table");
    assert_eq!(db.share_counts(), [1, 0, 0]);
    let (k, v) = (key(1), b"claimed-first".to_vec());
    assert!(
        w.put(&k, &v).unwrap(),
        "the first write of a handle claimed to write lands"
    );
    model.insert(k, v);
    let w2 = db.writer().unwrap();
    assert_eq!(db.share_counts(), [1, 0, 0], "one table for both");
    for i in 0..300 {
        let (k, v) = (key(i * 2 + 1), format!("second-{i}").into_bytes());
        assert!(w2.put(&k, &v).unwrap(), "write {i}");
        model.insert(k, v);
    }
    hold(&db, &model, "claimed");

    drop(w);
    drop(w2);
    pay_rent(&mut db, &mut model, "rent");
    assert!(!db.live_shared(), "the writer has the table back");
    hold(&db, &model, "left");
    let w = db.writer().unwrap();
    assert!(
        db.live_shared(),
        "a claim after the writer left installs again"
    );
    assert_eq!(db.share_counts()[0], 2);
    let (k, v) = (key(3), b"claimed-again".to_vec());
    assert!(w.put(&k, &v).unwrap());
    model.insert(k, v);
    hold(&db, &model, "claimed again");

    drop(w);
    db.flush().unwrap();
    db.settle().unwrap();
    hold(&db, &model, "flushed");
    drop(db);
    let db = Db::open(&d, options()).unwrap();
    hold(&db, &model, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The claim commits what the writer has written and not committed, as
/// `commit` does: seen before the claim, and by every handle after it, in
/// the table the claim froze to make room for the shared one.
#[test]
fn a_claim_to_write_keeps_what_was_written_and_not_committed() {
    let _w = Watchdog::arm("a claim over an uncommitted write waited a minute");
    let (d, mut db, mut model) = loaded("writer-staged", options());
    let h = db.reader().unwrap();
    let k = key(0);
    lay(&mut db, &k, b"staged");
    assert!(!db.live_shared(), "the premise: the writer's own table");
    assert_eq!(
        handle_values(&h, &k),
        vec![b"staged".to_vec()],
        "a write is every handle's to read as it is made"
    );
    let w = db.writer().unwrap();
    model.insert(k.clone(), b"staged".to_vec());
    assert_eq!(
        handle_values(&h, &k),
        vec![b"staged".to_vec()],
        "the claim kept it"
    );
    assert!(w.put(&key(1), b"after").unwrap());
    model.insert(key(1), b"after".to_vec());
    hold(&db, &model, "claimed over an uncommitted write");
    drop((h, w));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// No handle is claimed to write where none may write: a store that commits
/// batches refuses the claim, and holds no slot for it after.
#[test]
fn a_claim_to_write_is_refused_where_no_handle_may_write() {
    let d = common::scratch("writer-refused");
    let mut db = Db::create(
        &d,
        Options {
            atomicity: Atomicity::Batch,
            ..options()
        },
    )
    .unwrap();
    assert!(!db.shares());
    db.put(b"k", b"v");
    assert!(db.writer().is_err(), "a claim to write a store of batches");
    // A refused claim's handle goes back: after twice as many refusals as
    // the reader table's first array has slots, the table has made no
    // slot past it, which it makes only where every slot is taken.
    let before = db.reader_slots_made();
    assert!(
        (256..512).contains(&before),
        "premise: the first array alone, {before}"
    );
    for _ in 0..2 * before {
        assert!(db.writer().is_err());
    }
    assert_eq!(
        db.reader_slots_made(),
        before,
        "a refused claim kept its slot"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The table installed for the handles is of a size with the room, whatever
/// the seal's bytes ask: a cap that is most of the limit has its index sized
/// for what the table's top holds and its blocks made ahead under it, so
/// that three such tables stand in the limit; and with no commit coming to
/// seal it, as where the writer waits for a landing, a handle fills it to
/// its top and no further, small values as large. Under a room its first
/// blocks pass, it takes a megabyte of records all the same.
#[test]
fn the_table_installed_for_the_handles_fits_a_room_under_its_cap() {
    let _w = Watchdog::arm("a table under a small room waited a minute");
    let mb = 1u64 << 20;
    for (limit, len) in [(300, 16), (300, 1000), (9, 1000)] {
        let what = format!("whole-room-{limit}-{len}");
        let inject = std::sync::Arc::new(supdb::ZInject::new());
        inject.set_room(limit * mb, 4 * mb, 4 * mb);
        // Of the limit an eighth is left out, and of the rest what the others
        // hold.
        let top = (limit * mb - limit * mb / 8).saturating_sub(8 * mb) / 3;
        let o = Options {
            seal_bytes: 256 << 20,
            seal_max_pct: 0,
            zpages_inject: Some(inject),
            ..options()
        };
        let (d, mut db, _) = loaded(&what, o);
        let tables = |db: &Db| -> u64 {
            let own = db.own_bytes();
            own.iter().find(|x| x.0 == "tables").unwrap().1
        };
        // The writer's own table stands beside the one installed.
        let stood = tables(&db);
        let w = db.writer().unwrap();
        let (made, held) = (db.share_populated(), tables(&db) - stood);
        assert!(held <= top + 16 * mb, "{what}: {held} held");
        assert!(
            held - made <= top / 4 + mb,
            "{what}: beside {made} made ahead, an index of its cap's size: {held}"
        );
        assert_eq!(made > 0, limit == 300, "{what}: {made} made ahead");
        let v = vec![0x5Au8; len];
        let mut n = 0u64;
        while w.put(format!("fill-{n:08}").as_bytes(), &v).unwrap() {
            n += 1;
        }
        let held = tables(&db) - stood;
        assert!(
            held <= top + 16 * mb,
            "{what}: {n} values, {held} held of a top of {top}"
        );
        let laid = n * (len as u64 + 64);
        assert!(
            laid > (3 * mb / 4).max(top / 4),
            "{what}: refused at {n} values"
        );
        db.commit().unwrap();
        assert!(w.put(b"past the commit", b"v").unwrap(), "{what}");
        assert_eq!(db.count(b"fill-00000000").unwrap(), 1, "{what}");
        drop(w);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A table of the least cap, four whole strides, takes the entries that fill it:
/// its index is sized for the cap it has, whatever less the seal's bytes ask.
#[test]
fn a_table_of_the_least_cap_is_full_by_its_bytes() {
    let (d, mut db, _) = loaded(
        "whole-least",
        Options {
            seal_bytes: 32 << 10,
            ..options()
        },
    );
    let w = db.writer().unwrap();
    let mut n = 0;
    while w.put(format!("least-{n:06}").as_bytes(), b"").unwrap() {
        n += 1;
    }
    assert!(n >= (256 << 10) / 64 / 2, "full at {n} keys");
    drop(w);
    db.commit().unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A table takes what its handles put until about half of it at the least is
/// laid down, however many they are and however little each of them puts: one
/// handle, more than the table has whole strides, and one a put. A put is
/// answered `false`, for the commit that makes room, no oftener than that.
#[test]
fn a_table_is_filled_by_the_bytes_put_however_many_handles_put_them() {
    const CAP: usize = 256 << 10;
    const PUTS: usize = 5_000;
    // What a record of these keys and values lays down.
    const LAID: usize = PUTS * 160;
    for handles in [1, 5, 17, 64, PUTS] {
        let (d, mut db, _) = loaded(
            &format!("share-filled-{handles}"),
            Options {
                seal_bytes: 32 << 10,
                ..options()
            },
        );
        let mut hs: Vec<_> = (0..handles.min(64)).map(|_| db.writer().unwrap()).collect();
        let fill = |i: usize| format!("fill-{i:06}").into_bytes();
        let mut refused = 0;
        for i in 0..PUTS {
            let at = i % hs.len();
            if handles == PUTS {
                hs[at] = db.writer().unwrap();
            }
            while !hs[at].put(&fill(i), &[7; 100]).unwrap() {
                refused += 1;
                db.commit().unwrap();
            }
        }
        assert!(refused > 0, "premise: a table filled, {handles} handles");
        assert!(
            refused * CAP * 2 <= LAID * 5,
            "{handles} handles: {refused} tables filled by {LAID} bytes"
        );
        for i in (0..PUTS).step_by(97) {
            assert_eq!(values(&db, &fill(i)), [[7; 100]], "{handles} handles: {i}");
        }
        drop(hs);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The table the writer installs for its handles is made whole before it
/// is published: its arena to its cap and its slab, counted in bytes, at a
/// claim and at a commit that finds a handle asking alike. A table a
/// freeze makes for the handles is not. The writes land and read back.
#[test]
fn the_table_installed_for_the_handles_is_made_whole() {
    let _w = Watchdog::arm("a table made whole waited a minute");
    let cap = 6usize << 20;
    for (name, claimed) in [("whole-claim", true), ("whole-asked", false)] {
        let o = Options {
            shared_table_bytes: cap,
            ..options()
        };
        let (d, mut db, mut model) = loaded(name, o);
        assert_eq!(db.share_populated(), 0, "{name}: nothing before a handle");
        let w = if claimed {
            db.writer().unwrap()
        } else {
            let r = db.reader().unwrap();
            assert!(!r.put(&key(1), b"asks").unwrap(), "{name}");
            db.commit().unwrap();
            r
        };
        assert!(db.live_shared(), "{name}");
        let made = db.share_populated();
        assert!(
            made >= cap as u64,
            "{name}: the table's arena to its cap, {made} bytes"
        );
        // Values enough to fill the table, so that a put is refused and
        // the commit after it freezes the table under a fresh one.
        let big = vec![0x5Au8; 64 << 10];
        let before = db.share_counts();
        for i in 0..160 {
            let k = format!("fill-{i:04}").into_bytes();
            write(&mut db, || w.put(&k, &big));
            model.insert(k, big.clone());
        }
        assert!(db.live_shared(), "{name}: still the handles' table");
        assert_eq!(db.share_counts(), before, "{name}: by freezes, no install");
        assert_eq!(
            db.share_populated(),
            made,
            "{name}: a table a freeze makes is not made ahead"
        );
        hold(&db, &model, name);
        drop(w);
        db.flush().unwrap();
        db.settle().unwrap();
        hold(&db, &model, name);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A table of a stated size (`Options::shared_table_bytes`) is written out at
/// that size, whoever writes it: puts that come to ten times `seal_bytes`, and
/// the same keys put five times over, make no segment, where a store that
/// states no size makes some; and puts past the size make one. Every write
/// reads back at each step.
#[test]
fn a_table_of_a_stated_size_is_written_out_at_that_size() {
    let _w = Watchdog::arm("a table of a stated size waited a minute");
    let value = |round: usize, i: usize| {
        let mut v = vec![round as u8; 1000];
        v[..8].copy_from_slice(&(i as u64).to_le_bytes());
        v
    };
    for (name, bytes, by_handle) in [
        ("sized-writer", 8 << 20, false),
        ("sized-handle", 8 << 20, true),
        ("unsized-writer", 0, false),
        ("unsized-handle", 0, true),
    ] {
        let o = Options {
            seal_bytes: 256 << 10,
            shared_table_bytes: bytes,
            partition_on_flush: false,
            ..options()
        };
        let d = common::scratch(name);
        let mut db = Db::create(&d, o).unwrap();
        // The greatest key first, and one under it: every put from here is one
        // among the store's keys, and goes to the table in question.
        let mut model = Model::new();
        for i in [9000, 8999] {
            db.put(&key(i), &value(0, i));
            model.insert(key(i), value(0, i));
        }
        let w = by_handle.then(|| db.writer().unwrap());
        db.commit().unwrap();
        db.settle().unwrap();
        assert!(db.live_shared(), "{name}");
        let before = db.segments();
        let put = |db: &mut Db, model: &mut Model, round: usize, i: usize| {
            let (k, v) = (key(i), value(round, i));
            match &w {
                Some(w) => write(db, || w.put(&k, &v)),
                None => db.put(&k, &v),
            }
            model.insert(k, v);
            if i.is_multiple_of(50) {
                db.commit().unwrap();
            }
        };
        for round in 0..5 {
            for i in 0..2500 {
                put(&mut db, &mut model, round, i);
            }
        }
        db.commit().unwrap();
        // Waits out a table on its way to a segment, and writes out none.
        db.settle().unwrap();
        assert_eq!(db.segments() > before, bytes == 0, "{name}: under its size");
        // By point: a scan closes the table those writes go to, and the next
        // of them would write it out whatever its size.
        for (k, v) in &model {
            assert_eq!(values(&db, k), std::slice::from_ref(v), "{name}: {k:?}");
        }
        for i in 2500..9000 {
            put(&mut db, &mut model, 5, i);
        }
        db.commit().unwrap();
        db.settle().unwrap();
        assert!(db.segments() > before, "{name}: past it");
        hold(&db, &model, name);
        drop(w);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A value of over an arena block put through a handle into a table made
/// whole is laid past the blocks made ahead, each of which is a block's
/// bytes: it reads back whole, beside the keys written before it and
/// after, through the freeze its range ends the table's room with, the
/// flush and a reopen.
#[test]
fn a_value_over_an_arena_block_lands_whole_in_a_table_made_ahead() {
    let _w = Watchdog::arm("a value over a block waited a minute");
    let name = "over-block-whole";
    let o = Options {
        shared_table_bytes: 6 << 20,
        ..options()
    };
    let (d, mut db, mut model) = loaded(name, o.clone());
    let w = db.writer().unwrap();
    for i in 0..200 {
        let (k, v) = (key(i * 2 + 1), format!("before-{i}").into_bytes());
        write(&mut db, || w.put(&k, &v));
        model.insert(k, v);
    }
    let big: Vec<u8> = (0..(5usize << 20)).map(|i| (i % 251) as u8).collect();
    let k = b"key-over-a-block".to_vec();
    write(&mut db, || w.put(&k, &big));
    model.insert(k, big);
    for i in 200..400 {
        let (k, v) = (key(i * 2 + 1), format!("after-{i}").into_bytes());
        write(&mut db, || w.put(&k, &v));
        model.insert(k, v);
    }
    hold(&db, &model, name);
    drop(w);
    db.flush().unwrap();
    db.settle().unwrap();
    hold(&db, &model, name);
    drop(db);
    let db = Db::open(&d, o).unwrap();
    hold(&db, &model, name);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Scans the handle `r` makes from the store's start, windows of 50 over
/// every key the model holds, until `done` says so or a thousand rounds
/// have passed; the windows held to `model`.
fn scan_until(r: &supdb::Reader, model: &Model, mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..1000 {
        for from in model.keys().step_by(50) {
            let want: Vec<_> = model
                .range(from.clone()..)
                .take(50)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let mut got = Vec::new();
            r.scan(from, 50, kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))))
                .unwrap();
            assert_eq!(got, want, "a window from {from:?}");
        }
        if done() {
            return true;
        }
    }
    false
}

/// A store whose handles stopped writing leaves the shared form with no
/// commit of the writer's: once no handle has written since the scan
/// before -- the handles that wrote alive and idle, as a pool's are --
/// the scans that follow pay the rent a commit would, and the one that
/// pays it closes the table; the table settles once no write that may
/// have read it open is in it, and from there the store's scans go
/// through its block cache again, the table still live and nothing
/// committed. An idle handle that writes again is refused by the closed
/// table and asks, and is given a fresh shared one; a write held inside
/// a table across the scans' close keeps it unsettled until the writer's
/// freeze waits it out, and a write in the freeze's moment is refused.
/// The writer's next write meets a closed table as a full one and seals
/// it for its own. Every read answers the model
/// at each step, and after a flush and a reopen.
#[test]
fn a_store_whose_handles_stopped_writing_scans_through_its_cache_with_no_commit() {
    idle_leave("idle-leave", options());
}

/// The same with a builder started ahead for a store of any size
/// (`Options::scan_cache_ahead_min_blocks`), which a scan of the settled
/// table starts over it: its snapshot counts the table's entries by the
/// mark of a commit, which a shared table's had none of.
#[test]
fn a_builder_ahead_builds_over_a_live_table_a_scan_settled() {
    idle_leave(
        "idle-leave-ahead",
        Options {
            scan_cache_ahead_min_blocks: 0,
            // The builder starts only where the cache has room.
            ..stated()
        },
    );
}

fn idle_leave(name: &str, o: Options) {
    let _w = Watchdog::arm("the idle leave's test waited a minute");
    let ahead =
        o.scan_cache_ahead && o.scan_cache_ahead_min_blocks == 0 && !common::stride_switch();
    let (d, mut db, mut model) = loaded(name, o.clone());
    let w = db.writer().unwrap();
    assert!(db.live_shared(), "the claim installs the table");
    let w2 = db.reader().unwrap();
    for i in 0..600 {
        let (k, v) = if i % 2 == 0 {
            (key(i * 3), format!("handle-over-{i}").into_bytes())
        } else {
            (key(i * 2 + 1), format!("handle-new-{i}").into_bytes())
        };
        let h = if i % 3 == 0 { &w2 } else { &w };
        write(&mut db, || h.put(&k, &v));
        model.insert(k, v);
    }
    let r = db.reader().unwrap();
    // Beside handles that write -- one write between every two scans,
    // of a key the table holds with the value it holds, which adds no
    // entry -- no scan closes anything.
    let again = key(0);
    for round in 0..2 {
        for (n, from) in model.keys().step_by(50).enumerate() {
            let want: Vec<_> = model
                .range(from.clone()..)
                .take(50)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let mut got = Vec::new();
            r.scan(from, 50, kv(&mut |k, v| got.push((k.to_vec(), v.to_vec()))))
                .unwrap();
            assert_eq!(got, want, "a window from {from:?}");
            let h = if (n + round) % 2 == 0 { &w } else { &w2 };
            write(&mut db, || h.put(&again, &model[&again]));
        }
    }
    assert_eq!(
        [r.stats().share_closed, r.stats().share_settled],
        [0, 0],
        "a scan beside a handle that writes closed the table"
    );
    // And a scan of everything, whose count of the entries it asks for is
    // no count at all: it saturates the handle's, and the rent after it is
    // still the entries the scans after it ask for.
    let mut all = 0;
    r.scan(b"", usize::MAX, kv(&mut |_, _| all += 1)).unwrap();
    assert_eq!(all, model.len());
    assert!(db.sharing());
    let installs = db.share_counts();
    // The handles' last write. Both stay alive and idle from here, as a
    // pool's connections that wrote and now only read: an idle handle
    // holds the table shared no more than a gone one.
    // A third handle writes once and is dropped halfway through the rent
    // below: a handle that leaves has written nothing by leaving.
    let w3 = db.reader().unwrap();
    write(&mut db, || w3.put(&again, &model[&again]));
    write(&mut db, || w.put(&again, &model[&again]));
    let mut w3 = Some(w3);
    // From here the writer commits nothing until the table has settled.
    // Beside a shared table that may be written, no scan goes through the
    // cache: one round, all of it before the close.
    // The rent is the table's entries, six hundred, asked for by fifty at
    // a time after the first scan to find no handle has written since the
    // scan before: thirteen scans, each a merge, the last closing the
    // table and, with the writer and every handle that wrote out of it,
    // settling it.
    let blocks = db.reader_scans().1;
    let mut scans = 0;
    while r.stats().share_closed == 0 {
        assert!(scans < 100, "the scans never closed the table");
        r.scan(&key(0), 50, kv(&mut |_, _| {})).unwrap();
        scans += 1;
        if scans == 6 {
            drop(w3.take());
        }
        assert_eq!(
            db.reader_scans().1,
            blocks,
            "a scan went through the cache beside a shared table no close had settled"
        );
    }
    assert_eq!(scans, 13, "the rent of a table of 600 entries");
    assert_eq!(
        [r.stats().share_closed, r.stats().share_settled],
        [1, 1],
        "the close found a write in the table with none to be in it"
    );
    assert!(db.live_shared(), "the table left live by its close");
    assert!(!db.sharing(), "a settled table still stands the cache down");
    assert_eq!(
        db.share_counts(),
        installs,
        "the close was a commit's leave"
    );
    let (scans, blocks) = db.reader_scans();
    let started = db.forms_events()[2];
    assert!(scan_until(&r, &model, || true));
    let (scans2, blocks2) = db.reader_scans();
    assert!(scans2 > scans);
    assert!(
        blocks2 > blocks,
        "no scan of the handle's went through the cache once the table had settled"
    );
    for i in 0..20 {
        db.scan(&key(i * 300), 50, kv(&mut |_, _| {})).unwrap();
    }
    hold(&db, &model, "settled, nothing committed");
    // Joined, so that a builder that panicked is raised here.
    db.settle().unwrap();
    if ahead {
        assert!(
            db.forms_events()[2] > started,
            "no builder started over the settled table: the variant has nothing to see"
        );
    }

    // One of the idle handles writes again after the close: refused by
    // the closed table, it asks, and the writer's commit seals the closed
    // table and gives it a fresh shared one.
    let (k, v) = (key(7), b"after-the-close".to_vec());
    assert!(
        !w.put(&k, &v).unwrap(),
        "a table a scan closed took an idle handle's write"
    );
    db.commit().unwrap();
    assert!(
        db.live_shared() && db.sharing(),
        "the commit after the refused write shared a fresh table"
    );
    assert_eq!(db.share_counts()[0], installs[0] + 1);
    assert!(w.put(&k, &v).unwrap(), "the fresh table refused the write");
    model.insert(k, v);

    // Over the fresh table, a write in the table across the scans' close:
    // it takes the table open and is held inside it while the scans after
    // its count close the table, which cannot settle past its pin. Made
    // before the close found it, it asks for nothing: the commit after it
    // installs no table. A write of the other handle's after the close is
    // refused and asks, and the writer's commit closes the table as a
    // freeze does and holds, the table settled and not yet published
    // frozen: the other handle's write is refused there again. The table
    // is then as one the scans settled themselves, which stands the cache
    // down no longer (`State::sharing`), the moment's state no different
    // from the one a scan's settle leaves before the writer's next freeze.
    // Let go, the commit installs another shared table for the write that
    // asked.
    let gate = db.reader().unwrap();
    db.hold_shared_writes(2_000_000);
    let held = gate.shared_writes_held();
    let (k, v) = (key(11), b"across-the-close".to_vec());
    let (w, refused, stood) = std::thread::scope(|s| {
        let (lk, lv) = (k.clone(), v.clone());
        let writing = s.spawn(move || {
            assert!(w.put(&lk, &lv).unwrap(), "an open table refused a write");
            w
        });
        while gate.shared_writes_held() == held {
            assert!(!writing.is_finished(), "the write did not wait");
            std::thread::yield_now();
        }
        let mut scans = 0;
        while r.stats().share_closed == 1 {
            assert!(scans < 100, "the scans never closed the table");
            r.scan(&key(0), 50, kv(&mut |_, _| {})).unwrap();
            scans += 1;
        }
        assert!(
            !writing.is_finished(),
            "the held write ended before the close: the window is not open"
        );
        assert_eq!(
            [r.stats().share_closed, r.stats().share_settled],
            [2, 1],
            "a scan settled the table with a write in it"
        );
        // The held write ends, and the commit after it asks for nothing.
        let w = writing.join().unwrap();
        let installs = db.share_counts()[0];
        db.commit().unwrap();
        assert_eq!(
            db.share_counts()[0],
            installs,
            "a write the close found made asked for a table"
        );
        assert!(db.live_shared(), "the closed table left with nothing asked");
        let first = !w2.put(&key(13), b"after-the-close").unwrap();
        assert!(first, "a table a scan closed took a write after the close");
        db.hold_shared_closed(true);
        let leaving = s.spawn(|| db.commit().unwrap());
        while !gate.shared_closed_holding() {
            assert!(!leaving.is_finished(), "the commit froze no table");
            std::thread::yield_now();
        }
        let refused = !w2.put(&key(13), b"in-the-window").unwrap();
        let stood = gate.sharing_read();
        gate.release_shared_closed();
        leaving.join().unwrap();
        (w, refused, stood)
    });
    db.hold_shared_writes(0);
    db.hold_shared_closed(false);
    model.insert(k, v);
    assert!(refused, "a closed table took a write as it froze");
    assert!(
        !stood,
        "a table a scan closed, settled by the freeze, read otherwise than one the scan settled"
    );
    assert!(
        db.live_shared(),
        "the commit installed no table for the write"
    );
    let (k, v) = (key(13), b"in-the-window".to_vec());
    write(&mut db, || w2.put(&k, &v));
    model.insert(k, v);
    hold(&db, &model, "past the close a write was in");
    drop(gate);
    drop(w);
    drop(w2);
    // The third table closed and settled by the scans; the second was
    // settled by the freeze, which a scan's count does not hold.
    assert!(scan_until(&r, &model, || [
        r.stats().share_closed,
        r.stats().share_settled
    ] == [3, 2]));
    assert!(!db.sharing());

    // The writer's own write meets the closed table as a full one: sealed,
    // the next table the one writer's.
    let (k, v) = (key(9), b"the-writers-own".to_vec());
    lay(&mut db, &k, &v);
    model.insert(k, v);
    db.commit().unwrap();
    assert!(
        !db.live_shared(),
        "the writer's write took the closed table for its own"
    );
    hold(&db, &model, "the writer's again");
    drop(r);
    db.flush().unwrap();
    db.settle().unwrap();
    hold(&db, &model, "flushed");
    drop(db);
    let db = Db::open(&d, o).unwrap();
    hold(&db, &model, "reopened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A seal over a table a scan has closed and settled, with a handle that has
/// asked for a write since, installs a shared table itself, with no look of a
/// commit's before it: the store reads through its block cache until then, its
/// upkeep lent to the thread that keeps it, and the shared table begins there
/// as at the look. The writer's forms go, the upkeep is home and is lent to
/// nobody while the table stands, and a value a handle writes over one that a
/// form of the settled table held is what every scan after reads.
#[test]
fn a_seal_that_installs_a_shared_table_gives_up_the_forms_as_the_look_does() {
    let _w = Watchdog::arm("the seal's shared table's test waited a minute");
    let o = Options {
        // Every commit lends, one with nothing in it too.
        upkeep: supdb::Upkeep::Background(3),
        ..options()
    };
    let (d, mut db, mut model) = loaded("seal-shares", o);
    let w = db.writer().unwrap();
    let r = db.reader().unwrap();
    for i in 0..200 {
        let (k, v) = (key(i * 3), format!("handle-{i}").into_bytes());
        write(&mut db, || w.put(&k, &v));
        model.insert(k, v);
    }
    db.commit().unwrap();
    assert!(
        scan_until(&r, &model, || r.stats().share_settled == 1),
        "the scans never settled the table"
    );
    assert!(db.live_shared() && !db.sharing());
    // Forms over the settled table, and the upkeep lent over them, which
    // nothing takes back before the seal.
    db.scan(b"", usize::MAX, kv(&mut |_, _| {})).unwrap();
    assert!(
        db.block_cache_bytes() > 0,
        "no form over the settled table: the test has nothing to see go"
    );
    db.commit().unwrap();
    let (k, v) = (key(6), b"after-the-close".to_vec());
    assert!(!w.put(&k, &v).unwrap(), "a closed table took a write");
    let (looked, takes) = (db.share_counts()[0], db.upkeep_counts()[1]);
    db.seal().unwrap();
    assert_eq!(
        db.upkeep_counts()[1],
        takes + 1,
        "the seal that shared did not take back an upkeep that was lent"
    );
    assert!(db.sharing(), "the seal installed the one writer's table");
    assert_eq!(db.share_counts()[0], looked, "the look installed it");
    assert_eq!(
        db.block_cache_bytes(),
        0,
        "the writer's forms stood through the seal that shared"
    );
    let passes = db.upkeep_counts();
    for i in 0..200 {
        let (k, v) = (key(i * 3), format!("over-{i}").into_bytes());
        write(&mut db, || w.put(&k, &v));
        model.insert(k, v);
        if i % 20 == 0 {
            db.commit().unwrap();
            hold(&db, &model, "written over beside the shared table");
        }
    }
    let now = db.upkeep_counts();
    assert_eq!(
        (now[0], now[1]),
        (passes[0], passes[1]),
        "the upkeep was lent beside the table the seal shared"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A table a scan closed settles only once the writer's pin has moved past
/// the close: the writer pins for each of its operations, and a write of
/// its own that read the table open before the close is in one. Held
/// here by a scan of the writer's, whose callback stands inside its pin
/// while a handle's scans on another thread close the table and look
/// again; the table settles at the first look after the writer's scan
/// has returned. An empty table is closed and settled as any is, and the
/// writer's write after it seals it for its own.
#[test]
fn a_closed_table_settles_only_past_the_writers_pin() {
    let _w = Watchdog::arm("the writer's pin test waited a minute");
    let (d, mut db, mut model) = loaded("idle-pin", options());
    let w = db.writer().unwrap();
    for i in 0..200 {
        let (k, v) = (key(i * 2 + 1), format!("handle-{i}").into_bytes());
        write(&mut db, || w.put(&k, &v));
        model.insert(k, v);
    }
    drop(w);
    let r = db.reader().unwrap();
    let inside = AtomicBool::new(false);
    let out = AtomicBool::new(false);
    std::thread::scope(|s| {
        let (inside, out, model) = (&inside, &out, &model);
        let t = s.spawn(move || {
            while !inside.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            assert!(
                scan_until(&r, model, || r.stats().share_closed == 1),
                "the handle's scans never closed the table"
            );
            for _ in 0..50 {
                assert!(scan_until(&r, model, || true));
            }
            let held = [r.stats().share_closed, r.stats().share_settled];
            out.store(true, Ordering::Release);
            (r, held)
        });
        let mut first = true;
        db.scan(
            b"",
            1,
            kv(&mut |_, _| {
                if std::mem::take(&mut first) {
                    inside.store(true, Ordering::Release);
                    while !out.load(Ordering::Acquire) {
                        std::thread::yield_now();
                    }
                }
            }),
        )
        .unwrap();
        let (r, held) = t.join().unwrap();
        assert_eq!(
            held,
            [1, 0],
            "the table settled while the writer was pinned below its close"
        );
        assert!(scan_until(&r, model, || [
            r.stats().share_closed,
            r.stats().share_settled
        ] == [1, 1]));
        assert!(!db.sharing());
        hold(&db, model, "settled past the writer's pin");
    });

    // An empty shared table: claimed, written by nobody, closed by the
    // scans and replaced at the writer's first write.
    let w = db.writer().unwrap();
    drop(w);
    let r = db.reader().unwrap();
    assert!(db.live_shared() && db.sharing());
    assert!(scan_until(&r, &model, || [
        r.stats().share_closed,
        r.stats().share_settled
    ] == [2, 2]));
    let (k, v) = (key(5), b"over-the-empty".to_vec());
    lay(&mut db, &k, &v);
    model.insert(k, v);
    db.commit().unwrap();
    assert!(!db.live_shared());
    hold(&db, &model, "over the empty table");
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A conditional write meets a table a scan closed as it meets a full
/// one: through a handle, answered `Full` with nothing read or written,
/// whether its key is in the table or not; through the writer, made into
/// the one writer's table the closed one is sealed for. A write into the
/// settled table would stand under forms made over it without it.
#[test]
fn a_conditional_write_meets_a_closed_table_as_a_full_one() {
    let _w = Watchdog::arm("the closed table's conditional writes waited a minute");
    let (d, mut db, mut model) = loaded("idle-cond", options());
    let w = db.writer().unwrap();
    let (held, v) = (key(1), b"in-the-table".to_vec());
    write(&mut db, || w.put(&held, &v));
    model.insert(held.clone(), v);
    drop(w);
    let r = db.reader().unwrap();
    assert!(scan_until(&r, &model, || [
        r.stats().share_closed,
        r.stats().share_settled
    ] == [1, 1]));
    assert!(db.live_shared() && !db.sharing());
    let h = db.reader().unwrap();
    for (k, expect) in [
        (held.clone(), model[&held].clone()),
        (key(2), model[&key(2)].clone()),
    ] {
        assert_eq!(
            h.put_if(&k, Some(&expect), b"over-the-closed").unwrap(),
            supdb::CondWrite::Full,
            "a handle's conditional write of {k:?} into a closed table"
        );
        assert_eq!(
            h.delete_if(&k, Some(&expect)).unwrap(),
            supdb::CondWrite::Full,
            "a handle's conditional delete of {k:?} in a closed table"
        );
    }
    hold(&db, &model, "after the refused writes");
    drop(h);
    let expect = model[&held].clone();
    assert!(db.put_if(&held, Some(&expect), b"the-writers").unwrap());
    model.insert(held.clone(), b"the-writers".to_vec());
    db.commit().unwrap();
    assert!(
        db.sharing(),
        "the writer's conditional put went to no table of its own"
    );
    hold(&db, &model, "the writer's conditional write");
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A shared table's seal lays its piece a batch at a time where every key
/// of it has one value (`Options::seal_lays_runs`), as the one writer's
/// does, and writes the files the record at a time does, byte for byte:
/// two stores, the lay on and off, each sealing a shared table the
/// writer's seal froze and one a scan closed and settled, sealed by the
/// writer's next write, every key of each a handle's append of a fresh
/// key. A handle's put is a tombstone and a value in the table, since the
/// table cannot know what is below it, so its pieces are the record at a
/// time's alone.
/// Files, so that the pieces are files to read (`common::files`): what
/// is compared is the pieces' bytes.
#[test]
fn a_shared_tables_seal_lays_the_record_at_a_times_bytes() {
    let _w = Watchdog::arm("the shared table's laid seal waited a minute");
    let mut files: Vec<BTreeMap<String, Vec<u8>>> = Vec::new();
    let mut laid = Vec::new();
    for lays in [true, false] {
        let d = common::scratch(if lays { "lays" } else { "lays-off" });
        let o = Options {
            seal_lays_runs: lays,
            // Every seal builds the copy the lay reads.
            seal_snapshot_far: true,
            // No merge but the ones the seals' landings plan, which the
            // hold below keeps from their start: the segment work's idle
            // plan could start one before the hold is set, and its output
            // would land among the files compared.
            merge_plan_idle: false,
            // One seed for both stores, whose pieces are compared byte for
            // byte.
            hash_seed: Some([1, 2]),
            ..common::files(options())
        };
        let mut db = Db::create(&d, o).unwrap();
        let mut model = Model::new();
        for i in 0..2000 {
            let (k, v) = (key(i * 4), format!("loaded-{i}").into_bytes());
            db.append(&k, &v);
            model.insert(k, v);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let before = db.seal_waits().seal_laid;
        // The load's own files are the drain's, whose shape is the threads'
        // timing beside the load: only what the shared tables' seals write
        // is compared.
        let merges = db.seal_waits().merges;
        let loaded: std::collections::BTreeSet<String> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_str().unwrap().to_string())
            .collect();
        // No merge reads a piece until the files are read: a shared
        // table's piece is merged once it lands, and a merge's output is
        // the threads' timing as much as the seals' (`hold_merge_start`).
        // So the seals are asked by `seal`, whose landing is waited for
        // by its frozen table leaving the state, where a flush would join
        // the merge held.
        db.hold_merge_start(true);
        let landed = |db: &mut Db| {
            let t = std::time::Instant::now();
            while db.frozen_tables() > 0 {
                assert!(t.elapsed().as_secs() < 30, "a seal never landed");
                db.commit().unwrap();
                std::thread::yield_now();
            }
        };
        // A table the writer's seal freezes: the handle gone, the seal
        // makes the next table the writer's.
        let r = db.reader().unwrap();
        for i in 0..500 {
            let (k, v) = (key(i * 4 + 1), format!("handle-{i}").into_bytes());
            write(&mut db, || r.append(&k, &v));
            model.insert(k, v);
        }
        assert!(db.live_shared(), "lays {lays}: the handle's table");
        drop(r);
        db.seal().unwrap();
        landed(&mut db);
        assert!(!db.live_shared(), "lays {lays}: the seal left the table");
        let frozen = db.seal_waits().seal_laid;
        // A table a scan closes and settles, sealed by the writer's next
        // write: the handle alive and idle through the scans.
        let r = db.reader().unwrap();
        for i in 0..500 {
            let (k, v) = (key(i * 4 + 2), format!("idle-{i}").into_bytes());
            write(&mut db, || r.append(&k, &v));
            model.insert(k, v);
        }
        let s = db.reader().unwrap();
        assert!(
            scan_until(&s, &model, || [
                s.stats().share_closed,
                s.stats().share_settled
            ] == [1, 1]),
            "lays {lays}: the scans never settled the table"
        );
        let (k, v) = (key(3), b"the-writers".to_vec());
        lay(&mut db, &k, &v);
        model.insert(k, v);
        db.commit().unwrap();
        assert!(!db.live_shared(), "lays {lays}: the write sealed the table");
        landed(&mut db);
        laid.push((before, frozen, db.seal_waits().seal_laid));
        assert_eq!(
            db.seal_waits().merges,
            merges,
            "lays {lays}: a merge landed among the pieces compared"
        );
        let mut m = BTreeMap::new();
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_str().unwrap().to_string();
            if (name.ends_with(".sup") || name.ends_with(".oidx")) && !loaded.contains(&name) {
                let bytes = std::fs::read(&p).unwrap();
                // A piece carries the second its writer wrote it at, and
                // two stores' seals a second apart differ there and
                // nowhere else: a segment is compared without its clock
                // (`common::without_the_clock`), every other byte as it is.
                let bytes = if name.ends_with(".sup") {
                    common::without_the_clock(&bytes)
                } else {
                    bytes
                };
                m.insert(name, bytes);
            }
        }
        assert!(!m.is_empty(), "lays {lays}: the seals wrote no piece");
        files.push(m);
        db.hold_merge_start(false);
        db.settle().unwrap();
        hold(&db, &model, "sealed");
        drop((r, s));
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
    let (b, f, a) = laid[0];
    assert!(
        f > b,
        "the frozen shared table's piece was not laid: {laid:?}"
    );
    assert!(
        a > f,
        "the settled shared table's piece was not laid: {laid:?}"
    );
    assert_eq!(
        laid[1].2, laid[1].0,
        "a store with the lay off laid: {laid:?}"
    );
    assert_eq!(
        files[0].keys().collect::<Vec<_>>(),
        files[1].keys().collect::<Vec<_>>(),
        "the two stores' pieces by name"
    );
    for (name, bytes) in &files[0] {
        assert!(
            *bytes == files[1][name],
            "{name}: the laid piece's bytes differ from the record at a time's"
        );
    }
}

/// The writer's commits inside a read-modify-write's closure do as any do,
/// however much of the writer's own work they find to leave the shared table
/// for: they stand, and so do the put the closure runs behind and the first
/// commit after it.
#[test]
fn commits_inside_an_rmws_closure_lose_nothing() {
    let d = common::scratch("rmw-look");
    let mut db = Db::create(&d, options()).unwrap();
    db.put(b"a", b"0");
    db.commit().unwrap();
    let r = db.reader().unwrap();
    while !r.put(b"held", b"before").unwrap() {
        db.commit().unwrap();
    }
    let mut ran = 0;
    assert!(r
        .rmw(b"held", b"landed", |_| {
            ran += 1;
            for i in 0..50 {
                // One key over again: work that pays for a leave, in a
                // table that grows by none of it.
                db.put(b"writer", &key(i));
                db.commit().unwrap_or_else(|e| panic!("commit {i}: {e}"));
            }
        })
        .unwrap());
    assert_eq!(ran, 1);
    db.commit().unwrap();
    db.close().unwrap();
    let db = Db::open(&d, options()).unwrap();
    assert_eq!(values(&db, b"held"), vec![b"landed".to_vec()]);
    assert_eq!(values(&db, b"writer"), vec![key(49)]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A table the handles' scans closed inside a read-modify-write's closure
/// is replaced by the commit asked there, with the put the closure runs
/// behind in what it freezes.
#[test]
fn a_commit_inside_an_rmws_closure_replaces_a_table_a_scan_closed() {
    let d = common::scratch("rmw-scan-closed");
    let mut db = Db::create(&d, options()).unwrap();
    db.put(b"a", b"0");
    db.commit().unwrap();
    let (r, w) = (db.reader().unwrap(), db.reader().unwrap());
    while !r.put(b"held", b"before").unwrap() {
        db.commit().unwrap();
    }
    let mut ran = 0;
    assert!(r
        .rmw(b"held", b"landed", |_| {
            ran += 1;
            let mut scans = 0;
            while w.put(b"other", b"x").unwrap() {
                assert!(scans < 100, "the scans never closed the table");
                for _ in 0..8 {
                    w.scan(b"", 50, kv(&mut |_, _| {})).unwrap();
                }
                scans += 1;
            }
            db.commit().unwrap();
        })
        .unwrap());
    assert_eq!(ran, 1);
    let mut commits = 0;
    while !w.put(b"after", b"x").unwrap() {
        assert!(commits < 3, "no commit made the handle a table");
        db.commit().unwrap();
        commits += 1;
    }
    assert_eq!(values(&db, b"held"), vec![b"landed".to_vec()]);
    drop((r, w, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A store that takes each write by itself, by the documented options alone.
fn by_write() -> Options {
    Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        ..Options::default()
    }
}

/// `r`'s number under each of `keys`, 0 where it reads none: one value a key.
fn numbers(r: &supdb::Reader, keys: &[Vec<u8>]) -> Vec<u64> {
    let one = |k: &Vec<u8>| match handle_values(r, k).as_slice() {
        [] => 0,
        [v] => u64::from_le_bytes(v.as_slice().try_into().unwrap()),
        more => panic!("{} values of one put", more.len()),
    };
    keys.iter().map(one).collect()
}

/// A snapshot taken while two handles and the writer write is of one moment
/// for every key, and stays there. Each of the three puts its round's number
/// to its own eight keys in turn, over the round before, so that at any one
/// moment those keys read as one step: the round from the first key to some
/// key, and the round before it from there on. Every snapshot reads so, by
/// point reads and by a scan, and reads the same again once the writers have
/// moved on; taken by itself and inside the callback of a read.
#[test]
fn a_snapshot_beside_writers_is_of_one_moment_for_every_key() {
    const KEYS: usize = 8;
    const SNAPSHOTS: u64 = 300;
    let _w = Watchdog::arm("a snapshot beside writers waited a minute");
    let d = common::scratch("snapshot-moment");
    let mut db = Db::create(&d, by_write()).unwrap();
    let keys: Vec<Vec<Vec<u8>>> = (0..3)
        .map(|w| {
            (0..KEYS)
                .map(|i| format!("w{w}-{i}").into_bytes())
                .collect()
        })
        .collect();
    let handles: Vec<_> = (0..2).map(|_| db.writer().unwrap()).collect();
    let (r, now) = (db.reader().unwrap(), db.reader().unwrap());
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        for (w, h) in handles.into_iter().enumerate() {
            let (mine, stop) = (&keys[w], &stop);
            s.spawn(move || {
                let mut round = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    round += 1;
                    for k in mine {
                        while !h.put(k, &round.to_le_bytes()).unwrap() {
                            if stop.load(Ordering::Relaxed) {
                                return;
                            }
                            std::thread::yield_now();
                        }
                    }
                }
            });
        }
        let (keys, halt) = (&keys, &stop);
        let taker = s.spawn(move || {
            struct Halt<'a>(&'a AtomicBool);
            impl Drop for Halt<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Relaxed);
                }
            }
            // The writers end with this thread, a failed check's included.
            let _halt = Halt(halt);
            let mut moved = [0u64; 3];
            for n in 0..SNAPSHOTS {
                if n % 2 == 0 {
                    r.snapshot();
                } else {
                    let mut asked = false;
                    r.scan(b"", 1, |_, _| {
                        if !std::mem::replace(&mut asked, true) {
                            r.snapshot();
                        }
                    })
                    .unwrap();
                    assert!(asked || n < 3, "the store holds a key by now");
                    if !asked {
                        r.snapshot();
                    }
                }
                let saw: Vec<Vec<u64>> = keys.iter().map(|k| numbers(&r, k)).collect();
                for (w, saw) in saw.iter().enumerate() {
                    assert!(
                        saw.windows(2).all(|p| p[0] >= p[1]) && saw[0] - saw[KEYS - 1] <= 1,
                        "snapshot {n}: writer {w}'s keys as they were at no one moment: {saw:?}"
                    );
                }
                // Once the store has moved on from it, or a while has passed.
                for _ in 0..4000 {
                    if (0..3).all(|w| numbers(&now, &keys[w]) != saw[w]) {
                        break;
                    }
                    std::thread::yield_now();
                }
                for (w, saw) in saw.iter().enumerate() {
                    moved[w] += u64::from(numbers(&now, &keys[w]) != *saw);
                    assert_eq!(numbers(&r, &keys[w]), *saw, "snapshot {n} moved");
                }
                let mut scanned = Vec::new();
                r.scan(b"", usize::MAX, |_, v| {
                    scanned.push(u64::from_le_bytes(v.try_into().unwrap()))
                })
                .unwrap();
                let want: Vec<u64> = saw.concat().into_iter().filter(|&v| v > 0).collect();
                assert_eq!(scanned, want, "snapshot {n} by a scan");
                r.release();
            }
            moved
        });
        let mut round = 0u64;
        while !stop.load(Ordering::Relaxed) {
            round += 1;
            for k in &keys[2] {
                db.put(k, &round.to_le_bytes());
            }
            db.commit().unwrap();
        }
        let moved = taker.join().unwrap();
        assert!(
            moved.iter().all(|&m| m >= SNAPSHOTS / 4),
            "the premise: the writers moved past the snapshots {moved:?} times of {SNAPSHOTS}"
        );
    });
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The table a commit installs for a handle that asked for one -- by a write
/// it was refused, or by its claim -- is there when the handle comes back,
/// whatever is asked of the store meanwhile: scans, whose second to find no
/// handle writing closes a table that holds nothing, and commits, whose
/// second leaves one. A handle that went is waited for by neither.
#[test]
fn a_table_a_handle_asked_for_stands_until_it_writes() {
    let d = common::scratch("asked-table");
    let mut db = Db::create(&d, by_write()).unwrap();
    for i in 0..400 {
        db.append(&key(i), b"loaded");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let scans = db.reader().unwrap();
    let meanwhile = |db: &mut Db| {
        for i in 0..20 {
            scans.scan(&key(i), 10, kv(&mut |_, _| {})).unwrap();
            scans.scan(b"", usize::MAX, kv(&mut |_, _| {})).unwrap();
            db.commit().unwrap();
        }
    };
    let mut waiting = None;
    for claimed in [false, true] {
        let what = format!("claimed {claimed}");
        let h = if claimed {
            db.writer().unwrap()
        } else {
            let h = db.reader().unwrap();
            assert!(!h.put(&key(0), b"v").unwrap(), "the premise: no table yet");
            db.commit().unwrap();
            h
        };
        meanwhile(&mut db);
        assert!(db.sharing(), "{what}: the table went before the write came");
        assert!(h.put(&key(0), b"v").unwrap(), "{what}: refused again");
        assert_eq!(values(&db, &key(0)), [b"v".to_vec()]);
        // The write has come: the table is left as any is, once the work
        // beside no handle that writes comes to what it holds.
        meanwhile(&mut db);
        assert!(!db.sharing(), "{what}: held on past the write");
        db.flush().unwrap();
        waiting = Some(h);
    }
    // Asked for by a handle that then goes.
    let h = waiting.unwrap();
    assert!(!h.put(&key(1), b"v").unwrap(), "the premise: no table yet");
    db.commit().unwrap();
    assert!(db.sharing());
    drop(h);
    meanwhile(&mut db);
    assert!(!db.sharing(), "a table nobody is coming for");
    drop((scans, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// What a scan calls with each of its entries.
type Each<'a> = &'a mut dyn FnMut(&[u8], &[u8]);

/// Every read a handle has, over `keys` and what is about them: the answers
/// of a point read and a count of each key, and of a scan of each kind.
fn every_read(r: &supdb::Reader, keys: &[Vec<u8>]) -> Vec<Vec<Vec<u8>>> {
    let mut all: Vec<Vec<Vec<u8>>> = keys.iter().map(|k| handle_values(r, k)).collect();
    all.extend(
        keys.iter()
            .map(|k| vec![r.count(k).unwrap().to_le_bytes().to_vec()]),
    );
    let mut scans = |scan: &dyn Fn(Each)| {
        let mut got = Vec::new();
        scan(&mut |k, v| got.push([k, b"=", v].concat()));
        all.push(got);
    };
    let (first, last) = (&keys[0], &keys[keys.len() - 1]);
    scans(&|f| {
        r.scan(b"", usize::MAX, kv(f)).unwrap();
    });
    scans(&|f| {
        r.scan(first, 5, kv(f)).unwrap();
    });
    scans(&|f| {
        r.scan_range(first, last, usize::MAX, kv(f)).unwrap();
    });
    scans(&|f| {
        r.scan_prefix(b"key-", usize::MAX, kv(f)).unwrap();
    });
    all
}

/// A snapshot taken before any write has come to the table every handle
/// writes leaves that table open: the next write lands in it with no commit
/// asked, however many snapshots are taken first and whatever they scan, and
/// the snapshots see none of the writes by any read -- while the table is
/// written, once a snapshot after the writes has closed it, once it is frozen
/// and past the merge of what it held. One that closed it had handles that
/// take one after another close every table before a write reached it, and the
/// writes wait on.
#[test]
fn a_snapshot_before_a_tables_first_write_leaves_it_open_and_unread() {
    let d = common::scratch("snapshot-unwritten");
    let mut db = Db::create(&d, by_write()).unwrap();
    for i in 0..400 {
        db.append(&key(i), format!("old-{i}").as_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let w = db.writer().unwrap();
    assert!(
        db.live_shared(),
        "the premise: the table every handle writes"
    );
    let snaps: Vec<_> = (0..3).map(|_| db.reader().unwrap()).collect();
    let keys: Vec<Vec<u8>> = [5, 6, 7, 8, 9].map(key).into();
    let before = every_read(&w, &keys);
    snaps.iter().for_each(|r| r.snapshot());
    let hold = |when: &str| {
        for r in &snaps {
            // Twice, for what a scan leaves for the next.
            for turn in 0..2 {
                for (n, (now, was)) in every_read(r, &keys).iter().zip(&before).enumerate() {
                    assert!(now == was, "{when}, turn {turn}: read {n} moved");
                }
            }
        }
    };
    hold("unwritten");
    let kinds: [&dyn Fn() -> supdb::Result<bool>; 5] = [
        &|| w.put(&key(5), b"put"),
        &|| w.append(&key(6), b"appended"),
        &|| w.delete(&key(7)),
        &|| w.put(b"key-000008-between", b"new"),
        &|| w.rmw(&key(9), b"rmw", vf(&mut |_| ())),
    ];
    for write in kinds {
        assert!(write().unwrap(), "a write waited for a commit");
    }
    hold("written");
    assert!(
        w.put(&key(5), b"put").unwrap(),
        "closed by scans that read nothing of it"
    );
    let after = every_read(&w, &keys);
    assert!(after != before, "the premise: the writes are there to see");
    hold("read by the handle that wrote");
    let late = db.reader().unwrap();
    late.snapshot();
    assert!(
        !w.put(&key(5), b"closed").unwrap(),
        "the premise: a snapshot past the writes closes the table"
    );
    hold("closed by a snapshot after");
    assert!(every_read(&late, &keys) == after, "the snapshot after");
    db.commit().unwrap();
    assert!(w.put(&key(5), b"later").unwrap(), "a table of its own");
    hold("frozen");
    db.flush().unwrap();
    db.settle().unwrap();
    hold("merged");
    assert!(
        every_read(&late, &keys) == after,
        "the snapshot after, merged"
    );
    snaps.iter().for_each(|r| r.release());
    assert_eq!(handle_values(&snaps[0], &key(5)), [b"later".to_vec()]);
    drop((snaps, late, w, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A store that takes each write by itself shows every write of the `Db`'s
/// own to every handle as its call returns, before any commit: into the one
/// writer's table, whose appends it takes, and into the table every handle
/// writes. A snapshot over either stays at the writes before it, a rollback
/// drops nothing, a transaction's writes are its own until its commit, and
/// what a `sync` covered is there at the next open.
#[test]
fn a_write_by_itself_is_seen_as_it_is_made_and_dropped_by_nothing() {
    let d = common::scratch("write-by-itself");
    let mut db = Db::create(&d, by_write()).unwrap();
    let (r, old) = (db.reader().unwrap(), db.reader().unwrap());
    assert_eq!(r.isolation(), supdb::Isolation::Latest);
    let v = |s: &str| s.as_bytes().to_vec();
    for shared in [false, true] {
        let k = format!("key-{shared}").into_bytes();
        if shared {
            // A put over an empty table, or the commit after one, has the
            // store share: both, so that whichever table stands is one.
            db.flush().unwrap();
            db.put(b"asks", b"");
            db.commit().unwrap();
            db.put(b"asks", b"");
            assert!(
                db.live_shared(),
                "the premise: the table every handle writes"
            );
        }
        db.append(&k, b"one");
        assert_eq!(db.live_shared(), shared, "the premise: which table took it");
        assert_eq!(
            handle_values(&r, &k),
            [v("one")],
            "shared {shared}: as made"
        );
        old.snapshot();
        db.append(&k, b"two");
        assert_eq!(handle_values(&r, &k), [v("one"), v("two")]);
        assert_eq!(handle_values(&old, &k), [v("one")], "shared {shared}: held");
        db.rollback().unwrap();
        let mut tx = db.begin();
        tx.append(&k, b"none");
        assert_eq!(handle_values(&r, &k).len(), 2, "the transaction's own yet");
        tx.abort();
        let mut tx = db.begin();
        tx.append(&k, b"three");
        tx.commit().unwrap();
        let all = [v("one"), v("two"), v("three")];
        assert_eq!(
            handle_values(&r, &k),
            all,
            "shared {shared}: dropped nothing"
        );
        db.flush().unwrap();
        assert_eq!(
            handle_values(&old, &k),
            [v("one")],
            "shared {shared}: past a flush"
        );
        old.release();
        assert_eq!(handle_values(&old, &k), all);
        assert_eq!(values(&db, &k), all);
    }
    db.sync().unwrap();
    drop((r, old));
    drop(db);
    let db = Db::open(&d, by_write()).unwrap();
    for shared in [false, true] {
        let k = format!("key-{shared}").into_bytes();
        assert_eq!(values(&db, &k), [v("one"), v("two"), v("three")]);
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A write of the `Db`'s own in a store that takes each write by itself is
/// made whatever failure waits for a commit: a write refused for its length, or
/// a merge's. Each of the five writes, over a live table with nothing in it,
/// one the handles write, one a snapshot has closed to writes, and a run of
/// ordered ingest: it is read as its call returns, and a conditional one
/// answers that it was made. The next commit answers the failure, the one
/// after it is `Ok`, and the store reopened after a flush holds the write.
#[test]
fn a_write_behind_a_waiting_failure_is_made_and_the_failure_told_once() {
    let _w = Watchdog::arm("a write behind a failure waited a minute");
    let long = vec![b'k'; supdb::MAX_KEY_LEN + 1];
    let why = "a merge met a damaged segment";
    let calls = ["put", "append", "delete", "put_if", "delete_if"];
    for (merge, table) in [false, true]
        .into_iter()
        .flat_map(|m| ["empty", "the handles'", "closed", "a run"].map(|t| (m, t)))
    {
        for call in calls {
            let what = format!("{call} over {table}, behind a merge's: {merge}");
            let d = common::scratch("behind-failure");
            let mut db = Db::create(&d, by_write()).unwrap();
            db.append(b"k", b"old");
            db.append(b"z", b"z");
            db.commit().unwrap();
            db.flush().unwrap();
            let shared = table == "the handles'" || table == "closed";
            let r = if shared {
                db.writer().unwrap()
            } else {
                db.reader().unwrap()
            };
            if shared {
                assert!(r.put(b"other", b"v").unwrap(), "{what}, premise: shared");
            }
            if table == "closed" {
                r.snapshot();
                r.release();
                assert!(!r.put(b"other", b"v").unwrap(), "{what}, premise: closed");
            }
            if table == "a run" {
                db.append(b"zz", b"z");
                db.commit().unwrap();
                assert!(db.run_attends().is_some(), "{what}, premise: a run");
            }
            if merge {
                db.put_segment_work_err(why);
            } else {
                db.append(&long, b"v");
            }
            let made = match call {
                "put" => {
                    db.put(b"k", b"new");
                    true
                }
                "append" => {
                    db.append(b"k", b"new");
                    true
                }
                "delete" => {
                    db.delete(b"k");
                    true
                }
                "put_if" => db.put_if(b"k", Some(b"old"), b"new").unwrap(),
                _ => db.delete_if(b"k", Some(b"old")).unwrap(),
            };
            assert!(made, "{what}: on the key's value");
            let want: &[&[u8]] = match call {
                "append" => &[b"old", b"new"],
                "put" | "put_if" => &[b"new"],
                _ => &[],
            };
            assert_eq!(values(&db, b"k"), want, "{what}: as made");
            assert_eq!(handle_values(&r, b"k"), want, "{what}: by a handle");
            let e = db.commit().expect_err("the failure is told");
            if merge {
                assert!(e.to_string().contains(why), "{what}: {e}");
            } else {
                assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{what}: {e}");
            }
            db.commit()
                .unwrap_or_else(|e| panic!("{what}: told again: {e}"));
            db.flush().unwrap();
            drop((r, db));
            let db = Db::open(&d, by_write()).unwrap();
            assert_eq!(values(&db, b"k"), want, "{what}: reopened");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A handle's scan holds the handle's own write made before it, with a cursor
/// of the handle's standing since before the write, which keeps the one
/// operation open over both: in a store that takes each write by itself, and in
/// one that commits batches and whose handles alone write by themselves
/// (`Options::held_frames` off).
#[test]
fn a_scan_beside_a_cursor_holds_the_handles_own_write() {
    let handles_alone = Options {
        sync: SyncPolicy::Explicit,
        held_frames: false,
        ..Options::default()
    };
    for (mode, o) in [("by write", by_write()), ("handles alone", handles_alone)] {
        let d = common::scratch("cursor-own-write");
        let mut db = Db::create(&d, o).unwrap();
        for i in 0..100 {
            lay(&mut db, &key(i), b"v");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        let w = db.writer().unwrap();
        assert!(db.live_shared(), "{mode}, premise: the handles' table");
        let keys = |r: &supdb::Reader, from: &[u8]| {
            let mut got = Vec::new();
            r.scan(from, usize::MAX, kv(&mut |k, _| got.push(k.to_vec())))
                .unwrap();
            got
        };
        let c = w.cursor(b"", 10);
        assert_eq!(keys(&w, &key(98)), [key(98), key(99)], "{mode}");
        for i in 100..103 {
            assert!(w.put(&key(i), b"own").unwrap(), "{mode}, premise: taken");
            let want: Vec<_> = (98..=i).map(key).collect();
            assert_eq!(keys(&w, &key(98)), want, "{mode}: the handle's own put");
            assert_eq!(handle_values(&w, &key(i)), [b"own".to_vec()], "{mode}");
        }
        drop(c);
        drop((w, db));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Of what waits in a store that takes each write by itself, the next commit,
/// or the next rollback, tells of the first write that was not taken, for its
/// length or for the memory of the table it was to go to, and of no other. A
/// failure that dropped none, a merge's, or the log's, which could not be told of
/// the run a conditional put ended, is the commit's after that one, whichever
/// of the two was met first. Each is told once, and every other write stands.
#[test]
fn a_write_not_taken_is_told_ahead_of_a_failure_that_dropped_none() {
    let long = |n: usize| vec![b'k'; supdb::MAX_KEY_LEN + n];
    let first_long = format!("a key of {} bytes", supdb::MAX_KEY_LEN + 1);
    let merge = "a merge met a damaged segment";
    let log = "the log's write failed";
    for (waits, behind) in [("", false), (merge, false), (log, false), (log, true)] {
        for (memory, rolled) in [(false, false), (false, true), (true, false), (true, true)] {
            let what = format!(
                "waits: {waits:?}, met behind: {behind}, memory: {memory}, rolled back: {rolled}"
            );
            let d = common::scratch("first-not-taken");
            let mut db = Db::create(&d, by_write()).unwrap();
            db.append(b"k", b"old");
            db.append(b"z", b"z");
            db.commit().unwrap();
            db.flush().unwrap();
            let mut model = Model::from([(b"k".to_vec(), b"old".to_vec())]);
            model.insert(b"z".to_vec(), b"z".to_vec());
            if waits == merge {
                db.put_segment_work_err(merge);
            }
            if waits == log {
                db.append(b"zz", b"z");
                db.commit().unwrap();
                assert!(db.run_attends().is_some(), "{what}, premise: a run");
                model.insert(b"zz".to_vec(), b"z".to_vec());
                model.insert(b"k".to_vec(), b"new".to_vec());
            }
            let end_run = |db: &mut Db| {
                // Held, since the log has nothing to be told of a run landed.
                db.hold_seal_landing(true);
                db.fail_next_wal_write(0);
                assert!(db.put_if(b"k", Some(b"old"), b"new").unwrap(), "{what}");
                assert!(!db.fail_no_wal_write(), "{what}, premise: refused");
                db.hold_seal_landing(false);
            };
            if waits == log && !behind {
                end_run(&mut db);
            }
            if memory {
                // The table the put finds takes none, the writer's own or one
                // the snapshot has closed, and no other can be made.
                let r = db.reader().unwrap();
                r.snapshot();
                db.refuse_blocks(BlockSite::Any, 0, u64::MAX);
                db.put(b"k", b"not taken");
                assert!(db.blocks_refused() > 0, "{what}, premise: no memory");
                db.refuse_blocks(BlockSite::Any, 0, 0);
            }
            db.append(&long(1), b"v");
            if behind {
                end_run(&mut db);
            }
            db.put(b"y", b"taken");
            model.insert(b"y".to_vec(), b"taken".to_vec());
            db.append(&long(2), b"v");
            let first = if rolled { db.rollback() } else { db.commit() };
            let e = first.expect_err("a write was not taken").to_string();
            let said = if memory {
                "a mapping refused"
            } else {
                &first_long
            };
            assert!(e.contains(said), "{what}: {e}");
            if !waits.is_empty() {
                let e = db.commit().expect_err("and the failure that dropped none");
                assert!(e.to_string().contains(waits), "{what}: {e}");
            }
            db.commit()
                .unwrap_or_else(|e| panic!("{what}: told again: {e}"));
            db.rollback()
                .unwrap_or_else(|e| panic!("{what}: told again: {e}"));
            hold(&db, &model, &what);
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// In a store that commits batches and whose handles alone write by themselves
/// (`Options::held_frames` off), a put of the writer's into a table the handles
/// have filled goes with its batch where a failure waits. Behind a refused write
/// it is not made, and a rollback, which drops the two, answers nothing. A
/// merge's failure the put meets itself, sealing that table, and the rollback
/// answers it.
#[test]
fn a_put_over_a_full_table_behind_a_failure_goes_with_its_batch() {
    let long = vec![b'k'; supdb::MAX_KEY_LEN + 1];
    let why = "a merge met a damaged segment";
    for merge in [false, true] {
        let what = format!("behind a merge's: {merge}");
        let d = common::scratch("full-batch");
        let handles_alone = Options {
            sync: SyncPolicy::Explicit,
            held_frames: false,
            seal_bytes: 64 << 10,
            ..Options::default()
        };
        let mut db = Db::create(&d, handles_alone).unwrap();
        db.append(b"k", b"old");
        db.append(b"z", b"z");
        db.commit().unwrap();
        db.flush().unwrap();
        let w = db.writer().unwrap();
        assert!(db.live_shared(), "{what}, premise: the handles' table");
        let full = (0..1 << 20).any(|i| !w.put(&key(i), &[7; 200]).unwrap());
        assert!(full, "{what}, premise: full");
        if merge {
            db.put_segment_work_err(why);
        } else {
            db.append(&long, b"v");
        }
        db.put(b"k", b"not made");
        assert_eq!(values(&db, b"k"), [b"old".to_vec()], "{what}");
        match db.rollback() {
            Ok(()) => assert!(!merge, "{what}: nothing told"),
            Err(e) => assert!(merge && e.to_string().contains(why), "{what}: {e}"),
        }
        db.commit()
            .unwrap_or_else(|e| panic!("{what}: told again: {e}"));
        db.put(b"k", b"new");
        db.commit().unwrap();
        assert_eq!(values(&db, b"k"), [b"new".to_vec()], "{what}");
        drop((w, db));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A conditional put of a key above every other is an append, as a put is: it
/// stays in the run of ordered ingest and has the store share nothing. One of a
/// key the run holds ends the run, and the handles' table takes it.
#[test]
fn a_conditional_put_above_every_key_stays_in_the_run() {
    let d = common::scratch("cond-above");
    let mut db = Db::create(&d, options()).unwrap();
    for i in 0..50 {
        assert!(db.put_if(&key(i), None, b"v").unwrap());
        assert!(!db.put_if(&key(i), None, b"again").unwrap());
        db.commit().unwrap();
        assert!(db.run_attends().is_some(), "{i}: in the run");
    }
    assert_eq!(db.share_counts(), [0; 3], "nothing shared");
    assert!(db.put_if(&key(7), Some(b"v"), b"new").unwrap());
    assert!(db.run_attends().is_none(), "the run ended");
    assert!(db.live_shared(), "the handles' table");
    db.commit().unwrap();
    let mut model: Model = (0..50).map(|i| (key(i), b"v".to_vec())).collect();
    model.insert(key(7), b"new".to_vec());
    hold(&db, &model, "after");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A failure a conditional write meets on its way and is made past is not its
/// answer: the log, which cannot be told of the run the write ended, is the
/// next commit's to answer, once. Where the store takes each write by itself the
/// write stands, and so does one behind it. Where it does not, the commit drops
/// the write with its batch, and one behind it is not made: it answers a copy of
/// what waits.
#[test]
fn a_failure_a_conditional_write_is_made_past_is_the_commits() {
    let batches = Options {
        sync: SyncPolicy::EveryN(1000),
        ..Options::default()
    };
    let log = "the log's write failed";
    for (mode, o) in [("by write", by_write()), ("batches", batches)] {
        let d = common::scratch("cond-past");
        let mut db = Db::create(&d, o).unwrap();
        db.append(&key(0), b"a");
        db.append(&key(1), b"b");
        db.commit().unwrap();
        assert!(db.run_attends().is_some(), "{mode}, premise: a run");
        // Held, since the log has nothing to be told of a run landed.
        db.hold_seal_landing(true);
        db.fail_next_wal_write(0);
        assert!(db.delete_if(&key(0), Some(b"a")).unwrap(), "{mode}: made");
        assert!(!db.fail_no_wal_write(), "{mode}, premise: the log refused");
        db.hold_seal_landing(false);
        assert!(values(&db, &key(0)).is_empty(), "{mode}");
        match db.put_if(&key(2), None, b"c") {
            Ok(made) => assert!(made && mode == "by write", "{mode}: {made}"),
            Err(e) => assert!(
                mode == "batches" && e.to_string().contains(log),
                "{mode}: {e}"
            ),
        }
        let e = db.commit().expect_err("the log's failure").to_string();
        assert!(e.contains(log), "{mode}: {e}");
        db.commit()
            .unwrap_or_else(|e| panic!("{mode}: told again: {e}"));
        let (first, last): (&[&[u8]], &[&[u8]]) = match mode {
            "batches" => (&[b"a"], &[]),
            _ => (&[], &[b"c"]),
        };
        assert_eq!(values(&db, &key(0)), first, "{mode}");
        assert_eq!(values(&db, &key(2)), last, "{mode}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A write refused behind a failure that waits goes with the batch the commit, or
/// the rollback, drops for that failure, and is told to nobody after: a
/// conditional write of the next batch, which meets such a failure itself and is
/// made past it, answers that it was made. The failure is the log's, which is told
/// of the run each ends: in the header of a file with no frame, and by a file
/// begun behind one with frames that no sync has covered.
#[test]
fn a_refusal_behind_a_failure_is_no_later_writes_answer() {
    let long = vec![b'k'; supdb::MAX_KEY_LEN + 1];
    for rolled in [false, true] {
        let what = format!("rolled back: {rolled}");
        let d = common::scratch("refused-behind");
        let batches = Options {
            sync: SyncPolicy::EveryN(1000),
            ..Options::default()
        };
        let mut db = Db::create(&d, batches).unwrap();
        db.append(&key(0), b"a");
        for (turn, log) in [(1, "the log's write failed"), (2, "was not duplicated")] {
            let what = format!("{what}, batch {turn}");
            db.append(&key(turn), b"b");
            db.commit().unwrap();
            assert!(db.run_attends().is_some(), "{what}, premise: a run");
            // Held, since the log has nothing to be told of a run landed.
            db.hold_seal_landing(true);
            if turn == 1 {
                db.fail_next_wal_write(0);
            } else {
                db.fail_next_loose_wal_handle();
            }
            assert!(db.delete_if(&key(0), Some(b"a")).unwrap(), "{what}: made");
            db.hold_seal_landing(false);
            db.append(&long, b"v");
            let e = if rolled { db.rollback() } else { db.commit() };
            let e = e.expect_err("the log's failure").to_string();
            assert!(e.contains(log), "{what}: {e}");
            db.commit()
                .unwrap_or_else(|e| panic!("{what}: told again: {e}"));
            assert_eq!(values(&db, &key(0)), [b"a".to_vec()], "{what}: dropped");
            db.put(&key(0), b"a");
            db.commit().unwrap();
            db.flush().unwrap();
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Behind a failure of the segment work's that no call has answered, a
/// conditional write of a store that commits batches is not made: the next
/// commit answers the failure and drops its batch, so the write answers a copy of
/// it, whatever its key holds, and nothing is staged of it. Told once, and the
/// same write is made after.
#[test]
fn a_conditional_write_behind_a_merges_failure_goes_with_its_batch() {
    let why = "a merge met a damaged segment";
    let d = common::scratch("cond-merge");
    let mut db = Db::create(&d, Options::default()).unwrap();
    db.append(&key(0), b"a");
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    for (k, expect) in [
        (key(0), Some(&b"a"[..])),
        (key(0), None),
        (key(9), None),
        (key(9), Some(b"a")),
    ] {
        let what = format!("{} at {expect:?}", String::from_utf8_lossy(&k));
        db.append(&key(1), b"with the batch");
        db.put_segment_work_err(why);
        for made in [db.put_if(&k, expect, b"new"), db.delete_if(&k, expect)] {
            let e = made.expect_err("a failure waits").to_string();
            assert!(e.contains(why), "{what}: {e}");
        }
        assert_eq!(values(&db, &key(0)), [b"a".to_vec()], "{what}: staged");
        assert!(values(&db, &key(9)).is_empty(), "{what}: staged");
        let e = db.commit().expect_err("the failure is told").to_string();
        assert!(e.contains(why), "{what}: {e}");
        assert!(values(&db, &key(1)).is_empty(), "{what}: with its batch");
        db.commit()
            .unwrap_or_else(|e| panic!("{what}: told again: {e}"));
    }
    assert!(db.put_if(&key(0), Some(b"a"), b"new").unwrap());
    db.commit().unwrap();
    assert_eq!(values(&db, &key(0)), [b"new".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Behind a failure the store keeps, a conditional write of a store that takes
/// each write by itself answers that and is not made, whatever the key holds:
/// here a failed sync of the segment a run closed as. Every commit after answers
/// it too.
#[test]
fn a_conditional_write_behind_a_kept_failure_answers_it() {
    let kept = |e: supdb::Error, what: &str| {
        assert_eq!(e.kind(), supdb::ErrorKind::Kept, "{what}: {e}");
    };
    let d = common::scratch("cond-kept");
    let mut db = Db::create(&d, each_written()).unwrap();
    db.append(&key(0), b"a");
    db.commit().unwrap();
    assert!(db.run_attends().is_some(), "premise: a run");
    db.fail_next_seal_sync();
    let e = db.flush().expect_err("the run's segment did not sync");
    kept(e, "premise");
    for (k, expect) in [(key(0), Some(&b"a"[..])), (key(9), None)] {
        kept(db.put_if(&k, expect, b"new").expect_err("kept"), "a put");
        kept(db.delete_if(&k, expect).expect_err("kept"), "a delete");
    }
    assert_eq!(values(&db, &key(0)), [b"a".to_vec()]);
    assert!(values(&db, &key(9)).is_empty());
    kept(db.commit().expect_err("kept"), "a commit");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A conditional write that ends a run of ordered ingest, where the disk
/// refuses what the run's commits left for a whole piece, answers that itself:
/// the run stays open with every commit of it, no later call answers the
/// refusal, and the same write is made once the disk takes it. In a store that
/// takes each write by itself and in one that commits batches.
#[test]
fn a_conditional_write_that_cannot_end_a_run_answers_it_alone() {
    let batches = Options {
        sync: SyncPolicy::Explicit,
        ..Options::default()
    };
    for (mode, o) in [("by write", by_write()), ("batches", batches)] {
        for put in [true, false] {
            let what = format!("{mode}, a put: {put}");
            let d = common::scratch("cond-tail");
            let mut db = Db::create(&d, o.clone()).unwrap();
            db.append(&key(0), b"a");
            db.append(&key(1), b"b");
            db.commit().unwrap();
            let held = db.run_written_and_held().map(|(_, held)| held > 0);
            assert_eq!(held, Some(true), "{what}, premise: held, on two processors");
            let write = |db: &mut Db| {
                if put {
                    db.put_if(&key(0), Some(b"a"), b"new")
                } else {
                    db.delete_if(&key(0), Some(b"a"))
                }
            };
            db.fail_next_run_write();
            let e = write(&mut db).expect_err("the refusal is the write's answer");
            assert!(!db.fail_no_run_write(), "{what}, premise: refused: {e}");
            assert!(db.run_attends().is_some(), "{what}: the run is open");
            assert_eq!(values(&db, &key(0)), [b"a".to_vec()], "{what}");
            db.commit()
                .unwrap_or_else(|e| panic!("{what}: a later call answers it: {e}"));
            assert!(write(&mut db).unwrap(), "{what}: the disk takes it");
            db.commit().unwrap();
            db.sync().unwrap();
            drop(db);
            let db = Db::open(&d, o.clone()).unwrap();
            let want: &[&[u8]] = if put { &[b"new"] } else { &[] };
            assert_eq!(values(&db, &key(0)), want, "{what}");
            assert_eq!(values(&db, &key(1)), [b"b".to_vec()], "{what}");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A write that answers nothing and ends a run of ordered ingest, where the disk
/// refuses what the run's commits left for a whole piece, is not taken: the next
/// commit says that, and not only what the disk refused, since a commit of a store
/// that takes each write by itself answers such a refusal with every write where
/// it was. The run stays open with every commit of it, the commit after answers
/// nothing, and the same write is made once the disk takes it. In such a store and
/// in one that commits batches; and a flush refused the same says nothing of a
/// write, since it drops none.
#[test]
fn a_write_that_cannot_end_a_run_is_told_as_one_not_taken() {
    let not_taken = "a write was not taken";
    let batches = Options {
        sync: SyncPolicy::Explicit,
        ..Options::default()
    };
    for (mode, o) in [("by write", by_write()), ("batches", batches)] {
        for call in ["put", "append", "delete", "flush"] {
            let what = format!("{mode}, {call}");
            let d = common::scratch("plain-tail");
            let mut db = Db::create(&d, o.clone()).unwrap();
            db.append(&key(0), b"a");
            db.append(&key(1), b"b");
            db.commit().unwrap();
            let held = db.run_written_and_held().map(|(_, held)| held > 0);
            assert_eq!(held, Some(true), "{what}, premise: held, on two processors");
            let write = |db: &mut Db| match call {
                "put" => db.put(&key(0), b"new"),
                "append" => db.append(&key(0), b"new"),
                _ => db.delete(&key(0)),
            };
            db.fail_next_run_write();
            let e = if call == "flush" {
                db.flush()
            } else {
                write(&mut db);
                db.commit()
            };
            let e = e.expect_err("the disk refused").to_string();
            assert!(!db.fail_no_run_write(), "{what}, premise: refused: {e}");
            assert_eq!(e.contains(not_taken), call != "flush", "{what}: {e}");
            assert!(db.run_attends().is_some(), "{what}: the run is open");
            assert_eq!(values(&db, &key(0)), [b"a".to_vec()], "{what}");
            db.commit()
                .unwrap_or_else(|e| panic!("{what}: told again: {e}"));
            write(&mut db);
            db.commit()
                .unwrap_or_else(|e| panic!("{what}: with the disk there: {e}"));
            db.sync().unwrap();
            drop(db);
            let db = Db::open(&d, o.clone()).unwrap();
            let want: &[&[u8]] = match call {
                "put" => &[b"new"],
                "append" => &[b"a", b"new"],
                _ => &[],
            };
            assert_eq!(values(&db, &key(0)), want, "{what}");
            assert_eq!(values(&db, &key(1)), [b"b".to_vec()], "{what}");
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A store that takes each write by itself reads as far from its point reads
/// after as many writes as there were of them, the writes over keys its
/// shared table holds already among them, whoever makes them: the table's
/// length counts its keys and none of those, so a store written over a few of
/// its keys read as near one point read for good. And each write counts once,
/// one that gives the shared table a key it lacks like any other.
#[cfg(feature = "testing")]
#[test]
fn writes_over_a_shared_tables_keys_count_toward_the_stretch_after_a_point_read() {
    const KEYS: usize = 4_000;
    const HOT: usize = 40;
    for (handle_writes, fresh) in [(false, false), (false, true), (true, false), (true, true)] {
        for handle_reads in [false, true] {
            let what =
                format!("a handle writes {handle_writes}, reads {handle_reads}, new keys {fresh}");
            let d = common::scratch("share-near");
            let mut db = Db::create(&d, options()).unwrap();
            for i in 0..KEYS {
                db.put(&key(i), b"value");
            }
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            let (r, h) = (db.reader().unwrap(), db.writer().unwrap());
            assert!(db.points_far(), "{what}: premise: no point read yet");
            let n = match handle_reads {
                true => r.count(&key(3)).unwrap(),
                false => db.count(&key(3)).unwrap(),
            };
            assert_eq!(n, 1);
            assert!(!db.points_far(), "{what}: premise: one is near");
            // A handle says that it read and not how often: two stores'
            // writes, where the writer's own one read is a sixteenth's.
            let near = if handle_reads { 2 * KEYS } else { KEYS / 16 };
            let mut wrote = 0;
            while !db.points_far() {
                assert!(wrote <= near + 2 * HOT, "{what}: near past {wrote}");
                for i in 0..HOT {
                    let k = match fresh {
                        false => key(i * 97),
                        true => key(KEYS + wrote + i),
                    };
                    if handle_writes {
                        while !h.put(&k, b"again").unwrap() {
                            db.commit().unwrap();
                        }
                    } else {
                        db.put(&k, b"again");
                    }
                }
                db.commit().unwrap();
                wrote += HOT;
            }
            assert!(wrote + HOT >= near, "{what}: far after {wrote}");
            assert!(db.live_shared(), "{what}: premise: into a shared table");
            drop((r, h, db));
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A conditional put asks for the shared table as a put does. A conditional
/// delete asks for none, as a delete does not: a store that only deletes
/// keeps the one writer's table.
#[test]
fn a_conditional_delete_asks_for_no_shared_table() {
    let _w = Watchdog::arm("a conditional delete waited a minute");
    for put in [false, true] {
        let (d, mut db, mut model) = loaded(&format!("cond-delete-asks-{put}"), options());
        db.flush().unwrap();
        assert!(!db.sharing(), "premise: the one writer's table");
        assert_eq!(db.share_counts(), [0, 0, 0], "premise");
        let k = key(2);
        let old = model.get(&k).cloned().expect("premise: a key loaded");
        if put {
            assert!(db.put_if(&k, Some(&old), b"new").unwrap());
            model.insert(k.clone(), b"new".to_vec());
        } else {
            assert!(db.delete_if(&k, Some(&old)).unwrap());
            model.remove(&k);
        }
        db.commit().unwrap();
        assert_eq!(db.sharing(), put, "a put: {put}");
        assert_eq!(db.share_counts(), [u64::from(put), 0, 0], "a put: {put}");
        assert_eq!(values(&db, &k).len(), usize::from(put));
        drop(db);
        std::fs::remove_dir_all(&d).unwrap();
    }
}

/// A write that ends a run of ordered ingest behind another write refused, where
/// the device has refused the run nothing, is staged as any write behind a
/// refusal is: the writer reads it until the commit drops the batch.
#[test]
fn a_write_behind_a_refused_one_ends_a_run_and_is_read() {
    let long = vec![b'k'; supdb::MAX_KEY_LEN + 1];
    let d = common::scratch("refused-ends-run");
    let mut db = Db::create(&d, Options::default()).unwrap();
    db.append(&key(0), b"a");
    db.append(&key(1), b"b");
    db.commit().unwrap();
    assert!(db.run_attends().is_some(), "premise: a run");
    db.append(&long, b"v");
    db.delete(&key(0));
    assert!(values(&db, &key(0)).is_empty(), "the writer's own delete");
    let e = db.commit().expect_err("the write too long");
    assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{e}");
    assert_eq!(values(&db, &key(0)), [b"a".to_vec()], "dropped");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A commit that answers a failure holds the live table to a seal's size though
/// its look at the handles was refused the table one of them waits for.
#[test]
fn a_look_refused_behind_a_failure_leaves_the_table_its_seal() {
    const SEAL: usize = 64 << 10;
    let d = common::scratch("look-refused-seals");
    let opts = Options {
        atomicity: Atomicity::Write,
        sync: SyncPolicy::Unlogged,
        direct_ingest: false,
        seal_bytes: SEAL,
        compact: false,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut n = 0u32;
    let mut batch = |db: &mut Db| {
        for _ in 0..100 {
            let k = format!("{:08x}", n.wrapping_mul(0x9e37_79b1));
            db.append(k.as_bytes(), &[7; 100]);
            n += 1;
        }
    };
    batch(&mut db);
    db.commit().unwrap();
    let one = db.live_table_bytes();
    while db.live_table_bytes() < SEAL - one {
        batch(&mut db);
        db.commit().unwrap();
    }
    let r = db.reader().unwrap();
    assert!(!r.put(b"a handle's", b"1").unwrap(), "premise: it waits");
    db.put_segment_work_err("a merge's");
    batch(&mut db);
    batch(&mut db);
    assert!(db.live_table_bytes() >= SEAL, "premise: due");
    db.refuse_blocks(BlockSite::Any, 0, 1);
    let e = db.commit().expect_err("what waits").to_string();
    assert!(e.contains("a merge's"), "{e}");
    assert_eq!(db.blocks_refused(), 1, "premise: the look refused");
    assert!(db.live_table_bytes() < SEAL, "sealed all the same");
    drop((r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle refused for a full table is given room by the writer's next commit,
/// one that answers a write the store did not take among them, in a store whose
/// every table is shared as in one that shares on demand.
#[test]
fn a_commit_that_answers_a_refusal_makes_room_in_a_shared_writers_table() {
    let long = vec![b'k'; supdb::MAX_KEY_LEN + 1];
    let d = common::scratch("shared-refused-room");
    let opts = Options {
        atomicity: Atomicity::Write,
        shared_writers: true,
        sync: SyncPolicy::Unlogged,
        scan_block_cache: false,
        direct_ingest: false,
        upkeep: supdb::db::Upkeep::Inline,
        seal_bytes: 64 << 10,
        compact: false,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let r = db.reader().unwrap();
    let mut n = 0;
    while r.put(&key(n), &[7; 200]).unwrap() {
        n += 1;
        assert!(n < 1 << 20, "premise: the table fills");
    }
    db.append(&long, b"v");
    let e = db.commit().expect_err("the write too long");
    assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{e}");
    assert!(r.put(&key(n), &[7; 200]).unwrap(), "that commit makes room");
    drop((r, db));
    let _ = std::fs::remove_dir_all(&d);
}
