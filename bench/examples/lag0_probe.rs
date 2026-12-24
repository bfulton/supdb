//! The lag sweep's first point in its own shape, scan by scan: a fresh
//! store per round for each arm, the shuffled load of `size` keys through
//! `Batch` flushes of a thousand, its `sync`, the sweep's `sync` at the 0%
//! point, then `size / 100` scans of `len` entries from uniform keys,
//! each timed alone. The arms alternate round by round, the order swapped
//! every other round, and each round prints the first three scans and the
//! median beside the pass's sum, for a pass whose difference sits in its
//! first operations.
//!
//!     lag0_probe <armA,armB> <size> <rounds> [len]
//!
//! `len` is the scan's length, a hundred by default: `scripts/cost.sh`'s
//! `scan_long` probe runs it past the engine's rest stride (`SCAN_REST`,
//! 1024), which a store in the clear must walk as one scan.
use std::time::Instant;
use supdb_bench::engines::{self, Batch};
use supdb_bench::workload::{db_key_into, KeyDist, KeyGen, Payload, Permutation, Rng};

/// The probe's own heap, in glibc's place, with every block at a page's start.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "probe_heap/mod.rs"]
mod heap;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const HEAP_LEAST: usize = 4096;

/// The key a phase reads by, at the start of a page. libc's compare takes a
/// longer path, four instructions, where the low bits of its two addresses
/// or together near a page's end; from here the key adds none of them, so
/// the cost count (`scripts/cost.sh`) does not follow how deep the stack is.
#[repr(align(4096))]
struct PageStart([u8; 16]);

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

/// The engine's count of that name, none for an engine without it.
fn count(e: &dyn engines::Engine, name: &str) -> f64 {
    let counts = e.counters();
    counts.iter().find(|c| c.0 == name).map_or(0.0, |c| c.1)
}

/// Waits for the segment of the sync just answered, so that every scan
/// timed is of segments and none of the table the sync answered over: no
/// key left unsealed, and no replaced state left for the scans to look at,
/// one of which the thread that published the segment holds until its pass
/// ends. Each reading of the counts frees what it can.
fn landed(e: &dyn engines::Engine, arm: &str) {
    let from = Instant::now();
    while count(e, "unsealed_keys") + count(e, "retired_states") > 0.0 {
        assert!(from.elapsed().as_secs() < 120, "{arm}: no landing");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn main() {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    heap::placed(4096);
    let args: Vec<String> = std::env::args().collect();
    let arms: Vec<String> = args
        .get(1)
        .cloned()
        .unwrap_or("supdb".into())
        .split(',')
        .map(String::from)
        .collect();
    let size: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(30_000);
    let rounds: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(10);
    let len: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(100);
    let payload = Payload::new(100, 0.5, 0xE1);
    let scans = (size / 100).max(100);
    for round in 0..rounds {
        let order: Vec<&String> = if round % 2 == 0 {
            arms.iter().collect()
        } else {
            arms.iter().rev().collect()
        };
        for arm in order {
            // The process id at a fixed width: the store's path is in strings the
            // engine allocates and copies, and an id one digit longer moved the
            // allocator's count by a sixth under the cost job's count of one source
            // (scripts/cost.sh, the probes' toggles).
            let dir = std::env::temp_dir().join(format!(
                "supdb-lag0probe-{:010}-{round}-{arm}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let map_gb = supdb_bench::run::lmdb_map_gb(
                size,
                supdb_bench::run::KEY_SIZE + payload.value_size(),
            );
            let mut e = engines::open(arm, &dir, map_gb).unwrap();
            let perm = Permutation::new(size, 0x5EED);
            let mut vrng = Rng::new(0xE1);
            let mut buf = Batch::with_capacity(1000, payload.value_size());
            let mut place = PageStart([0; 16]);
            let kb = &mut place.0;
            for i in 0..size {
                db_key_into(perm.at(i), kb);
                buf.push(kb, payload.get(&mut vrng));
                if buf.len() == 1000 {
                    buf.flush(e.as_mut()).unwrap();
                }
            }
            buf.flush(e.as_mut()).unwrap();
            e.sync().unwrap();
            e.sync().unwrap();
            landed(e.as_ref(), arm);
            let mut g = KeyGen::new(KeyDist::Uniform, size, 0x1A7);
            let mut ns: Vec<u64> = Vec::with_capacity(scans as usize);
            for _ in 0..scans {
                db_key_into(g.next(), kb);
                let t = Instant::now();
                e.range(kb, len).unwrap();
                ns.push(t.elapsed().as_nanos() as u64);
            }
            assert_eq!(
                count(e.as_ref(), "unsealed_keys"),
                0.0,
                "{arm}: scans of a table"
            );
            let sum: u64 = ns.iter().sum();
            let mut sorted = ns.clone();
            sorted.sort_unstable();
            println!(
                "round {round} {arm} first {} {} {} median {} sum_us {}",
                ns[0],
                ns[1],
                ns[2],
                sorted[sorted.len() / 2],
                sum / 1000
            );
            drop(e);
            if std::env::var_os("LAG0_KEEP").is_none() {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }
    idle_said();
}
