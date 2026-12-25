//! The forms' blocks in a store (`FormPool`): held while a pin reaches the
//! form, and the kernel's again once nobody asks for them.
use super::*;

const KEYS: u32 = 4000;

fn key(i: u32) -> Vec<u8> {
    format!("key{i:09}").into_bytes()
}

fn value(i: u32, round: u32) -> Vec<u8> {
    let mut v = format!("{i:08}.{round:08}.").into_bytes();
    v.resize(200, b'a' + (round % 26) as u8);
    v
}

fn write(db: &mut Db, round: u32) {
    for i in (0..KEYS).step_by(2) {
        db.put(&key(i), &value(i, round));
    }
    db.commit().unwrap();
}

fn fixture(name: &str, upkeep: Upkeep, stride: usize) -> (Db, PathBuf) {
    let d = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        upkeep,
        publish_in_background: matches!(upkeep, Upkeep::Background(_)),
        zpages: ZPages::Off,
        scan_cache_bytes: 64 << 20,
        forms_trim_bytes: stride,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for i in 0..KEYS {
        db.put(&key(i), &value(i, 0));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    (db, d)
}

fn round_of(v: &[u8]) -> u32 {
    std::str::from_utf8(&v[9..17]).unwrap().parse().unwrap()
}

/// A scan of a handle's goes on over what stood when it began while the
/// writer replaces every form several times over, frees what no pin holds
/// and builds in the blocks of it: each value the scan reads is whole and
/// of the round it began in.
#[test]
fn a_scans_forms_keep_their_blocks_while_it_reads_them() {
    let (mut db, d) = fixture("form-blocks-pin", Upkeep::Inline, 0);
    let h = db.reader().unwrap();
    for first in [1, 101, 201] {
        let mut round = first;
        // Twice, so that the handle scans forms the writer published.
        for _ in 0..2 {
            write(&mut db, round);
            db.scan(b"", KEYS as usize, |_, _| ()).unwrap();
            db.settle().unwrap();
        }
        h.scan(b"", KEYS as usize, |_, _| ()).unwrap();
        let (began, mut n, mut waited) = (round, 0u32, 0);
        h.scan(b"", KEYS as usize, |k, v| {
            assert_eq!(k, key(n));
            let of = if n % 2 == 0 { began } else { 0 };
            assert_eq!(v, value(n, of), "key {n}");
            n += 1;
            if n % 700 == 0 {
                round += 1;
                write(&mut db, round);
                db.scan(b"", KEYS as usize, |_, v| assert!(round_of(v) <= round))
                    .unwrap();
                db.settle().unwrap();
                waited = waited.max(db.shared.retired_forms.len() + db.shared.retired.len());
            }
        })
        .unwrap();
        assert_eq!(n, KEYS);
        assert!(waited > 0, "premise: something waits for the scan");
    }
    let held = db.shared.own().formed().expect("forms were built").bytes();
    assert!(held.mapped > 0, "premise: of the pool's blocks");
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// What the forms held is the kernel's again soon after they go, in a
/// store nobody then writes or reads: where the handle's going wakes the
/// segment work, and with no trim of the allocator's, at its next looks.
#[test]
fn a_store_at_rest_gives_its_idle_blocks_back() {
    for stride in [256 << 10, 0] {
        let (mut db, d) = fixture("form-blocks-rest", Upkeep::Background(1), stride);
        write(&mut db, 1);
        let h = db.reader().unwrap();
        for _ in 0..3 {
            h.scan(b"", KEYS as usize, |_, _| ()).unwrap();
            db.scan(b"", KEYS as usize, |_, _| ()).unwrap();
        }
        let sh = db.shared.clone();
        let pool = || sh.own().formed().expect("forms were built");
        assert!(pool().bytes().mapped > 0, "premise: of the pool's blocks");
        {
            let _op = db.op();
            db.r.drop_blocks_for(0);
        }
        db.put(b"key", b"v");
        db.commit().unwrap();
        if stride == 0 {
            db.flush().unwrap();
        }
        drop(h);
        crate::bytes::wait_for("the idle blocks given back", || {
            pool().given() > 0 && pool().idle_bytes() == 0
        });
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A look of a store gone quiet gives every idle block back first. A handle's
/// frees come to a stride and take none, nor does a room that fell short,
/// whose reading asks for as many as it is short by.
#[test]
fn a_trim_of_a_quiet_store_takes_the_idle_blocks() {
    let (db, d) = fixture("form-blocks-quiet", Upkeep::Inline, 0);
    let own = db.shared.own();
    for of in [TrimFor::Stride, TrimFor::Room, TrimFor::Quiet] {
        drop(FormBuf::<u8>::with_capacity(64 << 10, own.form_pool()));
        let pool = own.formed().expect("made by the first");
        assert!(pool.idle_bytes() > 0);
        trim_free_memory(&db.shared, usize::MAX, of);
        assert_eq!(pool.idle_bytes() == 0, of == TrimFor::Quiet, "{of:?}");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Blocks of the forms' pool made idle, `bytes` of them in all.
fn idle(own: &StoreBytes, bytes: u64) {
    const EACH: usize = 256 << 10;
    let of = |_| FormBuf::<u8>::with_capacity(EACH, own.form_pool());
    drop((0..bytes / EACH as u64).map(of).collect::<Vec<_>>());
    assert_eq!(own.forms_idle(), bytes, "premise");
}

/// A reading of the memory that leaves less than twice what the pool holds
/// idle asks the trim thread for the idle blocks, and one that leaves as much
/// does not, nor one beside a few.
#[test]
fn a_reading_short_of_room_asks_the_idle_blocks_back() {
    let (db, d) = fixture("form-blocks-asked", Upkeep::Inline, 0);
    let sh = &db.shared;
    let own = sh.own();
    let asked = |room: Option<u64>| {
        match room {
            Some(room) => sh.idle_for_room(room),
            None => drop(sh.budget(&Options {
                memory_budget: Some(IDLE_LEAST),
                ..Options::default()
            })),
        }
        sh.idle_wanted.swap(0, AtomicOrdering::Relaxed)
    };
    idle(own, IDLE_LEAST - (256 << 10));
    assert_eq!((asked(Some(0)), asked(None)), (0, 0), "a few");
    own.formed().expect("made").release();
    idle(own, IDLE_LEAST);
    assert_eq!(asked(Some(2 * IDLE_LEAST)), 0, "room");
    assert_eq!(asked(Some(2 * IDLE_LEAST - 2)), 1, "less than twice");
    assert!(asked(None) > 0, "by the store's own reading");
    // With what is asked for given, and room by as much, a reading asks for
    // no more; and with a byte less it does.
    for (idle, room) in [(64, 0), (64, 40), (64, 127), (17, 3)] {
        let (idle, room) = (idle << 20, room << 20);
        let over = idle_over(idle, room) as u64;
        let fits = |x: u64| idle - x <= (room + x) / 2;
        assert!(fits(over) && !fits(over - 1), "{over} of {idle} for {room}");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The trim thread gives as many of the idle blocks as it is asked for,
/// whatever the stride, and looks at the allocator for no such ask.
#[test]
fn an_ask_for_the_idle_blocks_is_answered_without_a_look() {
    for stride in [1 << 40, 0] {
        let (db, d) = fixture("form-blocks-answer", Upkeep::Inline, stride);
        let sh = db.shared.clone();
        start_trim_thread(&sh, stride, sh.trimmer.lock().unwrap());
        crate::bytes::wait_for("the trim thread", || sh.trim_thread.get().is_some());
        let looks = sh.trim_begun.load(AtomicOrdering::Acquire);
        idle(sh.own(), IDLE_LEAST);
        let given = || sh.own().formed().expect("made").given();
        let before = given();
        sh.idle_for_room(0);
        crate::bytes::wait_for("the idle blocks given", || given() > before);
        // Two thirds, to the end of the last block.
        let two = IDLE_LEAST * 2 / 3;
        crate::bytes::wait_for("the ask answered", || given() - before >= two);
        assert!(given() - before < two + (256 << 10), "{}", given() - before);
        assert_eq!(sh.trim_begun.load(AtomicOrdering::Acquire), looks);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store that is short takes no page for a form beside idle blocks it has:
/// what the pool holds of the kernel's does not grow with how late the trim
/// thread comes, by blocks of another length nor by a buffer longer than any;
/// and with room again the idle blocks are kept.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_short_stores_forms_take_no_page_beside_idle_ones() {
    const MB: usize = 1 << 20;
    let (db, d) = fixture("form-blocks-swap", Upkeep::Inline, 0);
    let sh = db.shared.clone();
    start_trim_thread(&sh, 0, sh.trimmer.lock().unwrap());
    crate::bytes::wait_for("the trim thread", || sh.trim_thread.get().is_some());
    snapshot_ends::hold_frees(&sh, true);
    let pool = sh.own().form_pool().clone();
    let p = pool.as_deref().expect("a pool");
    let before = p.paged_bytes();
    idle(sh.own(), 64 * MB as u64);
    let had = p.paged_bytes();
    assert!(
        had >= before + 64 * MB && p.idle_bytes() >= 64 * MB,
        "premise"
    );
    let long = || FormBuf::<u8>::with_capacity(MB, &pool);
    let short = || FormBuf::<u8>::with_capacity(20 << 10, &pool);
    drop(long());
    assert_eq!(p.idle_bytes(), 64 * MB, "none asked back with room");
    sh.idle_for_room(0);
    // As much given as was taken, and no more than a block ahead.
    let holds = |taken: usize| {
        let (paged, left) = (p.paged_bytes(), p.idle_bytes());
        assert!(paged <= had && paged + MB > had, "{paged} of {had}");
        assert!(
            left <= 64 * MB - taken && left + MB > 64 * MB - taken,
            "{left}"
        );
    };
    let mut out: Vec<_> = (0..16).map(|_| long()).collect();
    holds(16 * MB);
    let n = 16 * MB / (20 << 10);
    out.extend((0..n).map(|_| short()));
    holds(16 * MB + n * (20 << 10));
    sh.idle_for_room(u64::MAX);
    let left = p.idle_bytes();
    out.push(long());
    assert_eq!(p.idle_bytes(), left, "room again");
    snapshot_ends::hold_frees(&sh, false);
    drop((out, pool, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// What one length's idle blocks do not make up the next length's do.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_short_store_gives_of_every_length_it_has() {
    const KB: usize = 1 << 10;
    let own = StoreBytes::default();
    let blocks = |n: usize, size: usize| {
        let of = |_| FormBuf::<u8>::with_capacity(size, own.form_pool());
        drop((0..n).map(of).collect::<Vec<_>>());
    };
    blocks(1, 256 * KB);
    blocks(64, 32 * KB);
    let p = own.formed().expect("made");
    let had = (p.paged_bytes(), p.idle_bytes());
    assert_eq!(had.1, (256 + 64 * 32) * KB, "premise");
    p.set_short(true);
    let _long = FormBuf::<u8>::with_capacity(1024 * KB, own.form_pool());
    assert_eq!(
        (p.paged_bytes(), p.idle_bytes()),
        (had.0, had.1 - 1024 * KB)
    );
}

/// A release gives a class's blocks a part at a time: a taker meanwhile finds
/// one, and the thread that gives them does its other work between.
#[test]
fn a_release_leaves_the_blocks_it_has_not_come_to() {
    let own = StoreBytes::default();
    idle(&own, 16 << 20);
    let p = own.formed().expect("made");
    let (all, mut left) = (p.idle_bytes(), Vec::new());
    assert_eq!(p.release_most(all, || left.push(p.idle_bytes())), all);
    let falls = left.windows(2).all(|w| w[0] - w[1] <= 4 << 20);
    assert!(
        left.len() >= 4 && all - left[0] <= 4 << 20 && falls,
        "{left:?}"
    );
    assert_eq!(left.last(), Some(&0));
}

/// The segment work's loop looks again on its clock while the pool holds an
/// idle block, whether a trim is on or not, and lets the clock go at the
/// look that finds the store as the one before it did and gives them all.
#[test]
fn the_loop_keeps_its_clock_while_a_block_lies_idle() {
    for stride in [32 << 20, 0] {
        let (mut db, d) = fixture("form-blocks-clock", Upkeep::Inline, stride);
        let sh = db.shared.clone();
        let own = sh.own();
        drop(FormBuf::<u8>::with_capacity(64 << 10, own.form_pool()));
        let pool = own.formed().expect("made by the first");
        assert!(pool.idle_bytes() > 0, "premise");
        let MaintHome::Here(m) = &mut db.maint else {
            unreachable!("inline")
        };
        let now = std::time::Instant::now() + 10 * SHORT_LOOK_PERIOD;
        m.trim_stands = None;
        m.trim_ask(now);
        assert!(pool.idle_bytes() > 0, "too few looks to give any");
        assert!(m.trim_clock, "a stride of {stride}");
        m.trim_ask(now + SHORT_LOOK_PERIOD);
        assert_eq!(pool.idle_bytes(), 0);
        assert!(!m.trim_clock, "nothing left to look for");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Whether this is the process that test `name` has to itself, as a test of
/// what the process holds needs; in any other this binary is run again for
/// that test alone.
#[cfg(all(target_os = "linux", target_env = "gnu", not(supdb_emulated)))]
fn alone(name: &str) -> bool {
    const ALONE: &str = "SUPDB_TEST_FORM_BLOCKS_ALONE";
    if std::env::var_os(ALONE).is_some() {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("db::form_blocks::{name}"),
            "--test-threads=1",
            "--nocapture",
        ])
        .env(ALONE, "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && text.contains("1 passed"),
        "{name} in a process of its own: {text}"
    );
    false
}

/// The blocks' pages that come out of a reading of the process are the more
/// of those before it and after, whichever way they went meanwhile.
#[test]
fn a_reading_leaves_out_the_blocks_whose_pages_went_or_came_beside_it() {
    for (before, after) in [(8, 3), (3, 8)] {
        let pages = std::cell::Cell::new(before);
        let read = || {
            pages.set(after);
            Some(20)
        };
        assert_eq!(with_most_of(|| pages.get(), read), Some((20, 8)));
    }
}

/// What the pool gave back is no memory about to be taken, which the room of
/// a cipher's cache is read less (`zfile::unreclaimable_slack`), and a
/// buffer mapped by itself and not written is.
#[cfg(all(target_os = "linux", target_env = "gnu", not(supdb_emulated)))]
#[test]
fn what_the_pool_gave_back_is_no_memory_about_to_come() {
    if !alone("what_the_pool_gave_back_is_no_memory_about_to_come") {
        return;
    }
    const MB: usize = 1 << 20;
    let pool = Some(FormPool::new());
    let before = blocks::coming_bytes();
    let resident = blocks::mapped_resident_bytes();
    let held: Vec<_> = (0..256)
        .map(|_| {
            let mut b = FormBuf::<u8>::with_capacity(256 << 10, &pool);
            b.extend_from_slice(&[1; 256 << 10]);
            b
        })
        .collect();
    assert!(blocks::mapped_resident_bytes() >= resident + 64 * MB);
    drop(held);
    let p = pool.as_deref().unwrap();
    assert_eq!(p.release(), 64 * MB, "premise: given back");
    assert!(blocks::mapped_resident_bytes() < resident + MB);
    assert!(p.bytes().mapped >= 64 * MB, "premise: mapped still");
    assert!(blocks::coming_bytes() < before + MB, "about to come");
    let own = FormBuf::<u8>::with_capacity(8 * MB, &pool);
    assert!(blocks::coming_bytes() >= before + 7 * MB);
    assert_eq!(blocks::forms_paged(0), 8 * MB, "counted whole");
    drop(own);
    drop(FormBuf::<u8>::with_capacity(256 << 10, &pool));
    assert_eq!(blocks::forms_paged(0), 256 << 10, "premise: idle");
    drop(pool);
    assert_eq!(blocks::forms_paged(0), 0, "the pool's went with it");
}

/// What a store's pool counts holds what the kernel has of it through
/// commits, scans, looks and a handle's going, under a cipher as in the
/// clear.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_stores_count_of_its_forms_pages_holds_the_kernels() {
    let clear = [Encryption::default()];
    #[cfg(feature = "cipher")]
    let clear = [
        clear[0].clone(),
        Encryption::Cipher(vault::tests::cipher(11)),
    ];
    for (i, encryption) in clear.into_iter().enumerate() {
        let d = std::env::temp_dir().join(format!("supdb-next-paged-{i}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let opts = Options {
            upkeep: Upkeep::Inline,
            zpages: ZPages::Off,
            scan_cache_bytes: 64 << 20,
            encryption,
            ..Options::default()
        };
        let mut db = Db::create(&d, opts).unwrap();
        write(&mut db, 0);
        db.flush().unwrap();
        db.settle().unwrap();
        let mut most = 0;
        let mut h = Some(db.reader().unwrap());
        for round in 1..9 {
            write(&mut db, round);
            db.scan(b"", KEYS as usize, |_, _| ()).unwrap();
            if let Some(h) = &h {
                h.scan(b"", KEYS as usize, |_, _| ()).unwrap();
            }
            db.settle().unwrap();
            let pool = db.shared.own().formed().expect("forms were built");
            if round == 5 {
                drop(h.take());
            }
            if round % 3 == 0 {
                pool.release();
            }
            let (has, counted) = (pool.resident_bytes(), pool.paged_bytes());
            assert!(counted >= has, "round {round}: {counted} of {has}");
            most = most.max(has);
        }
        assert!(most > 0, "premise: of the pool's blocks");
        drop((h, db));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The readings of the process that a trim and the segment work take leave out
/// the pages of the forms' blocks, whose growth is no taking back of what a
/// trim gave. What is resident is the process's, so the test runs in one of
/// its own.
#[cfg(all(target_os = "linux", target_env = "gnu", not(supdb_emulated)))]
#[test]
fn a_trims_readings_leave_the_forms_blocks_out() {
    const MB: usize = 1 << 20;
    if !alone("a_trims_readings_leave_the_forms_blocks_out") {
        return;
    }
    let (db, d) = fixture("form-blocks-read", Upkeep::Inline, 0);
    let own = db.shared.own();
    let held: Vec<_> = (0..256)
        .map(|_| {
            let mut b = FormBuf::<u8>::with_capacity(256 << 10, own.form_pool());
            b.extend_from_slice(&[1; 256 << 10]);
            b
        })
        .collect();
    trim_free_memory(&db.shared, usize::MAX, TrimFor::Stride);
    let looked = db.shared.trim.lock().unwrap().looked.unwrap().0.anon;
    let seen = db.shared.resident_anon().unwrap();
    let all = heap::resident_anon().unwrap();
    for read in [looked, seen] {
        let out = all - read;
        assert!((48 * MB..80 * MB).contains(&out), "{out} left out of {all}");
    }
    drop((held, db));
    let _ = std::fs::remove_dir_all(&d);
}
