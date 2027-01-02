//! Scans beside a writer that writes every key of a store again, in the
//! suite's own arm and keys: how fast each goes, second by second.
//!
//!   beside_ids KEYS DIR SCANNERS LEN REST_US RATE SHAPE BEFORE AFTER
//!
//! KEYS keys are loaded in order, a commit a thousand, synced and settled.
//! SCANNERS handles then scan LEN entries from a key drawn at random, with
//! REST_US microseconds between, for BEFORE seconds alone, beside a writer
//! that writes every key once more in a shuffled order at RATE keys a second
//! (0 as fast as it can), and for AFTER seconds alone again. SHAPE is `ids`
//! or `numbered`. The bound is the caller's: a control group with a limit.
//! Lines: `sec` a second, `part` a part, `count` what the store counted over
//! a part.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use supdb_bench::engines::{self, Sizing};
use supdb_bench::workload::{KeyMap, KeyShape, Payload, Permutation, Rng};

const BATCH: u64 = 1000;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let n = |i: usize| a[i].parse::<u64>().expect("a count");
    if a.len() != 10 {
        eprintln!("beside_ids KEYS DIR SCANNERS LEN REST_US RATE SHAPE BEFORE AFTER");
        std::process::exit(2);
    }
    let (keys, dir, scanners, len) = (n(1), std::path::PathBuf::from(&a[2]), n(3), n(4) as usize);
    let (rest, rate, before, after) = (n(5), n(6), n(8), n(9));
    let km = KeyMap::new(KeyShape::parse(&a[7]).expect("ids or numbered"), keys);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sizing = Sizing {
        map_gb: 16,
        keys,
        value: 100,
        batch: BATCH,
        ..Sizing::default()
    };
    let mut e = engines::open_sized("supdb", &dir, &sizing).unwrap();
    let payload = Payload::new(100, 0.5, 7);
    let mut rng = Rng::new(11);
    let t = Instant::now();
    let mut batch = |e: &mut dyn engines::Engine, at: &mut dyn FnMut(u64) -> u64, from: u64, load: bool| {
        let many = BATCH.min(keys - from);
        let mut kv: Vec<([u8; 16], Vec<u8>)> = Vec::with_capacity(many as usize);
        for i in from..from + many {
            let mut k = [0u8; 16];
            km.key_into(at(i), &mut k);
            kv.push((k, payload.get(&mut rng).to_vec()));
        }
        let items: Vec<(&[u8], &[u8])> = kv.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        match load {
            true => e.write_batch(&items).unwrap(),
            false => e.update_batch(&items).unwrap(),
        }
        many
    };
    let mut i = 0;
    while i < keys {
        i += batch(&mut *e, &mut |i| i, i, true);
    }
    e.sync().unwrap();
    e.settle().unwrap();
    println!("load {:.2} s", t.elapsed().as_secs_f64());
    let (stop, scans, blocked) = (AtomicBool::new(false), AtomicU64::new(0), AtomicU64::new(0));
    let (stop, scans, blocked) = (&stop, &scans, &blocked);
    let opened: Vec<_> = (0..scanners).map(|_| e.thread_reader().unwrap()).collect();
    std::thread::scope(|s| {
        for (j, open) in opened.into_iter().enumerate() {
            let km = &km;
            s.spawn(move || {
                let mut r = open().unwrap();
                let mut draw = Rng::new(0x5CA7 + j as u64);
                let mut k = [0u8; 16];
                while !stop.load(Relaxed) {
                    km.key_into(draw.next() % keys, &mut k);
                    let t = Instant::now();
                    r.range(&k, len).unwrap();
                    r.fresh().unwrap();
                    blocked.fetch_max(t.elapsed().as_micros() as u64, Relaxed);
                    scans.fetch_add(1, Relaxed);
                    if rest > 0 {
                        std::thread::sleep(Duration::from_micros(rest));
                    }
                }
            });
        }
        let mut c0 = e.counters();
        let mut part = |e: &mut dyn engines::Engine, name: &str, secs: u64, writes: bool| {
            let t = Instant::now();
            let (s0, mut last, mut done, mut last_done, mut at) = (scans.load(Relaxed), scans.load(Relaxed), 0u64, 0u64, 1u64);
            let order = Permutation::new(keys, 0x1A60);
            loop {
                let over = match writes {
                    true => done >= keys,
                    false => t.elapsed().as_secs() >= secs,
                };
                if t.elapsed().as_secs() >= at || over {
                    let now = scans.load(Relaxed);
                    println!("sec {name} {at} scans {} writes {} slowest_us {}", now - last, done - last_done, blocked.swap(0, Relaxed));
                    (last, last_done) = (now, done);
                    at = t.elapsed().as_secs() + 1;
                }
                if over {
                    break;
                }
                if writes && (rate == 0 || (done as f64) < t.elapsed().as_secs_f64() * rate as f64) {
                    done += batch(e, &mut |i| order.at(i), done, false);
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            let took = t.elapsed().as_secs_f64();
            println!("part {name} {took:.2} s, {:.0} scans a second, {:.0} writes a second", (scans.load(Relaxed) - s0) as f64 / took, done as f64 / took);
            let c1 = e.counters();
            let moved: Vec<String> = c1
                .iter()
                .map(|(k, v)| (k, v - c0.iter().find(|(x, _)| x == k).map_or(0.0, |(_, v)| *v)))
                .filter(|(_, v)| *v != 0.0)
                .map(|(k, v)| format!("{k}={v:.0}"))
                .collect();
            println!("count {name} {}", moved.join(" "));
            c0 = c1;
        };
        part(&mut *e, "before", before, false);
        part(&mut *e, "rewrite", 0, true);
        part(&mut *e, "after", after, false);
        stop.store(true, Relaxed);
    });
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
}
