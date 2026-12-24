//! What the first scan after a burst beside point reads costs, with the scans
//! and the whole read after it: the price of a burst left for the next scans
//! to file or build again (`supdb::Options::bursts_stand_down`).
//!
//!   first_scan SIZE ROUNDS PCT[,PCT...] ARM...
//!
//! ROUNDS times, for each ARM in an order that turns from one round to the
//! next: SIZE keys of the suite's shape loaded in key order into a store of
//! its own, synced and settled, and read whole a hundred entries a scan.
//! Then for each PCT in turn a burst that rewrites that share of the keys at
//! random, a thousand a commit with a thousand uniform point reads after
//! each; and straight after it two thousand scans of a hundred entries from
//! random keys, each timed, and one read of the whole store. The writer's
//! own handle makes every read; with `FIRST_SCAN_HANDLE=points` the point
//! reads go through the handle a reading thread would hold
//! (`Engine::thread_reader`), which looks at the last commit before the
//! reads that follow it, and with `FIRST_SCAN_HANDLE=all` the scans as well.
//! Neither is for LMDB, which holds a thread to one read transaction.
//!
//! A line a burst as it ends, and then each arm's medians over the rounds:
//! the burst with its point reads, in milliseconds a thousand writes; the
//! first scan, the slowest of the others and the middle one, in
//! microseconds; and the two thousand together and the whole read, in
//! milliseconds.
use std::time::Instant;
use supdb_bench::engines::{self, Batch, Engine, ThreadReader};
use supdb_bench::workload::{db_key_into, Payload, Rng};

/// Writes a commit, and the point reads after it.
const BATCH: usize = 1000;
/// Entries a scan.
const ENTRIES: usize = 100;
/// The scans after a burst.
const SCANS: usize = 2000;
/// What a line holds, by the names it is printed under.
const COLUMNS: [&str; 6] = [
    "ms/1000 writes",
    "first us",
    "slowest us",
    "middle us",
    "2000 ms",
    "whole ms",
];

/// The reads, through the writer's own handle or through another, which may
/// make the scans as well as the point reads.
struct Reads {
    handle: Option<Box<dyn ThreadReader>>,
    scans: bool,
}

impl Reads {
    /// The last commit seen, where the handle has to look for it.
    fn fresh(&mut self) {
        if let Some(h) = &mut self.handle {
            h.fresh().unwrap();
        }
    }
    fn get(&mut self, e: &mut dyn Engine, key: &[u8]) -> usize {
        match &mut self.handle {
            Some(h) => h.get(key).unwrap(),
            None => e.get(key).unwrap(),
        }
    }
    fn range(&mut self, e: &mut dyn Engine, from: &[u8]) -> usize {
        match &mut self.handle {
            Some(h) if self.scans => h.range(from, ENTRIES).unwrap(),
            _ => e.range(from, ENTRIES).unwrap(),
        }
    }
    /// The store read whole, in milliseconds.
    fn whole(&mut self, e: &mut dyn Engine, size: u64) -> f64 {
        let mut kb = [0u8; 16];
        let t = Instant::now();
        for from in (0..size).step_by(ENTRIES) {
            db_key_into(from, &mut kb);
            self.range(e, &kb);
        }
        t.elapsed().as_secs_f64() * 1e3
    }
}

/// One ARM's store loaded and taken through the bursts: a line for each.
fn round(arm: &str, size: u64, pcts: &[f64], by: &str, seed: u64) -> Vec<[f64; 6]> {
    let dir = std::env::temp_dir().join(format!("first-scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut e = engines::open(arm, &dir, 4).unwrap();
    let payload = Payload::new(100, 0.5, 0xE1);
    let (mut rng, mut vrng) = (Rng::new(seed), Rng::new(0xE1));
    let mut buf = Batch::with_capacity(BATCH, payload.value_size());
    let mut kb = [0u8; 16];
    for k in 0..size {
        db_key_into(k, &mut kb);
        buf.push(&kb, payload.get(&mut vrng));
        if buf.len() == BATCH {
            buf.flush(e.as_mut()).unwrap();
        }
    }
    buf.flush(e.as_mut()).unwrap();
    e.sync().unwrap();
    e.settle().unwrap();
    let mut reads = Reads {
        handle: (by != "writer").then(|| (e.thread_reader().unwrap())().unwrap()),
        scans: by == "all",
    };
    reads.whole(e.as_mut(), size);
    reads.whole(e.as_mut(), size);
    let mut out = Vec::new();
    for pct in pcts {
        let commits = ((size as f64 * pct / 100.0) as usize)
            .div_ceil(BATCH)
            .max(1);
        let t = Instant::now();
        for _ in 0..commits {
            for _ in 0..BATCH {
                db_key_into(rng.below(size), &mut kb);
                buf.push(&kb, payload.get(&mut vrng));
            }
            buf.flush_updates(e.as_mut()).unwrap();
            reads.fresh();
            for _ in 0..BATCH {
                db_key_into(rng.below(size), &mut kb);
                reads.get(e.as_mut(), &kb);
            }
        }
        let burst = t.elapsed().as_secs_f64() * 1e3 / commits as f64;
        let mut us: Vec<f64> = (0..SCANS)
            .map(|_| {
                db_key_into(rng.below(size - ENTRIES as u64), &mut kb);
                let t = Instant::now();
                reads.range(e.as_mut(), &kb);
                t.elapsed().as_secs_f64() * 1e6
            })
            .collect();
        let whole = reads.whole(e.as_mut(), size);
        let (first, all) = (us[0], us.iter().sum::<f64>() / 1e3);
        us.remove(0);
        us.sort_by(f64::total_cmp);
        out.push([burst, first, us[us.len() - 1], us[us.len() / 2], all, whole]);
    }
    drop(reads);
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
    out
}

fn line(what: &str, arm: &str, pct: f64, row: &[f64; 6]) {
    print!("{what:8} {arm:26} {pct:6}%");
    for (name, v) in COLUMNS.iter().zip(row) {
        print!("  {name} {v:10.2}");
    }
    println!();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 4 {
        eprintln!("first_scan SIZE ROUNDS PCT[,PCT...] ARM...");
        std::process::exit(2);
    }
    let size: u64 = args[0].parse().expect("SIZE");
    let rounds: usize = args[1].parse().expect("ROUNDS");
    let pcts: Vec<f64> = args[2]
        .split(',')
        .map(|p| p.parse().expect("PCT"))
        .collect();
    let arms = &args[3..];
    let by = std::env::var("FIRST_SCAN_HANDLE").unwrap_or("writer".into());
    assert!(["writer", "points", "all"].contains(&by.as_str()), "{by}");
    // An arm's lines, by burst and by round.
    let mut rows = vec![vec![Vec::new(); pcts.len()]; arms.len()];
    for r in 0..rounds {
        for i in 0..arms.len() {
            let a = (r + i) % arms.len();
            let bursts = round(&arms[a], size, &pcts, &by, 11 + r as u64);
            for (p, row) in bursts.into_iter().enumerate() {
                line(&format!("round {r}"), &arms[a], pcts[p], &row);
                rows[a][p].push(row);
            }
        }
    }
    for (p, pct) in pcts.iter().enumerate() {
        for (a, arm) in arms.iter().enumerate() {
            let mut mid = [0f64; 6];
            for (c, m) in mid.iter_mut().enumerate() {
                let mut v: Vec<f64> = rows[a][p].iter().map(|row| row[c]).collect();
                v.sort_by(f64::total_cmp);
                *m = v[v.len() / 2];
            }
            line("median", arm, *pct, &mid);
        }
    }
}
