//! Review: what a store that takes each write by itself does with many
//! handles that write, and with a handle idle beside scans.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Instant;
use supdb::{Atomicity, Db, Options, SyncPolicy};

fn env(name: &str, or: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(or)
}

fn step(x: &mut u64) -> u64 {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    *x
}

fn key(i: u64) -> [u8; 8] {
    i.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_be_bytes()
}

/// The bytes this process has had written to a device.
fn written() -> u64 {
    let io = std::fs::read_to_string("/proc/self/io").unwrap();
    let line = io.lines().find(|l| l.starts_with("write_bytes")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

fn files(d: &std::path::Path) -> usize {
    std::fs::read_dir(d).map_or(0, |r| r.count())
}

fn made(name: &str, keys: u64) -> (std::path::PathBuf, Db) {
    let d = std::env::temp_dir().join(format!("zz-tables-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = Options {
        atomicity: Atomicity::Write,
        sync: SyncPolicy::Unlogged,
        shared_table_bytes: env("ZZ_TABLE_KB", 0) << 10,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for i in 0..keys {
        db.put(&key(i), &[1; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    (d, db)
}

fn counts() -> Vec<usize> {
    std::env::var("ZZ_HANDLES")
        .unwrap_or_else(|_| "1,4,8,12,15,16,17,20,32,64,128".to_string())
        .split(',')
        .map(|n| n.parse().unwrap())
        .collect()
}

/// The store past its first table: one written by a handle and flushed, so
/// that the next is made at what the options come to in a store of this size.
fn past_the_first(db: &mut Db, one: &supdb::Reader) {
    db.commit().unwrap();
    while !one.put(&key(0), &[9; 100]).unwrap() {
        db.commit().unwrap();
    }
    db.flush().unwrap();
    db.commit().unwrap();
}

/// The handles' puts one after another, a put each in turn, as the requests
/// of a server's threads come.
#[test]
fn zz_puts_in_turn() {
    let (keys, puts) = (env("ZZ_KEYS", 50_000) as u64, env("ZZ_PUTS", 20_000));
    for handles in counts() {
        let (d, mut db) = made("turn", keys);
        let hs: Vec<_> = (0..handles).map(|_| db.writer().unwrap()).collect();
        past_the_first(&mut db, &hs[0]);
        let (mut x, mut asked) = (0x1234_5678_9ABC_DEF1u64, 0u64);
        let wrote = written();
        let t = Instant::now();
        for i in 0..puts {
            let k = key(step(&mut x) % keys);
            while !hs[i % handles].put(&k, &[i as u8; 100]).unwrap() {
                asked += 1;
                db.commit().unwrap();
            }
        }
        let took = t.elapsed();
        println!(
            "ZZ turn: {handles} handles, {puts} puts in {took:?}, {:.0} a second, {asked} answered false, {:.1} puts a table, {} files, {} bytes written a put",
            puts as f64 / took.as_secs_f64(),
            puts as f64 / (asked + 1) as f64,
            files(&d),
            (written() - wrote) / puts as u64
        );
        drop(hs);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Threads that each put, and then do something else for a while.
#[test]
fn zz_puts_from_threads() {
    let (keys, puts) = (env("ZZ_KEYS", 50_000) as u64, env("ZZ_PUTS", 20_000));
    let rest = std::time::Duration::from_micros(env("ZZ_REST_US", 200) as u64);
    for handles in counts() {
        let (d, mut db) = made("threads", keys);
        let hs: Vec<_> = (0..handles).map(|_| db.writer().unwrap()).collect();
        past_the_first(&mut db, &hs[0]);
        let db = Mutex::new(db);
        let asked = AtomicU64::new(0);
        let longest = AtomicU64::new(0);
        let t = Instant::now();
        std::thread::scope(|s| {
            for (n, h) in hs.into_iter().enumerate() {
                let (db, asked, longest) = (&db, &asked, &longest);
                s.spawn(move || {
                    let mut x = 0x1234_5678_9ABC_DEF1u64 ^ ((n as u64 + 1) << 20);
                    for i in 0..puts / handles {
                        let k = key(step(&mut x) % keys);
                        let t = Instant::now();
                        while !h.put(&k, &[i as u8; 100]).unwrap() {
                            asked.fetch_add(1, Relaxed);
                            db.lock().unwrap().commit().unwrap();
                        }
                        longest.fetch_max(t.elapsed().as_micros() as u64, Relaxed);
                        if !rest.is_zero() {
                            std::thread::sleep(rest);
                        }
                    }
                });
            }
        });
        let took = t.elapsed();
        println!(
            "ZZ threads resting {rest:?}: {handles} handles, {puts} puts in {took:?}, {:.0} a second, {} answered false, longest put {} us, {} files",
            puts as f64 / took.as_secs_f64(),
            asked.load(Relaxed),
            longest.load(Relaxed),
            files(&d)
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A handle's put after scans found it idle.
#[test]
fn zz_a_scan_closes_an_idle_handles_table() {
    let (d, mut db) = made("idle", 5_000);
    let w = db.writer().unwrap();
    for i in 0..1_000 {
        assert!(w.put(&key(i), &[2; 100]).unwrap());
    }
    let r = db.reader().unwrap();
    let mut scans = 0;
    let answer = loop {
        r.scan(b"", usize::MAX, |_, _| {}).unwrap();
        scans += 1;
        if scans == 10 {
            break w.put(&key(0), &[3; 100]).unwrap();
        }
    };
    println!("ZZ idle: after {scans} scans through another handle the put answered {answer}");
    db.commit().unwrap();
    println!(
        "ZZ idle: and after a commit {}",
        w.put(&key(0), &[3; 100]).unwrap()
    );
    drop((w, r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// Short scans beside a handle claimed to write that has not written, beside
/// one that has written once and stopped, and beside none.
#[test]
fn zz_scans_beside_an_idle_claim() {
    let (keys, scans) = (env("ZZ_KEYS", 100_000) as u64, env("ZZ_SCANS", 20_000));
    for arm in ["none", "claimed", "written", "none", "claimed", "written"] {
        let (d, mut db) = made(arm, keys);
        let w = (arm != "none").then(|| db.writer().unwrap());
        if arm == "written" {
            assert!(w.as_ref().unwrap().put(&key(0), &[2; 100]).unwrap());
        }
        let r = db.reader().unwrap();
        let mut x = 0x1234_5678_9ABC_DEF1u64;
        let mut pass = |n: usize| {
            let t = Instant::now();
            let mut got = 0u64;
            for _ in 0..n {
                let k = key(step(&mut x) % keys);
                r.scan(&k, 100, |_, _| got += 1).unwrap();
            }
            (t.elapsed(), got)
        };
        let mut rates = Vec::new();
        for _ in 0..6 {
            let (took, got) = pass(scans);
            rates.push(format!("{:.0}", got as f64 / took.as_secs_f64() / 1e3));
        }
        println!(
            "ZZ scans beside {arm}: thousand entries a second, by passes of {scans} scans: {}",
            rates.join(" ")
        );
        // And with the writer committing now and then, as a program's would.
        let mut rates = Vec::new();
        for _ in 0..3 {
            for _ in 0..4 {
                db.commit().unwrap();
            }
            let (took, got) = {
                let t = Instant::now();
                let mut got = 0u64;
                for _ in 0..scans {
                    let k = key(step(&mut x) % keys);
                    r.scan(&k, 100, |_, _| got += 1).unwrap();
                }
                (t.elapsed(), got)
            };
            rates.push(format!("{:.0}", got as f64 / took.as_secs_f64() / 1e3));
        }
        println!("ZZ scans beside {arm}, after commits: {}", rates.join(" "));
        drop((w, r, db));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A handle a request: claimed, one put through it, and dropped.
#[test]
fn zz_a_handle_a_put() {
    let (keys, puts) = (env("ZZ_KEYS", 50_000) as u64, env("ZZ_PUTS", 20_000));
    for kept in [true, false] {
        let (d, mut db) = made("request", keys);
        let one = db.writer().unwrap();
        past_the_first(&mut db, &one);
        let (mut x, mut asked) = (0x1234_5678_9ABC_DEF1u64, 0u64);
        let t = Instant::now();
        for i in 0..puts {
            let k = key(step(&mut x) % keys);
            if kept {
                while !one.put(&k, &[i as u8; 100]).unwrap() {
                    asked += 1;
                    db.commit().unwrap();
                }
            } else {
                let w = db.writer().unwrap();
                while !w.put(&k, &[i as u8; 100]).unwrap() {
                    asked += 1;
                    db.commit().unwrap();
                }
            }
        }
        let took = t.elapsed();
        println!(
            "ZZ a handle {}: {puts} puts in {took:?}, {:.0} a second, {asked} answered false, {} files",
            if kept { "kept" } else { "a put" },
            puts as f64 / took.as_secs_f64(),
            files(&d)
        );
        drop((one, db));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A field of this process's status, in KiB.
fn status(field: &str) -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = s.lines().find(|l| l.starts_with(field)).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// What a handle's claim takes of memory before anything is written, and what
/// the `Db`'s own put takes.
#[test]
fn zz_a_claim_takes_the_table_whole() {
    for mib in [0usize, 64, 256] {
        for by_handle in [true, false] {
            let d = std::env::temp_dir()
                .join(format!("zz-claim-{mib}-{by_handle}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            let opts = Options {
                atomicity: Atomicity::Write,
                sync: SyncPolicy::Unlogged,
                shared_table_bytes: mib << 20,
                ..Options::default()
            };
            let mut db = Db::create(&d, opts).unwrap();
            db.put(b"~", b"");
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            let before = status("RssAnon");
            let t = Instant::now();
            let w = if by_handle {
                Some(db.writer().unwrap())
            } else {
                db.put(b"a", b"");
                None
            };
            let took = t.elapsed();
            println!(
                "ZZ claim: shared_table_bytes {mib} MiB, {}: {} MiB resident more in {took:?}",
                if by_handle {
                    "a handle claimed, nothing written"
                } else {
                    "one put of the Db's"
                },
                (status("RssAnon") - before) / 1024
            );
            drop((w, db));
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// Opens of one store in one process, each writing through every path the
/// mode has: what the process holds after each fifty of them.
#[test]
fn zz_opens_one_after_another() {
    let modes: [(&str, SyncPolicy, Atomicity); 4] = [
        ("write", SyncPolicy::Unlogged, Atomicity::Write),
        ("unlogged", SyncPolicy::Unlogged, Atomicity::Batch),
        ("explicit", SyncPolicy::Explicit, Atomicity::Batch),
        ("every", SyncPolicy::EveryN(50), Atomicity::Batch),
    ];
    for (name, sync, atomicity) in modes {
        let d = std::env::temp_dir().join(format!("zz-opens-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let opts = || Options {
            atomicity,
            sync,
            memory_budget: match env("ZZ_BUDGET_MB", 0) {
                0 => None,
                n => Some((n as u64) << 20),
            },
            ..Options::default()
        };
        Db::create(&d, opts()).unwrap().close().unwrap();
        let mut next = 0u64;
        for round in 0..env("ZZ_OPENS", 200) {
            let mut db = Db::open(&d, opts()).unwrap();
            // Above every key, as a load does, and then below.
            for _ in 0..2_000 {
                db.append(&(u64::MAX / 2 + next).to_be_bytes(), &[1; 100]);
                next += 1;
                if next % 100 == 0 {
                    db.commit().unwrap();
                }
            }
            for i in 0..200 {
                db.put(&key(i).map(|b| b / 2), &[round as u8; 100]);
            }
            db.commit().unwrap();
            let r = db.reader().unwrap();
            let mut n = 0;
            r.scan(b"", 5_000, |_, _| n += 1).unwrap();
            assert!(n > 2_000);
            if atomicity == Atomicity::Write {
                let w = db.writer().unwrap();
                std::thread::scope(|s| {
                    s.spawn(move || {
                        for i in 0..200 {
                            assert!(w.put(&key(i).map(|b| b / 2), &[7; 100]).unwrap());
                        }
                    });
                });
            }
            if round % 3 == 0 {
                db.close().unwrap();
            } else if round % 3 == 1 {
                db.sync().unwrap();
                drop(db);
                drop(r);
                continue;
            } else {
                drop(db);
            }
            drop(r);
            if round % 50 == 49 || round == 4 {
                let maps = std::fs::read_to_string("/proc/self/maps")
                    .unwrap()
                    .lines()
                    .count();
                let fds = files(std::path::Path::new("/proc/self/fd"));
                println!(
                    "ZZ opens {name}: after {} opens {} MiB resident, {maps} mappings, {fds} files, {} threads",
                    round + 1,
                    status("RssAnon") / 1024,
                    status("Threads")
                );
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A claim under a stated memory: what it takes of it.
#[test]
fn zz_a_claim_under_a_stated_memory() {
    for budget in [64u64, 256, 1024] {
        for mib in [0usize, 1024] {
            let d = std::env::temp_dir()
                .join(format!("zz-under-{budget}-{mib}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            let opts = Options {
                atomicity: Atomicity::Write,
                sync: SyncPolicy::Unlogged,
                shared_table_bytes: mib << 20,
                shared_index_slots: if mib > 0 { 1 << 28 } else { 0 },
                memory_budget: Some(budget << 20),
                ..Options::default()
            };
            let before = status("RssAnon");
            let mut db = Db::create(&d, opts).unwrap();
            let w = db.writer().unwrap();
            let claimed = (status("RssAnon").saturating_sub(before)) / 1024;
            let (mut i, mut asked, mut most) = (0u64, 0u64, 0u64);
            while i < env("ZZ_PUTS", 400_000) as u64 {
                if w.put(&key(i), &[3; 100]).unwrap() {
                    i += 1;
                } else {
                    asked += 1;
                    db.commit().unwrap();
                }
                if i % 1024 == 0 {
                    most = most.max(status("RssAnon").saturating_sub(before) / 1024);
                }
            }
            println!(
                "ZZ under {budget} MiB, shared_table_bytes {mib} MiB: {claimed} MiB at the claim, {most} MiB at the most, {asked} answered false"
            );
            for i in (0..i).step_by(997) {
                let mut got = Vec::new();
                w.read_all(&key(i), |v| got.push(v.to_vec())).unwrap();
                assert_eq!(got, [vec![3u8; 100]], "{i}");
            }
            drop((w, db));
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// What a claim takes where the program asks for an index by its slots: the
/// option's doc says eight bytes each.
#[test]
fn zz_a_claim_with_an_index_asked_for() {
    for slots in [0usize, 3_000_000, 12_000_000, 30_000_000] {
        for by_handle in [true, false] {
            let d = std::env::temp_dir().join(format!(
                "zz-slots-{slots}-{by_handle}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&d);
            let opts = Options {
                atomicity: Atomicity::Write,
                sync: SyncPolicy::Unlogged,
                shared_index_slots: slots,
                ..Options::default()
            };
            let mut db = Db::create(&d, opts).unwrap();
            db.put(b"~", b"");
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            let before = status("RssAnon");
            let t = Instant::now();
            let w = if by_handle {
                Some(db.writer().unwrap())
            } else {
                db.put(b"a", b"");
                None
            };
            let took = t.elapsed();
            let index = if slots == 0 {
                0
            } else {
                (slots.next_power_of_two() * 8) >> 20
            };
            println!(
                "ZZ slots: {slots} asked for ({index} MiB at eight bytes each), {}: {} MiB resident more in {took:?}",
                if by_handle { "a handle claimed, nothing written" } else { "one put of the Db's" },
                (status("RssAnon") - before) / 1024
            );
            drop((w, db));
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}
