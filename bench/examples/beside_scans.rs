//! Commits beside two handles that scan, under a small memory: how long the
//! longest takes, and whether a process in a bounded group lives.
//!
//!   beside_scans load   KEYS PASSES STATED DIR [WORD...]
//!   beside_scans writes KEYS SECS   STATED DIR [WORD...]
//!
//! `load` puts KEYS keys in shuffled order PASSES times over, a commit a
//! thousand, beside scans of 200,000 keys from the store's start. `writes`
//! loads them once, settles, and then puts keys drawn at random for SECS
//! seconds, a commit two hundred, beside scans of 500 from a key drawn at
//! random, a millisecond between. STATED is `Options::memory_budget` in MiB,
//! 0 for none. The bound is the caller's: a control group with a limit that
//! the process is started in. DIR is made, and removed at the end; a killed
//! run leaves it.
//!
//! A WORD changes one thing: `cipher` keeps the store under AES-256-GCM, in
//! a build with `--features cipher`; `short` makes the scans of `load` those
//! of `writes`; `alone` starts no scan. The peak printed is of the process's
//! anonymous and shared memory over the timed part, read every 10 ms, and 0
//! where the platform does not say.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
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
    let [_, what, keys, times, stated, dir, words @ ..] = &a[..] else {
        eprintln!("beside_scans load|writes KEYS PASSES|SECS STATED DIR [cipher] [short] [alone]");
        std::process::exit(2);
    };
    if let Some(w) = words
        .iter()
        .find(|w| !["cipher", "short", "alone"].contains(&w.as_str()))
    {
        panic!("cipher, short or alone, and not {w}");
    }
    let said = |w: &str| words.iter().any(|x| x == w);
    let n = |s: &String| s.parse::<u64>().expect("a count");
    let (keys, times, stated) = (n(keys), n(times), n(stated));
    let writes = match what.as_str() {
        "load" => false,
        "writes" => true,
        _ => panic!("load or writes, and not {what}"),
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
    let mut took = Vec::new();
    if writes {
        pass(&mut db, keys, &mut took);
        db.flush().unwrap();
        db.settle().unwrap();
        took.clear();
    }
    let handles = if said("alone") { 0 } else { 2 };
    let readers: Vec<_> = (0..handles).map(|_| db.reader().unwrap()).collect();
    let short = writes || said("short");
    let peak = AtomicU64::new(0);
    let (stop, t) = (AtomicBool::new(false), Instant::now());
    std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(Relaxed) {
                peak.fetch_max(held().unwrap_or(0), Relaxed);
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        for (j, r) in readers.into_iter().enumerate() {
            let stop = &stop;
            s.spawn(move || {
                let mut x = j as u64 + 1;
                while !stop.load(Relaxed) {
                    if short {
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
        "{} commits in {:.1} s, longest {:.3} s, past 1 s {}, past 3 s {}, peak {} MiB",
        took.len(),
        t.elapsed().as_secs_f64(),
        took.iter().max().map_or(0.0, |d| d.as_secs_f64()),
        past(1),
        past(3),
        peak.load(Relaxed) >> 20
    );
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}
