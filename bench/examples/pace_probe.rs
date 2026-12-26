//! What the pace holds a syncing writer for
//! (`supdb::Options::upkeep_pace_syncs_bp`), over `KEYS` keys committed a
//! thousand at a time.
//!
//! `burst`: a hundredth, a tenth and all of the keys written again behind the
//! writer's own scans, twice over. Of each burst its time, how long its
//! commits were held, the most of that at any commit past a quarter of the
//! burst's time so far, and the first scan after it.
//!
//! `random` and `alike`: the keys written three times over in a shuffled order,
//! or with `-ordered` after the name in the keys' own,
//! beside a handle that scans without a pause, 200,000 entries from the start
//! over values that do not compress, or 500 from a random key over values all
//! alike. The time in all, the longest commit, the commits over 200, 400 and
//! 600 ms, how long the commits were held by the pace and how long they
//! waited for a pass, and the scans' entries a second after the first time
//! over. `HANDLES` such handles, one unless given. A bound on memory is the
//! caller's to set around it.
//!
//! `behind`: twenty thousand writes in a store that does not sync at its
//! commits, a scan by a handle, a commit of a hundred writes and the handle's
//! next scan, 500 entries each, two hundred times over: the medians of that
//! commit and that scan.
//!
//!     pace_probe KEYS burst|behind|random|alike|random-ordered|alike-ordered DIR [HANDLES]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Instant;
use supdb::{Db, Options, SyncPolicy};

const BATCH: u64 = 1000;

fn key(i: u64) -> Vec<u8> {
    format!("user{i:012}").into_bytes()
}

fn next(x: &mut u64) -> u64 {
    *x = x
        .wrapping_mul(0x5851_f42d_4c95_7f2d)
        .wrapping_add(0x1405_7b7e_f767_814f);
    *x >> 20
}

/// A value, filled again for each write where it is not to compress.
struct Value([u8; 100], Option<u64>);

impl Value {
    fn next(&mut self) -> &[u8] {
        if let Some(x) = &mut self.1 {
            for b in self.0.chunks_mut(5) {
                b.copy_from_slice(&next(x).to_le_bytes()[..5]);
            }
        }
        &self.0
    }
}

fn shuffled(i: u64, keys: u64) -> Vec<u8> {
    key(i.wrapping_mul(2_654_435_761) % keys)
}

fn scans(db: &Db, keys: u64) {
    let mut x = 7;
    for _ in 0..3000 {
        db.scan(&key(next(&mut x) % keys), 100, |_, _| ()).unwrap();
    }
}

fn burst(db: &mut Db, keys: u64) {
    let mut v = Value([7; 100], Some(1));
    for i in 0..keys {
        db.put(&shuffled(i, keys), v.next());
        if i % BATCH == BATCH - 1 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.settle().unwrap();
    for time in 0..2 {
        for pct in [1, 10, 100] {
            for _ in 0..3 {
                scans(db, keys);
            }
            let held = db.upkeep_counts()[5];
            let (t, mut now, mut past) = (Instant::now(), 0f64, 0f64);
            for i in 0..keys * pct / 100 {
                db.put(&shuffled(i + time * 77_777, keys), v.next());
                if i % BATCH == BATCH - 1 {
                    db.commit().unwrap();
                    now = (db.upkeep_counts()[5] - held) as f64 / 1e3;
                    past = past.max(now - t.elapsed().as_secs_f64() * 1e3 / 4.0);
                }
            }
            let took = t.elapsed().as_secs_f64() * 1e3;
            let t = Instant::now();
            db.scan(&key(keys / 2), 100, |_, _| ()).unwrap();
            println!(
                "{pct:>3}% of the keys: {took:.0} ms, held {now:.0}, at most {past:.0} past a quarter; first scan {:.1} ms",
                t.elapsed().as_secs_f64() * 1e3
            );
        }
    }
}

fn behind(db: &mut Db, keys: u64) {
    let mut v = Value([7; 100], Some(1));
    for i in 0..keys {
        db.put(&key(i), v.next());
        if i % BATCH == BATCH - 1 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    let r = db.reader().unwrap();
    let scan = |from: u64| {
        let t = Instant::now();
        r.scan(&key(from), 500, |_, _| ()).unwrap();
        t.elapsed().as_secs_f64() * 1e6
    };
    let (mut x, mut at) = (7, 0);
    let mut took = [Vec::new(), Vec::new()];
    // The first twenty are the store's settling in, and not counted.
    for round in 0..220 {
        for i in 1..=20_000 {
            db.put(&key(next(&mut x) % keys), v.next());
            if i % BATCH == 0 {
                db.commit().unwrap();
            }
        }
        scan(at);
        for _ in 0..100 {
            db.put(&key(next(&mut x) % keys), v.next());
        }
        let t = Instant::now();
        db.commit().unwrap();
        let commit = t.elapsed().as_secs_f64() * 1e6;
        let first = scan(at);
        db.settle().unwrap();
        at = next(&mut x) % (keys / 2);
        scan(at);
        if round >= 20 {
            took[0].push(commit);
            took[1].push(first);
        }
    }
    let [commit, first] = took.map(|mut t| {
        t.sort_by(f64::total_cmp);
        t[t.len() / 2]
    });
    println!("the small commit {commit:.0} us, the scan after it {first:.0} us");
}

fn beside(db: &mut Db, keys: u64, random: bool, ordered: bool, handles: u64) {
    let (stop, seen) = (AtomicBool::new(false), AtomicU64::new(0));
    let (stop, seen) = (&stop, &seen);
    std::thread::scope(|s| {
        for handle in 0..handles {
            let r = db.reader().unwrap();
            s.spawn(move || {
                let mut x = 7 + handle;
                while !stop.load(Relaxed) {
                    let (from, len) = if random {
                        (Vec::new(), 200_000)
                    } else {
                        (key(next(&mut x) % keys), 500)
                    };
                    let mut n = 0;
                    r.scan(&from, len, |_, _| n += 1).unwrap();
                    seen.fetch_add(n, Relaxed);
                }
            });
        }
        let mut v = Value([7; 100], random.then_some(1));
        let (t, mut longest, mut first) = (Instant::now(), 0f64, (0f64, 0));
        let mut over = [0; 3];
        for i in 0..keys * 3 {
            let k = if ordered {
                key(i % keys)
            } else {
                shuffled(i, keys)
            };
            db.put(&k, v.next());
            if i % BATCH == BATCH - 1 {
                let c = Instant::now();
                db.commit().unwrap();
                let c = c.elapsed().as_secs_f64();
                longest = longest.max(c);
                for (n, than) in over.iter_mut().zip([0.2, 0.4, 0.6]) {
                    *n += u32::from(c > than);
                }
            }
            if i == keys {
                first = (t.elapsed().as_secs_f64(), seen.load(Relaxed));
            }
        }
        let (took, n, u) = (
            t.elapsed().as_secs_f64(),
            seen.load(Relaxed) - first.1,
            db.upkeep_counts(),
        );
        stop.store(true, Relaxed);
        println!(
            "{took:.1} s, longest commit {:.0} ms, {over:?} over 200, 400 and 600, held {:.1} s, waited for a pass {:.1} s, {:.1} million entries/s scanned",
            longest * 1e3,
            u[5] as f64 / 1e6,
            u[3] as f64 / 1e6,
            n as f64 / 1e6 / (took - first.0)
        );
    });
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (keys, dir) = (a[1].parse().unwrap(), std::path::Path::new(&a[3]));
    let handles = a.get(4).map_or(1, |n| n.parse().unwrap());
    let mut opts = Options::default();
    if a[2] == "behind" {
        opts.sync = SyncPolicy::Explicit;
    }
    let mut db = Db::create(dir, opts).unwrap();
    match a[2].as_str() {
        "burst" => burst(&mut db, keys),
        "behind" => behind(&mut db, keys),
        "random" => beside(&mut db, keys, true, false, handles),
        "alike" => beside(&mut db, keys, false, false, handles),
        "random-ordered" => beside(&mut db, keys, true, true, handles),
        "alike-ordered" => beside(&mut db, keys, false, true, handles),
        other => panic!("{other}: no such shape"),
    }
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}
