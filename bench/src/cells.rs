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

/// How far from the comparator a cell is before it is not level with it.
pub const LEVEL: f64 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    Won,
    Level,
    Lost,
}

impl Verdict {
    pub fn word(self) -> &'static str {
        match self {
            Verdict::Won => "won",
            Verdict::Level => "level",
            Verdict::Lost => "lost",
        }
    }
}

/// A cell against one comparator: the verdict, and the engine's factor in
/// whichever direction the quantity is good, over one where the engine is
/// the better.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Standing {
    pub verdict: Verdict,
    pub factor: f64,
}

/// Whether more of the quantity is better, as the gate has it; a quantity
/// the gate does not name is read as a rate.
pub fn up(quantity: &str) -> bool {
    higher_is_better(quantity).unwrap_or(true)
}

/// The rule, and the one place it is written: the engine's reps of a cell
/// against a comparator's. The factor is the ratio of the two medians in
/// the direction the quantity is good; the cell is level within `LEVEL` of
/// one, won above it and lost below. No standing where either arm has no
/// median above zero.
pub fn standing(up: bool, mine: &[f64], theirs: &[f64]) -> Option<Standing> {
    let m = Samples::new(mine.to_vec()).median();
    let c = Samples::new(theirs.to_vec()).median();
    if !(c > 0.0 && m > 0.0) {
        return None;
    }
    let factor = if up { m / c } else { c / m };
    let verdict = if (factor - 1.0).abs() < LEVEL {
        Verdict::Level
    } else if factor >= 1.0 {
        Verdict::Won
    } else {
        Verdict::Lost
    };
    Some(Standing { verdict, factor })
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
/// a line of its own.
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
            let n = |v: Verdict| of.iter().filter(|c| c.standing.verdict == v).count();
            let mut own: Vec<&str> = of.iter().map(|c| c.own.as_str()).collect();
            own.sort_unstable();
            own.dedup();
            let _ = writeln!(
                s,
                "  {} against {comp}: won {}, level {}, lost {}, of {} cells",
                own.join(" and "),
                n(Verdict::Won),
                n(Verdict::Level),
                n(Verdict::Lost),
                of.len()
            );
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
            let _ = writeln!(
                s,
                "  {:<5} {:>8.3}x  {} against {}  {}  {} {} at {} keys",
                c.standing.verdict.word(),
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

    fn word(up: bool, mine: &[f64], theirs: &[f64]) -> &'static str {
        standing(up, mine, theirs).map_or("none", |s| s.verdict.word())
    }

    /// The rule's edges, a rate: level is strictly within `LEVEL` of one,
    /// so a factor of 1.05 is won and one of 0.95 lost, and the reps are
    /// read by their median.
    #[test]
    fn a_rate_is_level_strictly_within_a_twentieth_of_the_comparator() {
        let c = [100.0; 3];
        assert_eq!(word(true, &[105.0; 3], &c), "won");
        assert_eq!(word(true, &[104.9; 3], &c), "level");
        assert_eq!(word(true, &[100.0; 3], &c), "level");
        assert_eq!(word(true, &[95.1; 3], &c), "level");
        assert_eq!(word(true, &[95.0; 3], &c), "lost");
        let s = standing(true, &[150.0; 3], &c).expect("a standing");
        assert_eq!((s.verdict, s.factor), (Verdict::Won, 1.5));
        let s = standing(true, &[50.0; 3], &c).expect("a standing");
        assert_eq!((s.verdict, s.factor), (Verdict::Lost, 0.5));
        // The median, which one rep far out does not move.
        assert_eq!(word(true, &[100.0, 100.0, 900.0], &c), "level");
        assert_eq!(word(true, &[1.0, 200.0, 200.0], &c), "won");
    }

    /// A cost is good the other way: the factor is the comparator's over
    /// the engine's, and the same edges stand on it.
    #[test]
    fn a_cost_is_won_where_the_engines_is_the_lower() {
        let m = [100.0; 3];
        assert_eq!(word(false, &m, &[105.0; 3]), "won");
        assert_eq!(word(false, &m, &[104.9; 3]), "level");
        assert_eq!(word(false, &m, &[95.1; 3]), "level");
        assert_eq!(word(false, &m, &[95.0; 3]), "lost");
        let s = standing(false, &[50.0; 3], &[100.0; 3]).expect("a standing");
        assert_eq!((s.verdict, s.factor), (Verdict::Won, 2.0));
        // And the direction is the gate's, by the quantity's name.
        assert!(up("reads_per_s") && !up("p50_us") && !up("bytes_on_disk_per_byte"));
    }

    #[test]
    fn an_arm_with_no_median_above_zero_has_no_standing() {
        assert_eq!(word(true, &[0.0; 3], &[100.0; 3]), "none");
        assert_eq!(word(true, &[100.0; 3], &[0.0; 3]), "none");
        assert_eq!(word(false, &[0.0; 3], &[0.0; 3]), "none");
        assert_eq!(word(true, &[], &[100.0; 3]), "none");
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
                "supdb-ingest lmdb-nosync load ops_per_s 10000 lost 0.50",
                "supdb lmdb read p50_us 10000 won 2.00",
                "supdb lmdb read reads_per_s 10000 won 2.00",
                "supdb rocksdb-tuned read reads_per_s 10000 level 1.01",
                "supdb lmdb read reads_per_s 30000 lost 0.50",
                "supdb-heldnoframes faster read reads_per_s 10000 won 3.00",
            ]
        );
        assert_eq!(gave, [Buffered, Durable, Memory]);
        assert!(cells
            .iter()
            .all(|c| c.class == "c" && c.utc == r.utc && c.sha == r.sha));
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
                 20260101T000000Z-2026010\n  supdb against lmdb: won 1, level 0, lost 0, of 1 cells\n  \
                 supdb-ingest against lmdb-nosync: won 1, level 0, lost 0, of 1 cells\n  won      \
                 2.000x  supdb against lmdb  durable  read reads_per_s at 10000 keys\n  won      \
                 3.000x  supdb-ingest against lmdb-nosync  buffered  load ops_per_s at 10000 keys\n",
                class = new.class()
            )
        );
        assert_eq!(render(Scale::Quick, &cells, false).lines().count(), 5);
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
            ],
        );
        let (comparisons, _) = comparisons(&r, &[]);
        let (own, against) = at_rung(true, &comparisons[0].curves, 30_000).expect("the top rung");
        assert_eq!(own, "supdb");
        let said: Vec<(&str, Verdict)> = against.iter().map(|(c, s)| (*c, s.verdict)).collect();
        assert_eq!(
            said,
            [("lmdb", Verdict::Won), ("rocksdb-tuned", Verdict::Level)]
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
        let _ = std::fs::remove_dir_all(&dir);
    }
}
