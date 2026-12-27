//! Many reader handles over one store while its writer commits: the reads a
//! second, the CPU each takes, and the most memory the process holds.
//!
//!   handles ARMS [HANDLES] [SIZE] [SECONDS] [RATE]
//!
//! `ARMS` and `HANDLES` are comma-separated lists, and each pair of them is
//! a cell with a store of its own: loaded in key order, synced and settled.
//! Four threads, or one a handle where there are fewer, then take the handles
//! by turns, ten scans of a hundred keys from uniform starts a turn, while
//! the writer commits `RATE` batches a second, each of two keys that were
//! not there, among the ones that were, and two values replaced. Nothing is
//! sealed meanwhile unless the store seals of itself.
//!
//! `HANDLES_GETS=1` reads keys in place of the scans, a hundred a turn, drawn
//! by YCSB's scrambled Zipfian from the whole store. `SUPDB_MEMORY_BUDGET` states
//! the store's memory, as for the suite. The CPU is the whole process's, the
//! writer's and the store's own threads' with the readers'.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use supdb_bench::engines::{self, Batch, ReaderOpener};
use supdb_bench::run;
use supdb_bench::workload::{db_key_into, mix64, KeyDist, KeyGen, Payload, Rng};

const SCAN_LEN: usize = 100;
const THREADS: usize = 4;

fn mib(bytes: Option<u64>) -> u64 {
    bytes.unwrap_or(0) >> 20
}

fn cell(arm: &str, handles: usize, size: u64, seconds: u64, rate: u64, dir: &std::path::Path) {
    let gets = std::env::var("HANDLES_GETS").is_ok_and(|v| v == "1");
    let payload = Payload::new(100, 0.5, 0xE1);
    let mut vrng = Rng::new(0xE1);
    let mut e = engines::open(arm, dir, 1).unwrap();
    let mut buf = Batch::with_capacity(1000, payload.value_size());
    let mut kb = [0u8; 16];
    // The even numbers, so that a new key falls among them.
    for i in 0..size {
        db_key_into(i * 2, &mut kb);
        buf.push(&kb, payload.get(&mut vrng));
        if buf.len() == 1000 {
            buf.flush(e.as_mut()).unwrap();
        }
    }
    buf.flush(e.as_mut()).unwrap();
    e.sync().unwrap();
    e.settle().unwrap();
    let threads = handles.min(THREADS);
    let mut openers: Vec<Vec<ReaderOpener>> = (0..threads).map(|_| Vec::new()).collect();
    for h in 0..handles {
        openers[h % threads].push(e.thread_reader().unwrap());
    }
    let (stop, reads) = (AtomicBool::new(false), AtomicU64::new(0));
    let before = mib(run::anon_resident_bytes());
    let (mut most, mut n, mut at) = (before, 0u64, 0u64);
    let (t, cpu) = (Instant::now(), run::process_cpu_us());
    std::thread::scope(|s| {
        for (i, openers) in openers.into_iter().enumerate() {
            let (stop, reads) = (&stop, &reads);
            s.spawn(move || {
                let mut readers: Vec<_> = openers.into_iter().map(|o| o().unwrap()).collect();
                let (dist, turn) = if gets {
                    (KeyDist::Scrambled, 100)
                } else {
                    (KeyDist::Uniform, 10)
                };
                let mut g = KeyGen::new(dist, size, 7 + i as u64);
                let mut kb = [0u8; 16];
                while !stop.load(Ordering::Relaxed) {
                    for r in &mut readers {
                        for _ in 0..turn {
                            db_key_into(g.next() * 2, &mut kb);
                            if gets {
                                r.get(&kb).unwrap();
                            } else {
                                r.range(&kb, SCAN_LEN).unwrap();
                            }
                        }
                        reads.fetch_add(turn, Ordering::Relaxed);
                    }
                }
            });
        }
        while t.elapsed() < Duration::from_secs(seconds) {
            // The odd number after a key's is none's until it is written.
            let keys = [1, 1, 0, 0].map(|new| {
                at += 1;
                let mut kb = [0u8; 16];
                db_key_into(mix64(at) % size * 2 + new, &mut kb);
                (kb, payload.get(&mut vrng).to_vec())
            });
            let batch = keys.each_ref().map(|(k, v)| (&k[..], &v[..]));
            e.update_batch(&batch).unwrap();
            n += 1;
            if n.is_multiple_of(256) {
                most = most.max(mib(run::anon_resident_bytes()));
            }
            let due = Duration::from_nanos(n * 1_000_000_000 / rate.max(1));
            std::thread::sleep(due.saturating_sub(t.elapsed()));
        }
        stop.store(true, Ordering::Relaxed);
    });
    let (took, cpu) = (t.elapsed().as_secs_f64(), run::process_cpu_us() - cpu);
    let reads = reads.into_inner();
    println!(
        "{arm} handles={handles} reads/s={:.0} cpu-us/read={:.2} commits/s={:.0} anon-MiB={before}..{most}",
        reads as f64 / took,
        cpu as f64 / reads as f64,
        n as f64 / took,
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |n: usize, or: &str| args.get(n).map_or(or, |s| s.as_str()).to_string();
    let number = |n: usize, or: u64| args.get(n).and_then(|s| s.parse().ok()).unwrap_or(or);
    let (size, seconds, rate) = (number(3, 1_000_000), number(4, 5), number(5, 3_000));
    let root = std::env::temp_dir().join(format!("supdb-handles-{}", std::process::id()));
    for handles in arg(2, "1,4,16,64").split(',') {
        for arm in arg(1, "supdb-nocache,supdb").split(',') {
            let dir = root.join(arm);
            std::fs::create_dir_all(&dir).unwrap();
            cell(arm, handles.parse().unwrap(), size, seconds, rate, &dir);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}
