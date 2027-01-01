//! The gate: is this row worse than its own history?
//!
//! It catches large drift, and not a tenth. A row's interval is its few
//! reps' range (`Samples::median_ci`), and its history is other runs on
//! hosts that move every cell by a tenth between sittings: gated against
//! the ten rows before it, the median banked quick row had a seventh of
//! its engine cells under 0.9 of their window, after its comparators'
//! factor was taken out, and the worst more than half
//! (`bench/scripts/window_spread.py`). A change is the pairing's to
//! judge, which alternates the two builds a process at a time
//! (`scripts/check.sh perf` and `pair`); in CI this gate is a report of
//! drift.
//!
//! For each (class, workload, arm, size, quantity), take the last `WINDOW`
//! rows at the same scale in `runs/` for that class that hold the arm at the
//! size, since a run may be taken in parts, a row each. The new row regresses
//! if its interval lies entirely on the worse side of every one of those
//! rows' intervals. A row better than every prior CI is flagged, not failed: it is
//! either a win or a broken measurement, and a person should know which.
//! Fewer than `MIN_HISTORY` prior rows, a full window: no band, the row is
//! not judged, and the gate's last line says so (`Report::not_judged`),
//! which is not a pass. A row whose passes were held to another minimum
//! length than its own, or to none, is none of its history (`minimum`), nor is
//! one whose syncs did not do what its own did (`flushed`); a cell the row
//! lacks is looked for in them all.
//!
//! One thing stands between that rule and a verdict: the machine. A row
//! is compared to rows of its class, and the class is the CPU model, the
//! core count, the memory and virtualisation -- which does not pin the
//! host a guest lands on, and on ARM Linux, which names no model, two
//! kinds of machine share a class. So every row measures the machine with no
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
use crate::stats::{Samples, CI_CONF};
use std::collections::HashMap;
use std::io;
use std::path::Path;

pub const WINDOW: usize = 10;
/// The prior rows a cell is judged against: a full window and no fewer. A
/// row with nothing changed is the lowest of k+1 with chance 1/(k+1), a
/// quarter against three rows and an eleventh against ten; replayed over
/// the banked quick rows, each from its class's eleventh on against the k
/// before it, 16 of 44 had an engine cell worse than every row of three
/// and 4 of 44 than every row of ten. So there is one number, the
/// window's, and a class short of it is not judged.
pub const MIN_HISTORY: usize = WINDOW;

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
        // A phase's operations and its seconds: records, judged by nothing
        // but the minimum a pass lasts (`short_passes`).
        q if crate::run::is_ops(q) || crate::run::is_tail_count(q) => true,
        q if crate::run::is_secs(q) => true,
        // A phase's CPU an operation: judged by the duet, whose two sides
        // share a CPU, and by nothing here (`judged_by_nothing`).
        q if crate::run::is_cpu(q) => false,
        "entries_per_s_lag0pct" | "entries_per_s_lag1pct" => true,
        "entries_per_s_lag10pct" | "entries_per_s_lag100pct" => true,
        "updates_per_s_lag1pct" | "updates_per_s_lag10pct" | "updates_per_s_lag100pct" => true,
        "entries_per_s_upd0pct" | "entries_per_s_upd1pct" => true,
        "entries_per_s_upd10pct" | "entries_per_s_upd100pct" => true,
        "updates_per_s_upd1pct" | "updates_per_s_upd10pct" | "updates_per_s_upd100pct" => true,
        "p50_us" | "p99_us" | "device_bytes_per_byte" | "bytes_on_disk_per_byte" => false,
        // The tails beside the segment work and of the loads' commits, and
        // the rewrite's own rate.
        "p999_us" | "commit_p99_us" | "commit_p999_us" => false,
        "updates_per_s" => true,
        "handed_bytes_per_byte" | "fs_bytes_per_byte" => false,
        // What a snapshot held across a rewrite kept (`run::snapshot_hold`).
        "kept_disk_bytes_per_byte" | "kept_memory_bytes_per_byte" => false,
        "held_disk_bytes_per_byte" | "held_memory_bytes_per_byte" => false,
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
        // What an engine holds in memory (`memory`).
        q if is_memory(q) => false,
        // The audit's (`is_audit`): named, and judged by nobody.
        "group_bytes" | "process_bytes" | crate::run::MALLOC_HEAPS => false,
        "room_above_bytes"
        | "appended_per_record"
        | "sst_levels"
        | "sst_files_below_l0"
        | "store_to_bound"
        | "block_cache_bytes"
        | "write_buffer_bytes"
        | "ops_div" => true,
        "load_stall_us" | "shuffled_stall_us" | "memtable_entries" => false,
        // The background work a load's `sync` left running, and how long the
        // wait for the shuffled load's took: a record.
        "load_seal_in_flight"
        | "load_merge_in_flight"
        | "load_running_compactions"
        | "load_running_flushes"
        | "load_pending_compaction_bytes"
        | "shuffled_seal_in_flight"
        | "shuffled_merge_in_flight"
        | "shuffled_settle_us"
        | "shuffled_running_compactions"
        | "shuffled_running_flushes"
        | "shuffled_pending_compaction_bytes"
        | "read_seal_in_flight"
        | "read_merge_in_flight"
        | "read_running_compactions"
        | "read_running_flushes"
        | "read_pending_compaction_bytes" => false,
        // And the stalls a load met, by condition (`Engine::stall_counts`).
        q if q
            .strip_prefix("load_stalls_")
            .or_else(|| q.strip_prefix("shuffled_stalls_"))
            .is_some_and(|c| {
                matches!(
                    c,
                    "memtable_delays"
                        | "memtable_stops"
                        | "l0_delays"
                        | "l0_stops"
                        | "pending_bytes_delays"
                        | "pending_bytes_stops"
                )
            }) =>
        {
            false
        }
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
        "wal-floor"
            | crate::run::WAL_FLOOR_RUNG
            | "scan-floor"
            | "chase-floor"
            | "page-floor"
            | "seek-floor"
            | "seek-floor-again"
            // A banked row's, a walk round part of the buffer.
            | "mem-floor"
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
            | "lmdb-nosync-writemap"
            | "lmdb-writemap"
            | "lmdb3"
            | "lmdb3-nosync"
            | "lmdb3-enc"
            | "lmdb3-nosync-enc"
            | "rocksdb-tuned"
            | "rocksdb-tuned-lz4"
            | "rocksdb-plain"
            | "rocksdb-tuned-enc"
            | "rocksdb-nosync"
            | "rocksdb-tuned-nosync"
            | "rocksdb-tuned-nosync-enc"
            | "faster"
            | "faster-readcache"
            | "faster-smallpages"
            | "faster-nocheckpoint"
    ) || crate::engines::prices_rocksdb(arm)
}

/// A cell of a row: its workload, arm, rung and quantity.
type CellKey = (String, String, Option<u64>, String);

/// How the quantities read from a pass's group begin: the page cache an
/// engine holds, and its memory files.
const OF_A_GROUP: [&str; 2] = ["cache_bytes_", "shmem_bytes_"];

/// Whether a quantity is a point's of what an engine holds in memory
/// (`memory::Memory::quantities`).
pub fn is_memory(quantity: &str) -> bool {
    ["anon_peak_bytes_"].iter().chain(&OF_A_GROUP).any(|p| {
        let point = quantity.strip_prefix(p);
        point.is_some_and(|p| crate::memory::POINTS.contains(&p))
    })
}

/// The disk-byte quantities, shown in the row and the report and judged by
/// nothing: the load's device bytes, its two parts, and the bytes on disk.
/// Disk bytes are a price the design is willing to pay for its rates
/// (`bench/DESIGN.md`), so no row fails on them, whichever way they move.
/// What an engine holds in memory is beside them.
pub fn judged_by_nothing(quantity: &str) -> bool {
    matches!(
        quantity,
        "device_bytes_per_byte"
            | "handed_bytes_per_byte"
            | "fs_bytes_per_byte"
            | "bytes_on_disk_per_byte"
    ) || is_memory(quantity)
        || crate::run::is_ops(quantity)
        || crate::run::is_secs(quantity)
        || crate::run::is_cpu(quantity)
        || crate::run::is_tail_count(quantity)
}

/// Whether a quantity moves with the machine. The disk-byte quantities
/// are counts and judged by nothing (`judged_by_nothing`), so the floors
/// have no verdict of theirs to withhold. Everything else is a rate or a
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
            | "held_disk_bytes_per_byte"
            | "kept_disk_bytes_per_byte"
    )
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Entirely on the worse side of every prior CI.
    Regressed,
    /// Worse than every prior CI, on a machine whose controls are too (a
    /// floor, the comparator of its workload and quantity, or the
    /// comparators' share of cells worse, `Report::share`): the row cannot
    /// say whether the change or the host did it.
    NoVerdict,
    /// Entirely on the better side of every prior CI.
    Flagged,
    Within,
    /// A disk-byte quantity (`judged_by_nothing`): in the row and the
    /// report, and never a verdict.
    Shown,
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
    /// The rows of the class and scale that are no history of this one, their
    /// passes held to another minimum than its own (`history`).
    pub other_minimum: usize,
    /// Those of its own minimum that are none either, by what their syncs
    /// did (`flushed`).
    pub other_syncs: usize,
    pub findings: Vec<Finding>,
    /// The row's kills, a retaken rep's among them: any one fails it.
    pub killed: Vec<Kill>,
    /// The memory passes killed (`Row::memory_killed`), named and no
    /// failure: a verdict of what the arm holds, and of none of its rates.
    pub memory_killed: Vec<Kill>,
    /// The row's refused cold cells (`Row::cold_refused`), printed.
    pub cold_refused: Vec<ColdRefused>,
    /// The arms and rungs whose cold cell was refused in every rep, which
    /// fail the row (`every_rep_refused`).
    pub cold_refused_every_rep: Vec<(String, u64)>,
    /// The phases that did no operation in some rep (`empty_phases`):
    /// each fails the row as a kill does, since a cell of a phase that did
    /// nothing reads as a measurement of one that did.
    pub empty: Vec<String>,
    /// The passes that lasted less than the minimum in some rep, and the
    /// rate cells whose seconds the row does not carry (`short_passes`):
    /// each fails the row, since a pass shorter than the minimum is one a
    /// stall of the host can be most of.
    pub short: Vec<String>,
    /// The engine's cells every row of a full window holds and this one
    /// does not (`gone`): each fails the row, since a cell that is not
    /// there is worse than no window and would be named by nothing else.
    pub gone: Vec<String>,
    /// Where the row holds less than its run was asked for
    /// (`Row::falls_short`): each fails the row, whatever it does hold.
    pub unfinished: Vec<String>,
    /// Why a guarantee of the row's counts nothing against RocksDB, where it
    /// should (`cells::rocksdb_missing`): each fails the row, but for one of
    /// some arms by plan that holds none of RocksDB there at all.
    pub without_rocksdb: Vec<String>,
    /// The limit the row's mixes ran under, where it had one
    /// (`Row::pass_limit_secs`), with the passes it cut: a row whose
    /// mixes stopped at a limit is no row of the series, and fails.
    pub limited: Option<(f64, usize)>,
    /// The cells worse than their windows before any control withheld
    /// one, of the cells judged against a window: the engine's and its
    /// count, the comparators' and theirs (`Share`).
    pub share: Share,
}

/// A row's cells worse than every row of their windows, by side, of the
/// cells that had a window: what the comparators' control is read from.
/// The comparators' code no engine change reaches, so their share of
/// cells worse is the rate this machine and this window produce with
/// nothing changed, and the engine's cells have a verdict only where
/// their share is above it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Share {
    pub engine_worse: usize,
    pub engine: usize,
    pub comparators_worse: usize,
    pub comparators: usize,
}

impl Share {
    /// Whether the comparators explain the engine's cells: a comparator
    /// cell is below its window (a row with no comparator has no such
    /// control), an engine cell is worse than its own, and the engine's
    /// share of cells worse is no more than the comparators'. Compared as
    /// counts, so no share is rounded.
    pub fn withholds(&self) -> bool {
        self.comparators_worse > 0
            && self.engine_worse > 0
            && self.engine_worse * self.comparators <= self.comparators_worse * self.engine
    }
}

impl Report {
    /// Whether the row fails the gate: an engine quantity worse than its
    /// window (`regressed`), a pass the bound killed, which no cell of
    /// the row can answer for, or a cold cell refused in every rep of an
    /// arm's rung (`every_rep_refused`).
    ///
    /// So does a row that is no whole measurement (`partial`) and one whose
    /// mixes ran under a limit.
    pub fn failed(&self) -> bool {
        self.regressed() || !self.killed.is_empty() || self.partial() || self.limited.is_some()
    }

    /// Whether the row is no whole measurement, whatever its cells read: a
    /// cold cell refused in every rep, a pass that did nothing or did not last
    /// its minimum, an engine cell the series holds and the row lacks, or a
    /// size or a rep its run was asked for and did not reach.
    pub fn partial(&self) -> bool {
        !self.cold_refused_every_rep.is_empty()
            || !self.empty.is_empty()
            || !self.short.is_empty()
            || !self.gone.is_empty()
            || !self.unfinished.is_empty()
            || !self.without_rocksdb.is_empty()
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

    /// Whether the engine was judged at all: some cell of an engine arm,
    /// of a quantity the gate judges, had a full window behind it. A row
    /// with none is held to nothing, whatever windows its floors and its
    /// comparators had, and that is no pass: its last line says "not
    /// judged" and `bench gate` answers it with a code of its own.
    pub fn not_judged(&self) -> bool {
        !self.findings.iter().any(|f| {
            !is_floor(&f.workload)
                && !is_comparator(&f.arm)
                && !matches!(f.verdict, Verdict::Shown | Verdict::InsufficientHistory(_))
        })
    }

    /// How many more rows the engine's cells want before any is judged: a
    /// window less the rows behind the one that has the most. A row that
    /// holds no engine cell wants a whole one.
    pub fn wants(&self) -> usize {
        let of = |f: &Finding| match f.verdict {
            Verdict::InsufficientHistory(n) if !is_floor(&f.workload) && !is_comparator(&f.arm) => {
                Some(n)
            }
            _ => None,
        };
        WINDOW - self.findings.iter().filter_map(of).max().unwrap_or(0)
    }

    /// `bench gate`'s answer for the row: 4 where it is no whole measurement
    /// (`partial`), 1 where it failed otherwise (worse, killed, limited), 3 where the engine was not judged or a control
    /// withheld an engine cell's verdict, which is no pass, and 0 where
    /// every engine cell that was worse had a verdict and none was.
    pub fn exit_code(&self) -> i32 {
        if self.partial() {
            4
        } else if self.failed() {
            1
        } else if self.not_judged() || self.withheld() {
            3
        } else {
            0
        }
    }

    /// Whether a control withheld an engine cell's verdict: a floor, the
    /// comparator of its workload and quantity, or the comparators' share.
    /// The cell was worse than its window and the row could not say whose
    /// it was, which is no pass either, and the same code.
    pub fn withheld(&self) -> bool {
        self.findings
            .iter()
            .any(|f| f.verdict == Verdict::NoVerdict)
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
        for (left_out, by) in [
            (self.other_minimum, "the minimum length of a pass"),
            (
                self.other_syncs,
                "whether a sync flushed the device's cache",
            ),
        ] {
            if left_out > 0 {
                out.push_str(&format!(
                    "left out: {left_out} row{} of this class, by {by}: no history of this row's\n",
                    if left_out == 1 { "" } else { "s" },
                ));
            }
        }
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
        let sh = self.share;
        if sh.withholds() {
            out.push_str(&format!(
                "no verdict: {} of {} comparator cells below their windows, {} of {} engine cells: \
                 the engine's share is no more than the share this machine gives code no change \
                 reaches; the engine's cells worse are listed\n",
                sh.comparators_worse, sh.comparators, sh.engine_worse, sh.engine
            ));
        }
        for f in &self.findings {
            let (tag, note) = match &f.verdict {
                Verdict::Regressed => ("REGRESSED", String::new()),
                Verdict::NoVerdict => (
                    "no verdict",
                    " (worse than the window, and so are the machine's controls)".into(),
                ),
                Verdict::Flagged => (
                    "flagged",
                    " (better than every prior row -- a win or a broken measurement)".into(),
                ),
                Verdict::Within | Verdict::Shown | Verdict::InsufficientHistory(_) => continue,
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
        let shown = self.count(|v| *v == Verdict::Shown);
        if shown > 0 {
            out.push_str(&format!(
                "disk bytes: {shown} cells shown and judged by nothing, a price the design pays for its rates\n"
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
        if self.not_judged() {
            // No cell had a window: the row was held to nothing, and the
            // line a person reads last says that and not "ok".
            out.push_str(&format!(
                "not judged: {} prior row{} of this class, the window is {WINDOW} ({total} quantities, no engine cell held to a band): \
                 no verdict on {} for want of {} more\n",
                self.prior_rows,
                if self.prior_rows == 1 { "" } else { "s" },
                self.class,
                self.wants(),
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
        out.push_str(&if self.not_judged() {
            String::new()
        } else if regressed > 0 {
            format!("REGRESSED: {regressed} of {total} quantities are worse than every row in the window{withheld}\n")
        } else if no_verdict > 0 {
            format!(
                "no verdict: {no_verdict} of {total} quantities are worse than the window and so is the machine under them; nothing the engine's own ({flagged} flagged)\n"
            )
        } else {
            format!("ok: nothing worse than the window ({flagged} flagged{withheld})\n")
        });
        for k in &self.memory_killed {
            out.push_str(&format!(
                "memory: killed under the bound: {}; its own pass stands\n",
                k.describe()
            ));
        }
        if !self.gone.is_empty() {
            out.push_str(&format!(
                "GONE: {} engine cell{} every row of the window holds and this one does not ({}); \
                 a cell taken away is named in gate::TAKEN_AWAY\n",
                self.gone.len(),
                if self.gone.len() == 1 { "" } else { "s" },
                self.gone.join("; ")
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
        for no in self.of_the_row() {
            out.push_str(&no);
            out.push('\n');
        }
        out
    }

    /// The limit the row's mixes ran under fails nothing where it is `asked`.
    fn not_limited_by(&mut self, asked: Option<f64>) {
        self.limited = self.limited.filter(|(secs, _)| Some(*secs) != asked);
    }

    /// What fails the row whatever stands behind it, a line each: a kill, a
    /// cell that measured nothing or not for long enough, less than its run was
    /// asked for, no RocksDB where one should stand, a limit on a pass's length
    /// and a cold cell refused in every rep.
    fn of_the_row(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.killed.is_empty() {
            let which: Vec<String> = self.killed.iter().map(Kill::describe).collect();
            out.push(format!(
                "KILLED: {} pass{} killed under the bound ({}); the row is not the series'",
                self.killed.len(),
                if self.killed.len() == 1 { "" } else { "es" },
                which.join("; ")
            ));
        }
        if !self.empty.is_empty() {
            out.push(format!(
                "EMPTY: {} cell{} measured nothing ({}); the row is not the series'",
                self.empty.len(),
                if self.empty.len() == 1 { "" } else { "s" },
                self.empty.join("; ")
            ));
        }
        if !self.short.is_empty() {
            out.push(format!(
                "SHORT: {} pass{} under the minimum of {} s or with no seconds ({}); the row is not the series'",
                self.short.len(),
                if self.short.len() == 1 { "" } else { "es" },
                crate::run::MIN_PASS_SECS,
                self.short.join("; ")
            ));
        }
        for short in &self.unfinished {
            out.push(format!(
                "UNFINISHED: the row falls short of what its run was asked for: {short}"
            ));
        }
        for why in &self.without_rocksdb {
            out.push(format!("WITHOUT ROCKSDB: {why}"));
        }
        if let Some((limit, cut)) = self.limited {
            out.push(format!(
                "LIMITED: the mixes ran under a limit of {limit} s, which cut {cut} of them; \
                 the row is not the series'"
            ));
        }
        for (arm, size) in &self.cold_refused_every_rep {
            out.push(format!(
                "COLD REFUSED IN EVERY REP: {arm} at {size} keys; the store's or the churn's, \
                 not the host's"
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
                && !crate::run::is_ops(&m.quantity)
                && !crate::run::is_secs(&m.quantity)
                && !crate::run::is_cpu(&m.quantity)
                && !m.samples.is_empty()
        });
        if !sampled && !out.iter().any(|(a, z)| *a == r.arm && *z == r.size) {
            out.push((r.arm.clone(), r.size));
        }
    }
    out
}

/// A floor finding that says the machine is out of band: below the
/// window for every floor but the rungs' own log floors, which are a
/// figure's reference at each rung and would be as many controls again as
/// there are rungs, and above it as well for the seek floors, whose faster
/// side is the host's cache rather than the device.
fn floor_out_of_band(f: &Finding) -> bool {
    is_floor(&f.workload)
        && f.workload != crate::run::WAL_FLOOR_RUNG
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

/// The workloads, arms and quantities the suite no longer measures, by
/// name: a cell of one is not looked for in a row (`gone`), though the
/// window's rows hold it. A change that takes one away names it here, and
/// one no window holds any more is taken out.
/// `supdb-forms` is in no roster, its one setting being every arm's; nor is
/// `supdb-heldnoframes`, which keeps a batch whole and promises more than
/// FASTER it stood beside; and a pass of as many threads as the machine has
/// cores is not made (`run::thread_counts`), which on four cores was the other
/// two.
pub const TAKEN_AWAY: [&str; 4] = [
    "supdb-forms",
    "supdb-heldnoframes",
    "reads_per_s_4t",
    "entries_per_s_4t",
];

/// The cell that asks today what `quantity` of `workload` asked in a banked
/// row, where the cell was renamed when what it holds changed: a series of
/// its own, and the one a row is to hold in the other's place (`gone`).
fn renamed(workload: &str, quantity: &str) -> Option<(String, String)> {
    let was = |w: &str, q: String| Some((w.to_string(), q));
    match (workload, quantity) {
        ("beside", q) => was(crate::run::BESIDE_WORKLOAD, q.into()),
        ("read" | "multi" | "heldout", "p99_us") => {
            was(&format!("{workload}-latency"), quantity.into())
        }
        // A pass on one thread says so.
        ("read" | "multi" | "heldout", q) if q == crate::cells::base(q) => {
            was(workload, format!("{q}_1t"))
        }
        ("snapshot-hold", q) => was(workload, q.replacen("held_", "kept_", 1)),
        ("scan-lag" | crate::run::LAG_BURST, q) => was(workload, q.replacen("_lag", "_upd", 1)),
        _ => None,
    }
    .filter(|(w, q)| (w.as_str(), q.as_str()) != (workload, quantity))
}

/// The one count of a phase that is over the device's reads and not the
/// phase's operations (`run::COUNTS`).
const PER_READ: &str = "read_us_per_io";

/// The engine's cells that every one of a full window's rows holds and
/// `row` does not, by the name they had or have (`renamed`), of the keys and
/// prior counts in `held`: less a phase's records, which are no cell, and
/// what `taken` names. What a held snapshot kept is left out of a rep whose
/// control did not settle, so it is gone where the row holds it of no arm of
/// the engine's at any rung. A wait a device read has none in a phase no
/// read reached the device in: it is not looked for where the row holds the
/// phase's other counts. A memory cell is none either where the row says why
/// (`unheld`).
fn gone(row: &Row, held: &HashMap<CellKey, usize>, taken: &[&str]) -> Vec<String> {
    let have: std::collections::HashSet<(&str, &str, Option<u64>, &str)> = row
        .measurements
        .iter()
        .filter(|m| !m.samples.is_empty())
        .map(|m| (&*m.workload, &*m.arm, m.size, &*m.quantity))
        .collect();
    let kept: std::collections::HashSet<&str> = have
        .iter()
        .filter(|(_, a, _, q)| q.starts_with("kept_") && !is_comparator(a))
        .map(|(_, _, _, q)| *q)
        .collect();
    let is_held = |w: &str, a: &str, z: Option<u64>, q: &str| {
        have.contains(&(w, a, z, q)) || kept.contains(q)
    };
    // The cell, or the count that says its phase read nothing.
    let holds = |w: &str, a: &str, z: Option<u64>, q: &str| {
        is_held(w, a, z, q)
            || q.starts_with(PER_READ)
                && is_held(w, a, z, &q.replacen(PER_READ, "read_bytes_per_op", 1))
    };
    let mut out: Vec<String> = held
        .iter()
        .filter(|((w, a, z, q), n)| {
            **n >= MIN_HISTORY
                && !is_floor(w)
                && !is_comparator(arm_of(a))
                && !crate::run::is_ops(q)
                && !crate::run::is_secs(q)
                && !crate::run::is_cpu(q)
                && !crate::run::is_tail_count(q)
                && ![w, a, q].iter().any(|s| taken.contains(&s.as_str()))
                && !unheld(row, arm_of(a), *z, q)
                && !holds(w, a, *z, q)
                && !renamed(w, q).is_some_and(|(w, q)| holds(&w, a, *z, &q))
        })
        .map(|((w, a, z, q), _)| format!("{w} {q}{}", of_arm_at(a, *z)))
        .collect();
    out.sort();
    out
}

/// Whether a row accounts for lacking a memory cell: the limit killed that
/// arm's memory pass at that rung and it left no cell of any point, or the
/// cell is read from a pass's group and the row reads none of any arm's, as a
/// host that makes no group leaves it.
fn unheld(row: &Row, arm: &str, size: Option<u64>, quantity: &str) -> bool {
    let any = |of: &dyn Fn(&crate::row::Measurement) -> bool| {
        (row.measurements.iter())
            .any(|m| m.workload == crate::memory::WORKLOAD && !m.samples.is_empty() && of(m))
    };
    let killed = (row.memory_killed.iter()).any(|k| k.arm == arm && Some(k.size) == size);
    let of_a_group = |q: &str| OF_A_GROUP.iter().any(|p| q.starts_with(p));
    is_memory(quantity)
        && (killed && !any(&|m| m.arm == arm && m.size == size)
            || of_a_group(quantity) && !any(&|m| of_a_group(&m.quantity)))
}

/// The rows a row is judged against: those of its class (`of_class`) whose
/// passes were held to the minimum its own were, and whose syncs did what its
/// own did (`flushed`). Beside them, how many of the class the first left out,
/// and how many of the rest the second.
fn history<'a>(row: &Row, class: &'a [Row]) -> (Vec<&'a Row>, usize, usize) {
    let (least, syncs) = (minimum(row), flushed(row));
    let mut rows: Vec<&Row> = class.iter().filter(|r| minimum(r) == least).collect();
    let of_its_minimum = rows.len();
    rows.retain(|r| flushed(r) == syncs);
    let left_out = of_its_minimum - rows.len();
    (rows, class.len() - of_its_minimum, left_out)
}

/// Whether a row's syncs had the device flush its cache, which is a part of
/// what each synced commit cost it. One whose mount lists no option is read
/// with those that had not: off Linux every row is such a one, and so is every
/// one from before rows said the mount.
fn flushed(row: &Row) -> bool {
    row.machine.sync_flushes() == Some(true)
}

/// The minimum length the first rows held to one had, in seconds: they record
/// their passes' seconds and not the minimum.
const FIRST_MINIMUM: f64 = 0.1;

/// The least a row's passes lasted, in seconds, or none for a row from before
/// there was a minimum, which records no pass's seconds. A pass past its count
/// writes more, which every pass after it on that store meets, so rows of two
/// minimums read different stores at a small rung.
pub fn minimum(row: &Row) -> Option<f64> {
    let secs = |m: &crate::row::Measurement| crate::run::is_secs(&m.quantity);
    let first = || row.measurements.iter().any(secs).then_some(FIRST_MINIMUM);
    row.min_pass_secs.or_else(first)
}

/// Every row under `runs/<scale>/` in the same class as `row`, except `row`
/// itself, newest last. A missing directory is zero rows, not an error: the
/// first run on a machine has no history and should say so.
fn of_class(row: &Row, runs: &Path) -> io::Result<Vec<Row>> {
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

/// The tuned RocksDB's arms that `row` opened with write buffers other than
/// RocksDB's own and blocks of 4 KiB, under the names the arms have at
/// RocksDB's own buffers and its guide's blocks: every one of them but
/// those the row records at the 64 MiB RocksDB ships
/// (`write_buffer_bytes`). What the buffers were is the row's commit's to
/// say: four of 128 MiB with no flush at a `sync`, or buffers sized to the
/// store, which a row records.
pub(crate) fn small_buffered(row: &Row) -> std::collections::HashSet<String> {
    let shipped = |arm: &str| {
        row.measurements.iter().any(|m| {
            m.arm == arm
                && is_audit(&m.workload)
                && m.quantity == "write_buffer_bytes"
                && m.samples.first() == Some(&(64.0 * 1024.0 * 1024.0))
        })
    };
    row.measurements
        .iter()
        .map(|m| &m.arm)
        .filter(|a| a.starts_with("rocksdb-tuned") || *a == "rocksdb-plain")
        .filter(|a| !shipped(a))
        .cloned()
        .collect()
}

/// The arm whose series each arm of a row belongs to: its own, and of a
/// RocksDB or FASTER arm one of the settings the row says it was opened with
/// (`Row::opened`), so that a change of what an arm is opened with is no
/// move of its rates. A row from before it said them is told apart by its
/// write buffers alone (`small_buffered`).
struct SeriesArms {
    opened: HashMap<String, String>,
}

impl SeriesArms {
    fn of(row: &Row) -> SeriesArms {
        let mut opened: HashMap<String, String> = row.opened.iter().cloned().collect();
        if opened.is_empty() {
            for arm in small_buffered(row) {
                opened.insert(arm, "the buffers its commit set".into());
            }
        }
        SeriesArms { opened }
    }

    fn name(&self, arm: &str) -> String {
        match self.opened.get(arm) {
            Some(with) => format!("{arm}{SERIES_OF}{with}"),
            None => arm.to_string(),
        }
    }
}

/// Between an arm's name and what its series was opened with.
const SERIES_OF: &str = " opened with ";

/// The arm of a series (`SeriesArms::name`).
fn arm_of(series: &str) -> &str {
    series.split(SERIES_OF).next().unwrap_or(series)
}

/// `gate`, of a row that is a part of a run by plan (`scripts/final_rows.py`,
/// which holds it to the arms and the sizes asked of it): a cell of an arm at
/// a rung the row holds nothing of is no cell gone. One gone from an arm and a
/// rung the row ran is, as in any row.
///
/// The limit its mixes ran under fails nothing where it is the one `asked`.
pub fn gate_cut(row: &Row, runs: &Path, asked: Option<f64>) -> io::Result<Report> {
    let mut report = gate(row, runs)?;
    report.not_limited_by(asked);
    report.without_rocksdb = told(crate::cells::rocksdb_unstood(row));
    let ran: std::collections::HashSet<String> = row
        .measurements
        .iter()
        .filter(|m| !m.samples.is_empty())
        .map(|m| of_arm_at(&m.arm, m.size))
        .collect();
    let ran = |cell: &str| ran.iter().any(|r| cell.ends_with(r));
    report.gone.retain(|cell| ran(cell));
    Ok(report)
}

/// A row read alone, with no series behind it.
fn alone(row: &Row) -> Report {
    Report {
        class: row.class(),
        scale: row.scale.as_str(),
        prior_rows: 0,
        other_minimum: 0,
        other_syncs: 0,
        findings: Vec::new(),
        killed: row.killed.clone(),
        memory_killed: row.memory_killed.clone(),
        cold_refused: row.cold_refused.clone(),
        cold_refused_every_rep: every_rep_refused(row),
        empty: empty_phases(row),
        short: short_passes(row),
        gone: Vec::new(),
        unfinished: row.falls_short(),
        without_rocksdb: told(crate::cells::rocksdb_missing(row)),
        limited: row.pass_limit_secs.map(|l| (l, row.cut.len())),
        share: Share::default(),
    }
}

/// What the gate fails a row for whatever stands behind it, in its words: what
/// `bench readme` asks of each row a page names. The limit its mixes ran under
/// is none of it where it is the one `asked`.
pub fn refused_alone(row: &Row, asked: Option<f64>) -> Vec<String> {
    let mut report = alone(row);
    report.not_limited_by(asked);
    report.of_the_row()
}

/// What a row lacks of RocksDB, without the guarantee, which the arm's name
/// tells.
fn told(of: Vec<(crate::row::Guarantee, String)>) -> Vec<String> {
    of.into_iter().map(|(_, why)| why).collect()
}

/// An arm at a rung, as a cell gone ends (`gone`).
fn of_arm_at(arm: &str, size: Option<u64>) -> String {
    let at = size.map_or("no rung".to_string(), |s| s.to_string());
    format!(" of {arm} at {at}")
}

/// The cells of the last `WINDOW` of `rows`, oldest first, that hold each arm
/// at each rung, newest row first.
fn windows<'a>(
    rows: impl DoubleEndedIterator<Item = &'a Row>,
) -> Vec<(CellKey, &'a crate::row::Measurement)> {
    let mut behind: HashMap<(String, Option<u64>), usize> = HashMap::new();
    let mut out = Vec::new();
    for r in rows.rev() {
        let series = SeriesArms::of(r);
        let at = |m: &crate::row::Measurement| (series.name(&m.arm), m.size);
        let holds = |m: &&crate::row::Measurement| judged(m) && !m.samples.is_empty();
        let mut of: std::collections::HashSet<_> =
            r.measurements.iter().filter(holds).map(at).collect();
        of.retain(|k| {
            let n = behind.entry(k.clone()).or_default();
            *n += 1;
            *n <= WINDOW
        });
        for m in r.measurements.iter().filter(holds) {
            let (arm, size) = at(m);
            if of.contains(&(arm.clone(), size)) {
                let k = (m.workload.clone(), arm, size, m.quantity.clone());
                out.push((k, m));
            }
        }
    }
    out
}

pub fn gate(row: &Row, runs: &Path) -> io::Result<Report> {
    let class = of_class(row, runs)?;
    let (all, other_minimum, other_syncs) = history(row, &class);

    // Prior CIs and medians by key.
    let mut prior: HashMap<CellKey, Vec<(f64, f64)>> = HashMap::new();
    let mut prior_med: HashMap<CellKey, Vec<f64>> = HashMap::new();
    for (k, m) in windows(all.iter().copied()) {
        let s = Samples::new(m.samples.clone());
        prior
            .entry(k.clone())
            .or_default()
            .push(s.median_ci(CI_CONF));
        prior_med.entry(k).or_default().push(s.median());
    }
    // Whether a cell is there is no matter of how long a pass lasted or what a
    // sync did, so what a row lacks is read from all of the class's rows.
    let mut held: HashMap<CellKey, usize> = HashMap::new();
    for (k, _) in windows(class.iter()) {
        *held.entry(k).or_default() += 1;
    }

    let series = SeriesArms::of(row);
    let mut findings = Vec::with_capacity(row.measurements.len());
    for m in row.measurements.iter().filter(|m| judged(m)) {
        let Some(up) = higher_is_better(&m.quantity) else {
            return Err(io::Error::other(format!(
                "quantity {:?} has no recorded direction; add it to gate::higher_is_better",
                m.quantity
            )));
        };
        let samples = Samples::new(m.samples.clone());
        let ci = samples.median_ci(CI_CONF);
        let med = samples.median();
        let k = (
            m.workload.clone(),
            series.name(&m.arm),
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
        let (verdict, envelope) = if judged_by_nothing(&m.quantity) {
            (Verdict::Shown, None)
        } else if priors.len() < MIN_HISTORY {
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
    // The third control is the comparators' share (`Share`), counted here
    // before either of the others has withheld a cell.
    let mut share = Share::default();
    for f in &findings {
        if is_floor(&f.workload)
            || !machine_dependent(&f.quantity)
            || matches!(f.verdict, Verdict::Shown | Verdict::InsufficientHistory(_))
        {
            continue;
        }
        let worse = usize::from(f.verdict == Verdict::Regressed);
        if is_comparator(&f.arm) {
            share.comparators += 1;
            share.comparators_worse += worse;
        } else {
            share.engine += 1;
            share.engine_worse += worse;
        }
    }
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
        if host_low
            || share.withholds()
            || shadowed.contains(&(f.workload.clone(), f.quantity.clone()))
        {
            f.verdict = Verdict::NoVerdict;
        }
    }

    Ok(Report {
        prior_rows: all.len().min(WINDOW),
        other_minimum,
        other_syncs,
        findings,
        gone: gone(row, &held, &TAKEN_AWAY),
        share,
        ..alone(row)
    })
}

/// The passes of a row that lasted less than the minimum
/// (`run::MIN_PASS_SECS`) in some rep, by workload, quantity, arm and rung,
/// where the minimum governs the phase (`run::min_pass_governs`); and,
/// in a row that records seconds at all, each rate cell whose window's
/// seconds it does not record (`run::secs_cell`), since a pass that kept
/// no seconds is one nobody can hold to the minimum. A row from before
/// the minimum records no seconds, and is read as it was banked: as the
/// series' history, its passes the counts its rungs set.
pub fn short_passes(row: &Row) -> Vec<String> {
    let at = |size: Option<u64>| size.map_or("no rung".to_string(), |s| s.to_string());
    let mut out = Vec::new();
    let mut secs: std::collections::HashSet<(&str, &str, Option<u64>, &str)> =
        std::collections::HashSet::new();
    for m in &row.measurements {
        if !crate::run::is_secs(&m.quantity) {
            continue;
        }
        secs.insert((&m.workload, &m.arm, m.size, &m.quantity));
        if !crate::run::min_pass_governs(&m.workload) {
            continue;
        }
        for (rep, x) in m.samples.iter().enumerate() {
            if *x < crate::run::MIN_PASS_SECS {
                out.push(format!(
                    "{} {} of {} at {} lasted {x:.4} s in its rep {}",
                    m.workload,
                    m.quantity,
                    m.arm,
                    at(m.size),
                    rep + 1
                ));
            }
        }
    }
    if secs.is_empty() {
        return out;
    }
    for m in &row.measurements {
        // A floor is a count of its own and no pass.
        if m.size.is_none()
            || is_audit(&m.workload)
            || is_floor(&m.workload)
            || m.samples.is_empty()
        {
            continue;
        }
        let Some((w, q)) = crate::run::secs_cell(&m.workload, &m.quantity) else {
            continue;
        };
        if !secs.contains(&(w.as_str(), m.arm.as_str(), m.size, q.as_str())) {
            out.push(format!(
                "{} {} of {} at {} has no {w} {q}",
                m.workload,
                m.quantity,
                m.arm,
                at(m.size)
            ));
        }
    }
    out
}

/// The disk-byte counts a load reads from a counter of the machine's or
/// the process's, which a load that wrote anything reads above zero; the
/// remainder (`fs_bytes_per_byte`) may lie below it. They are judged by
/// nothing (`judged_by_nothing`), so a counter that read none would pass
/// every gate as the best row there is.
pub fn is_byte_count(quantity: &str) -> bool {
    matches!(
        quantity,
        "device_bytes_per_byte" | "handed_bytes_per_byte" | "bytes_on_disk_per_byte"
    )
}

/// Each cell of a row that measured nothing in some rep, by workload,
/// quantity, arm and rung: a phase that did no operation (`run::is_ops`),
/// and a load whose count of bytes read none (`is_byte_count`).
pub fn empty_phases(row: &Row) -> Vec<String> {
    row.measurements
        .iter()
        .filter_map(|m| {
            let why = if crate::run::is_ops(&m.quantity) && m.samples.contains(&0.0) {
                "did no operation"
            } else if is_byte_count(&m.quantity) && m.samples.iter().any(|x| *x <= 0.0) {
                "read no byte"
            } else {
                return None;
            };
            Some(format!(
                "{} {} of {} at {} {why}",
                m.workload,
                m.quantity,
                m.arm,
                m.size.map_or("no rung".to_string(), |s| s.to_string())
            ))
        })
        .collect()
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
            filesystem: None,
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
            memory_killed: vec![],
            cold_refused: vec![],
            cut: vec![],
            pass_limit_secs: None,
            min_pass_secs: None,
            resumptions: vec![],
            keys: Default::default(),
            value_size: crate::run::VALUE_SIZE,
            compress: crate::run::COMPRESS,
            build: String::new(),
            left_out: Vec::new(),
            opened: Vec::new(),
            asked: None,
            commits: Default::default(),
            fresh_process: None,
            rocksdb_keeps: false,
            measurements: vec![m("reads_per_s", "reads/s", reads), m("p99_us", "µs", p99)],
        }
    }

    /// A row that holds fewer reps than its run was asked for is no whole
    /// measurement, whether its cells were judged or not and cut by plan or
    /// not, and one that holds them all is.
    #[test]
    fn a_row_short_of_what_its_run_was_asked_for_ends_4() {
        let (dir, rows) = fixture(MIN_HISTORY);
        let mut new = rows[0].clone();
        new.utc = "20270101T000000Z".into();
        let reps = new.measurements[0].samples.len();
        let mut asked = |reps| {
            new.asked = Some(crate::row::Asked {
                bottom: 10_000,
                top: 10_000,
                reps,
            });
            [gate(&new, &dir), gate_cut(&new, &dir, None)].map(Result::unwrap)
        };
        for r in asked(reps) {
            assert_ne!(r.exit_code(), 4, "{}", r.render());
        }
        for r in asked(reps + 1) {
            assert_eq!(r.exit_code(), 4);
            assert!(r.failed() && r.gone.is_empty());
            let said = r.render();
            assert!(
                said.contains("UNFINISHED: ") && said.contains("reps asked for"),
                "{said}"
            );
        }
    }

    /// A row with LMDB and no RocksDB is no whole row, by the arm's name,
    /// but for one of some arms by plan, and one with a RocksDB that does not
    /// stand for it is none either way.
    #[test]
    fn a_row_without_the_rocksdb_that_stands_ends_4() {
        let (dir, rows) = fixture(MIN_HISTORY);
        let with = |arms: &[&str]| {
            let mut new = rows[0].clone();
            new.utc = "20270101T000000Z".into();
            new.rocksdb_keeps = true;
            for arm in arms {
                let mut m = new.measurements[0].clone();
                m.arm = arm.to_string();
                m.guarantee = crate::row::Guarantee::Durable;
                new.measurements.push(m);
            }
            [gate(&new, &dir), gate_cut(&new, &dir, None)].map(Result::unwrap)
        };
        let ends = |r: &[Report; 2]| r.each_ref().map(|r| r.exit_code() == 4);
        assert_eq!(ends(&with(&["lmdb", "rocksdb-tuned-memtable"])), [false; 2]);
        let none = with(&["lmdb"]);
        assert_eq!(ends(&none), [true, false]);
        let said = none[0].render();
        let why = "holds no rocksdb-tuned-memtable, which stands for RocksDB";
        assert!(
            said.contains("WITHOUT ROCKSDB: ") && said.contains(why),
            "{said}"
        );
        assert_eq!(ends(&with(&["lmdb", "rocksdb-tuned"])), [true; 2]);
    }

    /// A cell of the engine's that every row of a full window holds and the
    /// new row does not fails it, by name. One short of a window, one the
    /// window lacks in a row, a comparator's, a record and one that was
    /// taken away do not.
    #[test]
    fn a_cell_every_row_of_the_window_holds_and_the_new_one_lacks_fails_it() {
        let (dir, rows) = fixture(MIN_HISTORY);
        let mut new = rows[0].clone();
        new.utc = "20270101T000000Z".into();
        assert!(gate(&new, &dir).unwrap().gone.is_empty());
        new.measurements.retain(|m| m.quantity != "p99_us");
        let r = gate(&new, &dir).unwrap();
        assert_eq!(r.gone, ["read p99_us of supdb at 10000"]);
        assert!(r.failed() && !r.regressed());
        assert_eq!(r.exit_code(), 4);
        assert!(
            r.render()
                .contains("GONE: 1 engine cell every row of the window holds and this one does not (read p99_us of supdb at 10000)"),
            "{}",
            r.render()
        );
        // A row cut by plan is held to the arms and the rungs it ran, and to
        // every cell of those.
        let missing = |row: &Row| gate_cut(row, &dir, None).unwrap().gone;
        assert_eq!(missing(&new), ["read p99_us of supdb at 10000"]);
        let mut cut = new.clone();
        for m in &mut cut.measurements {
            m.size = m.size.map(|_| 30_000);
        }
        assert_eq!(gate(&cut, &dir).unwrap().gone.len(), 2);
        assert_eq!(missing(&cut), Vec::<String>::new());
        for m in &mut cut.measurements {
            m.size = m.size.map(|_| 10_000);
            m.arm = "supdb-nocache".into();
        }
        assert_eq!(gate(&cut, &dir).unwrap().gone.len(), 2);
        assert_eq!(missing(&cut), Vec::<String>::new());
        // The limit it was asked with is no failure, and another's is, as
        // one that nobody asked for.
        cut.pass_limit_secs = Some(5.0);
        let limited = |asked| gate_cut(&cut, &dir, asked).unwrap();
        assert!(limited(Some(5.0)).limited.is_none() && !limited(Some(5.0)).failed());
        for asked in [None, Some(6.0)] {
            assert!(limited(asked).limited.is_some() && limited(asked).failed());
        }
        // A cell with no sample in it is not there either.
        new.measurements[0].samples.clear();
        let held = |w: &str, a: &str, q: &str, n: usize| {
            HashMap::from([(
                (w.to_string(), a.to_string(), Some(10_000), q.to_string()),
                n,
            )])
        };
        let gone = |h: &HashMap<CellKey, usize>, t: &[&str]| super::gone(&new, h, t).len();
        let full = MIN_HISTORY;
        assert_eq!(gone(&held("read", "supdb", "reads_per_s", full), &[]), 1);
        assert_eq!(gone(&held("read", "supdb", "p99_us", full), &[]), 1);
        assert_eq!(gone(&held("read", "supdb", "p99_us", full - 1), &[]), 0);
        assert_eq!(gone(&held("read", "lmdb", "p99_us", full), &[]), 0);
        assert_eq!(gone(&held("wal-floor", "floor", "ops_per_s", full), &[]), 0);
        for record in ["ops", "secs", "cpu_us_per_op", "commits"] {
            assert_eq!(
                gone(&held("read", "supdb", record, full), &[]),
                0,
                "{record}"
            );
        }
        for taken in ["read", "supdb", "p99_us"] {
            assert_eq!(gone(&held("read", "supdb", "p99_us", full), &[taken]), 0);
        }
        // A cell renamed is not gone while the row holds it by its new name,
        // of that arm and rung.
        for (was, now) in [
            (("read", "reads_per_s"), ("read", "reads_per_s_1t")),
            (("multi", "p99_us"), ("multi-latency", "p99_us")),
            (("beside", "p99_us"), ("beside-rewrite", "p99_us")),
            (
                ("scan-lag", "entries_per_s_lag10pct"),
                ("scan-lag", "entries_per_s_upd10pct"),
            ),
        ] {
            let mut row = new.clone();
            let h = held(was.0, "supdb", was.1, full);
            let m = &mut row.measurements[0];
            (m.workload, m.quantity) = (now.0.into(), now.1.into());
            (m.arm, m.size, m.samples) = ("supdb".into(), Some(10_000), vec![1.0]);
            assert_eq!(super::gone(&row, &h, &[]).len(), 0, "{was:?}");
            row.measurements[0].size = Some(30_000);
            assert_eq!(super::gone(&row, &h, &[]).len(), 1, "{was:?}");
        }
        assert_eq!(renamed("read", "reads_per_s_3t"), None);
        assert_eq!(renamed("scan", "entries_per_s"), None);
        assert_eq!(gone(&held("scan", "supdb", "entries_per_s", full), &[]), 1);
        // A wait a read is gone with the phase's counts, and not where no
        // read was made.
        let h = held("scan-lag", "supdb", "read_us_per_io_lag10pct", full);
        assert_eq!(super::gone(&new, &h, &[]).len(), 1);
        for (q, left) in [
            ("read_bytes_per_op", 1),
            ("read_bytes_per_op_lag10pct", 0),
            // By the name the phase has now, and of that phase alone.
            ("read_bytes_per_op_upd10pct", 0),
            ("read_bytes_per_op_upd100pct", 1),
        ] {
            let mut row = new.clone();
            let m = &mut row.measurements[0];
            (m.workload, m.quantity) = ("scan-lag".into(), q.into());
            (m.arm, m.size, m.samples) = ("supdb".into(), Some(10_000), vec![0.0]);
            assert_eq!(super::gone(&row, &h, &[]).len(), left, "{q}");
        }
        // A snapshot's bytes are left out of a rep, and are gone with the last.
        let h = held("snapshot-hold", "supdb", "held_disk_bytes_per_byte", full);
        let mut row = new.clone();
        assert_eq!(super::gone(&row, &h, &[]).len(), 1);
        for (arm, left) in [("lmdb", 1), ("supdb-ingest", 0)] {
            let m = &mut row.measurements[0];
            (m.workload, m.quantity) = ("snapshot-hold".into(), "kept_disk_bytes_per_byte".into());
            (m.arm, m.size, m.samples) = (arm.into(), Some(30_000), vec![1.0]);
            assert_eq!(super::gone(&row, &h, &[]).len(), left, "{arm}");
        }
        let (short, rows) = fixture(MIN_HISTORY - 1);
        let mut new = rows[0].clone();
        new.utc = "20270101T000000Z".into();
        new.measurements.pop();
        assert!(gate(&new, &short).unwrap().gone.is_empty());
        for d in [dir, short] {
            let _ = std::fs::remove_dir_all(d);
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

    /// A run taken in parts leaves rows of one class that hold different
    /// arms: each cell has the last ten rows that hold its arm at its rung
    /// behind it, and no row past those.
    #[test]
    fn a_cells_window_is_of_the_rows_that_hold_its_arm_at_its_rung() {
        let (dir, _) = fixture(0);
        let part = |n: usize, arm: &str, size: u64, rate: f64| {
            let mut r = row(
                &format!("202601{:02}T{:02}0000Z", n / 24 + 1, n % 24),
                4,
                [rate; 5],
                [5.0; 5],
            );
            for m in &mut r.measurements {
                (m.arm, m.size) = (arm.into(), Some(size));
            }
            r
        };
        // The oldest is past the window, and its rate would widen the band.
        part(0, "supdb", 10_000, 1.0).write(&dir).unwrap();
        for i in 0..WINDOW {
            for (k, (arm, size)) in [
                ("supdb", 10_000),
                ("supdb-nocache", 10_000),
                ("supdb", 30_000),
            ]
            .into_iter()
            .enumerate()
            {
                let rate = 100.0 * (k + 1) as f64;
                part(3 * i + k + 1, arm, size, rate).write(&dir).unwrap();
            }
        }
        let of = |arm: &str, size: u64, rate: f64| {
            let r = gate(&part(60, arm, size, rate), &dir).unwrap();
            assert!(r.findings.iter().all(|f| f.prior_rows == WINDOW), "{arm}");
            r
        };
        assert!(!of("supdb", 10_000, 100.0).regressed());
        assert!(of("supdb", 10_000, 50.0).regressed());
        assert!(of("supdb-nocache", 10_000, 100.0).regressed());
        assert!(of("supdb", 30_000, 200.0).regressed());
        // A cell all ten of those hold is gone, whatever the others lack.
        let mut lacks = part(60, "supdb-nocache", 10_000, 200.0);
        lacks.measurements.retain(|m| m.quantity != "p99_us");
        let gone = gate_cut(&lacks, &dir, None).unwrap().gone;
        assert_eq!(gone, ["read p99_us of supdb-nocache at 10000"]);
        std::fs::remove_dir_all(&dir).unwrap();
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
                &format!("202601{:02}T000000Z", i + 1),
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
                memory_killed: vec![],
                cold_refused: vec![],
                cut: vec![],
                pass_limit_secs: None,
                min_pass_secs: None,
                resumptions: vec![],
                keys: Default::default(),
                value_size: crate::run::VALUE_SIZE,
                compress: crate::run::COMPRESS,
                build: String::new(),
                left_out: Vec::new(),
                opened: Vec::new(),
                asked: None,
                commits: Default::default(),
                fresh_process: None,
                rocksdb_keeps: false,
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
        for i in 0..WINDOW {
            build(&format!("202601{:02}T000000Z", i + 1), 100.0, 80.0, 40.0)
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

    /// The log floor at the sitting's start is the gate's word on the host's
    /// device; the rungs' own is a figure's reference, which below its window
    /// is shown and withholds no arm's verdict.
    #[test]
    fn a_rungs_log_floor_is_no_control_over_the_host() {
        for (name, control) in [("wal-floor", true), ("wal-floor-rung", false)] {
            let (dir, _) = fixture(WINDOW);
            let log = |v: f64| floor(name, "ops_per_s", "ops/s", v);
            for (i, path) in std::fs::read_dir(dir.join("quick")).unwrap().enumerate() {
                let path = path.unwrap().path();
                let mut r = Row::read(&path).unwrap();
                r.measurements.push(log(1e6 + i as f64));
                std::fs::write(&path, serde_json::to_string(&r).unwrap()).unwrap();
            }
            let mut new = row("20260201T000000Z", 4, [50.0; 5], [5.0; 5]);
            new.measurements.push(log(1e5));
            let rep = gate(&new, &dir).unwrap();
            let text = rep.render();
            assert_eq!(rep.regressed(), !control, "{name}\n{text}");
            assert_eq!(text.contains("OUT OF BAND"), control, "{name}\n{text}");
            let _ = std::fs::remove_dir_all(&dir);
        }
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
                memory_killed: vec![],
                cold_refused: vec![],
                cut: vec![],
                pass_limit_secs: None,
                min_pass_secs: None,
                resumptions: vec![],
                keys: Default::default(),
                value_size: crate::run::VALUE_SIZE,
                compress: crate::run::COMPRESS,
                build: String::new(),
                left_out: Vec::new(),
                opened: Vec::new(),
                asked: None,
                commits: Default::default(),
                fresh_process: None,
                rocksdb_keeps: false,
                measurements: vec![q("supdb", 100.0), q("lmdb", lmdb)],
            }
        };
        for i in 0..WINDOW {
            build(&format!("202601{:02}T000000Z", i + 1), 80.0)
                .write(&dir)
                .unwrap();
        }
        let rep = gate(&build("20260201T000000Z", 40.0), &dir).unwrap();
        let text = rep.render();
        assert!(!rep.regressed(), "{text}");
        assert_eq!(rep.comparators_low().len(), 1, "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What an arm holds is shown and judged by nothing, and a kill in the
    /// memory pass is named and fails nothing: every other cell is judged
    /// as it was.
    #[test]
    fn a_kill_in_the_memory_pass_is_named_and_fails_nothing() {
        let dir = fixture_with_control(WINDOW);
        let held = |v: f64| Measurement {
            workload: crate::memory::WORKLOAD.into(),
            arm: "supdb".into(),
            guarantee: Guarantee::Durable,
            size: Some(10_000),
            quantity: "anon_peak_bytes_mix".into(),
            unit: "bytes".into(),
            samples: vec![v; 5],
        };
        let kill = crate::row::Kill {
            arm: "supdb".into(),
            size: 10_000,
            rep: 1,
            after_phase: Some("memory_load".into()),
            rss_bytes: None,
            cache_bytes: None,
            shared_bytes: None,
            utc: "u".into(),
            retaken: false,
            memory: true,
        };
        let mut rows: Vec<std::path::PathBuf> = (std::fs::read_dir(dir.join("quick")).unwrap())
            .map(|e| e.unwrap().path())
            .collect();
        rows.sort();
        for path in &rows {
            let mut r = Row::read(path).unwrap();
            r.measurements.push(held(1e6));
            std::fs::write(path, serde_json::to_string(&r).unwrap()).unwrap();
        }
        let mut worse = with_control(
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
        let lost = worse.clone();
        worse.measurements.push(held(5e6));
        worse.memory_killed = vec![kill.clone()];
        let rep = gate(&worse, &dir).unwrap();
        let text = rep.render();
        assert!(!rep.failed(), "{text}");
        let said = "memory: killed under the bound: supdb in its memory pass at rep 1 of 10000 \
                    keys after its load; its own pass stands";
        assert!(text.contains(said), "{text}");
        assert!(!text.contains("KILLED"), "{text}");
        // Killed in every rep, it leaves no cell, and the kill says why.
        let mut every = lost.clone();
        every.memory_killed = vec![kill];
        let rep = gate(&every, &dir).unwrap();
        assert!(!rep.failed(), "{}", rep.render());
        assert!(rep.render().contains(said), "{}", rep.render());
        // A cell lost with no kill is a pass that did not run.
        let rep = gate(&lost, &dir).unwrap();
        assert!(rep.failed(), "{}", rep.render());
        assert_eq!(rep.gone, ["memory anon_peak_bytes_mix of supdb at 10000"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cell of memory a row lacks is accounted for by a kill of that arm at
    /// that rung which left none of its cells, and a reading of a pass's group
    /// by a row that has one of no arm. Any other is gone.
    #[test]
    fn a_memory_cell_is_gone_but_where_the_row_says_why() {
        let base = {
            let mut r = row("20260201T000000Z", 4, [1.0; 5], [1.0; 5]);
            r.measurements.clear();
            r
        };
        let (anon, cache) = ("anon_peak_bytes_load", "cache_bytes_load");
        let cell = |arm: &str, size: u64, q: &str| Measurement {
            workload: crate::memory::WORKLOAD.into(),
            arm: arm.into(),
            guarantee: Guarantee::Durable,
            size: Some(size),
            quantity: q.into(),
            unit: "B".into(),
            samples: vec![1.0; 5],
        };
        let kill = |arm: &str, size: u64| crate::row::Kill {
            arm: arm.into(),
            size,
            rep: 1,
            after_phase: None,
            rss_bytes: None,
            cache_bytes: None,
            shared_bytes: None,
            utc: "u".into(),
            retaken: false,
            memory: true,
        };
        let left_of = |qs: &[&str], has: Vec<Measurement>, killed: Vec<crate::row::Kill>| {
            let held: HashMap<CellKey, usize> = (qs.iter())
                .map(|q| {
                    let w = crate::memory::WORKLOAD.to_string();
                    ((w, "supdb".into(), Some(10_000), q.to_string()), WINDOW)
                })
                .collect();
            let mut r = base.clone();
            r.measurements = has;
            r.memory_killed = killed;
            super::gone(&r, &held, &[]).len()
        };
        let left = |has, killed| left_of(&[anon, cache], has, killed);
        let both = |a: &str, z: u64| vec![cell(a, z, anon), cell(a, z, cache)];
        assert_eq!(left(both("supdb", 10_000), vec![]), 0);
        // The arm's own kill at the rung, and no other.
        let others = both("lmdb", 10_000);
        assert_eq!(left(others.clone(), vec![kill("supdb", 10_000)]), 0);
        assert_eq!(left(others.clone(), vec![kill("lmdb", 10_000)]), 2);
        assert_eq!(left(others.clone(), vec![kill("supdb", 30_000)]), 2);
        assert_eq!(left(others, vec![]), 2);
        // A rep that lived held the point, or lost it for another reason.
        let half = vec![cell("supdb", 10_000, "anon_peak_bytes_mix")];
        assert_eq!(left(half, vec![kill("supdb", 10_000)]), 1);
        // The page cache of no arm, and of another.
        assert_eq!(left(vec![cell("supdb", 10_000, anon)], vec![]), 0);
        let some = vec![cell("supdb", 10_000, anon), cell("lmdb", 10_000, cache)];
        assert_eq!(left(some, vec![]), 1);
        assert_eq!(left(vec![], vec![]), 1);
        // The memory files are of the group the page cache is.
        let files = |has| left_of(&["shmem_bytes_load"], has, vec![]);
        assert_eq!(files(vec![cell("supdb", 10_000, anon)]), 0);
        assert_eq!(files(both("supdb", 10_000)), 1);
    }

    /// A row that carries a kill fails the gate, a kill kept from a rep
    /// cut and taken again as much as one of the rep that stood, however
    /// its cells read against a window they are within; each kill is
    /// named, and the same row without its kills passes.
    /// A row with a phase that did no operation in a rep fails the gate as
    /// a killed one does, named; the same phase that did some passes, and
    /// its count is judged by nothing.
    #[test]
    fn a_row_with_a_phase_of_no_operation_fails_the_gate() {
        let dir = fixture_with_control(WINDOW);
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
        let ops = |samples: Vec<f64>| Measurement {
            workload: "read".into(),
            arm: "supdb".into(),
            guarantee: Guarantee::Durable,
            size: Some(10_000),
            quantity: "ops_3t".into(),
            unit: "ops".into(),
            samples,
        };
        let mut did = clean.clone();
        did.measurements.push(ops(vec![10_000.0; 5]));
        let rep = gate(&did, &dir).unwrap();
        assert!(!rep.failed(), "{}", rep.render());
        let mut none = clean.clone();
        none.measurements
            .push(ops(vec![10_000.0, 10_000.0, 0.0, 10_000.0, 10_000.0]));
        let rep = gate(&none, &dir).unwrap();
        let text = rep.render();
        assert!(rep.failed(), "{text}");
        assert!(
            text.contains(
                "EMPTY: 1 cell measured nothing (read ops_3t of supdb at 10000 did no operation)"
            ),
            "{text}"
        );
        // A load's count of bytes that read none fails the row the same
        // way, each of the three; the remainder below zero does not.
        for q in [
            "device_bytes_per_byte",
            "handed_bytes_per_byte",
            "bytes_on_disk_per_byte",
            "fs_bytes_per_byte",
        ] {
            let mut zero = clean.clone();
            zero.measurements.retain(|m| m.quantity != q);
            zero.measurements.push(Measurement {
                workload: "load".into(),
                arm: "lmdb".into(),
                guarantee: Guarantee::Durable,
                size: Some(10_000),
                quantity: q.into(),
                unit: "B/B".into(),
                samples: vec![
                    1.2,
                    1.2,
                    if q == "fs_bytes_per_byte" { -0.1 } else { 0.0 },
                    1.2,
                    1.2,
                ],
            });
            let rep = gate_cut(&zero, &dir, None).unwrap();
            let text = rep.render();
            assert_eq!(rep.failed(), is_byte_count(q), "{q}: {text}");
            assert_eq!(
                text.contains(&format!("load {q} of lmdb at 10000 read no byte")),
                is_byte_count(q),
                "{text}"
            );
        }
    }

    #[test]
    fn a_row_with_a_kill_fails_the_gate_a_retaken_reps_included() {
        let dir = fixture_with_control(WINDOW);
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
            shared_bytes: None,
            utc: "u".into(),
            retaken,
            memory: false,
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
        let dir = fixture_with_control(WINDOW);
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

    /// The disk-byte quantities are shown and judged by nothing: a row
    /// whose device bytes, their parts and its bytes on disk all lie far
    /// past every prior row's, either way, reads them `Shown` and passes,
    /// and a rate beside them is still judged.
    #[test]
    fn disk_bytes_are_shown_and_judged_by_nothing() {
        let dir = fixture_with_control(WINDOW);
        let disk = |q: &str, v: f64| Measurement {
            workload: "load".into(),
            arm: "supdb".into(),
            guarantee: Guarantee::Durable,
            size: Some(10_000),
            quantity: q.into(),
            unit: "B/B".into(),
            samples: vec![v; 5],
        };
        let qs = [
            "device_bytes_per_byte",
            "handed_bytes_per_byte",
            "fs_bytes_per_byte",
            "bytes_on_disk_per_byte",
        ];
        for p in std::fs::read_dir(dir.join("quick")).unwrap() {
            let p = p.unwrap().path();
            let mut r = Row::read(&p).unwrap();
            r.measurements.extend(qs.iter().map(|q| disk(q, 1.5)));
            std::fs::remove_file(&p).unwrap();
            r.write(&dir).unwrap();
        }
        for v in [15.0, 0.15] {
            let mut r = with_control(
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
            r.measurements.extend(qs.iter().map(|q| disk(q, v)));
            let rep = gate(&r, &dir).unwrap();
            for q in qs {
                assert!(judged_by_nothing(q));
                let f = rep.findings.iter().find(|f| f.quantity == q).unwrap();
                assert_eq!(f.verdict, Verdict::Shown, "{q} at {v}");
            }
            assert!(!rep.failed(), "{}", rep.render());
        }
        assert!(!judged_by_nothing("reads_per_s"));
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
        let dir = fixture_with_control(WINDOW);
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

    /// The control in band is the case the gate exists for.
    #[test]
    fn a_regression_on_a_machine_in_band_still_fails() {
        let dir = fixture_with_control(WINDOW);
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
        let dir = fixture_with_control(WINDOW);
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
        let (dir, _) = fixture(WINDOW);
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
        let (dir, _) = fixture(WINDOW);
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
        let (dir, _) = fixture(WINDOW);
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
        let (dir, _) = fixture(WINDOW);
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
        let (dir, priors) = fixture(WINDOW);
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
        assert!(rep.not_judged());
        let text = rep.render();
        assert!(
            text.ends_with(
                &format!("not judged: 2 prior rows of this class, the window is 10 (2 quantities, no engine cell held to a band): \
                 no verdict on {} for want of 8 more\n", new.class())
            ),
            "{text}"
        );
        assert!(!text.contains("ok:"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A class one row short of the window is not judged, whatever the row
    /// reads, and says so in its last line; with the window whole the same
    /// row is worse. No row is held to fewer rows than the window.
    #[test]
    fn a_class_short_of_the_window_is_not_judged_and_does_not_read_ok() {
        let wild = || {
            row(
                "20260201T000000Z",
                4,
                [10.0, 10.0, 10.0, 10.0, 10.0],
                [50.0, 50.0, 50.0, 50.0, 50.0],
            )
        };
        let (dir, _) = fixture(WINDOW - 1);
        let rep = gate(&wild(), &dir).unwrap();
        let text = rep.render();
        assert!(rep.not_judged() && !rep.failed(), "{text}");
        assert!(
            text.contains("not judged: 9 prior rows of this class, the window is 10"),
            "{text}"
        );
        assert!(
            !text.contains("ok:") && !text.contains("REGRESSED"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(dir);
        let (dir, _) = fixture(WINDOW);
        let rep = gate(&wild(), &dir).unwrap();
        assert!(!rep.not_judged() && rep.regressed(), "{}", rep.render());
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!(MIN_HISTORY, WINDOW);
    }

    /// The comparators' share: a row whose engine cells are worse than
    /// their windows in no larger a share than its comparators' cells are
    /// is the machine's, and gives the engine no verdict, the cells
    /// listed; one engine cell more worse, past the comparators' share,
    /// and the verdict stands on every cell no other control explains.
    #[test]
    fn the_comparators_share_withholds_the_engines_verdict_and_no_more() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "supdb-bench-gate-share-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // Four workloads, an arm and a comparator in each: the cells are
        // (workload, arm) and the values a workload's.
        const W: [&str; 4] = ["read", "scan", "load", "ycsb"];
        let build = |utc: &str, supdb: [f64; 4], lmdb: [f64; 4]| {
            let q = |wl: &str, arm: &str, v: f64| Measurement {
                workload: wl.into(),
                arm: arm.into(),
                guarantee: Guarantee::Durable,
                size: Some(10_000),
                quantity: "ops_per_s".into(),
                unit: "ops/s".into(),
                samples: vec![v, v * 1.01, v * 0.99, v, v * 1.005],
            };
            let mut r = row(utc, 4, [100.0; 5], [5.0; 5]);
            r.measurements.clear();
            for (i, wl) in W.iter().enumerate() {
                r.measurements.push(q(wl, "supdb", supdb[i]));
                r.measurements.push(q(wl, "lmdb", lmdb[i]));
            }
            r
        };
        for i in 0..WINDOW {
            build(
                &format!("202601{:02}T000000Z", i + 1),
                [100.0; 4],
                [80.0; 4],
            )
            .write(&dir)
            .unwrap();
        }
        // The engine's read falls, and the comparator's scan: one cell of
        // four on each side, in different workloads, so no comparator
        // shadows the engine's cell.
        let new = build(
            "20260201T000000Z",
            [60.0, 100.0, 100.0, 100.0],
            [80.0, 50.0, 80.0, 80.0],
        );
        let rep = gate_cut(&new, &dir, None).unwrap();
        let text = rep.render();
        assert_eq!(
            rep.share,
            Share {
                engine_worse: 1,
                engine: 4,
                comparators_worse: 1,
                comparators: 4
            },
            "{text}"
        );
        assert!(!rep.regressed() && !rep.failed(), "{text}");
        // A verdict withheld is no pass: the gate's answer is its own.
        assert!(rep.withheld() && !rep.not_judged(), "{text}");
        assert_eq!(rep.exit_code(), 3, "{text}");
        assert!(
            text.contains(
                "no verdict: 1 of 4 comparator cells below their windows, 1 of 4 engine cells"
            ),
            "{text}"
        );
        // The engine's cell is still there to be read, by name.
        assert!(
            text.lines()
                .any(|l| l.contains("no verdict") && l.contains("read") && l.contains("supdb")),
            "{text}"
        );
        assert!(!text.contains("ok:"), "{text}");
        // Two engine cells of four against one comparator cell of four:
        // past the machine's share, and both fail.
        let new = build(
            "20260201T000000Z",
            [60.0, 100.0, 60.0, 100.0],
            [80.0, 50.0, 80.0, 80.0],
        );
        let rep = gate_cut(&new, &dir, None).unwrap();
        let text = rep.render();
        assert!(rep.regressed(), "{text}");
        assert_eq!(rep.exit_code(), 1, "{text}");
        assert!(text.contains("REGRESSED: 2 of 8 quantities"), "{text}");
        // With no comparator below its window the share withholds nothing,
        // however few the engine's cells worse.
        let new = build("20260201T000000Z", [60.0, 100.0, 100.0, 100.0], [80.0; 4]);
        let rep = gate_cut(&new, &dir, None).unwrap();
        assert!(
            rep.regressed() && !rep.share.withholds(),
            "{}",
            rep.render()
        );
        // And a row with no cell worse on either side withholds nothing,
        // nor does one with no comparator cell at all, whatever the
        // engine's share.
        assert!(!Share::default().withholds());
        assert!(!Share {
            engine_worse: 1,
            engine: 4,
            comparators_worse: 0,
            comparators: 0
        }
        .withholds());
        let level = build("20260201T000000Z", [100.0; 4], [80.0; 4]);
        let rep = gate_cut(&level, &dir, None).unwrap();
        let text = rep.render();
        assert!(
            !rep.share.withholds() && !text.lines().any(|l| l.starts_with("no verdict:")),
            "{text}"
        );
        assert!(text.contains("ok: nothing worse than the window"), "{text}");
        assert_eq!(rep.exit_code(), 0, "{text}");
        assert!(!rep.withheld(), "{text}");
        // A row whose engine cells have no window is not judged, though
        // its comparators have one and read within theirs: the windows
        // here hold the comparators' cells alone.
        let only = std::env::temp_dir().join(format!(
            "supdb-bench-gate-share-only-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&only);
        for i in 0..WINDOW {
            let mut r = build(
                &format!("202601{:02}T000000Z", i + 1),
                [100.0; 4],
                [80.0; 4],
            );
            r.measurements.retain(|m| m.arm == "lmdb");
            r.write(&only).unwrap();
        }
        let rep = gate_cut(&level, &only, None).unwrap();
        let text = rep.render();
        assert!(rep.not_judged() && !rep.failed(), "{text}");
        assert_eq!(rep.exit_code(), 3, "{text}");
        assert!(
            text.contains("not judged: 10 prior rows of this class") && !text.contains("ok:"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&only);
        // A comparator below its window with no engine cell worse is
        // nothing to withhold, and the report does not say it withheld.
        let comparator = build("20260201T000000Z", [100.0; 4], [80.0, 50.0, 80.0, 80.0]);
        let rep = gate_cut(&comparator, &dir, None).unwrap();
        let text = rep.render();
        assert!(
            !rep.share.withholds() && !text.lines().any(|l| l.starts_with("no verdict:")),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn another_class_is_not_history() {
        let (dir, _) = fixture(WINDOW);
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
        let (dir, _) = fixture(WINDOW);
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
        for i in 0..WINDOW {
            ids(&format!("20260110T{i:02}0000Z"), slow)
                .write(&dir)
                .unwrap();
        }
        let rep = gate(&first, &dir).unwrap();
        assert_eq!(rep.prior_rows, WINDOW);
        assert!(!rep.regressed());
        let worse = ids("20260202T000000Z", [1.0, 1.01, 0.99, 1.0, 1.02]);
        let rep = gate(&worse, &dir).unwrap();
        assert_eq!(rep.prior_rows, WINDOW);
        assert!(rep.regressed());
        // And a numbered row sees the numbered rows, not the rows of ids.
        let numbered = row(
            "20260203T000000Z",
            4,
            [100.0, 101.0, 99.5, 100.2, 100.8],
            [5.0, 5.1, 5.0, 5.2, 4.9],
        );
        let rep = gate(&numbered, &dir).unwrap();
        assert_eq!(rep.prior_rows, WINDOW);
        assert!(!rep.regressed());
        // Each shape's history is its own rows and no more: twenty rows
        // stand under the directory, ten of each.
        assert_eq!(of_class(&numbered, &dir).unwrap().len(), WINDOW);
        assert_eq!(of_class(&first, &dir).unwrap().len(), WINDOW);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A row is judged by the rows of its own minimum alone: ten of another
    /// are no window, however bad the row, and the gate says so, how many it
    /// wants, and neither passes nor fails it. A row that records seconds and
    /// no minimum had the first one, and one that records neither had none.
    #[test]
    fn a_row_of_another_minimum_is_not_history() {
        let held = |mut r: Row, said: Option<f64>| {
            let mut m = r.measurements[0].clone();
            (m.quantity, m.unit) = ("secs".into(), "s".into());
            m.samples = vec![crate::run::MIN_PASS_SECS; 5];
            r.measurements.push(m);
            r.min_pass_secs = said;
            r
        };
        // By what the row says, or by what it is read as.
        const LONGER: Option<f64> = Some(0.2);
        let of = |r: Row, min: Option<f64>| match min {
            None => r,
            Some(m) if m == FIRST_MINIMUM => held(r, None),
            _ => held(r, min),
        };
        let bad = row("20260201T000000Z", 4, [10.0; 5], [50.0; 5]);
        assert_eq!(minimum(&held(bad.clone(), Some(0.0))), Some(0.0));
        let now = Some(crate::run::MIN_PASS_SECS);
        assert_eq!(minimum(&held(bad.clone(), now)), now);
        assert_eq!(now, Some(FIRST_MINIMUM));
        let first = Some(FIRST_MINIMUM);
        for (own, other) in [
            (first, None),
            (None, first),
            (first, LONGER),
            (LONGER, first),
        ] {
            let new = of(bad.clone(), own);
            assert_eq!(minimum(&new), own);
            let (dir, rows) = fixture(0);
            assert!(rows.is_empty());
            let write = |min: Option<f64>, n: usize, month: u32| {
                for i in 0..n {
                    let utc = format!("2026{month:02}10T{i:02}0000Z");
                    let good = row(&utc, 4, [100.0, 101.0, 99.0, 100.5, 100.0], [5.0; 5]);
                    of(good, min).write(&dir).unwrap();
                }
            };
            write(other, WINDOW, 1);
            let judge = || {
                [gate(&new, &dir), gate_cut(&new, &dir, None)]
                    .map(|r| r.unwrap())
                    .map(|r| (r.exit_code(), r.prior_rows, r.other_minimum, r.render()))
            };
            for (code, prior, other, text) in judge() {
                assert_eq!((code, prior, other), (3, 0, WINDOW), "{text}");
                assert!(text.contains("left out: 10 rows of this class"), "{text}");
                assert!(
                    text.contains("no verdict on x86_64/")
                        && text.ends_with("for want of 10 more\n"),
                    "{text}"
                );
                assert!(!text.contains("ok:"), "{text}");
            }
            // One short of a window of its own, and then a window.
            write(own, WINDOW - 1, 2);
            for (code, prior, _, text) in judge() {
                assert_eq!((code, prior), (3, WINDOW - 1), "{text}");
                assert!(text.ends_with("for want of 1 more\n"), "{text}");
            }
            of(row("20260301T000000Z", 4, [100.0; 5], [5.0; 5]), own)
                .write(&dir)
                .unwrap();
            for (code, prior, other, text) in judge() {
                assert_eq!((code, prior, other), (1, WINDOW, WINDOW), "{text}");
                assert!(!text.contains("not judged"), "{text}");
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A row is judged by the rows whose syncs did what its own did: ten of
    /// the other kind are no window, however bad the row, and the gate says so.
    /// One that lists no option of its mount is read with those whose syncs
    /// flushed nothing, and one of another minimum too is counted once.
    #[test]
    fn a_row_whose_syncs_did_otherwise_is_not_history() {
        let flush = [Some("ext4 rw,relatime"), Some("xfs rw")];
        let bare = [
            Some("ext4 rw,nobarrier,discard"),
            Some("ext4 rw,barrier=0"),
            Some("apfs"),
            None,
        ];
        let on = |mut r: Row, mount: Option<&str>| {
            r.machine.filesystem = mount.map(str::to_string);
            r
        };
        let bad = row("20260201T000000Z", 4, [10.0; 5], [50.0; 5]);
        for (own, alike, other) in [
            (flush[0], &flush[..], &bare[..]),
            (flush[1], &flush[..], &bare[..]),
            (bare[0], &bare[..], &flush[..]),
            (bare[2], &bare[..], &flush[..]),
            (bare[3], &bare[..], &flush[..]),
        ] {
            let new = on(bad.clone(), own);
            let (dir, rows) = fixture(0);
            assert!(rows.is_empty());
            let write = |mounts: &[Option<&str>], n: usize, month: u32| {
                for (i, mount) in mounts.iter().cycle().take(n).enumerate() {
                    let utc = format!("2026{month:02}10T{i:02}0000Z");
                    let good = row(&utc, 4, [100.0, 101.0, 99.0, 100.5, 100.0], [5.0; 5]);
                    on(good, *mount).write(&dir).unwrap();
                }
            };
            let judge = || {
                let r = gate(&new, &dir).unwrap();
                let left_out = (r.other_minimum, r.other_syncs);
                (r.exit_code(), r.prior_rows, left_out, r.render())
            };
            write(other, WINDOW, 1);
            let (code, prior, left_out, text) = judge();
            let wants = (3, 0, (0, WINDOW));
            assert_eq!((code, prior, left_out), wants, "{own:?}: {text}");
            let said = "left out: 10 rows of this class, by whether a sync flushed";
            assert!(text.contains(said), "{own:?}: {text}");
            write(alike, WINDOW - 1, 2);
            let (code, prior, _, text) = judge();
            assert_eq!((code, prior), (3, WINDOW - 1), "{own:?}: {text}");
            write(&[own], 1, 3);
            let (code, prior, left_out, text) = judge();
            let wants = (1, WINDOW, (0, WINDOW));
            assert_eq!((code, prior, left_out), wants, "{own:?}: {text}");
            let mut both = on(row("20260410T000000Z", 4, [100.0; 5], [5.0; 5]), other[0]);
            both.min_pass_secs = Some(0.2);
            both.write(&dir).unwrap();
            let (_, prior, left_out, text) = judge();
            assert_eq!((prior, left_out), (WINDOW, (1, WINDOW)), "{own:?}: {text}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A cell the row lacks is named where every row of the class's window
    /// holds it, whatever minimum they had: ten of another give the cells the
    /// row has no band, and the one it lacks is gone.
    #[test]
    fn a_cell_gone_is_looked_for_in_rows_of_every_minimum() {
        let (dir, rows) = fixture(WINDOW);
        let mut new = rows[0].clone();
        new.utc = "20270101T000000Z".into();
        new.min_pass_secs = Some(FIRST_MINIMUM);
        let whole = gate(&new, &dir).unwrap();
        assert_eq!((whole.prior_rows, whole.other_minimum), (0, WINDOW));
        assert!(whole.gone.is_empty(), "{:?}", whole.gone);
        assert_eq!(whole.exit_code(), 3);
        new.measurements.retain(|m| m.quantity != "p99_us");
        let r = gate(&new, &dir).unwrap();
        assert_eq!(r.gone, ["read p99_us of supdb at 10000"]);
        let none = |f: &Finding| f.verdict == Verdict::InsufficientHistory(0);
        assert!(!r.findings.is_empty() && r.findings.iter().all(none));
        assert_eq!(r.exit_code(), 4);
        // The window is of both kinds together, the newest ten: one of them
        // that lacks the cell, of the row's own minimum, and none is gone.
        let mut last = new.clone();
        last.utc = "20260601T000000Z".into();
        last.write(&dir).unwrap();
        assert!(gate(&new, &dir).unwrap().gone.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// What a row wants before it is judged is counted from the engine's cell
    /// with the most rows behind it: no floor's, no comparator's and none with
    /// fewer.
    #[test]
    fn what_a_row_wants_is_of_the_engines_nearest_cell() {
        let (dir, _) = fixture(4);
        let mut r = gate(&row("20260201T000000Z", 4, [10.0; 5], [50.0; 5]), &dir).unwrap();
        assert_eq!(r.wants(), WINDOW - 4);
        r.findings[1].verdict = Verdict::InsufficientHistory(6);
        assert_eq!(r.wants(), WINDOW - 6);
        for (workload, arm) in [("read", "lmdb"), ("page-floor", "floor")] {
            let mut f = r.findings[0].clone();
            (f.workload, f.arm) = (workload.into(), arm.into());
            f.verdict = Verdict::InsufficientHistory(9);
            r.findings.push(f);
        }
        assert_eq!(r.wants(), WINDOW - 6);
        r.findings.clear();
        assert_eq!(r.wants(), WINDOW);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Rows whose tuned RocksDB had write buffers sized to the store are
    /// each other's history and no other's: the arm at RocksDB's own buffers
    /// begins a series, and joins one of rows that recorded 64 MiB; the arm
    /// of small buffers by name has its own rows' and none of theirs.
    #[test]
    fn a_tuned_rocksdbs_history_is_the_rows_of_its_write_buffers() {
        let reads = [100.0, 101.0, 99.5, 100.2, 100.8];
        let of = |utc: &str, arm: &str, buffer: Option<f64>| {
            let mut r = row(utc, 4, reads, [5.0, 5.1, 5.0, 5.2, 4.9]);
            for m in &mut r.measurements {
                m.arm = arm.to_string();
            }
            if let Some(b) = buffer {
                let mut m = r.measurements[0].clone();
                m.workload = crate::run::AUDIT_WORKLOAD.into();
                m.quantity = "write_buffer_bytes".into();
                m.samples = vec![b];
                r.measurements.push(m);
            }
            r
        };
        let shipped = Some(f64::from(64 << 20));
        let judged_against = |new: &Row, dir: &Path| {
            let rep = gate(new, dir).unwrap();
            assert_eq!(rep.prior_rows, WINDOW);
            // The series an arm left is a comparator's, and no cell gone.
            assert!(rep.gone.is_empty(), "{:?}", rep.gone);
            rep.findings
                .iter()
                .all(|f| !matches!(f.verdict, Verdict::InsufficientHistory(_)))
        };
        for (arm, small) in [
            ("rocksdb-tuned", "rocksdb-tuned-smallbuffers"),
            ("rocksdb-tuned-nosync", "rocksdb-tuned-nosync-smallbuffers"),
            ("rocksdb-plain", "rocksdb-tuned-smallbuffers"),
        ] {
            for (was, stands) in [(None, false), (Some(464_000.0), false), (shipped, true)] {
                let (dir, _) = fixture(0);
                for i in 0..WINDOW {
                    of(&format!("20260110T{i:02}0000Z"), arm, was)
                        .write(&dir)
                        .unwrap();
                }
                let now = |a, b| of("20260203T000000Z", a, b);
                assert_eq!(judged_against(&now(arm, shipped), &dir), stands, "{was:?}");
                assert!(!judged_against(&now(small, Some(464_000.0)), &dir));
                assert!(!judged_against(&now(small, None), &dir));
                // A row of before is judged among the rows of before.
                if !stands {
                    assert!(judged_against(&now(arm, was), &dir), "{was:?}");
                }
                let _ = std::fs::remove_dir_all(dir);
            }
            let (dir, _) = fixture(0);
            for i in 0..WINDOW {
                of(&format!("20260110T{i:02}0000Z"), small, Some(464_000.0))
                    .write(&dir)
                    .unwrap();
            }
            let now = of("20260203T000000Z", small, Some(464_000.0));
            assert!(judged_against(&now, &dir));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A comparator's history is the rows that opened it with the same
    /// settings, and no other's: neither those of another string nor those
    /// from before a row said one. Another arm's settings are nothing to it.
    #[test]
    fn a_comparators_history_is_the_rows_of_its_settings() {
        let of = |utc: &str, said: &[(&str, &str)]| {
            let mut r = row(utc, 4, [100.0; 5], [5.0; 5]);
            for m in &mut r.measurements {
                m.arm = "rocksdb-tuned".into();
            }
            let said = said.iter().map(|(a, s)| (a.to_string(), s.to_string()));
            r.opened = said.collect();
            r
        };
        let (dir, _) = fixture(0);
        let a = [("rocksdb-tuned", "a=1"), ("rocksdb-plain", "b=1")];
        for i in 0..WINDOW {
            of(&format!("20260110T{i:02}0000Z"), &a)
                .write(&dir)
                .unwrap();
        }
        let joins = |said: &[(&str, &str)]| {
            let rep = gate(&of("20260203T000000Z", said), &dir).unwrap();
            assert!(rep.gone.is_empty(), "{:?}", rep.gone);
            rep.findings
                .iter()
                .all(|f| !matches!(f.verdict, Verdict::InsufficientHistory(_)))
        };
        assert!(joins(&a));
        assert!(joins(&[("rocksdb-tuned", "a=1"), ("rocksdb-plain", "b=2")]));
        assert!(!joins(&[
            ("rocksdb-tuned", "a=2"),
            ("rocksdb-plain", "b=1")
        ]));
        assert!(!joins(&[]));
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
        for i in 0..WINDOW {
            build(&format!("202601{:02}T000000Z", i + 1), 100.0, 900.0, 1e6)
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
                format!("{base}_upd100pct"),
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
        assert!(is_floor("mem-floor") && is_floor("chase-floor") && is_floor("wal-floor-rung"));
        assert!(is_seek_floor("seek-floor-again") && !is_seek_floor("page-floor"));
    }

    /// What an engine holds in memory is a cost at every point it is read,
    /// and a point nobody reads has no direction.
    #[test]
    fn what_is_held_in_memory_is_a_cost_at_every_point() {
        for of in ["anon_peak_bytes", "cache_bytes"] {
            for point in crate::memory::POINTS {
                let q = format!("{of}_{point}");
                assert_eq!(higher_is_better(&q), Some(false), "{q}");
            }
            assert_eq!(higher_is_better(&format!("{of}_nowhere")), None);
        }
    }

    #[test]
    fn an_unknown_quantity_is_an_error_not_a_guess() {
        let (dir, _) = fixture(3);
        let mut new = row("20260201T000000Z", 4, [1.0; 5], [1.0; 5]);
        new.measurements[0].quantity = "frobs_per_fortnight".into();
        assert!(gate(&new, &dir).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A pass under the minimum fails the row, by its rep, where the
    /// minimum governs it; a lag point's burst and a cold read are not held
    /// to it; a rate cell whose window recorded no seconds fails a row that
    /// records seconds; and a row that records none, from before the
    /// minimum, is read as it was banked.
    #[test]
    fn a_pass_under_the_minimum_fails_the_row() {
        let (dir, _) = fixture(3);
        let min = crate::run::MIN_PASS_SECS;
        let cell = |w: &str, q: &str, s: Vec<f64>| Measurement {
            workload: w.into(),
            arm: "supdb".into(),
            guarantee: Guarantee::Durable,
            size: Some(10_000),
            quantity: q.into(),
            unit: "x".into(),
            samples: s,
        };
        let whole = vec![
            cell("read", "reads_per_s_1t", vec![1.0; 5]),
            cell("read", "secs_1t", vec![min; 5]),
            cell("read", "reads_per_s_3t", vec![1.0; 5]),
            cell("read", "secs_3t", vec![2.0 * min; 5]),
            cell("scan-lag", "entries_per_s_upd1pct", vec![1.0; 5]),
            cell("scan-lag", "secs_upd1pct", vec![min; 5]),
            cell("scan-lag", "updates_per_s_upd1pct", vec![1.0; 5]),
            cell("lag-burst", "secs_upd1pct", vec![min / 100.0; 5]),
            cell("multi", "ops_per_s", vec![1.0; 5]),
            cell("multi-append", "secs", vec![min; 5]),
            cell("multi", "reads_per_s_1t", vec![1.0; 5]),
            cell("multi", "secs_1t", vec![min; 5]),
            cell("beside-rewrite", "reads_per_s", vec![1.0; 5]),
            cell("beside-rewrite", "updates_per_s", vec![1.0; 5]),
            cell("beside-rewrite", "secs", vec![min; 5]),
            cell("read-cold", "reads_per_s", vec![1.0; 5]),
            cell("read-cold", "secs", vec![min / 50.0; 5]),
            cell("read-latency", "p99_us", vec![1.0; 5]),
            cell("read-latency", "secs", vec![min; 5]),
            // A floor is a count of its own and records no seconds.
            cell("wal-floor-rung", "ops_per_s", vec![1.0; 5]),
        ];
        let mut new = row("20260201T000000Z", 4, [1.0; 5], [1.0; 5]);
        new.measurements = whole.clone();
        assert_eq!(short_passes(&new), Vec::<String>::new());
        let r = gate(&new, &dir).unwrap();
        assert!(r.short.is_empty());
        // One rep of one pass under the minimum.
        new.measurements[3].samples[2] = min * 0.9;
        let short = short_passes(&new);
        assert_eq!(short.len(), 1, "{short:?}");
        assert!(
            short[0].contains("read secs_3t of supdb at 10000") && short[0].contains("rep 3"),
            "{short:?}"
        );
        let r = gate(&new, &dir).unwrap();
        assert!(r.failed() && r.exit_code() == 4);
        assert!(
            r.render().contains("SHORT: 1 pass under the minimum"),
            "{}",
            r.render()
        );
        // A rate whose window kept no seconds.
        new.measurements = whole.clone();
        new.measurements.retain(|m| !(m.workload == "multi-append"));
        let short = short_passes(&new);
        assert_eq!(
            short,
            vec!["multi ops_per_s of supdb at 10000 has no multi-append secs".to_string()]
        );
        new.measurements = whole.clone();
        new.measurements.retain(|m| !(m.workload == "lag-burst"));
        assert_eq!(short_passes(&new).len(), 1);
        // A row from before the minimum: no seconds at all.
        new.measurements = whole;
        new.measurements
            .retain(|m| !crate::run::is_secs(&m.quantity));
        assert_eq!(short_passes(&new), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Each rate's seconds are its window's: under the same workload and
    /// suffix, but the lag point's burst and the appends of keys of several
    /// values, which are phases of their own, and the tails beside the
    /// rewrite, whose two rates are of one window. Every seconds quantity
    /// is a record the gate has a direction for and judges by nothing.
    #[test]
    fn a_rates_seconds_are_its_windows() {
        let cell = |w: &str, q: &str| crate::run::secs_cell(w, q).map(|(w, q)| format!("{w} {q}"));
        assert_eq!(cell("read", "reads_per_s").as_deref(), Some("read secs"));
        assert_eq!(
            cell("read", "reads_per_s_1t").as_deref(),
            Some("read secs_1t")
        );
        assert_eq!(
            cell("read", "reads_per_s_3t").as_deref(),
            Some("read secs_3t")
        );
        assert_eq!(
            cell("scan-mixed", "entries_per_s_2t").as_deref(),
            Some("scan-mixed secs_2t")
        );
        assert_eq!(
            cell("scan-lag", "entries_per_s_upd10pct").as_deref(),
            Some("scan-lag secs_upd10pct")
        );
        assert_eq!(
            cell("scan-lag", "updates_per_s_upd10pct").as_deref(),
            Some("lag-burst secs_upd10pct")
        );
        assert_eq!(
            cell("threads-RMW", "ops_per_s_3t").as_deref(),
            Some("threads-RMW secs_3t")
        );
        assert_eq!(
            cell("multi", "ops_per_s").as_deref(),
            Some("multi-append secs")
        );
        assert_eq!(
            cell("heldout", "ops_per_s").as_deref(),
            Some("heldout-append secs")
        );
        assert_eq!(
            cell("heldout", "reads_per_s_1t").as_deref(),
            Some("heldout secs_1t")
        );
        assert_eq!(
            cell("beside-rewrite", "updates_per_s").as_deref(),
            Some("beside-rewrite secs")
        );
        assert_eq!(
            cell("mix100s-E", "ops_per_s").as_deref(),
            Some("mix100s-E secs")
        );
        assert_eq!(cell("read-latency", "p99_us"), None);
        assert_eq!(cell("audit", "ops_div"), None);
        for q in ["secs", "secs_3t", "secs_lag100pct", "secs_upd100pct"] {
            assert!(crate::run::is_secs(q), "{q}");
            assert_eq!(higher_is_better(q), Some(true), "{q}");
            assert!(judged_by_nothing(q), "{q}");
        }
        for q in ["secs_per_op", "seconds", "secsx", "ops_3t"] {
            assert!(!crate::run::is_secs(q), "{q}");
        }
        assert!(!crate::run::min_pass_governs("lag-burst"));
        assert!(!crate::run::min_pass_governs(crate::run::COLD_WORKLOAD));
        assert!(crate::run::min_pass_governs("scan-lag") && crate::run::min_pass_governs("load"));
    }
}
