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
//! alike. The time in all, the longest commit, how long the commits were held
//! by the pace and how long they waited for a pass, and the scans' entries a
//! second after the first time over. A bound on memory is the caller's to set
//! around it.
//!
//!     pace_probe KEYS burst|random|alike|random-ordered|alike-ordered DIR
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Instant;
use supdb::{Db, Options};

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

fn beside(db: &mut Db, keys: u64, random: bool, ordered: bool) {
    let r = db.reader().unwrap();
    let (stop, seen) = (AtomicBool::new(false), AtomicU64::new(0));
    let (stop, seen) = (&stop, &seen);
    std::thread::scope(|s| {
        s.spawn(move || {
            let mut x = 7;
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
        let mut v = Value([7; 100], random.then_some(1));
        let (t, mut longest, mut first) = (Instant::now(), 0f64, (0f64, 0));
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
                longest = longest.max(c.elapsed().as_secs_f64());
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
            "{took:.1} s, longest commit {:.0} ms, held {:.1} s, waited for a pass {:.1} s, {:.1} million entries/s scanned",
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
    let mut db = Db::create(dir, Options::default()).unwrap();
    match a[2].as_str() {
        "burst" => burst(&mut db, keys),
        "random" => beside(&mut db, keys, true, false),
        "alike" => beside(&mut db, keys, false, false),
        "random-ordered" => beside(&mut db, keys, true, true),
        "alike-ordered" => beside(&mut db, keys, false, true),
        other => panic!("{other}: no such shape"),
    }
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}
