//! The suite's lag sweep alone on one arm: the shuffled load and its sync,
//! then each lag point's updates and scans, nothing read between a burst
//! and its scans. After each pass it reads the store's counters, which
//! take the writer's upkeep home -- harmless there, since the pass is
//! timed and over -- and prints what the upkeep thread spent over the
//! point against the writes it had to file.
use std::time::Instant;
use supdb_bench::engines::{self, Batch};
use supdb_bench::workload::{db_key_into, KeyDist, KeyGen, Payload, Permutation, Rng};

/// This thread's CPU time, for the pass's wall time against it: a pass
/// slower than its CPU was descheduled, one as slow as its CPU stalled.
fn thread_cpu_ms() -> f64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a clock read into a timespec on the stack.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    ts.tv_sec as f64 * 1e3 + ts.tv_nsec as f64 / 1e6
}

fn get(c: &[(&'static str, f64)], n: &str) -> f64 {
    c.iter().find(|(m, _)| *m == n).map_or(0.0, |x| x.1)
}

/// Minor page faults so far of every thread of this process named `comm`,
/// from `/proc/self/task/*/stat`: field 10, the eighth after the comm's
/// closing parenthesis. Zero for a name no thread has.
fn minflt_of(comm: &str) -> u64 {
    let mut total = 0u64;
    let Ok(rd) = std::fs::read_dir("/proc/self/task") else {
        return 0;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = std::fs::read_to_string(p.join("comm")).unwrap_or_default();
        if name.trim() != comm {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(p.join("stat")) else {
            continue;
        };
        if let Some((_, rest)) = stat.rsplit_once(')') {
            total += rest
                .split_whitespace()
                .nth(7)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    total
}

/// This thread's minor page faults so far.
fn minflt_self() -> u64 {
    let Ok(stat) = std::fs::read_to_string("/proc/thread-self/stat") else {
        return 0;
    };
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().nth(7).and_then(|v| v.parse().ok()))
        .unwrap_or(0)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arm = args.get(1).cloned().unwrap_or("supdb-ingest".into());
    let size: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(100_000);
    let reps: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(4);
    let payload = Payload::new(100, 0.5, 0xE1);
    let root = std::env::temp_dir().join(format!("supdb-lagonly-{}", std::process::id()));
    let mut kb = [0u8; 16];
    for rep in 0..reps {
        let dir = root.join(format!("r{rep}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut e = engines::open(&arm, &dir, &engines::Sizing::map(1)).unwrap();
        let perm = Permutation::new(size, 0x5EED);
        let ordered = std::env::var_os("LAG_ORDERED").is_some();
        let mut vrng = Rng::new(0xE1);
        let mut buf = Batch::with_capacity(1000, payload.value_size());
        for i in 0..size {
            // LAG_ORDERED=1 loads the keys in order, the suite's `load`
            // pass, whose drain leaves tail pieces to a background merge
            // the writer publishes at its next commit -- the lag sweep's
            // first; the shuffled load leaves none.
            db_key_into(if ordered { i } else { perm.at(i) }, &mut kb);
            buf.push(&kb, payload.get(&mut vrng));
            if buf.len() == 1000 {
                buf.flush(e.as_mut()).unwrap();
            }
        }
        buf.flush(e.as_mut()).unwrap();
        e.sync().unwrap();
        let scans = (size / 100).max(1);
        let scan_keys = size.saturating_sub(100).max(1);
        let mut vrng = Rng::new(0x1A5);
        let mut updated = 0u64;
        let mut ug = KeyGen::new(KeyDist::Uniform, size, 0x1A6);
        let mut buf = Batch::with_capacity(1000, payload.value_size());
        let mut line = format!("rep {rep}:");
        let mut c0 = e.counters();
        // LAG_PCTS=0,1,10 runs a prefix of the sweep, for a profile of one point.
        let pcts: Vec<u64> = std::env::var("LAG_PCTS")
            .ok()
            .map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect())
            .unwrap_or_else(|| vec![0, 1, 10, 100]);
        for pct in pcts {
            let want = size * pct / 100;
            let wrote = want.saturating_sub(updated);
            let (flt_up0, flt_main0) = (minflt_of("supdb-upkeep"), minflt_self());
            let bcpu0 = thread_cpu_ms();
            let probe = std::env::var_os("LAG_TRAIL").is_some();
            let mut wrote_ids: Vec<u64> = Vec::new();
            let tw = Instant::now();
            while updated < want {
                let id = ug.next();
                if probe {
                    wrote_ids.push(id);
                }
                db_key_into(id, &mut kb);
                buf.push(&kb, payload.get(&mut vrng));
                updated += 1;
                if buf.len() == 1000 {
                    buf.flush_updates(e.as_mut()).unwrap();
                }
            }
            if !buf.is_empty() {
                buf.flush_updates(e.as_mut()).unwrap();
            }
            if pct == 0 {
                e.sync().unwrap();
            }
            let burst = tw.elapsed().as_secs_f64() * 1e3;
            // The writer's own CPU over the burst beside its wall: a burst
            // slower than its CPU was waiting or descheduled.
            let burst_cpu = thread_cpu_ms() - bcpu0;
            // LAG_TRAIL=1: the writes lent and not filed as the burst
            // ends, and the share of them whose keys the pass's scans walk.
            if probe && !wrote_ids.is_empty() {
                let trail = e.trail().unwrap_or(0) as usize;
                let mut covered = vec![false; size as usize + 100];
                let mut g = KeyGen::new(KeyDist::Uniform, scan_keys, 0x1A7);
                for _ in 0..scans {
                    let s0 = g.next() as usize;
                    for c in covered.iter_mut().skip(s0).take(100) {
                        *c = true;
                    }
                }
                let n_cov = covered.iter().filter(|&&c| c).count();
                let tail = &wrote_ids[wrote_ids.len().saturating_sub(trail)..];
                let hit = tail.iter().filter(|&&id| covered[id as usize]).count();
                eprintln!(
                    "trail {pct}: lent_unfiled {trail} of {} written, keys walked {:.3} of the store, trail writes walked {hit} ({:.3})",
                    wrote_ids.len(),
                    n_cov as f64 / size as f64,
                    hit as f64 / tail.len().max(1) as f64
                );
            }
            // LAG_SETTLE=1: the burst's background work joined before the
            // pass -- not the suite's shape, a decomposition of the pass
            // into its own cost and what runs beside it.
            if std::env::var_os("LAG_SETTLE").is_some() {
                e.sync().unwrap();
            }
            // LAG_WAIT_MS=n: the pass starts n milliseconds after the
            // burst, with the thread's passes done and the forms as they
            // stand -- the copy walk alone, against LAG_SETTLE's clean one.
            if let Some(ms) = std::env::var("LAG_WAIT_MS")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
            {
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
            let cpu0 = thread_cpu_ms();
            let mut g3 = KeyGen::new(KeyDist::Uniform, scan_keys, 0x1A7);
            supdb_bench::run::lag_mark(&arm, pct, "start");
            let t = Instant::now();
            let mut first = 0.0f64;
            for i in 0..scans {
                db_key_into(g3.next(), &mut kb);
                e.range(&kb, 100).unwrap();
                if i == 0 {
                    first = t.elapsed().as_secs_f64() * 1e3;
                }
            }
            let pass = t.elapsed().as_secs_f64() * 1e3;
            let pass_cpu = thread_cpu_ms() - cpu0;
            let (flt_up, flt_main) = (
                minflt_of("supdb-upkeep").saturating_sub(flt_up0),
                minflt_self().saturating_sub(flt_main0),
            );
            supdb_bench::run::lag_mark(&arm, pct, "end");
            let c1 = e.counters();
            // LAG_ALL=1: every counter that moved over the point, on stderr.
            if std::env::var_os("LAG_ALL").is_some() {
                let mut all = String::new();
                for (n, v) in &c1 {
                    let dv = v - get(&c0, n);
                    if dv != 0.0 {
                        all.push_str(&format!(" {n}={dv:.0}"));
                    }
                }
                eprintln!("all {pct}:{all}");
            }
            let up = get(&c1, "upkeep_ms") - get(&c0, "upkeep_ms");
            let cpu = (get(&c1, "upkeep_cpu_us") - get(&c0, "upkeep_cpu_us")) / 1e3;
            let maint = (get(&c1, "maint_cpu_us") - get(&c0, "maint_cpu_us")) / 1e3;
            let barriers = get(&c1, "pin_barriers") - get(&c0, "pin_barriers");
            let passes = get(&c1, "upkeep_passes") - get(&c0, "upkeep_passes");
            let holds = get(&c1, "upkeep_holds") - get(&c0, "upkeep_holds");
            let hold_ms = (get(&c1, "upkeep_hold_us") - get(&c0, "upkeep_hold_us")) / 1e3;
            let built = get(&c1, "blk_by_engine") - get(&c0, "blk_by_engine");
            let skipped = get(&c1, "upkeep_skipped") - get(&c0, "upkeep_skipped");
            let scans_n = get(&c1, "rd_scans") - get(&c0, "rd_scans");
            let blockpath = get(&c1, "rd_blockpath") - get(&c0, "rd_blockpath");
            let seals = get(&c1, "seals") - get(&c0, "seals");
            let pubs = get(&c1, "publishes") - get(&c0, "publishes");
            let snaps = get(&c1, "snapshot_builds") - get(&c0, "snapshot_builds");
            let refr = get(&c1, "snapshot_refreshes") - get(&c0, "snapshot_refreshes");
            let swit = get(&c1, "snap_switches") - get(&c0, "snap_switches");
            let ext = get(&c1, "snapshot_extends") - get(&c0, "snapshot_extends");
            let d = |n: &str| get(&c1, n) - get(&c0, n);
            let upkeep_built = format!(
                "first {first:.2}ms placed {:.0} conv {:.0} up_built {:.0} drops {:.0} ahead {:.0}/{:.0}/{:.0} notable {:.0} fill {:.0}/{:.0} bld skip {:.0}/{:.0} built {:.0} inst drop {:.0} skip {:.0} walks {:.0}/{:.0}/{:.0} starts {:.0}/{:.0}",
                d("settle_placed"),
                d("settle_converted"),
                d("blk_by_upkeep"),
                d("table_drops"),
                d("ahead_starts"),
                d("ahead_stops"),
                d("ahead_installed"),
                d("settle_notable"),
                d("fill_dense"),
                d("fill_fresh"),
                d("ahead_skip_held"),
                d("ahead_skip_overlay"),
                d("ahead_built"),
                d("install_gen_drop"),
                d("install_slot_skip"),
                d("walk_copy"),
                d("walk_sparse"),
                d("walk_other"),
                d("start_at_rank"),
                d("start_search")
            );
            let phases = format!(
                "ph take {:.2} sync {:.2} settle {:.2} snap {:.2} ahead {:.2} install {:.2} ms, wait {:.2}",
                d("scan_take_us") / 1e3,
                d("scan_sync_us") / 1e3,
                d("scan_settle_us") / 1e3,
                d("scan_snap_us") / 1e3,
                d("scan_ahead_us") / 1e3,
                d("scan_install_us") / 1e3,
                d("upkeep_wait_us") / 1e3
            );
            let phases = format!("{phases} partial {:.0}", d("upkeep_partial"));
            let layout = format!(
                "parts {:.0} pieces {:.0} unsealed {:.0} forms {:.0}",
                get(&c1, "partitions"),
                get(&c1, "pieces"),
                get(&c1, "unsealed_keys"),
                get(&c1, "forms_held_at_end")
            );
            let ct = if wrote > 0 {
                up * 1e3 / wrote as f64
            } else {
                0.0
            };
            let cw = if wrote > 0 {
                burst * 1e3 / wrote as f64
            } else {
                0.0
            };
            line.push_str(&format!(
                "\n  lag{pct} {burst:.1}+{pass:.1}ms (bcpu {burst_cpu:.1}, cpu {pass_cpu:.1}) up {up:.1}ms/{passes:.0}p holds {holds:.0}/{hold_ms:.1}ms cpu {cpu:.1}ms maint {maint:.1}ms flt {flt_up}/{flt_main} mb {barriers:.0} c_t {ct:.2} c_w {cw:.2} built {built:.0} skipped {skipped:.0} blockpath {blockpath:.0}/{scans_n:.0} seals {seals:.0} pubs {pubs:.0} snaps {snaps:.0} refr {refr:.0} swit {swit:.0} ext {ext:.0} | {layout} | {upkeep_built} | {phases}"
            ));
            c0 = c1;
        }
        println!("{line}");
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
