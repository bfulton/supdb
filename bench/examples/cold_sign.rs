//! The cold reads' premise over many attempts (`run::cold_reads`): each arm
//! loaded as a run loads it, in one process as a row's arms are, then
//! `ATTEMPTS` cells of each arm in turn, the machine's churn before each
//! cold round as every real pass has it. A line a cell: the arm, its
//! attempts' counts of cold rounds slower than their unchurned pair, the
//! two prices a get, and the CPU every other thread of the process that
//! outlived the cell ran across its unchurned rounds and across its cold
//! ones (the churn's own threads, which end with each churn, are not among
//! them). Then each arm's distribution of the counts.
//!
//!   cold_sign ARMS SIZE ATTEMPTS
//!   cold_sign churn RUNS ROUNDS
//!
//! The second form counts the churn's own test (`run::churn_contrast`) over
//! RUNS runs. From the environment: `COLD_SIGN_ROUNDS` prints each round's
//! wall, `COLD_SIGN_CHASE=LINES` times a chase of a ring of that many lines
//! before each round with the reader's CPU (the chase's ns times ten plus
//! the CPU), `COLD_SIGN_SLEEP_MS` pauses before each cell.
//!
//! A probe: no row reads it.

#[cfg(target_os = "linux")]
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use supdb_bench::engines::{self, Batch};
#[cfg(target_os = "linux")]
use supdb_bench::run::{
    churn_before_cold, churn_contrast, cold_reads, ColdCell, ColdStep, Plan, COLD_ROUNDS, KEY_SIZE,
};
#[cfg(target_os = "linux")]
use supdb_bench::workload::{Payload, Rng};
#[cfg(target_os = "linux")]
use supdb_bench::Scale;

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("cold_sign: a probe of Linux's scheduler, and nothing to run on this host");
}

/// Every thread of the process but the caller, by id: its run time in
/// nanoseconds (`schedstat`'s first field).
#[cfg(target_os = "linux")]
fn others() -> BTreeMap<u32, u64> {
    // SAFETY: a system call that takes nothing and returns this thread's id.
    let me = unsafe { libc::gettid() } as u32;
    let mut m = BTreeMap::new();
    for e in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        let Ok(tid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if tid == me {
            continue;
        }
        if let Ok(s) = std::fs::read_to_string(e.path().join("schedstat")) {
            if let Some(ns) = s.split_whitespace().next().and_then(|v| v.parse().ok()) {
                m.insert(tid, ns);
            }
        }
    }
    m
}

/// What threads present at both readings ran between them.
#[cfg(target_os = "linux")]
fn ran(a: &BTreeMap<u32, u64>, b: &BTreeMap<u32, u64>) -> u64 {
    b.iter()
        .filter_map(|(t, v)| a.get(t).map(|u| v.saturating_sub(*u)))
        .sum()
}

/// Nanoseconds a step of a chase of 4,096 steps around `next`.
#[cfg(target_os = "linux")]
fn chase_ns(next: &[usize]) -> u64 {
    let t = std::time::Instant::now();
    let mut i = 0;
    for _ in 0..4096 {
        i = next[i];
    }
    std::hint::black_box(i);
    t.elapsed().as_nanos() as u64 / 4096
}

#[cfg(target_os = "linux")]
fn main() {
    let a: Vec<String> = std::env::args().collect();
    // `cold_sign churn RUNS ROUNDS`: the churn's own test's distribution
    // (`run::churn_contrast`), a line a run and the least count.
    if a[1] == "churn" {
        let (runs, rounds): (usize, usize) = (a[2].parse().unwrap(), a[3].parse().unwrap());
        let mut least = usize::MAX;
        let mut h = BTreeMap::new();
        for n in 0..runs {
            let c = churn_contrast(rounds);
            least = least.min(c.slower);
            *h.entry(c.slower).or_insert(0usize) += 1;
            println!(
                "{n}: slower {} of {}, {:.0} ns warm, {:.0} cold",
                c.slower, c.rounds, c.warm_ns, c.cold_ns
            );
        }
        println!("{runs} runs of {rounds} rounds: least {least}; by count {h:?}");
        return;
    }
    let arms: Vec<String> = a[1].split(',').map(String::from).collect();
    let size: u64 = a[2].parse().unwrap();
    let attempts: usize = a[3].parse().unwrap();
    let root = std::env::temp_dir().join(format!("supdb-next-coldsign-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let plan = Plan::new(Scale::Quick, vec![], size, 4);
    let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
    let sizing = engines::Sizing {
        map_gb: 1,
        keys: size,
        bound: None,
        value: plan.value_size as u64,
        batch: plan.batch as u64,
        key: 16,
        prefix: 0,
        log_whole: false,
    };
    let km = plan.keymap(size);
    let mut es = Vec::new();
    for (i, arm) in arms.iter().enumerate() {
        let dir = root.join(format!("a{i}"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut e = engines::open_sized(arm, &dir, &sizing).unwrap();
        let mut vrng = Rng::new(0xE1);
        let mut kb = [0u8; KEY_SIZE];
        let mut batch = Batch::with_capacity(1000, plan.value_size);
        for k in 0..size {
            km.key_into(k, &mut kb);
            batch.push(&kb, payload.get(&mut vrng));
            if batch.len() == 1000 {
                batch.flush(e.as_mut()).unwrap();
            }
        }
        batch.flush(e.as_mut()).unwrap();
        e.sync().unwrap();
        e.settle().unwrap();
        es.push(e);
    }
    // A ring of `COLD_SIGN_CHASE` lines in a random order, 64 bytes apart.
    let chase: Option<Vec<usize>> = std::env::var("COLD_SIGN_CHASE")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map(|lines| {
            let mut perm: Vec<usize> = (0..lines).collect();
            let mut r = Rng::new(0xC4A5E);
            for i in (1..lines).rev() {
                perm.swap(i, r.below(i as u64 + 1) as usize);
            }
            let mut next = vec![0usize; lines * 8];
            for w in 0..lines {
                next[perm[w] * 8] = perm[(w + 1) % lines] * 8;
            }
            next
        });
    let mut dist: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut refused_n: BTreeMap<String, usize> = BTreeMap::new();
    for n in 0..attempts {
        for (arm, e) in arms.iter().zip(es.iter_mut()) {
            // A reading at each round's start: the interval up to the next
            // is the churn or the walk before the round, and the round.
            let mut last: Option<(ColdStep, BTreeMap<u32, u64>)> = None;
            let (mut uncpu, mut coldcpu) = (0u64, 0u64);
            // Each round's wall, from the end of its `before` to the start
            // of the next: the timed round and the harness's step past it.
            let mut rounds: Vec<(ColdStep, u64)> = Vec::new();
            let mut ended: Option<(ColdStep, std::time::Instant)> = None;
            let mut chases: Vec<(ColdStep, u64)> = Vec::new();
            let mut before = |step: ColdStep| {
                if let Some((s, t)) = ended.take() {
                    rounds.push((s, t.elapsed().as_nanos() as u64));
                }
                // The machine's own pace beside the round: a chase of our
                // memory, before the round's walk or churn.
                if let Some(ring) = &chase {
                    // SAFETY: a system call that takes nothing.
                    let cpu = unsafe { libc::sched_getcpu() } as u64;
                    chases.push((step, chase_ns(ring) * 10 + cpu));
                }
                let now = others();
                if let Some((s, then)) = last.take() {
                    match s {
                        ColdStep::Control(_) => uncpu += ran(&then, &now),
                        ColdStep::Cold(_) => coldcpu += ran(&then, &now),
                    }
                }
                churn_before_cold(step);
                last = Some((step, others()));
                ended = Some((step, std::time::Instant::now()));
            };
            if let Some(ms) = std::env::var("COLD_SIGN_SLEEP_MS")
                .ok()
                .and_then(|v| v.parse().ok())
            {
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
            let got = cold_reads(e.as_mut(), arm, size, &km, &plan, &mut before);
            drop(before);
            let _ = &chases;
            if let Some((s, t)) = ended.take() {
                rounds.push((s, t.elapsed().as_nanos() as u64));
            }
            if std::env::var_os("COLD_SIGN_ROUNDS").is_some() {
                for (name, want) in [
                    ("U0", ColdStep::Control(0)),
                    ("C0", ColdStep::Cold(0)),
                    ("U1", ColdStep::Control(1)),
                    ("C1", ColdStep::Cold(1)),
                ] {
                    let us: Vec<u64> = rounds
                        .iter()
                        .filter(|(s, _)| *s == want)
                        .map(|(_, ns)| ns / 1000)
                        .collect();
                    if !us.is_empty() {
                        println!("  {n} {arm} {name} {us:?}");
                    }
                    let cs: Vec<u64> = chases
                        .iter()
                        .filter(|(s, _)| *s == want)
                        .map(|(_, ns)| *ns)
                        .collect();
                    if !cs.is_empty() {
                        println!("  {n} {arm} {name}chase {cs:?}");
                    }
                }
            }
            let (counts, text) = match &got {
                Ok(ColdCell::Read(g))
                | Ok(ColdCell::Refused(supdb_bench::run::ColdRefusal { last: g, .. })) => {
                    let mut c = vec![];
                    if let Some(f) = &g.first {
                        c.push(f.slower);
                    }
                    c.push(g.slower);
                    let refused = matches!(got, Ok(ColdCell::Refused(_)));
                    if refused {
                        *refused_n.entry(arm.clone()).or_default() += 1;
                    }
                    let t = format!(
                        "{}{:.0} ns cold, {:.0} unchurned{}",
                        if refused { "REFUSED: " } else { "" },
                        g.cold_ns,
                        g.unchurned_ns,
                        g.first.as_ref().map_or(String::new(), |f| format!(
                            "; first {:.0} against {:.0}",
                            f.cold_ns, f.unchurned_ns
                        ))
                    );
                    (c, t)
                }
                Err(err) => panic!("{arm}: the cell failed, not refused: {err}"),
            };
            // The last round's CPU, read at the end: it is a cold one.
            if let Some((_, then)) = last.take() {
                coldcpu += ran(&then, &others());
            }
            dist.entry(arm.clone()).or_default().extend(&counts);
            println!(
                "{n} {arm}: slower {counts:?} of {COLD_ROUNDS}; {text}; others' cpu unchurned {} us, cold {} us",
                uncpu / 1000,
                coldcpu / 1000
            );
        }
    }
    for (arm, v) in &dist {
        let mut h = BTreeMap::new();
        for s in v {
            *h.entry(*s).or_insert(0usize) += 1;
        }
        let failed = v
            .iter()
            .filter(|s| !supdb_bench::run::cold_premise_holds(**s))
            .count();
        println!(
            "{arm}: {} attempts, {failed} failed the test, cells refused {}; by count {h:?}",
            v.len(),
            refused_n.get(arm).copied().unwrap_or(0)
        );
    }
    drop(es);
    let _ = std::fs::remove_dir_all(&root);
}
