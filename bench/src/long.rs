//! The long passes (`bench long`): a workload of the suite run for minutes
//! where a row's cells last a tenth of a second, and read by the second
//! (`line`). They are for what a cell cannot show: the seconds an engine
//! stalls in, the merges it owes when the clock stops, and the layout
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
//! (`Engine::sync`, `Engine::settle`), and what the device wrote for that
//! is the bytes owed.

use crate::bound::Bound;
use crate::engines::{self, Batch, Engine};
use crate::env::{self, DeviceWrites};
use crate::line::{Line, Timed};
use crate::row::{Guarantee, MachineInfo};
use crate::run::{self, Plan};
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
/// under a limit.
pub const ARMS: [&str; 5] = ["supdb", "lmdb", "rocksdb-tuned", "supdb-held", "faster"];
pub const LIMITED_ARMS: [&str; 5] = [
    "supdb",
    "lmdb-nordahead",
    "rocksdb-tuned",
    "supdb-heldpart",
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
        match of(self).iter().zip(&of(other)).find(|(a, b)| a != b) {
            Some((a, b)) => Err(format!("the row is of {a} and this sitting of {b}")),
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
    /// The run was killed by its limit, and holds no line.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub killed: bool,
    /// The seconds the killed run's pass had gone on, by the clock of the
    /// process that started it; none where it had not begun, and died in
    /// its load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub killed_after: Option<f64>,
    pub line: Line,
    /// `moves`' phases, each with the second it began in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<(String, u64)>,
    pub end: End,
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

/// Why `arm` cannot run `workload` over a store of `size` under `limit`,
/// where it cannot: named in the row, since a line that is missing with no
/// word reads as a line nobody took.
pub fn cannot(arm: &str, workload: &str, size: u64, limit: Option<u64>) -> Option<String> {
    if arm != "faster" {
        return None;
    }
    match workload {
        MIX_E => return Some("FASTER has no ordered scan".into()),
        moves::MOVES => return Some("FASTER has no ordered scan, which a phase is".into()),
        _ => {}
    }
    let why = engines::faster_sizes(size, limit).err()?;
    let least = engines::faster_least(size);
    Some(format!(
        "{why}: its index at a bucket to two keys is {} MiB, and with none at all its first \
         overflow page and its smallest log are {} MiB of the limit's {}",
        least.0 >> 20,
        least.1 >> 20,
        limit.unwrap_or(0) >> 20
    ))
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
    let root = std::env::temp_dir().join(format!("supdb-bench-long-{}", std::process::id()));
    std::fs::create_dir_all(&root).map_err(|e| format!("{}: {e}", root.display()))?;
    let mut plan = Plan::new(Scale::Full, arms.to_vec(), row.size, row.machine.cpus);
    plan.keys = row.keys;
    plan.value_size = row.value_size;
    plan.compress = row.compress;
    let made = (|| {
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
                    if let Some(why) = cannot(arm, workload, row.size, limit) {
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
                    row.runs.push(one);
                    write(row, path)?;
                }
            }
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&root);
    made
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
         median, owed {} MB, settled in {:.1} s",
        r.line.total_ops,
        r.line.secs,
        whole.median,
        whole.worst,
        whole.under_half * 100.0,
        r.end.owed().map_or("?".into(), |b| (b >> 20).to_string()),
        r.end.settle_secs
    )
}

/// How a killed run ended, in words.
pub fn death(r: &LongRun) -> String {
    match r.killed_after {
        Some(s) => format!("killed under its limit after {s:.0} s"),
        None => "killed under its limit in its load".into(),
    }
}

/// A line's own summary, derived whenever it is read and never kept.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Whole {
    pub median: u64,
    pub worst: u64,
    /// The share of seconds under half the median.
    pub under_half: f64,
}

impl Whole {
    pub fn of(l: &Line) -> Whole {
        let mut s = l.ops.clone();
        s.sort_unstable();
        let Some(&worst) = s.first() else {
            return Whole {
                median: 0,
                worst: 0,
                under_half: 0.0,
            };
        };
        let median = s[s.len() / 2];
        let under = s.iter().filter(|&&n| n * 2 < median).count();
        Whole {
            median,
            worst,
            under_half: under as f64 / s.len() as f64,
        }
    }
}

fn in_child(mut spec: Spec, bound: Option<&Bound>, n: u64) -> Result<LongRun, String> {
    let group = match bound {
        Some(b) => Some(b.pass(n).map_err(|e| format!("the run's group: {e}"))?),
        None => None,
    };
    spec.plan.bound = group.as_ref().map(|g| g.bound());
    let file = spec.out.with_extension("spec");
    let text = serde_json::to_vec(&spec).map_err(|e| format!("the run's spec: {e}"))?;
    std::fs::write(&file, text).map_err(|e| format!("the run's spec: {e}"))?;
    let exe = std::env::current_exe().map_err(|e| format!("this binary's own path: {e}"))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("long-pass")
        .arg(&file)
        .stdin(std::process::Stdio::null());
    if let Some(g) = &group {
        g.join_before_exec(&mut cmd);
    }
    let status = cmd
        .status()
        .map_err(|e| format!("spawning the run's process: {e}"))?;
    let began = std::fs::metadata(began(&spec.dir)).and_then(|m| m.modified());
    let killed_after = (began.ok()).and_then(|t| Some(t.elapsed().ok()?.as_secs_f64()));
    let _ = std::fs::remove_dir_all(&spec.dir);
    if !status.success() {
        use std::os::unix::process::ExitStatusExt as _;
        if status.signal() == Some(9) && bound.is_some() {
            return Ok(LongRun {
                arm: spec.arm,
                workload: spec.workload,
                run: spec.run,
                utc: crate::row::utc_now(),
                killed: true,
                killed_after,
                line: Line::default(),
                phases: Vec::new(),
                end: End::default(),
            });
        }
        return Err(format!(
            "the run of {} over {} failed ({status})",
            spec.arm, spec.workload
        ));
    }
    let text = std::fs::read_to_string(&spec.out).map_err(|e| format!("the run's result: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("the run's result: {e}"))
}

/// The file a run's process makes as its pass begins, beside its store.
fn began(store: &Path) -> PathBuf {
    store.with_extension("began")
}

/// A run's own process: `bench long-pass SPEC`.
pub fn child(file: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let spec: Spec = serde_json::from_str(&text).map_err(|e| format!("the run's spec: {e}"))?;
    let one = one(&spec)?;
    let text = serde_json::to_vec(&one).map_err(|e| format!("the run's result: {e}"))?;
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
        line: Line::default(),
        phases: Vec::new(),
        end: End::default(),
    };
    let device = DeviceWrites::of(&spec.dir);
    let written = || device.as_ref().and_then(DeviceWrites::written_bytes);
    let begins = || std::fs::write(began(&spec.dir), "").map_err(|e| format!("its mark: {e}"));
    // The pass's own count of its operations, held to the line's.
    let made = if spec.workload == YCSB_A {
        let mix = &ycsb::STORES[0][0];
        ycsb::Store::load(e, arm, size, spec.plan.batch, &payload)?;
        env::sync_filesystem(&spec.dir)?;
        done.end.device_start = written();
        begins()?;
        let mut timed = Timed::begin(e, &spec.dir, DISK_FLOOR, spec.secs, spec.every);
        let mut s = ycsb::Store::over(&mut timed, arm, size, &payload);
        let ran = s.run(mix, 0, spec.secs, spec.secs)?;
        done.line = timed.finish();
        ran.ops
    } else {
        if spec.workload == moves::MOVES {
            moves::load(e, size, &spec.plan, &payload)?;
        } else {
            load(e, size, &spec.plan, &payload)?;
            run::rewarm(e, arm, size, &km, &spec.plan)?;
        }
        env::sync_filesystem(&spec.dir)?;
        done.end.device_start = written();
        let whole = match spec.workload.as_str() {
            moves::MOVES => spec.secs * moves::PHASES.len() as f64,
            _ => spec.secs,
        };
        begins()?;
        let mut timed = Timed::begin(e, &spec.dir, DISK_FLOOR, whole, spec.every);
        let made = if spec.workload == moves::MOVES {
            let made = moves::run(&mut timed, size, &km, spec.secs, &payload)?;
            done.phases = made.1;
            made.0
        } else {
            mix(&mut timed, spec, &km, &payload)?
        };
        done.line = timed.finish();
        made
    };
    end(e, &spec.dir, &written, &mut done.end)?;
    did_its_work(&done, made, spec)?;
    read_back(e, &done.workload, size, &km, spec.plan.value_size)?;
    Ok(done)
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
/// the store grows alike whatever the arm's rate.
fn mix(e: &mut dyn Engine, spec: &Spec, km: &KeyMap, payload: &Payload) -> Result<u64, String> {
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
    Ok(got.0)
}

/// The engine left to finish, and what the device wrote for it.
fn end(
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
    end.settle_secs = t.elapsed().as_secs_f64();
    env::sync_filesystem(dir)?;
    end.device_settled = written();
    end.standing_settled = standing(e);
    end.bytes_on_disk = e.size_bytes();
    Ok(())
}

/// Holds a run to having been one: every operation the workload's loop
/// counted is in the line, the line has a second for each the pass lasted,
/// and where a commit is durable the device wrote at least half of what was
/// committed (half, since a value here compresses by half).
fn did_its_work(r: &LongRun, made: u64, spec: &Spec) -> Result<(), String> {
    let l = &r.line;
    let wrong = |what: String| Err(format!("{} over {}: {what}", r.arm, r.workload));
    if l.total_ops != made || made == 0 {
        return wrong(format!(
            "the loop made {made} operations and the line holds {}",
            l.total_ops
        ));
    }
    let least = spec.secs
        * if r.phases.is_empty() {
            1.0
        } else {
            r.phases.len() as f64
        };
    if l.secs < least || l.ops.len() != l.secs as usize {
        return wrong(format!(
            "{} seconds in the line of a pass of {least:.0} s that lasted {:.1}",
            l.ops.len(),
            l.secs
        ));
    }
    let durable = engines::guarantee(&r.arm) == Some(Guarantee::Durable);
    if let (true, Some(a), Some(b)) = (durable, r.end.device_start, r.end.device_settled) {
        // A delete is a key and no value.
        let value = if r.phases.is_empty() {
            spec.plan.value_size
        } else {
            0
        };
        let least = l.total_written * (value as u64 + 16) / 2;
        if b.saturating_sub(a) < least {
            return wrong(format!(
                "{} records committed and the device wrote {} bytes, under the {least} they need",
                l.total_written,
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

    /// A run whose seconds made `ops`, every one of them a commit's.
    pub fn run_of(arm: &str, workload: &str, run: u32, ops: &[u64]) -> LongRun {
        let total = ops.iter().sum();
        LongRun {
            arm: arm.into(),
            workload: workload.into(),
            run,
            utc: "20261223T000000Z".into(),
            killed: false,
            killed_after: None,
            line: Line {
                ops: ops.to_vec(),
                slowest_us: vec![1.0; ops.len()],
                total_ops: total,
                total_written: total,
                secs: ops.len() as f64 + 0.5,
                ..Line::default()
            },
            phases: Vec::new(),
            end: End::default(),
        }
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
    fn a_line_is_said_by_its_median_its_worst_and_its_slow_seconds() {
        let r = run_of("supdb", MIX_A, 1, &[100, 90, 49, 0, 110, 120, 105, 100]);
        let w = Whole::of(&r.line);
        assert_eq!((w.median, w.worst), (100, 0));
        assert_eq!(w.under_half, 2.0 / 8.0, "49 and 0, and 50 would not be");
        assert_eq!(Whole::of(&Line::default()).median, 0);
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
        // The phases of a moving run each last the seconds.
        let mut moved = good();
        moved.phases = vec![("a".into(), 0), ("b".into(), 2)];
        assert!(held(&moved, 100).unwrap_err().contains("a pass of 8 s"));
    }

    #[test]
    fn an_arm_that_cannot_run_a_workload_is_named_with_why() {
        assert_eq!(cannot("supdb", MIX_E, 1_000, Some(1 << 28)), None);
        assert_eq!(cannot("faster", MIX_A, 10_000_000, None), None);
        assert!(cannot("faster", MIX_E, 1_000, None)
            .unwrap()
            .contains("scan"));
        // A quarter of the store's records is under FASTER's index of it.
        let quarter = 10_000_000 * 116 / 4;
        let why = cannot("faster", MIX_A, 10_000_000, Some(quarter)).unwrap();
        for said in [
            "beside its index",
            "is 256 MiB",
            "are 256 MiB of the limit's 276",
        ] {
            assert!(why.contains(said), "{why}");
        }
    }

    /// A second sitting's runs go in a row only where they are of the same
    /// thing.
    #[test]
    fn a_row_takes_only_runs_of_its_own_shape() {
        let row = row_of(Vec::new());
        assert_eq!(row.takes(&row.clone()), Ok(()));
        type Moves = fn(&mut LongRow);
        let moves: [Moves; 9] = [
            |r| r.sha = "f".into(),
            |r| r.build = "f".into(),
            |r| r.size += 1,
            |r| r.keys = KeyShape::Ids,
            |r| r.value_size += 1,
            |r| r.compress = 0.0,
            |r| r.secs += 1.0,
            |r| r.every += 1,
            |r| r.machine.mem_limit_bytes = Some(1 << 28),
        ];
        for (i, m) in moves.iter().enumerate() {
            let mut other = row.clone();
            m(&mut other);
            assert!(row.takes(&other).is_err(), "field {i}");
        }
    }
}
