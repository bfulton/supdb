//! Temporary: readers that stand beside a writer at full speed, every value
//! read held to what one state of the store may hold.
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};

use supdb::{Atomicity, Db, Encryption, Isolation, Options, Reader, StoreCipher, SyncPolicy, ZPages};

mod common;
use common::{kv, scratch, vf, Gcm};

const KEYS: u32 = 6000;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn len_of(id: u64, k: u32) -> usize {
    12 + 40 + (id.wrapping_mul(31).wrapping_add(u64::from(k) * 7) % 160) as usize
}

fn val(id: u64, k: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(len_of(id, k));
    v.extend(id.to_le_bytes());
    v.extend(k.to_le_bytes());
    v.resize(len_of(id, k), (id as u8) ^ (k as u8) ^ 0x5a);
    v
}

fn key_of(k: &[u8]) -> u32 {
    u32::from_be_bytes(k.try_into().expect("a key of four bytes"))
}

fn id_of(k: u32, v: &[u8]) -> u64 {
    assert!(v.len() >= 12, "key {k}: {} bytes", v.len());
    let id = u64::from_le_bytes(v[..8].try_into().unwrap());
    let of = u32::from_le_bytes(v[8..12].try_into().unwrap());
    assert_eq!(of, k, "another key's value under {k}, of {id}");
    assert_eq!(v.len(), len_of(id, k), "key {k} of {id}");
    let b = (id as u8) ^ (k as u8) ^ 0x5a;
    assert!(v[12..].iter().all(|x| *x == b), "key {k} of {id}: bytes");
    id
}

fn env(name: &str, d: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}

fn opts() -> Options {
    Options {
        seal_bytes: 96 << 10,
        seal_max_pct: 0,
        partition_bytes: Some(96 << 10),
        l0_trigger: 2,
        scan_cache_ahead: true,
        scan_cache_ahead_min_blocks: 0,
        ahead_in_core_scans_div: 0,
        ahead_out_of_core_scans: 0,
        one_file: common::one_file_switch(),
        ..common::options()
    }
}

fn kinds() -> Vec<(&'static str, Options)> {
    let only = std::env::var("ZV").ok();
    let all = vec![
        ("plain", opts()),
        (
            "budget",
            Options {
                scan_cache_bytes: 192 << 10,
                ..opts()
            },
        ),
        (
            "stride",
            Options {
                zpages: ZPages::Always,
                zpages_min_bytes: 1,
                ..opts()
            },
        ),
        (
            "cipher",
            Options {
                encryption: Encryption::Cipher(
                    StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new).key_id(7).cache_bytes(1 << 20),
                ),
                ..opts()
            },
        ),
        (
            "write",
            Options {
                sync: SyncPolicy::Unlogged,
                atomicity: Atomicity::Write,
                ..opts()
            },
        ),
    ];
    all.into_iter()
        .filter(|(n, _)| only.as_ref().is_none_or(|o| o.split(',').any(|x| x == *n)))
        .collect()
}

#[derive(Default)]
struct Counts {
    long: AtomicU64,
    nested: AtomicU64,
    moved: AtomicU64,
    kept: AtomicU64,
    ranges: AtomicU64,
    cursors: AtomicU64,
    keys: AtomicU64,
}

/// The pairs of one state: both keys of a pair are written by one commit.
struct Seen {
    at: BTreeMap<u32, u64>,
    paired: bool,
}

impl Seen {
    fn new(paired: bool) -> Seen {
        Seen {
            at: BTreeMap::new(),
            paired,
        }
    }
    fn key(&mut self, k: &[u8], v: &[u8]) {
        let k = key_of(k);
        let id = id_of(k, v);
        if let Some((last, _)) = self.at.last_key_value() {
            assert!(*last < k, "{k} after {last}");
        }
        if self.paired && k & 1 == 1 {
            assert_eq!(self.at.get(&(k - 1)), Some(&id), "the pair of {k}");
        }
        self.at.insert(k, id);
    }
}

fn nested(r: &Reader, rng: &mut Rng, seen: &Seen, moved: &mut bool, c: &Counts, write: bool) {
    c.nested.fetch_add(1, SeqCst);
    let n = seen.at.len() as u64;
    let (&k, &id) = seen.at.iter().nth(rng.below(n) as usize).unwrap();
    match rng.below(12) {
        0..=3 => {
            let mut got = None;
            r.read_all(&k.to_be_bytes(), vf(&mut |v| got = Some(id_of(k, v)))).unwrap();
            if !*moved && !write {
                assert_eq!(got, Some(id), "a read inside of {k}");
            }
        }
        4..=6 => {
            let mut inner = Seen::new(!write && (!*moved || r.isolation() != Isolation::Dirty));
            let limit = if rng.below(3) == 0 { usize::MAX } else { 1 + rng.below(200) as usize };
            let from = k & !1;
            r.scan(&from.to_be_bytes(), limit, kv(&mut |k, v| inner.key(k, v))).unwrap();
            if !*moved && !write {
                for (k, id) in &inner.at {
                    if let Some(s) = seen.at.get(k) {
                        assert_eq!(s, id, "a scan inside, of {k}");
                    }
                }
            }
        }
        7 => {
            let mut cur = r.cursor(&k.to_be_bytes(), 1 + rng.below(400) as usize);
            let mut n = 0;
            while let Some((ck, v)) = cur.next_value().unwrap() {
                let ck = key_of(ck);
                let id = id_of(ck, v);
                if !*moved && !write {
                    if let Some(s) = seen.at.get(&ck) {
                        assert_eq!(*s, id, "a cursor inside, of {ck}");
                    }
                }
                n += 1;
                if n > 300 {
                    break;
                }
            }
        }
        8 => {
            r.snapshot();
            *moved = true;
            c.moved.fetch_add(1, SeqCst);
        }
        9 => {
            r.release();
            *moved = true;
            c.moved.fetch_add(1, SeqCst);
        }
        10 if rng.below(4) == 0 => {
            r.set_isolation(Isolation::Dirty);
            *moved = true;
            c.moved.fetch_add(1, SeqCst);
        }
        _ => std::thread::sleep(Duration::from_millis(rng.below(6))),
    }
}

fn reader(r: Reader, seed: u64, stop: &AtomicBool, c: &Counts, write: bool) {
    let mut rng = Rng(seed);
    while !stop.load(SeqCst) {
        r.set_isolation(Isolation::Latest);
        let (every, parks) = (40 + rng.below(400), rng.below(3) == 0);
        let pause = Duration::from_millis(1 + rng.below(12));
        match rng.below(7) {
            0..=3 => {
                // A long scan, by no limit or by a great one, or a range.
                let mut seen = Seen::new(!write);
                let mut moved = false;
                let mut n = 0;
                let kept: RefCell<Option<supdb::Cursor<'_>>> = RefCell::new(None);
                let keeps = rng.below(4) == 0;
                let how = rng.below(4);
                let mut f = |k: &[u8], v: &[u8]| {
                    seen.key(k, v);
                    n += 1;
                    if n % every == 0 {
                        if parks {
                            std::thread::sleep(pause);
                        }
                        nested(&r, &mut rng, &seen, &mut moved, c, write);
                        if keeps && kept.borrow().is_none() && !moved {
                            *kept.borrow_mut() = Some(r.cursor(&0u32.to_be_bytes(), usize::MAX));
                            c.kept.fetch_add(1, SeqCst);
                        }
                    }
                };
                if how == 0 {
                    r.scan_range(b"", &[0xff; 5], usize::MAX, kv(&mut f)).unwrap();
                    c.ranges.fetch_add(1, SeqCst);
                } else {
                    let limit = if how == 1 { 5000 } else { usize::MAX };
                    r.scan(b"", limit, kv(&mut f)).unwrap();
                }
                c.long.fetch_add(1, SeqCst);
                c.keys.fetch_add(seen.at.len() as u64, SeqCst);
                let left = kept.borrow_mut().take();
                if let Some(mut cur) = left {
                    // Of the scan's state still, some commits on.
                    std::thread::sleep(pause);
                    let mut m = 0;
                    while let Some((k, v)) = cur.next_value().unwrap() {
                        let k = key_of(k);
                        let id = id_of(k, v);
                        if !write {
                            if let Some(s) = seen.at.get(&k) {
                                assert_eq!(*s, id, "a cursor kept, of {k}");
                            }
                        }
                        m += 1;
                    }
                    assert!(m > 0, "a cursor kept reads nothing");
                }
            }
            4 => {
                let mut seen = Seen::new(!write);
                let mut cur = r.cursor(b"", usize::MAX);
                let mut n = 0;
                while let Some((k, v)) = cur.next_value().unwrap() {
                    seen.key(k, v);
                    n += 1;
                    if n % every == 0 {
                        std::thread::sleep(pause);
                    }
                }
                c.cursors.fetch_add(1, SeqCst);
            }
            5 => {
                r.snapshot();
                let mut one = Seen::new(!write);
                r.scan(b"", usize::MAX, kv(&mut |k, v| one.key(k, v))).unwrap();
                std::thread::sleep(pause);
                let mut two = Seen::new(!write);
                r.scan(b"", usize::MAX, kv(&mut |k, v| two.key(k, v))).unwrap();
                assert!(one.at == two.at, "a snapshot read twice");
                r.release();
            }
            _ => {
                for _ in 0..50 {
                    let mut few = Seen::new(!write);
                    let from = (rng.below(u64::from(KEYS)) as u32) & !1;
                    r.scan(&from.to_be_bytes(), 40, kv(&mut |k, v| few.key(k, v))).unwrap();
                }
            }
        }
    }
}

#[test]
fn readers_that_stand_beside_a_writer() {
    for (name, opts) in kinds() {
        let d = scratch(&format!("zz-{name}"));
        let write = opts.atomicity == Atomicity::Write;
        let mut db = Db::create(&d, opts).unwrap();
        let mut id = 1u64;
        for k in 0..KEYS {
            db.put(&k.to_be_bytes(), &val(id, k));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let (stop, counts) = (Arc::new(AtomicBool::new(false)), Arc::new(Counts::default()));
        let seed = env("ZSEED", 1);
        let threads: Vec<_> = (0..env("ZTHREADS", 4))
            .map(|i| {
                let (r, stop, counts) = (db.reader().unwrap(), stop.clone(), counts.clone());
                let name = name.to_string();
                std::thread::spawn(move || {
                    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        reader(r, seed * 1000 + i, &stop, &counts, write)
                    }));
                    if let Err(e) = ran {
                        stop.store(true, SeqCst);
                        eprintln!("{name}: reader {i} failed");
                        std::panic::resume_unwind(e);
                    }
                })
            })
            .collect();
        let mut rng = Rng(seed ^ 0xabcd);
        let end = Instant::now() + Duration::from_secs(env("ZSECS", 15));
        let (mut commits, mut most) = (0u64, [0u64; 2]);
        while Instant::now() < end && !stop.load(SeqCst) {
            id += 1;
            let n = 20 + rng.below(400);
            let whole = rng.below(25) == 0;
            if whole {
                for k in 0..KEYS {
                    db.put(&k.to_be_bytes(), &val(id, k));
                }
            } else {
                for _ in 0..n {
                    let k = (rng.below(u64::from(KEYS)) as u32) & !1;
                    db.put(&k.to_be_bytes(), &val(id, k));
                    db.put(&(k + 1).to_be_bytes(), &val(id, k + 1));
                }
            }
            db.commit().unwrap();
            commits += 1;
            match rng.below(12) {
                0..=2 => {
                    let r = db.reader().unwrap();
                    let mut few = Seen::new(!write);
                    r.scan(b"", 300, kv(&mut |k, v| few.key(k, v))).unwrap();
                }
                3..=5 => {
                    let mut few = Seen::new(true);
                    db.scan(b"", 2000, kv(&mut |k, v| few.key(k, v))).unwrap();
                }
                6 if rng.below(4) == 0 => db.flush().unwrap(),
                _ => {}
            }
            most[0] = most[0].max(db.retired_states() as u64);
        }
        stop.store(true, SeqCst);
        for t in threads {
            t.join().unwrap();
        }
        let c = &counts;
        let at = |n: &AtomicU64| n.load(SeqCst);
        eprintln!(
            "{name}: {commits} commits, at most {} states waited; {} long ({} ranges), {} nested, {} moves, {} cursors kept, {} cursors, {} keys",
            most[0], at(&c.long), at(&c.ranges), at(&c.nested), at(&c.moved), at(&c.kept), at(&c.cursors), at(&c.keys)
        );
        assert!(at(&c.long) > 5 && at(&c.nested) > 20, "premise: {name}");
        db.flush().unwrap();
        db.settle().unwrap();
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// What a pin keeps of the scan snapshots published over the state it holds:
/// a handle a commit, each of whose first scan publishes its own.
#[test]
fn scan_snapshots_kept() {
    let n = env("ZN", 300_000) as u32;
    let batch = env("ZBATCH", 1000) as u32;
    let commits = env("ZCOMMITS", 200);
    for how in ["a cursor", "a long scan"] {
        let d = scratch("zz-snaps");
        let mut db = Db::create(&d, common::options()).unwrap();
        for k in 0..n {
            db.put(&k.to_be_bytes(), &[1; 100]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let r = db.reader().unwrap();
        r.scan(b"", 10, kv(&mut |_, _| {})).unwrap();
        let db = RefCell::new(db);
        let run = || {
            let mut db = db.borrow_mut();
            let mut rng = Rng(9);
            let mut slow = Duration::ZERO;
            for c in 0..commits {
                for _ in 0..batch {
                    let k = rng.below(u64::from(n)) as u32;
                    db.put(&k.to_be_bytes(), &[2; 100]);
                }
                let t = Instant::now();
                db.commit().unwrap();
                slow = slow.max(t.elapsed());
                let h = db.reader().unwrap();
                h.scan(&7u32.to_be_bytes(), 100, kv(&mut |_, _| {})).unwrap();
                drop(h);
                if c + 1 == commits || (c + 1) % 50 == 0 {
                    let said: Vec<String> = db
                        .memory_census()
                        .into_iter()
                        .filter(|(n, v)| *v > 0 && (n.starts_with("snap_") || n.starts_with("retf") || n.contains("retired")))
                        .map(|(n, v)| format!("{n} {v}"))
                        .collect();
                    eprintln!("{how}, {} commits, slowest {slow:?}: {}", c + 1, said.join(", "));
                }
            }
        };
        if how == "a cursor" {
            let _c = r.cursor(b"", usize::MAX);
            run();
        } else {
            let mut once = Some(run);
            r.scan(b"", usize::MAX, kv(&mut |_, _| {
                if let Some(run) = once.take() {
                    run();
                }
            }))
            .unwrap();
        }
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A scan handed on and off with the writer: at its `every`th key the writer
/// replaces what the scan walks, in the scan's own callback. All it hands
/// over is of the commit it began at, and so is what a cursor kept past it
/// reads, and what is read inside it before the handle is moved.
#[test]
fn a_walk_goes_on_past_what_the_writer_replaces() {
    use supdb::Upkeep;
    let (from, rounds) = (env("ZSEED", 1), env("ZROUNDS", 40));
    // Each kind's share of the time, however few of the rounds a sanitizer makes in it.
    let share = Duration::from_secs(env("ZSECS", 3600)) / kinds().len() as u32;
    for (name, opts) in kinds() {
        let (mut in_place, mut long, mut kept_reads, mut commits, mut merges) = (0u64, 0u64, 0u64, 0u64, 0u64);
        let began = Instant::now();
        for round in (from..from + rounds).take_while(|&r| r == from || began.elapsed() < share) {
            let mut rng = Rng(round * 7919);
            let d = scratch(&format!("zz-walk-{name}"));
            let opts = Options {
                upkeep: if rng.below(4) == 0 { opts.upkeep } else { Upkeep::Inline },
                ..opts.clone()
            };
            let write = opts.atomicity == Atomicity::Write;
            let mut db = Db::create(&d, opts).unwrap();
            let mut model = vec![0u64; KEYS as usize];
            let id = 1u64;
            for k in 0..KEYS {
                db.put(&k.to_be_bytes(), &val(id, k));
                model[k as usize] = id;
            }
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            let r = db.reader().unwrap();
            let other = db.reader().unwrap();
            let cell = RefCell::new((db, model, id, rng, 0u64, 0u64));
            let step = || {
                let (db, model, id, rng, commits, merges) = &mut *cell.borrow_mut();
                for _ in 0..1 + rng.below(3) {
                    *id += 1;
                    let n = match rng.below(8) {
                        0 => u64::from(KEYS),
                        1..=3 => 1 + rng.below(20),
                        _ => 1 + rng.below(400),
                    };
                    let (at, dense) = (rng.below(u64::from(KEYS)) as u32, rng.below(2) == 0);
                    for i in 0..n as u32 {
                        let k = match dense {
                            true => (at + i) % KEYS,
                            false => rng.below(u64::from(KEYS)) as u32,
                        };
                        db.put(&k.to_be_bytes(), &val(*id, k));
                        model[k as usize] = *id;
                    }
                    db.commit().unwrap();
                    *commits += 1;
                    match rng.below(10) {
                        0 => {
                            db.flush().unwrap();
                            *merges += 1;
                        }
                        1 => {
                            db.flush().unwrap();
                            db.settle().unwrap();
                            *merges += 1;
                        }
                        2..=5 => {
                            other.scan(&at.to_be_bytes(), 60, kv(&mut |k, v| {
                                let k = key_of(k);
                                assert_eq!(id_of(k, v), model[k as usize], "another handle's {k}");
                            }))
                            .unwrap();
                        }
                        6..=7 => {
                            db.scan(&at.to_be_bytes(), 200, kv(&mut |k, v| {
                                let k = key_of(k);
                                assert_eq!(id_of(k, v), model[k as usize], "the writer's {k}");
                            }))
                            .unwrap();
                        }
                        _ => {}
                    }
                }
            };
            for turn in 0..6 {
                step();
                // Its first scan over the commit, and the one that is held up.
                r.scan(b"", 50, kv(&mut |_, _| {})).unwrap();
                let (want, every, how, keeps, moves) = {
                    let (db, model, _, rng, ..) = &mut *cell.borrow_mut();
                    db.scan(b"", 10, kv(&mut |_, _| {})).unwrap();
                    (model.clone(), 1 + rng.below(700), rng.below(4), rng.below(2) == 0, rng.below(3) == 0)
                };
                let takes = || cell.borrow().0.canonical_forms().2 as u64;
                let before = takes();
                let kept: RefCell<Option<supdb::Cursor<'_>>> = RefCell::new(None);
                let (mut n, mut last, mut moved) = (0u64, None, false);
                let what = format!("{name} {round} {turn}");
                let mut f = |k: &[u8], v: &[u8]| {
                    let k = key_of(k);
                    assert!(last < Some(k), "{what}: {k} after {last:?}");
                    let lent = id_of(k, v);
                    assert!(write || lent == want[k as usize], "{what}: {k} of {lent}");
                    last = Some(k);
                    n += 1;
                    // What a moved handle's pin holds is every file the writer
                    // replaces until the scan returns, each with its mappings,
                    // which a scan that steps at every key runs out of.
                    if n % every != 0 || n / every > 600 {
                        return;
                    }
                    step();
                    // The bytes lent are the same until the callback returns.
                    assert_eq!(id_of(k, v), lent, "{what}: {k} as it was lent");
                    let at = cell.borrow_mut().3.below(u64::from(KEYS)) as u32;
                    if !moved && !write {
                        r.read_all(&at.to_be_bytes(), vf(&mut |v| {
                            assert_eq!(id_of(at, v), want[at as usize], "{what}: {at} read inside");
                        }))
                        .unwrap();
                        r.scan(&at.to_be_bytes(), 80, kv(&mut |k, v| {
                            let k = key_of(k);
                            assert_eq!(id_of(k, v), want[k as usize], "{what}: {k} scanned inside");
                        }))
                        .unwrap();
                    }
                    if keeps && !moved && kept.borrow().is_none() {
                        *kept.borrow_mut() = Some(r.cursor(b"", usize::MAX));
                    }
                    if moves && !moved && n > 2000 {
                        moved = true;
                        let to = cell.borrow_mut().3.below(3);
                        match to {
                            0 => r.snapshot(),
                            1 => r.set_isolation(Isolation::Latest),
                            _ => r.set_isolation(Isolation::Snapshot),
                        }
                        // Set to the isolation it has, the handle is not moved (`Reader::set_isolation`).
                        let model = match to {
                            1 => want.clone(),
                            _ => cell.borrow().1.clone(),
                        };
                        if !write {
                            r.scan(&at.to_be_bytes(), 300, kv(&mut |k, v| {
                                let k = key_of(k);
                                assert_eq!(id_of(k, v), model[k as usize], "{what}: {k} past a move");
                            }))
                            .unwrap();
                        }
                    }
                };
                match how {
                    0 => r.scan_range(b"", &[0xff; 5], usize::MAX, kv(&mut f)).unwrap(),
                    1 => r.scan(b"", 5990, kv(&mut f)).unwrap(),
                    _ => r.scan(b"", usize::MAX, kv(&mut f)).unwrap(),
                };
                assert!(n >= 5990, "{what}: {n} keys");
                long += 1;
                in_place += takes() - before;
                let left = kept.borrow_mut().take();
                if let Some(mut cur) = left {
                    let mut m = 0u64;
                    while let Some((k, v)) = cur.next_value().unwrap() {
                        let k = key_of(k);
                        let id = id_of(k, v);
                        assert!(write || id == want[k as usize], "{what}: {k} by a cursor kept");
                        m += 1;
                        if m % (every + 300) == 0 {
                            step();
                        }
                    }
                    assert_eq!(m, u64::from(KEYS), "{what}: a cursor kept");
                    kept_reads += m;
                }
                r.set_isolation(Isolation::Latest);
                r.release();
            }
            let (mut db, .., c, m) = cell.into_inner();
            commits += c;
            merges += m;
            drop((r, other));
            db.flush().unwrap();
            db.settle().unwrap();
            db.close().unwrap();
            let _ = std::fs::remove_dir_all(&d);
        }
        eprintln!("{name}: {long} long scans, {in_place} takes of published forms, {kept_reads} keys by cursors kept, {commits} commits, {merges} flushes");
        assert!(in_place > 0 || name == "write", "premise: {name}: published forms walked in place");
    }
}
