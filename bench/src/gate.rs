//! The gate: is this row worse than its own history?
//!
//! For each (class, workload, arm, size, quantity), take the last `WINDOW`
//! rows at the same scale in `runs/` for that class. The new row regresses
//! if its CI lies entirely on the worse side of every one of those rows'
//! CIs. A row better than every prior CI is flagged, not failed: it is
//! either a win or a broken measurement, and a person should know which.
//! Fewer than `MIN_HISTORY` prior rows: no band, and the gate says so.
//!
//! One thing stands between that rule and a verdict: the machine. A row
//! is compared to rows of its class, and the class is the CPU model, the
//! core count, the memory and virtualisation -- which does not pin the
//! host a guest lands on. So every row measures the machine with no
//! engine in the way, in the floors, and the floors are this gate's
//! control: when a floor is below every row in the window, the quantities
//! that depend on the machine get no verdict rather than a regression,
//! and the ones that do not -- the byte ratios, which are arithmetic on
//! what was stored -- are judged as always. A quick row here failed with
//! 121 of 1,106 quantities regressed while LMDB's own scan, code no
//! engine change can touch, ran a third of its window: that row cost a
//! day to read and the reading is what this control is.
//!
//! That is the whole rule. The window is the only parameter and it is
//! stated once, in DESIGN.md; this is the code for it. A row that carries
//! a kill (`Row::killed`) is not the series' whatever its cells read: its
//! roster did not fit its bound, so the gate names every kill and fails.
//! A cold cell the premise refused (`Row::cold_refused`) is named; one
//! refused in every rep of an arm's rung fails the row (`every_rep_refused`).

use crate::row::{ColdRefused, Kill, Row};
use crate::stats::{Samples, CI_CONF, CI_RESAMPLES};
use std::collections::HashMap;
use std::io;
use std::path::Path;

pub const WINDOW: usize = 10;
pub const MIN_HISTORY: usize = 3;

/// Which way is worse. Every quantity a workload records is named here;
/// one that is not is an error, never a guess. The threaded read and scan
/// quantities are named by their suffix (`run::threads_of`), one per count
/// in `run::thread_counts`, and `every_threaded_quantity_is_named` holds
/// every count a machine of up to sixty-four cores runs -- before a run
/// has paid for a measurement the gate would refuse. A bounded row's
/// counts per operation (`run::count_of`) are named the same way, by
/// their base under a thread or lag suffix, and every one is a cost.
pub fn higher_is_better(quantity: &str) -> Option<bool> {
    Some(match quantity {
        "ops_per_s" | "reads_per_s" | "entries_per_s" | "bytes_per_s" | "pages_per_s" => true,
        q if crate::run::threads_of(q).is_some() => true,
        q if crate::run::count_of(q).is_some() => false,
        "entries_per_s_lag0pct" | "entries_per_s_lag1pct" => true,
        "entries_per_s_lag10pct" | "entries_per_s_lag100pct" => true,
        "updates_per_s_lag1pct" | "updates_per_s_lag10pct" | "updates_per_s_lag100pct" => true,
        "p50_us" | "p99_us" | "device_bytes_per_byte" | "bytes_on_disk_per_byte" => false,
        "handed_bytes_per_byte" | "fs_bytes_per_byte" => false,
        // The recovery workloads': the open of a crashed store, and the
        // first read through it.
        // And a buffered arm's batches that went with its process.
        "open_ms" | "first_read_us" | "unrecovered_batches" => false,
        // The recovered store's cold opens (`run::cold_open`): their time,
        // their device reads and the first read after each, with the check
        // and without.
        "cold_open_ms" | "cold_open_read_bytes" | "cold_open_first_read_us" => false,
        "cold_open_noverify_ms" | "cold_open_noverify_read_bytes" => false,
        "cold_open_noverify_first_read_us" => false,
        "cold_open_firstread_ms" | "cold_open_firstread_read_bytes" => false,
        "cold_open_firstread_first_read_us" => false,
        // What a supdb recovery replayed, and the threshold its live table
        // is held to (`is_record`): named, and judged by nobody.
        "replayed_log_bytes" | "replayed_table_bytes" | "seal_threshold_bytes" => false,
        // The audit's (`is_audit`): named, and judged by nobody.
        "group_bytes" | "process_bytes" => false,
        "room_above_bytes" => true,
        _ => return None,
    })
}

/// The workloads that measure the machine rather than an engine: the
/// device's sync rate, the mapped sequential read, the random-access
/// chase, the price of a fresh page, and under a bound the device's
/// random read, cold and then again over the same offsets. Named here,
/// never guessed, so a floor added in `run` is added here or it is not a
/// control.
pub fn is_floor(workload: &str) -> bool {
    matches!(
        workload,
        "wal-floor" | "scan-floor" | "mem-floor" | "page-floor" | "seek-floor" | "seek-floor-again"
    )
}

/// The workloads a row carries as a record and not a measurement: what each
/// bounded pass's group and process held at the pass's start
/// (`run::AUDIT_WORKLOAD`). The gate judges none of them -- a pass that
/// began with more than its own process charged to its bound is the run's
/// to report (`run::audit_note`), not a regression of anything -- and the
/// figures draw none.
pub fn is_audit(workload: &str) -> bool {
    workload == crate::run::AUDIT_WORKLOAD
}

/// The quantities a row carries as a record of what a measured cell met and
/// not a measurement of it: what a recovery's open replayed of the log and
/// the live table, which turn on where the kill landed against the seals,
/// and the threshold the live table was held to, which is the seal
/// policy's arithmetic on the store's size. What they cost is the open's
/// time, judged as `open_ms`; judged themselves, a kill that landed a
/// commit later fails a row that changed nothing. The gate judges none
/// of them; the row shows them beside the open they explain.
pub fn is_record(quantity: &str) -> bool {
    matches!(
        quantity,
        "replayed_log_bytes" | "replayed_table_bytes" | "seal_threshold_bytes"
    )
}

/// Whether the gate judges `m`: neither an audit's nor a record.
fn judged(m: &crate::row::Measurement) -> bool {
    !is_audit(&m.workload) && !is_record(&m.quantity)
}

/// The floors a bounded row carries for the device's random read, which
/// are judged on both sides: a seek that is slower than the window is a
/// device that moved, and one faster than every prior row is the host's
/// cache of reads answering what the device should, which flatters every
/// out-of-core cell under it. The other four floors stay one-sided,
/// since a page that costs less or a chase that runs faster is a host
/// that got better and takes the engine's cells with it.
pub fn is_seek_floor(workload: &str) -> bool {
    matches!(workload, "seek-floor" | "seek-floor-again")
}

/// The arms an engine change cannot touch: the comparators a user would
/// otherwise pick. They are measured in the same process as the arms,
/// interleaved within a rep, over the same data -- so a comparator below
/// its window is this row's own statement that the machine moved, exact
/// and needing no statistic. Named, never inferred from the name, and
/// `every_arm_is_named_as_engine_or_comparator` fails if an arm is added
/// to `engines::ARMS` or `engines::OOC_ARMS` without a side.
pub fn is_comparator(arm: &str) -> bool {
    matches!(
        arm,
        "lmdb"
            | "lmdb-nordahead"
            | "lmdb-nosync"
            | "lmdb3"
            | "lmdb3-nosync"
            | "lmdb3-enc"
            | "lmdb3-nosync-enc"
            | "rocksdb-tuned"
            | "rocksdb-tuned-lz4"
            | "rocksdb-tuned-enc"
            | "rocksdb-nosync"
            | "rocksdb-tuned-nosync"
            | "rocksdb-tuned-nosync-enc"
            | "faster"
    )
}

/// A cell of a row: its workload, arm, rung and quantity.
type CellKey = (String, String, Option<u64>, String);

/// Whether a cell is judged by the window's range rather than by its CIs:
/// worse only when it lies above the window's highest sample by more than
/// the window's range of samples, better the mirror. The load's
/// filesystem bytes (`fs_bytes_per_byte`, the device's bytes less those
/// the process handed the kernel) always: they are whole blocks of the
/// journal and the metadata, which move with when the journal commits, and
/// with what the page cache folded. And the device's bytes of a cell whose
/// window does not yet hold the split into the bytes handed and the
/// filesystem's in every row: once it does, those two are judged and the
/// total is the sum of what they say (`device_bytes_shown`).
fn judged_by_range(k: &CellKey, prior: &HashMap<CellKey, Vec<(f64, f64)>>) -> bool {
    match k.3.as_str() {
        "handed_bytes_per_byte" | "fs_bytes_per_byte" => true,
        "device_bytes_per_byte" => !device_bytes_shown(k, prior),
        _ => false,
    }
}

/// Whether a device-bytes cell's window holds its split in every row: as
/// many prior rows with the bytes handed as with the device's bytes.
fn device_bytes_shown(k: &CellKey, prior: &HashMap<CellKey, Vec<(f64, f64)>>) -> bool {
    let rows_of = |q: &str| {
        prior
            .get(&(k.0.clone(), k.1.clone(), k.2, q.to_string()))
            .map_or(0, Vec::len)
    };
    let device = rows_of("device_bytes_per_byte");
    device > 0
        && rows_of("handed_bytes_per_byte") == device
        && rows_of("fs_bytes_per_byte") == device
}

/// Whether a quantity moves with the machine. The byte ratios are counts
/// of what the engine wrote and stored -- they came back identical to
/// three decimals across hosts that moved every rate by half, and the
/// device's count of the load repeats between reps to a fortieth at ten
/// thousand keys and three places at three hundred thousand -- so they
/// are judged whatever the floors say. Everything else is a rate or a
/// latency, and a bounded row's counts per operation are the device's
/// and the kernel's as much as the engine's: readahead, reclaim and the
/// host's cache of reads move every one of them.
pub fn machine_dependent(quantity: &str) -> bool {
    !matches!(
        quantity,
        "device_bytes_per_byte"
            | "handed_bytes_per_byte"
            | "fs_bytes_per_byte"
            | "bytes_on_disk_per_byte"
    )
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Entirely on the worse side of every prior CI.
    Regressed,
    /// Worse than every prior CI, on a machine whose floors are too: the
    /// row cannot say whether the change or the host did it.
    NoVerdict,
    /// Entirely on the better side of every prior CI.
    Flagged,
    Within,
    /// Fewer than `MIN_HISTORY` prior rows carry this quantity.
    InsufficientHistory(usize),
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub workload: String,
    pub arm: String,
    pub size: Option<u64>,
    pub quantity: String,
    pub unit: String,
    pub verdict: Verdict,
    /// The new row's CI of the median.
    pub ci: (f64, f64),
    /// The new row's median, and the envelope of the prior rows' medians.
    /// A floor is judged on these rather than on the CIs: see `gate`.
    pub median: f64,
    pub prior_medians: Option<(f64, f64)>,
    /// The envelope of the prior CIs: (lowest lo, highest hi).
    pub prior: Option<(f64, f64)>,
    pub prior_rows: usize,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub class: String,
    pub scale: &'static str,
    /// Prior rows found for this class and scale, after the window.
    pub prior_rows: usize,
    pub findings: Vec<Finding>,
    /// The row's kills, a retaken rep's among them: any one fails it.
    pub killed: Vec<Kill>,
    /// The row's refused cold cells (`Row::cold_refused`), printed.
    pub cold_refused: Vec<ColdRefused>,
    /// The arms and rungs whose cold cell was refused in every rep, which
    /// fail the row (`every_rep_refused`).
    pub cold_refused_every_rep: Vec<(String, u64)>,
}

impl Report {
    /// Whether the row fails the gate: an engine quantity worse than its
    /// window (`regressed`), a pass the bound killed, which no cell of
    /// the row can answer for, or a cold cell refused in every rep of an
    /// arm's rung (`every_rep_refused`).
    pub fn failed(&self) -> bool {
        self.regressed() || !self.killed.is_empty() || !self.cold_refused_every_rep.is_empty()
    }

    /// A floor or a comparator below its window is the machine, never the
    /// engine, so both are reported and neither is failed on.
    pub fn regressed(&self) -> bool {
        self.findings.iter().any(|f| {
            f.verdict == Verdict::Regressed && !is_floor(&f.workload) && !is_comparator(&f.arm)
        })
    }

    /// The floors that came in below every row in the window, and the
    /// seek floors that came in on either side of it (`is_seek_floor`).
    pub fn host_out_of_band(&self) -> Vec<&Finding> {
        self.findings
            .iter()
            .filter(|f| floor_out_of_band(f))
            .collect()
    }

    /// The comparators that came in below their window: what an engine
    /// change cannot have done, so the machine did it.
    pub fn comparators_low(&self) -> Vec<&Finding> {
        self.findings
            .iter()
            .filter(|f| is_comparator(&f.arm) && f.verdict == Verdict::Regressed)
            .collect()
    }

    fn count(&self, pred: impl Fn(&Verdict) -> bool) -> usize {
        self.findings.iter().filter(|f| pred(&f.verdict)).count()
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "gate: class {} scale {} -- {} prior row{} (window {WINDOW})\n",
            self.class,
            self.scale,
            self.prior_rows,
            if self.prior_rows == 1 { "" } else { "s" },
        ));
        let floors: Vec<&Finding> = self
            .findings
            .iter()
            .filter(|f| is_floor(&f.workload))
            .collect();
        let banded = floors
            .iter()
            .filter(|f| !matches!(f.verdict, Verdict::InsufficientHistory(_)))
            .count();
        let low = self.host_out_of_band();
        if banded == 0 {
            out.push_str(&format!(
                "host: no floor in band yet ({} floor quantities); the verdict stands on the engine's alone\n",
                floors.len()
            ));
        } else if low.is_empty() {
            let above = floors
                .iter()
                .filter(|f| f.verdict == Verdict::Flagged)
                .count();
            out.push_str(&format!(
                "host: floors within the window ({banded} of {}){}\n",
                floors.len(),
                if above > 0 {
                    format!(", {above} above it -- a quantity flagged better may be the machine")
                } else {
                    String::new()
                }
            ));
        } else {
            let which: Vec<String> = low
                .iter()
                .map(|f| {
                    let (lo, hi) = f.prior_medians.unwrap_or((f64::NAN, f64::NAN));
                    format!(
                        "{} {} median {} against the window's medians [{}, {}]",
                        f.workload,
                        f.quantity,
                        fmt(f.median),
                        fmt(lo),
                        fmt(hi)
                    )
                })
                .collect();
            out.push_str(&format!(
                "host: OUT OF BAND -- {}. Every quantity that moves with the machine gets no verdict.\n",
                which.join("; ")
            ));
        }
        let comparators = self.comparators_low();
        if comparators.is_empty() {
            out.push_str("comparators: none below their window\n");
        } else {
            let mut where_: Vec<String> = comparators
                .iter()
                .map(|f| format!("{} {} {}", f.arm, f.workload, f.quantity))
                .collect();
            where_.sort();
            where_.dedup();
            let shown = where_.len().min(6);
            out.push_str(&format!(
                "comparators: {} below their window ({}{}); an arm's regression in those workloads gets no verdict\n",
                comparators.len(),
                where_[..shown].join(", "),
                if where_.len() > shown { ", ..." } else { "" }
            ));
        }
        for f in &self.findings {
            let (tag, note) = match &f.verdict {
                Verdict::Regressed => ("REGRESSED", String::new()),
                Verdict::NoVerdict => (
                    "no verdict",
                    " (worse than the window, and so are the floors)".into(),
                ),
                Verdict::Flagged => (
                    "flagged",
                    " (better than every prior row -- a win or a broken measurement)".into(),
                ),
                Verdict::Within | Verdict::InsufficientHistory(_) => continue,
            };
            let prior = f
                .prior
                .map(|(lo, hi)| format!("prior CIs span [{}, {}]", fmt(lo), fmt(hi)))
                .unwrap_or_default();
            out.push_str(&format!(
                "  {tag:<9} {:<14} {:<15} {:>9}  {:<22} [{}, {}] {}; {prior}{note}\n",
                f.workload,
                f.arm,
                f.size.map(|s| s.to_string()).unwrap_or_default(),
                f.quantity,
                fmt(f.ci.0),
                fmt(f.ci.1),
                f.unit,
            ));
        }
        let total = self.findings.len();
        let insufficient = self.count(|v| matches!(v, Verdict::InsufficientHistory(_)));
        // The engine's own, which is what a verdict is about: a floor or a
        // comparator below its window is the machine's and is reported
        // above.
        let regressed = self
            .findings
            .iter()
            .filter(|f| {
                f.verdict == Verdict::Regressed && !is_floor(&f.workload) && !is_comparator(&f.arm)
            })
            .count();
        let no_verdict = self.count(|v| *v == Verdict::NoVerdict);
        let flagged = self.count(|v| *v == Verdict::Flagged);
        if insufficient == total {
            out.push_str(&format!(
                "  no band yet: fewer than {MIN_HISTORY} prior rows for every quantity ({total} quantities)\n"
            ));
        } else if insufficient > 0 {
            out.push_str(&format!(
                "  no band yet for {insufficient} of {total} quantities (fewer than {MIN_HISTORY} prior rows)\n"
            ));
        }
        let withheld = if no_verdict > 0 {
            format!("; {no_verdict} withheld from the machine")
        } else {
            String::new()
        };
        out.push_str(&if regressed > 0 {
            format!("REGRESSED: {regressed} of {total} quantities are worse than every row in the window{withheld}\n")
        } else if no_verdict > 0 {
            format!(
                "no verdict: {no_verdict} of {total} quantities are worse than the window and so is the machine under them; nothing the engine's own ({flagged} flagged)\n"
            )
        } else {
            format!("ok: nothing worse than the window ({flagged} flagged{withheld})\n")
        });
        if !self.killed.is_empty() {
            let which: Vec<String> = self.killed.iter().map(Kill::describe).collect();
            out.push_str(&format!(
                "KILLED: {} pass{} killed under the bound ({}); the row is not the series'\n",
                self.killed.len(),
                if self.killed.len() == 1 { "" } else { "es" },
                which.join("; ")
            ));
        }
        if !self.cold_refused.is_empty() {
            let which: Vec<String> = self
                .cold_refused
                .iter()
                .map(ColdRefused::describe)
                .collect();
            out.push_str(&format!(
                "cold reads refused: {} cell{} left out, the premise failed in both attempts ({})\n",
                self.cold_refused.len(),
                if self.cold_refused.len() == 1 { "" } else { "s" },
                which.join("; ")
            ));
        }
        for (arm, size) in &self.cold_refused_every_rep {
            out.push_str(&format!(
                "COLD REFUSED IN EVERY REP: {arm} at {size} keys; the store's or the churn's, \
                 not the host's\n"
            ));
        }
        out
    }
}

/// The arms and rungs whose cold cell the premise refused in every rep the
/// row ran: a refusal and no sample of the cell. Placement is the host's
/// and an attempt's, so a refusal in some reps is the host's and is
/// printed; one in all of them is the store's, or a churn that no longer
/// reaches it, which an engine change can make as well as a host.
pub fn every_rep_refused(row: &Row) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = Vec::new();
    for r in &row.cold_refused {
        let sampled = row.measurements.iter().any(|m| {
            m.workload == crate::run::COLD_WORKLOAD
                && m.arm == r.arm
                && m.size == Some(r.size)
                && !m.samples.is_empty()
        });
        if !sampled && !out.iter().any(|(a, z)| *a == r.arm && *z == r.size) {
            out.push((r.arm.clone(), r.size));
        }
    }
    out
}

/// A floor finding that says the machine is out of band: below the
/// window for every floor, and above it as well for the seek floors,
/// whose faster side is the host's cache rather than the device.
fn floor_out_of_band(f: &Finding) -> bool {
    is_floor(&f.workload)
        && (f.verdict == Verdict::Regressed
            || (is_seek_floor(&f.workload) && f.verdict == Verdict::Flagged))
}

fn fmt(v: f64) -> String {
    if v.abs() >= 1000.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.2}")
    }
}

/// Every row under `runs/<scale>/` in the same class as `row`, except `row`
/// itself, newest last. A missing directory is zero rows, not an error: the
/// first run on a machine has no history and should say so.
pub fn history(row: &Row, runs: &Path) -> io::Result<Vec<Row>> {
    let dir = runs.join(row.scale.as_str());
    let mut rows = Vec::new();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Ok(rows);
    };
    let class = row.class();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let r = Row::read(&p)?;
        if r.class() == class && !(r.utc == row.utc && r.sha == row.sha) {
            rows.push(r);
        }
    }
    rows.sort_by(|a, b| a.utc.cmp(&b.utc));
    Ok(rows)
}

pub fn gate(row: &Row, runs: &Path) -> io::Result<Report> {
    let all = history(row, runs)?;
    let window: Vec<&Row> = all.iter().rev().take(WINDOW).collect();

    // Prior CIs and medians by key.
    type Key = CellKey;
    let mut prior: HashMap<Key, Vec<(f64, f64)>> = HashMap::new();
    let mut prior_med: HashMap<Key, Vec<f64>> = HashMap::new();
    let mut prior_samples: HashMap<Key, Vec<f64>> = HashMap::new();
    for r in &window {
        for m in r.measurements.iter().filter(|m| judged(m)) {
            let k = (
                m.workload.clone(),
                m.arm.clone(),
                m.size,
                m.quantity.clone(),
            );
            let s = Samples::new(m.samples.clone());
            prior
                .entry(k.clone())
                .or_default()
                .push(s.median_ci(CI_CONF, CI_RESAMPLES));
            prior_samples
                .entry(k.clone())
                .or_default()
                .extend(m.samples.iter().copied());
            prior_med.entry(k).or_default().push(s.median());
        }
    }

    let mut findings = Vec::with_capacity(row.measurements.len());
    for m in row.measurements.iter().filter(|m| judged(m)) {
        let Some(up) = higher_is_better(&m.quantity) else {
            return Err(io::Error::other(format!(
                "quantity {:?} has no recorded direction; add it to gate::higher_is_better",
                m.quantity
            )));
        };
        let samples = Samples::new(m.samples.clone());
        let ci = samples.median_ci(CI_CONF, CI_RESAMPLES);
        let med = samples.median();
        let k = (
            m.workload.clone(),
            m.arm.clone(),
            m.size,
            m.quantity.clone(),
        );
        let priors = prior.get(&k).map(Vec::as_slice).unwrap_or(&[]);
        let meds = prior_med.get(&k).map(Vec::as_slice).unwrap_or(&[]);
        let med_envelope = (meds.len() >= MIN_HISTORY).then(|| {
            (
                meds.iter().copied().fold(f64::INFINITY, f64::min),
                meds.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            )
        });
        let (verdict, envelope) = if priors.len() < MIN_HISTORY {
            (Verdict::InsufficientHistory(priors.len()), None)
        } else if is_floor(&m.workload) {
            // A floor is the control, and a control is judged on its
            // median against every prior median rather than on disjoint
            // CIs. The two rules answer different questions and the
            // asymmetry is deliberate: a regression claim costs a day of
            // investigation when it is wrong, so it must survive the
            // noise; a control costs a rerun, so it must survive a bad
            // machine. The CI rule proved useless here -- a floor's
            // samples range over a factor of two within one run, so its
            // CI overlaps the window even on a host where LMDB's own scan
            // ran at a third of its band.
            let (lo, hi) = med_envelope.expect("history counted above");
            let worse = if up { med < lo } else { med > hi };
            let better = if up { med > hi } else { med < lo };
            let v = if worse {
                Verdict::Regressed
            } else if better {
                Verdict::Flagged
            } else {
                Verdict::Within
            };
            (v, Some((lo, hi)))
        } else if k.3 == "device_bytes_per_byte" && device_bytes_shown(&k, &prior) {
            // Its parts are judged, each at its own resolution: the total
            // is shown and judged once, through them.
            (Verdict::Within, None)
        } else if judged_by_range(&k, &prior) {
            // The device's bytes carry the filesystem's own, which move by
            // whole blocks with when its journal commits: judged at the
            // resolution the window shows, worse only above the window's
            // top by more than its range (`judged_by_range`).
            let v = prior_samples.get(&k).map(Vec::as_slice).unwrap_or(&[]);
            let lo = v.iter().copied().fold(f64::INFINITY, f64::min);
            let hi = v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let range = hi - lo;
            let worse = if up {
                ci.1 < lo - range
            } else {
                ci.0 > hi + range
            };
            let better = if up {
                ci.0 > hi + range
            } else {
                ci.1 < lo - range
            };
            let v = if worse {
                Verdict::Regressed
            } else if better {
                Verdict::Flagged
            } else {
                Verdict::Within
            };
            (v, Some((lo, hi)))
        } else {
            let lo_min = priors.iter().map(|c| c.0).fold(f64::INFINITY, f64::min);
            let hi_max = priors.iter().map(|c| c.1).fold(f64::NEG_INFINITY, f64::max);
            // Worse than every prior CI: no overlap with any of them, on the
            // worse side. Better than every prior CI: the mirror.
            let worse = if up { ci.1 < lo_min } else { ci.0 > hi_max };
            let better = if up { ci.0 > hi_max } else { ci.1 < lo_min };
            let v = if worse {
                Verdict::Regressed
            } else if better {
                Verdict::Flagged
            } else {
                Verdict::Within
            };
            (v, Some((lo_min, hi_max)))
        };
        findings.push(Finding {
            workload: m.workload.clone(),
            arm: m.arm.clone(),
            size: m.size,
            quantity: m.quantity.clone(),
            unit: m.unit.clone(),
            verdict,
            ci,
            median: med,
            prior_medians: med_envelope,
            prior: envelope,
            prior_rows: priors.len(),
        });
    }

    // The machine's verdict, taken before the engine's, from two
    // controls the row carries. The comparators are the exact one: a
    // quantity where an arm no engine change can touch came in below its
    // own window is a quantity this machine is slower at, so an arm's
    // regression there says nothing about the arm. The floors are the
    // coarse one, for a machine slow in a way no comparator happened to
    // show. Either way the byte ratios keep their verdict: they are
    // arithmetic on what was stored.
    let shadowed: std::collections::HashSet<(String, String)> = findings
        .iter()
        .filter(|f| is_comparator(&f.arm) && f.verdict == Verdict::Regressed)
        .map(|f| (f.workload.clone(), f.quantity.clone()))
        .collect();
    let host_low = findings.iter().any(floor_out_of_band);
    for f in &mut findings {
        if f.verdict != Verdict::Regressed
            || is_floor(&f.workload)
            || is_comparator(&f.arm)
            || !machine_dependent(&f.quantity)
        {
            continue;
        }
        if host_low || shadowed.contains(&(f.workload.clone(), f.quantity.clone())) {
            f.verdict = Verdict::NoVerdict;
        }
    }

    Ok(Report {
        class: row.class(),
        scale: row.scale.as_str(),
        prior_rows: window.len(),
        findings,
        killed: row.killed.clone(),
        cold_refused: row.cold_refused.clone(),
        cold_refused_every_rep: every_rep_refused(row),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::row::{Guarantee, MachineInfo, Measurement};
    use crate::Scale;

    fn machine(cpus: usize) -> MachineInfo {
        MachineInfo {
            arch: "x86_64".into(),
            cpu_model: "Test CPU".into(),
            cpus,
            mem_total_kb: 16_000_000,
            page_size: 4096,
            cache_line: 64,
            cache_line_detected: true,
            l1d: 0,
            l2: 0,
            l3: 0,
            kernel: "k".into(),
            governor: "unknown".into(),
            thp: "never".into(),
            smt_on: false,
            pmu_available: false,
            aslr_disabled: false,
            virtualised: "none".into(),
            mem_limit_bytes: None,
            read_ahead_kb: None,
            rotational: None,
            write_cache: None,
            device: None,
        }
    }

    fn row(utc: &str, cpus: usize, reads: [f64; 5], p99: [f64; 5]) -> Row {
        let m = |q: &str, unit: &str, s: [f64; 5]| Measurement {
            workload: "read".into(),
            arm: "supdb".into(),
            guarantee: Guarantee::Durable,
            size: Some(10_000),
            quantity: q.into(),
            unit: unit.into(),
            samples: s.to_vec(),
        };
        Row {
            utc: utc.into(),
            sha: format!("sha-{utc}"),
            rustc: "r".into(),
            scale: Scale::Quick,
            machine: machine(cpus),
            killed: vec![],
            cold_refused: vec![],
            resumptions: vec![],
            keys: Default::default(),
            build: String::new(),
            left_out: Vec::new(),
            measurements: vec![m("reads_per_s", "reads/s", reads), m("p99_us", "µs", p99)],
        }
    }

    fn fixture(n_prior: usize) -> (std::path::PathBuf, Vec<Row>) {
        // One directory per call. Keying it on the prior count and the
        // second was not enough: two tests with the same count ran in the
        // same second on an arm runner, and one removed the directory the
        // other was reading rows from.
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "supdb-bench-gate-{}-{n_prior}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut priors = Vec::new();
        for i in 0..n_prior {
            let jitter = (i % 3) as f64;
            let r = row(
                &format!("20260101T{:02}0000Z", i),
                4,
                [100.0 + jitter, 101.0, 99.0 + jitter, 100.5, 100.0],
                [5.0, 5.2, 4.9 + jitter * 0.1, 5.1, 5.0],
            );
            r.write(&dir).unwrap();
            priors.push(r);
        }
        (dir, priors)
    }

    fn floor(workload: &str, quantity: &str, unit: &str, v: f64) -> Measurement {
        Measurement {
            workload: workload.into(),
            arm: crate::run::FLOOR_ARM.into(),
            guarantee: Guarantee::Buffered,
            size: None,
            quantity: quantity.into(),
            unit: unit.into(),
            samples: vec![v, v * 1.01, v * 0.99, v, v * 1.005],
        }
    }

    /// The three floors and a byte ratio on a row: what the gate's control
    /// reads, and one quantity the machine cannot move.
    fn with_control(mut r: Row, wal: f64, scan: f64, mem: f64, ratio: f64) -> Row {
        r.measurements
            .push(floor("wal-floor", "ops_per_s", "ops/s", wal));
        r.measurements
            .push(floor("scan-floor", "bytes_per_s", "B/s", scan));
        r.measurements
            .push(floor("mem-floor", "ops_per_s", "chases/s", mem));
        r.measurements.push(Measurement {
            workload: "load".into(),
            arm: "supdb".into(),
            guarantee: Guarantee::Durable,
            size: Some(10_000),
            quantity: "bytes_on_disk_per_byte".into(),
            unit: "B/B".into(),
            samples: vec![ratio; 5],
        });
        r
    }

    fn fixture_with_control(n_prior: usize) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "supdb-bench-gate-ctl-{}-{n_prior}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for i in 0..n_prior {
            let jitter = (i % 3) as f64 * 0.5;
            let r = row(
                &format!("2026010{}T000000Z", i + 1),
                4,
                [100.0 + jitter, 101.0, 99.0 + jitter, 100.5, 100.0],
                [5.0, 5.2, 4.9 + jitter * 0.1, 5.1, 5.0],
            );
            with_control(r, 1_000_000.0, 9.0e9, 3_000_000.0, 1.44)
                .write(&dir)
                .unwrap();
        }
        dir
    }

    /// The row that cost a day: every rate below the window, and the
    /// machine's own floors below it too.
    /// The exact control: a comparator below its window in the same
    /// workload and quantity is this machine, so an arm's regression
    /// there says nothing about the arm -- while an arm's regression
    /// where no comparator moved is still the arm's.
    #[test]
    fn a_comparator_below_its_window_withholds_the_arms_verdict_there() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "supdb-bench-gate-cmp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // Two workloads, an arm and a comparator in each, and floors that
        // stay in band so this test is about the comparators alone.
        let build = |utc: &str, scan_supdb: f64, scan_lmdb: f64, read_supdb: f64| {
            let q = |wl: &str, arm: &str, quantity: &str, unit: &str, v: f64| Measurement {
                workload: wl.into(),
                arm: arm.into(),
                guarantee: Guarantee::Durable,
                size: Some(10_000),
                quantity: quantity.into(),
                unit: unit.into(),
                samples: vec![v, v * 1.01, v * 0.99, v, v * 1.005],
            };
            let mut r = Row {
                utc: utc.into(),
                sha: format!("sha-{utc}"),
                rustc: "r".into(),
                scale: Scale::Quick,
                machine: machine(4),
                killed: vec![],
                cold_refused: vec![],
                resumptions: vec![],
                keys: Default::default(),
                build: String::new(),
                left_out: Vec::new(),
                measurements: vec![
                    q("scan", "supdb", "entries_per_s", "entries/s", scan_supdb),
                    q("scan", "lmdb", "entries_per_s", "entries/s", scan_lmdb),
                    q("read", "supdb", "reads_per_s", "reads/s", read_supdb),
                    q("read", "lmdb", "reads_per_s", "reads/s", 50.0),
                ],
            };
            r.measurements
                .push(floor("wal-floor", "ops_per_s", "ops/s", 1_000_000.0));
            r.measurements
                .push(floor("scan-floor", "bytes_per_s", "B/s", 9.0e9));
            r.measurements
                .push(floor("mem-floor", "ops_per_s", "chases/s", 3_000_000.0));
            r
        };
        for i in 0..6 {
            build(&format!("2026010{}T000000Z", i + 1), 100.0, 80.0, 40.0)
                .write(&dir)
                .unwrap();
        }
        // The scans fall for both, the reads for the arm alone.
        let new = build("20260201T000000Z", 60.0, 50.0, 25.0);
        let rep = gate(&new, &dir).unwrap();
        let text = rep.render();
        let find = |wl: &str, arm: &str| {
            rep.findings
                .iter()
                .find(|f| f.workload == wl && f.arm == arm)
                .unwrap_or_else(|| panic!("{wl}/{arm} is a finding:\n{text}"))
        };
        assert_eq!(find("scan", "supdb").verdict, Verdict::NoVerdict, "{text}");
        assert_eq!(find("scan", "lmdb").verdict, Verdict::Regressed, "{text}");
        assert_eq!(find("read", "supdb").verdict, Verdict::Regressed, "{text}");
        assert!(
            rep.regressed(),
            "the arm's own regression still fails\n{text}"
        );
        assert_eq!(rep.comparators_low().len(), 1, "{text}");
        assert!(text.contains("comparators: 1 below their window"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A comparator below its window never fails the gate by itself: the
    /// run did not choose its machine.
    #[test]
    fn a_comparator_alone_never_fails_the_gate() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "supdb-bench-gate-cmp2-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let build = |utc: &str, lmdb: f64| {
            let q = |arm: &str, v: f64| Measurement {
                workload: "read".into(),
                arm: arm.into(),
                guarantee: Guarantee::Durable,
                size: Some(10_000),
                quantity: "reads_per_s".into(),
                unit: "reads/s".into(),
                samples: vec![v, v * 1.01, v * 0.99, v, v * 1.005],
            };
            Row {
                utc: utc.into(),
                sha: format!("sha-{utc}"),
                rustc: "r".into(),
                scale: Scale::Quick,
                machine: machine(4),
                killed: vec![],
                cold_refused: vec![],
                resumptions: vec![],
                keys: Default::default(),
                build: String::new(),
                left_out: Vec::new(),
                measurements: vec![q("supdb", 100.0), q("lmdb", lmdb)],
            }
        };
        for i in 0..6 {
            build(&format!("2026010{}T000000Z", i + 1), 80.0)
                .write(&dir)
                .unwrap();
        }
        let rep = gate(&build("20260201T000000Z", 40.0), &dir).unwrap();
        let text = rep.render();
        assert!(!rep.regressed(), "{text}");
        assert_eq!(rep.comparators_low().len(), 1, "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A row that carries a kill fails the gate, a kill kept from a rep
    /// cut and taken again as much as one of the rep that stood, however
    /// its cells read against a window they are within; each kill is
    /// named, and the same row without its kills passes.
    #[test]
    fn a_row_with_a_kill_fails_the_gate_a_retaken_reps_included() {
        let dir = fixture_with_control(6);
        let clean = with_control(
            row(
                "20260201T000000Z",
                4,
                [100.0, 101.0, 99.5, 100.2, 100.8],
                [5.0, 5.1, 5.0, 5.2, 4.9],
            ),
            1_000_000.0,
            9.0e9,
            3_000_000.0,
            1.44,
        );
        let rep = gate(&clean, &dir).unwrap();
        let text = rep.render();
        assert!(!rep.failed(), "the cells alone pass\n{text}");
        assert!(!text.contains("KILLED"), "{text}");
        let kill = |rep: usize, retaken: bool| crate::row::Kill {
            arm: "supdb".into(),
            size: 10_000,
            rep,
            after_phase: Some("load".into()),
            rss_bytes: None,
            cache_bytes: None,
            utc: "u".into(),
            retaken,
        };
        for (killed, line) in [
            (
                vec![kill(2, true)],
                "KILLED: 1 pass killed under the bound (supdb at rep 2 of 10000 keys after \
                 load, in a rep cut and taken again); the row is not the series'",
            ),
            (
                vec![kill(1, false), kill(2, true)],
                "KILLED: 2 passes killed under the bound (supdb at rep 1 of 10000 keys after \
                 load; supdb at rep 2 of 10000 keys after load, in a rep cut and taken \
                 again); the row is not the series'",
            ),
        ] {
            let mut r = clean.clone();
            r.killed = killed;
            let rep = gate(&r, &dir).unwrap();
            let text = rep.render();
            assert!(!rep.regressed(), "no cell is worse\n{text}");
            assert!(rep.failed(), "the kill fails it\n{text}");
            assert!(text.ends_with(&format!("{line}\n")), "{text}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cold cell refused in some reps of an arm's rung is printed and
    /// fails nothing, the host's placement being an attempt's; refused in
    /// every rep, which leaves the cell no sample, it fails the row by the
    /// arm and rung, whatever the rest of the row reads.
    #[test]
    fn a_cold_cell_refused_in_every_rep_fails_the_row_and_in_some_does_not() {
        let dir = fixture_with_control(6);
        let clean = with_control(
            row(
                "20260201T000000Z",
                4,
                [100.0, 101.0, 99.5, 100.2, 100.8],
                [5.0, 5.1, 5.0, 5.2, 4.9],
            ),
            1_000_000.0,
            9.0e9,
            3_000_000.0,
            1.44,
        );
        let refused = |arm: &str, rep: usize| ColdRefused {
            arm: arm.into(),
            size: 10_000,
            rep,
            rounds: 32,
            first_slower: 19,
            first_cold_ns: 599.0,
            first_unchurned_ns: 544.0,
            slower: 22,
            cold_ns: 657.0,
            unchurned_ns: 866.0,
            words: "the cell cannot say its reads were cold".into(),
        };
        let cold = |arm: &str, samples: Vec<f64>| Measurement {
            workload: crate::run::COLD_WORKLOAD.into(),
            arm: arm.into(),
            guarantee: Guarantee::Durable,
            size: Some(10_000),
            quantity: "reads_per_s".into(),
            unit: "reads/s".into(),
            samples,
        };
        // Refused in rep 2 of two, read in rep 1: the host's.
        let mut some = clean.clone();
        some.measurements.push(cold("supdb", vec![2.0e6]));
        some.cold_refused = vec![refused("supdb", 2)];
        let rep = gate(&some, &dir).unwrap();
        let text = rep.render();
        assert!(!rep.failed(), "{text}");
        assert!(rep.cold_refused_every_rep.is_empty(), "{text}");
        assert!(
            text.contains(
                "cold reads refused: 1 cell left out, the premise failed in both attempts \
                 (supdb at rep 2 of 10000 keys, cold slower in 19 and 22 of 32, 599 ns a get \
                 against 544 and 657 against 866)"
            ),
            "{text}"
        );
        // Refused in both reps, no sample: the store's or the churn's.
        let mut all = clean.clone();
        all.cold_refused = vec![refused("supdb", 1), refused("supdb", 2)];
        let rep = gate(&all, &dir).unwrap();
        let text = rep.render();
        assert!(!rep.regressed(), "no cell is worse\n{text}");
        assert!(rep.failed(), "{text}");
        assert_eq!(
            rep.cold_refused_every_rep,
            vec![("supdb".to_string(), 10_000)]
        );
        assert!(
            text.ends_with(
                "COLD REFUSED IN EVERY REP: supdb at 10000 keys; the store's or the churn's, \
                 not the host's\n"
            ),
            "{text}"
        );
        // Another arm's sample does not answer for it.
        all.measurements.push(cold("lmdb", vec![1.0e6, 1.1e6]));
        assert!(gate(&all, &dir).unwrap().failed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The load's device quantities are judged by the window's range, in
    /// the steps the device counts in: a cell one step past the window's
    /// top plus its range reads worse and one at that edge reads green,
    /// with a range of zero as much as one of two steps. Where the window
    /// holds the split, the parts are judged and the total is shown; where
    /// it does not, the total is judged by the same rule. Values in
    /// sixteenths of a sixteenth, so that every sum is exact.
    #[test]
    fn device_quantities_are_judged_by_the_windows_range_in_its_steps() {
        const STEP: f64 = 1.0 / 256.0;
        let load = |q: &str, samples: Vec<f64>| Measurement {
            workload: "load".into(),
            arm: "supdb".into(),
            guarantee: Guarantee::Durable,
            size: Some(10_000),
            quantity: q.into(),
            unit: "B/B".into(),
            samples,
        };
        let fresh = |r: Row| {
            let mut r = r;
            r.measurements.retain(|m| m.workload != "load");
            r
        };
        // A window of six rows, each with these quantities' samples.
        let window = |qs: &[(&str, Vec<f64>)]| {
            let dir = fixture_with_control(6);
            for p in std::fs::read_dir(dir.join("quick")).unwrap() {
                let p = p.unwrap().path();
                let mut r = fresh(Row::read(&p).unwrap());
                for (q, v) in qs {
                    r.measurements.push(load(q, v.clone()));
                }
                std::fs::remove_file(&p).unwrap();
                r.write(&dir).unwrap();
            }
            dir
        };
        let new_row = |qs: &[(&str, f64)]| {
            let mut r = fresh(with_control(
                row(
                    "20260201T000000Z",
                    4,
                    [100.0, 101.0, 99.5, 100.2, 100.8],
                    [5.0, 5.1, 5.0, 5.2, 4.9],
                ),
                1_000_000.0,
                9.0e9,
                3_000_000.0,
                1.44,
            ));
            for (q, v) in qs {
                r.measurements.push(load(q, vec![*v; 5]));
            }
            r
        };
        let verdict = |dir: &std::path::Path, r: &Row, q: &str| {
            gate(r, dir)
                .unwrap()
                .findings
                .into_iter()
                .find(|f| f.workload == "load" && f.quantity == q)
                .unwrap_or_else(|| panic!("no finding for {q}"))
                .verdict
        };
        let base = 1.5;
        // The total alone, its window two steps wide: top 1.5 + 2 steps.
        let dir = window(&[(
            "device_bytes_per_byte",
            vec![base, base + STEP, base, base + 2.0 * STEP, base],
        )]);
        let edge = base + 4.0 * STEP;
        for (v, want) in [
            (edge, Verdict::Within),
            (edge + STEP, Verdict::Regressed),
            (base - 2.0 * STEP, Verdict::Within),
            (base - 3.0 * STEP, Verdict::Flagged),
        ] {
            let r = new_row(&[("device_bytes_per_byte", v)]);
            assert_eq!(verdict(&dir, &r, "device_bytes_per_byte"), want, "{v}");
        }
        let _ = std::fs::remove_dir_all(&dir);
        // A window that agrees to the byte: a range of zero, strict.
        let dir = window(&[("device_bytes_per_byte", vec![base; 5])]);
        for (v, want) in [(base, Verdict::Within), (base + STEP, Verdict::Regressed)] {
            let r = new_row(&[("device_bytes_per_byte", v)]);
            assert_eq!(verdict(&dir, &r, "device_bytes_per_byte"), want, "{v}");
        }
        // The split new in the row and not in the window: the total is
        // still judged, the parts have no history.
        let r = new_row(&[
            ("device_bytes_per_byte", base + STEP),
            ("handed_bytes_per_byte", 1.25),
            ("fs_bytes_per_byte", base + STEP - 1.25),
        ]);
        assert_eq!(
            verdict(&dir, &r, "device_bytes_per_byte"),
            Verdict::Regressed
        );
        assert_eq!(
            verdict(&dir, &r, "handed_bytes_per_byte"),
            Verdict::InsufficientHistory(0)
        );
        let _ = std::fs::remove_dir_all(&dir);
        // The split in every row of the window: the bytes handed spread a
        // step, as a racing slot write spreads them, the filesystem's two.
        let handed = vec![1.25, 1.25 + STEP, 1.25, 1.25, 1.25];
        let fs = vec![0.25, 0.25 + STEP, 0.25, 0.25 + 2.0 * STEP, 0.25];
        let device: Vec<f64> = handed.iter().zip(&fs).map(|(h, f)| h + f).collect();
        let dir = window(&[
            ("device_bytes_per_byte", device),
            ("handed_bytes_per_byte", handed),
            ("fs_bytes_per_byte", fs),
        ]);
        let (h_edge, fs_edge) = (1.25 + 2.0 * STEP, 0.25 + 4.0 * STEP);
        // Both parts at their edges: the total is six steps past the
        // window's top, past its own edge of four, and is shown, judged
        // through its parts.
        let r = new_row(&[
            ("device_bytes_per_byte", h_edge + fs_edge),
            ("handed_bytes_per_byte", h_edge),
            ("fs_bytes_per_byte", fs_edge),
        ]);
        assert_eq!(verdict(&dir, &r, "device_bytes_per_byte"), Verdict::Within);
        assert_eq!(verdict(&dir, &r, "handed_bytes_per_byte"), Verdict::Within);
        assert_eq!(verdict(&dir, &r, "fs_bytes_per_byte"), Verdict::Within);
        assert!(!gate(&r, &dir).unwrap().failed());
        // One step past either part's edge.
        let r = new_row(&[
            ("device_bytes_per_byte", h_edge + fs_edge + STEP),
            ("handed_bytes_per_byte", h_edge),
            ("fs_bytes_per_byte", fs_edge + STEP),
        ]);
        assert_eq!(verdict(&dir, &r, "fs_bytes_per_byte"), Verdict::Regressed);
        assert_eq!(verdict(&dir, &r, "device_bytes_per_byte"), Verdict::Within);
        let r = new_row(&[
            ("device_bytes_per_byte", h_edge + STEP + 0.25),
            ("handed_bytes_per_byte", h_edge + STEP),
            ("fs_bytes_per_byte", 0.25),
        ]);
        assert_eq!(
            verdict(&dir, &r, "handed_bytes_per_byte"),
            Verdict::Regressed
        );
        assert!(gate(&r, &dir).unwrap().failed());
        let _ = std::fs::remove_dir_all(&dir);
        // The split in half the window's rows: the total is still judged,
        // and a total past its edge reads worse though its parts do not.
        let dir = fixture_with_control(6);
        let mut paths: Vec<_> = std::fs::read_dir(dir.join("quick"))
            .unwrap()
            .map(|p| p.unwrap().path())
            .collect();
        paths.sort();
        for (i, p) in paths.iter().enumerate() {
            let mut r = fresh(Row::read(p).unwrap());
            r.measurements.push(load(
                "device_bytes_per_byte",
                vec![1.5, 1.5 + STEP, 1.5, 1.5, 1.5],
            ));
            if i % 2 == 0 {
                r.measurements.push(load(
                    "handed_bytes_per_byte",
                    vec![1.25, 1.25 + STEP, 1.25, 1.25, 1.25],
                ));
                r.measurements
                    .push(load("fs_bytes_per_byte", vec![0.25; 5]));
            }
            std::fs::remove_file(p).unwrap();
            r.write(&dir).unwrap();
        }
        let r = new_row(&[
            ("device_bytes_per_byte", 1.5 + 3.0 * STEP),
            ("handed_bytes_per_byte", 1.25 + 2.0 * STEP),
            ("fs_bytes_per_byte", 0.25),
        ]);
        assert_eq!(
            verdict(&dir, &r, "device_bytes_per_byte"),
            Verdict::Regressed
        );
        assert_eq!(verdict(&dir, &r, "handed_bytes_per_byte"), Verdict::Within);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every arm the suite runs is on one side of the control or the
    /// other: an arm added without a side would be a control nobody
    /// declared, or an engine nobody judges.
    #[test]
    fn every_arm_is_named_as_engine_or_comparator() {
        for arm in crate::engines::every_arm() {
            let engine = arm.starts_with("supdb");
            assert_ne!(
                engine,
                is_comparator(arm),
                "arm {arm:?} is neither an engine nor a comparator, or both"
            );
        }
    }

    #[test]
    fn a_floor_below_the_window_withholds_every_machine_verdict() {
        let dir = fixture_with_control(6);
        let new = with_control(
            row(
                "20260201T000000Z",
                4,
                [70.0, 71.0, 69.5, 70.2, 70.8],
                [9.0, 9.1, 9.0, 9.2, 8.9],
            ),
            600_000.0,
            6.0e9,
            1_800_000.0,
            1.44,
        );
        let rep = gate(&new, &dir).unwrap();
        let text = rep.render();
        assert!(!rep.regressed(), "{text}");
        assert_eq!(rep.host_out_of_band().len(), 3, "{text}");
        for f in &rep.findings {
            if f.workload == "read" {
                assert_eq!(f.verdict, Verdict::NoVerdict, "{text}");
            }
        }
        assert!(text.contains("host: OUT OF BAND"), "{text}");
        assert!(text.contains("no verdict:"), "{text}");
    }

    /// A ratio of bytes is arithmetic on what was stored, so the machine
    /// cannot excuse it.
    #[test]
    fn a_byte_ratio_is_judged_whatever_the_floors_say() {
        let dir = fixture_with_control(6);
        let new = with_control(
            row(
                "20260201T000000Z",
                4,
                [70.0, 71.0, 69.5, 70.2, 70.8],
                [9.0, 9.1, 9.0, 9.2, 8.9],
            ),
            600_000.0,
            6.0e9,
            1_800_000.0,
            1.90,
        );
        let rep = gate(&new, &dir).unwrap();
        let text = rep.render();
        assert!(rep.regressed(), "{text}");
        let ratio = rep
            .findings
            .iter()
            .find(|f| f.quantity == "bytes_on_disk_per_byte")
            .expect("the ratio is a finding");
        assert_eq!(ratio.verdict, Verdict::Regressed, "{text}");
    }

    /// The control in band is the case the gate exists for.
    #[test]
    fn a_regression_on_a_machine_in_band_still_fails() {
        let dir = fixture_with_control(6);
        let new = with_control(
            row(
                "20260201T000000Z",
                4,
                [70.0, 71.0, 69.5, 70.2, 70.8],
                [9.0, 9.1, 9.0, 9.2, 8.9],
            ),
            1_000_000.0,
            9.0e9,
            3_000_000.0,
            1.44,
        );
        let rep = gate(&new, &dir).unwrap();
        let text = rep.render();
        assert!(rep.regressed(), "{text}");
        assert!(rep.host_out_of_band().is_empty(), "{text}");
        assert!(text.contains("host: floors within the window"), "{text}");
    }

    /// A floor is the machine's, so it is reported and never failed on.
    #[test]
    fn a_floor_alone_never_fails_the_gate() {
        let dir = fixture_with_control(6);
        let new = with_control(
            row(
                "20260201T000000Z",
                4,
                [100.0, 101.0, 99.5, 100.2, 100.8],
                [5.0, 5.1, 5.0, 5.2, 4.9],
            ),
            600_000.0,
            6.0e9,
            1_800_000.0,
            1.44,
        );
        let rep = gate(&new, &dir).unwrap();
        let text = rep.render();
        assert!(!rep.regressed(), "{text}");
        assert_eq!(rep.host_out_of_band().len(), 3, "{text}");
    }

    /// A window from before a floor existed cannot control for it, and the
    /// gate says so rather than passing everything.
    #[test]
    fn a_window_without_floors_says_it_has_no_control() {
        let (dir, _) = fixture(6);
        let new = row(
            "20260201T000000Z",
            4,
            [70.0, 71.0, 69.5, 70.2, 70.8],
            [9.0, 9.1, 9.0, 9.2, 8.9],
        );
        let rep = gate(&new, &dir).unwrap();
        let text = rep.render();
        assert!(rep.regressed(), "{text}");
        assert!(text.contains("host: no floor in band yet"), "{text}");
    }

    #[test]
    fn a_row_within_the_band_passes() {
        let (dir, _) = fixture(6);
        let new = row(
            "20260201T000000Z",
            4,
            [100.0, 101.0, 99.5, 100.2, 100.8],
            [5.0, 5.1, 5.0, 5.2, 4.9],
        );
        let rep = gate(&new, &dir).unwrap();
        assert!(!rep.regressed(), "{}", rep.render());
        assert!(
            rep.findings.iter().all(|f| f.verdict == Verdict::Within),
            "{}",
            rep.render()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn slower_reads_regress_and_higher_p99_regresses() {
        let (dir, _) = fixture(6);
        let new = row(
            "20260201T000000Z",
            4,
            [80.0, 81.0, 79.0, 80.5, 80.0],
            [7.0, 7.1, 7.0, 7.2, 6.9],
        );
        let rep = gate(&new, &dir).unwrap();
        assert!(rep.regressed());
        assert!(
            rep.findings.iter().all(|f| f.verdict == Verdict::Regressed),
            "{}",
            rep.render()
        );
        assert!(rep.render().contains("REGRESSED"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn better_than_every_prior_is_flagged_not_failed() {
        let (dir, _) = fixture(6);
        let new = row(
            "20260201T000000Z",
            4,
            [130.0, 131.0, 129.0, 130.5, 130.0],
            [3.0, 3.1, 3.0, 3.2, 2.9],
        );
        let rep = gate(&new, &dir).unwrap();
        assert!(!rep.regressed());
        assert!(
            rep.findings.iter().all(|f| f.verdict == Verdict::Flagged),
            "{}",
            rep.render()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A recovery's record (`is_record`) is shown and judged by nobody:
    /// ten times what every prior row replayed, the row passes, and no
    /// finding names it.
    #[test]
    fn a_recoverys_record_is_judged_by_nobody() {
        let recorded = |mut r: Row, v: f64| {
            for q in [
                "replayed_log_bytes",
                "replayed_table_bytes",
                "seal_threshold_bytes",
            ] {
                r.measurements.push(Measurement {
                    workload: "recover".into(),
                    arm: "supdb".into(),
                    guarantee: Guarantee::Durable,
                    size: Some(10_000),
                    quantity: q.into(),
                    unit: "B".into(),
                    samples: vec![v, v * 1.01, v * 0.99, v, v * 1.005],
                });
            }
            r
        };
        let (dir, priors) = fixture(6);
        for p in priors {
            recorded(p, 100.0).write(&dir).unwrap();
        }
        let new = recorded(
            row(
                "20260201T000000Z",
                4,
                [100.0, 101.0, 99.5, 100.2, 100.8],
                [5.0, 5.1, 5.0, 5.2, 4.9],
            ),
            1000.0,
        );
        let rep = gate(&new, &dir).unwrap();
        assert!(!rep.regressed(), "{}", rep.render());
        assert_eq!(rep.findings.len(), 2, "the two judged quantities alone");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn two_prior_rows_is_not_a_band() {
        let (dir, _) = fixture(2);
        let new = row(
            "20260201T000000Z",
            4,
            [10.0, 10.0, 10.0, 10.0, 10.0],
            [50.0, 50.0, 50.0, 50.0, 50.0],
        );
        let rep = gate(&new, &dir).unwrap();
        assert!(!rep.regressed(), "a wild row with no band must not fail");
        assert!(rep
            .findings
            .iter()
            .all(|f| f.verdict == Verdict::InsufficientHistory(2)));
        assert!(rep.render().contains("no band yet"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn another_class_is_not_history() {
        let (dir, _) = fixture(6);
        // Same numbers, eight cores: a different class, so no history.
        let new = row(
            "20260201T000000Z",
            8,
            [10.0, 10.0, 10.0, 10.0, 10.0],
            [50.0, 50.0, 50.0, 50.0, 50.0],
        );
        let rep = gate(&new, &dir).unwrap();
        assert_eq!(rep.prior_rows, 0);
        assert!(!rep.regressed());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A row of ids has no history among rows of numbered keys on its own
    /// machine, however alike the numbers, and the rows of ids are its
    /// history once there are some: the two shapes are two series under
    /// one directory (`Row::class`). A regression among the ids is caught
    /// against the ids, and a numbered row beside them still counts only
    /// its own.
    #[test]
    fn another_key_shape_is_not_history() {
        use crate::workload::KeyShape;
        let (dir, _) = fixture(6);
        let ids = |utc: &str, reads: [f64; 5]| {
            let mut r = row(utc, 4, reads, [5.0, 5.1, 5.0, 5.2, 4.9]);
            r.keys = KeyShape::Ids;
            r
        };
        // A tenth of the numbered rows' rate: red against them, and no
        // verdict at all with no row of ids to hold it to.
        let slow = [10.0, 10.1, 9.9, 10.0, 10.2];
        let first = ids("20260201T000000Z", slow);
        let rep = gate(&first, &dir).unwrap();
        assert_eq!(rep.prior_rows, 0);
        assert!(!rep.regressed());
        // Its own shape's rows are its history.
        for i in 0..4 {
            ids(&format!("20260110T{i:02}0000Z"), slow)
                .write(&dir)
                .unwrap();
        }
        let rep = gate(&first, &dir).unwrap();
        assert_eq!(rep.prior_rows, 4);
        assert!(!rep.regressed());
        let worse = ids("20260202T000000Z", [1.0, 1.01, 0.99, 1.0, 1.02]);
        let rep = gate(&worse, &dir).unwrap();
        assert_eq!(rep.prior_rows, 4);
        assert!(rep.regressed());
        // And a numbered row sees the six numbered rows, not the four.
        let numbered = row(
            "20260203T000000Z",
            4,
            [100.0, 101.0, 99.5, 100.2, 100.8],
            [5.0, 5.1, 5.0, 5.2, 4.9],
        );
        let rep = gate(&numbered, &dir).unwrap();
        assert_eq!(rep.prior_rows, 6);
        assert!(!rep.regressed());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_window_is_the_last_ten() {
        let (dir, _) = fixture(14);
        let new = row(
            "20260201T000000Z",
            4,
            [100.0, 101.0, 99.5, 100.2, 100.8],
            [5.0, 5.1, 5.0, 5.2, 4.9],
        );
        let rep = gate(&new, &dir).unwrap();
        assert_eq!(rep.prior_rows, WINDOW);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_runs_directory_is_no_history() {
        let dir =
            std::env::temp_dir().join(format!("supdb-bench-gate-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let new = row("20260201T000000Z", 4, [1.0; 5], [1.0; 5]);
        let rep = gate(&new, &dir).unwrap();
        assert_eq!(rep.prior_rows, 0);
        assert!(!rep.regressed());
    }

    /// One name per thread count the runner measures at, on any machine
    /// the suite runs on: the names are a pattern over the three bases a
    /// threaded pass has -- the reads', the scans' and the threaded mixes',
    /// which also run on one thread -- and nothing else carries the suffix.
    #[test]
    fn every_threaded_quantity_is_named() {
        for cpus in 1..=64 {
            for t in crate::run::thread_counts(cpus) {
                for base in ["reads_per_s", "entries_per_s", "ops_per_s"] {
                    let q = crate::run::threaded_quantity(base, t);
                    assert_eq!(higher_is_better(&q), Some(true), "{q} is not named");
                }
            }
        }
        assert_eq!(higher_is_better("ops_per_s_1t"), Some(true));
        assert_eq!(higher_is_better("p99_us_2t"), None);
    }

    /// A seek floor is judged on both sides: faster than every prior
    /// median withholds the machine's verdicts as slower does, since the
    /// fast side is the host's cache of reads, while the four other
    /// floors keep their one side.
    #[test]
    fn a_seek_floor_faster_than_its_window_withholds_as_a_slow_one_does() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "supdb-bench-gate-seek-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let build = |utc: &str, reads: f64, seek_p50: f64, page: f64| {
            let mut r = with_control(
                row(utc, 4, [reads; 5], [5.0; 5]),
                1_000_000.0,
                9.0e9,
                3_000_000.0,
                1.44,
            );
            r.measurements
                .push(floor("page-floor", "pages_per_s", "pages/s", page));
            r.measurements
                .push(floor("seek-floor", "p50_us", "us", seek_p50));
            r.measurements
                .push(floor("seek-floor-again", "p50_us", "us", seek_p50));
            r
        };
        for i in 0..6 {
            build(&format!("2026010{}T000000Z", i + 1), 100.0, 900.0, 1e6)
                .write(&dir)
                .unwrap();
        }
        // The reads fall; the seek floor reads a tenth of its window, the
        // shape of a host serving the device's reads from its own cache.
        let fast = build("20260201T000000Z", 70.0, 90.0, 1e6);
        let rep = gate(&fast, &dir).unwrap();
        let text = rep.render();
        assert!(!rep.regressed(), "{text}");
        assert_eq!(rep.host_out_of_band().len(), 2, "{text}");
        assert!(text.contains("host: OUT OF BAND"), "{text}");
        let read = rep.findings.iter().find(|f| f.workload == "read").unwrap();
        assert_eq!(read.verdict, Verdict::NoVerdict, "{text}");
        // A page floor faster than its window is a host that got better,
        // and the engine's regression beside it is still the engine's.
        let cheap_pages = build("20260202T000000Z", 70.0, 900.0, 1e7);
        let rep = gate(&cheap_pages, &dir).unwrap();
        let text = rep.render();
        assert!(rep.regressed(), "{text}");
        assert!(rep.host_out_of_band().is_empty(), "{text}");
        // And a seek floor slower than its window withholds as every
        // floor does.
        let slow = build("20260203T000000Z", 70.0, 9000.0, 1e6);
        let rep = gate(&slow, &dir).unwrap();
        assert!(!rep.regressed(), "{}", rep.render());
        assert_eq!(rep.host_out_of_band().len(), 2, "{}", rep.render());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The five counts a bounded row records are costs, under every
    /// suffix a phase gives them, and they move with the machine.
    #[test]
    fn every_count_per_op_is_a_cost_whatever_its_suffix() {
        for base in [
            "read_bytes_per_op",
            "majfaults_per_op",
            "bg_read_bytes_per_op",
            "refaults_per_op",
            "read_us_per_io",
        ] {
            for q in [
                base.to_string(),
                format!("{base}_3t"),
                format!("{base}_lag100pct"),
            ] {
                assert_eq!(higher_is_better(&q), Some(false), "{q}");
                assert!(machine_dependent(&q), "{q}");
                assert_eq!(crate::run::count_of(&q), Some(base), "{q}");
            }
        }
        assert_eq!(crate::run::count_of("reads_per_s_3t"), None);
        assert_eq!(crate::run::count_of("read_bytes_per_opx"), None);
        assert_eq!(higher_is_better("p50_us"), Some(false));
        assert!(is_floor("seek-floor") && is_floor("seek-floor-again"));
        assert!(is_seek_floor("seek-floor-again") && !is_seek_floor("page-floor"));
    }

    #[test]
    fn an_unknown_quantity_is_an_error_not_a_guess() {
        let (dir, _) = fixture(3);
        let mut new = row("20260201T000000Z", 4, [1.0; 5], [1.0; 5]);
        new.measurements[0].quantity = "frobs_per_fortnight".into();
        assert!(gate(&new, &dir).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
