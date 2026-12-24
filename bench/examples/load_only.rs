//! The suite's ordered load alone, for a profile: `size` keys in key order
//! through `Batch` flushes of a thousand, ending in the `sync` the suite's
//! load ends in, on one arm; `reps` stores in turn. Prints ops/s a store, and
//! nothing of a time under `SUPDB_IDLE_SLEEP=off`, the cost count's.
//! With `shuffled` the keys come in the shuffled load's order instead, the
//! suite's permutation and seed (`run::shuffled_load`). `LOAD_TRIM=1`
//! trims the allocator after each store, as the suite does.
//!
//!     load_only <arm> <size> <reps> [shuffled]
use std::time::{Duration, Instant};
use supdb_bench::engines::{self, Batch};
use supdb_bench::workload::{db_key_into, Payload, Permutation, Rng};

/// The process's sleeps said at its end: its stores' threads kept from
/// sleeping by the suite (`engines::idle_sleep_env`, scripts/cost.sh), and
/// the count held to none.
fn idle_said() {
    if !supdb_bench::engines::idle_sleep_env() {
        eprintln!(
            "supdb-idle off=1 sleeps={}",
            supdb::db::idle_process_sleeps()
        );
    }
}

/// A store's load by its batches' times and its rates.
fn said(arm: &str, rep: usize, size: u64, batches: &[f64], loaded: Duration, all: Duration) {
    let mut sorted = batches.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let med = sorted[sorted.len() / 2];
    let slow = batches.iter().filter(|&&b| b > 2.0 * med).count();
    let slow_sum: f64 = batches.iter().filter(|&&b| b > 2.0 * med).sum();
    let slow_at: Vec<String> = batches
        .iter()
        .enumerate()
        .filter(|(_, &b)| b > 2.0 * med)
        .take(16)
        .map(|(i, b)| format!("{i}:{b:.0}"))
        .collect();
    println!(
        "  batches us: first {:.0} {:.0} {:.0} median {:.0} p90 {:.0} max {:.0}; {} over 2x median summing {:.1} ms",
        batches.first().copied().unwrap_or(0.0),
        batches.get(1).copied().unwrap_or(0.0),
        batches.get(2).copied().unwrap_or(0.0),
        med,
        sorted[sorted.len() * 9 / 10],
        sorted[sorted.len() - 1],
        slow,
        slow_sum / 1e3
    );
    println!("  slow batches (index:us): {}", slow_at.join(" "));
    println!(
        "{arm} rep {rep}: {:.2} M ops/s over the commits, {:.2} M ops/s with the sync ({:.1} ms + {:.1} ms)",
        size as f64 / loaded.as_secs_f64() / 1e6,
        size as f64 / all.as_secs_f64() / 1e6,
        loaded.as_secs_f64() * 1e3,
        (all - loaded).as_secs_f64() * 1e3
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arm = args.get(1).cloned().unwrap_or("supdb-ingest".into());
    let size: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(300_000);
    let reps: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(3);
    let shuffled = args.get(4).is_some_and(|s| s == "shuffled");
    let perm = Permutation::new(size, 0x5EED);
    let payload = Payload::new(100, 0.5, 0xE1);
    // Named without the process id, so its path is as long in every run:
    // the cost count (scripts/cost.sh) compares two runs' file calls by
    // their instructions. Two runs at once want a TMPDIR each.
    let root = std::env::temp_dir().join("supdb-loadonly");
    let mut kb = [0u8; 16];
    for rep in 0..reps {
        let dir = root.join(format!("r{rep}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let map_gb =
            supdb_bench::run::lmdb_map_gb(size, supdb_bench::run::KEY_SIZE + payload.value_size());
        let mut e = engines::open(&arm, &dir, map_gb).unwrap();
        let mut vrng = Rng::new(0xE1);
        let mut buf = Batch::with_capacity(1000, payload.value_size());
        // Each batch's flush timed on its own, for the shape of the
        // commits: the first few, the median and the slowest.
        let mut batches: Vec<f64> = Vec::new();
        let t = Instant::now();
        for i in 0..size {
            db_key_into(if shuffled { perm.at(i) } else { i }, &mut kb);
            buf.push(&kb, payload.get(&mut vrng));
            if buf.len() == 1000 {
                let tb = Instant::now();
                buf.flush(e.as_mut()).unwrap();
                batches.push(tb.elapsed().as_secs_f64() * 1e6);
            }
        }
        // The last, partial batch timed as the others are: for a load under a
        // thousand keys it is the only one.
        if !buf.is_empty() {
            let tb = Instant::now();
            buf.flush(e.as_mut()).unwrap();
            batches.push(tb.elapsed().as_secs_f64() * 1e6);
        }
        let loaded = t.elapsed();
        // The closing sync before anything is reported, so the report's own
        // time is neither counted as the sync's nor given to the engine's
        // background work to finish ahead of it.
        e.sync().unwrap();
        let all = t.elapsed();
        // Under the cost count nobody reads the times, and what it takes to
        // sort and print them follows them (scripts/cost.sh).
        if engines::idle_sleep_env() {
            said(&arm, rep, size, &batches, loaded, all);
        }
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
        // `LOAD_TRIM=1`: the allocator trimmed after each store, as the
        // suite trims after every store it drops (`run::release_freed_memory`),
        // so a store meets the fresh pages the suite's stores meet.
        if std::env::var_os("LOAD_TRIM").is_some() {
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            // SAFETY: plain integers in and out; returning free pages is
            // what it is for.
            unsafe {
                libc::malloc_trim(0);
            }
        }
    }
    idle_said();
}
