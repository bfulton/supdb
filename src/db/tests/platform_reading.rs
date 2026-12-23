use super::*;

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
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

/// Every quantity a store takes from the memory limit is taken again from
/// one that has moved (`Db::limit_moved`): the kept tables' bytes, the
/// frozen tables', the block cache's own budget, the two pools' caps, and
/// the room's reach, which the next reading sets.
#[test]
fn a_moved_limit_moves_all_that_was_sized_by_it() {
    let d = fresh("limit-moved-all");
    let opts = Options::default();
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
    for limit in [1u64 << 30, 1 << 40, 256 << 20] {
        Db::limit_moved(&opts, s, limit);
        let pool = (limit / 64).min(BLOCK_POOL_BYTES as u64);
        assert_eq!(sized(), [limit / 8, limit / 8, limit / 8, pool, pool]);
        assert_eq!(s.mem_limit.load(AtomicOrdering::Relaxed), limit);
    }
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
    assert_eq!(held, [1, 2, 4, 8, 16, 32, 64, 128]);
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
    let top = |own: &StoreBytes| opts.room_top(&pool, 0, 0, 0, Platform::Unread(own));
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
    let dir = fresh("cache-grant");
    let opts = Options {
        memory_budget: Some(64 << 20),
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
    db.commit().unwrap();
    let own = db.r.shared.own();
    let at = AtomicOrdering::Relaxed;
    let handle = db.reader().unwrap();
    let scans = |db: &Db| {
        for _ in 0..12 {
            for r in [&db.r, &handle] {
                assert_eq!(r.scan(b"", usize::MAX, |_, _| ()).unwrap(), 30_000);
            }
        }
        [own.writers.load(at), own.handles.load(at)]
    };
    let seed = own.cache_seed() as usize;
    // The tables made to hold everything: nothing is left to grant.
    own.tables.fetch_add(64 << 20, at);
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
/// being asked again: with under two steps left (`StoreBytes::cache_seed`) no
/// call reads the room, and with them one does. A reading for a cache moves
/// the live table's top, and leaves the next commit an ask to look.
#[test]
fn a_cache_with_nothing_to_be_granted_asks_for_nothing() {
    let dir = fresh("cache-asks");
    let opts = Options {
        memory_budget: Some(64 << 20),
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.append(b"key", b"value");
    db.commit().unwrap();
    let sh = db.r.shared.clone();
    let (own, at) = (sh.own(), AtomicOrdering::Relaxed);
    let reads = || sh.table_pool.2.as_ref().unwrap().reads.load(at);
    let seed = own.cache_seed();
    let left = || sh.budget(&db.r.opts).unwrap().budget;
    let grant = own.cache_grants[0].load(at);
    // The writer's cache said to hold its grant, and the tables the rest.
    own.writers.fetch_add(grant, at);
    let rest = usize::try_from(left() - seed * 3 / 2).unwrap();
    own.tables.fetch_add(rest, at);
    assert!(left() >= seed && left() < 2 * seed, "the premise");
    let op = db.op();
    let r0 = reads();
    for _ in 0..100 {
        db.r.cache_budget();
    }
    assert_eq!(reads(), r0, "asked for what it cannot have");
    own.tables.fetch_sub(seed as usize, at);
    let charge = &db.mem().charge;
    charge.asked();
    assert!(!charge.full(), "the premise: nothing asked");
    for _ in 0..100 {
        db.r.cache_budget();
    }
    assert_eq!(reads(), r0 + 1, "one reading for a grant");
    assert!(charge.full(), "the commit is to look at its new top");
    drop(op);
    own.writers.fetch_sub(grant, at);
    own.tables.fetch_sub(rest - seed as usize, at);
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
    let top = opts.room_top(&pool, 0, 0, 0, Platform::Read(&read));
    let held = pool.2.as_ref().unwrap().held.load(AtomicOrdering::Relaxed);
    assert_eq!(held, 1170 << 20);
    assert_eq!(Db::room_of(&opts, 0, read.as_ref()), Some(LIMIT - held));
    // And what others hold comes off the first top once, with an eighth of
    // the limit at most for what they may take before the next reading.
    assert_eq!(top as u64, (LIMIT - held - LIMIT / 8) / 3);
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
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        db.put(b"first", b"v");
        db.flush().unwrap();
        db.settle().unwrap();
        let (mut was, mut slots) = (0, 0);
        for i in 0..600_000u64 {
            db.delete(format!("key-{:016}", i * 7919 % 600_000).as_bytes());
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
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert!(ahead > 0, "a seal ahead of a doubling");
}
