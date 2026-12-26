//! Commits beside two handles that scan, under a small memory: how long the
//! longest takes, and whether a process in a bounded group lives.
//!
//!   beside_scans load   KEYS PASSES STATED DIR
//!   beside_scans writes KEYS SECS   STATED DIR
//!
//! `load` puts KEYS keys in shuffled order PASSES times over, a commit a
//! thousand, beside scans of 200,000 keys from the store's start. `writes`
//! loads them once, settles, and then puts keys drawn at random for SECS
//! seconds, a commit two hundred, beside scans of 500 from a key drawn at
//! random, a millisecond between. STATED is `Options::memory_budget` in MiB,
//! 0 for none. The bound is the caller's: a control group with a limit that
//! the process is started in. DIR is made, and removed at the end; a killed
//! run leaves it.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
use supdb::{Db, Options};

const VALUE: [u8; 100] = [7; 100];

fn key(i: u64) -> Vec<u8> {
    format!("user{i:012}").into_bytes()
}

fn draw(x: &mut u64, n: u64) -> u64 {
    *x = x
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (*x >> 30) % n
}

/// `KEYS` keys in shuffled order, and how long each commit took.
fn pass(db: &mut Db, keys: u64, took: &mut Vec<Duration>) {
    for i in 0..keys {
        db.put(&key(i.wrapping_mul(2_654_435_761) % keys), &VALUE);
        if i % 1000 == 999 {
            commit(db, took);
        }
    }
}

fn commit(db: &mut Db, took: &mut Vec<Duration>) {
    let t = Instant::now();
    db.commit().unwrap();
    took.push(t.elapsed());
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let [_, what, keys, times, stated, dir] = &a[..] else {
        eprintln!("beside_scans load|writes KEYS PASSES|SECS STATED DIR");
        std::process::exit(2);
    };
    let n = |s: &String| s.parse::<u64>().expect("a count");
    let (keys, times, stated) = (n(keys), n(times), n(stated));
    let writes = match what.as_str() {
        "load" => false,
        "writes" => true,
        _ => panic!("load or writes, and not {what}"),
    };
    let opts = Options {
        memory_budget: (stated > 0).then_some(stated << 20),
        ..Options::default()
    };
    let mut db = Db::create(std::path::Path::new(dir), opts).unwrap();
    let mut took = Vec::new();
    if writes {
        pass(&mut db, keys, &mut took);
        db.flush().unwrap();
        db.settle().unwrap();
        took.clear();
    }
    let readers: Vec<_> = (0..2).map(|_| db.reader().unwrap()).collect();
    let (stop, t) = (AtomicBool::new(false), Instant::now());
    std::thread::scope(|s| {
        for (j, r) in readers.into_iter().enumerate() {
            let stop = &stop;
            s.spawn(move || {
                let mut x = j as u64 + 1;
                while !stop.load(Relaxed) {
                    if writes {
                        r.scan(&key(draw(&mut x, keys)), 500, |_, _| ()).unwrap();
                        std::thread::sleep(Duration::from_millis(1));
                    } else {
                        r.scan(b"", 200_000, |_, _| ()).unwrap();
                    }
                }
            });
        }
        if writes {
            let mut x = 99;
            while t.elapsed().as_secs() < times {
                for _ in 0..200 {
                    db.put(&key(draw(&mut x, keys)), &VALUE);
                }
                commit(&mut db, &mut took);
            }
        } else {
            (0..times).for_each(|_| pass(&mut db, keys, &mut took));
        }
        stop.store(true, Relaxed);
    });
    let past = |s: u64| took.iter().filter(|d| d.as_secs() >= s).count();
    println!(
        "{} commits in {:.1} s, longest {:.3} s, past 1 s {}, past 3 s {}",
        took.len(),
        t.elapsed().as_secs_f64(),
        took.iter().max().map_or(0.0, |d| d.as_secs_f64()),
        past(1),
        past(3)
    );
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}
