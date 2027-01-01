//! A row: one run's measurements and the machine they were taken on.
//!
//! Nothing in a row is derived. `samples` is the raw per-rep values;
//! median, CI and spread are computed when the series is read, so a change
//! to the statistic recomputes history rather than stranding it. The machine
//! fields are what was read; the class that decides which rows are
//! comparable is derived from them by `Row::class` at read time.

use crate::workload::KeyShape;
use crate::Scale;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

/// What an arm promises about a committed batch. Comparisons are made
/// within a guarantee, never across one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Guarantee {
    /// Every batch is on the device before the call returns.
    Durable,
    /// Written to the OS; the OS gets to it.
    Buffered,
    /// In the process's memory when the call returns, and on the device at
    /// the engine's next checkpoint: a process that is killed loses what it
    /// wrote since. FASTER's, which has no stronger promise to configure
    /// and so no place in the two groups above, and the engine's where it has
    /// no log (`supdb::SyncPolicy::Unlogged`) or holds it in the process
    /// (`Explicit`).
    Memory,
}

/// The machine, as read. Nothing here is classified.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MachineInfo {
    pub arch: String,
    pub cpu_model: String,
    pub cpus: usize,
    pub mem_total_kb: u64,
    pub page_size: u64,
    pub cache_line: usize,
    /// False when the line size was defaulted rather than read. A layout
    /// constant built on a guessed line size is not a measurement, and on
    /// Apple Silicon the guess is wrong by a factor of two.
    pub cache_line_detected: bool,
    pub l1d: usize,
    pub l2: usize,
    pub l3: usize,
    pub kernel: String,
    pub governor: String,
    pub thp: String,
    pub smt_on: bool,
    pub pmu_available: bool,
    pub aslr_disabled: bool,
    /// `none` on bare metal, `unknown` where an ARM host says nothing
    /// either way; otherwise the hypervisor as the host names it
    /// -- `kvm`, `firecracker`, `vmware` -- or `hypervisor` when it says only
    /// that there is one. A noisy VM is a class like any other.
    pub virtualised: String,
    /// The memory bound the run measured under (`bound::Bound`), as the
    /// kernel read it back; none for an unbounded run. It is part of the
    /// class, since a store past the bound reads from the device where
    /// the same store unbounded reads from memory. Defaulted on read so
    /// that every row banked before the field parses, as the three device
    /// fields below are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_limit_bytes: Option<u64>,
    /// The block device under the run's stores, as its queue reports it:
    /// its readahead window, whether it calls itself rotational, and its
    /// write cache's mode. None where the device cannot be found from the
    /// temp directory or the file is unreadable, which a macOS row is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_ahead_kb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotational: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_cache: Option<String>,
    /// The block device's name (`vda`), from the same lookup. A row from
    /// a RAM-backed one is never written (`env::ram_backed`): the
    /// device is in every out-of-core rate, and one that is not the
    /// machine's is for the counts alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// The filesystem the stores are on and its mount's options, as the
    /// kernel lists them (`ext4 rw,relatime`), since what a sync costs is
    /// the filesystem's as much as the device's. Recorded and no part of
    /// the class, though the gate reads what a sync did from it
    /// (`sync_flushes`); none in a row from before the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<String>,
}

/// What a commit of the row's workloads holds: the puts of a load's, the
/// updates of a mix's (`mix100-*`, `mix100s-*` and `threads-*`), whose reads
/// are not in it, and the operations of YCSB's own (`ycsb1-*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commits {
    pub load: u64,
    pub mix: u64,
    pub ycsb: u64,
}

/// What every row from before the field was run with, and holds no `ycsb1`.
impl Default for Commits {
    fn default() -> Commits {
        Commits {
            load: 1_000,
            mix: 100,
            ycsb: 1,
        }
    }
}

impl Commits {
    fn is_default(&self) -> bool {
        *self == Commits::default()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Measurement {
    pub workload: String,
    pub arm: String,
    pub guarantee: Guarantee,
    /// The ladder rung in keys. The floors carry no size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    pub quantity: String,
    pub unit: String,
    /// One value per repetition, in the order they were taken.
    pub samples: Vec<f64>,
}

/// A cold cell whose premise failed in both its attempts
/// (`run::ColdCell::Refused`): left out of the row's samples and named
/// here, with both attempts' rounds slower against the rounds, their
/// prices a get in nanoseconds, and the refusal's words. One rep's is the
/// host's placement; every rep's at an arm's rung, the store's or the
/// churn's, fails the gate (`gate::Report::cold_refused`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColdRefused {
    pub arm: String,
    pub size: u64,
    pub rep: usize,
    pub rounds: usize,
    pub first_slower: usize,
    pub first_cold_ns: f64,
    pub first_unchurned_ns: f64,
    pub slower: usize,
    pub cold_ns: f64,
    pub unchurned_ns: f64,
    pub words: String,
}

impl ColdRefused {
    pub fn describe(&self) -> String {
        format!(
            "{} at rep {} of {} keys, cold slower in {} and {} of {}, {:.0} ns a get against \
             {:.0} and {:.0} against {:.0}",
            self.arm,
            self.rep,
            self.size,
            self.first_slower,
            self.slower,
            self.rounds,
            self.first_cold_ns,
            self.first_unchurned_ns,
            self.cold_ns,
            self.unchurned_ns
        )
    }
}

/// A pass the run's limit on a pass's length cut (`cut`, `bench run
/// --pass-limit`): the arm, the rung and the rep, the phase as the row names
/// its quantities (`mix100-B`, `threads-A_3t`), and the operations it made of
/// its count over the seconds it ran, which its cell is the rate of.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cut {
    pub arm: String,
    pub size: u64,
    pub rep: usize,
    pub phase: String,
    pub ops: u64,
    pub count: u64,
    pub secs: f64,
}

/// The name today of a mix that commits a hundred writes at a time, from the
/// name a row banked before `ycsb1` calls it by: the cell is the same, and its
/// history with it, where a name that said YCSB said what it was not.
fn mix_today(workload: &str) -> Option<String> {
    let (family, letter) = workload.split_once('-')?;
    let family = match family {
        "ycsb" => "mix100",
        "ycsbs" => "mix100s",
        _ => return None,
    };
    matches!(letter, "A" | "B" | "C" | "D" | "E" | "F").then(|| format!("{family}-{letter}"))
}

/// A pass the kernel killed under the run's bound (`run::PassOutcome`):
/// the arm, the rung and the rep it was, the last phase it finished and
/// what the group held at that phase's end. A row that carries one is
/// written under `killed/` and never beside the series (`Row::write`),
/// since a roster the bound does not fit is not a measurement of the
/// bound; what the other arms measured is kept in it, and the kill says
/// where to look. Before this the kill ended the run, with every cell
/// measured before it gone and, as the engine's notes record of one,
/// the phase it was in not known.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Kill {
    pub arm: String,
    pub size: u64,
    pub rep: usize,
    /// The last phase the pass completed, as the row names it
    /// (`load-shuffled`, `read_2t`, `scan-lag_upd10pct`), or none when
    /// it died in its first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_phase: Option<String>,
    /// The group's anonymous and file bytes at that phase's end, from its
    /// `memory.stat`, where the pass recorded them, and those of its shared
    /// memory, which is where a store under a cipher keeps the files it is
    /// writing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_bytes: Option<u64>,
    pub utc: String,
    /// The kill fell in a rep that was cut after it and taken again whole
    /// (`ledger::Ledger::forget_rep`): the row holds the retaken rep's
    /// cells, this arm's among them where it ran, beside the kill, since
    /// a bound that killed the arm once is a bound the roster does not
    /// fit whatever the retake did. Absent from the file for any other.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retaken: bool,
    /// The kill fell in the arm's memory pass (`memory`), a store and a
    /// process of its own after the arm's pass had stood: in a row under a
    /// limit it is among `Row::memory_killed` and not `Row::killed`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub memory: bool,
}

impl Kill {
    /// The phase the pass had finished, for a line that names it.
    pub fn after(&self) -> String {
        match &self.after_phase {
            Some(p) if self.memory => match p.rsplit('_').next() {
                Some("load") => " after its load".into(),
                Some("read") => " after its reads".into(),
                Some("scan") => " after its scans".into(),
                _ => " after its mix".into(),
            },
            Some(p) => format!(" after {p}"),
            None => " in its first phase".to_string(),
        }
    }

    /// The kill as a line names it: the arm, the rep, the rung, the phase
    /// it fell after, and whether its rep was taken again.
    pub fn describe(&self) -> String {
        format!(
            "{}{} at rep {} of {} keys{}{}",
            self.arm,
            if self.memory {
                " in its memory pass"
            } else {
                ""
            },
            self.rep,
            self.size,
            self.after(),
            if self.retaken {
                ", in a rep cut and taken again"
            } else {
                ""
            }
        )
    }
}

/// Where a later sitting of a resumed run began (`bench run --resume`,
/// `ledger`): the rung and the rep it took up at, and when. A run in
/// one sitting has none, and its row is the file it always was.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Resumption {
    pub utc: String,
    pub size: u64,
    pub rep: usize,
    /// Whether the sitting kept passes of a rep that was cut
    /// (`--resume-passes`): its arms then took turns over two sittings, and
    /// the row is no row of the series.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub passes_kept: bool,
    /// The machine as this sitting read it: the row's own is the first's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineInfo>,
}

/// The workloads no arm is held to the reps of: a rep may leave a snapshot's
/// hold out (`Row::left_out`), and a run's own record is of no pass.
const NO_PASS: [&str; 2] = [crate::run::SNAPSHOT_HOLD, crate::run::AUDIT_WORKLOAD];

/// Whether an arm runs a workload that another arm of its row holds. FASTER and
/// RocksDB's PlainTable scan nothing; FASTER opens nothing after a crash and
/// takes one shape of value; the threaded mixes are of the two arms of one
/// guarantee. What the first version's arms run is what they hold.
fn can_run(arm: &str, workload: &str) -> bool {
    let faster = arm.starts_with("faster");
    let scans = matches!(
        workload,
        "scan" | "scan on threads" | "scan-mixed" | "mix100-E" | "mix100s-E" | "ycsb1-E"
    );
    let no_faster = ["recover", "multi", "heldout"];
    !(arm.starts_with("supdb-v0")
        || workload.starts_with("threads-")
        || (scans && (faster || arm == "rocksdb-plain"))
        || (faster && no_faster.iter().any(|w| workload.starts_with(w))))
}

/// The ladder and the reps a run was asked for (`run::Plan`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    pub bottom: u64,
    pub top: u64,
    pub reps: usize,
}

/// The directory under the runs directory a row with a kill goes to,
/// beside `<scale>/` and never in it.
pub const KILLED_DIR: &str = "killed";

/// The directory under the runs directory a row of some passes goes to
/// (`bench run --passes`), beside `<scale>/` too.
pub const PASSES_DIR: &str = "passes";

/// JSON with a line for each field of the outermost object and for each entry
/// of a list that is such a field, and no space within one.
#[derive(Default)]
struct Lines {
    /// The lists and objects open.
    depth: usize,
    /// Whether the innermost one open holds anything yet.
    held: bool,
}

impl Lines {
    fn open<W: ?Sized + io::Write>(&mut self, to: &mut W, with: &[u8]) -> io::Result<()> {
        self.depth += 1;
        self.held = false;
        to.write_all(with)
    }

    fn entry<W: ?Sized + io::Write>(
        &self,
        to: &mut W,
        first: bool,
        lines: usize,
    ) -> io::Result<()> {
        if !first {
            to.write_all(b",")?;
        }
        if self.depth <= lines {
            to.write_all(b"\n")?;
        }
        Ok(())
    }

    fn close<W: ?Sized + io::Write>(
        &mut self,
        to: &mut W,
        with: &[u8],
        lines: usize,
    ) -> io::Result<()> {
        if self.held && self.depth <= lines {
            to.write_all(b"\n")?;
        }
        self.depth -= 1;
        to.write_all(with)
    }
}

impl serde_json::ser::Formatter for Lines {
    fn begin_array<W: ?Sized + io::Write>(&mut self, to: &mut W) -> io::Result<()> {
        self.open(to, b"[")
    }
    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        to: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.entry(to, first, 2)
    }
    fn end_array_value<W: ?Sized + io::Write>(&mut self, _: &mut W) -> io::Result<()> {
        self.held = true;
        Ok(())
    }
    fn end_array<W: ?Sized + io::Write>(&mut self, to: &mut W) -> io::Result<()> {
        self.close(to, b"]", 2)
    }
    fn begin_object<W: ?Sized + io::Write>(&mut self, to: &mut W) -> io::Result<()> {
        self.open(to, b"{")
    }
    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        to: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.entry(to, first, 1)
    }
    fn end_object_value<W: ?Sized + io::Write>(&mut self, _: &mut W) -> io::Result<()> {
        self.held = true;
        Ok(())
    }
    fn end_object<W: ?Sized + io::Write>(&mut self, to: &mut W) -> io::Result<()> {
        self.close(to, b"}", 1)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Row {
    /// When the run started, `YYYYMMDDThhmmssZ`.
    pub utc: String,
    pub sha: String,
    pub rustc: String,
    pub scale: Scale,
    pub machine: MachineInfo,
    pub measurements: Vec<Measurement>,
    /// The passes the bound's kill took (`Kill`): empty, and absent from
    /// the file, for a row every pass of which ran.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub killed: Vec<Kill>,
    /// The memory passes the row's limit killed (`Kill::memory`); with no
    /// limit such a kill is the machine's, and is in `killed`. The arm's
    /// own pass stood beside each, so the row is where it would be without
    /// it, and what the reps that lived held is not said: it is of the least
    /// the arm needed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memory_killed: Vec<Kill>,
    /// The cold cells the premise refused (`ColdRefused`), each no sample.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cold_refused: Vec<ColdRefused>,
    /// The passes the run's limit on a pass's length cut (`Cut`): empty,
    /// and absent, for a row run with no limit or none past it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cut: Vec<Cut>,
    /// The run's limit on a pass's length, in seconds (`run::Plan::
    /// pass_limit_secs`): absent for a row run with none, every row of the
    /// series. A row with one is no row of the series (`bench gate`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass_limit_secs: Option<f64>,
    /// The least a pass of the run lasted, in seconds (`run::Plan::
    /// min_pass_secs`): absent for a row from before rows said it, whose
    /// passes had none or the first one (`gate::minimum`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_pass_secs: Option<f64>,
    /// The sittings after the first of a resumed run (`Resumption`):
    /// empty, and absent, for a run in one sitting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resumptions: Vec<Resumption>,
    /// What the stores' keys were (`KeyShape`): absent from the file for
    /// the numbered keys, which every row before the field was of, so
    /// those rows' bytes stand as they were written.
    #[serde(default, skip_serializing_if = "KeyShape::is_numbered")]
    pub keys: KeyShape,
    /// The bytes of each value (`Plan::value_size`): absent from the file
    /// at the suite's hundred, which every row before the field was of.
    #[serde(
        default = "default_value_size",
        skip_serializing_if = "is_default_value_size"
    )]
    pub value_size: usize,
    /// The fraction of each value that compresses (`Plan::compress`):
    /// absent from the file at the suite's half, which every row before
    /// the field was of.
    #[serde(
        default = "default_compress",
        skip_serializing_if = "is_default_compress"
    )]
    pub compress: f64,
    /// The flags every engine was compiled with (`run::build`): absent from
    /// the file for the rows before it, whose C and C++ comparators had
    /// `cc`'s frame pointers and the host compiler's protections that the
    /// engine's Rust did not, and whose RocksDB had no CRC instruction
    /// (`bench/.cargo/config.toml`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub build: String,
    /// What the row is without, each by its arm and with why: an arm of the
    /// roster that cannot take the keys' shape (`engines::left_out`), and a
    /// rep's cell with no value to give (`run::SNAPSHOT_HOLD`). Absent from
    /// the file where there is none, every row before the field among them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<(String, String)>,
    /// What each arm of RocksDB's and FASTER's was opened with that its
    /// store does not ship (`engines::opened_with`), a string an arm: what
    /// the arm's series is told apart by (`gate::SeriesArms`). Absent from
    /// the file for the rows before it and for a row with no such arm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opened: Vec<(String, String)>,
    /// What the run was asked for: absent from the file for the rows before
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<Asked>,
    /// What a commit holds, by workload (`Commits`): absent from the file
    /// where it is what every row before the field was run with.
    #[serde(default, skip_serializing_if = "Commits::is_default")]
    pub commits: Commits,
    /// Whether each arm's rep ran in a process of its own
    /// (`run::Plan::fresh_process`): none in a row from before the field,
    /// which ran as its scale does by default (`Row::own_process`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh_process: Option<bool>,
    /// Whether the build that took the row has the RocksDB that keeps its
    /// memtable after a load, which then stands for it in memory
    /// (`cells::rocksdb_in`): absent from the file, and false, for a row of a
    /// build without that arm, whatever day it was taken.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rocksdb_keeps: bool,
}

fn default_value_size() -> usize {
    crate::run::VALUE_SIZE
}

fn is_default_value_size(v: &usize) -> bool {
    *v == crate::run::VALUE_SIZE
}

fn default_compress() -> f64 {
    crate::run::COMPRESS
}

fn is_default_compress(c: &f64) -> bool {
    *c == crate::run::COMPRESS
}

impl Row {
    /// Whether each arm's rep ran in a process of its own: as recorded, and
    /// in a row from before the record as the plan's default was, which is
    /// so under a memory limit and in no other.
    pub fn own_process(&self) -> bool {
        self.fresh_process
            .unwrap_or(self.machine.mem_limit_bytes.is_some())
    }

    /// `<utc>-<sha7>.json`.
    pub fn file_name(&self) -> String {
        let sha7: String = self.sha.chars().take(7).collect();
        format!("{}-{sha7}.json", self.utc)
    }

    /// Write under `runs/<scale>/` and return the path -- or, for a row
    /// with a pass killed under its bound (`killed`), under
    /// `runs/killed/<scale>/`, where neither the gate's history nor the
    /// figures read: the other arms' cells are kept for whoever reads
    /// them, and the series never sees a row of a roster its bound did
    /// not fit. A row that kept a cut rep's passes (`Resumption::
    /// passes_kept`) goes under `runs/passes/`, as a row of some passes
    /// does. A run banks its row after every rung, so the copy an
    /// earlier rung left in another place is removed here, and the row
    /// on disk is in one place and whole.
    pub fn write(&self, runs: &Path) -> io::Result<PathBuf> {
        let at = |root: PathBuf| root.join(self.scale.as_str());
        let series = at(runs.to_path_buf());
        let killed = at(runs.join(KILLED_DIR));
        let some = if runs.ends_with(PASSES_DIR) {
            series.clone()
        } else {
            at(runs.join(PASSES_DIR))
        };
        let dir = if !self.killed.is_empty() {
            killed.clone()
        } else if self.resumptions.iter().any(|r| r.passes_kept) {
            some.clone()
        } else {
            series.clone()
        };
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(self.file_name());
        std::fs::write(&path, self.text()?)?;
        for other in [series, killed, some] {
            if other == dir {
                continue;
            }
            match std::fs::remove_file(other.join(self.file_name())) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(path)
    }

    /// The row as its file holds it: a line a field, and in a list a line an
    /// entry, so that two rows differ by measurement and a sample costs no
    /// line of its own (`Lines`).
    fn text(&self) -> io::Result<Vec<u8>> {
        let mut text = Vec::new();
        let mut to = serde_json::Serializer::with_formatter(&mut text, Lines::default());
        self.serialize(&mut to)?;
        text.push(b'\n');
        Ok(text)
    }

    pub fn read(path: &Path) -> io::Result<Row> {
        let text = std::fs::read_to_string(path)?;
        let mut row: Row = serde_json::from_str(&text).map_err(io::Error::other)?;
        let names = row.measurements.iter_mut().map(|m| &mut m.workload);
        for name in names.chain(row.cut.iter_mut().map(|c| &mut c.phase)) {
            if let Some(today) = mix_today(name) {
                *name = today;
            }
        }
        // The drained point of the lag sweep, which writes nothing, is the
        // cell it was; the points after it are not (`run::lag_suffix`).
        for m in &mut row.measurements {
            if m.workload == "scan-lag" {
                if let Some(base) = m.quantity.strip_suffix("_lag0pct") {
                    m.quantity = format!("{base}{}", crate::run::lag_suffix(0));
                }
            }
        }
        Ok(row)
    }

    /// Where the row falls short of what its run was asked for, a line a rung:
    /// a rung nothing was measured at, the arms with fewer reps there than
    /// asked, of those the row holds at any, and the workloads an arm has fewer
    /// of, by the most samples of any cell, since some take a rep in fewer. A
    /// workload is an arm's where it holds it at any rung, or where another arm
    /// holds it at this one and it can run it (`can_run`); a snapshot's hold,
    /// which a rep may leave out with a word, is none's. An arm killed at a
    /// rung is not asked for its reps there: the kill says it, as the row says
    /// a memory pass killed and a cold read refused.
    pub fn falls_short(&self) -> Vec<String> {
        let Some(asked) = self.asked else {
            return Vec::new();
        };
        // A pass on several threads writes under the name of the one of one.
        let name = |m: &Measurement| {
            let threads = m.quantity.rsplit_once('_');
            let threads = threads.and_then(|(_, t)| t.strip_suffix('t')?.parse::<usize>().ok());
            match m.workload.as_str() {
                w @ ("read" | "scan") if threads.is_some_and(|n| n > 1) => {
                    format!("{w} on threads")
                }
                w => w.to_string(),
            }
        };
        let mut reps: BTreeMap<(&str, String, u64), usize> = BTreeMap::new();
        for m in &self.measurements {
            if let (true, Some(z)) = (m.arm != crate::run::FLOOR_ARM, m.size) {
                let n = reps.entry((&m.arm, name(m), z)).or_default();
                *n = m.samples.len().max(*n);
            }
        }
        let arms: BTreeSet<&str> = reps.keys().map(|(a, _, _)| *a).collect();
        let short = |size: u64| -> Option<String> {
            let of = |n: usize| format!("{n} of the {} reps asked for", asked.reps);
            if !reps.iter().any(|((_, _, z), n)| *z == size && *n > 0) {
                return Some(format!("{size} keys: {}", of(0)));
            }
            let at = |k: &Kill, arm: &str| k.arm == arm && k.size == size;
            let mut less = Vec::new();
            for arm in &arms {
                if self.killed.iter().any(|k| at(k, arm) && !k.retaken) {
                    continue;
                }
                let held = |w: &str| reps.get(&(*arm, w.to_string(), size)).copied().unwrap_or(0);
                let its: BTreeSet<&str> = reps
                    .keys()
                    .filter(|(_, w, _)| !NO_PASS.contains(&w.as_str()))
                    .filter(|(a, w, z)| a == arm || (*z == size && can_run(arm, w)))
                    .map(|(_, w, _)| w.as_str())
                    .collect();
                let most = its.iter().map(|w| held(w)).max().unwrap_or(0);
                if most < asked.reps {
                    less.push(format!("{} of {arm}", of(most)));
                    continue;
                }
                for w in its {
                    let said = match w {
                        "memory" => self.memory_killed.iter().any(|k| at(k, arm)),
                        "read-cold" => {
                            let mut no = self.cold_refused.iter();
                            no.any(|c| c.arm == *arm && c.size == size)
                        }
                        _ => false,
                    };
                    if held(w) < asked.reps && !said {
                        less.push(format!("{} of {w} of {arm}", of(held(w))));
                    }
                }
            }
            (!less.is_empty()).then(|| format!("{size} keys: {}", less.join(", ")))
        };
        crate::ladder_from(asked.bottom, asked.top)
            .into_iter()
            .filter_map(short)
            .collect()
    }

    /// Which rows are comparable. Derived here, at read time, from the
    /// fields as read -- change this function and history re-buckets.
    ///
    /// Architecture, the CPU model, the core count, memory to the nearest
    /// power of two, and whether the host is virtualised. Two GitHub
    /// runners of the same instance type land in the same class, which is
    /// what a band needs. A bounded run appends its bound in exact
    /// mebibytes (`/b1536m`): the bound decides what the store reads
    /// from, so two bounds are two classes, and an unbounded row's class
    /// is the string it always was, which `every_banked_row_keeps_its_class`
    /// holds over every row under `runs/`. A row over keys that are not
    /// the numbered ones appends their shape last (`/kids`): the shape
    /// decides which form of a partition an engine can serve its reads
    /// from, so two shapes are two series, and a row of numbered keys
    /// keeps the class it had before the shape was a parameter. A row of
    /// values of another length (`/v1024`) or another compressibility
    /// (`/c0`, the fraction as given) is a series of its own the same way, and the
    /// suite's own values add nothing.
    pub fn class(&self) -> String {
        self.shape_of(self.machine.class())
    }

    /// The class without the bound: the rows of one machine and one shape
    /// of keys and values under several bounds, which the figure of a
    /// bounded read against the store's ratio to its bound reads together
    /// (`figures::render_ratios`).
    pub fn class_unbounded(&self) -> String {
        let mut m = self.machine.clone();
        m.mem_limit_bytes = None;
        self.shape_of(m.class())
    }

    fn shape_of(&self, machine: String) -> String {
        let mut class = machine;
        // Every shape but the numbered keys is a series of its own, named
        // by its suffix; a shape added to the enum does not compile here
        // until it is classed.
        match self.keys {
            KeyShape::Numbered => {}
            k @ (KeyShape::Ids | KeyShape::Long) => class = format!("{class}/k{}", k.name()),
        }
        if !is_default_value_size(&self.value_size) {
            class = format!("{class}/v{}", self.value_size);
        }
        if !is_default_compress(&self.compress) {
            // As given: a fraction rounded to hundredths would put two
            // compressibilities in one series.
            class = format!("{class}/c{}", self.compress);
        }
        class
    }

    /// Whether the row is of the suite's own shape: numbered keys and
    /// values of its length and compressibility, the series the
    /// documents' figures are of.
    pub fn suite_shape(&self) -> bool {
        self.keys.is_numbered()
            && is_default_value_size(&self.value_size)
            && is_default_compress(&self.compress)
    }
}

impl MachineInfo {
    /// The class of the machine as read (`Row::class`), computed here so
    /// that a resumed run holds the host it is on to the one its ledger
    /// names before it measures anything.
    pub fn class(&self) -> String {
        let m = self;
        let cpu = slug(&m.cpu_model);
        let mem_gb = (m.mem_total_kb as f64 / 1048576.0).log2().round().exp2() as u64;
        let class = format!("{}/{cpu}/{}c/{mem_gb}g/{}", m.arch, m.cpus, m.virtualised);
        match m.mem_limit_bytes {
            Some(b) => format!("{class}/b{}m", b >> 20),
            None => class,
        }
    }

    /// Whether a sync of the run's stores had the device flush its cache, by
    /// the options of their mount; none where the row lists none, as one from
    /// before rows said the mount does, and one of a machine off Linux.
    pub fn sync_flushes(&self) -> Option<bool> {
        let (_, options) = self.filesystem.as_deref()?.split_once(' ')?;
        let bare = |o| ["nobarrier", "barrier=0"].contains(&o);
        Some(!options.split(',').any(bare))
    }
}

/// Lowercase, alphanumerics and dots kept, runs of anything else collapsed
/// to one hyphen, trimmed. `Intel(R) Xeon(R) Processor @ 2.80GHz` becomes
/// `intel-r-xeon-r-processor-2.80ghz`.
fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut dash = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || c == '.' {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

/// Now, as `YYYYMMDDThhmmssZ`, from the system clock and nothing else.
pub fn utc_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, mo, d) = civil_from_days((secs / 86_400) as i64);
    let rem = secs % 86_400;
    format!(
        "{y:04}{mo:02}{d:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to (year, month, day). Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(civil_from_days(20_702), (2026, 9, 6));
    }

    #[test]
    fn slugs() {
        assert_eq!(
            slug("Intel(R) Xeon(R) Processor @ 2.80GHz"),
            "intel-r-xeon-r-processor-2.80ghz"
        );
        assert_eq!(slug("Apple M2"), "apple-m2");
    }

    fn bare() -> Row {
        Row {
            utc: "20260906T000000Z".into(),
            sha: "0123456789abcdef".into(),
            rustc: "rustc 1.90".into(),
            scale: Scale::Quick,
            machine: MachineInfo {
                arch: "x86_64".into(),
                cpu_model: "Intel(R) Xeon(R) Processor @ 2.80GHz".into(),
                cpus: 4,
                mem_total_kb: 16_461_000,
                page_size: 4096,
                cache_line: 64,
                cache_line_detected: true,
                l1d: 32768,
                l2: 1_048_576,
                l3: 34_603_008,
                kernel: "6.18".into(),
                governor: "unknown".into(),
                thp: "always [madvise] never".into(),
                smt_on: false,
                pmu_available: false,
                aslr_disabled: false,
                virtualised: "firecracker".into(),
                mem_limit_bytes: None,
                read_ahead_kb: Some(128),
                rotational: Some(true),
                write_cache: Some("write back".into()),
                device: Some("vda".into()),
                filesystem: Some("ext4 rw,relatime".into()),
            },
            killed: vec![],
            memory_killed: vec![],
            cold_refused: vec![],
            cut: vec![],
            pass_limit_secs: None,
            min_pass_secs: None,
            resumptions: vec![],
            keys: KeyShape::Numbered,
            value_size: crate::run::VALUE_SIZE,
            compress: crate::run::COMPRESS,
            build: "rustflags: -Ctarget-cpu=x86-64-v3".into(),
            left_out: Vec::new(),
            opened: Vec::new(),
            asked: None,
            commits: Default::default(),
            fresh_process: None,
            rocksdb_keeps: false,
            measurements: vec![Measurement {
                workload: "read".into(),
                arm: "supdb".into(),
                guarantee: Guarantee::Durable,
                size: Some(10_000),
                quantity: "reads_per_s".into(),
                unit: "reads/s".into(),
                samples: vec![1.0, 2.0, 3.0],
            }],
        }
    }

    #[test]
    fn a_row_round_trips() {
        let row = bare();
        let dir = std::env::temp_dir().join(format!("supdb-bench-row-{}", std::process::id()));
        let path = row.write(&dir).unwrap();
        assert!(path.ends_with("quick/20260906T000000Z-0123456.json"));
        let back = Row::read(&path).unwrap();
        assert_eq!(back.measurements[0].samples, vec![1.0, 2.0, 3.0]);
        assert_eq!(
            back.class(),
            "x86_64/intel-r-xeon-r-processor-2.80ghz/4c/16g/firecracker"
        );
        assert_eq!(back.machine.read_ahead_kb, Some(128));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A row's file holds a line a measurement, whatever its samples, and a
    /// line a field, and reads back as the row; one written with a line a
    /// sample, as rows before were, reads back as the same.
    #[test]
    fn a_rows_file_holds_a_line_a_measurement() {
        let mut row = bare();
        let mut next = row.measurements[0].clone();
        next.quantity = "a \"quoted\", [listed] {name}".into();
        next.samples = (0..40).map(|i| f64::from(i) / 7.0).collect();
        row.measurements.push(next);
        row.left_out = vec![("lmdb".into(), "why\nnot".into())];
        let dir = std::env::temp_dir().join(format!("supdb-bench-lines-{}", std::process::id()));
        for measured in [2, 0] {
            row.measurements.truncate(measured);
            let path = row.write(&dir).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches(',')).collect();
            for m in &row.measurements {
                let line = serde_json::to_string(m).unwrap();
                assert_eq!(lines.iter().filter(|l| **l == line).count(), 1, "{text}");
            }
            let whole = serde_json::to_value(&row).unwrap();
            // The object's two lines, a line a field, and of the two lists
            // one an entry and one for the end of each that holds any.
            let entries = measured + usize::from(measured > 0) + 2;
            assert_eq!(lines.len(), 2 + whole.as_object().unwrap().len() + entries);
            assert!(text.ends_with("\n}\n") && !text.contains("\n "), "{text}");
            let same = || serde_json::to_value(Row::read(&path).unwrap()).unwrap() == whole;
            assert!(same(), "{text}");
            let before = serde_json::to_string_pretty(&row).unwrap();
            assert!(before.lines().count() > lines.len());
            std::fs::write(&path, before).unwrap();
            assert!(same(), "the form with a line a sample");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A banked row's mixes are read under the names they have today, every
    /// other cell under its own, and a row of today's as it was written.
    #[test]
    fn a_banked_rows_mixes_are_read_under_todays_names() {
        for (banked, today) in [
            ("ycsb-A", "mix100-A"),
            ("ycsb-F", "mix100-F"),
            ("ycsbs-C", "mix100s-C"),
            ("ycsb1-A", "ycsb1-A"),
            ("mix100-A", "mix100-A"),
            ("threads-A", "threads-A"),
            ("ycsb-A-uniform", "ycsb-A-uniform"),
            ("read", "read"),
        ] {
            let got = mix_today(banked).unwrap_or_else(|| banked.to_string());
            assert_eq!(got, today);
        }
        // A row of the old names, written here: which rows stand in the
        // directory moves as `main` measures them.
        let mut old = bare();
        let cells = [
            ("ycsb-A", "ops_per_s"),
            ("ycsbs-A", "ops_per_s"),
            ("read", "ops_per_s"),
            ("scan-lag", "entries_per_s_lag0pct"),
            ("scan-lag", "entries_per_s_lag1pct"),
        ];
        let like = old.measurements[0].clone();
        old.measurements = cells
            .map(|(workload, quantity)| Measurement {
                workload: workload.into(),
                quantity: quantity.into(),
                ..like.clone()
            })
            .to_vec();
        let dir = std::env::temp_dir().join(format!("supdb-bench-names-{}", std::process::id()));
        let path = old.write(&dir).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"ycsbs-A\"") && text.contains("_lag0pct"));
        let row = Row::read(&path).unwrap();
        let _ = std::fs::remove_dir_all(dir);
        let has = |w: &str| row.measurements.iter().any(|m| m.workload == w);
        assert!(has("mix100-A") && has("mix100s-A") && has("read"));
        assert!(!row
            .measurements
            .iter()
            .any(|m| m.workload.starts_with("ycsb")));
        let lag = |q: &str| {
            let mut points = row.measurements.iter().filter(|m| m.workload == "scan-lag");
            points.any(|m| m.quantity == q)
        };
        assert!(lag("entries_per_s_upd0pct") && !lag("entries_per_s_lag0pct"));
        assert!(lag("entries_per_s_lag1pct") && !lag("entries_per_s_upd1pct"));
    }

    /// The keys' shape is a class of its own, after the bound: a row of
    /// ids is no history for a row of numbered keys on the same machine
    /// under the same bound, and the other way. A row of numbered keys
    /// says nothing of its keys, in its class or in its file, so every row
    /// from before the shape was a parameter reads as it did.
    #[test]
    fn a_key_shape_is_its_own_class() {
        let mut row = Row::read(&first_banked_row()).unwrap();
        assert_eq!(row.keys, KeyShape::Numbered, "a row from before the field");
        assert_eq!(
            row.value_size,
            crate::run::VALUE_SIZE,
            "a row from before the field"
        );
        assert_eq!(
            row.compress,
            crate::run::COMPRESS,
            "a row from before the field"
        );
        assert!(row.suite_shape());
        let base = row.class();
        assert_eq!(base, row.machine.class());
        let text = serde_json::to_string(&row).unwrap();
        assert!(!text.contains("\"keys\""), "{text}");
        row.keys = KeyShape::Ids;
        assert_eq!(row.class(), format!("{base}/kids"));
        let text = serde_json::to_string(&row).unwrap();
        assert!(text.contains("\"keys\":\"Ids\""), "{text}");
        let back: Row = serde_json::from_str(&text).unwrap();
        assert_eq!(back.keys, KeyShape::Ids);
        assert_eq!(back.class(), row.class());
        // After the bound, which is the machine's.
        row.machine.mem_limit_bytes = Some(1536 << 20);
        assert_eq!(row.class(), format!("{base}/b1536m/kids"));
        row.keys = KeyShape::Numbered;
        assert_eq!(row.class(), format!("{base}/b1536m"));
        // A value's length and compressibility, after the keys, and only
        // where they are not the suite's.
        row.keys = KeyShape::Ids;
        row.value_size = 1024;
        assert_eq!(row.class(), format!("{base}/b1536m/kids/v1024"));
        row.compress = 0.0;
        assert_eq!(row.class(), format!("{base}/b1536m/kids/v1024/c0"));
        assert!(!row.suite_shape());
        let text = serde_json::to_string(&row).unwrap();
        let back: Row = serde_json::from_str(&text).unwrap();
        assert_eq!((back.value_size, back.compress), (1024, 0.0));
        row.keys = KeyShape::Numbered;
        row.value_size = crate::run::VALUE_SIZE;
        assert_eq!(row.class(), format!("{base}/b1536m/c0"));
        row.compress = 0.333;
        assert_eq!(row.class(), format!("{base}/b1536m/c0.333"));
        row.compress = 0.334;
        assert_eq!(row.class(), format!("{base}/b1536m/c0.334"));
        // Every shape of the enum, numbered or not: a shape the match below
        // does not name does not compile, and every one but the numbered
        // keys is a class of its own, never the numbered series'.
        row.compress = crate::run::COMPRESS;
        for k in [KeyShape::Numbered, KeyShape::Ids, KeyShape::Long] {
            row.keys = k;
            let want = match k {
                KeyShape::Numbered => format!("{base}/b1536m"),
                KeyShape::Ids => format!("{base}/b1536m/kids"),
                KeyShape::Long => format!("{base}/b1536m/klong"),
            };
            assert_eq!(row.class(), want, "{k:?}");
        }
    }

    /// A row from before the build was recorded reads with none and writes
    /// none, so its bytes stand as they were written; a row with one keeps
    /// it through a write and a read.
    #[test]
    fn a_rows_build_is_absent_before_the_field_and_kept_after() {
        let mut row = Row::read(&first_banked_row()).unwrap();
        assert_eq!(row.build, "", "a row from before the field");
        assert!(!serde_json::to_string(&row).unwrap().contains("\"build\""));
        row.build = "rustflags: -Ctarget-cpu=x86-64-v3".into();
        let back: Row = serde_json::from_str(&serde_json::to_string(&row).unwrap()).unwrap();
        assert_eq!(back.build, row.build);
    }

    /// A mount that lists its options says what a sync there does; a row that
    /// names a filesystem and no option, and one that names none, do not.
    #[test]
    fn what_a_sync_did_is_read_off_the_mount() {
        let mut machine = Row::read(&first_banked_row()).unwrap().machine;
        for (mount, flushes) in [
            (Some("ext4 rw,relatime,discard"), Some(true)),
            (Some("ext4 rw,nobarrier,discard"), Some(false)),
            (Some("ext4 rw,relatime,barrier=0"), Some(false)),
            (Some("ext4 rw,barrier=1"), Some(true)),
            (Some("apfs"), None),
            (None, None),
        ] {
            machine.filesystem = mount.map(str::to_string);
            assert_eq!(machine.sync_flushes(), flushes, "{mount:?}");
        }
    }

    /// What a commit holds and what filesystem it was made on are read off
    /// a row from before the fields as what it was run with and as nothing
    /// known, leave its bytes as they were, and are kept by a row that has
    /// them.
    #[test]
    fn a_rows_commits_and_filesystem_are_kept_and_an_older_rows_are_what_it_ran() {
        let mut row = Row::read(&first_banked_row()).unwrap();
        let of = |c: Commits| (c.load, c.mix, c.ycsb);
        assert_eq!(of(row.commits), (1_000, 100, 1));
        assert_eq!(row.machine.filesystem, None);
        assert_eq!((row.fresh_process, row.own_process()), (None, false));
        let mut bounded = row.clone();
        bounded.machine.mem_limit_bytes = Some(1 << 30);
        assert!(bounded.own_process());
        bounded.fresh_process = Some(false);
        assert!(!bounded.own_process());
        let text = serde_json::to_string(&row).unwrap();
        for field in ["commits\"", "filesystem", "fresh_process"] {
            assert!(!text.contains(field), "{field}");
        }
        let class = row.class();
        row.commits.mix = 1;
        row.machine.filesystem = Some("ext4 rw,relatime".into());
        let back: Row = serde_json::from_str(&serde_json::to_string(&row).unwrap()).unwrap();
        assert_eq!(of(back.commits), (1_000, 1, 1));
        assert_eq!(back.machine.filesystem, row.machine.filesystem);
        assert_eq!(back.class(), class);
    }

    /// A bound is a class of its own, in exact mebibytes, and two bounds
    /// are two classes; without one the class is the unbounded string.
    #[test]
    fn a_bound_is_its_own_class() {
        let mut row = Row::read(&first_banked_row()).unwrap();
        let base = row.class();
        // Unbounded, the class ends at the virtualisation field.
        assert_eq!(
            base.rsplit('/').next().unwrap(),
            row.machine.virtualised,
            "{base}"
        );
        row.machine.mem_limit_bytes = Some(1536 << 20);
        let b1536 = row.class();
        assert_eq!(b1536, format!("{base}/b1536m"));
        row.machine.mem_limit_bytes = Some(2048 << 20);
        let b2048 = row.class();
        assert_eq!(b2048, format!("{base}/b2048m"));
        assert_ne!(b1536, b2048);
        // The JSON of a bounded row carries the bound; an unbounded row's
        // carries no field for it, as the rows before the field had none.
        let text = serde_json::to_string(&row).unwrap();
        assert!(text.contains("\"mem_limit_bytes\":2147483648"), "{text}");
        row.machine.mem_limit_bytes = None;
        let text = serde_json::to_string(&row).unwrap();
        assert!(!text.contains("mem_limit_bytes"), "{text}");
    }

    fn runs_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("runs")
    }

    fn banked_rows() -> Vec<PathBuf> {
        let mut v = Vec::new();
        for scale in ["quick", "full", "ooc"] {
            let Ok(rd) = std::fs::read_dir(runs_dir().join(scale)) else {
                continue;
            };
            for e in rd.flatten() {
                if e.path().extension().and_then(|s| s.to_str()) == Some("json") {
                    v.push(e.path());
                }
            }
        }
        v.sort();
        v
    }

    fn first_banked_row() -> PathBuf {
        banked_rows()
            .into_iter()
            .find(|p| !p.to_string_lossy().contains("/ooc/"))
            .expect("a banked row under runs/")
    }

    /// Every row banked before the machine gained its bound and device
    /// fields parses with none of them, and its class is the string it
    /// was: a field added to the machine re-buckets nothing. The classes
    /// are a snapshot of the files present when the fields were added,
    /// so a later change to `class` that moves one of them is caught
    /// here, and a row banked after the snapshot is held only to parsing
    /// and, outside `runs/ooc/`, to carrying no bound.
    #[test]
    fn every_banked_row_keeps_its_class() {
        const XEON_280: &str = "x86_64/intel-r-xeon-r-processor-2.80ghz/4c/16g/hypervisor";
        const XEON_210: &str = "x86_64/intel-r-xeon-r-processor-2.10ghz/4c/16g/hypervisor";
        const XEON: &str = "x86_64/intel-r-xeon-r-processor/4c/16g/hypervisor";
        let snapshot: &[(&str, &str)] = &[
            ("full/20260927T214755Z-f87b394.json", XEON_280),
            ("full/20260927T231042Z-260c09d.json", XEON_280),
            ("full/20260928T091313Z-260c09d.json", XEON_280),
            ("full/20260928T180204Z-f19abe5.json", XEON_280),
            ("full/20260929T025048Z-5eabd8d.json", XEON_210),
            ("quick/20260907T184735Z-4f0797c.json", XEON_280),
            ("quick/20260914T045949Z-7344833.json", XEON_280),
            ("quick/20260914T052409Z-9ef908a.json", XEON_280),
            ("quick/20260914T194945Z-13ebfcd.json", XEON_280),
            ("quick/20260915T010025Z-499c9b4.json", XEON_280),
            ("quick/20260915T161912Z-5fda5d8.json", XEON_210),
            ("quick/20260915T210115Z-400512b.json", XEON_280),
            ("quick/20260916T000227Z-9e78797.json", XEON_280),
            ("quick/20260916T005118Z-94a93d3.json", XEON_210),
            ("quick/20260916T005857Z-d6b1e4d.json", XEON_280),
            ("quick/20260916T022124Z-7a9391b.json", XEON_280),
            ("quick/20260916T033905Z-c6af669.json", XEON_280),
            ("quick/20260916T034414Z-c6af669.json", XEON_210),
            ("quick/20260916T102539Z-6b75f98.json", XEON_280),
            ("quick/20260916T112531Z-86940c3.json", XEON_280),
            ("quick/20260916T113005Z-9d09fd7.json", XEON_280),
            ("quick/20260916T131311Z-cb21c7e.json", XEON_280),
            ("quick/20260916T133021Z-d0a8440.json", XEON_280),
            ("quick/20260916T134450Z-33b864e.json", XEON_280),
            ("quick/20260916T140750Z-9b4bae8.json", XEON_280),
            ("quick/20260916T143244Z-1521f41.json", XEON_280),
            ("quick/20260916T150101Z-628ecb6.json", XEON_280),
            ("quick/20260916T154615Z-3a1235a.json", XEON_280),
            ("quick/20260916T180836Z-069eecb.json", XEON_280),
            ("quick/20260916T193913Z-820e03e.json", XEON_280),
            ("quick/20260916T212033Z-1583179.json", XEON_280),
            ("quick/20260916T232510Z-e2f4a83.json", XEON_280),
            ("quick/20260917T094308Z-47e0f2b.json", XEON_210),
            ("quick/20260923T084105Z-91870c8.json", XEON_280),
            ("quick/20260927T213848Z-f87b394.json", XEON_280),
            ("quick/20260927T230050Z-260c09d.json", XEON_280),
            ("quick/20260928T175054Z-f19abe5.json", XEON_280),
            ("quick/20261004T071938Z-b247414.json", XEON_280),
            ("quick/20261005T002546Z-7476b89.json", XEON_210),
            ("quick/20261005T021448Z-0cac4db.json", XEON_210),
            ("quick/20261005T030257Z-a466e59.json", XEON_210),
            ("quick/20261011T212304Z-db6fe5c.json", XEON),
            ("quick/20261012T085748Z-3c42fff.json", XEON),
            ("quick/20261012T112705Z-0968643.json", XEON),
            ("quick/20261012T165604Z-81a21d7.json", XEON),
            ("quick/20261012T183615Z-a0e1122.json", XEON),
            ("quick/20261013T000540Z-f63607a.json", XEON),
            ("quick/20261013T004708Z-570ce26.json", XEON),
            ("quick/20261013T051945Z-8cbe619.json", XEON),
            ("quick/20261013T103938Z-2b893ff.json", XEON),
            ("quick/20261013T123455Z-4cff9e9.json", XEON),
            ("quick/20261013T130539Z-503c1cf.json", XEON),
        ];
        let rows = banked_rows();
        assert!(!rows.is_empty(), "no rows under {}", runs_dir().display());
        let mut seen = 0;
        for path in &rows {
            let row = Row::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let rel = path
                .strip_prefix(runs_dir())
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if row.scale != Scale::Ooc {
                assert_eq!(row.machine.mem_limit_bytes, None, "{rel}");
                assert_eq!(
                    row.machine.class().rsplit('/').next().unwrap(),
                    row.machine.virtualised,
                    "{rel}: {}",
                    row.class()
                );
            }
            // The keys' shape is the class's last part and nothing else of
            // it: a row of numbered keys has the machine's class whole.
            match row.keys {
                KeyShape::Numbered => assert_eq!(row.class(), row.machine.class(), "{rel}"),
                k => assert_eq!(
                    row.class(),
                    format!("{}/k{}", row.machine.class(), k.name()),
                    "{rel}"
                ),
            }
            if let Some((_, class)) = snapshot.iter().find(|(f, _)| *f == rel) {
                assert_eq!(row.class(), *class, "{rel}");
                assert_eq!(row.machine.read_ahead_kb, None, "{rel}");
                assert_eq!(row.machine.rotational, None, "{rel}");
                assert_eq!(row.machine.write_cache, None, "{rel}");
                seen += 1;
            }
        }
        assert_eq!(
            seen,
            snapshot.len(),
            "a snapshotted row is missing from runs/"
        );
    }

    /// A workload short of its reps, or that an arm lacks and another beside it
    /// holds, is said of the arm, but one it cannot run or the row says why.
    #[test]
    fn a_workload_an_arm_is_short_of_is_said() {
        let of = |arm: &str, workload: &str, quantity: &str, size, n| Measurement {
            workload: workload.into(),
            arm: arm.into(),
            guarantee: Guarantee::Durable,
            size: Some(size),
            quantity: quantity.into(),
            unit: "ops/s".into(),
            samples: vec![1.0; n],
        };
        let mut row = bare();
        row.asked = Some(Asked {
            bottom: 10_000,
            top: 30_000,
            reps: 2,
        });
        // Every arm loads at both, and holds the rest as `more` says.
        let mut short = |more: &[(&str, &str, &str, u64, usize)]| {
            row.measurements.clear();
            for arm in ["faster", "lmdb", "rocksdb-plain", "supdb", "supdb-v0"] {
                let loads = [10_000, 30_000].map(|z| of(arm, "load", "ops_per_s", z, 2));
                row.measurements.extend(loads);
            }
            let more = more.iter().map(|(a, w, q, z, n)| of(a, w, q, *z, *n));
            row.measurements.extend(more);
            row.falls_short()
        };
        assert_eq!(short(&[]), Vec::<String>::new());
        // Of its own, one rep of two, and none at another rung.
        let said = short(&[("supdb-v0", "read", "ops_1t", 10_000, 1)]);
        assert!(said[0].ends_with("1 of the 2 reps asked for of read of supdb-v0"));
        assert!(said[1].ends_with("0 of the 2 reps asked for of read of supdb-v0"));
        // Another arm's, by every arm that can run it, and a pass on threads
        // is told from the one on one.
        let mut lack = |w, q| -> Vec<String> {
            let said = short(&[10_000, 30_000].map(|z| ("supdb", w, q, z, 2)));
            let first = said
                .first()
                .map_or("", |s| s.strip_prefix("10000 keys: ").unwrap());
            let each = first.split(", ").filter(|s| !s.is_empty());
            each.map(|s| s.replace("0 of the 2 reps asked for of ", ""))
                .collect()
        };
        let of_arms = |w: &str, arms: &[&str]| -> Vec<String> {
            arms.iter().map(|a| format!("{w} of {a}")).collect()
        };
        let three = ["faster", "lmdb", "rocksdb-plain"];
        assert_eq!(lack("read", "ops_1t"), of_arms("read", &three));
        assert_eq!(lack("read", "ops_16t"), of_arms("read on threads", &three));
        assert_eq!(
            lack("scan", "ops_2t"),
            of_arms("scan on threads", &["lmdb"])
        );
        for w in ["scan", "scan-mixed", "mix100-E", "mix100s-E", "ycsb1-E"] {
            assert_eq!(lack(w, "ops"), of_arms(w, &["lmdb"]));
        }
        for w in ["recover-shuffled", "multi", "heldout-append"] {
            assert_eq!(lack(w, "ops"), of_arms(w, &["lmdb", "rocksdb-plain"]));
        }
        for w in ["threads-A", "snapshot-hold", "bound-start"] {
            assert_eq!(lack(w, "ops"), Vec::<String>::new(), "{w}");
        }
        // An arm's own of these may be short, and another arm's workload is
        // asked for at the rungs that arm holds it at.
        for w in ["snapshot-hold", "bound-start"] {
            let own = short(&[("lmdb", w, "ops", 10_000, 1)]);
            assert_eq!(own, Vec::<String>::new(), "{w}");
        }
        let one = short(&[("supdb-v0", "read-absent", "ops", 10_000, 2)]);
        assert!(
            one[0].starts_with("10000 keys: 0 of the 2 reps asked for of read-absent of faster,")
        );
        assert_eq!(
            one[1..],
            ["30000 keys: 0 of the 2 reps asked for of read-absent of supdb-v0"]
        );
    }

    /// A memory pass killed and a cold read refused are said by the row, of
    /// that arm at that size alone.
    #[test]
    fn a_workload_the_row_says_why_it_lacks_is_not_short() {
        let mut row = bare();
        row.measurements.clear();
        row.asked = Some(Asked {
            bottom: 10_000,
            top: 10_000,
            reps: 1,
        });
        for (arm, workload) in [
            ("lmdb", "load"),
            ("supdb", "load"),
            ("supdb", "memory"),
            ("supdb", "read-cold"),
        ] {
            row.measurements.push(Measurement {
                workload: workload.into(),
                arm: arm.into(),
                guarantee: Guarantee::Durable,
                size: Some(10_000),
                quantity: "ops".into(),
                unit: "ops".into(),
                samples: vec![1.0],
            });
        }
        let of = |workloads: &[&str]| -> Vec<String> {
            let each = |w: &&str| format!("0 of the 1 reps asked for of {w} of lmdb");
            let each: Vec<String> = workloads.iter().map(each).collect();
            vec![format!("10000 keys: {}", each.join(", "))]
        };
        assert_eq!(row.falls_short(), of(&["memory", "read-cold"]));
        for (arm, size) in [("supdb", 10_000), ("lmdb", 30_000), ("lmdb", 10_000)] {
            row.memory_killed = vec![Kill {
                arm: arm.into(),
                size,
                rep: 1,
                after_phase: None,
                rss_bytes: None,
                cache_bytes: None,
                shared_bytes: None,
                utc: String::new(),
                retaken: false,
                memory: true,
            }];
            row.cold_refused = Vec::new();
            let its = (arm, size) == ("lmdb", 10_000);
            let left: &[&str] = if its {
                &["read-cold"]
            } else {
                &["memory", "read-cold"]
            };
            assert_eq!(row.falls_short(), of(left), "{arm} {size}");
            row.memory_killed.clear();
            row.cold_refused = vec![ColdRefused {
                arm: arm.into(),
                size,
                rep: 1,
                rounds: 1,
                first_slower: 0,
                first_cold_ns: 0.0,
                first_unchurned_ns: 0.0,
                slower: 0,
                cold_ns: 0.0,
                unchurned_ns: 0.0,
                words: String::new(),
            }];
            let left: &[&str] = if its {
                &["memory"]
            } else {
                &["memory", "read-cold"]
            };
            assert_eq!(row.falls_short(), of(left), "{arm} {size}");
        }
    }

    /// A row says where it holds less than its run was asked for: a rung with
    /// nothing, one of floors alone, and one short of its reps.
    #[test]
    fn a_row_short_of_what_was_asked_says_where() {
        let mut row = bare();
        assert_eq!(row.falls_short(), Vec::<String>::new(), "asked nothing");
        row.asked = Some(Asked {
            bottom: 30_000,
            top: 300_000,
            reps: 2,
        });
        let of = |arm: &str, size, n| Measurement {
            workload: "read".into(),
            arm: arm.into(),
            guarantee: Guarantee::Durable,
            size: Some(size),
            quantity: "reads_per_s".into(),
            unit: "ops/s".into(),
            samples: vec![1.0; n],
        };
        row.measurements = vec![
            of("supdb", 10_000, 1),
            of("supdb", 30_000, 2),
            of("supdb", 100_000, 1),
            of("floor", 300_000, 2),
        ];
        let short = [
            "100000 keys: 1 of the 2 reps asked for of supdb",
            "300000 keys: 0 of the 2 reps asked for",
        ];
        assert_eq!(row.falls_short(), short);
        // Another arm with every rep does not say it for one with fewer, nor
        // for one with none there, and a kill says it instead.
        for size in [30_000, 100_000, 300_000] {
            row.measurements.push(of("lmdb", size, 2));
        }
        // An arm's cell of fewer samples is no rep it did not run.
        row.measurements.push(of("lmdb", 30_000, 1));
        let short = [
            "100000 keys: 1 of the 2 reps asked for of supdb",
            "300000 keys: 0 of the 2 reps asked for of supdb",
        ];
        assert_eq!(row.falls_short(), short);
        row.killed.push(Kill {
            arm: "supdb".into(),
            size: 300_000,
            rep: 1,
            after_phase: None,
            rss_bytes: None,
            cache_bytes: None,
            shared_bytes: None,
            utc: "u".into(),
            retaken: false,
            memory: false,
        });
        assert_eq!(row.falls_short(), short[..1]);
        // One in a rep taken again is no reason the arm has fewer.
        row.killed[0].retaken = true;
        assert_eq!(row.falls_short(), short);
    }
}
