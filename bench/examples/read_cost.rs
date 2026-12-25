//! What one read costs an arm, over a store in one of three states: a point
//! read and a scan of a hundred entries of the store as its ordered load
//! left it, and a scan of fifty after the updates of the suite's mixes B, A
//! and F (`mix100`, `run::MIX_ORDER`), whose hot keys lie side by side.
//!
//!   read_cost ARM SIZE get|scan|mix [OPS] [zipf|scrambled]
//!
//! Each prints the nanoseconds an operation of `OPS` of them, natively, and
//! where the arm is RocksDB's what its own `PerfContext` counts of them. The
//! instructions, the reads and writes of memory and the simulated misses are
//! callgrind's, toggled on the one function the operations run in:
//!
//!   valgrind --tool=callgrind --cache-sim=yes --collect-atstart=no \
//!     --toggle-collect='read_cost::measured' \
//!     target/release/examples/read_cost ARM SIZE scan 2000
//!
//! The operations run twice, the first time uncounted: it is what faults the
//! store in, and fills the caches a suite's pass finds full.
use std::hint::black_box;
use std::time::Instant;
use supdb_bench::engines::{self, Batch, Engine};
use supdb_bench::workload::{db_key_into, KeyDist, KeyGen, Payload, Rng};

/// The entries a scan of each kind takes, none for a point read.
fn entries(kind: &str) -> Option<usize> {
    match kind {
        "get" => None,
        "scan" => Some(100),
        "mix" => Some(50),
        _ => panic!("read_cost: {kind} is none of get, scan and mix"),
    }
}

#[inline(always)]
fn run(e: &mut dyn Engine, keys: &[[u8; 16]], entries: Option<usize>) -> usize {
    let mut n = 0;
    for k in keys {
        n += match entries {
            None => e.get(k).unwrap(),
            Some(m) => e.range(k, m).unwrap(),
        };
    }
    n
}

#[inline(never)]
fn warming(e: &mut dyn Engine, keys: &[[u8; 16]], entries: Option<usize>) -> usize {
    run(e, keys, entries) + black_box(1) - 1
}

/// The operations a count is taken over, and nothing else.
#[inline(never)]
fn measured(e: &mut dyn Engine, keys: &[[u8; 16]], entries: Option<usize>) -> usize {
    run(e, keys, entries) + black_box(2) - 2
}

fn draw(dist: KeyDist, size: u64, seed: u64, n: usize) -> Vec<[u8; 16]> {
    let mut g = KeyGen::new(dist, size, seed);
    let mut kb = [0u8; 16];
    let one = |_| {
        db_key_into(g.next(), &mut kb);
        kb
    };
    (0..n).map(one).collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, arm, size, kind, rest @ ..] = &args[..] else {
        panic!("read_cost ARM SIZE get|scan|mix [OPS] [zipf|scrambled]");
    };
    let size: u64 = size.parse().unwrap();
    let ops: usize = rest.first().map_or(20_000, |s| s.parse().unwrap());
    let hot = match rest.get(1).map(String::as_str) {
        None | Some("zipf") => KeyDist::Zipfian,
        Some("scrambled") => KeyDist::Scrambled,
        Some(d) => panic!("read_cost: {d} is neither zipf nor scrambled"),
    };
    let entries = entries(kind);
    let dir = std::env::temp_dir().join(format!("supdb-readcost-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let payload = Payload::new(100, 0.5, 0xE1);
    let sizing = engines::Sizing {
        map_gb: 1.max((size >> 21) as usize),
        keys: size,
        bound: None,
        value: payload.value_size() as u64,
        batch: 1000,
        key: 16,
        prefix: 0,
        log_whole: false,
    };
    let mut e = engines::open_sized(arm, &dir, &sizing).unwrap();
    let mut vrng = Rng::new(0xE1);
    let mut kb = [0u8; 16];
    let mut buf = Batch::with_capacity(1000, payload.value_size());
    for i in 0..size {
        db_key_into(i, &mut kb);
        buf.push(&kb, payload.get(&mut vrng));
        if buf.len() == 1000 {
            buf.flush(e.as_mut()).unwrap();
        }
    }
    buf.flush(e.as_mut()).unwrap();
    e.sync().unwrap();
    e.settle().unwrap();
    let dist = if kind == "mix" {
        // B's twentieth, then half of A and of F, each of a sixth of the
        // keys, a hundred a commit, and no settle after them, as a pass
        // leaves them.
        let each = size as usize / 6;
        let made = each / 20 + each / 2 + each / 2;
        for chunk in draw(hot, size, 0x22, made).chunks(100) {
            let vals: Vec<Vec<u8>> = chunk
                .iter()
                .map(|_| payload.get(&mut vrng).to_vec())
                .collect();
            let pairs: Vec<(&[u8], &[u8])> = chunk
                .iter()
                .zip(&vals)
                .map(|(k, v)| (k.as_slice(), v.as_slice()))
                .collect();
            e.update_batch(&pairs).unwrap();
        }
        hot
    } else {
        KeyDist::Uniform
    };
    let keys = draw(dist, size, 0x33, ops);
    black_box(warming(e.as_mut(), &keys, entries));
    #[cfg(feature = "rocksdb")]
    let mut perf = {
        use rocksdb::perf::{set_perf_stats, PerfContext, PerfStatsLevel};
        set_perf_stats(PerfStatsLevel::EnableCount);
        PerfContext::default()
    };
    #[cfg(feature = "rocksdb")]
    perf.reset();
    let t = Instant::now();
    let got = measured(e.as_mut(), &keys, entries);
    let ns = t.elapsed().as_nanos() as f64 / ops as f64;
    println!(
        "{arm} {size} {kind}: {ns:.0} ns an operation of {ops}, {:.1} bytes or entries each",
        got as f64 / ops as f64
    );
    #[cfg(feature = "rocksdb")]
    if arm.starts_with("rocksdb") {
        use rocksdb::perf::PerfMetric::*;
        for (name, m) in [
            ("internal keys skipped", InternalKeySkippedCount),
            ("sources sought", SeekChildSeekCount),
            ("steps in a memtable", NextOnMemtableCount),
            ("key comparisons", UserKeyComparisonCount),
            ("blocks found cached", BlockCacheHitCount),
            ("blocks read", BlockReadCount),
            ("bytes a get returned", GetReadBytes),
        ] {
            println!("  {name}: {:.1}", perf.metric(m) as f64 / ops as f64);
        }
    }
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
}
