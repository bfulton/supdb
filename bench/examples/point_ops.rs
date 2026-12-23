//! Point gets and puts on one arm with the harness out of the loop: the
//! suite's ordered load and its sync, then the phases a mix is made of,
//! each over keys and values drawn before its clock starts, so a phase's
//! time and its instruction count (callgrind, toggled on the phase's
//! function) are the engine's and the loop's alone.
//!
//!   point_ops ARM [SIZE] [REPS] [DIST] [ROUNDS]
//!
//! `ARM` is any of the suite's, or several of them comma-separated, each a
//! store of its own in this one process and the read phases run by turns
//! (`by_turns`; `REPS` is then unused), or `proto`: the probe's own table of records
//! written in place (`supdb_bench::proto`), driven as the arms are; or
//! `proto-log`, the same code over FASTER's layout, an index of words over
//! records packed at their own lengths.
//!
//! The phases, each `OPS` operations (a sixth of the keys, the mixes'
//! count, and at least a thousand), in the order a pass runs them:
//!
//!   read-pass     as many uniform gets as keys, the suite's read pass,
//!                 which is also what faults the store in for the rest
//!   reads-clean   gets over the store as loaded
//!   updates       puts of keys that exist, a hundred a commit
//!   reads-dirty   gets over the store the updates left
//!   half          a get or a put by turns, the puts a hundred a commit
//!
//! The two read phases over a mix's keys go over them `ROUNDS` times (6
//! where not given), since a sixth of a small store's keys is read in a
//! millisecond or two and a rate over that is the host's; 1 for an
//! instruction count, which a second round only repeats.
//!
//! `DIST` is `uniform` (the default), `zipf` (YCSB's scrambled Zipfian) or
//! `zipf-plain` (the Zipfian unscrambled, the first mix family's). A get's
//! key never depends on the get before it, as the suite's do not.
//!
//! The updates cross the engine's seal cap, a tenth of the store, so the
//! reads after them are of a store with a seal in flight and then a piece:
//! natively the seal lands a few milliseconds into `reads-dirty`, and under
//! valgrind, whose seal thread runs fifty times slow, it never does, so a
//! count taken there is of a frozen table where the native reads are over
//! a piece. From the environment:
//!
//!   POINT_OPS_LAND=1     the seal joined before `reads-dirty`: the store
//!                        with its piece, for a count or a profile of it
//!   POINT_OPS_SHAPE=1    the store's shape and the reads by the path that
//!                        answered them, after each phase, on stderr; a
//!                        counter read takes the writer's upkeep home, so
//!                        the run's rates are not read
//!   POINT_OPS_ROUNDS=1   `reads-dirty` timed a round at a time, for a
//!                        cost its first round pays once
//!   POINT_OPS_SCAN_THREADS=N  with several arms, after `read-pass`, the
//!                        suite's threaded scan pass on N threads, each
//!                        through a handle of its own, for the store and
//!                        the process that pass leaves the mixes
//!   POINT_OPS_CHURN_MB=N  with several arms, before the clean reads,
//!                        three threads walking N megabytes each of no
//!                        store's, ten times: the control for that pass
//!   POINT_OPS_CHURN_EACH=1  with the churn, the churn again before every
//!                        round of the clean reads, each round first touches
//!   POINT_OPS_DIRTY_ROUNDS=N  `reads-dirty` over its keys N times where the
//!                        other read phase takes `ROUNDS`, for a profile of
//!                        one of the two
//!   POINT_OPS_BOUND=N    the store sized for a memory bound of N bytes
//!                        and run without one (FASTER's index and log,
//!                        `engines::faster_sizes`), for its peak memory
//!   POINT_OPS_SCAN=1     after `read-pass`, the suite's scan pass: a scan
//!                        of a hundred entries from every hundredth key in
//!                        no order, which builds the block cache a scan
//!                        pass leaves behind for the mixes after it
//!   POINT_OPS_CLASSES=1  after `reads-dirty`, gets of the keys the live
//!                        table answers, of the keys the piece answers
//!                        (with `POINT_OPS_LAND`) and of the keys no update
//!                        wrote, each class read over and over: what a get
//!                        of each costs warm and with every branch learned
use std::time::Instant;
use supdb_bench::engines::{self, Engine};
use supdb_bench::workload::{db_key_into, KeyDist, KeyGen, Payload, Rng};

const BATCH: usize = 100;

fn keys(dist: KeyDist, size: u64, seed: u64, n: usize) -> Vec<[u8; 16]> {
    let mut g = KeyGen::new(dist, size, seed);
    (0..n)
        .map(|_| {
            let mut kb = [0u8; 16];
            db_key_into(g.next(), &mut kb);
            kb
        })
        .collect()
}

#[inline(always)]
fn reads(e: &mut dyn Engine, ks: &[[u8; 16]], rounds: usize) -> usize {
    let mut n = 0;
    for _ in 0..rounds {
        for k in ks {
            n += e.get(k).unwrap();
        }
    }
    n
}

// One function a phase, so that callgrind's inclusive rows name them apart;
// each holds a constant of its own, or the linker folds the three into one.
#[inline(never)]
fn phase_read_pass(e: &mut dyn Engine, ks: &[[u8; 16]]) -> usize {
    reads(e, ks, 1) + std::hint::black_box(1) - 1
}
#[inline(never)]
fn phase_reads_clean(e: &mut dyn Engine, ks: &[[u8; 16]], rounds: usize) -> usize {
    reads(e, ks, rounds) + std::hint::black_box(2) - 2
}
#[inline(never)]
fn phase_reads_dirty(e: &mut dyn Engine, ks: &[[u8; 16]], rounds: usize) -> usize {
    reads(e, ks, rounds) + std::hint::black_box(3) - 3
}

// The classes' reads, one function a class (`POINT_OPS_CLASSES`), so that
// callgrind can be toggled on each.
#[inline(never)]
fn phase_class_live(e: &mut dyn Engine, ks: &[[u8; 16]], rounds: usize) -> usize {
    reads(e, ks, rounds) + std::hint::black_box(4) - 4
}
#[inline(never)]
fn phase_class_piece(e: &mut dyn Engine, ks: &[[u8; 16]], rounds: usize) -> usize {
    reads(e, ks, rounds) + std::hint::black_box(5) - 5
}
#[inline(never)]
fn phase_class_partition(e: &mut dyn Engine, ks: &[[u8; 16]], rounds: usize) -> usize {
    reads(e, ks, rounds) + std::hint::black_box(6) - 6
}

#[inline(never)]
fn phase_updates(e: &mut dyn Engine, ks: &[[u8; 16]], vals: &[Vec<u8>]) {
    let mut pairs: Vec<(&[u8], &[u8])> = Vec::with_capacity(BATCH);
    for (chunk, vs) in ks.chunks(BATCH).zip(vals.chunks(BATCH)) {
        pairs.clear();
        for (k, v) in chunk.iter().zip(vs) {
            pairs.push((k.as_slice(), v.as_slice()));
        }
        e.update_batch(&pairs).unwrap();
    }
}

#[inline(never)]
fn phase_half(e: &mut dyn Engine, ks: &[[u8; 16]], vals: &[Vec<u8>]) -> usize {
    let mut pairs: Vec<(&[u8], &[u8])> = Vec::with_capacity(BATCH);
    let mut n = 0;
    for (i, k) in ks.iter().enumerate() {
        if i % 2 == 0 {
            n += e.get(k).unwrap();
        } else {
            pairs.push((k.as_slice(), vals[i / 2].as_slice()));
            if pairs.len() == BATCH {
                e.update_batch(&pairs).unwrap();
                pairs.clear();
            }
        }
    }
    if !pairs.is_empty() {
        e.update_batch(&pairs).unwrap();
    }
    n
}

/// The dirty reads' keys by where they are answered (`POINT_OPS_CLASSES`):
/// keys the last updates of `k2` wrote, which the live table holds; keys
/// only its first updates wrote, which the piece holds where a seal has
/// landed (`POINT_OPS_LAND`); and keys no update wrote, the partition's,
/// each class in a fixed shuffle.
fn classes(k0: &[[u8; 16]], k2: &[[u8; 16]]) -> Vec<(&'static str, Vec<[u8; 16]>)> {
    let tail = k2.len() / 8;
    let late: std::collections::HashSet<[u8; 16]> = k2[k2.len() - tail..].iter().copied().collect();
    let all: std::collections::HashSet<[u8; 16]> = k2.iter().copied().collect();
    let early: std::collections::HashSet<[u8; 16]> = k2[..k2.len() / 4]
        .iter()
        .copied()
        .filter(|k| !k2[k2.len() / 4..].contains(k))
        .collect();
    let untouched: Vec<[u8; 16]> = k0
        .iter()
        .copied()
        .filter(|k| !all.contains(k))
        .take(4096)
        .collect();
    let mut classes: Vec<(&str, Vec<[u8; 16]>)> = vec![
        ("live", late.into_iter().collect()),
        ("piece", early.into_iter().collect()),
        ("partition", untouched),
    ];
    for (_, ks) in classes.iter_mut() {
        ks.sort_unstable();
        // A fixed shuffle, so the reads are in no key order.
        let mut r = Rng::new(0xC1A5);
        for i in (1..ks.len()).rev() {
            ks.swap(i, (r.next() % (i as u64 + 1)) as usize);
        }
    }
    classes
}

/// Several arms in one process (`ARM` a comma-separated list): each its
/// own store, loaded and read through once, then the two read phases by
/// turns, a round of each arm at a time with the order turned a place each
/// round, the updates between them; the median and range of each arm's
/// rounds, nanoseconds a get. On this host one process's memory reads a
/// factor apart from the next one's, so a comparison is made inside one.
fn by_turns(arms: &[String], size: u64, dist: KeyDist, rounds: usize) {
    let ops = ((size / 6).max(1_000)) as usize;
    let payload = Payload::new(100, 0.5, 0xE1);
    let root = std::env::temp_dir().join(format!("supdb-pointops-{}", std::process::id()));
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
        es.push(e);
    }
    let k0 = keys(KeyDist::Uniform, size, 7, size as usize);
    let k1 = keys(dist, size, 0x11, ops);
    let k2 = keys(dist, size, 0x22, ops);
    let k3 = keys(dist, size, 0x33, ops);
    let mut vrng = Rng::new(0xE2);
    let vals: Vec<Vec<u8>> = (0..ops).map(|_| payload.get(&mut vrng).to_vec()).collect();
    for e in es.iter_mut() {
        phase_read_pass(e.as_mut(), &k0);
    }
    // The suite's threaded scan pass after the read pass, on request
    // (`POINT_OPS_SCAN_THREADS=N`): N threads, each through a handle of
    // its own (`Engine::thread_reader`), each making a store's worth of
    // scans of a hundred entries from uniform starts, as `scan-threaded`
    // does before the mixes. An arm with no scan skips it.
    let scan_threads: usize = std::env::var("POINT_OPS_SCAN_THREADS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    for e in es.iter_mut().filter(|_| scan_threads > 0) {
        let openers: Vec<_> = (0..scan_threads)
            .map(|_| e.thread_reader().unwrap())
            .collect();
        std::thread::scope(|s| {
            for (i, open) in openers.into_iter().enumerate() {
                let starts = keys(KeyDist::Uniform, size, 0x5C00 + i as u64, size as usize);
                s.spawn(move || {
                    let mut r = open().unwrap();
                    let mut n = 0usize;
                    for k in &starts {
                        match r.range(k, 100) {
                            Ok(b) => n += b,
                            Err(_) => break,
                        }
                    }
                    std::hint::black_box(n);
                });
            }
        });
    }
    // The control for that pass's churn, on request
    // (`POINT_OPS_CHURN_MB=N`): three threads each walking a buffer of N
    // megabytes of no store's ten times, a line at a time, the last thing
    // before the clean reads, for every arm alike.
    let churn_mb: usize = std::env::var("POINT_OPS_CHURN_MB")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    // Three buffers made once and held, so that a churn is the walk and not
    // the pages' faults and zeroing as well.
    let mut bufs: Vec<Vec<u8>> = (0..3)
        .map(|_| {
            if churn_mb > 0 {
                vec![1u8; churn_mb << 20]
            } else {
                Vec::new()
            }
        })
        .collect();
    let mut churn = move || {
        std::thread::scope(|s| {
            for buf in bufs.iter_mut() {
                s.spawn(move || {
                    let mut x = 0u64;
                    for _ in 0..10 {
                        for i in (0..buf.len()).step_by(64) {
                            x = x.wrapping_add(buf[i] as u64);
                            buf[i] = x as u8;
                        }
                    }
                    std::hint::black_box(x);
                });
            }
        });
    };
    // The churn before every round of the clean reads as well, on request
    // (`POINT_OPS_CHURN_EACH=1`), so that every round is of first touches
    // on a cache that holds none of the store: what a profile of the cold
    // gets is taken over.
    let churn_each = churn_mb > 0 && std::env::var_os("POINT_OPS_CHURN_EACH").is_some();
    if churn_mb > 0 {
        churn();
    }
    let ns = |t: Instant, n: usize| t.elapsed().as_nanos() as f64 / n as f64;
    let n = es.len();
    let mut turns = |es: &mut Vec<Box<dyn Engine>>, ks: &[[u8; 16]], clean: bool| {
        let mut t_arm = vec![Vec::new(); n];
        for r in 0..rounds {
            for j in 0..n {
                let i = (j + r) % n;
                if clean && churn_each {
                    churn();
                }
                let t = Instant::now();
                let b = if clean {
                    phase_reads_clean(es[i].as_mut(), ks, 1)
                } else {
                    phase_reads_dirty(es[i].as_mut(), ks, 1)
                };
                t_arm[i].push(ns(t, ks.len()));
                std::hint::black_box(b);
            }
        }
        t_arm
    };
    let report = |name: &str, t_arm: Vec<Vec<f64>>| {
        // Each arm over the first round by round: the host's speed moves
        // over seconds, a round is a millisecond or two, so a ratio taken
        // inside one round is what survives it.
        let first = t_arm[0].clone();
        for (arm, v) in arms.iter().zip(&t_arm).skip(1) {
            let mut r: Vec<f64> = v.iter().zip(&first).map(|(a, b)| a / b).collect();
            r.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!(
                "{name} {arm} over {}: median {:.3}, {:.3}-{:.3} round by round",
                arms[0],
                r[r.len() / 2],
                r[0],
                r[r.len() - 1]
            );
        }
        for (arm, mut v) in arms.iter().zip(t_arm) {
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!(
                "{name} {arm} {size}: median {:.1} ns a get, {:.1}-{:.1} over {} rounds",
                v[v.len() / 2],
                v[0],
                v[v.len() - 1],
                v.len()
            );
        }
    };
    let clean = turns(&mut es, &k1, true);
    report("reads-clean", clean);
    for e in es.iter_mut() {
        phase_updates(e.as_mut(), &k2, &vals);
        if std::env::var_os("POINT_OPS_LAND").is_some() {
            e.settle().unwrap();
        }
    }
    let dirty = turns(&mut es, &k3, false);
    report("reads-dirty", dirty);
    if std::env::var_os("POINT_OPS_CLASSES").is_some() {
        for (name, ks) in classes(&k0, &k2) {
            let reps = (200_000 / ks.len().max(1)).max(1);
            let mut t_arm = vec![Vec::new(); n];
            for r in 0..rounds {
                for j in 0..n {
                    let i = (j + r) % n;
                    let t = Instant::now();
                    let b = match name {
                        "live" => phase_class_live(es[i].as_mut(), &ks, reps),
                        "piece" => phase_class_piece(es[i].as_mut(), &ks, reps),
                        _ => phase_class_partition(es[i].as_mut(), &ks, reps),
                    };
                    t_arm[i].push(ns(t, ks.len() * reps));
                    std::hint::black_box(b);
                }
            }
            report(&format!("class-{name} ({} keys)", ks.len()), t_arm);
        }
    }
    drop(es);
    let _ = std::fs::remove_dir_all(&root);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arm = args.get(1).cloned().unwrap_or("supdb-ingest".into());
    if arm.contains(',') {
        let arms: Vec<String> = arm.split(',').map(String::from).collect();
        let size: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(100_000);
        let dist = match args.get(4).map(String::as_str) {
            Some("zipf") => KeyDist::Scrambled,
            Some("zipf-plain") => KeyDist::Zipfian,
            _ => KeyDist::Uniform,
        };
        let rounds: usize = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(6);
        by_turns(&arms, size, dist, rounds);
        return;
    }
    let size: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(100_000);
    let reps: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(3);
    let dist = match args.get(4).map(String::as_str) {
        Some("zipf") => KeyDist::Scrambled,
        Some("zipf-plain") => KeyDist::Zipfian,
        _ => KeyDist::Uniform,
    };
    let rounds: usize = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(6);
    let ops = ((size / 6).max(1_000)) as usize;
    let payload = Payload::new(100, 0.5, 0xE1);
    let root = std::env::temp_dir().join(format!("supdb-pointops-{}", std::process::id()));
    for rep in 0..reps {
        let dir = root.join(format!("r{rep}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A bound the engine sizes itself for, without one being entered
        // (`POINT_OPS_BOUND=BYTES`): FASTER divides it between its index and
        // its log (`engines::faster_sizes`), so its peak memory under that
        // division can be read off a run nothing kills.
        let sizing = engines::Sizing {
            map_gb: 1,
            keys: size,
            bound: std::env::var("POINT_OPS_BOUND")
                .ok()
                .and_then(|s| s.parse().ok()),
            value: payload.value_size() as u64,
            batch: 1000,
            key: 16,
            prefix: 0,
            log_whole: false,
        };
        // `proto` is the probe's own table (`supdb_bench::proto`), driven as
        // the suite's arms are.
        let mut e: Box<dyn Engine> = if arm == "proto" {
            Box::new(supdb_bench::proto::Hot::create(size))
        } else if arm == "proto-log" {
            Box::new(supdb_bench::proto::Logged::create(size))
        } else {
            engines::open_sized(&arm, &dir, &sizing).unwrap()
        };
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

        let k0 = keys(KeyDist::Uniform, size, 7, size as usize);
        let k1 = keys(dist, size, 0x11, ops);
        let k2 = keys(dist, size, 0x22, ops);
        let k3 = keys(dist, size, 0x33, ops);
        let k4 = keys(dist, size, 0x44, ops);
        let vals: Vec<Vec<u8>> = (0..ops).map(|_| payload.get(&mut vrng).to_vec()).collect();

        let ns = |t: Instant, n: usize| t.elapsed().as_nanos() as f64 / n as f64;
        let t = Instant::now();
        let b0 = phase_read_pass(e.as_mut(), &k0);
        let r0 = ns(t, k0.len());
        // The scan pass the suite runs before its mixes, on request
        // (`POINT_OPS_SCAN=1`), outside every phase's clock and toggle.
        if std::env::var_os("POINT_OPS_SCAN").is_some() {
            let starts = keys(KeyDist::Uniform, size, 0x5C, (size / 100).max(1) as usize);
            let mut n = 0usize;
            for k in &starts {
                n += e.range(k, 100).unwrap();
            }
            std::hint::black_box(n);
        }
        let t = Instant::now();
        let b1 = phase_reads_clean(e.as_mut(), &k1, rounds);
        let r1 = ns(t, ops * rounds);
        // The writer's minor faults by phase, on request
        // (`POINT_OPS_FAULTS=1`): the writer thread's own, read from
        // `/proc/thread-self/stat` around each phase.
        let faults = std::env::var_os("POINT_OPS_FAULTS").is_some();
        // With them the machine's TLB shootdowns over the phase, every
        // CPU's (`run::irq_counts`): a store to a page a load mapped to the
        // kernel's shared zero page is a copy-on-write fault that flushes
        // every CPU the process runs on (`Options::index_populated`).
        let f0 = supdb_bench::run::minflt_self();
        let i0 = supdb_bench::run::irq_counts();
        let t = Instant::now();
        phase_updates(e.as_mut(), &k2, &vals);
        let w = ns(t, ops);
        if faults {
            let i1 = supdb_bench::run::irq_counts();
            let f = supdb_bench::run::minflt_self() - f0;
            eprintln!(
                "faults: updates {} on the writer, {:.3} a write; tlb shootdowns {} call irqs {}",
                f,
                f as f64 / ops as f64,
                i1[0] - i0[0],
                i1[1] - i0[1]
            );
        }
        let shape = |e: &dyn Engine| {
            let c = e.counters();
            let g = |n: &str| c.iter().find(|(m, _)| *m == n).map_or(0.0, |x| x.1);
            format!(
                "parts {:.0} pieces {:.0} unsealed {:.0} seals {:.0} idle {:.0} reads lone {:.0} layers {:.0} placed {:.0} pool takes {:.0} gives {:.0}",
                g("partitions"),
                g("pieces"),
                g("unsealed_keys"),
                g("seals"),
                g("seals_idle"),
                g("reads_lone"),
                g("reads_layers"),
                g("reads_placed"),
                g("pool_takes"),
                g("pool_gives")
            )
        };
        // The store's shape between the phases, on request: a counter read
        // takes the writer's upkeep home, so a run that prints it is not
        // one whose rates are read.
        let shapes = std::env::var_os("POINT_OPS_SHAPE").is_some();
        // A seal the updates began landed before the reads, on request
        // (`POINT_OPS_LAND=1`): natively it lands a few milliseconds into
        // them, and under valgrind, whose seal thread is fifty times slow,
        // never, so a count of the reads over the piece asks for it.
        if std::env::var_os("POINT_OPS_LAND").is_some() {
            e.settle().unwrap();
        }
        if shapes {
            eprintln!("shape after updates: {}", shape(e.as_ref()));
        }
        // The dirty reads a round at a time, on request
        // (`POINT_OPS_ROUNDS=1`): a phase slower than its gets is read for
        // a cost its first round pays once before its rate is the gets'.
        let by_round = std::env::var_os("POINT_OPS_ROUNDS").is_some();
        // The dirty reads' rounds apart from the clean reads', on request
        // (`POINT_OPS_DIRTY_ROUNDS=N`): one phase repeated for a profile of
        // it, the other kept short.
        let rounds = std::env::var("POINT_OPS_DIRTY_ROUNDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(rounds);
        let t = Instant::now();
        let b2 = if by_round {
            let mut b = 0;
            let mut line = String::from("dirty rounds:");
            for _ in 0..rounds {
                let t = Instant::now();
                b += phase_reads_dirty(e.as_mut(), &k3, 1);
                line.push_str(&format!(" {:.0}", ns(t, ops)));
            }
            eprintln!("{line} ns a get");
            b
        } else {
            phase_reads_dirty(e.as_mut(), &k3, rounds)
        };
        let r2 = ns(t, ops * rounds);
        if shapes {
            eprintln!("shape after reads-dirty: {}", shape(e.as_ref()));
        }
        // The dirty reads by where their key is answered, on request
        // (`POINT_OPS_CLASSES=1`): keys the last updates wrote, which the
        // live table holds; keys only the first updates wrote, which the
        // piece holds where a seal has landed (`POINT_OPS_LAND`); and keys
        // no update wrote, the partition's. Each class read over and over,
        // its time a get and how many keys it is.
        if std::env::var_os("POINT_OPS_CLASSES").is_some() {
            let classes = classes(&k0, &k2);
            for round in 0..3 {
                for (name, ks) in &classes {
                    let reps = (200_000 / ks.len().max(1)).max(1);
                    let t = Instant::now();
                    let b = match *name {
                        "live" => phase_class_live(e.as_mut(), ks, reps),
                        "piece" => phase_class_piece(e.as_mut(), ks, reps),
                        _ => phase_class_partition(e.as_mut(), ks, reps),
                    };
                    eprintln!(
                        "class {name} round {round}: {} keys, {:.0} ns a get ({b} bytes)",
                        ks.len(),
                        ns(t, ks.len() * reps)
                    );
                }
            }
            if shapes {
                eprintln!("shape after the classes: {}", shape(e.as_ref()));
            }
        }
        let t = Instant::now();
        let b3 = phase_half(e.as_mut(), &k4, &vals);
        let h = ns(t, ops);
        if shapes {
            eprintln!("shape after half: {}", shape(e.as_ref()));
        }
        println!(
            "rep {rep} {arm} {size} ops {ops}: read-pass {r0:.0} ns  reads-clean {r1:.0} ns  updates {w:.0} ns  reads-dirty {r2:.0} ns  half {h:.0} ns  (bytes {b0} {b1} {b2} {b3})"
        );
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
    }
    let _ = std::fs::remove_dir_all(&root);
}
