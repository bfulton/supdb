//! Measurement only: a scan of long values under five layouts of a partition, by the place of the caller's buffer.
//!
//!     place_sweep VALUE KEYS ROUNDS LAPS
//!
//! A round makes one store of each layout anew (the lag sweep's: a shuffled load, synced and settled), and then times
//! scans of a hundred entries at every place of the buffer in every store, the two orders drawn, LAPS times over.
use std::{sync::atomic::Ordering, time::Instant};
use supdb_bench::engines::{self, Batch, Engine};
use supdb_bench::workload::{db_key_into, KeyDist, KeyGen, Payload, Permutation, Rng};

const LAYOUTS: [&str; 5] = ["old", "0", "64", "2048", "2516"];
const ODD: [usize; 8] = [4, 20, 36, 468, 1044, 2068, 2516, 3500];
const LINES: usize = usize::MAX - 1;
const LEN: usize = 100;

fn first_block(dir: &std::path::Path) -> Vec<u64> {
    let mut at: Vec<u64> = std::fs::read_dir(dir).unwrap().filter_map(|e| {
        let p = e.unwrap().path();
        if !p.extension().is_some_and(|x| x == "sup") { return None; }
        let b = std::fs::read(p).unwrap();
        let w = |at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        Some(w(w(48) as usize + 16))
    }).collect();
    at.sort_unstable();
    at
}

fn median(v: &mut [f64]) -> f64 { v.sort_by(f64::total_cmp); v[v.len() / 2] }

fn main() {
    let a: Vec<usize> = std::env::args().skip(1).map(|s| s.parse().expect("a number")).collect();
    let (value, keys, rounds, laps) = (a[0], a[1] as u64, a[2], a[3]);
    let places: Vec<usize> = (0..64).map(|i| i * 64).chain(ODD).chain([LINES]).collect();
    let scans = (8_000_000 / (LEN * value)).max(20);
    let mut rng = Rng::new(0x9A3E);
    // [round][layout][place] in ns an entry.
    let mut took = vec![vec![vec![0.0; places.len()]; LAYOUTS.len()]; rounds];
    for (round, took) in took.iter_mut().enumerate() {
        let root = std::env::temp_dir().join(format!("supdb-place-{}-{round}", std::process::id()));
        let payload = Payload::new(value, 0.5, 7);
        let mut stores: Vec<Option<Box<dyn Engine>>> = LAYOUTS.iter().map(|_| None).collect();
        for i in 0..LAYOUTS.len() {
            let l = (i + round) % LAYOUTS.len();
            let dir = root.join(LAYOUTS[l]);
            std::fs::create_dir_all(&dir).unwrap();
            // SAFETY: the stores made before are settled and write nothing.
            unsafe { std::env::set_var("PLACE_START", LAYOUTS[l]) };
            let mut e = engines::open("supdb-nocache", &dir, 4).unwrap();
            let (perm, mut vrng) = (Permutation::new(keys, 0x5EED), Rng::new(0xE1));
            let mut buf = Batch::with_capacity(1000, value);
            let mut kb = [0u8; 16];
            for i in 0..keys {
                db_key_into(perm.at(i), &mut kb);
                buf.push(&kb, payload.get(&mut vrng));
                if buf.len() == 1000 { buf.flush(e.as_mut()).unwrap(); }
            }
            buf.flush(e.as_mut()).unwrap();
            e.sync().unwrap();
            e.settle().unwrap();
            let at = first_block(&dir);
            println!("layout {round} {} partitions {} first block at {:?} in a page {:?}", LAYOUTS[l], at.len(), at[0], at.iter().map(|a| a % 4096).collect::<Vec<_>>());
            if LAYOUTS[l] == "old" { assert!(at.iter().all(|a| *a > 8192)) } else { assert!(at.iter().all(|a| *a == 4096 + LAYOUTS[l].parse::<u64>().unwrap())) }
            stores[l] = Some(e);
        }
        let mut samples = vec![vec![Vec::new(); places.len()]; LAYOUTS.len()];
        let mut kb = [0u8; 16];
        let mut pass = |e: &mut dyn Engine, seed: u64| {
            let mut g = KeyGen::new(KeyDist::Uniform, keys - LEN as u64, seed);
            let t = Instant::now();
            for _ in 0..scans { db_key_into(g.next(), &mut kb); assert_eq!(e.range(&kb, LEN).unwrap(), LEN * value); }
            t.elapsed().as_nanos() as f64 / (scans * LEN) as f64
        };
        for e in &mut stores { for s in 0..20 { pass(e.as_mut().unwrap().as_mut(), s); } }
        for lap in 0..laps {
            let mut order: Vec<(usize, usize)> = (0..places.len()).flat_map(|p| (0..LAYOUTS.len()).map(move |l| (p, l))).collect();
            for i in (1..order.len()).rev() { order.swap(i, (rng.next() % (i as u64 + 1)) as usize); }
            for (p, l) in order {
                engines::PLACE.store(places[p], Ordering::Relaxed);
                samples[l][p].push(pass(stores[l].as_mut().unwrap().as_mut(), lap as u64));
            }
        }
        for l in 0..LAYOUTS.len() { for p in 0..places.len() { took[l][p] = median(&mut samples[l][p]); } }
        drop(stores);
        std::fs::remove_dir_all(&root).unwrap();
    }
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    println!("\nvalue {value} keys {keys} rounds {rounds}: ns an entry; the change is of the rate against a start at 0, by round");
    for l in 0..LAYOUTS.len() {
        let of = |ps: std::ops::Range<usize>| -> (f64, Vec<f64>) {
            let m: Vec<f64> = took.iter().map(|t| mean(&t[l][ps.clone()])).collect();
            let c = took.iter().map(|t| (mean(&t[1][ps.clone()]) / mean(&t[l][ps.clone()]) - 1.0) * 100.0).collect();
            (mean(&m), c)
        };
        let by: Vec<f64> = (0..72).map(|p| mean(&took.iter().map(|t| t[l][p]).collect::<Vec<_>>())).collect();
        let (lo, hi) = (0..72).fold((0, 0), |(a, b), p| (if by[p] < by[a] { p } else { a }, if by[p] > by[b] { p } else { b }));
        for (name, ps) in [("64 places on a line", 0..64), ("8 off a line", 64..72), ("no copy", 72..73)] {
            let (m, c) = of(ps);
            println!("sweep {value} start {:5} {name:20} mean {m:7.1}  against 0 {:+5.1}%  by round {}", LAYOUTS[l], mean(&c), c.iter().map(|x| format!("{x:+.1}")).collect::<Vec<_>>().join(" "));
        }
        println!("sweep {value} start {:5} best {:.1} at {}, worst {:.1} at {}", LAYOUTS[l], by[lo], places[lo], by[hi], places[hi]);
    }
    for (p, at) in places.iter().enumerate().take(72) {
        println!("place {value} {at:5} {}", (0..LAYOUTS.len()).map(|l| format!("{:7.1}", mean(&took.iter().map(|t| t[l][p]).collect::<Vec<_>>()))).collect::<Vec<_>>().join(" "));
    }
}
