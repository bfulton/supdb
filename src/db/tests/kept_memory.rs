//! What a store and its handles keep in memory past the read or the write
//! that made it.

use super::*;

fn scratch(name: &str) -> PathBuf {
    let dir = crate::scratch::path(name);
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// `opts` with a clock that stands, for a test that sets the gate by hand:
/// past the controller's first step (`first_step`) no other comes, which
/// would set the gate again.
#[cfg(target_os = "linux")]
pub(super) fn clock_stands(opts: Options) -> Options {
    let inject = std::sync::Arc::new(zfile::ZInject::new());
    inject.advance(std::time::Duration::from_secs(1));
    Options {
        zpages_inject: Some(inject),
        ..opts
    }
}

/// Wait out the first step of a store made under `clock_stands`, and what
/// it handed out.
#[cfg(target_os = "linux")]
pub(super) fn first_step(db: &mut Db) {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while db.shared.z.sel_steps.load(AtomicOrdering::Acquire) == 0 {
        assert!(std::time::Instant::now() < end, "premise: a first step");
        db.settle().unwrap();
        std::thread::yield_now();
    }
    db.settle().unwrap();
}

fn values(r: &Reader, key: &[u8]) -> Vec<Vec<u8>> {
    let mut got = Vec::new();
    r.read_all(key, |v| got.push(v.to_vec())).unwrap();
    got
}

/// The list of the unsealed keys `r` keeps, with the state it is of: the one
/// its scans lay over the cache's blocks, or in a store they merge the
/// sources of, the live table's own order as the handle last took it.
fn listed(r: &Reader) -> Option<(u64, std::sync::Arc<Snapshot>)> {
    let fs = r.fs();
    let (blocks, merges) = (fs.scan_keys.borrow(), fs.order.borrow());
    assert!(blocks.is_none() || merges.is_none(), "two lists");
    blocks.as_ref().or(merges.as_ref()).cloned()
}

/// A store that keeps every key it is given unsealed beside the partitions
/// of the same keys, `n` of them, or beside none.
fn store_beside(dir: &Path, opts: Options, n: usize, partitions: bool) -> Db {
    let mut db = Db::create(dir, opts).unwrap();
    if partitions {
        for i in 0..n {
            db.put(format!("k{i:06}").as_bytes(), b"below");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        assert!(db.levels().0 > 0, "premise: partitions");
    }
    db
}

/// A handle's list of the unsealed keys keeps, against each partition a
/// scan builds over, a cut for each of its keys that falls in that
/// partition and none for the others': over a store with an unsealed key in
/// every partition, one word a key, and not one a key a partition.
#[test]
fn the_unsealed_keys_cuts_are_one_a_key_however_many_partitions() {
    let dir = scratch("kept-cuts");
    let opts = Options {
        seal_bytes: 256 << 10,
        partition_bytes: Some(64 << 10),
        ..Options::default()
    };
    let key = |i: usize| format!("k{i:08}").into_bytes();
    let n = 20_000usize;
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..n {
        db.append(&key(i), &[b'v'; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let parts = {
        let _op = db.op();
        db.r.segs().iter().filter(|s| s.level > 0).count()
    };
    assert!(parts >= 16, "premise: partitions, {parts}");
    // A write every few hundred bytes of keys: some in every partition.
    let written = |i: usize| i % 50 == 25;
    for i in (0..n).filter(|&i| written(i)) {
        db.put(&key(i), b"new");
    }
    db.commit().unwrap();
    let rd = db.reader().unwrap();
    let mut at = 0;
    rd.scan(b"", usize::MAX, |k, v| {
        assert_eq!(k, key(at));
        assert_eq!(v == b"new", written(at), "key {at}");
        at += 1;
    })
    .unwrap();
    assert_eq!(at, n);
    let kept = rd.fs().scan_keys.borrow();
    let (_, list) = kept.as_ref().expect("premise: the scan's list");
    let (mut bounds, mut cuts, mut known) = (0, 0, 0);
    list.bounds.each(|b: &SnapBounds| {
        bounds += 1;
        cuts += b.cuts.len();
        // Asked by a key's place in the list, as a build asks.
        let (lo, hi) = (b.at[0] as usize, b.at[b.at.len() - 1] as usize);
        known += (lo..hi).filter(|&i| b.cuts().of(i) != u32::MAX).count();
    });
    assert_eq!(list.len(), n / 50, "premise: the keys of the list");
    assert!(bounds >= 16, "premise: bounds against {bounds} partitions");
    assert_eq!(cuts, list.len(), "a word a key, over {bounds} partitions");
    assert_eq!(known, cuts, "each cut is written where its block looks");
    drop(kept);
    drop(rd);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A handle that scanned while a seal was in flight lets go of the sealed
/// table's copy at the end of its next operation after the landing, though
/// it never scans again, and of its whole list of the unsealed keys once
/// their table is sealed as well: the order kept for scans inside a scan
/// goes at the first. What stands of a list over the cache's blocks stays
/// and answers; one the scans merge by goes whole, since the live table
/// keeps what stands of it. An operation over the state it was made in
/// leaves it as it is.
#[test]
fn a_handle_drops_the_copies_of_a_landed_table_at_its_next_read() {
    for partitions in [false, true] {
        landed_copies_go(partitions);
    }
}

fn landed_copies_go(partitions: bool) {
    let dir = scratch(&format!("kept-lists-{partitions}"));
    // Told little memory, the store waits for a landing before a second
    // table freezes, and this one is held.
    let opts = Options {
        memory_budget: Some(table_ends::ROOM),
        ..Options::default()
    };
    let mut db = store_beside(&dir, opts, 3_000, partitions);
    let key = |i: usize| format!("k{i:06}").into_bytes();
    let walk = |r: &Reader| {
        let mut n = 0;
        r.scan(b"", usize::MAX, |k, v| {
            assert_eq!((k, v), (&key(n)[..], &key(n)[..]));
            n += 1;
        })
        .unwrap();
        n
    };
    let get = |r: &Reader| assert_eq!(values(r, &key(7)), [key(7)]);
    for i in 0..3_000 {
        db.put(&key(i), &key(i));
    }
    db.commit().unwrap();
    let rd = db.reader().unwrap();
    // Scans near, so that the seal publishes its copy.
    assert_eq!(walk(&rd), 3_000);
    db.hold_seal_landing(true);
    db.seal().unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while db.seals_at_landing_hold() == 0 {
        assert!(std::time::Instant::now() < end, "premise: a seal held");
        std::thread::yield_now();
    }
    for i in 3_000..3_100 {
        db.put(&key(i), &key(i));
    }
    db.commit().unwrap();
    // A scan with one inside it: the handle's list and the order kept for
    // the scans inside.
    let mut inner = 0;
    rd.scan(b"", 1, |_, _| inner = walk(&rd)).unwrap();
    assert_eq!(inner, 3_100);
    assert_eq!(walk(&rd), 3_100);
    let list = || listed(&rd).map(|(_, s)| (std::sync::Arc::downgrade(&s), s.bases.len()));
    assert_eq!(rd.fs().scan_keys.borrow().is_some(), partitions, "premise");
    let (mine, bases) = list().expect("premise: a list");
    assert_eq!(bases, 1, "premise: the seal's copy in it");
    get(&rd);
    assert!(
        std::ptr::eq(list().unwrap().0.as_ptr(), mine.as_ptr()),
        "a read over the state it was made in keeps it"
    );
    // A handle whose scan had none inside it, for the other end an
    // operation has.
    let flat = db.reader().unwrap();
    assert_eq!(walk(&flat), 3_100);

    db.hold_seal_landing(false);
    db.settle().unwrap();
    {
        let _op = db.op();
        assert_eq!(db.r.frozen().len(), 0, "premise: the table landed");
        assert!(db.r.mem_len() == 100, "premise: the live table stands");
    }
    // Asked of the handle and not of the copy, which the table holds as
    // well, for as long as the writer's own next look at it is to come.
    let nested = || rd.fs().nested_keys.borrow().is_some();
    assert!(nested() && list().unwrap().1 == 1, "premise: both held");
    get(&rd);
    assert!(!nested(), "the order for the scans inside");
    let held = |r: &Reader| listed(r).map(|(_, s)| s.bases.len());
    let stands = partitions.then_some(0);
    assert_eq!(held(&rd), stands, "the landed table's copy");
    assert_eq!(held(&flat), Some(1), "premise: held until its next read");
    assert_eq!(flat.count(&key(5)).unwrap(), 1);
    assert_eq!(held(&flat), stands, "by a count's end");
    assert_eq!(walk(&rd), 3_100);

    assert!(list().is_some(), "premise: a list");
    db.flush().unwrap();
    get(&rd);
    assert!(list().is_none(), "the list of a sealed table");
    assert_eq!(
        rd.attn_open.get() & ATTN_LISTS,
        0,
        "a handle that keeps none looks for none"
    );
    assert_eq!(walk(&rd), 3_100);
    drop((rd, flat));
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The handles that share a list of the unsealed keys share one still once
/// the sealed table under it has landed: of them the first copies it without
/// that table, and the rest take that copy at the end of their next read. A
/// handle that finds a longer one there lets its own go and takes that at
/// its next scan.
#[test]
fn a_landing_leaves_the_handles_one_list_between_them() {
    let dir = scratch("kept-shared");
    let opts = Options {
        memory_budget: Some(256 << 20),
        ..Options::default()
    };
    let mut db = store_beside(&dir, opts, 3_000, true);
    let key = |i: usize| format!("k{i:06}").into_bytes();
    let walk = |r: &Reader| {
        let mut n = 0;
        r.scan(b"", usize::MAX, |k, v| {
            assert_eq!((k, v), (&key(n)[..], &key(n)[..]));
            n += 1;
        })
        .unwrap();
        n
    };
    let put = |db: &mut Db, keys: std::ops::Range<usize>| {
        for i in keys {
            db.put(&key(i), &key(i));
        }
        db.commit().unwrap();
    };
    let list = |r: &Reader| listed(r).map(|(_, s)| s);
    let one = |a: &Reader, b: &Reader| {
        std::sync::Arc::ptr_eq(&list(a).expect("a list"), &list(b).expect("a list"))
    };
    put(&mut db, 0..3_000);
    let rds: Vec<Reader> = (0..4).map(|_| db.reader().unwrap()).collect();
    assert_eq!(walk(&rds[0]), 3_000);
    db.hold_seal_landing(true);
    db.seal().unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while db.seals_at_landing_hold() == 0 {
        assert!(std::time::Instant::now() < end, "premise: a seal held");
        std::thread::yield_now();
    }
    put(&mut db, 3_000..3_050);
    let early = db.reader().unwrap();
    assert_eq!(walk(&early), 3_050);
    put(&mut db, 3_050..3_100);
    for r in &rds {
        assert_eq!(walk(r), 3_100);
        assert!(one(&rds[0], r), "premise: one list before the landing");
    }
    assert_eq!(list(&rds[0]).unwrap().bases.len(), 1, "premise: a base");
    db.hold_seal_landing(false);
    db.settle().unwrap();
    // A shorter one there first is none to let a longer go for.
    assert_eq!(values(&early, &key(7)), [key(7)]);
    assert_eq!(list(&early).unwrap().live_len, 50, "premise: a shorter");
    for r in &rds[..2] {
        assert_eq!(values(r, &key(7)), [key(7)]);
        assert_eq!(list(r).expect("the live keys").bases.len(), 0);
        assert!(one(&rds[0], r), "one list after it");
    }
    // A longer one, made past the commit a read is of, is none it may take, and its own
    // goes on without the base.
    let mid = &rds[2];
    let mut on = None;
    mid.read_all(&key(7), |_| {
        put(&mut db, 3_100..3_120);
        let r = db.reader().unwrap();
        assert_eq!(walk(&r), 3_120);
        on = Some(r);
    })
    .unwrap();
    let on = on.expect("a value");
    assert_eq!(list(&on).unwrap().live_len, 120, "premise: past the read");
    let own = list(mid).expect("its own list");
    assert_eq!((own.live_len, own.bases.len()), (100, 0));
    for r in &rds[3..] {
        assert_eq!(list(r).unwrap().bases.len(), 1, "premise: not looked");
        assert_eq!(values(r, &key(7)), [key(7)]);
        assert!(list(r).is_none(), "no copy of a list there is a longer of");
        assert_eq!(walk(r), 3_120);
        assert!(one(&on, r), "the longer one, taken");
    }
    for r in &rds {
        assert_eq!(walk(r), 3_120);
    }
    drop((rds, on));
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The writer's order of the unsealed keys for a scan inside a scan goes at
/// its first look at a later state, though its other tables are carried to
/// it (`rebase_tables`).
#[test]
fn the_writers_order_for_scans_inside_goes_with_its_state() {
    let dir = scratch("kept-nested");
    let opts = Options {
        memory_budget: Some(256 << 20),
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let key = |i: usize| format!("k{i:06}").into_bytes();
    let put = |db: &mut Db, keys: std::ops::Range<usize>| {
        for i in keys {
            db.put(&key(i), b"v");
        }
        db.commit().unwrap();
    };
    let count = |db: &Db| db.scan(b"", usize::MAX, |_, _| {}).unwrap();
    put(&mut db, 0..3_000);
    db.flush().unwrap();
    db.settle().unwrap();
    put(&mut db, 0..500);
    assert_eq!(count(&db), 3_000);
    assert_eq!(count(&db), 3_000);
    db.hold_seal_landing(true);
    db.seal().unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while db.seals_at_landing_hold() == 0 {
        assert!(std::time::Instant::now() < end, "premise: a seal held");
        std::thread::yield_now();
    }
    put(&mut db, 0..100);
    let mut inner = 0;
    db.scan(b"", 1, |_, _| inner = count(&db)).unwrap();
    assert_eq!(inner, 3_000);
    let kept = {
        let k = db.r.fs().nested_keys.borrow();
        std::sync::Arc::downgrade(&k.as_ref().expect("premise: an order").1)
    };
    db.hold_seal_landing(false);
    db.settle().unwrap();
    let refused = refusals(&db);
    put(&mut db, 0..1);
    assert_eq!(count(&db), 3_000);
    assert_eq!(refusals(&db), refused, "premise: the tables were carried");
    assert_eq!(kept.strong_count(), 0, "an order of a state that is gone");
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Values past an arena's block, each of a length no table asks for again,
/// do not keep the pool of given-back blocks from the tables after them:
/// of two ordinary tables the second takes its arena's blocks from what the
/// first gave back.
#[test]
fn the_tables_after_long_values_fill_their_blocks_from_the_pool() {
    let dir = scratch("kept-blocks");
    // Room for the tables and the pool, whatever the machine has free.
    let opts = Options {
        memory_budget: Some(8 << 30),
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let pool = db.shared.block_pool.clone().expect("premise: a pool");
    for i in 0..13usize {
        let len = (4 << 20) + (i + 1) * (150 << 10);
        db.put(format!("long{i:02}").as_bytes(), &vec![b'v'; len]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let (held, ..) = pool.counts();
    assert!(
        held + (8 << 20) > pool.cap(),
        "premise: {held} bytes held of {}, no room for two blocks",
        pool.cap()
    );
    let mut fresh = Vec::new();
    for round in 0..2 {
        let (_, before) = pool.misses();
        for i in 0..12_000 {
            db.put(format!("k{round}{i:06}").as_bytes(), &[b'v'; 1_000]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        fresh.push(pool.misses().1 - before);
    }
    assert!(
        fresh[0] >= 8 << 20,
        "premise: the first table maps its arena's blocks: {fresh:?}"
    );
    assert!(
        fresh[1] < 4 << 20,
        "the second table maps no arena block of its own: {fresh:?}"
    );
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A batch far past the seal's size leaves a log file of its length, which
/// is recycled with no more of it than a log grows to: the log's files, the
/// spare among them, are back at about the seal's size once the next few
/// have been retired.
#[test]
fn a_log_file_one_long_batch_left_is_recycled_at_the_seals_size() {
    const SEAL: usize = 1 << 20;
    let dir = scratch("kept-spare");
    let opts = Options {
        seal_bytes: SEAL,
        direct_ingest: false,
        ..Options::default()
    };
    let logs = || -> Vec<u64> {
        std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| {
                let n = e.file_name();
                let n = n.to_string_lossy();
                n.starts_with("wal-") || n.starts_with("spare-")
            })
            .map(|e| e.metadata().unwrap().len())
            .collect()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let value = |i: usize| vec![i as u8; 1_000];
    let key = |i: usize| format!("k{:08}", (i * 7_919) % 1_000_000).into_bytes();
    let mut n = 0;
    let mut batch = |db: &mut Db, puts: usize| {
        for _ in 0..puts {
            db.put(&key(n), &value(n));
            n += 1;
        }
        db.commit().unwrap();
        n
    };
    batch(&mut db, 16_000);
    let long = logs().into_iter().max().unwrap();
    assert!(long > 12 * SEAL as u64, "premise: a long log, {long} bytes");
    let mut spares = 0;
    let mut wrote = 0;
    for _ in 0..6 {
        for _ in 0..12 {
            wrote = batch(&mut db, 100);
        }
        db.flush().unwrap();
        db.settle().unwrap();
        spares += usize::from(!db.shared.spare_wal.load(AtomicOrdering::Acquire).is_null());
    }
    assert!(spares > 0, "premise: a file kept as the spare");
    let now = logs();
    assert!(
        now.iter().sum::<u64>() <= 4 * SEAL as u64,
        "the log's files: {now:?}"
    );
    db.crash();
    let db = Db::open(&dir, Options::default()).unwrap();
    for i in 0..wrote {
        assert_eq!(values(&db, &key(i)), [value(i)], "key {i}");
    }
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A store fed by runs of ordered ingest alone keeps no name of the runs
/// that have landed, whatever their number: the notes stay within those of
/// the last run closed.
#[test]
fn the_names_of_landed_runs_are_let_go_as_the_next_closes() {
    let dir = scratch("kept-names");
    let mut db = Db::create(&dir, Options::default()).unwrap();
    let mut most = 0;
    for round in 0..40 {
        for i in 0..20 {
            db.append(format!("k{round:04}{i:04}").as_bytes(), b"value");
        }
        db.commit().unwrap();
        assert!(db.direct.is_some(), "premise: round {round} is a run");
        db.flush().unwrap();
        db.settle().unwrap();
        let kept = db.shared.retired_names.lock().unwrap().len();
        assert!(kept > 0, "premise: round {round}'s run is noted");
        most = most.max(kept);
    }
    assert!(most <= 2, "{most} names kept over 40 runs");
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A spare is cut past twice the seal's size and nowhere below, so that
/// batches that carry the log a little past its rotation cut none; and the
/// cut leaves whole pages.
#[test]
fn a_spare_is_cut_past_twice_the_seals_size_and_not_before() {
    let dir = scratch("kept-cut");
    std::fs::create_dir_all(&dir).unwrap();
    let seal = 3 * zselect::PAGE - 100;
    let at = dir.join("spare-00000001");
    for (len, left) in [
        (seal, seal),
        (2 * seal, 2 * seal),
        (2 * seal + 1, 3 * zselect::PAGE),
        (900 * seal, 3 * zselect::PAGE),
    ] {
        std::fs::write(&at, vec![1u8; len as usize]).unwrap();
        maint::hold_spare(&at, seal).unwrap();
        assert_eq!(std::fs::metadata(&at).unwrap().len(), left, "of {len}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A handle's end asks of its kept list alone only while there is nothing
/// else to look at: an operation a census window counts ends its count
/// though the list stands, and the reads after it are back to the one
/// compare. Linux alone: elsewhere no controller runs, and no census
/// (`z_auto_inert`).
#[cfg(target_os = "linux")]
#[test]
fn a_kept_list_keeps_no_end_from_the_census() {
    let dir = scratch("kept-census");
    let mut db = Db::create(&dir, clock_stands(Options::default())).unwrap();
    for i in 0..2_000u32 {
        db.put(format!("k{i:08}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    ends_beside_a_list(&mut db, b"k00000007", false);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A handle that keeps a list looks at nothing as its operations start,
/// under the packed form alone as under the raw one: the list is its end's.
#[test]
fn a_kept_list_is_no_look_at_a_start() {
    let always = [(ZPages::Always, false), (ZPages::Always, true)];
    let off = [(ZPages::Off, false), (ZPages::Off, true)];
    for (zpages, partitions) in always.into_iter().chain(off) {
        let dir = scratch("kept-start");
        let opts = Options {
            zpages,
            ..Options::default()
        };
        let mut db = store_beside(&dir, opts, 1, partitions);
        db.put(b"k000000", b"v");
        db.commit().unwrap();
        let rd = db.reader().unwrap();
        assert_eq!(rd.scan(b"", usize::MAX, |_, _| {}).unwrap(), 1);
        assert_ne!(rd.attn.get() & ATTN_LISTS, 0, "premise: a list");
        assert!(!rd.looks_at_start(), "{zpages:?}");
        drop(rd);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Reads by a handle of the settled `db` that keeps a list, one of them
/// counted by the census: what each end leaves the next to compare with,
/// which is no state where `looks` says that every end has more to look at.
#[cfg(target_os = "linux")]
pub(super) fn ends_beside_a_list(db: &mut Db, sealed: &[u8], looks: bool) {
    first_step(db);
    let steps = db.shared.z.sel_steps.load(AtomicOrdering::Acquire);
    assert_eq!(steps, 1, "premise: the clock stands");
    db.put(b"unsealed", b"v");
    db.commit().unwrap();
    let rd = db.reader().unwrap();
    assert_ne!(rd.attn.get() & ATTN_CENSUS, 0, "premise: counted");
    assert!(rd.scan(b"", usize::MAX, |_, _| {}).unwrap() > 1);
    assert_ne!(rd.attn_open.get() & ATTN_LISTS, 0, "premise: a list");
    let gen = {
        let _op = db.op();
        db.r.state().gen
    };
    let next = if looks { LISTS_LOOK } else { gen };
    assert_eq!(rd.lists_at.get(), next, "after the scan");
    db.shared.zgate.store(zselect::GATE_CENSUS);
    // A read's end, which asks inline: a count's looks whatever it finds.
    assert_eq!(values(&rd, sealed).len(), 1);
    assert_ne!(rd.attn_open.get() & ATTN_OPEN, 0, "premise: a window");
    assert_eq!(rd.zwin.get().hops, [1, 0], "premise: the read counted");
    let counting = rd.attn_open.get() & ATTN_COUNTING;
    assert_eq!(counting, 0, "the count ended with its operation");
    assert_eq!(rd.lists_at.get(), next, "after the count");
    // The writer's own, whose end is the other arm.
    assert_eq!(values(db, sealed).len(), 1);
    assert_eq!(db.r.zwin.get().hops, [1, 0], "premise: counted");
    assert_eq!(db.r.attn_open.get() & ATTN_COUNTING, 0, "the writer's");
    // A cursor's, whose stamps are its pages' alone (`zcensus_lapse`): by
    // either end a read has, one beside it is counted by no window and
    // begins no count, and leaves the cursor's as they were.
    let counted = || rd.zwin.get().hops.iter().sum::<u32>();
    let before = counted();
    let mut c = rd.cursor(b"", usize::MAX);
    c.next_value().unwrap().expect("a value");
    assert_eq!(counted(), before + 1, "premise: the cursor counted");
    assert_eq!(rd.count(sealed).unwrap(), 1);
    let stands = |what: &str| {
        assert_eq!(counted(), before + 1, "{what}");
        assert_eq!(rd.attn_open.get() & ATTN_COUNTING, 0, "{what}");
    };
    stands("after a count");
    assert_eq!(values(&rd, sealed).len(), 1);
    stands("after a read");
    assert!(rd.scan(b"", 2, |_, _| {}).unwrap() > 0);
    stands("after a scan");
    let mut other = rd.cursor(b"", usize::MAX);
    other.next_value().unwrap().expect("a value");
    drop(other);
    stands("after a cursor");
    c.next_value().unwrap().expect("another");
    stands("after its next value");
    drop(c);
    assert_eq!(rd.attn_open.get() & ATTN_COUNTING, 0, "the cursor's end");
    db.shared.zgate.store(zselect::GATE_RAW);
    assert_eq!(rd.count(b"unsealed").unwrap(), 1);
    assert_ne!(rd.attn_open.get() & ATTN_LISTS, 0, "premise: a list");
    assert_eq!(rd.looks_at_start(), looks, "a start under the raw gate");
}

/// A cursor is an operation in progress: a read beside it ends inside it and
/// lets none of the handle's lists go, though the store has moved on, the
/// cursor walks to its end what it began over, and the lists go once it is
/// done. So too where the read is of a later state than the cursor's.
#[test]
fn a_standing_cursor_keeps_the_lists_it_may_walk_by() {
    for partitions in [false, true] {
        lists_stand_under_a_cursor(partitions);
    }
}

fn lists_stand_under_a_cursor(partitions: bool) {
    let dir = scratch(&format!("kept-cursor-{partitions}"));
    let mut db = store_beside(&dir, Options::default(), 3_000, partitions);
    let key = |i: usize| format!("k{i:06}").into_bytes();
    for i in 0..3_000 {
        db.put(&key(i), &key(i));
    }
    db.commit().unwrap();
    let rd = db.reader().unwrap();
    assert_eq!(rd.scan(b"", usize::MAX, |_, _| {}).unwrap(), 3_000);
    let listed = || listed(&rd).is_some();
    assert!(listed(), "premise: a list");

    let mut c = rd.cursor(b"", usize::MAX);
    let mut n = 0;
    while n < 10 {
        let (k, v) = c.next_value().unwrap().expect("a key");
        assert_eq!((k, v), (&key(n)[..], &key(n)[..]));
        n += 1;
    }
    db.flush().unwrap();
    db.put(&key(2_999), b"later");
    db.commit().unwrap();
    assert_eq!(values(&rd, &key(7)), [key(7)]);
    assert!(listed(), "a read inside the cursor leaves the list");
    // And one over a later state, which the handle's caller moved to.
    rd.snapshot();
    assert_eq!(values(&rd, &key(2_999)), [&b"later"[..]], "premise: moved");
    assert!(listed(), "a read inside it over a later state");
    // By a count, whose end is the other one an operation has.
    assert_eq!(rd.count(&key(2_999)).unwrap(), 1);
    assert!(listed(), "a count inside it over a later state");
    while n < 2_990 {
        let (k, v) = c.next_value().unwrap().expect("a key");
        assert_eq!((k, v), (&key(n)[..], &key(n)[..]), "of the cursor's state");
        n += 1;
    }
    // Dropped with keys to come, next after a count.
    assert_eq!(rd.count(&key(2_999)).unwrap(), 1);
    drop(c);
    assert_eq!(values(&rd, &key(2_999)), [&b"later"[..]]);
    assert!(!listed(), "the list of a sealed table");
    drop(rd);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The times the writer's tables were dropped at a later state and not
/// carried to it (`rebase_tables`).
fn refusals(db: &Db) -> u64 {
    let by = db.shared.rebase_refusals.iter();
    by.map(|n| n.load(AtomicOrdering::Relaxed)).sum()
}

/// Whose scans file staged keys into a list of theirs.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Files {
    /// A handle under `Isolation::Dirty`.
    Dirty,
    /// The writer's own, amid a batch.
    Writer,
}

fn listed_keys(r: &Reader) -> usize {
    r.scan(b"", usize::MAX, |_, _| {}).unwrap()
}

/// The entries of the live table that `r`'s scans walk: those its list holds,
/// and the keys beside it that they lay over the blocks.
fn entries_listed(r: &Reader) -> Option<usize> {
    let beside = r.fs().snap_added.borrow().len();
    listed(r).map(|(_, s)| s.covers() + beside)
}

/// What `land` publishes, over a store of `below` keys, `gone` of them
/// deleted, beneath a live run of
/// a hundred committed ones, while five more are staged and filed into a
/// list `files` keeps: no read of a commit is handed one of the five, before
/// the batch is dropped or after, and the one who filed them reads them.
fn staged_keys_stay_with_who_filed_them(
    mut db: Db,
    files: Files,
    (below, gone): (usize, usize),
    key: impl Fn(usize) -> Vec<u8>,
    land: impl FnOnce(&mut Db),
) {
    let what = format!("{files:?}");
    let (first, held) = (below + 100, below - gone + 100);
    let (of_commit, staged) = (held, held + 5);
    let (dirty, latest, snap) = (
        db.reader().unwrap(),
        db.reader().unwrap(),
        db.reader().unwrap(),
    );
    dirty.set_isolation(Isolation::Dirty);
    for i in below..first {
        db.put(&key(i), b"committed");
    }
    db.commit().unwrap();
    let scans = |db: &Db| match files {
        Files::Dirty => listed_keys(&dirty),
        Files::Writer => db.scan(b"", usize::MAX, |_, _| {}).unwrap(),
    };
    assert_eq!(scans(&db), of_commit, "{what}");
    for i in first..first + 5 {
        db.put(&key(i), b"staged");
    }
    assert_eq!(scans(&db), staged, "{what}: its own");
    let filed = |db: &Db| match files {
        Files::Dirty => entries_listed(&dirty),
        Files::Writer => {
            let _op = db.op();
            entries_listed(&db.r)
        }
    };
    assert_eq!(filed(&db), Some(105), "{what}, premise: filed");
    // One the scans merge by is the live table's, which none of the five is
    // in, with the five filed by whoever holds it: a handle's goes at its next
    // look, and its next scan files them again.
    let merges = {
        let _op = db.op();
        dirty.fs().order.borrow().is_some() || db.r.fs().order.borrow().is_some()
    };
    let gen = |db: &Db| {
        let _op = db.op();
        assert!(db.r.mem().ordered, "{what}, premise: a run is live");
        assert_eq!(db.r.mem_len(), 105, "{what}, premise: staged still");
        db.r.state().gen
    };
    let (was, stood, refused) = (gen(&db), db.snapshots_stood(), refusals(&db));
    land(&mut db);
    assert!(gen(&db) > was, "{what}, premise: a landing");
    // The next look of whoever filed them carries the list over.
    match files {
        Files::Dirty => assert_eq!(dirty.count(&key(7)).unwrap(), 1),
        Files::Writer => assert_eq!(scans(&db), staged),
    }
    match (merges, files) {
        (false, Files::Dirty) => {
            assert!(db.snapshots_stood() > stood, "{what}, premise: it stood");
        }
        (false, Files::Writer) => {
            assert_eq!(refusals(&db), refused, "{what}, premise: carried");
        }
        (true, Files::Dirty) => {
            assert_eq!(filed(&db), None, "{what}: let go");
            assert_eq!(scans(&db), staged, "{what}: filed again");
        }
        (true, Files::Writer) => {}
    }
    assert_eq!(filed(&db), Some(105), "{what}, premise: with them");
    {
        let _op = db.op();
        // Of the state itself: an adopter would pass one over.
        let p = db.r.state().snap.load(AtomicOrdering::Acquire);
        // SAFETY: published into the state this operation holds pinned.
        let offered = unsafe { p.as_ref() };
        assert!(
            offered.is_none_or(|s| s.filed == 0),
            "{what}: a list with staged keys is offered"
        );
        let of_table = db.r.mem().order.stands().map(|s| s.covers());
        assert_eq!(of_table, merges.then_some(100), "{what}: the table's");
    }
    snap.snapshot();
    for (name, r) in [("latest", &latest), ("a snapshot", &snap)] {
        assert_eq!(r.count(&key(first + 2)).unwrap(), 0, "{what}, {name}");
        assert_eq!(listed_keys(r), of_commit, "{what}, {name}");
        let mut c = r.cursor(&key(first), usize::MAX);
        assert_eq!(c.next_value().unwrap(), None, "{what}, {name}: a cursor");
    }
    assert_eq!(scans(&db), staged, "{what}: its own after the landing");
    dirty.set_isolation(Isolation::Latest);
    assert_eq!(listed_keys(&dirty), of_commit, "{what}: set back");
    db.rollback().unwrap();
    assert_eq!(listed_keys(&snap), of_commit, "{what}: dropped, a snapshot");
    assert_eq!(listed_keys(&latest), of_commit, "{what}: dropped, latest");
    assert_eq!(scans(&db), of_commit, "{what}: dropped, its own");
}

/// A list of the unsealed keys that holds staged ones is its handle's own
/// when a seal lands under it.
#[test]
fn staged_keys_in_a_list_a_seals_landing_leaves_are_read_by_no_commit() {
    let key = |i: usize| format!("k{i:06}").into_bytes();
    let whose = [Files::Dirty, Files::Writer];
    for (files, partitions) in whose.iter().flat_map(|&f| [(f, false), (f, true)]) {
        let opts = Options {
            memory_budget: Some(table_ends::ROOM),
            ..Options::default()
        };
        let dir = scratch(&format!("kept-filed-{files:?}-{partitions}"));
        let mut db = store_beside(&dir, opts, 3_000, partitions);
        for i in 0..3_000 {
            db.put(&key(i), b"sealed");
        }
        db.commit().unwrap();
        db.hold_seal_landing(true);
        db.seal().unwrap();
        crate::bytes::wait_for("a seal held", || db.seals_at_landing_hold() > 0);
        staged_keys_stay_with_who_filed_them(db, files, (3_000, 0), key, |db| {
            db.hold_seal_landing(false);
            db.settle().unwrap();
            let _op = db.op();
            assert_eq!(db.r.frozen().len(), 0, "premise: the table landed");
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// And when a merge does, which leaves every table, in a store whose scans
/// walk no block of the cache's. `cipher_looks` has the same under a cipher.
#[test]
fn staged_keys_in_a_list_a_merges_landing_leaves_are_read_by_no_commit() {
    let key = |i: usize| format!("k{i:06}").into_bytes();
    let opts = Options {
        scan_block_cache: false,
        ..merged_by_itself()
    };
    let dir = scratch("kept-filed-merge");
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..3_000 {
        db.put(&key(i), b"v");
    }
    db.commit().unwrap();
    staged_keys_beneath_a_merge(db, 3_000, key);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A store of a few small partitions, which two pieces over them merge.
pub(super) fn merged_by_itself() -> Options {
    Options {
        partition_bytes: Some(1 << 20),
        l0_trigger: 2,
        publish_in_background: false,
        zpages: ZPages::Off,
        ..Options::default()
    }
}

/// `staged_keys_stay_with_who_filed_them` for a merge's landing, over `db`
/// of `n` keys, `merged_by_itself`: values put over them are wide and most
/// are deleted, since a scan under a cipher walks no block of the cache's
/// where it may pass more of deleted keys than it reads between two rests.
pub(super) fn staged_keys_beneath_a_merge(mut db: Db, n: usize, key: impl Fn(usize) -> Vec<u8>) {
    for i in 0..n {
        db.put(&key(i), &[b'v'; 2000]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert!(db.levels().0 >= 2, "premise: partitions");
    db.hold_merge_landing(true);
    let landed = |db: &mut Db| {
        db.commit().unwrap();
        db.seal().unwrap();
        crate::bytes::wait_for("the seal's landing", || {
            db.commit().unwrap();
            !db.in_flight().0
        });
    };
    for _ in 0..2 {
        for i in (0..n).step_by(10) {
            db.put(&key(i), b"again");
        }
        landed(&mut db);
    }
    crate::bytes::wait_for("the merge at its landing", || db.merge_waits_at_landing());
    // A piece the merge has no part in, which stands past its landing.
    for i in 10..n - 10 {
        db.delete(&key(i));
    }
    landed(&mut db);
    staged_keys_stay_with_who_filed_them(db, Files::Dirty, (n, n - 20), key, |db| {
        db.hold_merge_landing(false);
        db.with_maint(|m| m.join_compact()).unwrap();
        assert!(db.levels().1 > 0, "premise: the deletes' piece stands");
    });
}

/// A list with keys filed into it is taken by no handle, though the state
/// had one: put there past the publish, which offers none.
#[test]
fn a_published_list_with_keys_filed_is_adopted_by_nobody() {
    let dir = scratch("kept-filed-taken");
    let mut db = store_beside(&dir, Options::default(), 1, true);
    db.put(b"k000000", b"v");
    db.commit().unwrap();
    let rd = db.reader().unwrap();
    rd.set_isolation(Isolation::Dirty);
    assert_eq!(listed_keys(&rd), 1);
    {
        let _op = rd.entered();
        assert!(rd.adopt_snapshot().is_some(), "premise: one is offered");
    }
    db.put(b"k000001", b"staged");
    assert_eq!(listed_keys(&rd), 2);
    let _op = rd.entered();
    let mut filed = listed(&rd).expect("premise: a list").1;
    let list = std::sync::Arc::make_mut(&mut filed);
    list.file(rd.mem(), 1..2).unwrap();
    assert_eq!((list.live_len, list.filed), (1, 1), "premise: filed");
    assert!(!rd.publish_snapshot(&filed), "offered");
    let mine = std::sync::Arc::into_raw(filed) as *mut Snapshot;
    let snap = &rd.state().snap;
    let was = snap.swap(mine, AtomicOrdering::AcqRel);
    assert!(rd.adopt_snapshot().is_none(), "taken");
    let mine = snap.swap(was, AtomicOrdering::AcqRel);
    // SAFETY: made by `into_raw` above, and the state's no more.
    drop(unsafe { std::sync::Arc::from_raw(mine) });
    drop(_op);
    drop(rd);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}
