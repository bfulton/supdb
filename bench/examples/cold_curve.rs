//! How long a store stays cold: each arm loaded as the suite loads it and
//! read through once, then over `TRIALS` trials a churn of memory of no
//! store's, and `ROUND` gets of keys no trial has read before, timed in
//! buckets of `BUCKET` gets, and the same keys again at once, timed the
//! same way: the price of a get by its place after the churn, cold beside
//! warm. Each bucket's median over the trials is printed.
//!
//!   cold_curve ARMS SIZE ROUND TRIALS
//!
//! `ARMS` comma-separated, each a store of its own in this process. From
//! the environment: `COLD_THREADS` (the cores), `COLD_MB` (each thread's
//! buffer, the last-level cache), `COLD_PASSES` (2), `COLD_BUCKET` (32) and
//! `COLD_FENCE`, one of which makes the processor end each get before it
//! begins the next.
//! A probe: no row reads it.

use std::time::Instant;
use supdb_bench::engines::{self, Engine};
use supdb_bench::machine::Machine;
use supdb_bench::workload::{db_key_into, Payload, Rng};

fn env(name: &str, or: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(or)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let arms: Vec<String> = a[1].split(',').map(String::from).collect();
    let size: u64 = a[2].parse().unwrap();
    let round: usize = a[3].parse().unwrap();
    let trials: usize = a[4].parse().unwrap();
    let m = Machine::detect();
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let threads = env("COLD_THREADS", cores);
    let mb = env("COLD_MB", m.l3 >> 20);
    let passes = env("COLD_PASSES", 2);
    let bucket = env("COLD_BUCKET", 32);
    let fence = env("COLD_FENCE", 0) > 0;
    assert!(!fence || cfg!(target_arch = "x86_64"), "x86 alone");
    eprintln!(
        "l3 {} MiB, {cores} cores; churn {threads} x {mb} MiB x {passes}",
        m.l3 >> 20
    );
    let payload = Payload::new(100, 0.5, 0xE1);
    let root = std::env::temp_dir().join(format!("supdb-coldcurve-{}", std::process::id()));
    let sizing = engines::Sizing {
        map_gb: 1,
        keys: size,
        bound: None,
        value: payload.value_size() as u64,
        batch: 1000,
        key: 16,
        prefix: 0,
        log_whole: false,
    };
    let mut es: Vec<Box<dyn Engine>> = Vec::new();
    for (i, arm) in arms.iter().enumerate() {
        let dir = root.join(format!("a{i}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut e = engines::open_sized(arm, &dir, &sizing).unwrap();
        let mut vrng = Rng::new(0xE1);
        let mut kb = [0u8; 16];
        let mut buf = engines::Batch::with_capacity(1000, payload.value_size());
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
        for i in 0..size {
            db_key_into(i, &mut kb);
            std::hint::black_box(e.get(&kb).unwrap());
        }
        es.push(e);
    }
    // Every key once, in an order of its own: a trial's keys are new.
    let mut order: Vec<u64> = (0..size).collect();
    let mut rng = Rng::new(0xC01D);
    for i in (1..order.len()).rev() {
        let j = rng.below(i as u64 + 1) as usize;
        order.swap(i, j);
    }
    let mut bufs: Vec<Vec<u8>> = (0..threads).map(|_| vec![1u8; mb << 20]).collect();
    let mut churn = || {
        let t = Instant::now();
        std::thread::scope(|s| {
            for b in bufs.iter_mut() {
                s.spawn(move || {
                    let mut x = 0u64;
                    for _ in 0..passes {
                        for i in (0..b.len()).step_by(64) {
                            x = x.wrapping_add(b[i] as u64);
                            b[i] = x as u8;
                        }
                    }
                    std::hint::black_box(x);
                });
            }
        });
        t.elapsed().as_secs_f64() * 1e3
    };
    let nb = round.div_ceil(bucket);
    let mut at = 0usize;
    for (ai, arm) in arms.iter().enumerate() {
        let e = es[ai].as_mut();
        let mut cold = vec![Vec::new(); nb];
        let mut warm = vec![Vec::new(); nb];
        let mut churn_ms = Vec::new();
        for _ in 0..trials {
            let ks: Vec<[u8; 16]> = (0..round)
                .map(|_| {
                    let mut kb = [0u8; 16];
                    db_key_into(order[at % order.len()], &mut kb);
                    at += 1;
                    kb
                })
                .collect();
            churn_ms.push(churn());
            for (pass, out) in [&mut cold, &mut warm].into_iter().enumerate() {
                for (b, chunk) in ks.chunks(bucket).enumerate() {
                    let t = Instant::now();
                    let mut n = 0;
                    for k in chunk {
                        n += e.get(k).unwrap();
                        #[cfg(target_arch = "x86_64")]
                        if fence {
                            // SAFETY: a load fence, of the base set.
                            unsafe { std::arch::x86_64::_mm_lfence() };
                        }
                    }
                    out[b].push(t.elapsed().as_nanos() as f64 / chunk.len() as f64);
                    assert_eq!(n, chunk.len() * 100, "{arm}: pass {pass}");
                }
            }
        }
        let med = |v: &mut Vec<f64>| {
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            v[v.len() / 2]
        };
        churn_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("{arm} {size}: churn {:.0} ms", churn_ms[churn_ms.len() / 2]);
        let mut line = String::new();
        for b in 0..nb {
            line += &format!(
                " {}:{:.0}/{:.0}",
                b * bucket,
                med(&mut cold[b]),
                med(&mut warm[b])
            );
        }
        println!("{arm} {size} cold/warm ns by get:{line}");
    }
    let _ = std::fs::remove_dir_all(&root);
}
