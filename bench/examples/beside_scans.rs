//! Commits beside handles that read, under a small memory: how long the
//! longest takes, and whether a process in a bounded group lives.
//!
//!   beside_scans load   KEYS PASSES STATED DIR
//!   beside_scans writes KEYS SECS   STATED DIR
//!   beside_scans passes KEYS PASSES STATED DIR BATCH SCANNERS GETTERS RATE
//!
//! `load` puts KEYS keys in shuffled order PASSES times over, a commit a
//! thousand, beside two handles' scans of 200,000 keys from the store's
//! start. `writes` loads them once, settles, and then puts keys drawn at
//! random for SECS seconds, a commit two hundred, beside two handles' scans
//! of 500 from a key drawn at random, a millisecond between. `passes` puts
//! KEYS keys PASSES times over, 7,919 apart, a commit BATCH, beside SCANNERS
//! handles' scans of 500 from a key drawn at random and GETTERS handles'
//! reads of one, all without a rest; at RATE keys a second, or as fast as it
//! can at 0. STATED is `Options::memory_budget` in MiB, 0 for none. The
//! bound is the caller's: a control group with a limit that the process is
//! started in. DIR is made, and removed at the end; a killed run leaves it,
//! and on its standard error what it had done, said once a second.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use supdb::{Db, Options, Reader};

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

/// `keys` keys put in the order `at` gives them, a commit every `batch`;
/// before each, `due` is told how many have been put.
fn pass(
    db: &mut Db,
    (keys, batch): (u64, u64),
    at: impl Fn(u64) -> u64,
    due: impl Fn(u64),
    commit: &mut impl FnMut(&mut Db),
) {
    for i in 0..keys {
        db.put(&key(at(i) % keys), &VALUE);
        if i % batch == batch - 1 {
            due(i + 1);
            commit(db);
        }
    }
}

/// The order `load` and the load of `writes` put their keys in.
fn shuffled(i: u64) -> u64 {
    i.wrapping_mul(2_654_435_761)
}

/// What the handles beside the writer read until `stop`: runs of `len` keys,
/// each from a key drawn at random where there is no `from`, with `rest`
/// after it.
struct Beside {
    len: usize,
    from: Option<Vec<u8>>,
    rest: Duration,
}

/// What a run has done so far, for the line a second a killed one leaves.
#[derive(Default)]
struct Done {
    commits: AtomicU64,
    scans: AtomicU64,
    gets: AtomicU64,
}

impl Done {
    fn line(&self, t: Instant) -> String {
        format!(
            "{} commits, {} scans, {} gets in {:.1} s",
            self.commits.load(Relaxed),
            self.scans.load(Relaxed),
            self.gets.load(Relaxed),
            t.elapsed().as_secs_f64()
        )
    }
}

fn scan(r: Reader, seed: u64, keys: u64, how: &Beside, (stop, done): (&AtomicBool, &Done)) {
    let mut x = seed;
    while !stop.load(Relaxed) {
        let from = match &how.from {
            Some(k) => k.clone(),
            None => key(draw(&mut x, keys)),
        };
        r.scan(&from, how.len, |_, _| ()).unwrap();
        done.scans.fetch_add(1, Relaxed);
        if !how.rest.is_zero() {
            std::thread::sleep(how.rest);
        }
    }
}

fn get(r: Reader, seed: u64, keys: u64, (stop, done): (&AtomicBool, &Done)) {
    let mut x = seed;
    while !stop.load(Relaxed) {
        for _ in 0..100 {
            r.read_all(&key(draw(&mut x, keys)), |_| ()).unwrap();
        }
        done.gets.fetch_add(100, Relaxed);
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let n = |i: usize| a[i].parse::<u64>().expect("a count");
    let what = match (a.get(1).map(String::as_str), a.len()) {
        (Some(w @ ("load" | "writes")), 6) => w,
        (Some("passes"), 10) => "passes",
        _ => {
            eprintln!("beside_scans load|writes KEYS PASSES|SECS STATED DIR");
            eprintln!("beside_scans passes KEYS PASSES STATED DIR BATCH SCANNERS GETTERS RATE");
            std::process::exit(2);
        }
    };
    let (keys, times, stated, dir) = (n(2), n(3), n(4), &a[5]);
    let (batch, scanners, getters, rate) = match what {
        "passes" => (n(6), n(7), n(8), n(9)),
        _ => (1000, 2, 0, 0),
    };
    let how = Beside {
        len: if what == "load" { 200_000 } else { 500 },
        from: (what == "load").then(Vec::new),
        rest: Duration::from_millis(u64::from(what == "writes")),
    };
    let opts = Options {
        memory_budget: (stated > 0).then_some(stated << 20),
        ..Options::default()
    };
    let mut db = Db::create(std::path::Path::new(dir), opts).unwrap();
    let done = Done::default();
    let mut took = Vec::new();
    if what == "writes" {
        let mut commit = |db: &mut Db| db.commit().map(|_| ()).unwrap();
        pass(&mut db, (keys, batch), shuffled, |_| (), &mut commit);
        db.flush().unwrap();
        db.settle().unwrap();
    }
    let handles: Vec<_> = (0..scanners + getters)
        .map(|_| db.reader().unwrap())
        .collect();
    let (stop, t) = (AtomicBool::new(false), Instant::now());
    std::thread::scope(|s| {
        let (stop, done, how) = (&stop, &done, &how);
        for (j, r) in handles.into_iter().enumerate() {
            let (j, seen) = (j as u64, (stop, done));
            s.spawn(move || match j < scanners {
                true => scan(r, j + 1, keys, how, seen),
                false => get(r, j + 1, keys, seen),
            });
        }
        s.spawn(move || {
            let mut said = 0;
            while !stop.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
                if t.elapsed().as_secs() != said {
                    said = t.elapsed().as_secs();
                    eprintln!("so far {}", done.line(t));
                }
            }
        });
        let mut commit = |db: &mut Db| {
            let t = Instant::now();
            db.commit().unwrap();
            took.push(t.elapsed());
            done.commits.fetch_add(1, Relaxed);
        };
        if what == "writes" {
            let mut x = 99;
            while t.elapsed().as_secs() < times {
                for _ in 0..200 {
                    db.put(&key(draw(&mut x, keys)), &VALUE);
                }
                commit(&mut db);
            }
        }
        for p in (0..times).take_while(|_| what != "writes") {
            let at = |i: u64| match what {
                "load" => shuffled(i),
                _ => i * 7919 + p * 13,
            };
            let due = |put: u64| {
                if rate > 0 {
                    let at = Duration::from_secs_f64((p * keys + put) as f64 / rate as f64);
                    std::thread::sleep(at.saturating_sub(t.elapsed()));
                }
            };
            pass(&mut db, (keys, batch), at, due, &mut commit);
        }
        stop.store(true, Relaxed);
    });
    let past = |s: u64| took.iter().filter(|d| d.as_secs() >= s).count();
    println!(
        "{}, longest {:.3} s, past 1 s {}, past 3 s {}",
        done.line(t),
        took.iter().max().map_or(0.0, |d| d.as_secs_f64()),
        past(1),
        past(3)
    );
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}
