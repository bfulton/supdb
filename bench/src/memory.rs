//! What an engine holds in memory (`memory`), an arm and a rep in a process
//! of its own: after an ordered load and its sync, at the end of the point
//! reads and of the scans, and across mix A of the second family.
//!
//! Three quantities at each. The anonymous bytes (`RssAnon`) at their peak
//! since the point before, sampled every few milliseconds by a thread of
//! the process: what the engine allocates, its caches and its write
//! buffers, with the harness's own few megabytes, which are alike in every
//! arm. And the page cache charged to the process's group, from its
//! `memory.stat`, as the phase ends, or at its most across the mix: the
//! store's files, which the kernel takes back when it needs to. An engine
//! that maps its files is answered for by the second where one that reads
//! them into a cache of its own is by the first, so neither is read alone.
//! The third is the memory files as the phase ends, the plain text of a store
//! under a cipher and the indexes of one in the clear whose files are still to
//! be written: the kernel counts them with the page cache and cannot take them
//! back.
//!
//! In memory the group has the machine's memory for its limit, which
//! bounds nothing. A run on a host that lets it make no group has no cell of
//! the page cache, nor has one whose passes share the group it is in, which
//! is charged with every file the run read. One on a platform that does not
//! say a process's anonymous bytes has no cell of them either.

use crate::bound::{Bound, Mode, PassGroup, Want};
use crate::engines::{self, Batch, Engine};
use crate::run::{self, Plan};
use crate::workload::{KeyDist, KeyGen, Payload};
use serde::{Deserialize, Serialize};
use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub const WORKLOAD: &str = "memory";

/// The points, in order, as the quantities are suffixed.
pub const POINTS: [&str; 4] = ["load", "read", "scan", "mix"];

/// What was held at each point the arm ran, by the point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Memory(pub Vec<Held>);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Held {
    pub point: String,
    /// None where the platform does not say it (`run::anon_resident_bytes`).
    pub anon_peak: Option<u64>,
    /// The operations of the phase the point ends: none is no phase.
    pub ops: u64,
    pub cache: Option<u64>,
    /// The memory files charged to the group as the phase ended
    /// (`BoundStat::shmem`): a store's plain text under a cipher, and of a
    /// store in the clear the indexes whose files are still to be written.
    #[serde(default)]
    pub shmem: Option<u64>,
}

impl Memory {
    /// The quantities as the row names them, bytes each.
    pub fn quantities(&self) -> Vec<(String, f64)> {
        let mut out = Vec::new();
        for h in &self.0 {
            if let Some(a) = h.anon_peak {
                out.push((format!("anon_peak_bytes_{}", h.point), a as f64));
            }
            if let Some(c) = h.cache {
                out.push((format!("cache_bytes_{}", h.point), c as f64));
            }
            // An arm with none has a cell of zero: one left out would hold
            // the reps that had some alone.
            if let Some(b) = h.shmem {
                out.push((format!("shmem_bytes_{}", h.point), b as f64));
            }
        }
        out
    }
}

/// The group a run with no bound reads its passes' page cache from: made at
/// the first pass that asks, its limit the machine's memory, none where the
/// host refuses one, and removed at the drop, with the run that holds it.
#[derive(Default)]
pub struct CacheGroup(OnceCell<Option<Bound>>);

impl CacheGroup {
    fn get(&self) -> Option<&Bound> {
        self.0
            .get_or_init(|| {
                let total = crate::env::capture().mem_total_kb * 1024;
                Bound::enter(total >> 20 << 20, Want::Count)
                    .map_err(|e| eprintln!("memory: no page cache is read: {e}"))
                    .ok()
            })
            .as_ref()
    }
}

/// The group a pass's page cache is read from: its own, and none where it
/// shares the run's, which is charged with every arm's files.
fn read_from(group: &PassGroup) -> Option<Bound> {
    Some(group.bound()).filter(|b| b.mode() == Mode::PerPass)
}

#[derive(Serialize, Deserialize)]
struct Spec {
    arm: String,
    dir: PathBuf,
    size: u64,
    rep: usize,
    map_gb: usize,
    plan: Plan,
    group: Option<Bound>,
    out: PathBuf,
}

/// The pass in its process: what it held, or none where the limit killed
/// it.
pub fn in_child(
    arm: &str,
    dir: &Path,
    size: u64,
    rep: usize,
    map_gb: usize,
    plan: &Plan,
    unbounded: &CacheGroup,
) -> Result<Option<Memory>, String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    // Past every number a run's own passes take.
    let n = (1 << 40) + SEQ.fetch_add(1, Ordering::Relaxed);
    let group: Option<PassGroup> = match plan.bound.as_ref().or_else(|| unbounded.get()) {
        Some(b) => Some(b.pass(n).map_err(|e| format!("{WORKLOAD}'s group: {e}"))?),
        None => None,
    };
    let mut plan = plan.clone();
    if plan.bound.is_some() {
        plan.bound = group.as_ref().map(PassGroup::bound);
    }
    let file = PathBuf::from(format!("{}.memory.spec", dir.display()));
    let spec = Spec {
        arm: arm.into(),
        dir: dir.into(),
        size,
        rep,
        map_gb,
        plan,
        group: group.as_ref().and_then(read_from),
        out: PathBuf::from(format!("{}.memory.json", dir.display())),
    };
    let text = serde_json::to_vec(&spec).map_err(|e| e.to_string())?;
    std::fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))?;
    let exe = std::env::current_exe().map_err(|e| format!("this binary's own path: {e}"))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("memory-pass")
        .arg(&file)
        .envs(engines::heaps(arm, group.is_some()))
        .stdin(std::process::Stdio::null());
    #[cfg(unix)]
    if let Some(g) = &group {
        g.join_before_exec(&mut cmd);
    }
    let kills = || group.as_ref().and_then(|g| g.bound().memory_kills());
    let before = kills();
    let status = cmd.status().map_err(|e| format!("{WORKLOAD}: {e}"))?;
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_dir_all(dir);
    let text = std::fs::read_to_string(&spec.out);
    let _ = std::fs::remove_file(&spec.out);
    if !status.success() {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt as _;
            if status.signal() == Some(9) && run::killed_for_memory(before, kills()) {
                return Ok(None);
            }
        }
        return Err(format!(
            "{WORKLOAD} of {arm} at {size} keys failed ({status})"
        ));
    }
    let text = text.map_err(|e| format!("{WORKLOAD}'s result: {e}"))?;
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| format!("{WORKLOAD}'s result: {e}"))
}

/// The pass's own process: `bench memory-pass SPEC`.
pub fn child(file: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let spec: Spec = serde_json::from_str(&text).map_err(|e| format!("its spec: {e}"))?;
    let got = pass(&spec)?;
    let text = serde_json::to_vec(&got).map_err(|e| e.to_string())?;
    std::fs::write(&spec.out, text).map_err(|e| format!("{}: {e}", spec.out.display()))
}

/// The most of each since it was last taken.
struct Watch<'a> {
    group: Option<&'a Bound>,
    anon: AtomicU64,
    cache: AtomicU64,
}

impl Watch<'_> {
    fn cache_now(&self) -> Option<u64> {
        self.group.and_then(|g| g.stat().ok()).map(|s| s.cache)
    }

    fn look(&self) {
        if let Some(b) = run::anon_resident_bytes() {
            self.anon.fetch_max(b, Ordering::Relaxed);
        }
        if let Some(b) = self.cache_now() {
            self.cache.fetch_max(b, Ordering::Relaxed);
        }
    }

    /// The peaks since the last take, the present among them.
    fn take(&self) -> (Option<u64>, Option<u64>) {
        self.look();
        let cache = self.cache.swap(0, Ordering::Relaxed);
        let anon = self.anon.swap(0, Ordering::Relaxed);
        // A process that runs has some: none is a platform that says none.
        ((anon > 0).then_some(anon), self.group.map(|_| cache))
    }
}

fn pass(spec: &Spec) -> Result<Memory, String> {
    let watch = Watch {
        group: spec.group.as_ref(),
        anon: AtomicU64::new(0),
        cache: AtomicU64::new(0),
    };
    let done = AtomicBool::new(false);
    let out = Mutex::new(Memory::default());
    let seam = std::env::var(run::KILL_AFTER).ok();
    let trace = run::PhaseTrace::new(&spec.dir, &spec.arm, spec.rep, seam.as_deref());
    std::thread::scope(|s| {
        s.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                watch.look();
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let ran = phases(spec, &mut |point, ops| {
            let now = watch.cache_now();
            let shmem = watch.group.and_then(|g| g.stat().ok()).map(|s| s.shmem);
            let (anon_peak, cache_peak) = watch.take();
            let held = Held {
                point: point.into(),
                anon_peak,
                ops,
                shmem,
                // A read phase's cache is what it ends with; the mix writes,
                // and its files come and go.
                cache: if point == "mix" { cache_peak } else { now },
            };
            out.lock().unwrap_or_else(|e| e.into_inner()).0.push(held);
            trace.mark(
                format!("{WORKLOAD}_{point}"),
                spec.group.as_ref().or(spec.plan.bound.as_ref()),
            );
        });
        done.store(true, Ordering::Relaxed);
        ran
    })?;
    let got = out.into_inner().unwrap_or_else(|e| e.into_inner());
    complete(&spec.arm, spec.size, &got)?;
    Ok(got)
}

/// Refuses a pass with a point that measured nothing: no phase before it,
/// or no anonymous byte in a process that is running.
fn complete(arm: &str, size: u64, m: &Memory) -> Result<(), String> {
    let told = cfg!(target_os = "linux");
    let bad =
        m.0.iter()
            .find(|h| h.ops == 0 || (told && h.anon_peak.is_none()));
    match bad {
        Some(h) => Err(format!(
            "{arm} at {size}: {WORKLOAD} has {} bytes after {} operations of {}",
            h.anon_peak.unwrap_or(0),
            h.ops,
            h.point
        )),
        None if m.0.is_empty() => Err(format!("{arm} at {size}: {WORKLOAD} has no point")),
        None => Ok(()),
    }
}

/// The phases, each reported as it ends with its operations.
fn phases(spec: &Spec, ended: &mut dyn FnMut(&str, u64)) -> Result<(), String> {
    run::by_width!(spec.plan.keys.key_len(), phases_w::<N>(spec, ended))
}

fn phases_w<const N: usize>(spec: &Spec, ended: &mut dyn FnMut(&str, u64)) -> Result<(), String> {
    let (plan, size) = (&spec.plan.at_rung(spec.size), spec.size);
    let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
    let km = plan.keymap(size);
    std::fs::create_dir_all(&spec.dir).map_err(|e| format!("{}: {e}", spec.dir.display()))?;
    let sizing = run::pass_sizing(plan, size, spec.map_gb, plan.value_size as u64);
    let mut e = engines::open_sized(&spec.arm, &spec.dir, &sizing)?;
    let e: &mut dyn Engine = &mut *e;
    e.ordered_load(true)?;
    run::load(e, size, plan, &payload, Batch::flush, |i| i)?;
    e.ordered_load(false)?;
    ended(POINTS[0], size);
    let reads = plan.divided(size);
    let mut g = KeyGen::new(KeyDist::Uniform, size, 0x3E3);
    let mut kb = [0u8; N];
    let mut bytes = 0;
    for _ in 0..reads {
        km.key_into(g.next(), &mut kb);
        bytes += e.get(&kb)? as u64;
    }
    run::answered(
        &spec.arm,
        size,
        WORKLOAD,
        bytes,
        reads * plan.value_size as u64,
    )?;
    ended(POINTS[1], reads);
    if e.features().ordered_scan {
        let scans = plan.divided((size / plan.scan_len as u64).max(1));
        let mut g = KeyGen::new(
            KeyDist::Uniform,
            size.saturating_sub(plan.scan_len as u64).max(1),
            0x5C3,
        );
        let mut bytes = 0;
        for _ in 0..scans {
            km.key_into(g.next(), &mut kb);
            bytes += e.range(&kb, plan.scan_len)? as u64;
        }
        let each = (plan.scan_len as u64).min(size) * plan.value_size as u64;
        run::answered(&spec.arm, size, WORKLOAD, bytes, scans * each)?;
        ended(POINTS[2], scans);
    }
    if !engines::write_once(&spec.arm) {
        let a = (run::MIX100S.iter())
            .find(|m| m.0 == 'A')
            .ok_or("no mix A")?;
        let ops = plan.divided(run::mix_ops_of(size));
        let made = run::one_mix(
            e,
            &spec.arm,
            WORKLOAD,
            a,
            run::MIX100S_SEED_SALT,
            size,
            &km,
            ops,
            plan.min_pass_secs,
            &mut 0,
            &payload,
        )?;
        ended(POINTS[3], made.0);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(point: &str, anon_peak: u64, ops: u64) -> Held {
        Held {
            point: point.into(),
            anon_peak: (anon_peak > 0).then_some(anon_peak),
            ops,
            cache: (point == "load").then_some(7),
            shmem: (point == "mix").then_some(anon_peak / 3),
        }
    }

    /// Read and none is a cell of zero, so that a cell's samples are one a
    /// rep whatever each held; not read is no cell.
    #[test]
    fn a_point_is_what_was_read_at_it() {
        let m = Memory(vec![held("load", 5, 1), held("mix", 9, 1)]);
        let want = [
            ("anon_peak_bytes_load", 5.0),
            ("cache_bytes_load", 7.0),
            ("anon_peak_bytes_mix", 9.0),
            ("shmem_bytes_mix", 3.0),
        ];
        assert_eq!(m.quantities(), want.map(|(q, x)| (q.to_string(), x)));
        // Where the platform says nothing of it there is no cell, never none held.
        let m = Memory(vec![held("load", 0, 1), held("mix", 0, 1)]);
        let none = [("cache_bytes_load", 7.0), ("shmem_bytes_mix", 0.0)];
        assert_eq!(m.quantities(), none.map(|(q, x)| (q.to_string(), x)));
    }

    /// A group the run is in too is charged with every file the run read,
    /// so its page cache is no arm's; a group of the pass's own is read.
    #[test]
    fn a_group_shared_with_the_run_is_no_passs_page_cache() {
        let root = std::env::temp_dir().join(format!("supdb-bench-shared-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("g")).unwrap();
        std::fs::write(root.join("g/memory.max"), "4096\n").unwrap();
        let of = |b: Bound| read_from(&b.pass(1).unwrap()).map(|b| b.mode());
        assert_eq!(of(Bound::attach_at(&root, "/g", 4096).unwrap()), None);
        std::fs::write(root.join("g/cgroup.procs"), "").unwrap();
        let own = Bound::delegate_at(&root, "/g", 4096).unwrap();
        assert_eq!(of(own), Some(Mode::PerPass));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_point_that_measured_nothing_is_refused() {
        let of = |h: Vec<Held>| complete("supdb", 10, &Memory(h));
        assert_eq!(of(vec![held("load", 5, 1)]), Ok(()));
        assert!(of(vec![held("load", 5, 0)]).is_err());
        #[cfg(target_os = "linux")]
        assert!(of(vec![held("load", 0, 5)]).is_err());
        assert!(of(Vec::new()).is_err());
    }

    /// The peak of a phase is what it reached and not what it ended with,
    /// and the next phase's does not begin at it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_peak_is_of_its_own_phase() {
        const BLOCK: usize = 256 << 20;
        let w = Watch {
            group: None,
            anon: AtomicU64::new(0),
            cache: AtomicU64::new(0),
        };
        let before = w.take().0.unwrap();
        let held = vec![1u8; BLOCK];
        w.look();
        assert_eq!(held[BLOCK / 2], 1);
        drop(held);
        let (peak, cache) = w.take();
        let peak = peak.unwrap();
        assert!(peak > before + BLOCK as u64 / 2, "{before} then {peak}");
        assert!(w.take().0.unwrap() < peak - BLOCK as u64 / 2);
        assert_eq!(cache, None);
    }
}
