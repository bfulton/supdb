use super::*;

fn fresh(name: &str) -> PathBuf {
    let dir = crate::scratch::path(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The platform's readings an open takes on its own thread.
fn reads_of(f: impl FnOnce() -> Db) -> (Db, usize) {
    let before = zfile::BUDGET_READS.with(|n| n.get());
    let db = f();
    (db, zfile::BUDGET_READS.with(|n| n.get()) - before)
}

/// An open reads the platform's budget once and hands that reading to
/// every part of itself that asks -- the block pool, the frozen tables'
/// and the upkeep's bytes, the scan cache, the first table's room --
/// where it read it once for each; a create the same; with a room and
/// without one. A read once a part was the open's largest cost on a
/// store with nothing to replay (the held log's crash, `recover`).
#[test]
fn an_open_reads_the_platform_once() {
    for room in [true, false] {
        let d = fresh(&format!("platform-once-{room}"));
        let opts = Options {
            seal_room: room,
            ..Options::default()
        };
        let (mut db, created) = reads_of(|| Db::create(&d, opts.clone()).unwrap());
        assert_eq!(created, 1, "a create, room {room}");
        db.put(b"k", b"v");
        db.sync().unwrap();
        drop(db);
        let (db, opened) = reads_of(|| Db::open(&d, opts.clone()).unwrap());
        assert_eq!(opened, 1, "an open, room {room}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A landing in the second after the open reads the platform no more: the
/// open's reading sized the store a moment ago, and the first landing of
/// every short load took it again. One later than that reads it once, and
/// again for each second it lasts.
#[test]
fn a_landing_beside_the_open_reads_no_platform() {
    let d = fresh("landing-beside-open");
    let opts = Options {
        zpages: ZPages::Off,
        publish_in_background: false,
        upkeep: Upkeep::Inline,
        // Short of memory, a freeze and a landing read the platform for the
        // tables' room, which is no reading of the store's limit.
        seal_room: false,
        ..Options::default()
    };
    let opened = std::time::Instant::now();
    let (db, created) = reads_of(|| Db::create(&d, opts).unwrap());
    assert_eq!(created, 1, "a create");
    let landing = |mut db: Db, key: &[u8]| {
        db.put(key, b"v");
        db.commit().unwrap();
        let landed = db.shared.tables_landed.load(AtomicOrdering::Acquire);
        let (db, reads) = reads_of(|| {
            db.flush().unwrap();
            db
        });
        let now = db.shared.tables_landed.load(AtomicOrdering::Acquire);
        assert!(now > landed, "premise: a table landed on this thread");
        (db, reads)
    };
    let (mut db, beside) = landing(db, b"a");
    // None, unless the machine took the second over the open and this.
    assert!(
        beside == 0 || opened.elapsed() >= zselect::S1_PERIOD,
        "{beside} readings at a landing beside the open"
    );
    let MaintHome::Here(m) = &mut db.maint else {
        panic!("premise: inline");
    };
    m.limit_looked = opened.checked_sub(zselect::S1_PERIOD).unwrap();
    let began = std::time::Instant::now();
    let (db, later) = landing(db, b"b");
    let lasted = began.elapsed().as_nanos() / zselect::S1_PERIOD.as_nanos();
    assert!(
        (1..=1 + lasted).contains(&(later as u128)),
        "{later} readings at a landing a second on, which took {lasted} s"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store whose memory limit is moved by this thread alone: the segment
/// work's thread reads the platform once a second and sizes the store by it
/// (`Maint::limit_note`), over whatever limit a test had set.
fn nobody_else_looks() -> Options {
    Options {
        publish_in_background: false,
        upkeep: Upkeep::Inline,
        ..Options::default()
    }
}

/// Every quantity a store takes from the memory limit is taken again from
/// one that has moved (`Db::limit_moved`): the kept tables' bytes, the
/// frozen tables', the block cache's own budget, the two pools' caps, what a
/// trim lets stand, and the room's reach, which the next reading sets.
#[test]
fn a_moved_limit_moves_all_that_was_sized_by_it() {
    let d = fresh("limit-moved-all");
    let opts = nobody_else_looks();
    let db = Db::create(&d, opts.clone()).unwrap();
    let s = &db.shared;
    let sized = || {
        let pool = |p: &Option<std::sync::Arc<blocks::BlockPool>>| p.as_ref().unwrap().cap() as u64;
        [
            s.keep_bytes.load(AtomicOrdering::Relaxed),
            s.frozen_bytes.load(AtomicOrdering::Relaxed),
            s.auto_cache_bytes.load(AtomicOrdering::Relaxed) as u64,
            pool(&s.block_pool),
            pool(&s.piece_pool),
        ]
    };
    let let_stand = || {
        let least = s.trim.lock().unwrap().least as u64;
        (s.trim_most.load(AtomicOrdering::Relaxed) as u64, least)
    };
    for limit in [1u64 << 30, 1 << 40, 256 << 20] {
        Db::limit_moved(&opts, s, limit);
        let pool = (limit / 64).min(BLOCK_POOL_BYTES as u64);
        assert_eq!(sized(), [limit / 8, limit / 8, limit / 8, pool, pool]);
        assert_eq!(s.mem_limit.load(AtomicOrdering::Relaxed), limit);
        assert_eq!(let_stand(), (limit / 16, limit / 64));
    }
    // And what trims let stand by now, under the limit that was.
    let rest = |of: usize| {
        let mut t = s.trim.lock().unwrap();
        std::mem::replace(&mut t.rest, of) as u64
    };
    rest(1 << 30);
    Db::limit_moved(&opts, s, 2 << 30);
    assert_eq!(rest(1 << 30), 128 << 20);
    Db::limit_moved(&opts, s, 1 << 40);
    assert_eq!(rest(1 << 30), 1 << 30, "no more than it was");
    Db::limit_moved(&opts, s, u64::MAX);
    assert_eq!(let_stand(), (0, 0), "no more than the stride unbounded");
    assert_eq!(rest(0), opts.forms_trim_bytes as u64);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The step the room holds back for what the others may take by the next
/// reading goes with memory that comes back by more than it: a neighbour that
/// took much at once and gave it back would hold every top after down for its
/// one jump. Less, or a fall, leaves it.
#[test]
fn the_others_step_goes_with_the_memory_they_give_back() {
    const MB: u64 = 1 << 20;
    let d = fresh("step-back");
    let opts = nobody_else_looks();
    let db = Db::create(&d, opts.clone()).unwrap();
    let step = &db.shared.table_pool.2.as_ref().unwrap().step;
    Db::limit_moved(&opts, &db.shared, 1000 * MB);
    step.store(200 * MB, AtomicOrdering::Relaxed);
    for (limit, holds) in [(700, 200), (900, 200), (1101, 0)] {
        Db::limit_moved(&opts, &db.shared, limit * MB);
        let now = step.load(AtomicOrdering::Relaxed);
        assert_eq!(now, holds * MB, "a limit of {limit} MiB");
    }
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// What a store holds goes back, and not its bounds alone, when a neighbour
/// takes the memory it was sized by: the pools' blocks at the look that reads
/// it, the tables' at the landings that let them go, and the block cache's at
/// its next scan.
#[test]
fn a_neighbour_that_takes_the_memory_is_given_what_the_store_held() {
    const LIMIT: u64 = 256 << 20;
    const LEFT: u64 = 1 << 20;
    let d = fresh("given-back");
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_room(LIMIT, 0, 0);
    let opts = Options {
        zpages: ZPages::Off,
        zpages_inject: Some(inject.clone()),
        seal_bytes: 4 << 20,
        scan_cache_ahead: false,
        upkeep: Upkeep::Inline,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut n = 0u32;
    let mut write = |db: &mut Db, keys: u32| {
        for _ in 0..keys {
            n = n.wrapping_add(2_654_435_761);
            db.append(&n.to_be_bytes(), &[7; 100]);
        }
        db.commit().unwrap();
    };
    let held = |db: &Db| {
        let own: std::collections::HashMap<_, _> = db.shared.own().by_owner().into_iter().collect();
        ["tables", "writer's blocks", "tables' pool", "pieces' pool"].map(|k| own[k])
    };
    let scan = |db: &Db| {
        db.scan(b"", usize::MAX, |_, _| ()).unwrap();
    };
    for _ in 0..3 {
        write(&mut db, 60_000);
        db.flush().unwrap();
    }
    db.settle().unwrap();
    // Over a live table's keys, which is what the cache is built for.
    write(&mut db, 20_000);
    (0..4).for_each(|_| scan(&db));
    let [_, blocks, pool, _] = held(&db);
    assert!(blocks > LEFT, "premise: a cache: {:?}", held(&db));
    assert!(pool > 0, "premise: a pool: {:?}", held(&db));

    // The page cache's own budget, which a cache grows into, with it.
    inject.set_budget(1);
    inject.set_room(LIMIT, LIMIT - LEFT, 0);
    crate::bytes::wait_for("a landing's look at the neighbour", || {
        write(&mut db, 1);
        db.flush().unwrap();
        db.settle().unwrap();
        db.shared.mem_limit.load(AtomicOrdering::Relaxed) <= LEFT
    });
    // Written and scanned as before.
    write(&mut db, 20_000);
    (0..4).for_each(|_| scan(&db));
    let [tables, blocks, pool, pieces] = held(&db);
    assert_eq!((pool, pieces), (0, 0), "the pools");
    assert!(blocks <= LEFT / 8, "the block cache holds {blocks}");
    assert!(tables <= 16 << 20, "one table and its blocks: {tables}");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A block cache's budget may be given as any number: what the caches, the
/// tables and the plaintext leave one another is held at the type's end, not
/// carried past it, and a store under one is written and scanned.
#[test]
fn a_budget_of_every_bit_is_a_budget() {
    let opts = Options {
        scan_cache_bytes: usize::MAX,
        ..Options::default()
    };
    let own = std::sync::Arc::new(StoreBytes::default());
    own.floored(&opts, 0);
    own.memos.store(1, AtomicOrdering::Relaxed);
    assert_eq!(own.lack(), u64::MAX);
    assert_eq!(own.promised(1 << 20), u64::MAX);
    assert_eq!(own.grant(1 << 30, true), u64::MAX);
    #[cfg(feature = "cipher")]
    assert_eq!(
        own.plaintext_room(1 << 30, 0),
        zselect::stated_least(1 << 30)
    );

    let d = fresh("every-bit");
    let mut db = Db::create(&d, opts).unwrap();
    for i in 0..2000u32 {
        db.append(&i.to_be_bytes(), &[7; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(db.scan(b"", usize::MAX, |_, _| ()).unwrap(), 2000);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// Every owner of the store's memory is out of what a caller's statement
/// leaves, by its own bytes, and what an owner takes unasked is left to it
/// by the ones that ask: the tables' room leaves the block caches what they
/// are granted next, a cache that grows leaves the floors and three tables, and the
/// plaintext, which the tables do not wait for past its least, leaves both.
#[test]
fn every_owner_is_out_of_the_memory_stated() {
    const MB: usize = 1 << 20;
    const STATED: u64 = 4000 << 20;
    const LEAVES: u64 = STATED - STATED / 20;
    let own = std::sync::Arc::new(StoreBytes::default());
    let opts = Options {
        memory_budget: Some(STATED),
        seal_room: true,
        ..Options::default()
    };
    let budget = |own: &StoreBytes| own.budget(&opts, zfile::Usage::Left).unwrap();
    assert_eq!(budget(&own).budget, LEAVES, "a store that holds nothing");

    let at = AtomicOrdering::Relaxed;
    own.tables.store(MB, at);
    own.writers.store(2 * MB, at);
    own.handles.store(4 * MB, at);
    own.block_tables.store(8 << 20, at);
    own.plaintext.store(16 << 20, at);
    own.memos.store(128 << 20, at);
    for (place, bytes) in [(0, 32 * MB), (1, 64 * MB)] {
        let pool = blocks::BlockPool::joined(bytes, true);
        own.keeps(place, Some(pool.clone()));
        let src = blocks::Source::new(true, Some(pool));
        let block = src.alloc(bytes, false).unwrap();
        // SAFETY: this source's block of this length, read by nobody.
        unsafe { src.free(block, bytes) };
    }
    let held: Vec<u64> = own.by_owner().iter().map(|(_, n)| n >> 20).collect();
    assert_eq!(held, [1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0]);
    // The replaced forms, those a pin keeps and those the next publish
    // retires.
    own.forms_kept.store(256 * MB, at);
    own.forms_over.store(512 * MB, at);
    assert_eq!(own.by_owner()[8].1, 768 << 20);
    assert_eq!(budget(&own).budget, LEAVES - ((255 + 768) << 20));
    own.forms_kept.store(0, at);
    own.forms_over.store(0, at);
    let ord = OrdHeld::new(&own, 512 * MB);
    assert_eq!(own.by_owner()[10].1, 512 << 20);
    assert_eq!(budget(&own).budget, LEAVES - ((255 + 512) << 20));
    drop(ord);
    assert_eq!(budget(&own).budget, LEAVES - (255 << 20));

    // The caches' floors, ten megabytes each, of which they hold two and
    // four, and the memos' sixteenth, 250 megabytes, of which they hold 128.
    assert_eq!(own.lack(), 0, "no block cache, no floor, and no memo");
    let _ = own.floored(&opts, 10 * MB);
    assert_eq!(own.lack(), (14 + 122) << 20);
    assert_eq!(own.promised(5 * MB), (14 + 122 + 3 * 5 - 1) << 20);
    own.writers.store(11 * MB, at);
    assert_eq!(
        own.lack(),
        (6 + 122) << 20,
        "a cache past its floor lacks none"
    );
    own.writers.store(2 * MB, at);
    let given = Options {
        scan_cache_bytes: 20 * MB,
        ..opts.clone()
    };
    let _ = own.floored(&given, 0);
    assert_eq!(own.lack(), (34 + 122) << 20, "a budget given is the floor");
    let _ = own.floored(&opts, 10 * MB);

    // The tables' room: a third of what the others leave, and what each is
    // about to take: as much again as it holds, or what is left of its part
    // (the writer's cache two megabytes, the handles' four, the memos 122);
    // and for a step the block the live table comes to its top with: what
    // they hold has nothing unseen in it.
    let pool: TablePool = (None, Some(own.tables.clone()), opts.room(1), own.clone());
    let top =
        |own: &StoreBytes| opts.room_top(&pool, 0, 0, Standing::segs(&[]), Platform::Unread(own));
    let others = STATED / 20 + (1 << ARENA_SHIFT) + ((254 + 2 + 4 + 122) << 20);
    assert_eq!(top(&own) as u64, (STATED - others) / 3);
    let grants = || [0, 1].map(|i| own.cache_grants[i].load(at));
    assert_eq!(grants(), [4 * MB, 8 * MB], "what each holds twice");
    // Of owners nothing has filled, a cache's first step and no more.
    for n in [&own.writers, &own.handles] {
        n.store(0, at);
    }
    own.memos.store(0, at);
    assert_eq!(own.lack(), (20 + 250) << 20);
    let seed = 10 * MB as u64 / 16;
    let others = STATED / 20 + (1 << ARENA_SHIFT) + ((254 - 2 - 4 - 128) << 20) + 2 * seed;
    assert_eq!(top(&own) as u64, (STATED - others) / 3);
    assert_eq!(grants(), [seed as usize; 2]);
    // Nothing is granted of what the tables have yet, though they are told;
    // and a budget the caller gave is promised whole.
    let tables = own.tables.swap(LEAVES as usize, at);
    let _ = top(&own);
    assert_eq!(grants(), [0; 2]);
    own.tables.store(tables, at);
    assert_eq!(own.grant(STATED, true), 20 << 20);
    own.writers.store(2 * MB, at);
    own.handles.store(4 * MB, at);
    own.memos.store(128 << 20, at);
    // Of what is nearly gone each takes no more than half of what is left.
    let left = zselect::Budget::stated(STATED, own.total()).budget as usize;
    own.tables.fetch_add(left - 4 * MB, at);
    let _ = top(&own);
    assert_eq!(grants(), [4 * MB, 5 * MB]);
    own.tables.fetch_sub(left - 4 * MB, at);

    // The plaintext past its eighth, five hundred megabytes, is no part of
    // what the tables' room is short by.
    own.plaintext.store(500 << 20, at);
    let least = budget(&own);
    own.plaintext.store(900 << 20, at);
    let more = budget(&own);
    assert_eq!((least.gives, more.gives), (0, 400 << 20));
    assert_eq!(more.anon - least.anon, 400 << 20);
    let before = top(&own);
    own.plaintext.store(500 << 20, at);
    assert_eq!(top(&own), before);

    #[cfg(feature = "cipher")]
    {
        // The others hold 239 megabytes and may take 136 more unasked.
        let room = LEAVES - ((239 + 136) << 20);
        assert_eq!(own.plaintext_room(STATED, 700 << 20), room);
        assert_eq!(own.plaintext.load(at), 700 << 20, "what it said it holds");
        assert_eq!(own.plaintext_room(STATED, 3 << 20), room);
        assert_eq!(own.plaintext.load(at), 500 << 20, "its least is its own");
        own.tables.store(STATED as usize, at);
        assert_eq!(own.plaintext_room(STATED, 0), STATED / 8, "and is left it");
    }
}

/// A cache of a stated memory holds what it was granted and no more while
/// nothing is left for it, whatever its part is, and asks for more itself
/// once there is: no landing reads the room for a store that is only read.
#[test]
fn a_cache_of_a_stated_memory_keeps_to_its_grant_and_asks_for_more() {
    for level in [1, 3] {
        a_cache_keeps_to_its_grant(Upkeep::Background(level));
    }
}

fn a_cache_keeps_to_its_grant(upkeep: Upkeep) {
    let dir = fresh("cache-grant");
    let opts = Options {
        memory_budget: Some(64 << 20),
        upkeep,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let value = [7u8; 1024];
    for i in 0..30_000u32 {
        db.append(&i.to_be_bytes(), &value);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // Values above the segments', which a scan reads through the cache.
    for i in (0..30_000u32).step_by(3) {
        db.append(&i.to_be_bytes(), b"more");
    }
    let shared = db.shared.clone();
    let (own, at) = (shared.own(), AtomicOrdering::Relaxed);
    let seed = own.cache_seed() as usize;
    // The tables made to hold everything: nothing is left to grant, to the
    // pass the commit wakes either, which asks as it builds.
    own.tables.fetch_add(64 << 20, at);
    db.commit().unwrap();
    let handle = db.reader().unwrap();
    let scans = |db: &Db| {
        for _ in 0..12 {
            for r in [&db.r, &handle] {
                assert_eq!(r.scan(b"", usize::MAX, |_, _| ()).unwrap(), 30_000);
            }
        }
        [own.writers.load(at), own.handles.load(at)]
    };
    let grants = || own.cache_grants.each_ref().map(|g| g.load(at));
    assert_eq!(grants(), [seed; 2], "the premise: the first grants alone");
    for held in scans(&db) {
        assert!(held > 0 && held <= 2 * seed, "{held} of a grant of {seed}");
    }
    own.tables.fetch_sub(64 << 20, at);
    for held in scans(&db) {
        assert!(held > 8 * seed, "{held}, no more than was granted first");
    }
    drop(handle);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cache at its grant asks for more only where a grant would take it past
/// being asked again: under so many steps left (`StoreBytes::cache_seed`), two
/// for the writer's and four for the handles', whose part is of what the
/// writer's leaves, no call reads the room, and with them one does. A reading
/// for a cache moves the live table's top, and leaves the next commit an ask
/// to look.
#[test]
fn a_cache_with_nothing_to_be_granted_asks_for_nothing() {
    let dir = fresh("cache-asks");
    let opts = Options {
        memory_budget: Some(256 << 20),
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.append(b"key", b"value");
    db.commit().unwrap();
    let handle = db.reader().unwrap();
    let sh = db.r.shared.clone();
    let (own, at) = (sh.own(), AtomicOrdering::Relaxed);
    let reads = || sh.table_pool.2.as_ref().unwrap().reads.load(at);
    let seed = own.cache_seed() as usize;
    let left = || sh.budget(&db.r.opts).unwrap().budget as usize;
    let charge = || {
        let _op = db.op();
        &db.mem().charge
    };
    for (which, r, steps) in [("the writer's", &db.r, 2), ("the handles'", &handle, 4)] {
        // The cache said to hold its grant, the writer's a quarter of its
        // part, and the tables all but a little less than the steps.
        let grants = [4 * seed, own.cache_grants[1].load(at)];
        own.cache_grants[0].store(grants[0], at);
        own.writers.fetch_add(grants[0], at);
        own.handles.fetch_add(grants[1], at);
        let tables = left() - (steps * seed - seed / 2);
        own.tables.fetch_add(tables, at);
        let ask = |times: u32| {
            let _e = r.entered();
            for _ in 0..times {
                r.cache_budget();
            }
        };
        let r0 = reads();
        ask(100);
        assert_eq!(reads(), r0, "{which}: asked for what it cannot have");
        own.tables.fetch_sub(seed, at);
        charge().asked();
        assert!(!charge().full(), "{which}: the premise: nothing asked");
        ask(100);
        assert_eq!(reads(), r0 + 1, "{which}: one reading for a grant");
        assert!(charge().full(), "{which}: the commit is to look");
        own.writers.fetch_sub(grants[0], at);
        own.handles.fetch_sub(grants[1], at);
        own.tables.fetch_sub(tables - seed, at);
    }
    // From nothing, and with room to spare, a cache that grows a block at a
    // time asks once a half step of its first and not once a block.
    for (which, r, count) in [
        ("the writer's", &db.r, &own.writers),
        ("the handles'", &handle, &own.handles),
    ] {
        own.cache_grants.iter().for_each(|g| g.store(0, at));
        let r0 = reads();
        for _ in 0..32 {
            count.fetch_add(seed / 32, at);
            let _e = r.entered();
            r.cache_budget();
        }
        let grown = reads() - r0;
        assert!((1..=3).contains(&grown), "{which}: {grown} readings a step");
        count.fetch_sub(32 * (seed / 32), at);
    }
    drop(handle);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cipher's cache keeps a quarter of a memory stated where the store's
/// other owners hold all of it, and is counted against them at an eighth.
#[test]
#[cfg(all(target_os = "linux", feature = "cipher"))]
fn a_ciphers_cache_keeps_a_quarter_of_a_stated_memory_the_others_fill() {
    const MEMORY: u64 = 64 << 20;
    let dir = fresh("kept-quarter");
    let opts = Options {
        memory_budget: Some(MEMORY),
        encryption: Encryption::Cipher(vault::tests::cipher(7)),
        ..Options::default()
    };
    let db = Db::create(&dir, opts).unwrap();
    let sh = db.r.shared.clone();
    let at = AtomicOrdering::Relaxed;
    let budget = || sh.pager.as_ref().unwrap().counts().budget;
    let before = budget();
    assert!(before > MEMORY / 4, "the premise, a cache alone: {before}");
    sh.own().handles.fetch_add(MEMORY as usize, at);
    crate::bytes::wait_for("the cache's look at the others", || budget() <= MEMORY / 4);
    assert_eq!(budget(), MEMORY / 4);
    assert_eq!(sh.own().plaintext_room(MEMORY, 0), MEMORY / 8);
    assert_eq!(sh.own().plaintext.load(at), MEMORY / 8, "counted at");
    sh.own().handles.fetch_sub(MEMORY as usize, at);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The pieces a stated memory allows to stand are of the statement, and
/// never of what the caches leave the tables: with the tables' top at nothing
/// and a merge in flight that does not land, the writer goes on past pieces
/// it had been allowed, where it waited for every one of them to be merged.
#[test]
fn a_cache_that_takes_a_stated_room_leaves_the_pieces_their_allowance() {
    pieces_stand_beside_no_top("piece-share", true);
}

/// Nor of a limit read from the platform, whose room others may take whole:
/// the pieces have the least a table is sealed at.
#[test]
fn a_neighbour_that_takes_a_limits_room_leaves_the_pieces_a_tables_least() {
    pieces_stand_beside_no_top("piece-least", false);
}

/// The writer's seals beside a merge held at its landing, with the tables'
/// top at nothing: by the handles' cache in a memory `stated`, by others'
/// bytes under a limit read.
fn pieces_stand_beside_no_top(name: &str, stated: bool) {
    const MEMORY: u64 = 64 << 20;
    let dir = fresh(name);
    let inject = std::sync::Arc::new(ZInject::new());
    if !stated {
        inject.set_room(MEMORY, 0, 0);
    }
    let opts = Options {
        memory_budget: stated.then_some(MEMORY),
        zpages_inject: (!stated).then(|| inject.clone()),
        seal_bytes: 1 << 20,
        seal_max_pct: 0,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let sh = db.r.shared.clone();
    let room = sh.table_pool.2.as_ref().unwrap();
    let mut n = 0u32;
    let mut seal = |db: &mut Db| {
        for _ in 0..1000 {
            n = n.wrapping_add(2_654_435_761);
            db.append(&n.to_be_bytes(), &[7; 100]);
        }
        db.commit().unwrap();
        db.seal().unwrap();
    };
    seal(&mut db);
    db.settle().unwrap();
    db.hold_merge_landing(true);
    let at = AtomicOrdering::Relaxed;
    if stated {
        sh.own().handles.fetch_add(MEMORY as usize, at);
    } else {
        inject.set_room(MEMORY, MEMORY, 0);
    }
    // Nothing reads with the store at rest, and the tables are out of reach
    // of the top it has: the next freeze is to.
    room.reach.store(0, at);
    let landed = sh.seal_counts.publishes.load(at);
    let (done, over) = std::sync::mpsc::channel();
    let go = sh.clone();
    let end = std::thread::spawn(move || {
        // A writer that waits is let go for the test to fail and not hang.
        let late = over.recv_timeout(std::time::Duration::from_secs(20));
        Db::set_hold(&go.merge_hold, MERGE_HOLD_LANDING, false);
        late.is_err()
    });
    let mut in_flight = false;
    for _ in 0..12 {
        seal(&mut db);
        in_flight |= sh.in_merge.load(AtomicOrdering::Acquire) > 0;
    }
    let _ = done.send(());
    assert!(!end.join().unwrap(), "a seal waited for the merges");
    assert!(in_flight, "the premise: a merge in flight");
    assert!(sh.seal_counts.publishes.load(at) > landed);
    assert_eq!(room.top.load(at), 0, "the premise: no room for a table");
    let part = if stated {
        MEMORY / 8
    } else {
        SEAL_CAP_FLOOR as u64
    };
    assert_eq!(room.piece_allow.load(at) as u64, part / room.piece_bytes);
    if stated {
        sh.own().handles.fetch_sub(MEMORY as usize, at);
    }
    db.settle().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a piece takes the merges is every merge's, the later ones' the more,
/// and what a seal owes is that for the pieces it adds, from the seal before
/// and more by as much as the pieces are past the allowance; paid by its time
/// short of the stop, and by the pieces taken wherever they stand.
#[test]
fn a_seal_owes_what_its_pieces_take_the_merges() {
    let room = Room::default();
    assert_eq!(room.piece_ns(), 0, "nothing measured");
    room.merged(100, 1_000_000);
    assert_eq!(room.piece_ns(), 10_000);
    room.merged(1, 1_000_000);
    assert_eq!(room.merged_pieces.load(AtomicOrdering::Relaxed), 51);
    assert_eq!(room.piece_ns(), 1_500_000 / 51);
    room.seal_pieces.store(30, AtomicOrdering::Relaxed);

    let ago = |s| std::time::Instant::now().checked_sub(std::time::Duration::from_secs(s));
    // Sixty seconds' worth, and the more by as much as they are past.
    let owed = |handed, pieces| room.owed(200, pieces, 0, 2_000_000_000, handed);
    let early = owed(ago(65), 230);
    assert_eq!((early.allow, early.stop, early.from), (200, 251, 230));
    assert!(!early.paid(230, 0), "69 seconds are owed, and 65 paid");
    assert!(early.paid(200, 0), "a seal's pieces taken");
    assert!(!early.paid(201, 0), "and one fewer");
    assert!(early.paid(170, 1) && !early.paid(171, 1), "a table to land");
    assert_eq!(room.owed(200, 230, 2, 0, None).from, 290);
    let late = owed(ago(80), 230);
    assert!(late.paid(251, 0) && late.paid(221, 1), "the time paid");
    assert!(!late.paid(252, 0) && !late.paid(222, 1), "past the stop");
    let far = owed(ago(1000), 1000);
    assert!(!far.paid(971, 0) && far.paid(970, 0), "the pieces alone");
    assert!(
        !owed(None, 201).paid(201, 0),
        "from now, with no seal before"
    );

    let floor = std::time::Duration::from_secs(5);
    let park = |o: Option<&PiecesOwed>| PiecesOwed::park(o, floor);
    assert_eq!((park(None), park(Some(&late))), (floor, floor));
    assert_eq!(
        park(Some(&owed(None, 230))),
        floor,
        "no longer than the floor"
    );
    assert!(park(Some(&early)) < floor, "nor past its time");
}

/// Rows of a kilobyte over the whole of the keys, sealed.
fn seal_over_the_keys(db: &mut Db, round: u32) {
    sealed_over_the_keys(db, round).unwrap();
}

fn sealed_over_the_keys(db: &mut Db, round: u32) -> crate::Result<()> {
    for i in 0..1000u32 {
        let k = i.wrapping_mul(2_654_435_761) ^ round;
        db.append(&k.to_be_bytes(), &[7; 1024]);
    }
    db.commit().and_then(|_| db.seal())
}

/// A store whose room leaves its pieces the least they are given, each
/// standing for `room_piece` bytes and taking the merges longer than any
/// wait of a test's.
fn past_its_pieces(name: &str, inject: &std::sync::Arc<ZInject>, more: Options) -> (PathBuf, Db) {
    const LIMIT: u64 = 64 << 20;
    inject.set_room(LIMIT, LIMIT, 0);
    inject.set_room_piece(SEAL_CAP_FLOOR as u64);
    inject.set_piece_ns(u64::MAX - 1);
    let dir = fresh(name);
    let opts = Options {
        zpages_inject: Some(inject.clone()),
        zpages: ZPages::Off,
        seal_max_pct: 0,
        ..more
    };
    let db = Db::create(&dir, opts).unwrap();
    (dir, db)
}

/// A wait for the merges is held to the allowance it began at: one that
/// rises while it waits does not end it with the merge still in flight. And
/// the next seal's time is counted from its end.
#[test]
fn a_wait_for_the_pieces_keeps_the_allowance_it_began_at() {
    let inject = std::sync::Arc::new(ZInject::new());
    let two = Options {
        l0_trigger: 2,
        ..Options::default()
    };
    let (dir, mut db) = past_its_pieces("pieces-once", &inject, two);
    let sh = db.r.shared.clone();
    let room = sh.table_pool.2.as_ref().unwrap();
    let at = AtomicOrdering::Relaxed;
    // The wait's one way out its wake.
    sh.set_wait_floor(std::time::Duration::from_secs(600));
    db.hold_merge_landing(true);
    for round in 0..2 {
        seal_over_the_keys(&mut db, round);
    }
    crate::bytes::wait_for("a merge at its hold, the seals landed", || {
        sh.in_merge.load(at) > 0 && sh.in_seal.load(at) == 0
    });
    let parks = sh.room_wakers.counts().0;
    let let_go = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let release = {
        let (sh, let_go) = (sh.clone(), let_go.clone());
        std::thread::spawn(move || {
            let parked = |n| {
                crate::bytes::wait_for("the writer's look", || {
                    sh.room_wakers.counts().0 > parks + n
                })
            };
            parked(0);
            sh.table_pool
                .2
                .as_ref()
                .unwrap()
                .piece_allow
                .store(1000, at);
            sh.room_wakers.wake();
            parked(1);
            let_go.store(true, at);
            Db::set_hold(&sh.merge_hold, MERGE_HOLD_LANDING, false);
        })
    };
    let before = std::time::Instant::now();
    seal_over_the_keys(&mut db, 2);
    assert!(db.seal_handed.is_some_and(|t| t > before), "from this seal");
    assert!(let_go.load(at), "out with the merge in flight");
    assert_eq!(room.piece_waits.load(at), 1);
    release.join().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Nobody waits for a merge that cannot come: one that fails lets the writer
/// go that waited for it, whatever a piece is taken to take, and its inputs,
/// which no merge reads again, are waited for by no later seal. A failed
/// merge measures nothing.
#[test]
fn a_writer_past_its_pieces_goes_on_from_a_merge_that_failed() {
    let inject = std::sync::Arc::new(ZInject::new());
    let two = Options {
        l0_trigger: 2,
        ..Options::default()
    };
    let (dir, mut db) = past_its_pieces("pieces-failed", &inject, two);
    let sh = db.r.shared.clone();
    let room = sh.table_pool.2.as_ref().unwrap();
    let at = AtomicOrdering::Relaxed;
    db.hold_merge_start(true);
    seal_over_the_keys(&mut db, 0);
    db.settle().unwrap();
    // A block of the first piece's values that no longer reads as written.
    let first = {
        let _op = db.op();
        db.segs()[0].name.clone()
    };
    let mut bytes = std::fs::read(dir.join(&first)).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join(&first))
            .unwrap();
        f.write_all_at(&bytes[middle..=middle], middle as u64)
            .unwrap();
    }
    seal_over_the_keys(&mut db, 1);
    // With no table frozen, the one wait before a freeze is for the pieces.
    crate::bytes::wait_for("a merge in flight, the seals landed", || {
        sh.in_merge.load(at) > 0 && sh.in_seal.load(at) == 0
    });
    let parks = sh.room_wakers.counts().0;
    let release = {
        let sh = sh.clone();
        std::thread::spawn(move || {
            crate::bytes::wait_for("the writer's park", || sh.room_wakers.counts().0 > parks);
            Db::set_hold(&sh.merge_hold, MERGE_HOLD_START, false);
        })
    };
    // The waits' one way out their wake, a plan's that starts nothing too.
    sh.set_wait_floor(std::time::Duration::from_secs(600));
    // A failure is answered to the call that finds it.
    let (done, over) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let told = (2..12).filter(|&round| sealed_over_the_keys(&mut db, round).is_err());
        let told = told.count();
        let _ = done.send((db, told));
    });
    let (db, told) = over
        .recv_timeout(std::time::Duration::from_secs(50))
        .expect("the writer waits for a merge that failed");
    assert!(told > 0, "the premise, a merge failed");
    release.join().unwrap();
    assert_eq!(
        sh.seal_counts.merges.load(at),
        0,
        "the premise, none landed"
    );
    assert_eq!(room.merged_ns.load(at), 0, "a failed merge measured");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store past its pieces' allowance as a settle leaves it: more over its
/// ranges than their trigger, no merge in flight and no plan owed. A merge
/// there takes a range.
fn past_its_pieces_unplanned(name: &str) -> (PathBuf, Db) {
    let inject = std::sync::Arc::new(ZInject::new());
    let more = Options {
        partition_bytes: Some(64 << 10),
        l0_trigger: 2,
        merge_bytes_cap: 1,
        ..Options::default()
    };
    let (dir, mut db) = past_its_pieces(name, &inject, more);
    seal_over_the_keys(&mut db, 0);
    db.flush().unwrap();
    (1..3).for_each(|round| seal_over_the_keys(&mut db, round));
    db.settle().unwrap();
    let (parts, pieces) = db.levels();
    assert!(pieces > parts, "the premise, {pieces} pieces over {parts}");
    let (sh, at) = (&db.r.shared, AtomicOrdering::Relaxed);
    let room = sh.table_pool.2.as_ref().unwrap();
    assert_eq!((sh.in_merge.load(at), sh.in_seal.load(at)), (0, 0));
    // The settle answers before its turn ends, which clears the mark.
    crate::bytes::wait_for("no plan owed", || !room.plan_owed.load(at));
    assert_eq!(room.plan_asks.load(at), 0);
    (dir, db)
}

/// Past the pieces allowed, a merge that is due and that no plan has started
/// is asked for: a settle's landing plans none, and the seal the writer would
/// hand is what the next plan would follow. It waits, asking again at each
/// landing that leaves none in flight, until the merges have taken what its
/// seal adds.
#[test]
fn a_writer_past_its_pieces_asks_for_a_merge_nobody_planned() {
    let (dir, mut db) = past_its_pieces_unplanned("pieces-asked");
    let sh = db.r.shared.clone();
    let room = sh.table_pool.2.as_ref().unwrap();
    let at = AtomicOrdering::Relaxed;
    let before = db.levels().1;
    let waits = room.piece_waits.load(at);

    // The waits' one way out their wake.
    sh.set_wait_floor(std::time::Duration::from_secs(600));
    let (done, over) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        seal_over_the_keys(&mut db, 3);
        let _ = done.send(db);
    });
    let mut db = over
        .recv_timeout(std::time::Duration::from_secs(50))
        .expect("the writer waits for a plan nobody makes");
    assert_eq!(room.piece_waits.load(at), waits + 1, "no wait");
    assert!(room.plan_asks.load(at) > 1, "asked at each landing");
    db.settle().unwrap();
    let stand = db.levels().1;
    assert!(stand <= before, "{stand} stand, {before} before the seal");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// And a plan nobody will make is waited for by nobody: the segment work ends
/// at a panic with the ask still in its queue, and the seal that waits for the
/// answer is told so.
#[test]
fn a_writer_that_asked_for_a_plan_is_answered_by_the_works_panic() {
    let (dir, mut db) = past_its_pieces_unplanned("pieces-asked-panic");
    let sh = db.r.shared.clone();
    let room = sh.table_pool.2.as_ref().unwrap();
    // The panic queued ahead of the ask, and neither taken until the writer
    // waits; its one way out its wake.
    let paused = db.pause_segment_work().expect("a thread of its own");
    assert!(db.panic_segment_work());
    sh.set_wait_floor(std::time::Duration::from_secs(600));
    let parks = sh.room_wakers.counts().0;
    let (done, over) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let sealed = sealed_over_the_keys(&mut db, 3);
        let _ = done.send((db, sealed));
    });
    crate::bytes::wait_for("the writer's wait for its plan", || {
        room.plan_asks.load(AtomicOrdering::Acquire) == 1 && sh.room_wakers.counts().0 > parks
    });
    drop(paused);
    let (mut db, sealed) = over
        .recv_timeout(std::time::Duration::from_secs(50))
        .expect("the writer waits for a plan of a thread that ended");
    let kept = sealed.expect_err("a seal behind a panic of the segment work");
    assert_eq!(kept.kind(), crate::ErrorKind::Kept, "{kept}");
    db.put(b"k", b"v");
    assert!(db.commit().is_err(), "and kept");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A writer that lands its own seals and merges waits for none of them past
/// its pieces' allowance; and the merge it plans there takes the ranges that
/// give back what a seal adds and no more, as many as are due within it.
#[test]
fn past_the_pieces_allowed_a_merge_takes_what_a_seal_adds() {
    let inject = std::sync::Arc::new(ZInject::new());
    let more = Options {
        publish_in_background: false,
        partition_bytes: Some(256 << 10),
        l0_trigger: 3,
        ..Options::default()
    };
    let (dir, mut db) = past_its_pieces("pieces-inline", &inject, more);
    let sh = db.r.shared.clone();
    let room = sh.table_pool.2.as_ref().unwrap();
    let at = AtomicOrdering::Relaxed;
    for round in 0..12 {
        seal_over_the_keys(&mut db, round);
    }
    db.flush().unwrap();
    assert!(sh.seal_counts.merges.load(at) > 0, "the premise, merges");
    assert_eq!(room.piece_waits.load(at), 0, "a wait on itself");
    let parts = db.levels().0;
    assert!(parts >= 8, "the premise, {parts} partitions");

    // Two pieces over every range, a piece under the trigger.
    (12..14).for_each(|round| seal_over_the_keys(&mut db, round));
    db.settle().unwrap();
    assert_eq!(db.levels().1, 2 * parts, "the premise, two over each");
    assert_eq!(room.seal_pieces.load(at), parts, "what a seal adds");
    let mut takes = |allow: usize, adds: usize| {
        room.piece_allow.store(allow, at);
        room.seal_pieces.store(adds, at);
        db.with_maint(|m| Ok(m.cap_due(m.merge_due(2, false).unwrap()).len()))
            .unwrap()
    };
    assert_eq!(takes(2 * parts, 1), parts, "all, at the allowance");
    let past = 2 * parts - 1;
    let (one, two, three) = (takes(past, 1), takes(past, 2), takes(past, 3));
    assert_eq!((one, two, three, takes(past, 5)), (1, 1, 2, 3));
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a store may have is its limit less what others hold of it: the
/// process's other anonymous bytes, the group's shared memory, and nothing
/// of the store's own; a memory stated is the store's whole.
#[test]
fn a_neighbours_memory_is_out_of_what_a_store_is_sized_by() {
    const LIMIT: u64 = 4 << 30;
    let opts = Options::default();
    let read = zselect::Budget {
        shmem: Some(200 << 20),
        ..zselect::Budget::of(LIMIT, 2500 << 20, None)
    };
    let room = |opts: &Options, own| Db::room_of(opts, own, Some(&read)).unwrap();
    assert_eq!(room(&opts, 0), LIMIT - (2700 << 20));
    assert_eq!(room(&opts, 300 << 20), LIMIT - (2400 << 20));
    assert_eq!(room(&opts, LIMIT), LIMIT, "more counted than is resident");
    assert_eq!(Db::room_of(&opts, 0, None), None);
    let sized = Db::sized_by(&opts, Some(&read));
    assert_eq!(
        Db::resolve_auto_cache(&opts, Platform::Read(&sized)) as u64,
        (LIMIT - (2700 << 20)) / 8
    );
    let stated = Options {
        memory_budget: Some(LIMIT),
        ..Options::default()
    };
    assert_eq!(room(&stated, 0), LIMIT);
}

/// A table that fills with no landing beside it reads the room on the way:
/// what a neighbour took since the table was made comes off its top.
#[test]
fn a_neighbour_that_grows_under_a_table_brings_its_top_down() {
    for grows in [false, true] {
        let dir = fresh(&format!("top-on-the-way-{grows}"));
        let inject = std::sync::Arc::new(zfile::ZInject::new());
        inject.set_room(120 << 20, 0, 0);
        let opts = Options {
            zpages: ZPages::Off,
            zpages_inject: Some(inject.clone()),
            seal_bytes: 64 << 20,
            seal_max_pct: 0,
            seal_idle: false,
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        // The room read by a freeze and its landing: a top near forty.
        db.put(b"first", b"v");
        db.flush().unwrap();
        db.settle().unwrap();
        db.put(b"second", b"v");
        db.commit().unwrap();
        let sealed = |db: &Db| {
            db.shared
                .seal_counts
                .room_seals
                .load(AtomicOrdering::Relaxed)
        };
        if grows {
            inject.set_room(120 << 20, 90 << 20, 0);
        }
        for i in (0..20_000u32).rev() {
            db.put(&i.to_be_bytes(), &[7u8; 1024]);
            if i % 100 == 0 {
                db.commit().unwrap();
            }
        }
        assert_eq!(sealed(&db) > 0, grows, "{} seals", sealed(&db));
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A store under a cipher keeps its files in memory: what its writers have
/// announced is out of the memory every asker of the store's budget reads,
/// and the records' place, which is pages the kernel can take back, is
/// granted to none of its caches where a store in the clear has it.
#[cfg(feature = "cipher")]
#[test]
fn a_store_of_memory_files_reads_its_budget_without_them() {
    const STATED: u64 = 4 << 30;
    const FILE: u64 = 300 << 20;
    for paged in [false, true] {
        let d = crate::scratch::path(&format!("mem-files-{paged}"));
        let _ = std::fs::remove_dir_all(&d);
        let opts = Options {
            memory_budget: Some(STATED),
            upkeep: Upkeep::Inline,
            scan_cache_ahead: false,
            zpages: ZPages::Off,
            encryption: if paged {
                Encryption::Cipher(vault::tests::cipher(5))
            } else {
                Encryption::None
            },
            ..Options::default()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for k in 0..3000u32 {
            db.put(&k.to_be_bytes(), &[b'x'; 96]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let read = |db: &Db| db.shared.budget(&opts).unwrap().budget;
        let before = read(&db);
        let tmp = db.dir.join("compact-99.tmp");
        let f = vault::create(&tmp).unwrap();
        vault::expect(&tmp, FILE);
        let gone = before.abs_diff(read(&db));
        let want = if paged { FILE } else { 0 };
        assert!(
            gone.abs_diff(want) < 32 << 20,
            "paged {paged}: {gone} B gone of {want}"
        );
        drop(f);
        vault::remove_file(&tmp).unwrap();
        let op = db.op();
        assert_eq!(db.r.grant_copies(1 << 30, 4096), !paged, "paged {paged}");
        drop(op);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store's own cache budget is an eighth of what the others leave it, at
/// its making and at an open, and not of the limit.
#[test]
fn a_made_and_an_opened_store_size_the_cache_by_what_is_left() {
    let d = crate::scratch::path("left");
    let _ = std::fs::remove_dir_all(&d);
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_room(3 << 30, 2 << 30, 0);
    let opts = Options {
        zpages_inject: Some(inject),
        ..Options::default()
    };
    let own = |db: &Db| db.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
    let db = Db::create(&d, opts.clone()).unwrap();
    assert_eq!(own(&db), 1 << 27, "made");
    drop(db);
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(own(&db), 1 << 27, "opened");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What a block cache was granted and has not filled is no byte held: a
/// table's top is what it is without it, and no step is seen where it comes
/// or goes. What the cache fills of it is both.
#[test]
fn a_grant_not_filled_is_out_of_no_tables_room_and_no_step() {
    const MIB: u64 = 1 << 20;
    const LIMIT: u64 = 3 << 30;
    let d = crate::scratch::path("granted");
    let _ = std::fs::remove_dir_all(&d);
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_room(LIMIT, 900 * MIB, 0);
    let opts = Options {
        zpages_inject: Some(inject.clone()),
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        ..Options::default()
    };
    let db = Db::create(&d, opts.clone()).unwrap();
    let pool = db.shared.table_pool.clone();
    let (room, own) = (pool.2.as_ref().unwrap(), db.shared.own());
    let read = || {
        let platform = Platform::Unread(&pool.3);
        let top = opts.room_top(&pool, 0, 0, Standing::segs(&[]), platform) as u64;
        (top, room.step.load(AtomicOrdering::Relaxed))
    };
    let was = read();
    assert_eq!(was.1, 0, "the premise: no step yet");
    // A caller's handle's grant, and the writer's.
    for of in [&own.handles_unfilled, &own.writer_grown] {
        of.store(1500 * MIB as usize, AtomicOrdering::Relaxed);
        assert_eq!(own.unfilled() as u64, 1500 * MIB, "the premise: granted");
        assert_eq!(read(), was);
        of.store(0, AtomicOrdering::Relaxed);
        assert_eq!(read(), was);
    }
    inject.set_room(LIMIT, 1200 * MIB, 0);
    let filled = read();
    assert_eq!(filled.1, 300 * MIB);
    assert!(filled.0 < was.0);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The tables' room is what the others leave, less the tables replaced that
/// a pin holds; and a store no pin holds a table of reads the room it did.
#[test]
fn a_table_a_pin_holds_is_out_of_the_tables_room() {
    const LIMIT: u64 = 3 << 30;
    let d = crate::scratch::path("pinned");
    let _ = std::fs::remove_dir_all(&d);
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_room(LIMIT, 100 << 20, 0);
    let opts = Options {
        zpages_inject: Some(inject),
        upkeep: Upkeep::Inline,
        scan_cache_ahead: false,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let pool = db.shared.table_pool.clone();
    let top = |standing: Standing<'_>| {
        opts.room_top(&pool, 1 << 30, 0, standing, Platform::Unread(&pool.3)) as u64
    };
    let named = |db: &Db| {
        let _in = db.r.entered();
        let st = db.r.state();
        (top(db.shared.standing(st)), top(Standing::segs(&st.segs)))
    };
    let (now, all) = named(&db);
    assert_eq!(now, all, "no table is a pin's");
    // What the store's tables hold, and of it what the state names.
    let tables = |db: &Db| {
        let _in = db.r.entered();
        let named = db.shared.standing(db.r.state()).tables;
        let counted = pool.1.as_ref().unwrap().load(AtomicOrdering::Relaxed);
        (counted, named.expect("the premise: a caller holds").0)
    };
    let room = pool.2.as_ref().unwrap();
    let most = |held: u64| (LIMIT - zselect::TABLES_KEPT_OUT - (200 << 20) - held) / 3;
    let fill = |db: &mut Db| {
        for k in 0..2000u32 {
            db.put(&k.to_be_bytes(), &[7u8; 512]);
        }
        db.commit().unwrap();
    };
    for snapshot in [false, true] {
        fill(&mut db);
        let a = db.reader().unwrap();
        // A handle inside an operation, and one a snapshot is all of.
        let pin = if snapshot {
            a.set_isolation(Isolation::Snapshot);
            assert!(a.scan(b"", 10, |_, _| {}).unwrap() > 0);
            None
        } else {
            Some(a.entered())
        };
        db.flush().unwrap();
        db.settle().unwrap();
        let (counted, named_too) = tables(&db);
        if !snapshot {
            assert_eq!(counted, named_too, "kept for the upkeep's look");
        }
        // The look past it, which keeps it no more.
        for _ in 0..2 {
            assert!(db.scan(b"", 100, |_, _| {}).unwrap() > 0);
            fill(&mut db);
        }
        db.settle().unwrap();
        let (counted, others) = tables(&db);
        let held = (counted - others) as u64;
        assert!(held > 4 << 20, "the premise: {held} B held");
        let (now, all) = named(&db);
        assert!(
            (all - now).abs_diff(held / 3) <= 1,
            "{all} and {now}, {held} held"
        );
        // And the live table's top as a freeze and its landing leave it.
        room.reach.store(0, AtomicOrdering::Relaxed);
        db.flush().unwrap();
        db.settle().unwrap();
        // So it is by each of the writer's readings alone: a fresh table's,
        // the one before a seal's copy, and a table's on its way to its top.
        for by in 0..4 {
            db.mem_bytes = db.mem_bytes.max(SEAL_CAP_FLOOR);
            let op = db.op();
            let mem = db.state().mem.clone();
            room.reach.store(0, AtomicOrdering::Relaxed);
            let live = &mem.charge;
            if by > 0 {
                live.set_room(usize::MAX - 1, 0);
            }
            let top = match by {
                0 => live.top(),
                1 => db.fresh_table().unwrap().charge.top(),
                2 => {
                    assert!(db.charge_copy(&mem).is_some());
                    live.top()
                }
                _ => {
                    // Past the mark its top set, and short of the top.
                    let more = 1 << 28;
                    live.set_room(1 << 30, 0);
                    live.add(more);
                    let due = db.room_floor();
                    live.sub(more);
                    assert!(!due);
                    live.top()
                }
            };
            assert!(top as u64 <= most(held), "{by}: {top} with {held} held");
            drop(op);
        }
        drop(pin);
        drop(a);
        fill(&mut db);
        db.settle().unwrap();
        let (now, all) = named(&db);
        assert_eq!(now, all, "the pin gone, and its table");
    }
    let of = &db.shared.retired_forms.bytes;
    assert!(std::sync::Arc::ptr_eq(of, &db.shared.own().forms_kept));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The next copy's room is the share of its table a copy has taken at the
/// most, of the live table at the top that leaves it: an early table's large
/// copy holds nothing against the tops of a smaller room, a larger room
/// leaves the larger copy its room, and a second copy standing is the last.
#[test]
fn a_copys_room_follows_the_table_it_is_of() {
    let inject = std::sync::Arc::new(ZInject::new());
    let opts = Options {
        zpages_inject: Some(inject.clone()),
        ..Options::default()
    };
    let own = std::sync::Arc::new(StoreBytes::default());
    let pool: TablePool = (None, Some(own.tables.clone()), opts.room(1), own);
    let kept = pool.2.as_ref().unwrap();
    // The room for the tables and the copies, and the top it gives, a
    // megabyte each side for the parts a share is counted in. The limit is
    // that and what is left out of it: a reserve of a gigabyte, and the most
    // a group's limit leaves out.
    let at = |room: u64| {
        inject.set_room(room + (1 << 30) + zselect::TABLES_KEPT_OUT, 0, 0);
        let standing = Standing::segs(&[]);
        opts.room_top(&pool, 1 << 30, 0, standing, Platform::Unread(&pool.3)) as u64
    };
    let near = |got: u64, want: u64, what: &str| {
        assert!(got.abs_diff(want) < 1 << 20, "{what}: {got} and {want}");
    };
    near(at(900 << 20), 300 << 20, "no copy yet");
    let copy = |table: usize, bytes: usize| {
        let charge = std::sync::Arc::new(blocks::Charge::new(&Default::default()));
        charge.add(table);
        CopyCharge::new(&charge, kept, bytes)
    };
    // Half of a table of 400 MiB, freed; and a quarter of a small one.
    drop(copy(400 << 20, 200 << 20));
    for room in [70u64 << 20, 700 << 20, 7 << 30, 70 << 20] {
        near(at(room), room * 2 / 7, "half of a table");
    }
    drop(copy(8 << 20, 2 << 20));
    near(at(700 << 20), 200 << 20, "the largest share");
    // One standing is out of the room, and the next to come beside it.
    let one = copy(100 << 20, 50 << 20);
    near(at(750 << 20), 200 << 20, "one standing");
    let two = copy(100 << 20, 50 << 20);
    near(at(700 << 20), 200 << 20, "two standing");
    drop((one, two));
}

/// A table that comes to its top under a memory stated has the room read
/// again before it is sealed: the top was read while a table a landing
/// replaced stood for a scan, which has let go of it since. One under the
/// platform's reading is sealed at the top it has, with no file read.
#[test]
fn a_table_at_its_top_is_read_the_room_again_where_the_memory_is_stated() {
    for stated in [true, false] {
        let d = fresh(&format!("attop-{stated}"));
        let inject = std::sync::Arc::new(ZInject::new());
        if !stated {
            inject.set_room(1 << 30, 0, 0);
        }
        let opts = Options {
            zpages_inject: Some(inject),
            memory_budget: stated.then_some(1 << 30),
            upkeep: Upkeep::Inline,
            scan_cache_ahead: false,
            ..Options::default()
        };
        let mut db = Db::create(&d, opts).unwrap();
        db.put(b"key", b"value");
        db.commit().unwrap();
        db.mem_bytes = SEAL_CAP_FLOOR;
        let op = db.op();
        let live = db.state().mem.charge.clone();
        // The top the pinned table left, which the table has come to.
        live.set_room(live.bytes(), 0);
        assert!(live.spent(), "the premise");
        let reads = || {
            let room = db.shared.table_pool.2.as_ref().unwrap();
            room.reads.load(AtomicOrdering::Relaxed)
        };
        let before = reads();
        assert_eq!(db.room_floor(), !stated, "stated {stated}: sealed");
        assert_eq!(reads() - before, u64::from(stated), "stated {stated}");
        if stated {
            // And one at the top the room gives it now is sealed.
            let more = live.left();
            live.add(more);
            assert!(db.room_floor(), "at the top the room gives");
            live.sub(more);
        }
        drop(op);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A state names each of its tables once, one in two of its lists with it.
#[test]
fn a_replaced_tables_copy_is_left_out_once() {
    let standing = |tables| Standing { segs: &[], tables };
    assert_eq!(standing(None).replaced(900, 50), (0, 50));
    assert_eq!(standing(Some((900, 50))).replaced(900, 50), (0, 50));
    // Of 600 replaced bytes 40 are a copy's, and no part of the copies.
    assert_eq!(standing(Some((300, 10))).replaced(900, 50), (600, 10));
    // Counts read while a table comes or goes.
    assert_eq!(standing(Some((901, 60))).replaced(900, 50), (0, 50));
}

/// A frozen table a seal still has is one of the store's own and no pin's,
/// where no look of the upkeep's keeps it too.
#[test]
fn a_frozen_table_is_no_pins() {
    let d = crate::scratch::path("frozen");
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        freeze_settles: true,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for k in 0..2000u32 {
        db.put(&k.to_be_bytes(), &[7u8; 512]);
    }
    db.commit().unwrap();
    let a = db.reader().unwrap();
    let pin = a.entered();
    db.hold_seal_landing(true);
    let sealed = db.seal();
    let op = db.op();
    let st = db.r.state();
    let kept = (st.frozen.len(), st.replaced().len());
    let named = db.shared.standing(st).tables;
    let counted = db.shared.own().tables.load(AtomicOrdering::Relaxed);
    let frozen_bytes: usize = st.frozen.iter().map(|t| t.charge.bytes()).sum();
    db.hold_seal_landing(false);
    drop(op);
    drop(pin);
    drop(a);
    sealed.unwrap();
    db.settle().unwrap();
    assert_eq!(kept, (1, 0), "the premise: frozen, and in no look's list");
    assert!(frozen_bytes > 1 << 20, "{frozen_bytes}");
    assert_eq!(named.map(|t| t.0), Some(counted));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The store's room (`Db::room_of`) and its tables' (`Options::room_top`)
/// are one: over one reading, what the first leaves is the limit less what
/// the second counts held, the kernel's own memory in both.
#[test]
fn the_stores_room_and_its_tables_are_of_one_reading() {
    const LIMIT: u64 = 4 << 30;
    let opts = Options::default();
    let own = std::sync::Arc::new(StoreBytes::default());
    let read = Some(
        zselect::Budget::of(LIMIT, 900 << 20, None)
            .with_shmem(Some(200 << 20))
            .with_cache(Some(500 << 20))
            .with_usage(Some(1470 << 20)),
    );
    assert_eq!(
        read.as_ref().and_then(|b| b.kernel),
        Some(70 << 20),
        "the premise"
    );
    let pool: TablePool = (None, Some(own.tables.clone()), opts.room(1), own.clone());
    let top = opts.room_top(&pool, 0, 0, Standing::segs(&[]), Platform::Read(&read));
    let held = pool.2.as_ref().unwrap().held.load(AtomicOrdering::Relaxed);
    assert_eq!(held, 1170 << 20);
    assert_eq!(Db::room_of(&opts, 0, read.as_ref()), Some(LIMIT - held));
    // And what others hold comes off the first top once, with an eighth of
    // the limit at most for what they may take before the next reading.
    assert_eq!(top as u64, (LIMIT - held - LIMIT / 8) / 3);
}

/// Under a group's limit of 512 MiB the tables' room leaves an eighth of it out
/// (`zselect::tables_limit`), and the store's own room does not; of the
/// machine's memory, which no kill waits at, and of a stated one neither
/// leaves anything.
#[test]
fn the_tables_room_leaves_an_eighth_of_a_groups_limit() {
    const LIMIT: u64 = 512 << 20;
    let top = |opts: &Options, b: zselect::Budget| {
        let own = std::sync::Arc::new(StoreBytes::default());
        let pool: TablePool = (None, Some(own.tables.clone()), opts.room(1), own);
        let read = Some(b);
        let top = opts.room_top(&pool, 0, 0, Standing::segs(&[]), Platform::Read(&read));
        (top as u64, Db::room_of(opts, 0, read.as_ref()))
    };
    let of = |b: zselect::Budget| {
        b.with_shmem(Some(0))
            .with_cache(Some(0))
            .with_usage(Some(150 << 20))
    };
    let machine = of(zselect::Budget::of(LIMIT, 150 << 20, None));
    assert!(!machine.grouped, "the premise");
    let group = zselect::Budget {
        grouped: true,
        ..machine
    };
    let opts = Options::default();
    let left = LIMIT - (150 << 20);
    // No step is measured, and a store holding this much keeps back an
    // eighth of the limit it reads.
    let (kept, limit) = (LIMIT / 8, LIMIT - LIMIT / 8);
    assert_eq!(top(&opts, machine), ((left - kept) / 3, Some(left)));
    assert_eq!(
        top(&opts, group),
        ((limit - (150 << 20) - limit / 8) / 3, Some(left))
    );
    let stated = zselect::Budget::stated(LIMIT, 150 << 20);
    assert!(!stated.grouped, "a statement is no group's limit");
}

/// What a group's limit leaves out of the tables' room stops at 64 MiB: a
/// store beside a program that holds most of a large limit keeps a room of
/// several tables, where an eighth of that limit would leave it none.
#[test]
fn a_large_groups_limit_leaves_a_store_beside_a_large_program_its_tables() {
    let opts = Options::default();
    let top = |grouped: bool| {
        let own = std::sync::Arc::new(StoreBytes::default());
        let pool: TablePool = (None, Some(own.tables.clone()), opts.room(1), own);
        let b = zselect::Budget::of(8 << 30, 6349 << 20, None)
            .with_shmem(Some(0))
            .with_cache(Some(0))
            .with_usage(Some(6349 << 20));
        let read = Some(zselect::Budget { grouped, ..b });
        opts.room_top(&pool, 0, 0, Standing::segs(&[]), Platform::Read(&read)) as u64
    };
    let (group, machine) = (top(true), top(false));
    // The room keeps back an eighth of the limit it reads, so of the 64 MiB
    // seven eighths come out of it, over three tables, each top rounded down.
    assert!((machine - group).abs_diff((56 << 20) / 3) <= 1);
    assert!(group > 128 << 20, "a top of {group} bytes");
}

/// A table marked under one limit reads the room no more once the limit is
/// gone: its top goes with its mark, and a commit is a commit again.
#[test]
fn a_limit_that_goes_away_takes_the_tables_mark_with_it() {
    let dir = fresh("limit-gone");
    let inject = std::sync::Arc::new(zfile::ZInject::new());
    inject.set_room(120 << 20, 0, 0);
    let opts = Options {
        zpages: ZPages::Off,
        zpages_inject: Some(inject.clone()),
        seal_bytes: 64 << 20,
        seal_max_pct: 0,
        seal_idle: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.put(b"first", b"v");
    db.flush().unwrap();
    db.settle().unwrap();
    let look = |db: &Db| {
        let _op = db.op();
        (db.mem().charge.top(), db.mem().charge.full())
    };
    assert!(look(&db).0 < usize::MAX, "a top to lose");
    let mut n = 0u32;
    let mut fill = |db: &mut Db, commits: u32| {
        for _ in 0..commits * 100 {
            n += 1;
            db.put(&n.to_be_bytes(), &[7u8; 1024]);
            if n.is_multiple_of(100) {
                db.commit().unwrap();
            }
        }
    };
    // Past the floor under the limit, with the mark still ahead.
    fill(&mut db, 20);
    inject.set_room_unread();
    // Twelve megabytes on, past the mark the limit left.
    fill(&mut db, 120);
    // No limit, no top; and no reading asked for at a commit.
    assert_eq!(look(&db), (usize::MAX, false));
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The readings of the room a table asks for on its way to its top are
/// eight at most, one an eighth of it: a reading is the platform's files.
#[test]
fn a_table_reads_the_room_eight_times_at_most() {
    let dir = fresh("readings-a-table");
    let inject = std::sync::Arc::new(zfile::ZInject::new());
    inject.set_room(300 << 20, 0, 0);
    let opts = Options {
        zpages: ZPages::Off,
        zpages_inject: Some(inject.clone()),
        seal_bytes: 256 << 20,
        seal_max_pct: 0,
        seal_idle: false,
        // Four thousand commits, whose syncs are no part of the count.
        sync: SyncPolicy::EveryN(u32::MAX),
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.put(b"first", b"v");
    db.flush().unwrap();
    db.settle().unwrap();
    let reads = |db: &Db| {
        let room = db.shared.table_pool.2.as_ref().unwrap();
        room.reads.load(AtomicOrdering::Relaxed)
    };
    let seals = |db: &Db| {
        let c = &db.shared.seal_counts;
        c.room_seals.load(AtomicOrdering::Relaxed)
    };
    let (r0, mut n) = (reads(&db), 0u32);
    while seals(&db) == 0 {
        assert!(n < 400_000, "the room seals the table");
        n += 1;
        db.put(&n.to_be_bytes(), &[7u8; 1024]);
        if n % 20 == 0 {
            db.commit().unwrap();
        }
    }
    // The freeze and its table read beside them.
    let r = reads(&db) - r0;
    assert!((4..=10).contains(&r), "{r} readings a table of {n} puts");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Deletes alone, whose records are a third of what they cost a table,
/// under a small room: the table's own bytes, its index's with them, pass
/// its top by a block at the most at every write, the index's doubling
/// among them, and it is sealed ahead of a doubling that has no room.
#[test]
fn a_table_of_deletes_seals_ahead_of_the_doubling_it_has_no_room_for() {
    let keys: Vec<[u8; 20]> = (0..600_000u64)
        .map(|i| {
            let key = format!("key-{:016}", i * 7919 % 600_000);
            key.into_bytes().try_into().unwrap()
        })
        .collect();
    let mut ahead = 0;
    for room in (130u64..=250).step_by(10) {
        let dir = fresh(&format!("deletes-{room}"));
        let inject = std::sync::Arc::new(zfile::ZInject::new());
        inject.set_room(room << 20, 50 << 20, 5 << 20);
        let opts = Options {
            zpages: ZPages::Off,
            zpages_inject: Some(inject.clone()),
            seal_bytes: 64 << 20,
            seal_max_pct: 0,
            seal_idle: false,
            sync: SyncPolicy::EveryN(u32::MAX),
            l0_trigger: 1 << 20,
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        db.put(b"first", b"v");
        db.flush().unwrap();
        db.settle().unwrap();
        let (mut was, mut slots) = (0, 0);
        for (i, key) in keys.iter().enumerate() {
            db.delete(key);
            if i % 50 != 49 {
                continue;
            }
            let (len, now, bytes, top) = {
                let _op = db.op();
                let mem = db.mem();
                let slots = mem.index().map_or(0, |x| x.slots.len());
                (mem.len(), slots, mem.charge.bytes(), mem.charge.top())
            };
            // At a doubling the old index stood beside the new one.
            let old = if now > slots && len > was {
                slots * 8
            } else {
                0
            };
            assert!(
                bytes + old <= top + (1 << ARENA_SHIFT),
                "room {room}: {bytes} and {old} over {top} at {len} deletes"
            );
            // Sealed since the last look, short of the index's half load.
            ahead += (len < was && was * 2 < slots && was * 16 >= slots * 7) as u32;
            (was, slots) = (len, now);
            if i % 500 == 499 {
                db.commit().unwrap();
            }
        }
        db.crash();
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert!(ahead > 0, "a seal ahead of a doubling");
}

/// What stands past the tables a state names is a landed table by its bytes
/// past the copies: one smaller than the copy of a table named is one, and a
/// copy that outlived its table is none.
#[test]
fn a_landed_table_is_told_from_the_copies_standing() {
    let dir = fresh("landed-or-copied");
    let db = Db::create(&dir, Options::default()).unwrap();
    let (own, at) = (db.shared.own(), AtomicOrdering::Relaxed);
    let room = db.shared.table_pool.2.clone().unwrap();
    let stands = || {
        let _e = db.entered();
        db.shared.landed_table_stands(db.state())
    };
    let live = {
        let _e = db.entered();
        db.state().mem.charge.clone()
    };
    assert!(!stands(), "the live table alone");
    live.add_copy(8 << 20);
    room.copies.fetch_add(8 << 20, at);
    assert!(!stands(), "with its copy");
    own.tables.fetch_add(4 << 20, at);
    assert!(stands(), "a landed one, smaller than that copy");
    room.copies.fetch_add(4 << 20, at);
    assert!(!stands(), "and a copy of its size");
    room.copies.fetch_sub(12 << 20, at);
    own.tables.fetch_sub(4 << 20, at);
    live.sub_copy(8 << 20);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A table is frozen, under a memory stated that holds no third one, once the
/// one a landing replaced is gone: waited for while a thread of the store's
/// holds it and no longer than `LET_GO_MOST`, and not where a caller does, where
/// the memory holds a third, where no landed table stands, or where what stands
/// of one is its seal's copy, kept by the writer's own scan.
#[test]
fn a_freeze_waits_for_a_landed_table_the_memory_does_not_hold_beside_it() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Held {
        UntilWaitedFor,
        Throughout,
        ByACaller,
        WithRoom,
        Nothing,
        ItsCopy,
    }
    for (held, stated) in [
        (Held::UntilWaitedFor, 28 << 20),
        (Held::Throughout, 28 << 20),
        (Held::ByACaller, 28 << 20),
        (Held::WithRoom, 256 << 20),
        (Held::Nothing, 16 << 20),
        (Held::ItsCopy, 16 << 20),
    ] {
        let dir = fresh(&format!("let-go-{held:?}"));
        let opts = Options {
            memory_budget: Some(stated),
            seal_bytes: 4 << 20,
            seal_room: true,
            scan_block_cache: false,
            sync: SyncPolicy::EveryN(u32::MAX),
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        let mut i = 0u64;
        let mut commit = |db: &mut Db| {
            for _ in 0..64 {
                i += 1;
                db.append(&i.to_be_bytes(), &[7u8; 1000]);
            }
            db.commit().unwrap();
        };
        let lives = |db: &Db| {
            let _e = db.entered();
            db.state().lives
        };
        commit(&mut db);
        let shared = db.shared.clone();
        let waits = || {
            let c = &shared.seal_counts;
            c.frozen_byte_waits.load(AtomicOrdering::Relaxed)
        };
        let reader = match held {
            Held::ByACaller => db.reader().unwrap(),
            _ => db.maint_reader().unwrap(),
        };
        let [pinned, over] = [(); 2].map(|_| std::sync::atomic::AtomicBool::new(false));
        let up = |b: &std::sync::atomic::AtomicBool| b.load(AtomicOrdering::Acquire);
        std::thread::scope(|s| {
            let (pinned, over, waits) = (&pinned, &over, &waits);
            s.spawn(move || {
                // The first table's, taken before its seal.
                let pin = (!matches!(held, Held::Nothing | Held::ItsCopy)).then(|| reader.enter());
                pinned.store(true, AtomicOrdering::Release);
                crate::bytes::wait_for("the freeze's wait, or the end", || {
                    up(over) || held == Held::UntilWaitedFor && waits() > 0
                });
                drop(pin);
            });
            crate::bytes::wait_for("the pin", || up(pinned));
            let first = lives(&db);
            let scan = |db: &Db| db.scan(b"", 5, |_: &[u8], _: &[u8]| {}).unwrap();
            if held == Held::ItsCopy {
                scan(&db);
                db.hold_seal_landing(true);
            }
            while lives(&db) == first {
                commit(&mut db);
            }
            if held == Held::ItsCopy {
                crate::bytes::wait_for("the seal's copy", || db.seal_snapshots() > 0);
                scan(&db);
                db.hold_seal_landing(false);
            }
            assert_eq!(waits(), 0, "{held:?}: nothing has landed");
            if held == Held::Nothing {
                over.store(true, AtomicOrdering::Release);
                return;
            }
            // Without what the pin holds, a handle of the engine's own.
            db.settle_work().unwrap();
            let tables = shared.own().tables.load(AtomicOrdering::Relaxed);
            let named = {
                let _e = db.entered();
                Shared::named(db.state()).0
            };
            assert!(tables > named, "{held:?}: the first table stands, landed");
            let room = shared.table_pool.2.as_ref().unwrap();
            let copies = room.copies.load(AtomicOrdering::Relaxed);
            if held == Held::ItsCopy {
                assert_eq!(tables - named, copies, "its copy, and nothing else of it");
            }
            let mut short = false;
            while lives(&db) == first + 1 {
                let table = {
                    let _e = db.entered();
                    db.state().mem.charge.bytes()
                };
                let next = (table + 2 * db.mem_bytes) as u64;
                short = shared.own().total() + next > stated;
                commit(&mut db);
            }
            assert_eq!(
                short,
                held != Held::WithRoom,
                "{held:?}: no room for a third"
            );
            commit(&mut db);
            let total = shared.own().total();
            match held {
                Held::UntilWaitedFor => {
                    assert_eq!(waits(), 1);
                    assert!(total <= stated, "{total} under {stated}");
                }
                Held::Throughout => {
                    assert_eq!(waits(), 1);
                    let c = &shared.seal_counts;
                    let ns = c.frozen_byte_wait_ns.load(AtomicOrdering::Relaxed);
                    assert!(u128::from(ns) >= LET_GO_MOST.as_nanos());
                    assert!(total > stated, "three tables stand: {total}");
                }
                _ => assert_eq!(waits(), 0, "{held:?}"),
            }
            over.store(true, AtomicOrdering::Release);
        });
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A freeze waits for nothing of an ordered run that has landed, which its
/// writer notes for the next sync (`Db::loose_runs`) and holds no table by:
/// under a memory stated that holds no such table beside the live one's copy
/// and the next.
#[test]
fn a_freeze_waits_for_nothing_of_a_landed_run_noted_for_the_next_sync() {
    let stated = 16 << 20;
    for sync in [SyncPolicy::Explicit, SyncPolicy::Unlogged] {
        let dir = fresh("let-go-loose");
        let opts = Options {
            memory_budget: Some(stated),
            seal_bytes: 4 << 20,
            sync,
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        let mut keys = 0;
        let run = super::streaming_writes::landed_loose_run(&mut db, &mut keys) as u64;
        let lives = |db: &Db| {
            let _e = db.entered();
            db.state().lives
        };
        let (first, mut at, mut short) = (lives(&db), 1u64, false);
        while lives(&db) == first {
            for _ in 0..500 {
                at = at.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                db.put(&((at >> 33) % keys).to_be_bytes(), &[1; 100]);
            }
            let table = {
                let _e = db.entered();
                db.state().mem.charge.bytes()
            };
            let next = (table + 2 * db.mem_bytes) as u64;
            short = db.shared.own().total() + next + run > stated;
            db.commit().unwrap();
        }
        assert!(
            short,
            "{sync:?}: premise: no room for the run's beside them"
        );
        assert!(!db.loose_runs.is_empty(), "{sync:?}: premise: noted still");
        let waits = &db.shared.seal_counts.frozen_byte_waits;
        assert_eq!(waits.load(AtomicOrdering::Relaxed), 0, "{sync:?}");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
