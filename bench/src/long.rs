//! The long passes (`bench long`): a workload of the suite run for minutes
//! where a row's cells last a tenth of a second, and read by the second
//! (`line`). They are for what a cell cannot show: the seconds an engine
//! stalls in, the merges it owes when the clock stops, and the controller's
//! switches of `supdb`, which come a minute apart at the least.
//!
//! The four workloads are the suite's own loops, keys and draws:
//!
//! - `mix100s-A` and `mix100s-E`, a hundred writes a commit;
//! - `updates-uniform`, an update of a uniform key a hundred a commit;
//! - `ycsb1-A`, YCSB's A with every update a commit of its own.
//!
//! and `moves`, whose store outgrows its limit and shrinks again, is in its
//! own module.
//!
//! Each run is a process of its own over a store loaded for it, under a
//! memory limit where one is given, and is one line. Runs are kept apart in
//! the row and nothing is averaged. The rows are under `runs/long/`, and
//! neither the gate nor the README's count of cells reads them.
//!
//! What the engine still owes when the clock stops is read off the device:
//! the filesystem is synced, the engine then finishes by its own calls
//! (`Engine::sync`, `Engine::settle`) and goes on until it starts nothing
//! more (`Engine::rest`), and what the device wrote for that is the bytes
//! owed.

use crate::bound::{self, Bound, BoundStat};
use crate::engines::{self, Batch, Engine};
use crate::env::{self, DeviceWrites};
use crate::line::{Line, Timed};
use crate::row::{Guarantee, MachineInfo};
use crate::run::{self, PhaseTrace, Plan};
use crate::workload::{KeyDist, KeyGen, KeyMap, KeyShape, Payload};
use crate::{cut, moves, ycsb, Scale};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const MIX_A: &str = "mix100s-A";
pub const MIX_E: &str = "mix100s-E";
pub const UPDATES: &str = "updates-uniform";
pub const YCSB_A: &str = "ycsb1-A";

/// Every workload of `bench long`, in the order a sitting runs them.
pub const WORKLOADS: [&str; 5] = [MIX_A, MIX_E, UPDATES, YCSB_A, moves::MOVES];

/// The arms of a sitting: the engine and its comparators as the suite
/// groups them, a durable commit and then FASTER's promise, in memory and
/// under a limit. RocksDB's in memory is the one that stands for it there
/// (`cells::rocksdb_in`), and under a limit the compressed one: what the
/// device holds is what a read costs there.
pub const ARMS: [&str; 5] = [
    "supdb",
    "lmdb",
    "rocksdb-tuned-memtable",
    "supdb-heldpartinplace",
    "faster",
];
pub const LIMITED_ARMS: [&str; 5] = [
    "supdb",
    "lmdb-nordahead",
    "rocksdb-tuned-lz4",
    "supdb-heldpartinplace",
    "faster",
];

/// The seconds of a pass.
pub const SECS: f64 = 600.0;

/// The disk a pass leaves free: past it the pass stops and is no run.
const DISK_FLOOR: u64 = 4 << 30;

/// The keys read back once the engine has settled.
const READ_BACK: u64 = 1_000;

/// The directory under the runs directory these rows go to.
pub const DIR: &str = "long";

/// A sitting's runs, or several sittings' of one binary, machine and shape.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LongRow {
    pub utc: String,
    pub sha: String,
    pub rustc: String,
    pub build: String,
    pub machine: MachineInfo,
    /// The keys loaded, what they are, and the bytes of a value.
    pub size: u64,
    pub keys: KeyShape,
    pub value_size: usize,
    pub compress: f64,
    /// The seconds of a pass, `moves`' a phase.
    pub secs: f64,
    /// The reads for each one timed (`line::READS`).
    pub every: u32,
    pub runs: Vec<LongRun>,
    /// What the store's device wrote over `IDLE_SECS` with nothing of a run
    /// going, once a sitting: its count is the whole device's, so this is
    /// what else is in a run's.
    #[serde(default)]
    pub idle_bytes: Vec<u64>,
    /// The runs an arm cannot make, each with why: arm, workload, reason.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<(String, String, String)>,
}

impl LongRow {
    /// Refuses another sitting's runs in this row where they would not be
    /// of what these are of.
    pub fn takes(&self, other: &LongRow) -> Result<(), String> {
        let of = |r: &LongRow| {
            [
                r.sha.clone(),
                r.rustc.clone(),
                r.build.clone(),
                r.machine.class(),
                format!("{} keys, {}", r.size, r.keys.name()),
                format!("values of {} bytes at {}", r.value_size, r.compress),
                format!("passes of {} s", r.secs),
                format!("one read in {} timed", r.every),
            ]
        };
        if let Some((a, b)) = of(self).iter().zip(&of(other)).find(|(a, b)| a != b) {
            return Err(format!("the row is of {a} and this sitting of {b}"));
        }
        match crate::ledger::other_disk(&self.machine, &other.machine) {
            Some(why) => Err(format!("the row's {why}")),
            None => Ok(()),
        }
    }
}

/// One run: one arm, one workload, one store.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LongRun {
    pub arm: String,
    pub workload: String,
    /// Which run of the arm and the workload this is, from one.
    pub run: u32,
    pub utc: String,
    /// The run was killed by its limit. It holds no line, but for one killed
    /// as its engine settled, whose line is whole and held to nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub killed: bool,
    /// The seconds the killed run's pass had gone on, by the clock of the
    /// process that started it; none where it had not begun, and died in
    /// its load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub killed_after: Option<f64>,
    /// What the killed run last finished: `LOADED`, `READ_THROUGH`, a phase of
    /// `moves`, or `PASSED`, whose line it then left behind it. None in its
    /// load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub killed_past: Option<String>,
    /// What the killed run's group held as it was last seen alive, `LOOK` or
    /// so before it died; none with no limit, or where it was not seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub killed_holding: Option<Held>,
    pub line: Line,
    /// The times the store was read through before the pass, outside the
    /// clock (`run::rewarm`): one before a mix, as the suite's are.
    #[serde(default)]
    pub rewarms: u32,
    pub end: End,
    /// What the groups above the run's own had left as it began, where one of
    /// them has a limit (`Bound::room_above`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_above: Option<u64>,
}

/// The bytes a run's group held: the process's own, the page cache of its
/// files, and the shared memory, which is where a store under a cipher keeps
/// the files it is writing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub own: u64,
    pub cache: u64,
    pub shared: u64,
}

impl Held {
    fn of(s: BoundStat) -> Held {
        Held {
            own: s.rss,
            cache: s.cache,
            shared: s.shmem,
        }
    }
}

/// The end of a run: the device's count at the pass's start, once the
/// kernel had written what the pass handed it, and once the engine had
/// settled and that was written too.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct End {
    pub device_start: Option<u64>,
    pub device_stop: Option<u64>,
    /// The seconds of the filesystem's sync the stop is read after, through
    /// which the engine's own threads go on: what they wrote then is the
    /// pass's by this count, and not owed.
    #[serde(default)]
    pub stop_sync_secs: f64,
    pub device_settled: Option<u64>,
    /// The seconds until the engine's last work was done, without the wait
    /// that found it was the last.
    pub settle_secs: f64,
    /// The engine's own word of what stood over it, at the stop and settled.
    pub standing_stop: Vec<(String, u64)>,
    pub standing_settled: Vec<(String, u64)>,
    pub bytes_on_disk: u64,
}

impl End {
    /// What the device wrote for the engine to finish, less what its own
    /// threads wrote of it during the sync at the stop (`stop_sync_secs`).
    pub fn owed(&self) -> Option<u64> {
        Some(self.device_settled?.saturating_sub(self.device_stop?))
    }
}

/// What a run's process is told.
#[derive(Serialize, Deserialize)]
struct Spec {
    arm: String,
    workload: String,
    run: u32,
    size: u64,
    secs: f64,
    every: u32,
    plan: Plan,
    dir: PathBuf,
    out: PathBuf,
}

/// Why `arm` cannot run `workload` over a store of `row`'s under `limit`,
/// where it cannot: named in the row, since a line that is missing with no
/// word reads as a line nobody took.
pub fn cannot(arm: &str, workload: &str, row: &LongRow, limit: Option<u64>) -> Option<String> {
    if !arm.starts_with("faster") {
        return None;
    }
    match workload {
        MIX_E => return Some("FASTER has no ordered scan".into()),
        moves::MOVES => return Some("FASTER has no ordered scan, which a phase is".into()),
        _ => {}
    }
    let key = row.keys.key_len();
    if !engines::takes_record(arm, key, row.value_size) {
        return Some(engines::why_not(key, row.value_size));
    }
    if let Some(why) = engines::no_room(arm, &[row.size], limit) {
        let least = engines::faster_least(arm, row.size);
        let (copied, cache) = match arm {
            engines::FASTER_CACHED => (
                " with the copy a checkpoint makes of it",
                " and read cache and the copy of a page",
            ),
            _ => ("", ""),
        };
        return Some(format!(
            "{why}: its index at a bucket to two keys is {} MiB{copied}, and with none at all its \
             two overflow pages and its smallest log{cache} take {} MiB, and the limit is {}",
            least.0 >> 20,
            least.1 >> 20,
            limit.unwrap_or(0) >> 20
        ));
    }
    engines::not_built(arm).map(String::from)
}

/// Why `arm` is not run though it could be: its commits survive what FASTER's
/// do and FASTER, which it is asked for beside, runs no such pass, so its rate
/// would stand by those of arms that promise more.
fn alone(
    arm: &str,
    arms: &[String],
    workload: &str,
    row: &LongRow,
    limit: Option<u64>,
) -> Option<String> {
    let of_faster = |a: &str| a.starts_with("faster");
    if of_faster(arm) || engines::guarantee(arm) != Some(Guarantee::Memory) {
        return None;
    }
    let mut beside = arms.iter().filter(|a| of_faster(a)).peekable();
    beside.peek()?;
    beside
        .all(|f| cannot(f, workload, row, limit).is_some())
        .then(|| "a commit of its survives what FASTER's does, and FASTER does not run here".into())
}

/// Runs `arms` over `workloads` until `row` has `runs` of each, each a
/// process of its own, adding each to `row` and writing it at `path` as it
/// ends, so a sitting that was cut is taken up by the next. The arms take
/// turns inside a workload, in an order each run has of its own.
pub fn sitting(
    row: &mut LongRow,
    path: &Path,
    arms: &[String],
    workloads: &[String],
    runs: u32,
    bound: Option<&Bound>,
) -> Result<(), String> {
    let root = std::env::temp_dir().join(format!("supdb-bench-{}-long", std::process::id()));
    std::fs::create_dir_all(&root).map_err(|e| format!("{}: {e}", root.display()))?;
    let mut plan = Plan::new(Scale::Full, arms.to_vec(), row.size, row.machine.cpus);
    plan.keys = row.keys;
    plan.value_size = row.value_size;
    plan.compress = row.compress;
    let made = (|| {
        // An arm this build is without is named in the row (`cannot`).
        let built = arms.iter().filter(|a| engines::not_built(a).is_none());
        engines::check_matched(&built.cloned().collect::<Vec<_>>(), &root)?;
        row.idle_bytes.extend(idle_bytes(&root, IDLE_SECS)?);
        let mut n = 0;
        for turn in 0..runs {
            for workload in workloads {
                let before = |row: &LongRow, arm: &str| {
                    let of = |r: &&LongRun| r.arm == arm && r.workload == *workload;
                    row.runs.iter().filter(of).count() as u32
                };
                for ai in run::rep_order(arms.len(), turn as usize) {
                    let arm = &arms[ai];
                    if before(row, arm) > turn {
                        continue;
                    }
                    let limit = bound.map(Bound::limit);
                    let why = cannot(arm, workload, row, limit);
                    if let Some(why) = why.or_else(|| alone(arm, arms, workload, row, limit)) {
                        let out = (arm.clone(), workload.clone(), why);
                        if !row.left_out.contains(&out) {
                            eprintln!("bench long: {arm} runs no {workload}: {}", out.2);
                            row.left_out.push(out);
                        }
                        continue;
                    }
                    n += 1;
                    let spec = Spec {
                        arm: arm.clone(),
                        workload: workload.clone(),
                        run: before(row, arm) + 1,
                        size: row.size,
                        secs: row.secs,
                        every: row.every,
                        plan: plan.clone(),
                        dir: root.join(format!("{arm}-{n}")),
                        out: root.join(format!("{arm}-{n}.json")),
                    };
                    let one = in_child(spec, bound, n)?;
                    eprintln!("bench long: {}", said(&one));
                    if let Some(note) =
                        run::room_note(arm, row.size, one.run as usize, one.room_above, limit)
                    {
                        eprintln!("bench long: {note}");
                    }
                    row.runs.push(one);
                    write(row, path)?;
                }
            }
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&root);
    // What was left out after the last run, and a sitting's idle count.
    made.and(write(row, path))
}

/// The seconds a sitting counts its device idle.
const IDLE_SECS: f64 = 10.0;

/// What the device under `dir` writes in `secs` with nothing of this process
/// going, or none where it has no count.
fn idle_bytes(dir: &Path, secs: f64) -> Result<Option<u64>, String> {
    let device = DeviceWrites::of(dir);
    let written = || device.as_ref().and_then(DeviceWrites::written_bytes);
    env::sync_filesystem(dir)?;
    let before = written();
    std::thread::sleep(std::time::Duration::from_secs_f64(secs));
    let after = written();
    Ok(after.zip(before).map(|(a, b)| a.saturating_sub(b)))
}

/// The row at `path`, whole at every moment.
pub fn write(row: &LongRow, path: &Path) -> Result<(), String> {
    let at = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(at)?;
    }
    let text = serde_json::to_string(row).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("part");
    std::fs::write(&tmp, text + "\n").map_err(at)?;
    std::fs::rename(&tmp, path).map_err(at)
}

pub fn read(path: &Path) -> Result<LongRow, String> {
    let at = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let text = std::fs::read_to_string(path).map_err(|e| at(&e))?;
    serde_json::from_str(&text).map_err(|e| at(&e))
}

/// A run as a line on the terminal.
fn said(r: &LongRun) -> String {
    let head = format!("{} {} run {}", r.arm, r.workload, r.run);
    if r.killed {
        return format!("{head}: {}", death(r));
    }
    let whole = Whole::of(&r.line);
    format!(
        "{head}: {} operations in {:.0} s, median second {}, worst {}, {:.1}% under half the \
         mean rate, {} s with nothing done at most, owed {} MB, settled in {:.1} s",
        r.line.asked.ops(),
        r.line.secs,
        whole.median,
        whole.worst,
        whole.under_half * 100.0,
        whole.idle,
        r.end.owed().map_or("?".into(), |b| (b >> 20).to_string()),
        r.end.settle_secs
    )
}

/// How a killed run ended, in words.
pub fn death(r: &LongRun) -> String {
    let held = r.killed_holding.map_or(String::new(), |h| {
        let shared = match h.shared >> 20 {
            0 => String::new(),
            mb => format!(" and {mb} of shared memory"),
        };
        format!(
            ", last seen holding {} MiB of its own and {} of page cache{shared}",
            h.own >> 20,
            h.cache >> 20
        )
    });
    let when = match (r.killed_past.as_deref(), r.killed_after) {
        (Some(PASSED), _) => "as its engine settled, its pass done".into(),
        (Some(LOADED), None) => "after its load".into(),
        (Some(READ_THROUGH), None) => "after its store was read through".into(),
        (Some(what), Some(s)) if ![LOADED, READ_THROUGH].contains(&what) => {
            format!("{s:.0} s in, past {what}")
        }
        (_, Some(s)) => format!("after {s:.0} s"),
        (_, None) => "in its load".into(),
    };
    format!("killed under its limit {when}{held}")
}

/// A line's own summary, derived whenever it is read and never kept.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Whole {
    /// The operations a second over the pass, its stalls among it.
    pub mean: f64,
    pub median: u64,
    pub worst: u64,
    /// The share of the whole seconds that did under half of the mean rate
    /// of the phase they are in. The mean and not the median: an engine that
    /// stalls for more than half its seconds has a median of nothing, and no
    /// second is under half of that.
    pub under_half: f64,
    /// The longest run of seconds with nothing done.
    pub idle: u64,
}

impl Whole {
    pub fn of(l: &Line) -> Whole {
        let mut s = l.ops.clone();
        s.sort_unstable();
        let Some(&worst) = s.first() else {
            return Whole::default();
        };
        let (mut seconds, mut under) = (0, 0);
        for span in l.spans() {
            // The seconds that are its own from end to end.
            let own = span.from.ceil() as usize..(span.to.floor() as usize).min(l.ops.len());
            let own = l.ops.get(own).unwrap_or(&[]);
            seconds += own.len();
            under += (own.iter())
                .filter(|&&n| n as f64 * 2.0 < span.rate())
                .count();
        }
        let idle = l.ops.split(|n| *n > 0).map(<[u64]>::len).max();
        Whole {
            mean: l.asked.ops() as f64 / l.secs.max(1e-9),
            median: s[s.len() / 2],
            worst,
            under_half: under as f64 / seconds.max(1) as f64,
            idle: idle.unwrap_or(0) as u64,
        }
    }
}

/// What a run's process has finished, as it leaves word of it
/// (`run::PhaseTrace`), beside the phases of `moves` by their names.
const LOADED: &str = "load";
const READ_THROUGH: &str = "read-through";
const PASSED: &str = "pass";

/// Between two looks at a run's process, each of which reads its group's
/// memory.
const LOOK: std::time::Duration = std::time::Duration::from_millis(100);

/// Waits for `child` to end: its status, and what `group` held at the last
/// look that found it alive and no kill counted. A reading once it is dead is
/// of a group its bytes have left.
fn ended(
    child: &mut std::process::Child,
    group: Option<&Bound>,
    before: Option<u64>,
) -> std::io::Result<(std::process::ExitStatus, Option<Held>)> {
    let mut held = None;
    loop {
        let now = group.and_then(|g| g.stat().ok()).map(Held::of);
        let dying = group.and_then(Bound::memory_kills) != before;
        if let Some(status) = child.try_wait()? {
            return Ok((status, held));
        }
        // A process that has yet to join its group holds nothing in it.
        if !dying && now.is_some_and(|h| h.own > 0) {
            held = now;
        }
        std::thread::sleep(LOOK);
    }
}

fn in_child(mut spec: Spec, bound: Option<&Bound>, n: u64) -> Result<LongRun, String> {
    let group = match bound {
        Some(b) => Some(b.pass(n).map_err(|e| format!("the run's group: {e}"))?),
        None => None,
    };
    spec.plan.bound = group.as_ref().map(|g| g.bound());
    let room_above = spec.plan.bound.as_ref().and_then(Bound::room_above);
    let file = spec.out.with_extension("spec");
    let text = serde_json::to_vec(&spec).map_err(|e| format!("the run's spec: {e}"))?;
    std::fs::write(&file, text).map_err(|e| format!("the run's spec: {e}"))?;
    let exe = std::env::current_exe().map_err(|e| format!("this binary's own path: {e}"))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("long-pass")
        .arg(&file)
        .envs(engines::heaps(&spec.arm, group.is_some()))
        .stdin(std::process::Stdio::null());
    if let Some(g) = &group {
        g.join_before_exec(&mut cmd);
    }
    let limited = spec.plan.bound.as_ref();
    let kills = limited.and_then(Bound::memory_kills);
    let mut child = (cmd.spawn()).map_err(|e| format!("spawning the run's process: {e}"))?;
    let (status, held) = ended(&mut child, limited, kills)
        .map_err(|e| format!("waiting for the run's process: {e}"))?;
    let began = std::fs::metadata(began(&spec.dir)).and_then(|m| m.modified());
    let killed_after = (began.ok()).and_then(|t| Some(t.elapsed().ok()?.as_secs_f64()));
    let _ = std::fs::remove_dir_all(&spec.dir);
    let mark = PhaseTrace::take(&spec.dir);
    if !status.success() {
        use std::os::unix::process::ExitStatusExt as _;
        // The seam's kill stands for the limit's, with a limit or none.
        let seam = std::env::var_os(run::KILL_AFTER).is_some();
        let limit = limited.is_some_and(|g| bound::for_memory(kills, g.memory_kills()));
        if status.signal() == Some(9) && (limit || seam) {
            // The line, where the pass had ended.
            let line = std::fs::read_to_string(&spec.out).ok();
            let line = line.and_then(|t| serde_json::from_str::<LongRun>(&t).ok());
            return Ok(LongRun {
                arm: spec.arm,
                workload: spec.workload,
                run: spec.run,
                utc: crate::row::utc_now(),
                killed: true,
                killed_after,
                killed_past: mark.map(|m| m.phase),
                killed_holding: held,
                rewarms: line.as_ref().map_or(0, |r| r.rewarms),
                line: line.map(|r| r.line).unwrap_or_default(),
                end: End::default(),
                room_above,
            });
        }
        return Err(format!(
            "the run of {} over {} failed ({status})",
            spec.arm, spec.workload
        ));
    }
    let text = std::fs::read_to_string(&spec.out).map_err(|e| format!("the run's result: {e}"))?;
    let one = serde_json::from_str(&text).map_err(|e| format!("the run's result: {e}"))?;
    Ok(LongRun { room_above, ..one })
}

/// The file a run's process makes as its pass begins, beside its store.
fn began(store: &Path) -> PathBuf {
    store.with_extension("began")
}

/// A run's own process: `bench long-pass SPEC`.
pub fn child(file: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let spec: Spec = serde_json::from_str(&text).map_err(|e| format!("the run's spec: {e}"))?;
    leave(&one(&spec)?, &spec)
}

/// The run as it stands, for the process that started this one.
fn leave(r: &LongRun, spec: &Spec) -> Result<(), String> {
    let text = serde_json::to_vec(r).map_err(|e| format!("the run's result: {e}"))?;
    std::fs::write(&spec.out, text).map_err(|e| format!("{}: {e}", spec.out.display()))
}

/// The store the run is over, opened fresh.
fn open(spec: &Spec, keys: u64) -> Result<Box<dyn Engine>, String> {
    let (plan, value) = (&spec.plan, spec.plan.value_size);
    let map_gb = run::lmdb_map_gb(keys, plan.keys.key_len() + value);
    let sizing = run::pass_sizing(plan, keys, map_gb, value as u64);
    run::prime_fresh_pool(run::prime_bytes_for(keys, plan.bound_bytes()))?;
    engines::open_sized(&spec.arm, &spec.dir, &sizing)
}

fn one(spec: &Spec) -> Result<LongRun, String> {
    std::fs::create_dir_all(&spec.dir).map_err(|e| format!("{}: {e}", spec.dir.display()))?;
    let payload = Payload::new(spec.plan.value_size, spec.plan.compress, 0xE1);
    let mut store = open(spec, spec.size)?;
    let (e, arm, size) = (&mut *store, spec.arm.as_str(), spec.size);
    let km = spec.plan.keymap(size);
    let mut done = LongRun {
        arm: spec.arm.clone(),
        workload: spec.workload.clone(),
        run: spec.run,
        utc: crate::row::utc_now(),
        killed: false,
        killed_after: None,
        killed_past: None,
        killed_holding: None,
        rewarms: 0,
        line: Line::default(),
        end: End::default(),
        room_above: None,
    };
    let seam = std::env::var(run::KILL_AFTER).ok();
    let trace = || PhaseTrace::new(&spec.dir, arm, spec.run as usize, seam.as_deref());
    let group = spec.plan.bound.as_ref();
    let past = |what: &str| trace().mark(what.into(), group);
    let device = DeviceWrites::of(&spec.dir);
    let written = || device.as_ref().and_then(DeviceWrites::written_bytes);
    let begins = || std::fs::write(began(&spec.dir), "").map_err(|e| format!("its mark: {e}"));
    // The pass's own count of its operations, held to the line's.
    let made = if spec.workload == YCSB_A {
        let mix = &ycsb::STORES[0][0];
        ycsb::Store::load(e, arm, size, spec.plan.batch, &payload)?;
        past(LOADED);
        env::sync_filesystem(&spec.dir)?;
        done.end.device_start = written();
        begins()?;
        let timed = Timed::begin(e, &spec.dir, DISK_FLOOR, spec.secs, spec.every);
        let mut timed = timed.watching(group, trace());
        let mut s = ycsb::Store::over(&mut timed, arm, size, &payload);
        let ran = s.run(mix, 0, spec.secs, spec.secs)?;
        done.line = lasted(timed, ran.secs, spec.secs);
        ran.ops
    } else {
        if spec.workload == moves::MOVES {
            moves::load(e, arm, size, &spec.plan, &payload)?;
            past(LOADED);
        } else {
            load(e, size, &spec.plan, &payload)?;
            run::zpages_refusal(arm, size, run::ZStage::Loaded, e.zpages_state())?;
            past(LOADED);
            done.rewarms = run::rewarm(e, arm, size, &km, &spec.plan)?;
            past(READ_THROUGH);
        }
        env::sync_filesystem(&spec.dir)?;
        done.end.device_start = written();
        let whole = match spec.workload.as_str() {
            moves::MOVES => spec.secs * moves::PHASES.len() as f64,
            _ => spec.secs,
        };
        begins()?;
        let timed = Timed::begin(e, &spec.dir, DISK_FLOOR, whole, spec.every);
        let mut timed = timed.watching(group, trace());
        if spec.workload == moves::MOVES {
            let made = moves::run(&mut timed, size, &km, spec.secs, &payload)?;
            done.line = timed.finish();
            made
        } else {
            let (made, secs) = mix(&mut timed, spec, &km, &payload)?;
            done.line = lasted(timed, secs, spec.secs);
            made
        }
    };
    leave(&done, spec)?;
    past(PASSED);
    in_service(e)?;
    end(e, &spec.dir, &written, &mut done.end)?;
    did_its_work(&done, made, spec)?;
    read_back(e, &done.workload, size, &km, spec.plan.value_size)?;
    Ok(done)
}

/// The line of a pass whose loop lasted `ran` by its own clock, for `secs`
/// seconds asked. The loop's clock starts before its first call, which the
/// line's starts at, by the draws of a commit: a loop that lasted its seconds
/// has its line closed no sooner than the line has too.
fn lasted(mut timed: Timed, ran: f64, secs: f64) -> Line {
    while ran >= secs && timed.elapsed() < secs {
        std::hint::spin_loop();
    }
    timed.finish()
}

/// The suite's ordered load, its sync and what that left in flight.
pub(crate) fn load(
    e: &mut dyn Engine,
    size: u64,
    plan: &Plan,
    payload: &Payload,
) -> Result<(), String> {
    e.ordered_load(true)?;
    run::load(e, size, plan, payload, Batch::flush, |i| i)?;
    e.ordered_load(false)?;
    e.settle()
}

/// One of the mixes, by the suite's loop, for the run's seconds: past the
/// count the suite would make, an insert writes an inserted key again, so
/// the store grows alike whatever the arm's rate. Its operations, and its
/// seconds by the loop's clock.
fn mix(
    e: &mut dyn Engine,
    spec: &Spec,
    km: &KeyMap,
    payload: &Payload,
) -> Result<(u64, f64), String> {
    let (letter, w);
    match spec.workload.as_str() {
        MIX_A => (letter, w) = ('A', None),
        MIX_E => (letter, w) = ('E', None),
        UPDATES => {
            letter = 'U';
            w = Some(('U', 0, 100, 0, 0, 0, KeyDist::Uniform));
        }
        other => return Err(format!("no long workload named {other}")),
    }
    let w = w
        .or_else(|| run::MIX100S.iter().find(|m| m.0 == letter).copied())
        .ok_or_else(|| format!("no mix {letter}"))?;
    let mut inserted = 0;
    cut::end_at(spec.secs);
    let got = run::one_mix(
        e,
        &spec.arm,
        &spec.workload,
        &w,
        run::MIX100S_SEED_SALT,
        spec.size,
        km,
        run::mix_ops_of(spec.size),
        spec.secs,
        &mut inserted,
        payload,
    )?;
    // Its end is this pass's length, not a cell cut short.
    cut::take();
    Ok(got)
}

/// Refuses a run that read from a store with a form file out of service: the
/// partition was read raw from then on, whatever the arm's name says.
fn in_service(e: &dyn Engine) -> Result<(), String> {
    match e.zpages_state() {
        Some(z) if z.damaged > 0 => Err(format!(
            "{}: {} of {} form files are out of service at the pass's end",
            e.name(),
            z.damaged,
            z.form_files
        )),
        _ => Ok(()),
    }
}

/// The engine left to finish, and what the device wrote for it.
pub(crate) fn end(
    e: &mut dyn Engine,
    dir: &Path,
    written: &dyn Fn() -> Option<u64>,
    end: &mut End,
) -> Result<(), String> {
    let standing = |e: &dyn Engine| -> Vec<(String, u64)> {
        let named = e.standing().into_iter();
        named.map(|(n, v)| (n.to_string(), v)).collect()
    };
    end.standing_stop = standing(e);
    let t = Instant::now();
    env::sync_filesystem(dir)?;
    end.stop_sync_secs = t.elapsed().as_secs_f64();
    end.device_stop = written();
    let t = Instant::now();
    e.sync()?;
    e.settle()?;
    let watched = e.rest()?;
    end.settle_secs = t.elapsed().saturating_sub(watched).as_secs_f64();
    env::sync_filesystem(dir)?;
    end.device_settled = written();
    end.standing_settled = standing(e);
    end.bytes_on_disk = e.size_bytes();
    Ok(())
}

/// What a workload other than `moves` asks an engine for, by its name: gets,
/// scans and puts in the hundred, and the puts of a commit.
fn asks(workload: &str) -> Option<([u64; 3], u64)> {
    Some(match workload {
        MIX_A => ([50, 0, 50], 100),
        MIX_E => ([0, 95, 5], 100),
        UPDATES => ([0, 0, 100], 100),
        YCSB_A => ([50, 0, 50], 1),
        _ => return None,
    })
}

/// Refuses a pass whose engine was asked for something other than what its
/// workload's name says: a kind it has none of, a kind further from its
/// share than five of the standard errors a draw of so many has, or commits
/// of another size. Written apart from the loops' own tables, so that a loop
/// that does another thing is seen.
fn asked_for(l: &Line, workload: &str) -> Result<(), String> {
    let Some((shares, commit)) = asks(workload) else {
        return Ok(());
    };
    let a = l.asked;
    let n = a.ops() as f64;
    let kinds = [("gets", a.gets), ("scans", a.scans), ("puts", a.puts)];
    for ((kind, made), share) in kinds.into_iter().zip(shares) {
        let p = share as f64 / 100.0;
        let off = (made as f64 - p * n).abs();
        if off > 5.0 * (n * p * (1.0 - p)).sqrt() {
            return Err(format!(
                "{made} {kind} of {n} operations, where {share} in the hundred are asked for"
            ));
        }
    }
    // Full commits and a last short one; and a mix that inserts commits those
    // it holds where its count ends, a short one more (`run::one_mix`).
    let least = a.puts.div_ceil(commit);
    let most = least + u64::from(workload == MIX_E);
    if a.deletes > 0 || !(least..=most).contains(&a.commits) {
        return Err(format!(
            "{} records put and {} deleted in {} commits, where a commit is {commit}",
            a.puts, a.deletes, a.commits
        ));
    }
    Ok(())
}

/// Holds a run to having been one: every operation the workload's loop
/// counted is in the line, of the kinds the workload's name says and, where
/// it writes by the clock, when it says (`asked_for`, `moves::did`); a layout
/// held in `moves` is what answered (`moves::served`); a store a mix runs
/// over was read through first; the line has a second for each
/// the pass lasted; and where a commit is durable the device wrote at least
/// half of what was committed (half, since a value here compresses by half).
fn did_its_work(r: &LongRun, made: u64, spec: &Spec) -> Result<(), String> {
    let l = &r.line;
    let wrong = |what: String| Err(format!("{} over {}: {what}", r.arm, r.workload));
    let moving = r.workload == moves::MOVES;
    let mixes = !moving && r.workload != YCSB_A;
    let ops = l.asked.ops();
    if ops != made || made == 0 {
        return wrong(format!(
            "the loop made {made} operations and the line holds {ops}"
        ));
    }
    let phases = if moving { moves::PHASES.len() } else { 1 };
    let least = spec.secs * phases as f64;
    if l.secs < least || l.ops.len() != l.secs as usize {
        return wrong(format!(
            "{} seconds in the line of a pass of {least:.0} s that lasted {:.1}",
            l.ops.len(),
            l.secs
        ));
    }
    // A mix looks at the clock once in so many operations, and ends at the
    // first look past its time: more of them than a turn is a pass that ended
    // by its count.
    let by_then: u64 = l.ops.iter().take(least.ceil() as usize).sum();
    let turn = 2 * cut::CHECK_EVERY + u64::from(spec.every);
    if mixes && ops - by_then > turn {
        return wrong(format!(
            "it made {} operations past its {least} s",
            ops - by_then
        ));
    }
    let asked = if moving {
        moves::did(l, spec.size, spec.secs)
            .and_then(|()| moves::served(l, &r.arm))
            .and_then(|()| match spec.plan.bound {
                Some(_) => moves::in_state(l),
                None => Ok(()),
            })
    } else {
        asked_for(l, &r.workload)
    };
    if let Err(what) = asked {
        return wrong(what);
    }
    if mixes && r.rewarms != 1 {
        return wrong(format!("its store was read through {} times", r.rewarms));
    }
    let durable = engines::guarantee(&r.arm) == Some(Guarantee::Durable);
    if let (true, Some(a), Some(b)) = (durable, r.end.device_start, r.end.device_settled) {
        // A delete is a key and no value.
        let value = if moving { 0 } else { spec.plan.value_size };
        let least = l.asked.written() * (value as u64 + 16) / 2;
        if b.saturating_sub(a) < least {
            return wrong(format!(
                "{} records committed and the device wrote {} bytes, under the {least} they need",
                l.asked.written(),
                b.saturating_sub(a)
            ));
        }
    }
    Ok(())
}

/// Keys of the store read once the engine has settled, each of which must
/// hand back a value: what a pass of writes alone has instead of answers.
fn read_back(
    e: &mut dyn Engine,
    workload: &str,
    size: u64,
    km: &KeyMap,
    value: usize,
) -> Result<(), String> {
    let mut g = KeyGen::new(KeyDist::Uniform, size, 0xBACC);
    let mut kb = [0u8; 16];
    for _ in 0..READ_BACK {
        let k = g.next();
        match workload {
            YCSB_A => ycsb::key_into(k, &mut kb),
            moves::MOVES => km.key_into(moves::left(size, k), &mut kb),
            _ => km.key_into(k, &mut kb),
        }
        let got = e.get(&kb)?;
        if got != value {
            return Err(format!(
                "{workload}: key {k} hands back {got} bytes after the pass, not {value}"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::line::{Asked, Phase};

    /// A run whose seconds made `ops`, every one of them a commit's.
    pub fn run_of(arm: &str, workload: &str, run: u32, ops: &[u64]) -> LongRun {
        let total: u64 = ops.iter().sum();
        LongRun {
            arm: arm.into(),
            workload: workload.into(),
            run,
            utc: "20261223T000000Z".into(),
            killed: false,
            killed_after: None,
            killed_past: None,
            killed_holding: None,
            line: Line {
                ops: ops.to_vec(),
                slowest_us: vec![1.0; ops.len()],
                asked: Asked {
                    puts: total,
                    commits: total.div_ceil(100),
                    ..Asked::default()
                },
                secs: ops.len() as f64 + 0.5,
                ..Line::default()
            },
            rewarms: 1,
            end: End::default(),
            room_above: None,
        }
    }

    /// `run_of` with phases of these names, beginning at these moments, the
    /// operations of a second falling evenly over it.
    pub fn phased(mut r: LongRun, phases: &[(&str, f64)]) -> LongRun {
        let done = |at: f64| -> f64 {
            let second = |(i, n): (usize, &u64)| *n as f64 * (at - i as f64).clamp(0.0, 1.0);
            r.line.ops.iter().enumerate().map(second).sum()
        };
        let of = |(name, at): &(&str, f64)| Phase {
            name: (*name).into(),
            at: *at,
            before: Asked {
                puts: done(*at) as u64,
                ..Asked::default()
            },
            ahead: None,
            ..Phase::default()
        };
        r.line.phases = phases.iter().map(of).collect();
        r.line.secs = r.line.ops.len() as f64;
        r
    }

    pub fn row_of(runs: Vec<LongRun>) -> LongRow {
        LongRow {
            utc: "20261223T000000Z".into(),
            sha: "0123456789".into(),
            rustc: String::new(),
            build: String::new(),
            machine: env::capture(),
            size: 1_000,
            keys: KeyShape::Numbered,
            value_size: 100,
            compress: 0.5,
            secs: 4.0,
            every: 1,
            runs,
            idle_bytes: Vec::new(),
            left_out: Vec::new(),
        }
    }

    /// An arm of FASTER's promise is run beside FASTER or not at all, unless it
    /// is asked for without it.
    #[test]
    fn an_arm_of_fasters_promise_is_not_left_alone() {
        let row = row_of(Vec::new());
        let arms = |of: &[&str]| of.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let why = |arm, of: &[&str], w| alone(arm, &arms(of), w, &row, None);
        let both = ["supdb", "supdb-heldpartinplace", "faster"];
        assert!(why("supdb-heldpartinplace", &both, MIX_E).is_some());
        assert_eq!(why("supdb", &both, MIX_E), None);
        assert_eq!(why("supdb-heldpartinplace", &both[..2], MIX_E), None);
        #[cfg(faster)]
        assert_eq!(why("supdb-heldpartinplace", &both, MIX_A), None);
    }

    /// A kill is said by what the run had finished and what it held.
    #[test]
    fn a_kill_is_said_by_what_was_done() {
        let of = |past: Option<&str>, after| {
            let mut r = run_of("supdb", MIX_A, 1, &[]);
            (r.killed, r.killed_after) = (true, after);
            r.killed_past = past.map(String::from);
            death(&r)
        };
        let said = |what: &str| format!("killed under its limit {what}");
        assert_eq!(of(None, None), said("in its load"));
        assert_eq!(of(Some(LOADED), None), said("after its load"));
        assert_eq!(of(Some(READ_THROUGH), Some(3.2)), said("after 3 s"));
        assert_eq!(of(Some("grow"), Some(9.0)), said("9 s in, past grow"));
        let settling = said("as its engine settled, its pass done");
        assert_eq!(of(Some(PASSED), Some(9.0)), settling);
        assert_eq!(
            of(Some(READ_THROUGH), None),
            said("after its store was read through")
        );
        let read = Held::of(BoundStat {
            rss: 1,
            cache: 2,
            shmem: 3,
            ..Default::default()
        });
        assert_eq!((read.own, read.cache, read.shared), (1, 2, 3));
        // What it held, and the shared memory where there was any.
        let mut r = run_of("supdb", MIX_A, 1, &[]);
        let mib = |own: u64, cache: u64, shared: u64| Held {
            own: own << 20,
            cache: cache << 20,
            shared: shared << 20,
        };
        r.killed_holding = Some(mib(3, 4, 0));
        let held = "last seen holding 3 MiB of its own and 4 of page cache";
        assert_eq!(death(&r), said(&format!("in its load, {held}")));
        r.killed_holding = Some(mib(3, 4, 5));
        assert!(death(&r).ends_with(&format!("{held} and 5 of shared memory")));
    }

    fn spec_of(r: &LongRun, secs: f64) -> Spec {
        Spec {
            arm: r.arm.clone(),
            workload: r.workload.clone(),
            run: r.run,
            size: 1_000,
            secs,
            every: 1,
            plan: Plan::new(Scale::Full, vec![r.arm.clone()], 1_000, 1),
            dir: PathBuf::new(),
            out: PathBuf::new(),
        }
    }

    #[test]
    fn a_line_is_said_by_all_of_its_time() {
        let whole = |ops: &[u64]| Whole::of(&run_of("supdb", MIX_A, 1, ops).line);
        let w = whole(&[100, 90, 39, 0, 110, 120, 105, 100]);
        assert_eq!((w.median, w.worst, w.idle), (100, 0, 1));
        // 664 in eight seconds and a half: half the mean is 39.06.
        assert_eq!(w.under_half, 2.0 / 8.0);
        assert!((w.mean - 664.0 / 8.5).abs() < 1e-9);
        assert_eq!(
            whole(&[100, 90, 40, 0, 110, 120, 105, 100]).under_half,
            0.125
        );
        // An engine that stalls for more than half its seconds.
        let w = whole(&[900, 0, 0, 0, 0, 0, 0, 0, 900, 900]);
        assert_eq!((w.under_half, w.idle, w.median), (0.7, 7, 0));
        assert_eq!(whole(&[0, 0, 5, 0, 5]).idle, 2);
        assert_eq!(Whole::of(&Line::default()), Whole::default());
    }

    /// A second is held to the rate of its own phase, and one two phases
    /// share to neither.
    #[test]
    fn a_second_is_slow_beside_its_own_phase() {
        let ops = [1_000, 1_000, 505, 10, 10, 10, 2];
        let r = run_of("supdb", moves::MOVES, 1, &ops);
        let mut r = phased(r, &[("a", 0.0), ("b", 2.5)]);
        r.line.phases[1].before.puts = 2_500;
        // Six of the seconds are one phase's; of those the last is slow.
        assert_eq!(Whole::of(&r.line).under_half, 1.0 / 6.0);
    }

    /// What is owed is what the device wrote after the kernel had written
    /// the pass's own, and nothing where no device is counted.
    #[test]
    fn what_is_owed_is_what_the_settle_wrote() {
        let mut end = End {
            device_start: Some(10),
            device_stop: Some(110),
            device_settled: Some(140),
            ..End::default()
        };
        assert_eq!(end.owed(), Some(30));
        end.device_settled = None;
        assert_eq!(end.owed(), None);
    }

    /// Each of the three things a run is held to refuses a run without it.
    #[test]
    fn a_run_that_did_not_do_its_work_is_refused() {
        let good = || {
            let mut r = run_of("supdb", UPDATES, 1, &[10, 20, 30, 40]);
            // Half of a hundred records of 116 bytes.
            r.end.device_start = Some(1_000);
            r.end.device_settled = Some(1_000 + 5_800);
            r
        };
        let held = |r: &LongRun, made| did_its_work(r, made, &spec_of(r, 4.0));
        assert_eq!(held(&good(), 100), Ok(()));
        assert!(held(&good(), 101)
            .unwrap_err()
            .contains("the loop made 101"));
        let none = run_of("supdb", UPDATES, 1, &[0, 0, 0, 0]);
        assert!(held(&none, 0).unwrap_err().contains("the loop made 0"));
        let mut short = good();
        short.line.ops.pop();
        assert!(held(&short, 100)
            .unwrap_err()
            .contains("3 seconds in the line"));
        let mut brief = good();
        brief.line.ops.pop();
        brief.line.secs = 3.9;
        assert!(held(&brief, 100).unwrap_err().contains("lasted 3.9"));
        let mut dry = good();
        dry.end.device_settled = Some(1_000 + 5_799);
        assert!(held(&dry, 100).unwrap_err().contains("under the 5800"));
        // An engine whose commit reaches no device is not held to one.
        dry.arm = "supdb-ingest".into();
        assert_eq!(held(&dry, 100), Ok(()));
        // Ended by its count and not by the clock.
        let mut long = good();
        long.line.ops.extend([200, 1]);
        long.line.secs = 6.5;
        long.line.asked.puts += 201;
        long.line.asked.commits += 3;
        long.end.device_settled = Some(1_000_000);
        assert_eq!(held(&long, 301), Ok(()));
        long.line.asked.puts += 1;
        let why = held(&long, 302).unwrap_err();
        assert!(why.contains("202 operations past its 4 s"), "{why}");
        // Its store read through once, before the clock.
        let mut cold = good();
        cold.rewarms = 0;
        assert!(held(&cold, 100).unwrap_err().contains("through 0 times"));
        // The phases of a moving run each last the seconds.
        let mut moved = good();
        moved.workload = moves::MOVES.into();
        assert!(held(&moved, 100).unwrap_err().contains("a pass of 28 s"));
        // A pass that asked for something else is refused by the kind.
        let mut other = good();
        other.workload = MIX_A.into();
        assert!(held(&other, 100).unwrap_err().contains("0 gets of 100"));
        // A layout held in `moves` that answered nothing.
        let mut still = run_of("supdb-zpages", moves::MOVES, 1, &[]);
        still.line = moves::tests::good(|_| [9, 0, 9, 0, 0]);
        let made = still.line.asked.ops();
        let held = |r: &LongRun| did_its_work(r, made, &spec_of(r, 2.0));
        assert_eq!(held(&still), Ok(()));
        still.line = moves::tests::good(|_| [0; 5]);
        let why = held(&still).unwrap_err();
        assert!(why.contains("small-reads: the compact form"), "{why}");
    }

    /// An engine that does nothing but take five milliseconds a commit, and
    /// says so many of its form files are out of service.
    struct Slow(u64);

    impl Engine for Slow {
        fn name(&self) -> &'static str {
            "slow"
        }
        fn features(&self) -> engines::Features {
            unreachable!("nothing here asks")
        }
        fn write_batch(&mut self, _: &[(&[u8], &[u8])]) -> engines::Res<()> {
            std::thread::sleep(std::time::Duration::from_millis(5));
            Ok(())
        }
        fn get(&mut self, _: &[u8]) -> engines::Res<usize> {
            unreachable!("updates alone")
        }
        fn range(&mut self, _: &[u8], _: usize) -> engines::Res<usize> {
            unreachable!("updates alone")
        }
        fn sync(&mut self) -> engines::Res<()> {
            Ok(())
        }
        fn size_bytes(&self) -> u64 {
            0
        }
        fn thread_reader(&self) -> engines::Res<engines::ReaderOpener> {
            Err("no threads".into())
        }
        fn zpages_state(&self) -> Option<engines::ZState> {
            Some(engines::ZState {
                damaged: self.0,
                form_files: 9,
                ..engines::ZState::default()
            })
        }
    }

    #[test]
    fn a_run_that_read_past_a_damaged_form_file_is_refused() {
        assert_eq!(in_service(&Slow(0)), Ok(()));
        let why = in_service(&Slow(1)).unwrap_err();
        assert!(why.contains("1 of 9 form files"), "{why}");
    }

    /// A mix ends at its seconds with its count far from made. In a process
    /// of its own, since the end is one for the whole of a process.
    #[test]
    fn a_mix_ends_by_the_clock_and_not_by_its_count() {
        const CHILD: &str = "SUPDB_TEST_MIX_END";
        if std::env::var_os(CHILD).is_none() {
            let name = "long::tests::a_mix_ends_by_the_clock_and_not_by_its_count";
            let o = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&o.stdout);
            assert!(o.status.success() && said.contains("1 passed"), "{o:?}");
            return;
        }
        // Its count is a thousand commits, five seconds of them.
        let mut spec = spec_of(&run_of("slow", UPDATES, 1, &[1]), 1.0);
        spec.size = 600_000;
        let km = spec.plan.keymap(spec.size);
        let payload = Payload::new(spec.plan.value_size, spec.plan.compress, 0xE1);
        let t = Instant::now();
        let (made, _) = mix(&mut Slow(0), &spec, &km, &payload).unwrap();
        assert!(t.elapsed().as_secs_f64() >= 1.0);
        let count = run::mix_ops_of(spec.size);
        assert!(0 < made && made < count / 2, "{made} of {count}");
    }

    /// A line begun after its loop's clock lasts the pass's seconds where the
    /// loop did, and is left short where the loop was.
    #[test]
    fn a_line_lasts_as_long_as_its_loop() {
        let line = |ran: f64| {
            let mut slow = Slow(0);
            let dir = std::env::temp_dir();
            let mut t = Timed::begin(&mut slow, &dir, 0, 1.0, 1);
            t.write_batch(&[(b"a", b"1")]).unwrap();
            lasted(t, ran, 1.0)
        };
        let whole = line(1.0);
        assert!(whole.secs >= 1.0, "{whole:?}");
        assert_eq!(whole.ops, [1]);
        let short = line(0.99);
        assert!(short.secs < 1.0 && short.ops.is_empty(), "{short:?}");
    }

    /// An engine that is a map of its keys to their values' lengths, whose
    /// scans each take so long.
    struct Model(
        std::collections::BTreeMap<Vec<u8>, usize>,
        std::time::Duration,
    );

    impl Engine for Model {
        fn name(&self) -> &'static str {
            "model"
        }
        fn features(&self) -> engines::Features {
            unreachable!("nothing here asks")
        }
        fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> engines::Res<()> {
            let of = |(k, v): &(&[u8], &[u8])| (k.to_vec(), v.len());
            self.0.extend(items.iter().map(of));
            Ok(())
        }
        fn get(&mut self, _: &[u8]) -> engines::Res<usize> {
            unreachable!("scans and inserts")
        }
        fn range(&mut self, from: &[u8], n: usize) -> engines::Res<usize> {
            std::thread::sleep(self.1);
            Ok(self.0.range(from.to_vec()..).take(n).map(|e| e.1).sum())
        }
        fn sync(&mut self) -> engines::Res<()> {
            Ok(())
        }
        fn size_bytes(&self) -> u64 {
            0
        }
        fn thread_reader(&self) -> engines::Res<engines::ReaderOpener> {
            Err("no threads".into())
        }
    }

    /// Mix E's line has the second its inserts ended in where the arm came to
    /// the end of its count, and none where it did not. In a process of its
    /// own, as the mix above.
    #[test]
    fn the_second_a_mix_s_inserts_ended_in_is_in_its_line() {
        const CHILD: &str = "SUPDB_TEST_INSERTS_END";
        if std::env::var_os(CHILD).is_none() {
            let name = "long::tests::the_second_a_mix_s_inserts_ended_in_is_in_its_line";
            let o = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&o.stdout);
            assert!(o.status.success() && said.contains("1 passed"), "{o:?}");
            return;
        }
        // Its count is a thousand operations.
        let mut spec = spec_of(&run_of("model", MIX_E, 1, &[1]), 1.0);
        spec.size = 6_000;
        let km = spec.plan.keymap(spec.size);
        let payload = Payload::new(spec.plan.value_size, spec.plan.compress, 0xE1);
        let line = |scan_us| {
            let mut kb = [0u8; 16];
            let mut key = |i| {
                km.key_into(i, &mut kb);
                (kb.to_vec(), spec.plan.value_size)
            };
            let there = (0..spec.size).map(&mut key).collect();
            let mut e = Model(there, std::time::Duration::from_micros(scan_us));
            let dir = std::env::temp_dir();
            let mut t = Timed::begin(&mut e, &dir, 0, spec.secs, 1);
            let (made, _) = mix(&mut t, &spec, &km, &payload).unwrap();
            let line = t.finish();
            assert_eq!(line.asked.ops(), made);
            (made, line, e.0.len() as u64 - spec.size)
        };
        let count = run::mix_ops_of(spec.size);
        let (made, fast, inserted) = line(0);
        assert!(
            made > 2 * count && inserted < count / 10,
            "{made} {inserted}"
        );
        assert!(fast.asked.puts > inserted, "{fast:?}");
        let at = fast.inserts_ended.expect("its count is made");
        assert!(0.0 < at && at < fast.secs / 2.0, "{at} of {}", fast.secs);
        let (made, slow, _) = line(5_000);
        assert!(0 < made && made < count, "{made}");
        assert_eq!(slow.inserts_ended, None);
    }

    /// Each workload is held to its kinds' shares and to the size of its
    /// commits, as far as a draw of its length can be.
    #[test]
    fn a_workload_is_what_its_name_says() {
        let of = |gets, scans, puts, deletes, commits| Line {
            asked: Asked {
                gets,
                scans,
                puts,
                deletes,
                commits,
            },
            ..Line::default()
        };
        let ok = |w: &str, l: Line| asked_for(&l, w);
        assert_eq!(ok(MIX_A, of(5_200, 0, 4_800, 0, 48)), Ok(()));
        assert_eq!(ok(YCSB_A, of(5_000, 0, 5_000, 0, 5_000)), Ok(()));
        assert_eq!(ok(MIX_E, of(0, 9_450, 550, 0, 6)), Ok(()));
        // 550 in five full ones and two short.
        assert_eq!(ok(MIX_E, of(0, 9_450, 550, 0, 7)), Ok(()));
        assert_eq!(ok(UPDATES, of(0, 0, 150, 0, 2)), Ok(()));
        for (w, l, said) in [
            (MIX_A, of(5_260, 0, 4_740, 0, 48), "5260 gets of 10000"),
            (MIX_E, of(9_500, 0, 500, 0, 5), "9500 gets of 10000"),
            (UPDATES, of(1, 0, 9_999, 0, 100), "1 gets of 10000"),
            (YCSB_A, of(5_000, 0, 5_000, 0, 50), "in 50 commits"),
            (MIX_A, of(5_000, 0, 5_000, 0, 5_000), "in 5000 commits"),
            (MIX_E, of(0, 9_450, 550, 0, 8), "in 8 commits"),
            (UPDATES, of(0, 0, 150, 0, 3), "in 3 commits"),
            (UPDATES, of(0, 0, 100, 1, 2), "100 puts of 101"),
        ] {
            let why = ok(w, l).err();
            let why = why.unwrap_or_else(|| panic!("{w} is not refused"));
            assert!(why.contains(said), "{why}");
        }
    }

    /// Every arm of FASTER's is asked what keeps it from a workload: its
    /// scans, the records it takes, the room its limit leaves, and whether
    /// this build has it.
    #[test]
    fn an_arm_that_cannot_run_a_workload_is_named_with_why() {
        let of = |size, value_size| LongRow {
            size,
            value_size,
            ..row_of(Vec::new())
        };
        let (small, ten) = (of(1_000, 100), of(10_000_000, 100));
        assert_eq!(cannot("supdb", MIX_E, &small, Some(1 << 28)), None);
        assert_eq!(cannot("supdb", MIX_A, &of(1_000, 1024), None), None);
        // A quarter of the store's records is under FASTER's index of it.
        let quarter = Some(10_000_000 * 116 / 4);
        let mib = |n: u64| Some(n << 20);
        let cases = [
            (MIX_E, &small, None, "scan", "scan"),
            (moves::MOVES, &small, None, "scan", "scan"),
            (
                YCSB_A,
                &of(1_000, 1024),
                None,
                "100-byte values",
                "100-byte values",
            ),
            (MIX_A, &ten, quarter, "beside its index", "beside its index"),
            (
                MIX_A,
                &ten,
                quarter,
                "is 256 MiB, and",
                "is 512 MiB with the copy a checkpoint makes of it, and",
            ),
            (
                MIX_A,
                &ten,
                quarter,
                "smallest log take 320 MiB",
                "read cache and the copy of a page take 576 MiB",
            ),
            (MIX_A, &ten, quarter, "the limit is 276", "the limit is 276"),
        ];
        for (workload, row, limit, faster, cached) in cases {
            for (arm, said) in [("faster", faster), ("faster-readcache", cached)] {
                let why = cannot(arm, workload, row, limit);
                let why = why.unwrap_or_else(|| panic!("{arm} {workload}: {said}"));
                assert!(why.contains(said), "{arm} {workload}: {why}");
            }
        }
        // The arm with a read cache wants the room of two logs, and of what
        // its checkpoint copies.
        for limit in [768, 1024] {
            let why = cannot("faster-readcache", MIX_A, &ten, mib(limit)).expect("no room");
            assert!(why.contains("none for a read cache"), "{why}");
        }
        // Where nothing else keeps them from it the build does, or nothing.
        for (arm, limit) in [
            ("faster", None),
            ("faster", mib(768)),
            ("faster-readcache", None),
            ("faster-readcache", mib(1280)),
        ] {
            let why = cannot(arm, MIX_A, &ten, limit);
            let built = engines::ARMS.contains(&"faster");
            assert_eq!(why.is_none(), built, "{arm} {limit:?}: {why:?}");
            assert!(why.is_none_or(|w| w.contains("Linux x86-64 alone")));
        }
    }

    /// A second sitting's runs go in a row only where they are of the same
    /// thing.
    #[test]
    fn a_row_takes_only_runs_of_its_own_shape() {
        let mut row = row_of(Vec::new());
        row.machine.device = Some("one".into());
        row.machine.filesystem = Some("one".into());
        assert_eq!(row.takes(&row.clone()), Ok(()));
        type Moves = fn(&mut LongRow);
        let moves: [Moves; 11] = [
            |r| r.sha = "f".into(),
            |r| r.build = "f".into(),
            |r| r.size += 1,
            |r| r.keys = KeyShape::Ids,
            |r| r.value_size += 1,
            |r| r.compress = 0.0,
            |r| r.secs += 1.0,
            |r| r.every += 1,
            |r| r.machine.mem_limit_bytes = Some(1 << 28),
            |r| r.machine.device = Some("another".into()),
            |r| r.machine.filesystem = Some("another".into()),
        ];
        for (i, m) in moves.iter().enumerate() {
            let mut other = row.clone();
            m(&mut other);
            assert!(row.takes(&other).is_err(), "field {i}");
        }
    }
}
