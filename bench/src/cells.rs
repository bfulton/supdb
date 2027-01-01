//! Where the engine stands against each comparator, cell by cell: the one
//! definition of a cell's verdict against a comparator, which the figures'
//! titles and `bench cells` both read.
//!
//! A cell is a workload's quantity at a rung within a guarantee. The
//! guarantee's own engine arm (`OWN`) is held against each comparator the
//! row has beside it (`COMPARATORS`), and the rule is `standing`. The
//! figures say it at the top rung, in their titles; `bench cells` lists it
//! at every rung and counts it by comparator. Both are of the same rows:
//! a class's newest that carries the guarantee (`figures::newest_rows`).

use crate::figures::{comparisons, newest_rows, Curve};
use crate::gate::higher_is_better;
use crate::row::{Guarantee, Row};
use crate::stats::Samples;
use crate::Scale;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io;
use std::path::Path;

/// A guarantee's own engine arm, the first of these a comparison has at a
/// rung: the default where it is durable, and the default with its sync
/// moved where commits are buffered, or `supdb-ingest` in a row without it.
/// Beside FASTER it is the arm that writes a record at a time, as FASTER does,
/// and joins the merges its loads leave inside their clock, as the default's
/// do: the arms that commit a batch whole, which stood there in rows of
/// before, promise more than FASTER, and `supdb-heldinplace` stops a load's
/// clock with a merge running, so both are counted against it nowhere.
pub const OWN: [&str; 4] = [
    "supdb",
    "supdb-nosync",
    "supdb-ingest",
    "supdb-heldpartinplace",
];

/// The first version's arms (`v0`): the engine at `19131fa`, read in the
/// same cells as today's against the same comparators, each in the
/// guarantee it keeps, the durable one's first. In no roster.
pub const FIRST: [&str; 2] = ["supdb-v0", "supdb-v0held"];

/// Where the row the README's two shares are read from is kept, beside
/// the series and in none of its scales (`bench cells --runs`): a row of
/// today's roster and the first version's arms, under a limit on a mix's
/// length, which the series does not take.
pub const FIRST_RUNS: &str = "runs/first-version";

/// The default with one of its choices held fixed: the arm, what it fixes,
/// and whether that is a layout, which copy of the records a read goes
/// through. The best fixed layout is of those alone (`best_fixed`). The
/// others fix what is done beside a layout, and are counted apart.
pub const FIXED: [(&str, &str, bool); 7] = [
    ("supdb-nozpages", "no compressed copy of the records", true),
    ("supdb-nocache", "no block cache", true),
    ("supdb-cache256", "a block cache of 256 MB", true),
    (
        "supdb-cache256tofit",
        "a block cache of 256 MB, or what fits the memory limit",
        true,
    ),
    (
        "supdb-noadvice",
        "no advice to the kernel on its readahead",
        false,
    ),
    ("supdb-nosnap", "a scan snapshot a handle", false),
    ("supdb-settle", "writes filed at the commit", false),
];

/// The encrypted roster's pairs (`bench run --arms enc`; ARMS.md, "The
/// encrypted comparators"): the store under a cipher in each guarantee,
/// against each encrypted comparator and its own plain twin.
pub const ENCRYPTED: [(&str, [&str; 3]); 2] = [
    ("supdb-cipher", ["lmdb3-enc", "rocksdb-tuned-enc", "supdb"]),
    (
        "supdb-ingestcipher",
        [
            "lmdb3-nosync-enc",
            "rocksdb-tuned-nosync-enc",
            "supdb-ingest",
        ],
    ),
];

/// The comparators a cell is read against, in the order they are said.
pub const COMPARATORS: [&str; 17] = [
    "lmdb",
    "lmdb-nordahead",
    "lmdb-writemap",
    "lmdb-nosync",
    "lmdb-nosync-writemap",
    "rocksdb-tuned",
    "rocksdb-tuned-memtable",
    "rocksdb-tuned-smallbuffers",
    "rocksdb-tuned-lz4",
    "rocksdb-tuned-lz4-block4k",
    "rocksdb-plain",
    "rocksdb-tuned-nosync",
    "rocksdb-tuned-nosync-memtable",
    "rocksdb-tuned-nosync-smallbuffers",
    "rocksdb-nosync",
    "faster",
    "faster-readcache",
];

/// What the rounds' mean factor has to be over for the cell to be won.
pub const AHEAD: f64 = 1.05;

/// What no round's factor may be under for the cell to be won.
pub const NO_ROUND_UNDER: f64 = 0.95;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    Won,
    /// Ahead on average, with a round far behind.
    MixedWin,
    Level,
    /// Behind on average, with a round far ahead.
    MixedLoss,
    Lost,
    /// The two arms' samples are not the same rounds, so none is given.
    Unpaired,
}

impl Verdict {
    pub fn word(self) -> &'static str {
        match self {
            Verdict::Won => "won",
            Verdict::MixedWin => "mixed win",
            Verdict::Level => "level",
            Verdict::MixedLoss => "mixed loss",
            Verdict::Lost => "lost",
            Verdict::Unpaired => "unpaired",
        }
    }
}

/// One arm's samples of a cell, and the reps the arm ran at the rung
/// (`figures::reps_run`): the samples are the arm's rounds, sample i of
/// rep i, where they are as many as the reps.
#[derive(Clone, Copy, Debug)]
pub struct Reps<'a> {
    pub samples: &'a [f64],
    pub whole: usize,
    /// What the arm took of an offered rate, where the workload offers one
    /// (`run::BESIDE_RATES`).
    pub took: Option<Took>,
}

/// What an arm took of the updates it was offered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Took {
    /// Whether it held the rate in every rep (`run::held_rate`).
    pub held: bool,
    /// The updates a second it made, the median of its reps.
    pub made: f64,
}

/// A cell against one comparator: the verdict; the ratio of the two
/// medians in whichever direction the quantity is good, over one where
/// the engine is the better, which is the factor a title prints; and the
/// geometric mean of the rounds' factors, where the arms have rounds. Of
/// a cell one arm alone held the offered rate in, the factor is the
/// updates the two made.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Standing {
    pub verdict: Verdict,
    pub factor: f64,
    pub mean: Option<f64>,
    /// The samples each arm holds, the engine's first.
    pub samples: (usize, usize),
    /// Whether one arm alone held the rate the two were offered, which is
    /// what the verdict is by.
    pub by_rate: bool,
}

/// Read amplification: every byte the device reads an operation, on
/// every thread, the background's included. A bounded row records it as
/// two counts, the operating threads' own and the rest of the process's
/// (`READ_PARTS`, `run::COUNTS`), and this is their sum round by round,
/// under the parts' own suffix (`_3t`, `_upd10pct`): derived where a row
/// is read (`figures::comparisons`), so every row gives it one way.
pub const READ_AMPLIFICATION: &str = "device_read_bytes_per_op";

/// The two counts read amplification is the sum of.
pub const READ_PARTS: [&str; 2] = ["read_bytes_per_op", "bg_read_bytes_per_op"];

/// The suffix of a quantity that is read amplification, or none.
fn read_amplification(quantity: &str) -> Option<&str> {
    quantity.strip_prefix(READ_AMPLIFICATION)
}

/// The amplifications a row records under their own names: write, the
/// load's device bytes written a byte stored; space, the store's files a
/// byte stored; and space under a held snapshot.
pub const AMPLIFICATIONS: [&str; 4] = [
    "device_bytes_per_byte",
    "bytes_on_disk_per_byte",
    "kept_disk_bytes_per_byte",
    // A banked row's, which read the file's growth alone: a cell of its own.
    "held_disk_bytes_per_byte",
];

/// A quantity's name less the suffix of its threads (`_3t`) or of its lag
/// (`_upd10pct`, `run::lag_suffix`).
pub(crate) fn base(quantity: &str) -> &str {
    let Some((head, tail)) = quantity.rsplit_once('_') else {
        return quantity;
    };
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let threads = tail.strip_suffix('t').is_some_and(number);
    if threads || crate::run::is_lag_suffix(tail) {
        head
    } else {
        quantity
    }
}

/// The one place that says what is a cell (DESIGN.md, "Figures"). A
/// quantity is a cell only where it is a time, by its name a rate
/// (`_per_s`) or a duration (`_us`, `_ms`), or one of three
/// amplifications: read (`READ_AMPLIFICATION`), write and space
/// (`AMPLIFICATIONS`). Anything else is a diagnostic, recorded and drawn,
/// with no verdict against a comparator and in no count: a bounded row's
/// counts an operation (which thread read, the faults, the refaults, the
/// device's latency an I/O), the parts of the load's device bytes, the
/// memory a held snapshot kept, the batches a kill took, the bytes an
/// open read and the records. So a quantity the suite gains is a
/// diagnostic until it is named here. And where a row holds the reads
/// beside updates offered at a rate (`paced`, `is_paced`), those are its
/// cells of reads beside a writer: how far the arms' reads and commits get
/// beside a writer that goes as fast as its engine lets it is of another
/// number of updates on every arm, and of another number of reads, so of
/// that pass the bytes the device wrote an update are a cell, and the times
/// and the bytes read an operation are not. The rate offered is none
/// either. Nor is the first read after an open: the two are one event, and
/// an engine that reads its files at the open answers that read from memory,
/// so a cell of each would count the event for it once and against it once.
pub fn diagnostic(paced: bool, workload: &str, quantity: &str) -> bool {
    let of_its_reads = is_time(quantity) || base(quantity) == READ_AMPLIFICATION;
    if (paced && crate::run::is_beside_unpaced(workload) && of_its_reads)
        || (crate::run::is_beside_paced(workload) && quantity == "updates_per_s")
        || quantity.ends_with("first_read_us")
    {
        return true;
    }
    let base = base(quantity);
    let time = base.ends_with("_per_s") || base.ends_with("_us") || base.ends_with("_ms");
    !(time || base == READ_AMPLIFICATION || AMPLIFICATIONS.contains(&base))
}

/// Whether a row holds reads beside updates offered at a rate.
pub fn is_paced(row: &Row) -> bool {
    row.measurements
        .iter()
        .any(|m| crate::run::is_beside_paced(&m.workload))
}

/// What a sample of the quantity is raised to before it is read, where
/// the quantity has such a floor: read amplification under one byte an
/// operation is one byte, so that a cell both arms read next to nothing
/// in is level and a round with a zero in it has a factor; and what a held
/// snapshot kept is no less than the measure's own slack
/// (`run::HOLD_SLACK`), or in a banked row's cell than a hundredth of the
/// bytes stored, so that an arm that kept nothing is ahead of one that kept
/// its store, and not left out.
fn near_zero(quantity: &str) -> Option<f64> {
    match base(quantity) {
        "kept_disk_bytes_per_byte" => return Some(crate::run::HOLD_SLACK),
        "held_disk_bytes_per_byte" => return Some(0.01),
        _ => {}
    }
    read_amplification(quantity).map(|_| 1.0)
}

/// Whether more of the quantity is better, as the gate has it, read
/// amplification by its parts; a quantity the gate does not name is read
/// as a rate.
pub fn up(quantity: &str) -> bool {
    let named = match read_amplification(quantity) {
        Some(suffix) => higher_is_better(&format!("{}{suffix}", READ_PARTS[0])),
        None => higher_is_better(quantity),
    };
    named.unwrap_or(true)
}

/// Whether `a` is ahead of `b` on average over their rounds, and if so
/// whether in every round: each round's factor is `a`'s sample against
/// `b`'s in the direction the quantity is good; ahead on average is their
/// geometric mean over `AHEAD`, and in every round is none of them under
/// `NO_ROUND_UNDER`. The mean is held in logarithms against the
/// threshold's own, a round at a time, so rounds all at the threshold are
/// not over it. A round with a zero on both sides has no factor, and
/// leaves neither arm ahead on average.
fn ahead(up: bool, a: &[f64], b: &[f64]) -> Option<bool> {
    let factor = |(a, b): (&f64, &f64)| if up { a / b } else { b / a };
    let rounds = || a.iter().zip(b).map(factor);
    (rounds().map(|f| f.ln() - AHEAD.ln()).sum::<f64>() > 0.0)
        .then(|| rounds().all(|f| f >= NO_ROUND_UNDER))
}

/// The rule, and the one place it is written (DESIGN.md, "Figures"): the
/// engine's reps of a cell against a comparator's. A round is a rep, in
/// which every arm ran once, so sample i of each arm is one round. Won:
/// ahead by more than five percent on average, the geometric mean of the
/// rounds' factors, and behind by more than five percent in no round. A
/// mixed win: ahead so on average, with a round behind by more than five
/// percent. Lost and a mixed loss: the same with the arms exchanged.
/// Level otherwise, the average within five percent either way. Unpaired,
/// and no verdict, where the samples are not the same rounds: the arms
/// hold different counts, or one holds fewer than the reps it ran, a rep
/// left out that the samples do not name. No standing at all where either
/// arm has no median above zero. A quantity with a floor (`near_zero`)
/// has every sample under it raised to it first, and is level where both
/// medians are under it. Where the two were offered a rate (`Took`), a cell
/// goes to the arm that held it where the other did not, and there is none
/// where neither did.
pub fn standing(quantity: &str, mine: Reps, theirs: Reps) -> Option<Standing> {
    if let (Some(m), Some(t)) = (mine.took, theirs.took) {
        if !(m.held && t.held) {
            return (m.held || t.held).then(|| Standing {
                verdict: if m.held { Verdict::Won } else { Verdict::Lost },
                factor: m.made / t.made,
                mean: None,
                samples: (mine.samples.len(), theirs.samples.len()),
                by_rate: true,
            });
        }
    }
    let up = up(quantity);
    let floor = near_zero(quantity);
    let raised = |r: Reps| -> Vec<f64> {
        r.samples
            .iter()
            .map(|v| floor.map_or(*v, |f| v.max(f)))
            .collect()
    };
    let (a, b) = (raised(mine), raised(theirs));
    let (a, b) = (a.as_slice(), b.as_slice());
    let samples = (a.len(), b.len());
    if let Some(f) = floor {
        let under = |r: Reps| Samples::new(r.samples.to_vec()).median() < f;
        if under(mine) && under(theirs) {
            return Some(Standing {
                verdict: Verdict::Level,
                factor: 1.0,
                mean: None,
                samples,
                by_rate: false,
            });
        }
    }
    let m = Samples::new(a.to_vec()).median();
    let c = Samples::new(b.to_vec()).median();
    if !(c > 0.0 && m > 0.0) {
        return None;
    }
    let factor = if up { m / c } else { c / m };
    if a.len() != b.len() || a.len() != mine.whole || b.len() != theirs.whole {
        return Some(Standing {
            verdict: Verdict::Unpaired,
            factor,
            mean: None,
            samples,
            by_rate: false,
        });
    }
    let logs: f64 = a
        .iter()
        .zip(b)
        .map(|(a, b)| if up { a / b } else { b / a }.ln())
        .sum();
    let verdict = match (ahead(up, a, b), ahead(up, b, a)) {
        (Some(true), _) => Verdict::Won,
        (Some(false), _) => Verdict::MixedWin,
        (None, Some(true)) => Verdict::Lost,
        (None, Some(false)) => Verdict::MixedLoss,
        (None, None) => Verdict::Level,
    };
    Some(Standing {
        verdict,
        factor,
        mean: Some((logs / a.len() as f64).exp()),
        samples,
        by_rate: false,
    })
}

/// A comparison's cell at one rung: the guarantee's own arm there, and
/// its standing against each comparator that has the rung beside it. None
/// where no arm of the engine's has the rung.
pub(crate) fn at_rung(
    quantity: &str,
    curves: &[Curve],
    size: u64,
) -> Option<(&'static str, Vec<(&'static str, Standing)>)> {
    let at = |arm: &str| {
        curves
            .iter()
            .find(|c| c.arm == arm)
            .and_then(|c| c.at(size))
    };
    let (own, mine) = OWN.iter().find_map(|a| Some((*a, at(a)?)))?;
    let against = COMPARATORS
        .iter()
        .filter_map(|comp| Some((*comp, standing(quantity, mine, at(comp)?)?)))
        .collect();
    Some((own, against))
}

/// One cell against one comparator, with the row it was read from.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub class: String,
    /// The row: when it was banked and the commit it measured.
    pub utc: String,
    pub sha: String,
    pub guarantee: Guarantee,
    pub workload: String,
    pub quantity: String,
    pub size: u64,
    /// The engine's arm, and the comparator it is held against.
    pub own: String,
    pub comparator: String,
    /// Whether the comparator stands for its engine in the counts.
    pub stands: bool,
    pub standing: Standing,
    /// The first version in the same cell against the same comparator,
    /// where the row holds the first version's arms (`FIRST`); none where
    /// the row holds no arm of it at all.
    pub first: Option<First>,
}

/// The first version in one of today's cells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum First {
    /// Its arm of the cell's guarantee, and its standing.
    Ran(&'static str, Standing),
    /// Its arm has the cell and no standing in it: no median above zero
    /// (`standing`), as a snapshot that held nothing reads.
    NoStanding(&'static str),
    /// It has no arm of the cell's guarantee, or its arm no samples at the
    /// rung, or too few for the tail the cell is (`figures::tail_holds`):
    /// a cell it cannot run.
    CannotRun,
}

impl First {
    /// Its standing, where it has one.
    pub fn standing(self) -> Option<(&'static str, Standing)> {
        match self {
            First::Ran(arm, st) => Some((arm, st)),
            _ => None,
        }
    }

    /// Its arm, where it has the cell.
    pub fn arm(self) -> Option<&'static str> {
        match self {
            First::Ran(arm, _) | First::NoStanding(arm) => Some(arm),
            First::CannotRun => None,
        }
    }
}

/// The share of the cells each engine won, over the cells the first
/// version ran: of every cell of today's engine's (`Cell`), how many the
/// first version has an arm and samples in, and of those the ones it won
/// and the ones today's engine won. A cell it cannot run is in neither
/// share, and how many there are is said beside them. A mixed win is not a
/// win here. None where the first version ran no cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shares {
    /// Every cell, and today's engine's wins of them.
    pub cells: usize,
    pub today: usize,
    /// The cells the first version ran, and each engine's wins of those.
    pub ran: usize,
    pub today_ran: usize,
    pub first: usize,
}

/// `n` of `of` in whole percent, a half rounded up: the figure `bench
/// cells` prints and the README says.
pub fn percent(n: usize, of: usize) -> usize {
    (200 * n + of) / (2 * of)
}

/// RocksDB in a row's counts, tables and figures: the arm that stands for it
/// where a commit is synced and where it is not, each with the arm of the same
/// settings run beside it, which is in no count. In memory the arm that keeps
/// its memtable after a load stands, and under a limit, and in a row of a
/// build without that arm (`Row::rocksdb_keeps`), the other, which flushes it
/// in the builds since `7e479bd4b`. The one place that says it.
pub fn rocksdb_in(row: &Row) -> [(&'static str, &'static str); 2] {
    let of = [
        ("rocksdb-tuned-memtable", "rocksdb-tuned"),
        ("rocksdb-tuned-nosync-memtable", "rocksdb-tuned-nosync"),
    ];
    if row.rocksdb_keeps && row.machine.mem_limit_bytes.is_none() {
        of
    } else {
        of.map(|(keeps, flushes)| (flushes, keeps))
    }
}

/// Whether a comparator arm stands for its engine in a row's counts: every
/// one but those that price a setting of it, which are read beside it.
pub fn stands_for_engine(row: &Row, comparator: &str) -> bool {
    let rocksdb = rocksdb_in(row);
    if rocksdb.iter().any(|(stands, _)| *stands == comparator) {
        return true;
    }
    !["lmdb-writemap", "faster-readcache"].contains(&comparator)
        && !rocksdb.iter().any(|(_, beside)| *beside == comparator)
        && !crate::engines::prices_rocksdb(comparator)
}

/// Whether an arm of RocksDB's in a row under a memory limit had one
/// allocator heap in every pass (`engines::heaps`), by the count its passes
/// left. True of a row under none.
fn one_heap(row: &Row, arm: &str) -> bool {
    let mut of = (row.measurements.iter())
        .filter(|m| m.arm == arm && m.quantity == crate::run::MALLOC_HEAPS)
        .flat_map(|m| &m.samples)
        .peekable();
    row.machine.mem_limit_bytes.is_none() || of.peek().is_some() && of.all(|n| *n == 1.0)
}

/// The guarantees in which a row's cells against RocksDB are in no count,
/// each with why: it holds arms of RocksDB there and not the one that stands
/// for it, or that one ran under a memory limit with the heaps an allocator
/// gives every thread (`one_heap`).
pub fn rocksdb_unstood(row: &Row) -> Vec<(Guarantee, String)> {
    let guarantees = [Guarantee::Durable, Guarantee::Buffered];
    guarantees
        .into_iter()
        .zip(rocksdb_in(row))
        .filter_map(|(g, (stands, _))| {
            let of: BTreeSet<&str> = (row.measurements.iter())
                .filter(|m| m.guarantee == g && COMPARATORS.contains(&m.arm.as_str()))
                .map(|m| m.arm.as_str())
                .filter(|a| a.starts_with("rocksdb"))
                .collect();
            let file = row.file_name();
            let why = if !of.contains(stands) {
                let other = of.first()?;
                format!("{file} holds {other} and not {stands}, which stands for RocksDB")
            } else if !one_heap(row, stands) {
                format!("{file} ran {stands} under a memory limit without one heap (ARMS.md)")
            } else {
                return None;
            };
            Some((g, why))
        })
        .collect()
}

/// The guarantees in which a row counts nothing against RocksDB and should,
/// each with why: it holds the wrong arm of it there (`rocksdb_unstood`), or
/// another comparator and no RocksDB at all.
pub fn rocksdb_missing(row: &Row) -> Vec<(Guarantee, String)> {
    let mut out = rocksdb_unstood(row);
    for (g, (stands, _)) in [Guarantee::Durable, Guarantee::Buffered]
        .into_iter()
        .zip(rocksdb_in(row))
    {
        let mut of = (row.measurements.iter())
            .filter(|m| m.guarantee == g && COMPARATORS.contains(&m.arm.as_str()))
            .peekable();
        let told = out.iter().any(|(o, _)| *o == g);
        if !told && of.peek().is_some() && !of.any(|m| m.arm == stands) {
            let file = row.file_name();
            let why = format!("{file} holds no {stands}, which stands for RocksDB");
            out.push((g, why));
        }
    }
    out
}

/// The shares of `cells` (`Shares`), of the comparators that stand for
/// their engines: the one count `bench cells` prints and the README is held
/// to.
pub fn shares<'a>(cells: impl IntoIterator<Item = &'a Cell>) -> Option<Shares> {
    let mut sh = Shares {
        cells: 0,
        today: 0,
        ran: 0,
        today_ran: 0,
        first: 0,
    };
    let of = |c: &&Cell| c.stands;
    for c in cells.into_iter().filter(of) {
        let won = c.standing.verdict == Verdict::Won;
        sh.cells += 1;
        sh.today += usize::from(won);
        if c.first.and_then(First::arm).is_none() {
            continue;
        }
        sh.ran += 1;
        sh.today_ran += usize::from(won);
        sh.first += usize::from(
            c.first
                .and_then(First::standing)
                .is_some_and(|(_, st)| st.verdict == Verdict::Won),
        );
    }
    (sh.ran > 0).then_some(sh)
}

/// The row's cells of one arm against others named beside it, whichever
/// arms they are: `standing`'s rule, over every cell both have.
pub fn between(class: &str, row: &Row, own: &str, others: &[&str]) -> Vec<Cell> {
    each_cell(class, row, own, |quantity, at| {
        let mine = at(own)?;
        Some(
            others
                .iter()
                .filter_map(|o| Some((*o, standing(quantity, mine, at(o)?)?)))
                .map(|(o, st)| (o.to_string(), st))
                .collect(),
        )
    })
}

/// Whether a quantity is a time, a rate or a latency, and not an
/// amplification, which is what the design spends for one.
pub(crate) fn is_time(quantity: &str) -> bool {
    !AMPLIFICATIONS.contains(&base(quantity)) && read_amplification(quantity).is_none()
}

/// The row's durable times, the default's against the best of the layouts
/// held fixed (`FIXED`), one cell each. The best is picked for each round by
/// the others, the geometric mean of an arm's samples there, and is read by
/// the round it was not picked on: picked by the rounds it is read by, the
/// best of several equal arms would be ahead of the default by chance. A
/// cell has the name of the arm most of its rounds picked. An arm whose
/// samples are not the default's rounds is not picked.
pub fn best_fixed(class: &str, row: &Row) -> Vec<Cell> {
    each_cell(class, row, OWN[0], |quantity, at| {
        if !is_time(quantity) {
            return None;
        }
        // A rate not held has no time to take a ratio of.
        let held = |r: &Reps| r.took.is_none_or(|t| t.held);
        let mine = at(OWN[0]).filter(held)?;
        let rounds = mine.samples.len();
        let whole = |r: &Reps| {
            r.samples.len() == rounds && r.whole == rounds && r.samples.iter().all(|v| *v > 0.0)
        };
        let fixed: Vec<(&str, Reps)> = FIXED
            .iter()
            .filter(|f| f.2)
            .filter_map(|f| Some((f.0, at(f.0).filter(held)?)))
            .filter(|(_, r)| whole(r))
            .collect();
        if fixed.is_empty() || rounds < 2 || !whole(&mine) {
            return None;
        }
        let up = up(quantity);
        let picked: Vec<(&str, f64)> = (0..rounds)
            .filter_map(|round| {
                let others = |r: &Reps| -> f64 {
                    let of = r.samples.iter().enumerate().filter(|(i, _)| *i != round);
                    let logs: f64 = of.map(|(_, v)| v.ln()).sum();
                    if up {
                        logs
                    } else {
                        -logs
                    }
                };
                let best = fixed
                    .iter()
                    .max_by(|a, b| others(&a.1).total_cmp(&others(&b.1)))?;
                Some((best.0, best.1.samples[round]))
            })
            .collect();
        let times = |arm: &str| picked.iter().filter(|p| p.0 == arm).count();
        let most = fixed.iter().map(|f| f.0).max_by_key(|a| times(a))?;
        let samples: Vec<f64> = picked.iter().map(|p| p.1).collect();
        let best = Reps {
            samples: &samples,
            whole: rounds,
            took: None,
        };
        Some(vec![(most.to_string(), standing(quantity, mine, best)?)])
    })
}

/// An arm's reps of the cell in hand, by the arm's name.
type At<'a> = dyn Fn(&str) -> Option<Reps<'a>> + 'a;

/// The row's cells of `own`, a quantity at a rung at a time: `against`
/// gives the arms it is held against there and its standing against each.
fn each_cell(
    class: &str,
    row: &Row,
    own: &str,
    against: impl Fn(&str, &At) -> Option<Vec<(String, Standing)>>,
) -> Vec<Cell> {
    let (comparisons, _) = comparisons(row, &[]);
    let mut cells = Vec::new();
    for c in comparisons.iter().filter(|c| !c.diagnostic) {
        let Some(mine) = c.curves.iter().find(|k| k.arm == own) else {
            continue;
        };
        for size in mine.points.iter().map(|p| p.size) {
            let at = |arm: &str| c.curves.iter().find(|k| k.arm == arm)?.at(size);
            for (comparator, standing) in against(&c.quantity, &at).unwrap_or_default() {
                cells.push(Cell {
                    class: class.to_string(),
                    utc: row.utc.clone(),
                    sha: row.sha.clone(),
                    guarantee: c.guarantee,
                    workload: c.workload.clone(),
                    quantity: c.quantity.clone(),
                    size,
                    own: own.to_string(),
                    stands: stands_for_engine(row, &comparator),
                    comparator,
                    standing,
                    first: None,
                });
            }
        }
    }
    cells
}

/// What the default takes over what the best took, over `best_fixed`'s
/// cells: the time of an operation, so over one is behind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Regret {
    pub cells: usize,
    pub median: f64,
    /// The 90th percentile: a tenth of the cells are further behind.
    pub p90: f64,
}

/// The regret of `best_fixed`'s cells by the mean of their rounds, none
/// where there is no cell.
pub fn regret(cells: &[Cell]) -> Option<Regret> {
    let factor = |c: &Cell| c.standing.mean.unwrap_or(c.standing.factor);
    let over = Samples::new(cells.iter().map(|c| 1.0 / factor(c)).collect());
    (!cells.is_empty()).then(|| Regret {
        cells: cells.len(),
        median: over.median(),
        p90: over.quantile(0.9),
    })
}

/// A cell lost by more than a tenth on the rounds' mean, which
/// `render_fixed` lists.
fn far_behind(c: &Cell) -> bool {
    c.standing.verdict == Verdict::Lost && c.standing.mean.unwrap_or(c.standing.factor) * 1.1 < 1.0
}

/// The default against each arm that fixes one of its choices, over `rows`,
/// as `bench cells --fixed` prints it: the times and the amplifications by
/// the rule every cell is read by, then the regret against the best fixed
/// layout, and with `list` every time lost to a fixed arm by more than a
/// tenth, a class at a time, the furthest behind first.
pub fn render_fixed(rows: &[(String, Row)], list: bool) -> String {
    let mut s = String::new();
    let against = |arm: &str| -> Vec<Cell> {
        rows.iter()
            .flat_map(|(class, r)| between(class, r, OWN[0], &[arm]))
            .collect()
    };
    for layout in [true, false] {
        for (arm, fixes, _) in FIXED.iter().filter(|f| f.2 == layout) {
            let (times, spent): (Vec<Cell>, Vec<Cell>) =
                against(arm).into_iter().partition(|c| is_time(&c.quantity));
            if times.is_empty() && spent.is_empty() {
                continue;
            }
            let kind = if layout { "" } else { "not a layout, " };
            let _ = writeln!(s, "  {arm} ({kind}{fixes})");
            let _ = writeln!(s, "    times: {}", tally(&times));
            let _ = writeln!(s, "    amplifications: {}", tally(&spent));
        }
    }
    let best: Vec<Cell> = rows
        .iter()
        .flat_map(|(class, r)| best_fixed(class, r))
        .collect();
    if let Some(r) = regret(&best) {
        let _ = writeln!(
            s,
            "  against the best fixed layout of each cell, picked on the other rounds than the one \
             compared, over {} times: {:.2}x its time at the median, {:.2}x at the 90th percentile",
            r.cells, r.median, r.p90
        );
    }
    if !list {
        return s;
    }
    for (class, r) in rows {
        let mut lost: Vec<Cell> = FIXED
            .iter()
            .flat_map(|f| between(class, r, OWN[0], &[f.0]))
            .filter(|c| is_time(&c.quantity) && far_behind(c))
            .collect();
        lost.sort_by(|a, b| a.standing.mean.partial_cmp(&b.standing.mean).unwrap());
        let _ = writeln!(
            s,
            "  {class} {}: {} times lost to a fixed arm by more than a tenth",
            r.utc,
            lost.len()
        );
        lost.iter().for_each(|c| s.push_str(&line(c)));
    }
    s
}

/// The encrypted roster's row as `bench cells --encrypted` prints it: each
/// pair's counts (`ENCRYPTED`), and with `list` every cell.
pub fn render_encrypted(row: &Row, list: bool) -> String {
    let mut s = String::new();
    for (own, others) in ENCRYPTED {
        for other in others {
            let cells = between(&row.class(), row, own, &[other]);
            if cells.is_empty() {
                continue;
            }
            let _ = writeln!(s, "  {own} against {other}: {}", tally(&cells));
            if list {
                cells.iter().for_each(|c| s.push_str(&line(c)));
            }
        }
    }
    s
}

/// The counts of `cells` by the six words.
fn tally<'a>(cells: impl IntoIterator<Item = &'a Cell>) -> String {
    let mut n: BTreeMap<Verdict, usize> = BTreeMap::new();
    let mut all = 0;
    for c in cells {
        *n.entry(c.standing.verdict).or_default() += 1;
        all += 1;
    }
    let by: Vec<String> = [
        Verdict::Won,
        Verdict::MixedWin,
        Verdict::Level,
        Verdict::MixedLoss,
        Verdict::Lost,
        Verdict::Unpaired,
    ]
    .iter()
    .map(|v| format!("{} {}", v.word(), n.get(v).copied().unwrap_or(0)))
    .collect();
    format!("{}, of {all} cells", by.join(", "))
}

/// The first version at a rung of a comparison, against `comparator`,
/// which has the rung (`First`).
fn first_at(quantity: &str, curves: &[Curve], size: u64, comparator: &str) -> First {
    let at = |arm: &str| {
        curves
            .iter()
            .find(|c| c.arm == arm)
            .and_then(|c| c.at(size))
    };
    let Some((arm, mine)) = FIRST.iter().find_map(|a| Some((*a, at(a)?))) else {
        return First::CannotRun;
    };
    let Some(theirs) = at(comparator) else {
        return First::CannotRun;
    };
    match standing(quantity, mine, theirs) {
        Some(st) => First::Ran(arm, st),
        None => First::NoStanding(arm),
    }
}

/// The row's cells at every rung, but for the guarantees in `taken`, which
/// a newer row of its class gave; and the guarantees this row gave, as
/// the figures count them: the ones it has a comparison in.
pub fn of_row(class: &str, row: &Row, taken: &[Guarantee]) -> (Vec<Cell>, Vec<Guarantee>) {
    let (comparisons, _) = comparisons(row, taken);
    let has_first = row
        .measurements
        .iter()
        .any(|m| FIRST.contains(&m.arm.as_str()));
    let mut cells = Vec::new();
    let mut gave = Vec::new();
    for c in &comparisons {
        if !gave.contains(&c.guarantee) {
            gave.push(c.guarantee);
        }
        if c.diagnostic {
            continue;
        }
        let mut sizes: Vec<u64> = c
            .curves
            .iter()
            .flat_map(|k| k.points.iter().map(|p| p.size))
            .collect();
        sizes.sort_unstable();
        sizes.dedup();
        for size in sizes {
            let Some((own, against)) = at_rung(&c.quantity, &c.curves, size) else {
                continue;
            };
            for (comparator, standing) in against {
                cells.push(Cell {
                    class: class.to_string(),
                    utc: row.utc.clone(),
                    sha: row.sha.clone(),
                    guarantee: c.guarantee,
                    workload: c.workload.clone(),
                    quantity: c.quantity.clone(),
                    size,
                    own: own.to_string(),
                    comparator: comparator.to_string(),
                    stands: stands_for_engine(row, comparator),
                    standing,
                    first: has_first.then(|| first_at(&c.quantity, &c.curves, size, comparator)),
                });
            }
        }
    }
    (cells, gave)
}

/// The cells of one scale, and what is in none of them.
#[derive(Default)]
pub struct Read {
    pub cells: Vec<Cell>,
    /// By class, why a row's cells against RocksDB of a guarantee are not
    /// among the cells (`rocksdb_missing`).
    pub refused: Vec<(String, Guarantee, String)>,
}

/// Every cell of `scale` under `runs/`, each class's from the rows its
/// figures are drawn from. In a guarantee whose arm that stands for RocksDB
/// the row lacks, what it holds of RocksDB is in no cell, and why is kept.
pub fn of_runs(runs: &Path, scale: Scale) -> io::Result<Read> {
    let mut read = Read::default();
    newest_rows(runs, scale, |class, row, taken| {
        let mut unstood = rocksdb_missing(row);
        unstood.retain(|(g, _)| !taken.contains(g));
        let (mut c, gave) = of_row(class, row, taken);
        c.retain(|c| {
            !c.comparator.starts_with("rocksdb") || unstood.iter().all(|(g, _)| *g != c.guarantee)
        });
        read.cells.extend(c);
        let of = unstood
            .into_iter()
            .map(|(g, why)| (class.to_string(), g, why));
        read.refused.extend(of);
        Ok(gave)
    })?;
    Ok(read)
}

pub(crate) fn guarantee_word(g: Guarantee) -> &'static str {
    match g {
        Guarantee::Durable => "durable",
        Guarantee::Buffered => "buffered",
        Guarantee::Memory => "memory",
    }
}

/// One cell on a line: the verdict, the rounds' mean and the medians'
/// ratio, whose it is, and the first version beside it where the row holds
/// it.
fn line(c: &Cell) -> String {
    // The rounds' mean where the arms have rounds, and the reps
    // each holds where they have not.
    let by = match c.standing.mean {
        _ if c.standing.by_rate => "one alone held the rate offered, by its updates".into(),
        Some(mean) => format!("{mean:>8.3}x over {} rounds", c.standing.samples.0),
        None if c.standing.verdict == Verdict::Level => "next to nothing on both sides".to_string(),
        None => format!(
            "{} and {} samples, no rounds",
            c.standing.samples.0, c.standing.samples.1
        ),
    };
    let first = match c.first {
        None => String::new(),
        Some(First::CannotRun) => "; the first version cannot run it".to_string(),
        Some(First::NoStanding(arm)) => {
            format!("; the first version has no standing, {arm}")
        }
        Some(First::Ran(arm, st)) => format!(
            "; the first version {}, medians {:.3}x, {arm}",
            st.verdict.word(),
            st.factor
        ),
    };
    format!(
        "  {:<10} {by}, medians {:.3}x  {} against {}  {}  {} {} at {} keys{first}\n",
        c.standing.verdict.word(),
        c.standing.factor,
        c.own,
        c.comparator,
        guarantee_word(c.guarantee),
        c.workload,
        c.quantity,
        c.size
    )
}

/// The cells of one scale as `bench cells` prints them: class by class,
/// the rows read, the counts by comparator, and with `list` every cell on
/// a line of its own. What a class's rows hold and is in no cell is said
/// under it. A diagnostic (`diagnostic`) is no cell and is not here.
pub fn render(scale: Scale, read: &Read, list: bool) -> String {
    let mut by_class: BTreeMap<&str, Vec<&Cell>> = BTreeMap::new();
    for (class, ..) in &read.refused {
        by_class.entry(class).or_default();
    }
    for c in &read.cells {
        by_class.entry(&c.class).or_default().push(c);
    }
    let mut s = String::new();
    for (class, cells) in by_class {
        let _ = writeln!(s, "{} {class}", scale.as_str());
        let mut rows: Vec<(Guarantee, &str, &str)> = cells
            .iter()
            .map(|c| (c.guarantee, c.utc.as_str(), c.sha.as_str()))
            .collect();
        rows.sort();
        rows.dedup();
        for (g, utc, sha) in rows {
            let _ = writeln!(
                s,
                "  {} from the row {utc}-{}",
                guarantee_word(g),
                &sha[..sha.len().min(7)]
            );
        }
        for (_, g, why) in read.refused.iter().filter(|r| r.0 == class) {
            let g = guarantee_word(*g);
            let _ = writeln!(s, "  {g} not counted against RocksDB: {why}");
        }
        // By comparator in the order they are said, each with its own arm.
        for comp in COMPARATORS {
            let of: Vec<&&Cell> = cells.iter().filter(|c| c.comparator == comp).collect();
            if of.is_empty() {
                continue;
            }
            let mut own: Vec<&str> = of.iter().map(|c| c.own.as_str()).collect();
            own.sort_unstable();
            own.dedup();
            let _ = writeln!(
                s,
                "  {} against {comp}: {}",
                own.join(" and "),
                tally(of.iter().map(|c| **c))
            );
        }
        // The first version in the same cells, by comparator, and the
        // share of the cells each engine won, where the row holds it.
        if cells.iter().any(|c| c.first.is_some()) {
            for comp in COMPARATORS {
                let of: Vec<&&Cell> = cells.iter().filter(|c| c.comparator == comp).collect();
                if of.is_empty() {
                    continue;
                }
                let n = |v: Verdict| {
                    of.iter()
                        .filter(|c| {
                            c.first
                                .and_then(First::standing)
                                .is_some_and(|(_, st)| st.verdict == v)
                        })
                        .count()
                };
                let none = of
                    .iter()
                    .filter(|c| matches!(c.first, Some(First::NoStanding(_))))
                    .count();
                let cannot = of
                    .iter()
                    .filter(|c| matches!(c.first, Some(First::CannotRun)))
                    .count();
                let mut own: Vec<&str> = of
                    .iter()
                    .filter_map(|c| c.first.and_then(First::arm))
                    .collect();
                own.sort_unstable();
                own.dedup();
                let own = if own.is_empty() {
                    "no arm of it".to_string()
                } else {
                    own.join(" and ")
                };
                let _ = writeln!(
                    s,
                    "  the first version, {own}, against {comp}: won {}, mixed win {}, level {}, \
                     mixed loss {}, lost {}, unpaired {}, no standing {none}, cannot run \
                     {cannot}, of {} cells",
                    n(Verdict::Won),
                    n(Verdict::MixedWin),
                    n(Verdict::Level),
                    n(Verdict::MixedLoss),
                    n(Verdict::Lost),
                    n(Verdict::Unpaired),
                    of.len()
                );
            }
            if let Some(sh) = shares(cells.iter().copied()) {
                let _ = writeln!(
                    s,
                    "  of the {} cells the first version can run {}, and of those it won {}, {}%, \
                     and today's engine {}, {}%; today's engine won {} of them all",
                    sh.cells,
                    sh.ran,
                    sh.first,
                    percent(sh.first, sh.ran),
                    sh.today_ran,
                    percent(sh.today_ran, sh.ran),
                    sh.today
                );
            }
        }
        if !list {
            continue;
        }
        let mut cells = cells;
        cells.sort_by(|a, b| {
            (a.guarantee, &a.workload, &a.quantity, a.size, &a.comparator).cmp(&(
                b.guarantee,
                &b.workload,
                &b.quantity,
                b.size,
                &b.comparator,
            ))
        });
        for c in cells {
            s.push_str(&line(c));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::row::{MachineInfo, Measurement};

    fn machine() -> MachineInfo {
        MachineInfo {
            arch: "x86_64".into(),
            cpu_model: "Test CPU".into(),
            cpus: 4,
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

    /// One arm's reps of a cell: (arm, guarantee, workload, quantity,
    /// rung, reps).
    type M<'a> = (&'a str, Guarantee, &'a str, &'a str, u64, &'a [f64]);

    fn row(utc: &str, measurements: &[M]) -> Row {
        Row {
            utc: utc.into(),
            sha: format!("{utc}sha"),
            rustc: "r".into(),
            scale: Scale::Quick,
            machine: machine(),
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
            measurements: measurements
                .iter()
                .map(
                    |&(arm, guarantee, workload, quantity, size, samples)| Measurement {
                        workload: workload.into(),
                        arm: arm.into(),
                        guarantee,
                        size: Some(size),
                        quantity: quantity.into(),
                        unit: "u".into(),
                        samples: samples.to_vec(),
                    },
                )
                .collect(),
        }
    }

    use Guarantee::{Buffered, Durable, Memory};

    /// The standing of two arms that each hold every rep they ran.
    fn whole(up: bool, mine: &[f64], theirs: &[f64]) -> Option<Standing> {
        let reps = |samples| Reps {
            samples,
            whole: samples.len(),
            took: None,
        };
        standing(named(up), reps(mine), reps(theirs))
    }

    /// A quantity of each direction: a rate and a cost.
    fn named(up: bool) -> &'static str {
        if up {
            "reads_per_s"
        } else {
            "p50_us"
        }
    }

    fn word(up: bool, mine: &[f64], theirs: &[f64]) -> &'static str {
        whole(up, mine, theirs).map_or("none", |s| s.verdict.word())
    }

    const C: [f64; 5] = [100.0; 5];

    /// Won is ahead by more than five percent on average and behind by
    /// more than five percent in no round: rounds a hundredth behind and
    /// a fifth ahead by turns are won, and with one round six percent
    /// behind the win is a mixed one.
    #[test]
    fn a_cell_is_won_by_its_mean_and_by_no_round_far_behind() {
        assert_eq!(word(true, &[99.0, 120.0, 99.0, 120.0, 99.0], &C), "won");
        assert_eq!(
            word(true, &[94.0, 130.0, 130.0, 130.0, 130.0], &C),
            "mixed win"
        );
        // The cell the owner named: rounds at 7.3, 0.59, 36.6, 5.8 and 6.8.
        assert_eq!(
            word(true, &[730.0, 59.0, 3660.0, 580.0, 680.0], &C),
            "mixed win"
        );
        // The medians alone would have said level of the first of these
        // and won of the second.
        assert_eq!(word(true, &[103.0, 103.0, 103.0, 200.0, 200.0], &C), "won");
        assert_eq!(
            word(true, &[94.0, 94.0, 130.0, 130.0, 130.0], &C),
            "mixed win"
        );
        // A round is the two arms' samples of one rep: the same samples
        // in another order are other rounds.
        let c = [100.0, 200.0, 100.0];
        assert_eq!(word(true, &[110.0, 220.0, 110.0], &c), "won");
        assert_eq!(word(true, &[220.0, 110.0, 110.0], &c), "mixed win");
    }

    /// Each threshold's edge, from both sides: the mean has to be over
    /// 1.05, and a round at 0.95 is not under it.
    #[test]
    fn the_edges_of_won_are_a_mean_over_and_a_round_not_under() {
        assert_eq!(word(true, &[105.0; 5], &C), "level");
        assert_eq!(word(true, &[105.01; 5], &C), "won");
        assert_eq!(word(true, &[104.99; 5], &C), "level");
        assert_eq!(word(true, &[95.0, 130.0, 130.0, 130.0, 130.0], &C), "won");
        assert_eq!(
            word(true, &[94.99, 130.0, 130.0, 130.0, 130.0], &C),
            "mixed win"
        );
        // A round far behind, and the mean either side of the mark: a
        // mixed win is a win on average, and short of one the cell is
        // level whatever its rounds.
        assert_eq!(word(true, &[90.0, 122.6], &[100.0; 2]), "mixed win");
        assert_eq!(word(true, &[90.0, 122.4], &[100.0; 2]), "level");
        assert_eq!(word(true, &[50.0, 200.0, 100.0], &[100.0; 3]), "level");
        // The mean is the geometric one: four rounds at 0.96 and one at
        // 1.5 average 1.068 and multiply out to under 1.05.
        assert_eq!(word(true, &[96.0, 96.0, 96.0, 96.0, 150.0], &C), "level");
        assert_eq!(word(true, &[96.0, 96.0, 96.0, 96.0, 151.0], &C), "won");
        // Every round within the floor and the mean short of the mark.
        assert_eq!(word(true, &[96.0, 104.0, 100.0, 108.0, 101.0], &C), "level");
        assert_eq!(word(true, &C, &C), "level");
    }

    /// Lost is won with the arms exchanged, edge for edge.
    #[test]
    fn lost_is_the_mirror_of_won() {
        assert_eq!(word(true, &C, &[99.0, 120.0, 99.0, 120.0, 99.0]), "lost");
        assert_eq!(
            word(true, &C, &[94.0, 130.0, 130.0, 130.0, 130.0]),
            "mixed loss"
        );
        assert_eq!(word(true, &C, &[105.0; 5]), "level");
        assert_eq!(word(true, &C, &[105.01; 5]), "lost");
        assert_eq!(word(true, &C, &[95.0, 130.0, 130.0, 130.0, 130.0]), "lost");
        assert_eq!(
            word(true, &C, &[94.99, 130.0, 130.0, 130.0, 130.0]),
            "mixed loss"
        );
        assert_eq!(word(true, &[100.0; 2], &[90.0, 122.6]), "mixed loss");
        assert_eq!(word(true, &[100.0; 2], &[90.0, 122.4]), "level");
        let (a, b) = ([4.0, 9.0, 8.0], [5.0, 8.0, 6.0]);
        assert_eq!(
            (word(true, &a, &b), word(true, &b, &a)),
            ("mixed win", "mixed loss")
        );
        assert_eq!(
            (word(false, &a, &b), word(false, &b, &a)),
            ("mixed loss", "mixed win")
        );
        // And any two arms either way round: won one way is lost the other.
        let (a, b) = ([7.0, 9.0, 8.0], [5.0, 8.0, 6.0]);
        assert_eq!((word(true, &a, &b), word(true, &b, &a)), ("won", "lost"));
        assert_eq!((word(false, &a, &b), word(false, &b, &a)), ("lost", "won"));
    }

    /// A cost is good the other way: a round's factor is the comparator's
    /// sample over the engine's, and the same edges stand on it.
    #[test]
    fn a_cost_is_won_where_the_engines_is_the_lower() {
        assert_eq!(word(false, &C, &[99.0, 120.0, 99.0, 120.0, 99.0]), "won");
        assert_eq!(
            word(false, &C, &[94.0, 130.0, 130.0, 130.0, 130.0]),
            "mixed win"
        );
        assert_eq!(word(false, &C, &[105.0; 5]), "level");
        assert_eq!(word(false, &C, &[105.01; 5]), "won");
        assert_eq!(word(false, &[105.01; 5], &C), "lost");
        assert_eq!(word(false, &C, &[95.0, 130.0, 130.0, 130.0, 130.0]), "won");
        assert_eq!(
            word(false, &C, &[94.99, 130.0, 130.0, 130.0, 130.0]),
            "mixed win"
        );
        assert_eq!(
            word(false, &[94.99, 130.0, 130.0, 130.0, 130.0], &C),
            "mixed loss"
        );
        // And the direction is the gate's, by the quantity's name.
        assert!(up("reads_per_s") && !up("p50_us") && !up("bytes_on_disk_per_byte"));
    }

    /// What a standing carries beside its verdict: the ratio of the
    /// medians, which a title prints, and the rounds' geometric mean.
    #[test]
    fn a_standing_carries_the_medians_ratio_and_the_rounds_mean() {
        let s = whole(true, &[100.0, 400.0, 400.0], &[100.0; 3]).expect("a standing");
        assert_eq!(
            (s.verdict, s.factor, s.samples),
            (Verdict::Won, 4.0, (3, 3))
        );
        let mean = s.mean.expect("the arms have rounds");
        assert!((mean - 16f64.powf(1.0 / 3.0)).abs() < 1e-12, "{mean}");
        let s = whole(false, &[200.0; 3], &[100.0; 3]).expect("a standing");
        assert_eq!(
            (s.verdict, s.factor, s.mean),
            (Verdict::Lost, 0.5, Some(0.5))
        );
    }

    /// No verdict where the samples are not the same rounds: the arms
    /// hold different counts, or as many as each other and fewer than
    /// the reps one ran. Counted apart from level, with the medians'
    /// ratio still said.
    #[test]
    fn arms_whose_samples_are_not_the_same_rounds_are_unpaired() {
        let reps = |samples, whole| Reps {
            samples,
            whole,
            took: None,
        };
        let (m, c) = ([300.0; 5], [100.0; 5]);
        let unpaired = |mine, theirs| {
            let s = standing("reads_per_s", mine, theirs).expect("a standing");
            assert_eq!(
                (s.verdict, s.factor, s.mean),
                (Verdict::Unpaired, 3.0, None)
            );
            s.samples
        };
        assert_eq!(unpaired(reps(&m[..4], 5), reps(&c, 5)), (4, 5));
        assert_eq!(unpaired(reps(&m, 5), reps(&c[..3], 5)), (5, 3));
        // As many as each other, each a rep short: which rep is not said.
        assert_eq!(unpaired(reps(&m[..4], 5), reps(&c[..4], 5)), (4, 4));
        assert_eq!(unpaired(reps(&m[..4], 4), reps(&c[..4], 5)), (4, 4));
        assert_eq!(unpaired(reps(&m[..4], 5), reps(&c[..4], 4)), (4, 4));
        // And whole on both sides, it has its rounds.
        let s = standing("reads_per_s", reps(&m[..4], 4), reps(&c[..4], 4)).expect("a standing");
        assert_eq!(s.verdict, Verdict::Won);
    }

    #[test]
    fn an_arm_with_no_median_above_zero_has_no_standing() {
        assert_eq!(word(true, &[0.0; 3], &[100.0; 3]), "none");
        assert_eq!(word(true, &[100.0; 3], &[0.0; 3]), "none");
        assert_eq!(word(false, &[0.0; 3], &[0.0; 3]), "none");
        assert_eq!(word(true, &[], &[]), "none");
        // A round with a zero in it, the medians above zero: a round the
        // engine's cost was nothing in is no round behind, one both were
        // nothing in is ahead for neither, and one the comparator's rate
        // was nothing in is no round behind either.
        assert_eq!(word(false, &[0.0, 50.0, 50.0], &[100.0; 3]), "won");
        assert_eq!(
            word(false, &[0.0, 50.0, 50.0], &[0.0, 100.0, 100.0]),
            "level"
        );
        assert_eq!(word(true, &[100.0; 3], &[0.0, 50.0, 50.0]), "won");
        assert_eq!(word(true, &[0.0, 50.0, 50.0], &[100.0; 3]), "lost");
    }

    /// An arm whose snapshot kept nothing on disk is ahead of one whose kept
    /// its store, either way round, and two that kept nothing are level.
    #[test]
    fn a_snapshot_that_kept_nothing_stands_ahead_of_one_that_kept_its_store() {
        let q = "kept_disk_bytes_per_byte";
        let verdict = |m: &[f64], c: &[f64]| {
            let of = |samples, whole| Reps {
                samples,
                whole,
                took: None,
            };
            standing(q, of(m, 3), of(c, 3)).map(|s| (s.verdict, s.factor))
        };
        let (none, store) = ([0.0; 3], [2.5; 3]);
        assert_eq!(verdict(&store, &none), Some((Verdict::Lost, 0.02)));
        assert_eq!(verdict(&none, &store), Some((Verdict::Won, 50.0)));
        assert_eq!(verdict(&none, &[0.04; 3]), Some((Verdict::Level, 1.0)));
    }

    /// The times of a pass whose writer goes at its engine's own rate are
    /// no cell of a row that holds an offered rate, where the device's bytes
    /// are; and a row without one is counted by them.
    #[test]
    fn the_times_beside_a_writer_are_cells_where_every_arm_has_the_same_updates() {
        let d = Durable;
        let unpaced = |arm| {
            [
                (
                    arm,
                    d,
                    "beside-rewrite",
                    "reads_per_s",
                    10_000,
                    &[1.0; 3][..],
                ),
                (arm, d, "beside-rewrite", "updates_per_s", 10_000, &[1.0; 3]),
                (
                    arm,
                    d,
                    "beside-rewrite",
                    "device_bytes_per_byte",
                    10_000,
                    &[1.0; 3],
                ),
            ]
        };
        let paced = |arm| {
            [
                (arm, d, "beside-10k", "reads_per_s", 10_000, &[1.0; 3][..]),
                (arm, d, "beside-10k", "updates_per_s", 10_000, &[1e4; 3]),
            ]
        };
        let old = [unpaced("supdb"), unpaced("lmdb")].concat();
        let new = [&old[..], &paced("supdb"), &paced("lmdb")].concat();
        let of = |ms: &[M]| {
            let r = row("1", ms);
            let mut of: Vec<_> = of_row("c", &r, &[])
                .0
                .into_iter()
                .map(|c| (c.workload, c.quantity))
                .collect();
            of.sort();
            of.iter()
                .map(|(w, q)| format!("{w} {q}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            of(&old),
            [
                "beside-rewrite device_bytes_per_byte",
                "beside-rewrite reads_per_s",
                "beside-rewrite updates_per_s"
            ]
        );
        assert_eq!(
            of(&new),
            [
                "beside-10k reads_per_s",
                "beside-rewrite device_bytes_per_byte"
            ]
        );
        assert!(diagnostic(true, "beside", "commit_p99_us"));
        assert!(diagnostic(true, "beside-rewrite", READ_AMPLIFICATION));
        assert!(!diagnostic(false, "beside", READ_AMPLIFICATION));
        assert!(!diagnostic(true, "beside-30k", READ_AMPLIFICATION));
        assert!(!diagnostic(true, "beside-30k", "commit_p99_us"));
    }

    /// A rate offered is won by the arm that held it in every rep where the
    /// other did not, whatever the samples, and by neither where neither
    /// did; one whose row has no rate made is a rung without the arm.
    #[test]
    fn an_offered_rate_one_arm_alone_held_is_that_arms_cell() {
        let of = |ours: &[f64], theirs: Option<&[f64]>| -> Vec<(Verdict, f64)> {
            let mut ms: Vec<M> = Vec::new();
            for (arm, made) in [("supdb", Some(ours)), ("lmdb", theirs)] {
                let Some(made) = made else { continue };
                let reads = made.iter().filter(|m| **m >= 95_000.0).count();
                ms.push((arm, Durable, "beside-100k", "updates_per_s", 10_000, made));
                if reads > 0 {
                    let r = &[1.0; 3][..reads];
                    ms.push((arm, Durable, "beside-100k", "reads_per_s", 10_000, r));
                }
            }
            let r = row("1", &ms);
            let cells = of_row("c", &r, &[]).0;
            assert!(cells.iter().all(|c| c.quantity == "reads_per_s"));
            for c in &cells {
                assert_eq!(c.standing.by_rate, c.standing.verdict != Verdict::Level);
                assert_eq!(line(c).contains("one alone held"), c.standing.by_rate);
            }
            cells
                .iter()
                .map(|c| (c.standing.verdict, c.standing.factor))
                .collect()
        };
        let (held, missed) = ([95_000.0; 3], [38_000.0; 3]);
        // A rep missed is a rate not held.
        let once = [95_000.0, 94_999.0, 95_000.0];
        assert_eq!(of(&held, Some(&held)), [(Verdict::Level, 1.0)]);
        assert_eq!(of(&held, Some(&missed)), [(Verdict::Won, 2.5)]);
        assert_eq!(of(&missed, Some(&held)), [(Verdict::Lost, 0.4)]);
        assert_eq!(of(&held, Some(&once)), [(Verdict::Won, 1.0)]);
        assert_eq!(of(&once, Some(&held)), [(Verdict::Lost, 1.0)]);
        assert_eq!(of(&missed, Some(&missed)), []);
        assert_eq!(of(&once, Some(&once)), []);
        assert_eq!(of(&held, None), []);
        // The best fixed layout is of the arms that have the time.
        let fixed = |ours: &[f64], theirs: &[f64]| {
            let (w, q) = ("beside-100k", "reads_per_s");
            let r = row(
                "1",
                &[
                    ("supdb", Durable, w, "updates_per_s", 10_000, ours),
                    ("supdb", Durable, w, q, 10_000, &[1.0; 2]),
                    ("supdb-nocache", Durable, w, "updates_per_s", 10_000, theirs),
                    ("supdb-nocache", Durable, w, q, 10_000, &[1.0; 2]),
                ],
            );
            let of = best_fixed("c", &r);
            of.iter().filter(|c| c.quantity == q).count()
        };
        let (held, once) = ([95_000.0; 2], [95_000.0, 1.0]);
        assert_eq!(fixed(&held, &held), 1);
        assert_eq!((fixed(&held, &once), fixed(&once, &held)), (0, 0));
    }

    /// The RocksDB that keeps its memtable stands in a row in memory, the one
    /// that flushes it under a limit and in a row of a build without the first,
    /// on a later day too, and in each the other is a cell and in no share.
    #[test]
    fn a_rows_limit_and_build_say_which_rocksdb_stands() {
        let (keeps, flushes) = ("rocksdb-tuned-memtable", "rocksdb-tuned");
        let nosync = ("rocksdb-tuned-nosync-memtable", "rocksdb-tuned-nosync");
        let q = "reads_per_s";
        let at = |arm, g, v: &'static [f64; 3]| (arm, g, "read", q, 10_000, &v[..]);
        let ms = [
            at("supdb", Durable, &[2.0; 3]),
            at(keeps, Durable, &[9.0; 3]),
            at(flushes, Durable, &[1.0; 3]),
            at("supdb-nosync", Buffered, &[2.0; 3]),
            at(nosync.0, Buffered, &[9.0; 3]),
            at(nosync.1, Buffered, &[1.0; 3]),
        ];
        // Under a limit an arm of RocksDB's says it had one heap, in every
        // pass of it.
        let limited = |heaps: &'static [f64]| {
            let of = [(flushes, Durable), (nosync.1, Buffered)];
            let (audit, n) = (crate::run::AUDIT_WORKLOAD, crate::run::MALLOC_HEAPS);
            let heaps = of.map(|(a, g)| (a, g, audit, n, 10_000, heaps));
            let mut r = keeping(&[&ms[..], &heaps].concat());
            r.machine.mem_limit_bytes = Some(1 << 30);
            r
        };
        let without = [&[][..], &[1.0, 2.0, 1.0]].map(|h| rocksdb_unstood(&limited(h)));
        for of in &without {
            assert_eq!(
                of.iter().map(|w| w.0).collect::<Vec<_>>(),
                [Durable, Buffered]
            );
            let why = "ran rocksdb-tuned under a memory limit without one heap";
            assert!(of[0].1.contains(why), "{of:?}");
        }
        let of = [
            (keeping(&ms), true),
            (row("20270101T000000Z", &ms), false),
            (limited(&[1.0; 3]), false),
        ];
        for (r, keeps_stands) in of {
            let cells = of_row("c", &r, &[]).0;
            assert_eq!(cells.len(), 4);
            for c in &cells {
                let stands = c.comparator.ends_with("-memtable") == keeps_stands;
                assert_eq!(c.stands, stands, "{} of {}", c.comparator, r.utc);
                assert_eq!(stands_for_engine(&r, &c.comparator), stands);
            }
            let won = cells
                .iter()
                .filter(|c| c.stands)
                .map(|c| c.standing.verdict);
            let verdict = if keeps_stands {
                Verdict::Lost
            } else {
                Verdict::Won
            };
            assert!(won.eq([verdict; 2]), "{cells:?}");
            assert_eq!(rocksdb_unstood(&r), []);
        }
        assert!(COMPARATORS.contains(&keeps) && COMPARATORS.contains(&nosync.0));
        // The long passes in memory run the one that stands there.
        let long = crate::long::ARMS.iter().find(|a| a.starts_with("rocksdb"));
        assert_eq!(long, Some(&rocksdb_in(&keeping(&ms))[0].0));
    }

    /// A row that holds RocksDB and not the arm that stands for it is named
    /// with both, a guarantee at a time, and of its cells against RocksDB those
    /// of that guarantee alone are in no count.
    #[test]
    fn a_row_without_the_arm_that_stands_for_rocksdb_is_named_and_not_counted() {
        let q = "reads_per_s";
        let at = |arm, g| (arm, g, "read", q, 10_000, &[1.0; 3][..]);
        let of = keeping;
        let own = [at("supdb", Durable), at("lmdb", Durable)];
        assert_eq!(rocksdb_unstood(&of(&own)), [], "no RocksDB");
        let without = of(&[own[0], own[1], at("rocksdb-tuned", Durable)]);
        let [(Durable, why)] = &rocksdb_unstood(&without)[..] else {
            panic!("not the durable guarantee alone");
        };
        assert!(
            why.ends_with(
                "holds rocksdb-tuned and not rocksdb-tuned-memtable, which stands for RocksDB"
            ),
            "{why}"
        );
        // The arm of the other guarantee stands for neither.
        let buffered = of(&[
            own[0],
            at("rocksdb-tuned-memtable", Durable),
            at("supdb-nosync", Buffered),
            at("rocksdb-nosync", Buffered),
        ]);
        let [(Buffered, why)] = &rocksdb_unstood(&buffered)[..] else {
            panic!("not the buffered guarantee alone");
        };
        assert!(why.contains("not rocksdb-tuned-nosync-memtable,"), "{why}");
        assert_eq!(rocksdb_missing(&buffered), rocksdb_unstood(&buffered));
        // One with another comparator and no RocksDB is told of apart, and
        // one with none, or with the arm that stands, is not.
        let missing = |ms: &[M]| {
            let all = rocksdb_missing(&of(ms)).into_iter();
            all.map(|(g, why)| (g, why.split_once(" holds ").unwrap().1.to_string()))
                .collect::<Vec<_>>()
        };
        let none = |arm| format!("no {arm}, which stands for RocksDB");
        assert_eq!(missing(&own), [(Durable, none("rocksdb-tuned-memtable"))]);
        let nosync = [
            at("rocksdb-tuned-memtable", Durable),
            at("lmdb-nosync", Buffered),
        ];
        let buffered_alone = (Buffered, none("rocksdb-tuned-nosync-memtable"));
        assert_eq!(missing(&nosync), [buffered_alone]);
        assert_eq!(missing(&own[..1]), []);
        assert_eq!(missing(&[own[1], nosync[0]]), []);
        // Counted from a directory, the row gives its cell of LMDB alone.
        // The other holds its durable cell and not its buffered one, and a row
        // of RocksDB alone gives none and is said to be there.
        let alone = of(&[own[0], at("rocksdb-tuned", Durable)]);
        for (r, wants, why) in [
            (
                &without,
                &["lmdb"][..],
                "durable not counted against RocksDB",
            ),
            (
                &buffered,
                &["rocksdb-tuned-memtable"],
                "buffered not counted against RocksDB",
            ),
            (&alone, &[], "durable not counted against RocksDB"),
        ] {
            let dir =
                std::env::temp_dir().join(format!("supdb-cells-unstood-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            r.write(&dir).unwrap();
            let read = of_runs(&dir, r.scale).unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
            let named: Vec<_> = read.cells.iter().map(|c| c.comparator.as_str()).collect();
            assert_eq!(named, wants);
            let text = render(r.scale, &read, false);
            assert!(
                text.starts_with(&format!("quick {}\n", r.class())),
                "{text}"
            );
            assert_eq!(text.matches("not counted against RocksDB").count(), 1);
            assert!(text.contains(why), "{text}");
        }
    }

    fn printed(cells: &[Cell], list: bool) -> String {
        let read = Read {
            cells: cells.to_vec(),
            refused: Vec::new(),
        };
        render(Scale::Quick, &read, list)
    }

    /// A refusal is of a row whose cells would have counted: an older row's
    /// is not said where a newer one gave the guarantee.
    #[test]
    fn a_refusal_is_not_said_of_a_row_a_newer_one_stands_before() {
        let at = |arm| (arm, Durable, "read", "reads_per_s", 10_000, &[1.0; 3][..]);
        let old = keeping(&[at("supdb"), at("rocksdb-tuned")]);
        let mut new = keeping(&[at("supdb"), at("rocksdb-tuned-memtable")]);
        new.utc = "20260102T000000Z".into();
        let dir = std::env::temp_dir().join(format!("supdb-cells-older-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        old.write(&dir).unwrap();
        new.write(&dir).unwrap();
        let read = of_runs(&dir, new.scale).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((read.cells.len(), read.refused.len()), (1, 0));
    }

    /// A row in memory of a build whose RocksDB that keeps its memtable stands.
    fn keeping(ms: &[M]) -> Row {
        Row {
            rocksdb_keeps: true,
            ..row("20260101T000000Z", ms)
        }
    }

    /// The arms that price a comparator's setting are read as cells and are
    /// in no engine's share.
    #[test]
    fn an_arm_that_prices_a_setting_stands_for_no_engine() {
        let main = ["lmdb", "lmdb-nordahead", "lmdb-nosync", "rocksdb-tuned"];
        let more = ["rocksdb-tuned-lz4", "rocksdb-plain", "rocksdb-tuned-nosync"];
        let prices = [
            "lmdb-writemap",
            "rocksdb-tuned-memtable",
            "rocksdb-tuned-nosync-memtable",
            "rocksdb-tuned-smallbuffers",
            "rocksdb-tuned-lz4-block4k",
            "rocksdb-tuned-nosync-smallbuffers",
            "faster-readcache",
        ];
        for c in COMPARATORS {
            let stands = main.contains(&c) || more.contains(&c);
            let stands =
                stands || ["lmdb-nosync-writemap", "rocksdb-nosync", "faster"].contains(&c);
            assert_eq!(stands_for_engine(&row("1", &[]), c), stands, "{c}");
            assert_eq!(!stands, prices.contains(&c), "{c}");
        }
        let q = "reads_per_s";
        let at = |arm| (arm, Durable, "read", q, 10_000, &[1.0; 3][..]);
        let r = row("1", &[at("supdb"), at(FIRST[0]), at("lmdb"), at(prices[1])]);
        let cells = of_row("c", &r, &[]).0;
        assert_eq!(cells.len(), 2);
        assert_eq!(shares(&cells).unwrap().cells, 1);
    }

    /// The cells are the times and three amplifications; a bounded
    /// row's counts an operation are diagnostics, under any suffix, and
    /// read amplification, their sum, is not.
    #[test]
    fn a_count_an_operation_is_a_diagnostic_and_an_amplification_is_a_cell() {
        for q in [
            "read_bytes_per_op",
            "bg_read_bytes_per_op",
            "bg_read_bytes_per_op_3t",
            "majfaults_per_op",
            "refaults_per_op_lag10pct",
            "refaults_per_op_upd10pct",
            "read_us_per_io",
        ] {
            assert!(diagnostic(false, "read", q), "{q}");
        }
        for q in [
            "reads_per_s",
            "p99_us",
            "open_ms",
            "device_bytes_per_byte",
            "bytes_on_disk_per_byte",
            READ_AMPLIFICATION,
            "device_read_bytes_per_op_3t",
        ] {
            assert!(!diagnostic(false, "read", q), "{q}");
        }
        // Every one of the five counts is a diagnostic, and so is what
        // the list of cells does not name: a quantity the suite gains is
        // one until it is named a cell.
        assert!(crate::run::COUNTS
            .iter()
            .all(|(q, _)| diagnostic(false, "read", q)));
        for q in [
            "handed_bytes_per_byte",
            "fs_bytes_per_byte",
            "held_memory_bytes_per_byte",
            "kept_memory_bytes_per_byte",
            "unrecovered_batches",
            "cold_open_read_bytes",
            "cold_open_noverify_read_bytes",
            "replayed_log_bytes",
            "seal_threshold_bytes",
            "read_us_per_io_3t",
            "a_quantity_nobody_named",
            "ops",
            "first_read_us",
            "cold_open_noverify_first_read_us",
        ] {
            assert!(diagnostic(false, "read", q), "{q}");
        }
        // The times, by their names, under any suffix; and space under
        // a held snapshot.
        for q in [
            "ops_per_s_1t",
            "entries_per_s_lag100pct",
            "entries_per_s_upd100pct",
            "updates_per_s",
            "p50_us",
            "p999_us",
            "commit_p99_us",
            "cold_open_ms",
            "held_disk_bytes_per_byte",
            "kept_disk_bytes_per_byte",
        ] {
            assert!(!diagnostic(false, "read", q), "{q}");
        }
        assert!(!up("held_disk_bytes_per_byte") && !up("kept_disk_bytes_per_byte"));
        // An amplification is a cost, read amplification by its parts'
        // direction under its suffix.
        for q in [
            "device_bytes_per_byte",
            "bytes_on_disk_per_byte",
            READ_AMPLIFICATION,
            "device_read_bytes_per_op_lag1pct",
            "device_read_bytes_per_op_upd1pct",
        ] {
            assert!(!up(q), "{q}");
        }
    }

    /// Read amplification under one byte an operation is one byte: a cell
    /// both arms read next to nothing in is level, by their medians, and
    /// a round with nothing read in it still has its factor.
    #[test]
    fn read_amplification_next_to_nothing_on_both_sides_is_level() {
        let read = |mine: &[f64], theirs: &[f64]| {
            let reps = |samples| Reps {
                samples,
                whole: 3,
                took: None,
            };
            standing(READ_AMPLIFICATION, reps(mine), reps(theirs)).expect("a standing")
        };
        let s = read(&[0.0, 0.0, 0.004], &[0.9, 0.0, 0.5]);
        assert_eq!(
            (s.verdict, s.mean, s.samples),
            (Verdict::Level, None, (3, 3))
        );
        // Both medians under a byte, whatever one round read.
        assert_eq!(read(&[0.5, 0.5, 900.0], &[0.9; 3]).verdict, Verdict::Level);
        // A median at the byte is not under it, and the rounds are read,
        // each side's under a byte as a byte.
        let s = read(&[1.0, 1.0, 900.0], &[0.9; 3]);
        assert_eq!(s.verdict, Verdict::Lost);
        assert!((s.mean.expect("rounds") - 900f64.powf(-1.0 / 3.0)).abs() < 1e-12);
        // Nothing read against something read is a factor, not no cell.
        let s = read(&[0.0; 3], &[500.0, 0.0, 500.0]);
        assert_eq!((s.verdict, s.factor), (Verdict::Won, 500.0));
        assert_eq!(read(&[500.0; 3], &[0.0; 3]).verdict, Verdict::Lost);
        // And no other quantity has the floor: a cost of nothing on both
        // sides has no standing.
        let reps = |samples| Reps {
            samples,
            whole: 3,
            took: None,
        };
        assert!(standing("p50_us", reps(&[0.0; 3]), reps(&[0.0; 3])).is_none());
    }

    /// The disk a held snapshot keeps under a hundredth of the bytes stored
    /// is a hundredth: an engine that kept none is a cell against one that
    /// kept some, lost by the one that did, and two that kept next to none
    /// are level.
    #[test]
    fn an_engine_that_kept_no_disk_under_a_snapshot_is_held_against_one_that_did() {
        let kept = |mine: &[f64], theirs: &[f64]| {
            let reps = |samples| Reps {
                samples,
                whole: 3,
                took: None,
            };
            standing("held_disk_bytes_per_byte", reps(mine), reps(theirs)).expect("a standing")
        };
        let s = kept(&[5.0; 3], &[0.0; 3]);
        assert_eq!((s.verdict, s.factor), (Verdict::Lost, 0.002));
        assert_eq!(kept(&[0.0; 3], &[1.8; 3]).verdict, Verdict::Won);
        assert_eq!(kept(&[0.0; 3], &[0.0; 3]).verdict, Verdict::Level);
        assert_eq!(kept(&[0.009; 3], &[0.001; 3]).verdict, Verdict::Level);
        // At the floor and over it the medians are read as they stand.
        assert_eq!(kept(&[0.02; 3], &[0.01; 3]).verdict, Verdict::Lost);
    }

    /// The default against the arms that fix a choice of its: each by the
    /// suite's rule, the times apart from the amplifications, and the best
    /// layout of each cell by the regret, in the direction its quantity has.
    /// An arm that fixes no layout is in no best, however fast.
    #[test]
    fn the_default_is_read_against_its_fixed_arms_and_the_best_layout_of_them() {
        let mut ms: Vec<M> = Vec::new();
        for (arm, rate, tail, bytes) in [
            ("supdb", &[96.0; 3], &[4.0; 3], &[2.0; 3]),
            ("supdb-nocache", &[100.0; 3], &[8.0; 3], &[2.0; 3]),
            ("supdb-nozpages", &[50.0; 3], &[1.0; 3], &[1.0; 3]),
            ("supdb-settle", &[900.0; 3], &[0.1; 3], &[2.0; 3]),
            // Ahead of the default by less than a tenth: lost, and not listed.
            ("supdb-noadvice", &[103.0; 3], &[4.0; 3], &[2.0; 3]),
            ("lmdb", &[900.0; 3], &[0.1; 3], &[1.0; 3]),
        ] {
            ms.push((arm, Durable, "read", "reads_per_s", 10_000, rate));
            ms.push((arm, Durable, "read", "p50_us", 10_000, tail));
            ms.push((
                arm,
                Durable,
                "load",
                "bytes_on_disk_per_byte",
                10_000,
                bytes,
            ));
        }
        let r = row("20260101T000000Z", &ms);
        let best = best_fixed("c", &r);
        let said: Vec<(&str, &str, f64)> = best
            .iter()
            .map(|c| (&*c.quantity, &*c.comparator, c.standing.factor))
            .collect();
        assert_eq!(
            said,
            [
                ("p50_us", "supdb-nozpages", 0.25),
                ("reads_per_s", "supdb-nocache", 0.96)
            ]
        );
        // Three equal arms, each the best of one round: picked by the round it
        // is read by, the best would be ahead in every one, and picked by the
        // others it is not. An arm with a round missing is not picked.
        let q = "reads_per_s";
        let mut chance: Vec<M> = Vec::new();
        for (arm, samples) in [
            ("supdb", &[100.0, 100.0, 100.0][..]),
            ("supdb-nozpages", &[120.0, 100.0, 100.0]),
            ("supdb-nocache", &[100.0, 120.0, 100.0]),
            ("supdb-cache256", &[100.0, 100.0, 120.0]),
            ("supdb-cache256tofit", &[900.0, 900.0]),
        ] {
            chance.push((arm, Durable, "read", q, 10_000, samples));
        }
        let of = best_fixed("c", &row("20260101T000000Z", &chance));
        assert_eq!(of.len(), 1);
        assert_eq!(of[0].standing.mean, Some(1.0), "{of:?}");

        let g = regret(&best).unwrap();
        let (fast, slow) = (1.0 / 0.96, 4.0);
        assert_eq!(g.cells, 2);
        assert!((g.median - (fast + slow) / 2.0).abs() < 1e-9, "{g:?}");
        assert!((g.p90 - (fast + 0.9 * (slow - fast))).abs() < 1e-9, "{g:?}");
        assert_eq!(regret(&[]), None);
        // Over its rounds' mean, as its verdict is, and not its median's round.
        let one: [M; 2] = [
            ("supdb", Durable, "read", q, 10_000, &[100.0, 100.0, 800.0]),
            ("supdb-nocache", Durable, "read", q, 10_000, &[100.0; 3]),
        ];
        let g = regret(&best_fixed("c", &row("20260101T000000Z", &one))).unwrap();
        assert!((g.median - 0.5).abs() < 1e-9, "{g:?}");

        let rows = [("c".to_string(), r)];
        let text = render_fixed(&rows, true);
        let none = "mixed win 0, level";
        for want in [
            format!(
                "  supdb-nozpages (no compressed copy of the records)\n    \
                 times: won 1, {none} 0, mixed loss 0, lost 1, unpaired 0, of 2 cells\n    \
                 amplifications: won 0, {none} 0, mixed loss 0, lost 1, unpaired 0, of 1 cells\n"
            ),
            format!(
                "  supdb-nocache (no block cache)\n    \
                 times: won 1, {none} 1, mixed loss 0, lost 0, unpaired 0, of 2 cells\n"
            ),
            "  supdb-settle (not a layout, writes filed at the commit)\n".to_string(),
            "over 2 times: 2.52x its time at the median, 3.70x at the 90th percentile\n"
                .to_string(),
            "  c 20260101T000000Z: 3 times lost to a fixed arm by more than a tenth\n".to_string(),
        ] {
            assert!(text.contains(&want), "{want}\n{text}");
        }
        // The list is the times alone, the furthest behind first.
        let list = text.split("more than a tenth\n").nth(1).unwrap();
        assert_eq!(list.lines().count(), 3, "{list}");
        assert!(!list.contains("bytes_on_disk"), "{list}");
        assert!(list.lines().next().unwrap().contains("p50_us"), "{list}");
        assert!(
            list.lines().last().unwrap().contains("supdb-nozpages"),
            "{list}"
        );
        assert!(!render_fixed(&rows, false).contains("more than a tenth"));
    }

    /// The encrypted roster's pairs are read by the one rule and the one
    /// direction a quantity has: more commits a second is better, a longer
    /// tail and more bytes are worse, whichever arm they are of.
    #[test]
    fn the_encrypted_pairs_are_read_by_the_same_rule_and_direction() {
        let r = row(
            "20260101T000000Z",
            &[
                (
                    "supdb-cipher",
                    Durable,
                    "load",
                    "ops_per_s",
                    10_000,
                    &[200.0; 3],
                ),
                (
                    "lmdb3-enc",
                    Durable,
                    "load",
                    "ops_per_s",
                    10_000,
                    &[100.0; 3],
                ),
                ("supdb", Durable, "load", "ops_per_s", 10_000, &[400.0; 3]),
                ("supdb-cipher", Durable, "read", "p50_us", 10_000, &[2.0; 3]),
                ("lmdb3-enc", Durable, "read", "p50_us", 10_000, &[4.0; 3]),
                (
                    "supdb-cipher",
                    Durable,
                    "recover",
                    "cold_open_ms",
                    10_000,
                    &[8.0; 3],
                ),
                (
                    "lmdb3-enc",
                    Durable,
                    "recover",
                    "cold_open_ms",
                    10_000,
                    &[4.0; 3],
                ),
                (
                    "supdb-ingestcipher",
                    Buffered,
                    "load",
                    "ops_per_s",
                    10_000,
                    &[100.0; 3],
                ),
                (
                    "rocksdb-tuned-nosync-enc",
                    Buffered,
                    "load",
                    "ops_per_s",
                    10_000,
                    &[100.0; 3],
                ),
            ],
        );
        let text = render_encrypted(&r, false);
        assert_eq!(
            text,
            "  supdb-cipher against lmdb3-enc: won 2, mixed win 0, level 0, mixed loss 0, lost 1, \
             unpaired 0, of 3 cells\n  \
             supdb-cipher against supdb: won 0, mixed win 0, level 0, mixed loss 0, lost 1, \
             unpaired 0, of 1 cells\n  \
             supdb-ingestcipher against rocksdb-tuned-nosync-enc: won 0, mixed win 0, level 1, \
             mixed loss 0, lost 0, unpaired 0, of 1 cells\n"
        );
        assert!(render_encrypted(&r, true).contains(
            "supdb-cipher against lmdb3-enc  durable  recover cold_open_ms at 10000 keys\n"
        ));
        // Every arm named is one the suite has.
        for (own, others) in ENCRYPTED {
            for a in [own].iter().chain(&others) {
                assert!(
                    crate::engines::ENC_ARMS.contains(a)
                        || crate::engines::ENC_BUFFERED_ARMS.contains(a),
                    "{a}"
                );
            }
        }
    }

    /// A bounded row's read amplification is its two read counts summed
    /// round by round, under their suffix, and is the cell; the counts
    /// themselves are in no cell. The owner's example: RocksDB's
    /// background read next to nothing and its own threads the most.
    #[test]
    fn read_amplification_is_the_two_counts_summed_and_the_counts_are_no_cells() {
        let r = row(
            "20260101T000000Z",
            &[
                (
                    "supdb",
                    Durable,
                    "read",
                    "read_bytes_per_op",
                    10_000,
                    &[121.0, 125.0, 140.0],
                ),
                (
                    "supdb",
                    Durable,
                    "read",
                    "bg_read_bytes_per_op",
                    10_000,
                    &[57.0, 52.0, 73.0],
                ),
                (
                    "rocksdb-tuned-lz4",
                    Durable,
                    "read",
                    "read_bytes_per_op",
                    10_000,
                    &[440.0, 415.0, 505.0],
                ),
                (
                    "rocksdb-tuned-lz4",
                    Durable,
                    "read",
                    "bg_read_bytes_per_op",
                    10_000,
                    &[0.004, 0.0, 0.004],
                ),
                (
                    "supdb",
                    Durable,
                    "read",
                    "majfaults_per_op",
                    10_000,
                    &[0.5; 3],
                ),
                (
                    "rocksdb-tuned-lz4",
                    Durable,
                    "read",
                    "majfaults_per_op",
                    10_000,
                    &[0.1; 3],
                ),
                // Under a suffix, and an arm that holds one part of the
                // two, or the two for different rounds, has no sum.
                (
                    "supdb",
                    Durable,
                    "scan",
                    "read_bytes_per_op_3t",
                    10_000,
                    &[10.0; 3],
                ),
                (
                    "supdb",
                    Durable,
                    "scan",
                    "bg_read_bytes_per_op_3t",
                    10_000,
                    &[30.0; 3],
                ),
                (
                    "lmdb",
                    Durable,
                    "scan",
                    "read_bytes_per_op_3t",
                    10_000,
                    &[80.0; 3],
                ),
                (
                    "lmdb",
                    Durable,
                    "scan",
                    "bg_read_bytes_per_op_3t",
                    10_000,
                    &[0.0; 3],
                ),
                (
                    "rocksdb-tuned",
                    Durable,
                    "scan",
                    "read_bytes_per_op_3t",
                    10_000,
                    &[80.0; 3],
                ),
                (
                    "lmdb-nordahead",
                    Durable,
                    "scan",
                    "read_bytes_per_op_3t",
                    10_000,
                    &[80.0; 3],
                ),
                (
                    "lmdb-nordahead",
                    Durable,
                    "scan",
                    "bg_read_bytes_per_op_3t",
                    10_000,
                    &[1.0; 2],
                ),
            ],
        );
        let (cells, _) = of_row("c", &r, &[]);
        let got: Vec<String> = cells
            .iter()
            .map(|c| {
                format!(
                    "{} {} {} {} {:.3}",
                    c.comparator,
                    c.workload,
                    c.quantity,
                    c.standing.verdict.word(),
                    c.standing.mean.unwrap_or(f64::NAN)
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                "rocksdb-tuned-lz4 read device_read_bytes_per_op won 2.395",
                "lmdb scan device_read_bytes_per_op_3t won 2.000",
            ]
        );
        // And in the figures: read amplification's title says the
        // verdict, a diagnostic's says what it shows and no more.
        let dir =
            std::env::temp_dir().join(format!("supdb-bench-cells-amp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        r.write(&dir).expect("the row is written");
        let drawn = crate::figures::render_all(&dir, &dir.join("figures"), Scale::Quick)
            .expect("the figures draw");
        let title = |name: &str| {
            let of: Vec<&str> = drawn
                .iter()
                .filter(|d| d.path.file_name().is_some_and(|f| f == name))
                .map(|d| d.title.as_str())
                .collect();
            // The class's own and the copy under `latest`.
            assert!(
                !of.is_empty() && of.iter().all(|t| *t == of[0]),
                "{name}: {of:?}"
            );
            of[0].to_string()
        };
        assert_eq!(
            title("quick-read-device_read_bytes_per_op-durable.svg"),
            "At 10⁴ keys supdb is 2.4× ahead of RocksDB (LZ4)"
        );
        for name in [
            "quick-read-read_bytes_per_op-durable.svg",
            "quick-read-bg_read_bytes_per_op-durable.svg",
            "quick-read-majfaults_per_op-durable.svg",
        ] {
            let t = title(name);
            assert!(
                !t.contains("ahead") && !t.contains("behind") && !t.contains("level"),
                "{t}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The first version is read in today's cells against the same
    /// comparators, its arm the one in the cell's guarantee: a cell where
    /// it has no arm, or its arm no samples, is one it cannot run, and
    /// `bench cells` prints both engines' counts and each one's share of
    /// the cells won. A row with no arm of it reads as before.
    #[test]
    fn the_first_version_is_counted_in_todays_cells() {
        let mut ms: Vec<M> = vec![
            ("supdb", Durable, "read", "reads_per_s", 10_000, &[200.0; 3]),
            ("lmdb", Durable, "read", "reads_per_s", 10_000, &[100.0; 3]),
            ("supdb", Durable, "load", "ops_per_s", 10_000, &[100.0; 3]),
            ("lmdb", Durable, "load", "ops_per_s", 10_000, &[100.0; 3]),
            (
                "supdb",
                Durable,
                "scan",
                "entries_per_s",
                10_000,
                &[100.0; 3],
            ),
            (
                "lmdb",
                Durable,
                "scan",
                "entries_per_s",
                10_000,
                &[100.0; 3],
            ),
            (
                "supdb-ingest",
                Buffered,
                "read",
                "reads_per_s",
                10_000,
                &[200.0; 3],
            ),
            (
                "lmdb-nosync",
                Buffered,
                "read",
                "reads_per_s",
                10_000,
                &[100.0; 3],
            ),
            (
                "supdb-heldpartinplace",
                Memory,
                "read",
                "reads_per_s",
                10_000,
                &[100.0; 3],
            ),
            ("faster", Memory, "read", "reads_per_s", 10_000, &[200.0; 3]),
        ];
        let (before, _) = of_row("c", &row("20260101T000000Z", &ms), &[]);
        assert!(before.iter().all(|c| c.first.is_none()));
        let text = printed(&before, false);
        assert!(!text.contains("first version"), "{text}");
        assert_eq!(shares(&before), None);

        ms.push((
            "supdb-v0",
            Durable,
            "read",
            "reads_per_s",
            10_000,
            &[50.0; 3],
        ));
        // A cell it has with no median above zero: no standing.
        ms.push((
            "supdb-v0",
            Durable,
            "scan",
            "entries_per_s",
            10_000,
            &[0.0; 3],
        ));
        ms.push((
            "supdb-v0held",
            Memory,
            "read",
            "reads_per_s",
            10_000,
            &[300.0; 3],
        ));
        let (cells, _) = of_row("c", &row("20260101T000000Z", &ms), &[]);
        let got: Vec<String> = cells
            .iter()
            .map(|c| {
                format!(
                    "{} {} {}: {} / {}",
                    c.comparator,
                    c.workload,
                    c.quantity,
                    c.standing.verdict.word(),
                    match c.first {
                        None => "no row of it".to_string(),
                        Some(First::CannotRun) => "cannot run".to_string(),
                        Some(First::NoStanding(arm)) => format!("{arm} no standing"),
                        Some(First::Ran(arm, st)) => format!("{arm} {}", st.verdict.word()),
                    }
                )
            })
            .collect();
        let mut got = got;
        got.sort();
        assert_eq!(
            got,
            [
                "faster read reads_per_s: lost / supdb-v0held won",
                "lmdb load ops_per_s: level / cannot run",
                "lmdb read reads_per_s: won / supdb-v0 lost",
                "lmdb scan entries_per_s: level / supdb-v0 no standing",
                "lmdb-nosync read reads_per_s: won / cannot run",
            ]
        );
        let sh = shares(&cells).unwrap();
        assert_eq!(
            sh,
            Shares {
                cells: 5,
                today: 2,
                // The cell with no standing is one it ran and did not win;
                // the two it cannot run are in neither share.
                ran: 3,
                today_ran: 1,
                first: 1
            }
        );
        // A half is rounded up, and the shares are whole percent.
        assert_eq!(
            [(2, 5), (1, 3), (0, 3), (1, 8), (3, 8)].map(|(n, of)| percent(n, of)),
            [40, 33, 0, 13, 38]
        );
        let text = printed(&cells, false);
        assert!(
            text.contains(
                "  the first version, supdb-v0, against lmdb: won 0, mixed win 0, level 0, \
                 mixed loss 0, lost 1, unpaired 0, no standing 1, cannot run 1, of 3 cells"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "  the first version, no arm of it, against lmdb-nosync: won 0, mixed win 0, \
                 level 0, mixed loss 0, lost 0, unpaired 0, no standing 0, cannot run 1, of 1 \
                 cells"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "  of the 5 cells the first version can run 3, and of those it won 1, 33%, and \
                 today's engine 1, 33%; today's engine won 2 of them all\n"
            ),
            "{text}"
        );
    }

    /// A row's cells: every rung, each guarantee's own arm against the
    /// comparators the rung has, and nothing where a side is missing.
    #[test]
    fn a_rows_cells_are_its_own_arm_against_each_comparator_at_every_rung() {
        let r = row(
            "20260101T000000Z",
            &[
                ("supdb", Durable, "read", "reads_per_s", 10_000, &[200.0; 3]),
                ("supdb", Durable, "read", "reads_per_s", 30_000, &[100.0; 3]),
                ("lmdb", Durable, "read", "reads_per_s", 10_000, &[100.0; 3]),
                ("lmdb", Durable, "read", "reads_per_s", 30_000, &[200.0; 3]),
                // A comparator with one rung of the two, and one with a
                // rung the engine has not.
                (
                    "rocksdb-tuned",
                    Durable,
                    "read",
                    "reads_per_s",
                    10_000,
                    &[199.0; 3],
                ),
                (
                    "rocksdb-tuned",
                    Durable,
                    "read",
                    "reads_per_s",
                    100_000,
                    &[1.0; 3],
                ),
                // An arm that is neither the guarantee's own nor a
                // comparator is in no cell.
                (
                    "supdb-nocache",
                    Durable,
                    "read",
                    "reads_per_s",
                    10_000,
                    &[900.0; 3],
                ),
                // A cost, and the buffered guarantee's own arm.
                ("supdb", Durable, "read", "p50_us", 10_000, &[2.0; 3]),
                ("lmdb", Durable, "read", "p50_us", 10_000, &[4.0; 3]),
                (
                    "supdb-ingest",
                    Buffered,
                    "load",
                    "ops_per_s",
                    10_000,
                    &[50.0; 3],
                ),
                (
                    "lmdb-nosync",
                    Buffered,
                    "load",
                    "ops_per_s",
                    10_000,
                    &[100.0; 3],
                ),
                // Two of the engine's arms in one guarantee: the first of
                // `OWN` is the guarantee's own.
                (
                    "supdb-held",
                    Memory,
                    "read",
                    "reads_per_s",
                    10_000,
                    &[100.0; 3],
                ),
                (
                    "supdb-heldpartinplace",
                    Memory,
                    "read",
                    "reads_per_s",
                    10_000,
                    &[300.0; 3],
                ),
                ("faster", Memory, "read", "reads_per_s", 10_000, &[100.0; 3]),
                // A workload the engine alone ran.
                ("supdb", Durable, "scan", "entries_per_s", 10_000, &[7.0; 3]),
                // A round far behind among rounds far ahead.
                (
                    "supdb",
                    Durable,
                    "ycsb-A",
                    "ops_per_s",
                    10_000,
                    &[90.0, 300.0, 300.0],
                ),
                ("lmdb", Durable, "ycsb-A", "ops_per_s", 10_000, &[100.0; 3]),
                // The disk's bytes: a cell, and here a lost one.
                (
                    "supdb",
                    Durable,
                    "load",
                    "bytes_on_disk_per_byte",
                    10_000,
                    &[3.0; 3],
                ),
                (
                    "lmdb",
                    Durable,
                    "load",
                    "bytes_on_disk_per_byte",
                    10_000,
                    &[1.5; 3],
                ),
                // A cell the comparator holds two of its three reps of.
                (
                    "supdb",
                    Durable,
                    "read-cold",
                    "reads_per_s",
                    10_000,
                    &[400.0; 3],
                ),
                (
                    "lmdb",
                    Durable,
                    "read-cold",
                    "reads_per_s",
                    10_000,
                    &[100.0; 2],
                ),
            ],
        );
        let (cells, gave) = of_row("c", &r, &[]);
        let got: Vec<String> = cells
            .iter()
            .map(|c| {
                format!(
                    "{} {} {} {} {} {} {:.2}",
                    c.own,
                    c.comparator,
                    c.workload,
                    c.quantity,
                    c.size,
                    c.standing.verdict.word(),
                    c.standing.factor
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                "supdb lmdb load bytes_on_disk_per_byte 10000 lost 0.50",
                "supdb-ingest lmdb-nosync load ops_per_s 10000 lost 0.50",
                "supdb lmdb read p50_us 10000 won 2.00",
                "supdb lmdb read reads_per_s 10000 won 2.00",
                "supdb rocksdb-tuned read reads_per_s 10000 level 1.01",
                "supdb lmdb read reads_per_s 30000 lost 0.50",
                "supdb-heldpartinplace faster read reads_per_s 10000 won 3.00",
                "supdb lmdb read-cold reads_per_s 10000 unpaired 4.00",
                "supdb lmdb ycsb-A ops_per_s 10000 mixed win 3.00",
            ]
        );
        assert_eq!(gave, [Durable, Buffered, Memory]);
        assert!(cells
            .iter()
            .all(|c| c.class == "c" && c.utc == r.utc && c.sha == r.sha));
        // The stored bytes are a cell like any other, here a lost one,
        // and the counts are of every cell.
        let text = printed(&cells, true);
        assert!(
            text.contains(
                "  supdb against lmdb: won 2, mixed win 1, level 0, mixed loss 0, lost 2, unpaired 1, of 6 cells\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "  lost          0.500x over 3 rounds, medians 0.500x  supdb against lmdb  durable  load \
                 bytes_on_disk_per_byte at 10000 keys\n"
            ),
            "{text}"
        );
        // A guarantee a newer row gave is not read from this one.
        let (cells, gave) = of_row("c", &r, &[Durable]);
        assert_eq!(gave, [Buffered, Memory]);
        assert_eq!(cells.len(), 2);
    }

    /// Two machines may start a row in one second, and neither row hides what
    /// the other holds, whichever the directory lists first.
    #[test]
    fn two_rows_of_one_second_are_both_read() {
        let dir = std::env::temp_dir().join(format!("supdb-bench-second-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // Classes enough that one of them is listed either way.
        for cpus in 1..=12 {
            for (sha, arm, of) in [("a", "supdb", Durable), ("b", "supdb-nosync", Buffered)] {
                let mut r = row(
                    "20260101T000000Z",
                    &[(arm, of, "load", "ops_per_s", 10_000, &[1.0; 3])],
                );
                (r.sha, r.machine.cpus) = (format!("{sha}{cpus:06}"), cpus);
                r.write(&dir).expect("the row is written");
            }
        }
        let mut read = std::collections::BTreeMap::<String, Vec<Guarantee>>::new();
        let latest = newest_rows(&dir, Scale::Quick, |class, row, _| {
            let of = row.measurements[0].guarantee;
            read.entry(class.into()).or_default().push(of);
            Ok(vec![of])
        });
        assert_eq!(read.len(), 12);
        for (class, of) in &read {
            assert_eq!(of, &[Buffered, Durable], "{class}");
        }
        let latest = latest.expect("the rows read");
        assert!(latest.values().all(|r| r.sha.starts_with('b')));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Of a class's rows the newest is read, and an older one only for a
    /// guarantee the newer rows have not: the figures' rows.
    #[test]
    fn a_classs_cells_are_its_newest_rows_and_an_older_rows_for_what_that_lacks() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "supdb-bench-cells-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let old = row(
            "20260101T000000Z",
            &[
                ("supdb", Durable, "read", "reads_per_s", 10_000, &[50.0; 3]),
                ("lmdb", Durable, "read", "reads_per_s", 10_000, &[100.0; 3]),
                (
                    "supdb-ingest",
                    Buffered,
                    "load",
                    "ops_per_s",
                    10_000,
                    &[300.0; 3],
                ),
                (
                    "lmdb-nosync",
                    Buffered,
                    "load",
                    "ops_per_s",
                    10_000,
                    &[100.0; 3],
                ),
            ],
        );
        let new = row(
            "20260102T000000Z",
            &[
                ("supdb", Durable, "read", "reads_per_s", 10_000, &[200.0; 3]),
                ("lmdb", Durable, "read", "reads_per_s", 10_000, &[100.0; 3]),
                (
                    "supdb",
                    Durable,
                    "read-cold",
                    "reads_per_s",
                    10_000,
                    &[500.0; 3],
                ),
                (
                    "lmdb",
                    Durable,
                    "read-cold",
                    "reads_per_s",
                    10_000,
                    &[100.0; 2],
                ),
            ],
        );
        // Written newest first, so that the order read is not the order
        // written.
        new.write(&dir).expect("the newer row is written");
        old.write(&dir).expect("the older row is written");
        let cells = of_runs(&dir, Scale::Quick).expect("the rows read").cells;
        let got: Vec<(&str, &str, Verdict, f64)> = cells
            .iter()
            .map(|c| {
                (
                    c.utc.as_str(),
                    c.comparator.as_str(),
                    c.standing.verdict,
                    c.standing.factor,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("20260102T000000Z", "lmdb", Verdict::Won, 2.0),
                ("20260102T000000Z", "lmdb", Verdict::Unpaired, 5.0),
                ("20260101T000000Z", "lmdb-nosync", Verdict::Won, 3.0),
            ]
        );
        assert_eq!(cells[0].class, new.class());
        // No row of another scale, and none at all where the directory
        // is not there.
        assert!(of_runs(&dir, Scale::Full)
            .expect("no rows")
            .cells
            .is_empty());
        let text = printed(&cells, true);
        assert_eq!(
            text,
            format!(
                "quick {class}\n  durable from the row 20260102T000000Z-2026010\n  buffered from the row \
                 20260101T000000Z-2026010\n  supdb against lmdb: won 1, mixed win 0, level 0, mixed loss 0, lost 0, unpaired 1, of 2 \
                 cells\n  supdb-ingest against lmdb-nosync: won 1, mixed win 0, level 0, mixed loss 0, lost 0, unpaired 0, of 1 \
                 cells\n  won           2.000x over 3 rounds, medians 2.000x  supdb against lmdb  durable  read \
                 reads_per_s at 10000 keys\n  unpaired   3 and 2 samples, no rounds, medians 5.000x  supdb \
                 against lmdb  durable  read-cold reads_per_s at 10000 keys\n  won           3.000x over 3 \
                 rounds, medians 3.000x  supdb-ingest against lmdb-nosync  buffered  load ops_per_s at \
                 10000 keys\n",
                class = new.class()
            )
        );
        assert_eq!(printed(&cells, false).lines().count(), 5);
        assert_eq!(printed(&cells, true).lines().count(), 8);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A figure's title words a comparator as the cell at its top rung
    /// stands, with the same factor: one rule, read twice.
    #[test]
    fn the_rung_a_figures_title_reads_is_the_cells_own() {
        let r = row(
            "20260101T000000Z",
            &[
                ("supdb", Durable, "read", "reads_per_s", 10_000, &[100.0; 3]),
                ("lmdb", Durable, "read", "reads_per_s", 10_000, &[400.0; 3]),
                ("supdb", Durable, "read", "reads_per_s", 30_000, &[300.0; 3]),
                ("lmdb", Durable, "read", "reads_per_s", 30_000, &[100.0; 3]),
                (
                    "rocksdb-tuned",
                    Durable,
                    "read",
                    "reads_per_s",
                    30_000,
                    &[297.0; 3],
                ),
                // A comparator a rep short at the top rung is in no title.
                (
                    "lmdb-nordahead",
                    Durable,
                    "read",
                    "reads_per_s",
                    30_000,
                    &[1.0; 2],
                ),
                // One round far behind among rounds far ahead: a mixed win.
                (
                    "supdb",
                    Durable,
                    "scan",
                    "entries_per_s",
                    30_000,
                    &[90.0, 300.0, 300.0],
                ),
                (
                    "lmdb",
                    Durable,
                    "scan",
                    "entries_per_s",
                    30_000,
                    &[100.0; 3],
                ),
                (
                    "rocksdb-tuned",
                    Durable,
                    "scan",
                    "entries_per_s",
                    30_000,
                    &[600.0; 3],
                ),
                (
                    "supdb",
                    Durable,
                    "ycsb1-A",
                    "ops_per_s",
                    30_000,
                    &[100.0, 100.0, 130.0],
                ),
                (
                    "lmdb",
                    Durable,
                    "ycsb1-A",
                    "ops_per_s",
                    30_000,
                    &[100.0, 101.0, 100.0],
                ),
                (
                    "rocksdb-tuned",
                    Durable,
                    "ycsb1-A",
                    "ops_per_s",
                    30_000,
                    &[200.0, 200.0, 100.0],
                ),
            ],
        );
        let (comparisons, _) = comparisons(&r, &[]);
        let (own, against) =
            at_rung("reads_per_s", &comparisons[0].curves, 30_000).expect("the top rung");
        assert_eq!(own, "supdb");
        let said: Vec<(&str, Verdict)> = against.iter().map(|(c, s)| (*c, s.verdict)).collect();
        assert_eq!(
            said,
            [
                ("lmdb", Verdict::Won),
                ("lmdb-nordahead", Verdict::Unpaired),
                ("rocksdb-tuned", Verdict::Level)
            ]
        );
        let dir =
            std::env::temp_dir().join(format!("supdb-bench-cells-title-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        r.write(&dir).expect("the row is written");
        let out = dir.join("figures");
        let drawn = crate::figures::render_all(&dir, &out, Scale::Quick).expect("the figures draw");
        assert_eq!(
            drawn[0].title,
            "At 3×10⁴ keys supdb is 3.0× ahead of LMDB, level with RocksDB"
        );
        assert_eq!(
            drawn[1].title,
            "At 3×10⁴ keys supdb is 2.0× ahead of LMDB on mixed rounds, 3.0× behind RocksDB"
        );
        // The number beside the word is the rounds' mean, the average the
        // word is taken on: a cell won by its rounds with medians that
        // are equal is not said as 1.0× ahead.
        assert_eq!(
            drawn[2].title,
            "At 3×10⁴ keys supdb is 1.1× ahead of LMDB, 1.5× behind RocksDB on mixed rounds"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
