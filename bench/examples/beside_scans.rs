//! Commits beside handles that read, under a small memory: how long the
//! longest takes, and whether a process in a bounded group lives.
//!
//!   beside_scans load   KEYS PASSES STATED DIR [WORD...]
//!   beside_scans writes KEYS SECS   STATED DIR [WORD...]
//!   beside_scans passes KEYS PASSES STATED DIR BATCH SCANNERS GETTERS RATE
//!                       [cipher]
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
//!
//! A WORD changes one thing: `cipher` keeps the store under AES-256-GCM, in
//! a build with `--features cipher`; `short`, of `load`, makes its scans
//! those of `writes`; `alone`, of `load` and `writes`, starts no handle. The
//! peak printed is of the process's anonymous and shared memory over the
//! timed part, read every 10 ms, and 0 where the platform does not say.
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
    peak: AtomicU64,
}

impl Done {
    fn line(&self, t: Instant) -> String {
        format!(
            "{} commits, {} scans, {} gets in {:.1} s, peak {} MiB",
            self.commits.load(Relaxed),
            self.scans.load(Relaxed),
            self.gets.load(Relaxed),
            t.elapsed().as_secs_f64(),
            self.peak.load(Relaxed) >> 20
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

/// The process's anonymous and shared bytes: what the page cache cannot
/// give back.
fn held() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kib = |name: &str| -> Option<u64> {
        let line = status.lines().find(|l| l.starts_with(name))?;
        line.split_whitespace().nth(1)?.parse().ok()
    };
    Some((kib("RssAnon:")? + kib("RssShmem:")?) << 10)
}

/// The caller's cipher: `ring`'s AES-256-GCM.
#[cfg(feature = "cipher")]
struct Gcm(ring::aead::LessSafeKey);

#[cfg(feature = "cipher")]
impl Gcm {
    fn of(key: &[u8; 32]) -> Gcm {
        let key = ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, key).unwrap();
        Gcm(ring::aead::LessSafeKey::new(key))
    }
}

#[cfg(feature = "cipher")]
impl supdb::crypt::Aead for Gcm {
    fn encrypt(&self, nonce: &[u8; 12], aad: &[u8], buf: &mut [u8]) -> [u8; 16] {
        let nonce = ring::aead::Nonce::assume_unique_for_key(*nonce);
        let aad = ring::aead::Aad::from(aad);
        let tag = self.0.seal_in_place_separate_tag(nonce, aad, buf).unwrap();
        tag.as_ref().try_into().unwrap()
    }
    fn decrypt(&self, nonce: &[u8; 12], aad: &[u8], buf: &mut [u8], tag: &[u8; 16]) -> bool {
        let nonce = ring::aead::Nonce::assume_unique_for_key(*nonce);
        let aad = ring::aead::Aad::from(aad);
        let opened = self
            .0
            .open_in_place_separate_tag(nonce, aad, (*tag).into(), buf, 0..);
        opened.is_ok()
    }
}

#[cfg(feature = "cipher")]
fn ciphered() -> supdb::Encryption {
    supdb::Encryption::Cipher(supdb::StoreCipher::new(Gcm::of(&[0x5a; 32]), Gcm::of))
}

#[cfg(not(feature = "cipher"))]
fn ciphered() -> supdb::Encryption {
    panic!("cipher wants a build with --features cipher")
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let n = |i: usize| a[i].parse::<u64>().expect("a count");
    let (what, counts, words): (_, _, &[&str]) = match a.get(1).map(String::as_str) {
        Some("load") => ("load", 6, &["cipher", "short", "alone"]),
        Some("writes") => ("writes", 6, &["cipher", "alone"]),
        Some("passes") => ("passes", 10, &["cipher"]),
        _ => ("", usize::MAX, &[]),
    };
    let given = a.get(counts..).unwrap_or_default();
    if a.len() < counts || given.iter().any(|w| !words.contains(&w.as_str())) {
        eprintln!("beside_scans load   KEYS PASSES STATED DIR [cipher] [short] [alone]");
        eprintln!("beside_scans writes KEYS SECS   STATED DIR [cipher] [alone]");
        eprintln!(
            "beside_scans passes KEYS PASSES STATED DIR BATCH SCANNERS GETTERS RATE [cipher]"
        );
        std::process::exit(2);
    }
    let said = |w: &str| given.iter().any(|x| x == w);
    let (keys, times, stated, dir) = (n(2), n(3), n(4), &a[5]);
    let (batch, scanners, getters, rate) = match what {
        "passes" => (n(6), n(7), n(8), n(9)),
        _ => (1000, if said("alone") { 0 } else { 2 }, 0, 0),
    };
    let long = what == "load" && !said("short");
    let how = Beside {
        len: if long { 200_000 } else { 500 },
        from: long.then(Vec::new),
        rest: Duration::from_millis(u64::from(what != "passes" && !long)),
    };
    let opts = Options {
        memory_budget: (stated > 0).then_some(stated << 20),
        encryption: if said("cipher") {
            ciphered()
        } else {
            supdb::Encryption::None
        },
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
                done.peak.fetch_max(held().unwrap_or(0), Relaxed);
                std::thread::sleep(Duration::from_millis(10));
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
