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
use crate::gate::{higher_is_better, judged_by_nothing};
use crate::row::{Guarantee, Row};
use crate::stats::Samples;
use crate::Scale;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io;
use std::path::Path;

/// A guarantee's own engine arm, the first of these a comparison has at a
/// rung: the default where it is durable, and the one arm the engine has
/// in each of the other two.
pub const OWN: [&str; 5] = [
    "supdb",
    "supdb-ingest",
    "supdb-heldnoframes",
    "supdb-held",
    "supdb-heldpart",
];

/// The comparators a cell is read against, in the order they are said.
pub const COMPARATORS: [&str; 8] = [
    "lmdb",
    "lmdb-nordahead",
    "lmdb-nosync",
    "rocksdb-tuned",
    "rocksdb-tuned-lz4",
    "rocksdb-tuned-nosync",
    "rocksdb-nosync",
    "faster",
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
}

/// A cell against one comparator: the verdict; the ratio of the two
/// medians in whichever direction the quantity is good, over one where
/// the engine is the better, which is the factor a title prints; and the
/// geometric mean of the rounds' factors, where the arms have rounds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Standing {
    pub verdict: Verdict,
    pub factor: f64,
    pub mean: Option<f64>,
    /// The samples each arm holds, the engine's first.
    pub samples: (usize, usize),
}

/// Whether more of the quantity is better, as the gate has it; a quantity
/// the gate does not name is read as a rate.
pub fn up(quantity: &str) -> bool {
    higher_is_better(quantity).unwrap_or(true)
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
/// arm has no median above zero.
pub fn standing(up: bool, mine: Reps, theirs: Reps) -> Option<Standing> {
    let m = Samples::new(mine.samples.to_vec()).median();
    let c = Samples::new(theirs.samples.to_vec()).median();
    if !(c > 0.0 && m > 0.0) {
        return None;
    }
    let factor = if up { m / c } else { c / m };
    let (a, b) = (mine.samples, theirs.samples);
    let samples = (a.len(), b.len());
    if a.len() != b.len() || a.len() != mine.whole || b.len() != theirs.whole {
        return Some(Standing {
            verdict: Verdict::Unpaired,
            factor,
            mean: None,
            samples,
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
    })
}

/// A comparison's cell at one rung: the guarantee's own arm there, and
/// its standing against each comparator that has the rung beside it. None
/// where no arm of the engine's has the rung.
pub(crate) fn at_rung(
    up: bool,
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
        .filter_map(|comp| Some((*comp, standing(up, mine, at(comp)?)?)))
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
    pub standing: Standing,
}

impl Cell {
    /// Whether the cell is a price and no cell won or lost: a quantity the
    /// gate judges by nothing (`gate::judged_by_nothing`), the disk's
    /// bytes, which the design pays for its rates. Listed with its factor,
    /// and counted apart.
    pub fn price(&self) -> bool {
        judged_by_nothing(&self.quantity)
    }
}

/// The row's cells at every rung, but for the guarantees in `taken`, which
/// a newer row of its class gave; and the guarantees this row gave, as
/// the figures count them: the ones it has a comparison in.
pub fn of_row(class: &str, row: &Row, taken: &[Guarantee]) -> (Vec<Cell>, Vec<Guarantee>) {
    let (comparisons, _) = comparisons(row, taken);
    let mut cells = Vec::new();
    let mut gave = Vec::new();
    for c in &comparisons {
        if !gave.contains(&c.guarantee) {
            gave.push(c.guarantee);
        }
        let mut sizes: Vec<u64> = c
            .curves
            .iter()
            .flat_map(|k| k.points.iter().map(|p| p.size))
            .collect();
        sizes.sort_unstable();
        sizes.dedup();
        for size in sizes {
            let Some((own, against)) = at_rung(up(&c.quantity), &c.curves, size) else {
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
                    standing,
                });
            }
        }
    }
    (cells, gave)
}

/// Every cell of `scale` under `runs/`, each class's from the rows its
/// figures are drawn from.
pub fn of_runs(runs: &Path, scale: Scale) -> io::Result<Vec<Cell>> {
    let mut cells = Vec::new();
    newest_rows(runs, scale, |class, row, taken| {
        let (c, gave) = of_row(class, row, taken);
        cells.extend(c);
        Ok(gave)
    })?;
    Ok(cells)
}

fn guarantee_word(g: Guarantee) -> &'static str {
    match g {
        Guarantee::Durable => "durable",
        Guarantee::Buffered => "buffered",
        Guarantee::Memory => "memory",
    }
}

/// The cells of one scale as `bench cells` prints them: class by class,
/// the rows read, the counts by comparator, and with `list` every cell on
/// a line of its own. The prices (`Cell::price`) are counted apart, in no
/// count of won, level or lost, and listed after the cells by their
/// factors.
pub fn render(scale: Scale, cells: &[Cell], list: bool) -> String {
    let mut by_class: BTreeMap<&str, Vec<&Cell>> = BTreeMap::new();
    for c in cells {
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
        // By comparator in the order they are said, each with its own arm.
        for comp in COMPARATORS {
            let of: Vec<&&Cell> = cells.iter().filter(|c| c.comparator == comp).collect();
            if of.is_empty() {
                continue;
            }
            let prices = of.iter().filter(|c| c.price()).count();
            let n = |v: Verdict| {
                of.iter()
                    .filter(|c| !c.price() && c.standing.verdict == v)
                    .count()
            };
            let mut own: Vec<&str> = of.iter().map(|c| c.own.as_str()).collect();
            own.sort_unstable();
            own.dedup();
            let _ = writeln!(
                s,
                "  {} against {comp}: won {}, mixed win {}, level {}, mixed loss {}, lost {}, \
                 unpaired {}, of {} cells; {prices} prices",
                own.join(" and "),
                n(Verdict::Won),
                n(Verdict::MixedWin),
                n(Verdict::Level),
                n(Verdict::MixedLoss),
                n(Verdict::Lost),
                n(Verdict::Unpaired),
                of.len() - prices
            );
        }
        if !list {
            continue;
        }
        let mut cells = cells;
        cells.sort_by(|a, b| {
            let key = |c: &'_ Cell| (c.price(), c.guarantee);
            (key(a), &a.workload, &a.quantity, a.size, &a.comparator).cmp(&(
                key(b),
                &b.workload,
                &b.quantity,
                b.size,
                &b.comparator,
            ))
        });
        for c in cells {
            // The rounds' mean where the arms have rounds, and the reps
            // each holds where they have not.
            let by = match c.standing.mean {
                Some(mean) => format!("{mean:>8.3}x over {} rounds", c.standing.samples.0),
                None => format!(
                    "{} and {} samples, no rounds",
                    c.standing.samples.0, c.standing.samples.1
                ),
            };
            let _ = writeln!(
                s,
                "  {:<10} {by}, medians {:.3}x  {} against {}  {}  {} {} at {} keys",
                if c.price() {
                    "price"
                } else {
                    c.standing.verdict.word()
                },
                c.standing.factor,
                c.own,
                c.comparator,
                guarantee_word(c.guarantee),
                c.workload,
                c.quantity,
                c.size
            );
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
            cold_refused: vec![],
            resumptions: vec![],
            keys: Default::default(),
            value_size: crate::run::VALUE_SIZE,
            compress: crate::run::COMPRESS,
            build: String::new(),
            left_out: Vec::new(),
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
        };
        standing(up, reps(mine), reps(theirs))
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
        let reps = |samples, whole| Reps { samples, whole };
        let (m, c) = ([300.0; 5], [100.0; 5]);
        let unpaired = |mine, theirs| {
            let s = standing(true, mine, theirs).expect("a standing");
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
        let s = standing(true, reps(&m[..4], 4), reps(&c[..4], 4)).expect("a standing");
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
                    "supdb-heldnoframes",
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
                // The disk's bytes: a price, whichever way it reads.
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
                "supdb-heldnoframes faster read reads_per_s 10000 won 3.00",
                "supdb lmdb read-cold reads_per_s 10000 unpaired 4.00",
                "supdb lmdb ycsb-A ops_per_s 10000 mixed win 3.00",
            ]
        );
        assert_eq!(gave, [Durable, Buffered, Memory]);
        assert!(cells
            .iter()
            .all(|c| c.class == "c" && c.utc == r.utc && c.sha == r.sha));
        // The price is the quantity the gate judges by nothing, and it
        // keeps the verdict the one function gives it.
        let prices: Vec<&str> = cells
            .iter()
            .filter(|c| c.price())
            .map(|c| c.quantity.as_str())
            .collect();
        assert_eq!(prices, ["bytes_on_disk_per_byte"]);
        let text = render(Scale::Quick, &cells, true);
        assert!(
            text.contains(
                "  supdb against lmdb: won 2, mixed win 1, level 0, mixed loss 0, lost 1, unpaired 1, of 5 cells; 1 prices\n"
            ),
            "{text}"
        );
        assert!(
            text.ends_with(
                "  price         0.500x over 3 rounds, medians 0.500x  supdb against lmdb  durable  load \
                 bytes_on_disk_per_byte at 10000 keys\n"
            ),
            "{text}"
        );
        // A guarantee a newer row gave is not read from this one.
        let (cells, gave) = of_row("c", &r, &[Durable]);
        assert_eq!(gave, [Buffered, Memory]);
        assert_eq!(cells.len(), 2);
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
        let cells = of_runs(&dir, Scale::Quick).expect("the rows read");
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
        assert!(of_runs(&dir, Scale::Full).expect("no rows").is_empty());
        let text = render(Scale::Quick, &cells, true);
        assert_eq!(
            text,
            format!(
                "quick {class}\n  durable from the row 20260102T000000Z-2026010\n  buffered from the row \
                 20260101T000000Z-2026010\n  supdb against lmdb: won 1, mixed win 0, level 0, mixed loss 0, lost 0, unpaired 1, of 2 \
                 cells; 0 prices\n  supdb-ingest against lmdb-nosync: won 1, mixed win 0, level 0, mixed loss 0, lost 0, unpaired 0, of 1 \
                 cells; 0 prices\n  won           2.000x over 3 rounds, medians 2.000x  supdb against lmdb  durable  read \
                 reads_per_s at 10000 keys\n  unpaired   3 and 2 samples, no rounds, medians 5.000x  supdb \
                 against lmdb  durable  read-cold reads_per_s at 10000 keys\n  won           3.000x over 3 \
                 rounds, medians 3.000x  supdb-ingest against lmdb-nosync  buffered  load ops_per_s at \
                 10000 keys\n",
                class = new.class()
            )
        );
        assert_eq!(render(Scale::Quick, &cells, false).lines().count(), 5);
        assert_eq!(render(Scale::Quick, &cells, true).lines().count(), 8);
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
                    "ycsb-A",
                    "ops_per_s",
                    30_000,
                    &[100.0, 100.0, 130.0],
                ),
                (
                    "lmdb",
                    Durable,
                    "ycsb-A",
                    "ops_per_s",
                    30_000,
                    &[100.0, 101.0, 100.0],
                ),
                (
                    "rocksdb-tuned",
                    Durable,
                    "ycsb-A",
                    "ops_per_s",
                    30_000,
                    &[200.0, 200.0, 100.0],
                ),
            ],
        );
        let (comparisons, _) = comparisons(&r, &[]);
        let (own, against) = at_rung(true, &comparisons[0].curves, 30_000).expect("the top rung");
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
