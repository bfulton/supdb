//! A store whose handles wrote and then stopped, scanned with no commit of
//! the writer's: an arm's ordered load and its sync, a pass of puts through
//! the threaded writers (`Engine::thread_writers`, which a store that shares
//! on demand takes through handles that write, `Options::share_on_write`),
//! the writers dropped, and then scan passes alone -- `size / 100` scans of
//! a hundred entries from uniform starts each, the row's count at the rung
//! -- with nothing written between them.
//!
//!   share_left ARMS [SIZE] [ROUNDS] [THREADS] [PASSES]
//!
//! `ARMS` is a comma-separated list, each arm a store of its own, made
//! afresh every round, the arms run by turns with the order turned a place
//! each round. `supdb-heldnoframes` shares on demand; `supdb-heldnoshare`
//! takes the threads' puts through the one writer, so its scans are the
//! block cache's after the same writes. Each round prints its passes'
//! rates in thousands of scans a second and the arm's share counters
//! after them: the tables installed and left, and the live tables scans
//! closed and settled (`Reader::leave_idle`).
//! `SHARE_LEFT_GAP_MS` sleeps that long after the writers drop, before
//! the first pass (none where not given). `SHARE_LEFT_KEEP=1` keeps the
//! writers alive and idle through the passes, as a pool's connections
//! that wrote and now only read, and scans through a reader of the arm's
//! (`Engine::thread_reader`) on a thread of its own, the writers' threads
//! parked until the passes end.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use supdb_bench::engines::{self, Batch, ThreadReader, ThreadWriter};
use supdb_bench::workload::{db_key_into, KeyDist, KeyGen, Payload, Rng};

const SCAN_LEN: usize = 100;
const BATCH: usize = 100;

fn get(c: &[(&'static str, f64)], n: &str) -> f64 {
    c.iter().find(|(m, _)| *m == n).map_or(0.0, |x| x.1)
}

#[inline(never)]
fn puts(w: &mut dyn ThreadWriter, lo: u64, hi: u64, payload: &Payload, seed: u64) {
    let mut vrng = Rng::new(seed);
    let mut kb = vec![[0u8; 16]; BATCH];
    let mut vals: Vec<Vec<u8>> = Vec::with_capacity(BATCH);
    let mut i = lo;
    while i < hi {
        let n = ((hi - i) as usize).min(BATCH);
        vals.clear();
        for (j, k) in kb.iter_mut().enumerate().take(n) {
            db_key_into(i + j as u64, k);
            vals.push(payload.get(&mut vrng).to_vec());
        }
        let pairs: Vec<(&[u8], &[u8])> = kb[..n]
            .iter()
            .zip(&vals)
            .map(|(k, v)| (k.as_slice(), v.as_slice()))
            .collect();
        w.update_batch(&pairs).unwrap();
        i += n as u64;
    }
}

#[inline(never)]
fn scans_by(size: u64, seed: u64, mut range: impl FnMut(&[u8])) -> f64 {
    let mut g = KeyGen::new(
        KeyDist::Uniform,
        size.saturating_sub(SCAN_LEN as u64).max(1),
        seed,
    );
    let n = (size / SCAN_LEN as u64).max(1);
    let mut kb = [0u8; 16];
    let t = Instant::now();
    for _ in 0..n {
        db_key_into(g.next(), &mut kb);
        range(&kb);
    }
    n as f64 / t.elapsed().as_secs_f64() / 1e3
}

fn scans(e: &mut dyn engines::Engine, size: u64, seed: u64) -> f64 {
    scans_by(size, seed, |k| {
        e.range(k, SCAN_LEN).unwrap();
    })
}

fn reader_scans(r: &mut dyn ThreadReader, size: u64, seed: u64) -> f64 {
    scans_by(size, seed, |k| {
        r.range(k, SCAN_LEN).unwrap();
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arms: Vec<String> = args
        .get(1)
        .map_or("supdb-heldnoframes,supdb-heldnoshare", |s| s.as_str())
        .split(',')
        .map(String::from)
        .collect();
    let size: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(100_000);
    let rounds: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(3);
    let threads: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(2);
    let passes: usize = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(5);
    let gap = std::env::var("SHARE_LEFT_GAP_MS")
        .ok()
        .and_then(|s| s.parse().ok())
        .map(Duration::from_millis);
    let keep = std::env::var("SHARE_LEFT_KEEP").is_ok_and(|v| v == "1");
    let payload = Payload::new(100, 0.5, 0xE1);
    let root = std::env::temp_dir().join(format!("supdb-shareleft-{}", std::process::id()));
    for round in 0..rounds {
        for a in 0..arms.len() {
            let arm = &arms[(a + round) % arms.len()];
            let dir = root.join(format!("{arm}-{round}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut e = engines::open(arm, &dir, &engines::Sizing::map(1)).unwrap();
            let mut vrng = Rng::new(0xE1);
            let mut buf = Batch::with_capacity(1000, payload.value_size());
            let mut kb = [0u8; 16];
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
            let before = scans(e.as_mut(), size, 7);
            let tw = Instant::now();
            let mut write_ms = 0.0;
            let mut rates = Vec::new();
            if keep {
                let open_reader = e.thread_reader().unwrap();
                let openers = e.thread_writers(threads).unwrap();
                let per = size / threads as u64;
                let (written, done) = (AtomicUsize::new(0), AtomicBool::new(false));
                std::thread::scope(|s| {
                    for (t, open) in openers.into_iter().enumerate() {
                        let (payload, written, done) = (&payload, &written, &done);
                        s.spawn(move || {
                            let mut w = open().unwrap();
                            let lo = per * t as u64;
                            puts(w.as_mut(), lo, lo + per, payload, 0xA0 + t as u64);
                            written.fetch_add(1, Ordering::AcqRel);
                            while !done.load(Ordering::Acquire) {
                                std::thread::park_timeout(Duration::from_millis(1));
                            }
                            drop(w);
                        });
                    }
                    let (written, done, rates, write_ms) =
                        (&written, &done, &mut rates, &mut write_ms);
                    s.spawn(move || {
                        let mut r = open_reader().unwrap();
                        while written.load(Ordering::Acquire) < threads {
                            std::thread::yield_now();
                        }
                        *write_ms = tw.elapsed().as_secs_f64() * 1e3;
                        if let Some(g) = gap {
                            std::thread::sleep(g);
                        }
                        for p in 0..passes {
                            rates.push(reader_scans(r.as_mut(), size, 11 + p as u64));
                        }
                        done.store(true, Ordering::Release);
                    });
                });
            } else {
                {
                    let openers = e.thread_writers(threads).unwrap();
                    let per = size / threads as u64;
                    std::thread::scope(|s| {
                        for (t, open) in openers.into_iter().enumerate() {
                            let payload = &payload;
                            s.spawn(move || {
                                let mut w = open().unwrap();
                                let lo = per * t as u64;
                                puts(w.as_mut(), lo, lo + per, payload, 0xA0 + t as u64);
                            });
                        }
                    });
                }
                write_ms = tw.elapsed().as_secs_f64() * 1e3;
                if let Some(g) = gap {
                    std::thread::sleep(g);
                }
                for p in 0..passes {
                    rates.push(scans(e.as_mut(), size, 11 + p as u64));
                }
            }
            let c = e.counters();
            println!(
                "{arm} round {round} size {size} threads {threads}: before {before:.1} writes {write_ms:.0} ms, after {} k scans/s; installs {:.0} leaves {:.0} closed {:.0} settled {:.0}",
                rates
                    .iter()
                    .map(|r| format!("{r:.1}"))
                    .collect::<Vec<_>>()
                    .join(" "),
                get(&c, "share_installs"),
                get(&c, "share_leaves"),
                get(&c, "share_closed"),
                get(&c, "share_settled"),
            );
            drop(e);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}
