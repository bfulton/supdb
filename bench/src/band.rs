//! How far a cell moves between two machines: what a reader who runs the
//! suite on a machine of their own should expect of a row of this
//! repository.
//!
//! Two rows are set beside each other cell by cell (`beside`), a cell being
//! one engine's arm against one comparator's, under one promise, in one
//! workload's quantity at one rung. What moves is the factor its standing
//! gives, the engine's over the comparator's, and it moves by a ratio of
//! one or more whichever way it went. `bench cells --beside ROW MINE`
//! prints one pair, and the suite's README the pairs of the rows that
//! measured one commit on several machines, by the same functions.

use crate::cells::{self, base, guarantee_word, is_time, percent, Cell, Verdict};
use crate::row::Row;
use crate::stats::Samples;
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// What a cell measures, as far as it moves between machines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Rate,
    Latency,
    /// The opens after a crash and the first read behind one: a device's
    /// time more than a processor's.
    Open,
    Bytes,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Rate, Kind::Latency, Kind::Open, Kind::Bytes];

    pub fn of(quantity: &str) -> Kind {
        let q = base(quantity);
        if !is_time(quantity) {
            Kind::Bytes
        } else if q.ends_with("per_s") {
            Kind::Rate
        } else if q.contains("open") || q == "first_read_us" {
            Kind::Open
        } else {
            Kind::Latency
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Kind::Rate => "Rates",
            Kind::Latency => "Latencies",
            Kind::Open => "Opens after a crash",
            Kind::Bytes => "Bytes",
        }
    }
}

/// One cell on two machines.
#[derive(Clone, Debug)]
pub struct Pair {
    pub here: Cell,
    pub there: Cell,
}

impl Pair {
    pub fn kind(&self) -> Kind {
        Kind::of(&self.here.quantity)
    }

    /// The ratio of the two factors, the greater over the less.
    pub fn moved(&self) -> f64 {
        let r = self.here.standing.factor / self.there.standing.factor;
        r.max(1.0 / r)
    }

    /// Whether the engine is ahead on one machine and behind on the other,
    /// on mixed rounds or in all: level on either is no crossing.
    pub fn crossed(&self) -> bool {
        let side = |c: &Cell| match c.standing.verdict {
            Verdict::Won | Verdict::MixedWin => 1,
            Verdict::Lost | Verdict::MixedLoss => -1,
            Verdict::Level | Verdict::Unpaired => 0,
        };
        side(&self.here) * side(&self.there) < 0
    }
}

/// The cells two rows share, in the first's order. A cell with no verdict
/// in either is in neither.
pub fn beside(here: &Row, there: &Row) -> Vec<Pair> {
    let of = |r: &Row| {
        let mut cells = cells::of_row(&r.class(), r, &[]).0;
        cells.retain(|c| c.standing.verdict != Verdict::Unpaired);
        cells
    };
    let key = |c: &Cell| {
        (
            c.guarantee,
            c.workload.clone(),
            c.quantity.clone(),
            c.size,
            c.own.clone(),
            c.comparator.clone(),
        )
    };
    let mut theirs: BTreeMap<_, Cell> = of(there).into_iter().map(|c| (key(&c), c)).collect();
    of(here)
        .into_iter()
        .filter_map(|here| {
            let there = theirs.remove(&key(&here))?;
            Some(Pair { here, there })
        })
        .collect()
}

/// How far a set of cells moved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moved {
    pub cells: usize,
    /// The cells ahead on one machine and behind on the other.
    pub crossed: usize,
    /// The cells whose verdict is another, a win gone level among them.
    pub turned: usize,
    pub median: f64,
    pub p90: f64,
    pub most: f64,
}

/// How far the cells of a kind moved, or of every kind; none where no cell of
/// it has a ratio on both machines. A cell that went to the arm that alone
/// held the rate offered has none, and is in the counts.
pub fn moved(pairs: &[Pair], kind: Option<Kind>) -> Option<Moved> {
    let of: Vec<&Pair> = pairs
        .iter()
        .filter(|p| kind.is_none_or(|k| p.kind() == k))
        .collect();
    let sized = |p: &&&Pair| !(p.here.standing.by_rate || p.there.standing.by_rate);
    let by: Vec<f64> = of.iter().filter(sized).map(|p| p.moved()).collect();
    let by = (!by.is_empty()).then(|| Samples::new(by))?;
    Some(Moved {
        cells: of.len(),
        crossed: of.iter().filter(|p| p.crossed()).count(),
        turned: (of.iter())
            .filter(|p| p.here.standing.verdict != p.there.standing.verdict)
            .count(),
        median: by.median(),
        p90: by.quantile(0.9),
        most: by.max(),
    })
}

/// The points between the shares of the cells won on the two machines, over
/// the cells both hold; none where they share none.
pub fn share_moved(pairs: &[&Pair]) -> Option<usize> {
    let won = |of: fn(&Pair) -> &Cell| {
        let n = pairs
            .iter()
            .filter(|p| of(p).standing.verdict == Verdict::Won)
            .count();
        percent(n, pairs.len())
    };
    (!pairs.is_empty()).then(|| won(|p| &p.here).abs_diff(won(|p| &p.there)))
}

/// Two rows' cells as `bench cells --beside` prints them: how far each kind
/// moved, and with `list` every cell that crossed.
pub fn render(pairs: &[Pair], list: bool) -> String {
    let mut s = String::from(
        "kind                  cells  crossed  another verdict  moved: median    p90   most\n",
    );
    let kinds = Kind::ALL.iter().map(|k| (k.words(), Some(*k)));
    for (words, kind) in kinds.chain([("All", None)]) {
        if let Some(m) = moved(pairs, kind) {
            let _ = writeln!(
                s,
                "{words:<20} {:>6}  {:>7}  {:>15}  {:>13.2}x {:>5.2}x {:>5.2}x",
                m.cells, m.crossed, m.turned, m.median, m.p90, m.most
            );
        }
    }
    if list {
        for p in pairs.iter().filter(|p| p.crossed()) {
            let c = &p.here;
            let _ = writeln!(
                s,
                "crossed: {} {} {} at {}: {} against {}, {:.2}x and {:.2}x",
                guarantee_word(c.guarantee),
                c.workload,
                c.quantity,
                c.size,
                c.own,
                c.comparator,
                c.standing.factor,
                p.there.standing.factor
            );
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cells::Standing;
    use crate::row::Guarantee;

    fn cell(quantity: &str, verdict: Verdict, factor: f64) -> Cell {
        Cell {
            class: "c".into(),
            utc: "u".into(),
            sha: "s".into(),
            guarantee: Guarantee::Durable,
            workload: "read".into(),
            quantity: quantity.into(),
            size: 10_000,
            own: "supdb".into(),
            comparator: "lmdb".into(),
            stands: true,
            standing: Standing {
                verdict,
                factor,
                mean: None,
                samples: (3, 3),
                by_rate: false,
            },
            first: None,
        }
    }

    fn pair(quantity: &str, a: (Verdict, f64), b: (Verdict, f64)) -> Pair {
        Pair {
            here: cell(quantity, a.0, a.1),
            there: cell(quantity, b.0, b.1),
        }
    }

    /// A cell of a rate that one arm alone held is counted, and moves by no
    /// ratio.
    #[test]
    fn a_cell_of_a_rate_one_arm_held_moves_by_no_ratio() {
        use Verdict::{Lost, Won};
        let mut held = pair("reads_per_s", (Won, 25.0), (Lost, 0.04));
        held.there.standing.by_rate = true;
        let plain = pair("reads_per_s", (Won, 3.0), (Won, 2.0));
        let m = moved(&[held.clone(), plain], None).unwrap();
        assert_eq!((m.cells, m.crossed, m.turned, m.most), (2, 1, 1, 1.5));
        assert_eq!(moved(&[held], None), None);
    }

    /// A factor moves by the same ratio whichever machine it is read on
    /// first, and crosses only from ahead to behind.
    #[test]
    fn a_cell_moves_by_a_ratio_and_crosses_from_ahead_to_behind_alone() {
        use Verdict::{Level, Lost, MixedLoss, MixedWin, Won};
        let q = "reads_per_s";
        let up = pair(q, (Won, 4.0), (Won, 2.0));
        let down = pair(q, (Won, 2.0), (Won, 4.0));
        assert_eq!((up.moved(), down.moved()), (2.0, 2.0));
        assert!(!up.crossed());
        assert!(pair(q, (Won, 2.0), (Lost, 0.5)).crossed());
        assert!(pair(q, (MixedLoss, 0.9), (MixedWin, 1.1)).crossed());
        let gone = pair(q, (Won, 2.0), (Level, 1.0));
        assert!(!gone.crossed());
        let pairs = [gone, up];
        let m = moved(&pairs, None).unwrap();
        assert_eq!((m.crossed, m.turned), (0, 1));
        let said = render(&pairs, false);
        let line = said.lines().last().unwrap();
        let of: Vec<&str> = line.split_whitespace().take(4).collect();
        assert_eq!(of, ["All", "2", "0", "1"]);
        assert!(!pair(q, (Lost, 0.5), (MixedLoss, 0.9)).crossed());
    }

    /// Each kind is counted by itself, a quantity in one kind alone.
    #[test]
    fn a_kind_is_counted_by_itself() {
        use Verdict::{Lost, Won};
        let pairs = [
            pair("reads_per_s_2t", (Won, 3.0), (Won, 2.0)),
            pair("p99_us", (Won, 8.0), (Lost, 0.8)),
            pair("cold_open_ms", (Lost, 0.1), (Lost, 0.3)),
            pair("bytes_on_disk_per_byte", (Won, 1.2), (Won, 1.2)),
        ];
        let of = |k| moved(&pairs, Some(k)).unwrap();
        assert_eq!((of(Kind::Rate).cells, of(Kind::Rate).crossed), (1, 0));
        assert_eq!(of(Kind::Rate).median, 1.5);
        assert_eq!((of(Kind::Latency).cells, of(Kind::Latency).crossed), (1, 1));
        assert!((of(Kind::Latency).most - 10.0).abs() < 1e-9);
        assert!((of(Kind::Open).p90 - 3.0).abs() < 1e-9);
        assert_eq!(of(Kind::Bytes).most, 1.0);
        assert_eq!(moved(&pairs, None).unwrap().cells, 4);
        assert_eq!(moved(&pairs[..1], Some(Kind::Bytes)), None);
        let all: Vec<&Pair> = pairs.iter().collect();
        assert_eq!(share_moved(&all), Some(25));
        assert_eq!(share_moved(&[]), None);
        let text = render(&pairs, true);
        assert_eq!(text.matches("crossed: ").count(), 1, "{text}");
        assert!(text.contains("durable read p99_us at 10000"), "{text}");
        assert!(!render(&pairs, false).contains("crossed: "));
    }

    /// The first read behind an open is of the open's kind, and nine cells of
    /// ten move by no more than the 90th percentile, not the middle one.
    #[test]
    fn a_first_read_is_an_open_and_nine_in_ten_are_under_the_p90() {
        assert_eq!(Kind::of("first_read_us"), Kind::Open);
        let one = (Verdict::Won, 1.0);
        let pairs: Vec<Pair> = (1..=11)
            .map(|n| pair("reads_per_s", (Verdict::Won, f64::from(n)), one))
            .collect();
        let m = moved(&pairs, None).unwrap();
        assert_eq!((m.median, m.p90, m.most), (6.0, 10.0, 11.0));
    }

    /// A row beside itself moves nothing and shares every cell that has a
    /// verdict, and two rows share the cells both hold.
    #[test]
    fn two_rows_share_the_cells_both_hold() {
        let at =
            |p: &str| Row::read(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(p)).unwrap();
        let x86 = at("runs/quick/20261217T163028Z-51cbf0b.json");
        let mut arm = at("runs/quick/20261217T160406Z-51cbf0b.json");
        let same = beside(&x86, &x86);
        let read = cells::of_row(&x86.class(), &x86, &[]).0;
        let with = |c: &&Cell| c.standing.verdict != Verdict::Unpaired;
        assert_eq!(same.len(), read.iter().filter(with).count());
        assert_eq!(moved(&same, None).unwrap().most, 1.0);
        // The scan on one of the two machines alone.
        arm.measurements.retain(|m| m.workload != "scan");
        assert!(same.iter().any(|p| p.here.workload == "scan"));
        let two = beside(&x86, &arm);
        assert!(!two.is_empty() && two.len() < same.len());
        assert!(two.iter().all(|p| p.here.workload != "scan"));
        assert_eq!(two.len(), beside(&arm, &x86).len());
        // A round gone from one arm leaves its cells unpaired, on either side.
        let mut short = x86.clone();
        let of = |m: &&mut crate::row::Measurement| {
            (&m.arm[..], &m.workload[..], &m.quantity[..]) == ("lmdb", "read", "reads_per_s")
        };
        for m in short.measurements.iter_mut().filter(of) {
            m.samples.pop();
        }
        let left = beside(&short, &x86).len();
        assert!(left < same.len());
        assert_eq!(left, beside(&x86, &short).len());
    }
}
