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
/// frozen tables', the block cache's own budget, the two pools' caps, what a
/// trim lets stand, and the room's reach, which the next reading sets.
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
    Db::limit_moved(&opts, s, u64::MAX);
    assert_eq!(let_stand(), (0, 0), "no more than the stride unbounded");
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
    assert_eq!(held, [1, 2, 4, 8, 16, 32, 64, 0, 128, 0]);
    assert_eq!(budget(&own).budget, LEAVES - (255 << 20));
    // The blocks no form has, until their pages go back.
    let block = || FormBuf::<u8>::with_capacity(256 << 10, own.form_pool());
    drop([block(), block(), block(), block()]);
    assert_eq!(own.by_owner()[7], ("forms' pool", 1 << 20));
    assert_eq!(budget(&own).budget, LEAVES - (256 << 20));
    own.formed().expect("made by the first").release();
    // The replaced forms, those a pin keeps and those the next publish
    // retires.
    own.forms_kept.store(256 * MB, at);
    own.forms_over.store(512 * MB, at);
    assert_eq!(own.by_owner()[9].1, 768 << 20);
    assert_eq!(budget(&own).budget, LEAVES - ((255 + 768) << 20));
    own.forms_kept.store(0, at);
    own.forms_over.store(0, at);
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
    // and no step: what they hold has nothing unseen in it.
    let pool: TablePool = (None, Some(own.tables.clone()), opts.room(1), own.clone());
    let top =
        |own: &StoreBytes| opts.room_top(&pool, 0, 0, Standing::segs(&[]), Platform::Unread(own));
    let others = STATED / 20 + ((254 + 2 + 4 + 122) << 20);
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
    let others = STATED / 20 + ((254 - 2 - 4 - 128) << 20) + 2 * seed;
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
        let d = std::env::temp_dir().join(format!(
            "supdb-next-mem-files-{paged}-{}",
            std::process::id()
        ));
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
    let d = std::env::temp_dir().join(format!("supdb-next-left-{}", std::process::id()));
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

/// The tables' room is what the others leave, less the tables replaced that
/// a pin holds and what the block caches were granted and have not taken;
/// and a store no pin holds a table of reads the room it did.
#[test]
fn a_table_a_pin_holds_and_a_grant_not_taken_are_out_of_the_tables_room() {
    const LIMIT: u64 = 3 << 30;
    let d = std::env::temp_dir().join(format!("supdb-next-pinned-{}", std::process::id()));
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
    let most = |held: u64| (LIMIT - (200 << 20) - held) / 3;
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
                    assert!(!db.room_floor());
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
    let (_, all) = named(&db);
    let unfilled = &db.shared.own().unfilled;
    unfilled.fetch_add(90 << 20, AtomicOrdering::Relaxed);
    let less = all - named(&db).1;
    unfilled.fetch_sub(90 << 20, AtomicOrdering::Relaxed);
    assert_eq!(less, 30 << 20);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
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
    let d = std::env::temp_dir().join(format!("supdb-next-frozen-{}", std::process::id()));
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
