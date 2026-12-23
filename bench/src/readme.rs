//! The README's results written from the rows they are read from (`bench
//! readme`).
//!
//! The README names its rows in a comment, `<!-- rows: PATH ... -->`, each
//! path from the README's own directory, and the same way the row that holds
//! the first version beside today's engine (`first-version`), the rows of
//! random ids and the rows of numbered keys of the same commits (`ids`,
//! `numbered`). Every figure of its results is one this module counts from
//! those rows, and it writes the sentence or the table the figure stands in
//! (`said`), so that what the words claim is what was counted. `bench
//! readme --print` prints them, and `bench readme` fails, naming each,
//! where the README does not hold one word for word.
//!
//! How the rows were run and how a cell is read are passages too, of the
//! suite's own README (`METHOD`), held there the same way.
//!
//! Between them, in the results' two sections and the method's (`HELD`), the
//! README may say nothing else about a figure or a comparator: a digit or a
//! comparator's name that is in no written passage fails too. That is all
//! it holds. A figure or a claim in any other section, and a claim made in
//! words with neither in any, passes unread.

use crate::cells::{self, percent, Cell, Verdict, AHEAD, NO_ROUND_UNDER, OWN};
use crate::figures::of_a_commit;
use crate::row::{Guarantee, Row};
use crate::stats::Samples;
use crate::workload::KeyShape;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

/// The verdicts the table counts, a column each, in its order: every one a
/// cell can be read to, and not an unpaired cell's, which is no verdict
/// (`counts`).
const VERDICTS: [Verdict; 5] = [
    Verdict::Won,
    Verdict::MixedWin,
    Verdict::Level,
    Verdict::MixedLoss,
    Verdict::Lost,
];

/// The comparators' engines in the order the README takes them, each with
/// the address its name links to.
const ENGINES: [(&str, &str); 3] = [
    ("RocksDB", "https://github.com/facebook/rocksdb"),
    ("LMDB", "https://github.com/LMDB/lmdb"),
    ("FASTER", "https://github.com/microsoft/FASTER"),
];

/// The page that says how the rows were run and how a cell is read, from
/// the README's directory.
pub const METHOD: &str = "bench/README.md";

/// The sections in which every digit and every comparator's name is a
/// written passage's, the README's and then the method's.
const HELD: [(Page, &str); 3] = [
    (Page::Readme, "## Results"),
    (Page::Readme, "## How a change is accepted"),
    (Page::Method, "## What the README counts"),
];

/// A page that holds passages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Readme,
    Method,
}

impl Page {
    pub fn words(self) -> &'static str {
        match self {
            Page::Readme => "the README",
            Page::Method => METHOD,
        }
    }
}

/// The name the README gives the engine a comparator arm stands for, none
/// for an arm that prices a setting of one and is in no count.
fn engine_of(comparator: &str) -> Option<&'static str> {
    if !cells::stands_for_engine(comparator) {
        None
    } else if comparator.starts_with("lmdb") {
        Some("LMDB")
    } else if comparator.starts_with("rocksdb") {
        Some("RocksDB")
    } else if comparator == "faster" {
        Some("FASTER")
    } else {
        None
    }
}

/// A passage the rows give, by the page it is of and the name a failure
/// gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    pub page: Page,
    pub what: &'static str,
    pub text: String,
}

/// The paths a `<!-- KEY: ... -->` comment of the README names, as written.
fn named(text: &str, key: &str) -> Option<Vec<String>> {
    let open = format!("<!-- {key}:");
    let at = text.find(&open)?;
    let rest = &text[at + open.len()..];
    let end = rest.find("-->")?;
    Some(rest[..end].split_whitespace().map(str::to_string).collect())
}

/// A rung as the README writes it: 10K, 300K, 3M.
fn keys(n: u64) -> String {
    if n >= 1_000_000 && n.is_multiple_of(1_000_000) {
        format!("{}M", n / 1_000_000)
    } else if n >= 1_000 && n.is_multiple_of(1_000) {
        format!("{}K", n / 1_000)
    } else {
        n.to_string()
    }
}

/// A figure as the README writes it: one decimal, and none from ten up.
fn figure(x: f64) -> String {
    if x >= 9.95 {
        format!("{x:.0}")
    } else {
        format!("{x:.1}")
    }
}

/// A count as the README writes it: thousands set off by commas.
pub(crate) fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// Several things as a sentence lists them: `a`, `a and b`, `a, b and c`.
fn listed(of: &[String]) -> String {
    match of {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// A range as a sentence says it, one end alone where the two are one.
fn span(lo: String, hi: String) -> String {
    if lo == hi {
        lo
    } else {
        format!("{lo} to {hi}")
    }
}

/// The cells of each named row, read whole: every guarantee it holds.
fn cells_of(rows: &[Row]) -> Vec<Cell> {
    let mut all = Vec::new();
    for r in rows {
        let (c, _) = cells::of_row(&r.class(), r, &[]);
        all.extend(c);
    }
    all
}

/// The cells the README counts, each with its comparator's engine: every
/// one with a verdict. An unpaired cell, whose arms' samples make no round,
/// is neither won nor lost and is in no count but the one that says how
/// many there are.
fn counted(cells: &[Cell]) -> impl Iterator<Item = (&'static str, &Cell)> {
    cells
        .iter()
        .filter(|c| c.standing.verdict != Verdict::Unpaired)
        .filter_map(|c| Some((engine_of(&c.comparator)?, c)))
}

/// Counts by engine and verdict of the cells the README counts.
pub fn counts(cells: &[Cell]) -> BTreeMap<&'static str, BTreeMap<Verdict, usize>> {
    let mut by: BTreeMap<&'static str, BTreeMap<Verdict, usize>> = BTreeMap::new();
    for (e, c) in counted(cells) {
        *by.entry(e)
            .or_default()
            .entry(c.standing.verdict)
            .or_default() += 1;
    }
    by
}

/// A kind of cell in words: where it is measured, and what of it.
type Kind = (String, &'static str);

/// The kinds one place loses: the cells lost and all of them, and the words.
type LostAt<'a> = Vec<(usize, usize, &'a str)>;

/// Where a kind of cell is measured, in words, and what of it, by its
/// workload and its quantity: what a loss is named by. An error for one
/// with no words here, so a workload the suite gains is named before the
/// README counts its losses.
fn kind_of(workload: &str, quantity: &str) -> Result<Kind, String> {
    let at = match workload {
        "load" => "in the ordered load".into(),
        "load-shuffled" => "in the shuffled load".into(),
        "load-put" => "in the ordered load by `put`".into(),
        "read" | "read-latency" => "in point reads".into(),
        "read-cold" => "in reads with cold caches".into(),
        "scan" => "in scans".into(),
        "scan-mixed" => "in scans after the mixes".into(),
        "scan-lag" | "lag-burst" => "in scans after a burst of updates".into(),
        "snapshot-hold" => "under a held snapshot".into(),
        "recover" | "recover-shuffled" => "after a crash".into(),
        "beside" | "beside-rewrite" => "while one thread reads and another updates".into(),
        w if crate::run::is_beside_paced(w) => {
            "in reads beside updates offered at a fixed rate".into()
        }
        "multi" | "multi-append" | "multi-latency" => "with eight values a key".into(),
        "heldout" | "heldout-append" | "heldout-latency" => "on the held-out workload".into(),
        w => {
            if let Some(m) = w.strip_prefix("ycsb1-") {
                format!("in YCSB {m}")
            } else if let Some(m) = w.strip_prefix("mix100s-") {
                format!("in mix {m}")
            } else if let Some(m) = w.strip_prefix("mix100-") {
                format!("in mix {m} with adjacent hot keys")
            } else if w.starts_with("threads-") {
                "in the mixes from several threads".into()
            } else {
                return Err(format!("the README has no words for the workload {w}"));
            }
        }
    };
    let of = match cells::base(quantity) {
        "ops_per_s" => "rate",
        "reads_per_s" => "read rate",
        "updates_per_s" => "update rate",
        "entries_per_s" => "scan rate",
        "p50_us" => "median read latency",
        "p99_us" => "p99 read latency",
        "p999_us" => "p99.9 read latency",
        "commit_p99_us" => "p99 commit latency",
        "commit_p999_us" => "p99.9 commit latency",
        "open_ms" => "open time",
        "cold_open_ms" => "open time from a cold cache",
        "first_read_us" => "first read",
        "cold_open_first_read_us" => "first read from a cold cache",
        "bytes_on_disk_per_byte" => "stored bytes",
        "device_bytes_per_byte" => "bytes written",
        "kept_disk_bytes_per_byte" => "bytes kept",
        "held_disk_bytes_per_byte" => "growth of its files",
        "device_read_bytes_per_op" => "bytes read",
        q => return Err(format!("the README has no words for the quantity {q}")),
    };
    Ok((at, of))
}

/// The table of the cells by comparator and verdict.
fn table(by: &BTreeMap<&'static str, BTreeMap<Verdict, usize>>) -> String {
    let mut s = String::from("| Competitor |");
    for v in VERDICTS {
        let w = v.word();
        let _ = write!(s, " {}{} |", w[..1].to_uppercase(), &w[1..]);
    }
    s.push_str("\n|---|");
    s.push_str(&"---|".repeat(VERDICTS.len()));
    for (engine, address) in ENGINES {
        let Some(of) = by.get(engine) else { continue };
        let _ = write!(s, "\n| [{engine}]({address}) |");
        for v in VERDICTS {
            let _ = write!(s, " {} |", count(of.get(&v).copied().unwrap_or(0)));
        }
    }
    s
}

/// The cells lost, of all and to each engine, and the kinds of cell more
/// than half lost to it, a line an engine, the most lost first; then how
/// many losses those lines leave out.
fn losses(cells: &[Cell]) -> Result<String, String> {
    let mut by: BTreeMap<&str, BTreeMap<Kind, (usize, usize)>> = BTreeMap::new();
    for (e, c) in counted(cells) {
        let kind = kind_of(&c.workload, &c.quantity)?;
        let n = by.entry(e).or_default().entry(kind).or_default();
        n.0 += usize::from(c.standing.verdict == Verdict::Lost);
        n.1 += 1;
    }
    let of = |e: &str| -> (usize, usize) {
        by.get(e)
            .into_iter()
            .flat_map(|k| k.values())
            .fold((0, 0), |a, n| (a.0 + n.0, a.1 + n.1))
    };
    let held: Vec<&str> = ENGINES
        .iter()
        .map(|(e, _)| *e)
        .filter(|e| by.contains_key(e))
        .collect();
    let (lost, all) = held
        .iter()
        .map(|e| of(e))
        .fold((0, 0), |a, n| (a.0 + n.0, a.1 + n.1));
    let each: Vec<String> = held
        .iter()
        .map(|e| format!("{} of {} to {e}", count(of(e).0), count(of(e).1)))
        .collect();
    let mut s = format!(
        "Supdb loses {} of {} cells: {}. It loses more than half of these kinds:\n",
        count(lost),
        count(all),
        listed(&each)
    );
    let mut covered = 0;
    for e in held {
        // Where: what is lost there, the most lost first in each.
        let mut at: BTreeMap<&str, LostAt> = BTreeMap::new();
        for ((place, what), (l, n)) in &by[e] {
            if 2 * l > *n {
                at.entry(place).or_default().push((*l, *n, what));
                covered += l;
            }
        }
        if at.is_empty() {
            let _ = write!(s, "\n- To {e}: none.");
            continue;
        }
        let mut places: Vec<(&str, LostAt)> = at.into_iter().collect();
        for (_, k) in &mut places {
            k.sort_by(|a, b| b.0.cmp(&a.0).then(a.2.cmp(b.2)));
        }
        let sum = |k: &[(usize, usize, &str)]| k.iter().map(|n| n.0).sum::<usize>();
        places.sort_by(|a, b| sum(&b.1).cmp(&sum(&a.1)).then(a.0.cmp(b.0)));
        let said: Vec<String> = places
            .iter()
            .map(|(place, k)| {
                let k: Vec<String> = k
                    .iter()
                    .map(|(l, n, what)| format!("{what} ({l} of {n})"))
                    .collect();
                format!("{place}, {}", listed(&k))
            })
            .collect();
        let _ = write!(s, "\n- To {e}: {}.", said.join("; "));
    }
    let _ = write!(
        s,
        "\n\nThe other {} lost cells are of kinds it loses half of or fewer.",
        count(lost - covered)
    );
    Ok(s)
}

/// A factor as the README writes it: two decimals, three under a tenth.
fn behind(x: f64) -> String {
    if x < 0.1 {
        format!("{x:.3}x")
    } else {
        format!("{x:.2}x")
    }
}

/// Where YCSB is.
const YCSB: &str = "https://github.com/brianfrankcooper/YCSB";

/// Whether the rows hold YCSB's own workloads, a commit an operation, and
/// not the mixes in its proportions alone.
fn holds_ycsb(rows: &[Row]) -> bool {
    rows.iter()
        .flat_map(|r| &r.measurements)
        .any(|m| m.workload.starts_with("ycsb1-"))
}

/// The memory limits of the rows run under one, as a sentence lists them.
fn limits(rows: &[&Row]) -> String {
    let of: BTreeSet<u64> = rows
        .iter()
        .filter_map(|r| r.machine.mem_limit_bytes)
        .collect();
    let of: Vec<String> = of.iter().map(|b| gib(*b)).collect();
    format!("{} GiB", of.join(" or "))
}

/// The least and the most keys a store of the rows holds.
fn rungs(rows: &[&Row]) -> Result<(u64, u64), String> {
    let of = || {
        rows.iter()
            .flat_map(|r| r.measurements.iter().filter_map(|m| m.size))
    };
    Ok((
        of().min().ok_or("a row holds no rung")?,
        of().max().ok_or("a row holds no rung")?,
    ))
}

/// The rates and latencies of one kind to one engine: how many are lost, how
/// many on mixed rounds, how many there are, and the farthest behind one of
/// those lost either way is, with its rung.
#[derive(Clone, Copy)]
struct Behind {
    lost: usize,
    mixed: usize,
    of: usize,
    far: f64,
    at: u64,
}

impl Behind {
    const NONE: Behind = Behind {
        lost: 0,
        mixed: 0,
        of: 0,
        far: f64::INFINITY,
        at: 0,
    };

    fn with(self, b: Behind) -> Behind {
        let far = if b.far < self.far { b } else { self };
        Behind {
            lost: self.lost + b.lost,
            mixed: self.mixed + b.mixed,
            of: self.of + b.of,
            far: far.far,
            at: far.at,
        }
    }
}

/// A sentence's place at the head of a line: `In scans`.
fn capital(s: &str) -> String {
    format!("{}{}", s[..1].to_uppercase(), &s[1..])
}

/// A workload's place in the table by workload: a family of mixes is one.
fn place_of(workload: &str) -> Result<String, String> {
    Ok(if workload.starts_with("ycsb1-") {
        "in YCSB's workloads".into()
    } else if workload.starts_with("mix100s-") {
        "in the mixes".into()
    } else if workload.starts_with("mix100-") {
        "in the mixes with adjacent hot keys".into()
    } else {
        kind_of(workload, "ops_per_s")?.0
    })
}

/// Where the default stands under a memory limit: the cells lost there of
/// all there, and every rate or latency lost, outright or on mixed rounds,
/// with the farthest behind it is. Two passages of one count: the README's
/// by workload, and the method's by workload and quantity, neither of which
/// leaves a loss out, so a store under a limit is read by what it loses as
/// well as by the totals.
fn limited(rows: &[Row]) -> Result<(String, String), String> {
    let bounded: Vec<&Row> = rows
        .iter()
        .filter(|r| r.machine.mem_limit_bytes.is_some())
        .collect();
    if bounded.is_empty() {
        return Err("no row is run under a memory limit".into());
    }
    let cells: Vec<Cell> = bounded
        .iter()
        .flat_map(|r| cells::of_row(&r.class(), r, &[]).0)
        .collect();
    let mut kinds: BTreeMap<(Kind, &str), Behind> = BTreeMap::new();
    let mut places: BTreeMap<String, BTreeMap<&str, Behind>> = BTreeMap::new();
    for (e, c) in counted(&cells).filter(|(_, c)| cells::is_time(&c.quantity)) {
        let (lost, mixed) = match c.standing.verdict {
            Verdict::Lost => (1, 0),
            Verdict::MixedLoss => (0, 1),
            _ => (0, 0),
        };
        let far = c.standing.mean.unwrap_or(c.standing.factor);
        let one = Behind {
            lost,
            mixed,
            of: 1,
            far: if lost + mixed > 0 { far } else { f64::INFINITY },
            at: c.size,
        };
        let kind = kinds
            .entry((kind_of(&c.workload, &c.quantity)?, e))
            .or_insert(Behind::NONE);
        *kind = kind.with(one);
        let place = places
            .entry(place_of(&c.workload)?)
            .or_default()
            .entry(e)
            .or_insert(Behind::NONE);
        *place = place.with(one);
    }
    let far = |b: &Behind| format!("{} at {}", behind(b.far), keys(b.at));
    let held: Vec<&str> = ENGINES
        .iter()
        .map(|(e, _)| *e)
        .filter(|e| places.values().any(|p| p.contains_key(e)))
        .collect();
    let (lo, hi) = rungs(&bounded)?;
    let record = agreed(rows, "a record's length", |r| {
        (r.keys.key_len() + r.value_size) as u64
    })?;
    let (lost, all) = counted(&cells).fold((0, 0), |(l, n), (_, c)| {
        (l + usize::from(c.standing.verdict == Verdict::Lost), n + 1)
    });
    let mut short = format!(
        "Under a memory limit of {}, with {} keys, {} GiB of records, Supdb loses {} of {} cells. \
         These are its rates and latencies lost there, how many \
         more on mixed rounds, and the farthest behind any of them is:\n\n| Under a memory limit | {} |\n|---|{}",
        limits(&bounded),
        span(keys(lo), keys(hi)),
        span(figure(gibs(lo * record)), figure(gibs(hi * record))),
        count(lost),
        count(all),
        held.join(" | "),
        "---|".repeat(held.len())
    );
    let least =
        |p: &BTreeMap<&str, Behind>| p.values().map(|b| b.far).fold(f64::INFINITY, f64::min);
    let mut places: Vec<_> = places
        .into_iter()
        .filter(|(_, p)| least(p).is_finite())
        .collect();
    places.sort_by(|a, b| least(&a.1).total_cmp(&least(&b.1)));
    for (place, p) in &places {
        let _ = write!(short, "\n| {} |", capital(place));
        for e in &held {
            match p.get(e) {
                None => short.push_str(" not run |"),
                Some(b) if b.lost + b.mixed == 0 => {
                    let _ = write!(short, " none of {} |", b.of);
                }
                Some(b) => {
                    let mixed = match b.mixed {
                        0 => String::new(),
                        n => format!(" and {n} mixed"),
                    };
                    let _ = write!(short, " {} of {}{mixed}, {} |", b.lost, b.of, far(b));
                }
            }
        }
    }
    let mut kinds: Vec<_> = kinds
        .into_iter()
        .filter(|(_, b)| b.lost + b.mixed > 0)
        .collect();
    kinds.sort_by(|a, b| a.1.far.total_cmp(&b.1.far));
    let mut whole = String::from(
        "| Under a memory limit | To | Lost | Mixed loss | Of | Farthest behind |\n\
         |---|---|---|---|---|---|",
    );
    for (((place, what), e), b) in &kinds {
        let _ = write!(
            whole,
            "\n| {}, {what} | {e} | {} | {} | {} | {} |",
            capital(place),
            b.lost,
            b.mixed,
            b.of,
            far(b)
        );
    }
    Ok((short, whole))
}

/// The arms of a row that hold a quantity of a workload at a rung, with the
/// median of each.
fn medians<'a>(
    r: &'a Row,
    workload: &'a str,
    quantity: &'a str,
) -> impl Iterator<Item = (&'a str, Guarantee, u64, f64)> {
    r.measurements
        .iter()
        .filter(move |m| m.workload == workload && m.quantity == quantity)
        .filter_map(|m| {
            let v = Samples::new(m.samples.clone()).median();
            Some((m.arm.as_str(), m.guarantee, m.size?, v))
        })
}

/// What a crash's recovery costs on the largest store the rows reopen: the
/// open with the page cache dropped, the durable default against each
/// durable comparator.
fn reopen(rows: &[Row]) -> Result<String, String> {
    let all = || {
        rows.iter()
            .flat_map(|r| medians(r, "recover", "cold_open_ms"))
            .filter(|(_, g, _, _)| *g == Guarantee::Durable)
    };
    let top = all()
        .map(|(_, _, z, _)| z)
        .max()
        .ok_or("no row reopens a store after a crash")?;
    let slowest = |ours: &dyn Fn(&str) -> bool| {
        all()
            .filter(|(a, _, z, _)| *z == top && ours(a))
            .map(|(_, _, _, v)| v)
            .reduce(f64::max)
    };
    let mine = slowest(&|a| a == OWN[0]).ok_or("the default reopens no store at the top")?;
    let theirs: Vec<String> = ENGINES
        .iter()
        .filter_map(|(e, _)| {
            let v = slowest(&|a| cells::COMPARATORS.contains(&a) && engine_of(a) == Some(e))?;
            Some(format!("{} ms for {e}", figure(v)))
        })
        .collect();
    Ok(format!(
        "The largest store reopened after a crash holds {} keys. With a cold cache Supdb opens it \
         in {} ms, against {}.",
        keys(top),
        figure(mine),
        listed(&theirs)
    ))
}

/// The most an engine's files take per byte stored, over the rows and
/// every rung from `from` keys up: the median of an arm's rounds, the
/// greatest arm's. Supdb's arms are the guarantees' own (`OWN`), and
/// RocksDB's compressed arms are an engine of their own here.
pub fn bytes_per_byte(rows: &[Row], engine: &str, of: (&str, &str), from: u64) -> Option<f64> {
    let ours = |arm: &str| -> bool {
        let lz4 = arm.ends_with("-lz4");
        match engine {
            "Supdb" => OWN.contains(&arm),
            LZ4 => cells::COMPARATORS.contains(&arm) && lz4,
            e => cells::COMPARATORS.contains(&arm) && !lz4 && engine_of(arm) == Some(e),
        }
    };
    rows.iter()
        .flat_map(|r| medians(r, of.0, of.1))
        .filter(|(a, _, z, _)| ours(a) && *z >= from)
        .map(|(_, _, _, v)| v)
        .reduce(f64::max)
}

/// RocksDB's compressed arms, as the table of bytes names them.
const LZ4: &str = "RocksDB with LZ4";

/// The rung from which the table of bytes says the most again: under it an
/// engine that lays a file out ahead of its records is read by what it
/// laid out.
const LARGE: u64 = 1_000_000;

/// The table of the most bytes each engine keeps a byte stored: after the
/// load over every rung, after it from `LARGE` up, and under a held snapshot
/// what it keeps, or in rows that did not count it how far the files grew,
/// which leaves out the pages an engine keeps in a file no longer than it was.
fn bytes(rows: &[Row]) -> Result<String, String> {
    let engines = ["Supdb", "LMDB", "RocksDB", LZ4, "FASTER"];
    let after = ("load", "bytes_on_disk_per_byte");
    let kept = ("snapshot-hold", "kept_disk_bytes_per_byte");
    let grew = ("snapshot-hold", "held_disk_bytes_per_byte");
    let held = if bytes_per_byte(rows, "Supdb", kept, 0).is_some() {
        ("Kept for a held snapshot, any size".to_string(), kept, 0)
    } else {
        (
            "Growth of the files under a held snapshot, any size".to_string(),
            grew,
            0,
        )
    };
    let lines = [
        ("Files after the load, any size".to_string(), after, 0),
        (
            format!("Files after the load, {} keys and up", keys(LARGE)),
            after,
            LARGE,
        ),
        held,
    ];
    let mut s = format!(
        "| Most bytes on disk per byte stored | {} |\n|---|{}",
        engines.join(" | "),
        "---|".repeat(engines.len())
    );
    for (words, of, from) in lines {
        let _ = write!(s, "\n| {words} |");
        for (i, e) in engines.iter().enumerate() {
            match bytes_per_byte(rows, e, of, from) {
                Some(v) => {
                    let _ = write!(s, " {}x |", figure(v));
                }
                None if i == 0 => return Err(format!("the rows hold no {} of supdb's", of.1)),
                None => s.push_str(" not run |"),
            }
        }
    }
    Ok(s)
}

/// One value the rows agree on, or an error naming what they differ in.
fn agreed<T: PartialEq>(rows: &[Row], what: &str, of: impl Fn(&Row) -> T) -> Result<T, String> {
    let mut all = rows.iter().map(of);
    let first = all.next().ok_or("no row is named")?;
    if all.all(|v| v == first) {
        Ok(first)
    } else {
        Err(format!(
            "the rows differ in {what}, and one sentence says it"
        ))
    }
}

fn gibs(b: u64) -> f64 {
    b as f64 / (1u64 << 30) as f64
}

/// A count of bytes in GiB as the README writes it: 1, 1.25, 1.5.
fn gib(b: u64) -> String {
    let s = format!("{:.2}", gibs(b));
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// What the rows were measured on, virtual or not.
fn host_of(rows: &[Row]) -> Result<&'static str, String> {
    Ok(
        if agreed(rows, "whether their machine is virtual", |r| {
            r.machine.virtualised != "none"
        })? {
            "virtual machines"
        } else {
            "machines"
        },
    )
}

/// The shape of a record in words: its key's and its value's.
fn shape_of(rows: &[Row]) -> Result<String, String> {
    let shape = match agreed(rows, "their keys", |r| r.keys)? {
        KeyShape::Numbered => "Keys are sixteen digits, numbered with no gap",
        KeyShape::Ids => "Keys are sixteen hex digits of a random id",
        KeyShape::Long => "Keys are a shared prefix of 48 bytes and sixteen digits",
    };
    let value = agreed(rows, "their values' length", |r| r.value_size)?;
    let compress = agreed(rows, "how far their values compress", |r| {
        (r.compress * 100.0).round() as u64
    })?;
    Ok(format!(
        "{shape}, and values are {value} bytes, {compress}% of them compressible"
    ))
}

/// What a commit holds, in words.
fn commit_of(rows: &[Row]) -> Result<String, String> {
    let commits = agreed(rows, "what a commit holds", |r| r.commits)?;
    let mut held = vec![
        format!("{} in the loads", of_a_commit(commits.load, "put")),
        format!("{} in the mixes", of_a_commit(commits.mix, "update")),
    ];
    if holds_ycsb(rows) {
        held.push(format!(
            "{} in YCSB's workloads",
            of_a_commit(commits.ycsb, "write")
        ));
    }
    Ok(format!("A commit holds {}", listed(&held)))
}

/// The machine, the sizes, the processes and rounds, the shape of a record
/// and what a commit holds: what every figure beside them was measured on.
fn setup(rows: &[Row]) -> Result<String, String> {
    let cpus = agreed(rows, "their CPUs", |r| r.machine.cpus)?;
    let memory = agreed(rows, "their memory", |r| {
        (r.machine.mem_total_kb as f64 / 1e6).round() as u64
    })?;
    let host = host_of(rows)?;
    // A model less its marks: `Intel Xeon @ 2.10GHz`.
    let model = |r: &Row| {
        ["(R)", "(TM)", " Processor", " CPU"]
            .iter()
            .fold(r.machine.cpu_model.clone(), |m, mark| m.replace(mark, ""))
    };
    let models: BTreeSet<String> = rows.iter().map(model).collect();
    let models: Vec<String> = models.into_iter().collect();
    let mut s = format!(
        "The rows are of {host} with {cpus} CPUs ({}) and {memory} GB of memory.",
        listed(&models)
    );
    let (bounded, free): (Vec<&Row>, Vec<&Row>) = rows
        .iter()
        .partition(|r| r.machine.mem_limit_bytes.is_some());
    for (group, at) in [(free, None), (bounded, Some(()))] {
        if group.is_empty() {
            continue;
        }
        let (lo, hi) = rungs(&group)?;
        let reps: BTreeSet<usize> = group.iter().map(|r| rounds(r)).collect();
        let reps = span(
            reps.first().ok_or("no round")?.to_string(),
            reps.last().ok_or("no round")?.to_string(),
        );
        let own: BTreeSet<bool> = group.iter().map(|r| r.own_process()).collect();
        let process = match own.iter().collect::<Vec<_>>()[..] {
            [true] => "each engine's round in a process of its own",
            [false] => "every engine in one process, interleaved",
            _ => return Err("the rows differ in whether a round has its own process".into()),
        };
        let place = match at {
            None => "In memory".to_string(),
            Some(()) => format!("Under a memory limit of {}", limits(&group)),
        };
        let _ = write!(
            s,
            " {place} stores hold {} keys, over {reps} rounds with {process}.",
            span(keys(lo), keys(hi))
        );
    }
    let _ = write!(s, " {}. {}.", shape_of(rows)?, commit_of(rows)?);
    Ok(s)
}

/// The rounds a row ran: the most samples an arm holds at a rung.
fn rounds(r: &Row) -> usize {
    r.measurements
        .iter()
        .filter(|m| m.size.is_some())
        .map(|m| m.samples.len())
        .max()
        .unwrap_or(0)
}

/// How far ahead the mean of a won cell's rounds is, in a hundred.
fn over() -> f64 {
    ((AHEAD - 1.0) * 100.0).round()
}

/// How far behind no round of a won cell is, in a hundred.
fn under() -> f64 {
    ((1.0 - NO_ROUND_UNDER) * 100.0).round()
}

/// The cells counted, each once however many durabilities, configurations
/// and limits it was run under.
fn distinct(cells: &[Cell]) -> usize {
    counted(cells)
        .map(|(e, c)| (c.workload.as_str(), c.quantity.as_str(), c.size, e))
        .collect::<BTreeSet<_>>()
        .len()
}

/// What a cell is and when it is won, with how many of those counted are
/// one another's repeats: a workload's quantity at a size against an
/// engine is counted again for each durability, configuration of the
/// engine and memory limit it was run under.
fn rule(cells: &[Cell]) -> String {
    let unpaired = cells
        .iter()
        .filter(|c| c.standing.verdict == Verdict::Unpaired && engine_of(&c.comparator).is_some())
        .count();
    let (over, under) = (over(), under());
    format!(
        "A cell is one measure of one workload at one size against one competitor. It is counted \
         once for each durability, each configuration of the competitor and each memory limit it \
         ran under, so the {} cells are {} different ones. Another {} have no verdict, a round of \
         theirs being missing. Supdb wins a cell when it is more than {over}% ahead on average \
         and more than {under}% behind in no round, and a mixed win is ahead on average with a \
         round more than {under}% behind. Losses mirror these, and the rest are level.",
        count(counted(cells).count()),
        count(distinct(cells)),
        count(unpaired)
    )
}

/// What a reader of the counts is misled without, beside them: what is won,
/// how many cells are one another's repeats, and what they were measured
/// on. The whole of it is the method's (`setup`, `rule`).
fn brief(rows: &[Row], cells: &[Cell]) -> Result<String, String> {
    let (bounded, free): (Vec<&Row>, Vec<&Row>) = rows
        .iter()
        .partition(|r| r.machine.mem_limit_bytes.is_some());
    let mut stores = Vec::new();
    if !free.is_empty() {
        stores.push(format!("{} keys in memory", keys(rungs(&free)?.1)));
    }
    if !bounded.is_empty() {
        stores.push(format!(
            "{} under a limit of {}",
            keys(rungs(&bounded)?.1),
            limits(&bounded)
        ));
    }
    let reps: BTreeSet<usize> = rows.iter().map(rounds).collect();
    let end = |n: Option<&usize>| n.map(usize::to_string).ok_or("no round");
    Ok(format!(
        "A cell is won when Supdb is more than {}% ahead on average and more than {}% behind in no \
         round. The {} cells are {} different measurements, counted again for each durability, \
         configuration of the competitor and memory limit. Each is over {} rounds, on {} of {} \
         CPUs. {}. The stores hold up to {}. {}. Mixes A to F have the proportions of [YCSB]({YCSB})'s \
         workloads and, but where their hot keys are adjacent, its draws; {}.",
        over(),
        under(),
        count(counted(cells).count()),
        count(distinct(cells)),
        span(end(reps.first())?, end(reps.last())?),
        host_of(rows)?,
        agreed(rows, "their CPUs", |r| r.machine.cpus)?,
        shape_of(rows)?,
        listed(&stores),
        commit_of(rows)?,
        if holds_ycsb(rows) {
            "YCSB's own are counted apart"
        } else {
            "YCSB itself commits each write, and the rows counted here hold none of it"
        }
    ))
}

/// The share of its cells Supdb wins against each engine, a mixed win being
/// no win: `70% against RocksDB, 66% against LMDB`.
fn shares_of(by: &BTreeMap<&'static str, BTreeMap<Verdict, usize>>) -> Vec<String> {
    ENGINES
        .iter()
        .filter_map(|(e, _)| {
            let of = by.get(e)?;
            let won = of.get(&Verdict::Won).copied().unwrap_or(0);
            Some(format!("{}% against {e}", percent(won, of.values().sum())))
        })
        .collect()
}

/// What Supdb wins, in the words the README opens with.
fn opening(by: &BTreeMap<&'static str, BTreeMap<Verdict, usize>>) -> Result<String, String> {
    let shares = shares_of(by);
    let [first, rest @ ..] = &shares[..] else {
        return Err("the rows hold no comparator".into());
    };
    let first = first.replacen("% against", "% of its [benchmarks](#results) against", 1);
    Ok(format!(
        "It wins {}, at the cost of more stored bytes and more code.",
        listed(&[&[first], rest].concat())
    ))
}

/// What the shape of a key changes: Supdb's shares over random ids, and
/// over numbered keys in the same cells of rows of the same commits, which
/// is what holds the engine still between the two. Commits none of `rows`,
/// the table's, is of are said to be others.
fn shapes(rows: &[Row], ids: &[Row], numbered: &[Row]) -> Result<String, String> {
    if ids.iter().any(|r| r.keys != KeyShape::Ids)
        || numbered.iter().any(|r| r.keys != KeyShape::Numbered)
    {
        return Err("a row named for its keys' shape is of another".into());
    }
    let commits = |rows: &[Row]| rows.iter().map(|r| r.sha.clone()).collect::<BTreeSet<_>>();
    let measured = commits(ids);
    if measured != commits(numbered) {
        return Err("the rows of ids and of numbered keys are of different commits".into());
    }
    let at = |rows: &[Row]| -> BTreeMap<_, Cell> {
        rows.iter()
            .flat_map(|r| {
                let of = (r.sha.clone(), r.machine.mem_limit_bytes);
                cells::of_row(&r.class(), r, &[])
                    .0
                    .into_iter()
                    .filter(|c| c.standing.verdict != Verdict::Unpaired)
                    .map(move |c| {
                        let cell = (c.workload.clone(), c.quantity.clone(), c.size);
                        let arms = (c.own.clone(), c.comparator.clone());
                        ((of.clone(), cell, arms), c)
                    })
            })
            .collect()
    };
    let (mut ids, mut numbered) = (at(ids), at(numbered));
    ids.retain(|k, _| numbered.contains_key(k));
    numbered.retain(|k, _| ids.contains_key(k));
    let by = |of: BTreeMap<_, Cell>| shares_of(&counts(&of.into_values().collect::<Vec<_>>()));
    let both = ids.len();
    let (ids, numbered) = (by(ids), by(numbered));
    if ids.is_empty() {
        return Err("the rows of ids and of numbered keys share no cell".into());
    }
    Ok(format!(
        "Where keys are numbered Supdb can place their values by arithmetic. Over random ids it \
         wins {}; over numbered keys, in the same {} cells of rows of the same commits, \
         {}.{}",
        listed(&ids),
        count(both),
        listed(&numbered),
        if commits(rows).is_disjoint(&measured) {
            " The table is of other commits."
        } else {
            ""
        }
    ))
}

/// What the comparators' memory and compression change: Supdb's rates and
/// latencies against RocksDB in memory with and without a bound on its own
/// block cache, and its cells under a limit against RocksDB as it opens and
/// compressed.
fn settings(rows: &[Row]) -> Result<String, String> {
    let tuned = "rocksdb-tuned";
    let bounded = "supdb-cache256";
    let share = |own: &str| {
        let of: Vec<Cell> = rows
            .iter()
            .filter(|r| r.machine.mem_limit_bytes.is_none())
            .filter(|r| r.measurements.iter().any(|m| m.arm == bounded))
            .flat_map(|r| cells::between(&r.class(), r, own, &[tuned]))
            .filter(|c| cells::is_time(&c.quantity) && c.standing.verdict != Verdict::Unpaired)
            .collect();
        let won = |c: &&Cell| c.standing.verdict == Verdict::Won;
        (of.iter().filter(won).count(), of.len())
    };
    let ((held, n), (free, m)) = (share(bounded), share(OWN[0]));
    if n == 0 || n != m {
        return Err(format!(
            "{n} cells of a bounded cache's and {m} of the default's"
        ));
    }
    let limited = |comparator: &str| {
        let of: Vec<Cell> = rows
            .iter()
            .filter(|r| r.machine.mem_limit_bytes.is_some())
            .flat_map(|r| cells::of_row(&r.class(), r, &[]).0)
            .filter(|c| c.comparator == comparator && c.standing.verdict != Verdict::Unpaired)
            .collect();
        let won = |c: &&Cell| c.standing.verdict == Verdict::Won;
        format!(
            "{} of {}",
            count(of.iter().filter(won).count()),
            count(of.len())
        )
    };
    // What `supdb-cache256` is held to, and what every row whose RocksDB has
    // no larger cache recorded or, before it was recorded, gave it.
    let bound = 256u64 << 20;
    let larger = rows
        .iter()
        .filter(|r| r.machine.mem_limit_bytes.is_none())
        .flat_map(|r| &r.measurements)
        .filter(|m| m.arm == tuned && m.quantity == "block_cache_bytes")
        .map(|m| m.samples.iter().any(|b| *b > bound as f64))
        .collect::<BTreeSet<bool>>();
    let mb = bound >> 20;
    let (theirs, held_to) = match larger.last() {
        Some(true) if larger.len() > 1 => {
            return Err("the rows' RocksDB has two sizes of block cache in memory".into())
        }
        Some(true) => (
            "a third of the machine's memory".to_string(),
            format!("{mb} MB"),
        ),
        _ => (format!("{mb} MB"), format!("{mb} MB as well")),
    };
    Ok(format!(
        "In memory Supdb's block cache has no bound and RocksDB's is {theirs}. With Supdb's held \
         to {held_to}, it wins {held} of its {n} durable rates and latencies against RocksDB \
         there, and {free} without. Under a memory limit it wins {} cells against RocksDB \
         uncompressed, as it opens, and {} against RocksDB with LZ4, as its guide recommends.",
        limited(tuned),
        limited("rocksdb-tuned-lz4")
    ))
}

/// The comparators the suite runs and none of the rows holds, which a reader
/// would otherwise take to be counted; none where there are none. The tuned
/// RocksDB is one of them where the rows' was opened as another is, with
/// write buffers sized to the store, whatever its arm is called: what a row
/// recorded says which (`gate::small_buffered`).
fn absent(rows: &[Row]) -> Result<Option<String>, String> {
    let ran: BTreeSet<&str> = rows
        .iter()
        .flat_map(|r| r.measurements.iter().map(|m| m.arm.as_str()))
        .collect();
    let mut out = Vec::new();
    for arm in crate::engines::ARMS_EVERYWHERE {
        if engine_of(arm).is_none() || ran.contains(arm) {
            continue;
        }
        out.push(match arm {
            "rocksdb-plain" => "RocksDB's PlainTable".to_string(),
            "lmdb-nosync-writemap" => {
                "LMDB's writable map where commits are not synced".to_string()
            }
            a => return Err(format!("the README has no words for the comparator {a}")),
        });
    }
    let tuned = "rocksdb-tuned";
    let small = |r: &&Row| crate::gate::small_buffered(r).contains(tuned);
    let sized: Vec<f64> = rows
        .iter()
        .filter(small)
        .flat_map(|r| &r.measurements)
        .filter(|m| m.arm == tuned && m.quantity == "write_buffer_bytes")
        .flat_map(|m| m.samples.iter().copied())
        .collect();
    let mut held = String::new();
    if ran.contains(tuned) && rows.iter().any(|r| small(&r)) {
        let has = |r: &Row| r.measurements.iter().any(|m| m.arm == tuned);
        if rows.iter().any(|r| has(r) && !small(&r)) {
            return Err("the rows' tuned RocksDB is two configurations".into());
        }
        let (lo, hi) = (
            sized.iter().copied().fold(f64::INFINITY, f64::min),
            sized.iter().copied().fold(0.0, f64::max),
        );
        if sized.is_empty() {
            return Err("the rows do not say their RocksDB's write buffers".into());
        }
        held = format!(
            "RocksDB in these rows has write buffers of {:.1} to {:.0} MB, sized to the store, \
             and blocks of 4 KiB. ",
            lo / 1e6,
            hi / 1e6
        );
        out.push(
            "RocksDB with its own write buffers of 64 MiB, its guide's blocks of 16 KiB and a \
             cache of a third of the memory"
                .to_string(),
        );
    }
    Ok((!out.is_empty()).then(|| {
        format!(
            "{held}The suite also runs {}, which these rows are too old to hold.",
            listed(&out)
        )
    }))
}

/// How the default stands against itself with a layout held fixed: each by
/// the rule every cell is read by, a mixed win or loss counted level, and
/// the best of them after the fact by its regret (`cells::best_fixed`).
fn selection(rows: &[Row]) -> Result<String, String> {
    let mut each = Vec::new();
    for (arm, fixes, _) in cells::FIXED.iter().filter(|f| f.2) {
        let of: Vec<Cell> = rows
            .iter()
            .flat_map(|r| cells::between(&r.class(), r, OWN[0], &[arm]))
            .filter(|c| cells::is_time(&c.quantity) && c.standing.verdict != Verdict::Unpaired)
            .collect();
        if of.is_empty() {
            continue;
        }
        let n = |v: Verdict| of.iter().filter(|c| c.standing.verdict == v).count();
        let (won, lost) = (n(Verdict::Won), n(Verdict::Lost));
        each.push(format!(
            "\n| {} | {} | {} | {} |",
            capital(fixes),
            count(won),
            count(of.len() - won - lost),
            count(lost)
        ));
    }
    let best: Vec<Cell> = rows
        .iter()
        .flat_map(|r| cells::best_fixed(&r.class(), r))
        .collect();
    let r = cells::regret(&best).ok_or("the rows hold no arm that fixes a layout")?;
    Ok(format!(
        "The suite also runs Supdb with one layout choice held fixed. These are the rates and \
         latencies the default wins, holds level or on mixed rounds, and loses against each:\n\n\
         | Held fixed | Won | Level or mixed | Lost |\n|---|---|---|---|{}\n\n\
         Against the best of these for each of {} cells, chosen after the fact, the default takes \
         {:.2}x the time at the median and {:.2}x at the 90th percentile.",
        each.concat(),
        count(r.cells),
        r.median,
        r.p90
    ))
}

/// The two engines' shares of the cells the first version ran, as the row
/// it is in counts them (`cells::shares`): a mixed win is no win, as in the
/// table.
fn first_sentence(row: &Row) -> Result<String, String> {
    let (cells, _) = cells::of_row(&row.class(), row, &[]);
    let sh = cells::shares(&cells).ok_or("the row holds no cell the first version ran")?;
    let sizes: BTreeSet<u64> = row.measurements.iter().filter_map(|m| m.size).collect();
    let (lo, hi) = (
        sizes.first().ok_or("the row holds no rung")?,
        sizes.last().ok_or("the row holds no rung")?,
    );
    Ok(format!(
        "On today's suite at {} keys, the first version can run {} of the {} cells. Of those {}, it \
         wins {}% and today's engine {}%.",
        span(keys(*lo), keys(*hi)),
        count(sh.ran),
        count(sh.cells),
        count(sh.ran),
        percent(sh.first, sh.ran),
        percent(sh.today_ran, sh.ran)
    ))
}

/// The rows the README names beside those it counts.
pub struct Beside {
    /// Of the first version, beside today's engine.
    pub first: Row,
    /// Of random ids, and of numbered keys at the same commits.
    pub ids: Vec<Row>,
    pub numbered: Vec<Row>,
}

/// Every passage the rows give, in each page's order.
pub fn said(rows: &[Row], of: &Beside) -> Result<Vec<Said>, String> {
    let cells = cells_of(rows);
    let by = counts(&cells);
    let (short, whole) = limited(rows)?;
    let one = |what, text| Said {
        page: Page::Readme,
        what,
        text,
    };
    let method = |what, text| Said {
        page: Page::Method,
        what,
        text,
    };
    let mut said = vec![
        one("what it wins", opening(&by)?),
        one("the table of cells", table(&by)),
        one("what the counts are of", brief(rows, &cells)?),
        one(
            "what the keys' shape changes",
            shapes(rows, &of.ids, &of.numbered)?,
        ),
        one("what cache and compression change", settings(rows)?),
        one("the cells lost", losses(&cells)?),
        one("the cells lost under a memory limit", short),
        one("the open after a crash", reopen(rows)?),
        one("the table of bytes", bytes(rows)?),
        one("the default against its fixed choices", selection(rows)?),
        one("the first version's share", first_sentence(&of.first)?),
        method("what was measured on", setup(rows)?),
        method("what a cell is", rule(&cells)),
        method("every kind lost under a memory limit", whole),
    ];
    if let Some(text) = absent(rows)? {
        said.insert(5, one("the comparators no row holds", text));
    }
    Ok(said)
}

/// The passages the rows a README names give it. `dir` is the README's
/// directory, from which its rows' paths are read.
pub fn said_of(text: &str, dir: &Path) -> Result<Vec<Said>, String> {
    let read = |p: &String| Row::read(&dir.join(p)).map_err(|e| format!("{p}: {e}"));
    let rows = |key: &str| -> Result<Vec<Row>, String> {
        let paths = named(text, key)
            .filter(|p| !p.is_empty())
            .ok_or(format!("no `<!-- {key}: PATH ... -->` comment names a row"))?;
        paths.iter().map(read).collect()
    };
    let first = <[Row; 1]>::try_from(rows("first-version")?).map_err(|r| {
        format!(
            "the first-version comment names {} rows and not one",
            r.len()
        )
    })?;
    let [first] = first;
    said(
        &rows("rows")?,
        &Beside {
            first,
            ids: rows("ids")?,
            numbered: rows("numbered")?,
        },
    )
}

/// A section of the text: from its heading to the next of its level.
fn section<'a>(text: &'a str, heading: &str) -> Option<&'a str> {
    let at = text.find(&format!("\n{heading}\n"))? + 1;
    let body = &text[at + heading.len()..];
    Some(&body[..body.find("\n## ").unwrap_or(body.len())])
}

/// Text less every stretch from `open` through `close`.
fn without(text: &str, open: &str, close: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(open) {
        out.push_str(&rest[..at]);
        match rest[at..].find(close) {
            Some(end) => rest = &rest[at + end + close.len()..],
            None => rest = "",
        }
    }
    out + rest
}

/// What the README and the method's page say that the README's rows do not
/// give, and what they give that the pages do not say, each named; empty
/// where they agree.
pub fn check(text: &str, method: &str, dir: &Path) -> Result<Vec<String>, String> {
    let said = said_of(text, dir)?;
    let of = |p: Page| match p {
        Page::Readme => text,
        Page::Method => method,
    };
    let mut wrong = Vec::new();
    for s in &said {
        if !of(s.page).contains(&s.text) {
            wrong.push(format!(
                "{}: {} does not say:\n{}",
                s.what,
                s.page.words(),
                s.text
            ));
        }
    }
    for (page, heading) in HELD {
        let Some(body) = section(of(page), heading) else {
            wrong.push(format!("{} has no section `{heading}`", page.words()));
            continue;
        };
        let mut rest = body.to_string();
        for s in said.iter().filter(|s| s.page == page) {
            rest = rest.replacen(&s.text, "", 1);
        }
        // A comment, a picture and a link's address are no claim.
        let rest = without(&rest, "<!--", "-->");
        let rest = without(&rest, "![", ")");
        let rest = without(&rest, "](", ")");
        for l in rest.lines() {
            let names = ENGINES.iter().any(|(e, _)| l.contains(e));
            if names || l.contains(|c: char| c.is_ascii_digit()) {
                wrong.push(format!(
                    "`{heading}` says what no row was counted for: {}",
                    l.trim()
                ));
            }
        }
    }
    Ok(wrong)
}

/// The README's text with the first number of its table's first row one
/// more: the input `bench readme --red` holds the check to failing on.
pub fn damaged(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut done = false;
    let mut in_table = false;
    for l in text.split_inclusive('\n') {
        if l.starts_with("| Competitor |") {
            in_table = true;
        } else if in_table && !done && l.starts_with("| [") {
            let mut parts: Vec<String> = l.split('|').map(str::to_string).collect();
            if let Some(n) = parts
                .get(2)
                .and_then(|p| p.trim().replace(',', "").parse::<usize>().ok())
            {
                parts[2] = format!(" {} ", count(n + 1));
                out.push_str(&parts.join("|"));
                done = true;
                continue;
            }
        }
        out.push_str(l);
    }
    done.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::row::Measurement;
    use Guarantee::{Durable, Memory};

    /// Four banked rows, whole rosters in memory and under two limits, so
    /// the count is of real cells, runs past a thousand and holds every
    /// engine.
    const ROWS: [&str; 4] = [
        "runs/full/20261219T134122Z-4c44eb6.json",
        "runs/full/20261219T180759Z-4c44eb6.json",
        "runs/ooc/20261219T114529Z-31ad7f1.json",
        "runs/ooc/20261219T163730Z-31ad7f1.json",
    ];

    /// The banked row of the first version beside today's engine.
    const FIRST: &str = "runs/first-version/quick/20261219T145815Z-f0e2f38.json";

    fn here() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    /// The banked rows of random ids and of numbered keys, one commit's each.
    const IDS: &str = "runs/full/20261202T013032Z-5488cd3.json \
         runs/ooc/20261202T072813Z-5488cd3.json runs/ooc/20261202T110956Z-5488cd3.json \
         runs/full/20261204T032744Z-acf1c2a.json";
    const NUMBERED: &str = "runs/full/20261201T200633Z-5488cd3.json \
         runs/ooc/20261201T124253Z-5488cd3.json runs/ooc/20261201T154958Z-5488cd3.json \
         runs/full/20261204T025838Z-acf1c2a.json";

    /// A page of the method's passages.
    fn method_for() -> String {
        let said = said_of(&named_rows(), here()).unwrap();
        let of: Vec<String> = said
            .into_iter()
            .filter(|s| s.page == Page::Method)
            .map(|s| s.text)
            .collect();
        format!(
            "# The suite\n\nIt takes 1 row.\n\n## What the README counts\n\n{}\n\n## Checks\n\nOf 3 groups.\n",
            of.join("\n\n")
        )
    }

    fn named_rows() -> String {
        format!(
            "<!-- rows: {} -->\n\n<!-- ids: {IDS} -->\n\n<!-- numbered: {NUMBERED} -->\n\n\
             <!-- first-version: {FIRST} -->\n",
            ROWS.join(" ")
        )
    }

    fn wrong(text: &str) -> Vec<String> {
        check(text, &method_for(), here()).unwrap()
    }

    /// A README of the passages its rows give and the words between them.
    fn readme_for() -> String {
        let named = named_rows();
        let said: Vec<String> = said_of(&named, here())
            .unwrap()
            .into_iter()
            .filter(|s| s.page == Page::Readme)
            .map(|s| s.text)
            .collect();
        let [opening, results @ .., selects, first] = &said[..] else {
            panic!("{said:?}")
        };
        format!(
            "# Supdb\n\nA store of version 7. {opening}\n\n## Results\n\n\
             ![Supdb and LMDB from 10K up](docs/figures/latest-2.svg)\n\n\
             The suite runs the six [YCSB](https://example.org/2010) mixes.\n\n{}\n\n\
             ## How it chooses a layout\n\nRocksDB ships 2 of them. {selects}\n\n\
             ## How a change is accepted\n\n{first}\n\n{named}\n## How it is tested\n\nWith 3 tests.\n",
            results.join("\n\n")
        )
    }

    /// A row of `measurements` alone, on the machine of a banked one:
    /// (arm, guarantee, workload, quantity, rung, each round's sample).
    fn row(ms: &[(&str, Guarantee, &str, &str, u64, f64)]) -> Row {
        let mut r = Row::read(&here().join(FIRST)).unwrap();
        r.cut.clear();
        r.measurements = ms
            .iter()
            .map(
                |&(arm, guarantee, workload, quantity, size, v)| Measurement {
                    workload: workload.into(),
                    arm: arm.into(),
                    guarantee,
                    size: Some(size),
                    quantity: quantity.into(),
                    unit: "u".into(),
                    samples: vec![v; 3],
                },
            )
            .collect();
        r
    }

    #[test]
    fn a_readme_written_from_its_rows_passes() {
        assert_eq!(wrong(&readme_for()), Vec::<String>::new());
    }

    /// Every number of every passage of either page is held: one moved is a
    /// passage the page does not say, by name, and the table damaged by
    /// `--red` is the table.
    #[test]
    fn every_figure_moved_is_named() {
        let (text, method) = (readme_for(), method_for());
        for s in said_of(&text, here()).unwrap() {
            let with = |t: &str| {
                let (r, m) = match s.page {
                    Page::Readme => (text.replacen(&s.text, t, 1), method.clone()),
                    Page::Method => (text.clone(), method.replacen(&s.text, t, 1)),
                };
                check(&r, &m, here()).unwrap()
            };
            let digits: Vec<usize> = s
                .text
                .char_indices()
                .filter(|(_, c)| c.is_ascii_digit())
                .map(|(i, _)| i)
                .collect();
            assert!(
                !digits.is_empty() || s.what == "the comparators no row holds",
                "{}",
                s.what
            );
            // The first, the last and one between.
            for at in [0, digits.len() / 2, digits.len().saturating_sub(1)] {
                let Some(at) = digits.get(at) else { continue };
                let mut t = s.text.clone();
                let d = if t[*at..].starts_with('9') { "8" } else { "9" };
                t.replace_range(*at..at + 1, d);
                let w = with(&t);
                let says = format!("{}: {} does not say", s.what, s.page.words());
                assert!(
                    w.iter().any(|w| w.starts_with(&says)),
                    "{} at {at}: {w:?}",
                    s.what
                );
            }
            // And the passage left out.
            let w = with("");
            assert_eq!(w.len(), 1, "{w:?}");
            assert!(w[0].starts_with(s.what), "{w:?}");
        }
        let w = wrong(&damaged(&text).unwrap());
        assert!(w[0].starts_with("the table of cells: "), "{w:?}");
    }

    /// In the held sections a sentence of the README's own may not name a
    /// comparator or a number; its links, pictures and comments may, and so
    /// may the other sections.
    #[test]
    fn a_claim_no_row_was_counted_for_is_refused() {
        let text = readme_for();
        for (heading, claim) in [
            ("## Results", "FASTER leads in about half the mixes."),
            ("## Results", "Reads are 3x ahead."),
            ("## How a change is accepted", "LMDB was ahead at first."),
        ] {
            let t = text.replacen(heading, &format!("{heading}\n\n{claim}"), 1);
            let w = wrong(&t);
            assert_eq!(
                w,
                [format!(
                    "`{heading}` says what no row was counted for: {claim}"
                )]
            );
        }
        let t = text.replace("## How a change is accepted", "## Climbing");
        assert!(wrong(&t)
            .contains(&"the README has no section `## How a change is accepted`".to_string()));
        let m = method_for().replacen("counts\n", "counts\n\nLMDB is behind.\n", 1);
        let w = check(&text, &m, here()).unwrap();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(
            w[0].ends_with("no row was counted for: LMDB is behind."),
            "{w:?}"
        );
    }

    /// A maximum of the bytes is over every rung and every guarantee's arm,
    /// compressed arms apart, and the second line's from a million keys up.
    #[test]
    fn the_most_bytes_are_over_every_size() {
        let (load, q) = ("load", "bytes_on_disk_per_byte");
        let r = row(&[
            ("supdb", Durable, load, q, 10_000, 2.0),
            ("supdb-heldnoframes", Memory, load, q, 10_000, 2.5),
            ("supdb-nocache", Durable, load, q, 10_000, 50.0),
            ("rocksdb-tuned", Durable, load, q, 10_000, 4.7),
            ("rocksdb-tuned", Durable, load, q, 1_000_000, 1.0),
            ("rocksdb-tuned-lz4", Durable, load, q, 10_000, 9.0),
            ("faster", Memory, load, q, 10_000, 87.2),
        ]);
        let most = |e, from| bytes_per_byte(std::slice::from_ref(&r), e, (load, q), from);
        assert_eq!(most("Supdb", 0), Some(2.5));
        assert_eq!(most("RocksDB", 0), Some(4.7));
        assert_eq!(most("RocksDB", LARGE), Some(1.0));
        assert_eq!(most(LZ4, 0), Some(9.0));
        assert_eq!(most("FASTER", 0), Some(87.2));
        assert_eq!(most("FASTER", LARGE), None);
        assert_eq!(most("LMDB", 0), None);
        assert_eq!((figure(87.24), figure(9.94)), ("87".into(), "9.9".into()));
    }

    /// What a held snapshot kept is said where the rows counted it, and
    /// where they did not, that the figure is the files' growth.
    #[test]
    fn a_held_snapshots_bytes_are_said_as_they_were_counted() {
        let (load, hold) = ("load", "snapshot-hold");
        let held = |q: &'static str| {
            bytes(&[row(&[
                ("supdb", Durable, load, "bytes_on_disk_per_byte", LARGE, 2.0),
                (
                    "supdb",
                    Durable,
                    hold,
                    "held_disk_bytes_per_byte",
                    LARGE,
                    5.0,
                ),
                ("supdb", Durable, hold, q, LARGE, 7.0),
            ])])
            .unwrap()
        };
        let old = held("held_memory_bytes_per_byte");
        assert!(old.contains("| Growth of the files under a held snapshot, any size | 5.0x |"));
        let new = held("kept_disk_bytes_per_byte");
        assert!(new.contains("| Kept for a held snapshot, any size | 7.0x |"));
        assert!(!new.contains("Growth"));
    }

    /// The losses are said to every comparator there is, a kind lost in
    /// more than half its cells by name, one lost in half in the rest, and
    /// a kind with no words is refused.
    #[test]
    fn a_loss_is_named_whichever_comparator_it_is_to() {
        let (rate, tail) = ("ops_per_s", "bytes_on_disk_per_byte");
        let mut ms = vec![
            ("supdb", Durable, "load", rate, 10_000, 100.0),
            ("supdb", Durable, "load", rate, 30_000, 100.0),
            ("supdb", Durable, "load", tail, 10_000, 2.0),
            ("lmdb", Durable, "load", rate, 10_000, 200.0),
            ("lmdb", Durable, "load", rate, 30_000, 50.0),
            ("lmdb", Durable, "load", tail, 10_000, 1.0),
            ("supdb", Durable, "load", tail, 30_000, 2.0),
            ("lmdb", Durable, "load", tail, 30_000, 1.0),
            ("supdb", Durable, "load", tail, 100_000, 2.0),
            ("lmdb", Durable, "load", tail, 100_000, 3.0),
            ("rocksdb-tuned", Durable, "load", rate, 10_000, 50.0),
            ("supdb-heldnoframes", Memory, "mix100s-F", rate, 10_000, 1.0),
            ("faster", Memory, "mix100s-F", rate, 10_000, 3.0),
        ];
        let said = |ms: &[_]| losses(&cells_of(&[row(ms)]));
        assert_eq!(
            said(&ms).unwrap(),
            "Supdb loses 4 of 7 cells: 0 of 1 to RocksDB, 3 of 5 to LMDB and 1 of 1 to FASTER. \
             It loses more than half of these kinds:\n\n\
             - To RocksDB: none.\n\
             - To LMDB: in the ordered load, stored bytes (2 of 3).\n\
             - To FASTER: in mix F, rate (1 of 1).\n\n\
             The other 1 lost cells are of kinds it loses half of or fewer."
        );
        ms.push(("supdb", Durable, "a-new-one", rate, 10_000, 1.0));
        ms.push(("lmdb", Durable, "a-new-one", rate, 10_000, 1.0));
        assert!(said(&ms).unwrap_err().contains("the workload a-new-one"));
    }

    /// The opening is a share an engine, a mixed win being no win and a half
    /// rounded up, and an engine no row holds is not named.
    #[test]
    fn what_it_wins_is_said_as_a_share_against_each_engine() {
        let of = |won: usize, mixed: usize, lost: usize| {
            BTreeMap::from([
                (Verdict::Won, won),
                (Verdict::MixedWin, mixed),
                (Verdict::Lost, lost),
            ])
        };
        let mut by = BTreeMap::from([
            ("RocksDB", of(7, 1, 2)),
            ("LMDB", of(2, 0, 1)),
            ("FASTER", of(1, 3, 4)),
        ]);
        assert_eq!(
            opening(&by).unwrap(),
            "It wins 70% of its [benchmarks](#results) against RocksDB, 67% against LMDB and 13% \
             against FASTER, at the cost of more stored bytes and more code."
        );
        by.remove("RocksDB");
        assert!(opening(&by).unwrap().starts_with(
            "It wins 67% of its [benchmarks](#results) against LMDB and 13% against FASTER, at"
        ));
        assert!(opening(&BTreeMap::new()).is_err());
    }

    /// The keys' shape is priced over the cells both shapes' rows hold at one
    /// commit and one limit, and over rows of one commit alone.
    #[test]
    fn the_keys_shape_is_read_in_the_cells_both_shapes_hold() {
        let cells = |ours: f64, more: bool| {
            let mut ms = vec![
                ("supdb", Durable, "read", "reads_per_s", 10_000, ours),
                ("lmdb", Durable, "read", "reads_per_s", 10_000, 1.0),
            ];
            if more {
                ms.push(("supdb", Durable, "read", "reads_per_s", 30_000, 9.0));
                ms.push(("lmdb", Durable, "read", "reads_per_s", 30_000, 1.0));
            }
            row(&ms)
        };
        let (mut ids, numbered) = (cells(0.5, true), cells(2.0, false));
        ids.keys = KeyShape::Ids;
        let mut table = numbered.clone();
        table.sha = "the table's".into();
        let of = std::slice::from_ref;
        let said = |i: &Row, n: &Row| shapes(of(&table), of(i), of(n));
        let text = said(&ids, &numbered).unwrap();
        assert!(
            text.contains(
                "Over random ids it wins 0% against LMDB; over numbered keys, in the same 1 cells \
                 of rows of the same commits, 100% against LMDB."
            ),
            "{text}"
        );
        assert!(text.ends_with(" The table is of other commits."), "{text}");
        let same = shapes(of(&numbered), of(&ids), of(&numbered)).unwrap();
        assert!(same.ends_with("100% against LMDB."), "{same}");
        assert!(said(&numbered, &numbered).is_err());
        assert!(said(&ids, &ids).is_err());
        let mut limited = numbered.clone();
        limited.machine.mem_limit_bytes = Some(1 << 30);
        assert!(said(&ids, &limited).unwrap_err().contains("share no cell"));
        let mut later = numbered.clone();
        later.sha = "another".into();
        assert!(said(&ids, &later)
            .unwrap_err()
            .contains("different commits"));
    }

    /// The bound on Supdb's cache is read in memory, over the rows that hold
    /// its arm, and compressed RocksDB apart from RocksDB under a limit.
    #[test]
    fn a_cache_as_large_and_compression_are_counted_apart() {
        let (w, q) = ("read", "reads_per_s");
        let free = row(&[
            ("supdb", Durable, w, q, 10_000, 3.0),
            ("supdb", Durable, w, q, 30_000, 3.0),
            ("supdb-cache256", Durable, w, q, 10_000, 3.0),
            ("supdb-cache256", Durable, w, q, 30_000, 1.0),
            ("rocksdb-tuned", Durable, w, q, 10_000, 2.0),
            ("rocksdb-tuned", Durable, w, q, 30_000, 2.0),
        ]);
        let mut bounded = row(&[
            ("supdb", Durable, w, q, 10_000, 3.0),
            ("supdb-cache256", Durable, w, q, 10_000, 3.0),
            ("rocksdb-tuned", Durable, w, q, 10_000, 9.0),
            ("rocksdb-tuned-lz4", Durable, w, q, 10_000, 1.0),
        ]);
        bounded.machine.mem_limit_bytes = Some(1 << 30);
        let other = row(&[
            ("supdb", Durable, w, q, 10_000, 1.0),
            ("rocksdb-tuned", Durable, w, q, 10_000, 9.0),
        ]);
        let text = settings(&[free, bounded.clone(), other]).unwrap();
        assert!(
            text.contains("is 256 MB. With Supdb's held to 256 MB as well, it wins 1 of its 2 "),
            "{text}"
        );
        assert!(text.contains(" there, and 2 without."), "{text}");
        assert!(
            text.contains("it wins 0 of 1 cells against RocksDB uncompressed, as it opens, and 1 of 1 against RocksDB with LZ4"),
            "{text}"
        );
        assert!(settings(&[bounded.clone()]).is_err());
        // The rows say RocksDB's cache: a larger one is said to be one, and
        // two sizes are no sentence.
        let cache = |bytes: f64| {
            let mut r = row(&[
                ("supdb", Durable, w, q, 10_000, 3.0),
                ("supdb-cache256", Durable, w, q, 10_000, 3.0),
                ("rocksdb-tuned", Durable, w, q, 10_000, 2.0),
            ]);
            let mut m = r.measurements[2].clone();
            (m.quantity, m.samples) = ("block_cache_bytes".into(), vec![bytes]);
            r.measurements.push(m);
            r
        };
        let (small, large) = (cache(268_435_456.0), cache(5.0e9));
        let text = settings(&[small.clone(), bounded.clone()]).unwrap();
        assert!(text.contains("RocksDB's is 256 MB. With Supdb's held to 256 MB as well,"));
        let text = settings(&[large.clone(), bounded.clone()]).unwrap();
        assert!(
            text.contains(
                "RocksDB's is a third of the machine's memory. With Supdb's held to 256 MB, it"
            ),
            "{text}"
        );
        assert!(settings(&[small, large, bounded]).is_err());
    }

    /// A comparator of the roster that no row holds is said to be missing,
    /// until one does.
    #[test]
    fn a_comparator_no_row_holds_is_named_until_one_does() {
        let all: Vec<_> = crate::engines::ARMS_EVERYWHERE
            .into_iter()
            .filter(|a| engine_of(a).is_some())
            .map(|a| (a, Durable, "read", "reads_per_s", 10_000, 1.0))
            .collect();
        let buffered = |gone: &[&str], buffer: Option<[f64; 2]>| {
            let of: Vec<_> = all
                .iter()
                .copied()
                .filter(|m| !gone.contains(&m.0))
                .collect();
            let mut r = row(&of);
            if let Some(b) = buffer {
                r.measurements.push(Measurement {
                    workload: crate::run::AUDIT_WORKLOAD.into(),
                    quantity: "write_buffer_bytes".into(),
                    samples: b.to_vec(),
                    ..r.measurements
                        .iter()
                        .find(|m| m.arm == "rocksdb-tuned")
                        .unwrap()
                        .clone()
                });
            }
            absent(&[r])
        };
        let shipped = Some([67_108_864.0; 2]);
        let but = |gone: &[&str]| buffered(gone, shipped);
        assert_eq!(but(&[]).unwrap(), None);
        assert_eq!(
            but(&["rocksdb-plain"]).unwrap().unwrap(),
            "The suite also runs RocksDB's PlainTable, which these rows are too old to hold."
        );
        assert!(but(&["lmdb"]).is_err());
        // A row whose tuned RocksDB had buffers of the store's size holds
        // that one, and lacks the one the arm is.
        let old = buffered(&["rocksdb-plain"], Some([464_000.0, 32_000_000.0]));
        assert_eq!(
            old.unwrap().unwrap(),
            "RocksDB in these rows has write buffers of 0.5 to 32 MB, sized to the store, and \
             blocks of 4 KiB. The suite also runs RocksDB's PlainTable and RocksDB with its own \
             write buffers of 64 MiB, its guide's blocks of 16 KiB and a cache of a third of the \
             memory, which these rows are too old to hold."
        );
        assert!(buffered(&[], None).is_err(), "buffers no row says");
    }

    /// The default's own choices are counted against the arms that fix a
    /// layout, a line each and the times alone, and one that fixes none has
    /// no line and is in no best.
    #[test]
    fn a_choice_is_counted_against_the_layouts_held_fixed_alone() {
        let mut ms = Vec::new();
        for (arm, rate, bytes) in [
            ("supdb", 50.0, 2.0),
            ("supdb-nozpages", 100.0, 1.0),
            ("supdb-settle", 900.0, 1.0),
        ] {
            ms.push((arm, Durable, "read", "reads_per_s", 10_000, rate));
            ms.push((arm, Durable, "read", "reads_per_s", 30_000, 70.0));
            ms.push((
                arm,
                Durable,
                "load",
                "bytes_on_disk_per_byte",
                10_000,
                bytes,
            ));
        }
        let said = selection(&[row(&ms)]).unwrap();
        assert!(
            said.ends_with(
                "|---|---|---|---|\n| No compressed copy of the records | 0 | 1 | 1 |\n\n\
                 Against the best of these for each of 2 cells, chosen after the fact, the \
                 default takes 1.50x the time at the median and 1.90x at the 90th percentile."
            ),
            "{said}"
        );
        assert!(selection(&[row(&ms[6..])]).is_err());
    }

    /// Every rate and latency lost under a limit is on both pages, a mixed
    /// loss too, with the farthest behind either and where; what is won or
    /// level there is in the count beside it alone, stored bytes in the
    /// cells lost, and what is lost with no limit in neither.
    #[test]
    fn a_store_under_a_limit_is_said_by_what_it_loses() {
        let ms = |rate: f64| {
            vec![
                (
                    "supdb",
                    Durable,
                    "beside-30k",
                    "reads_per_s",
                    3_000_000,
                    2.0,
                ),
                (
                    "lmdb",
                    Durable,
                    "beside-30k",
                    "reads_per_s",
                    3_000_000,
                    100.0,
                ),
                ("supdb", Durable, "beside-30k", "p50_us", 3_000_000, 1.0),
                ("lmdb", Durable, "beside-30k", "p50_us", 3_000_000, 5.0),
                (
                    "rocksdb-tuned",
                    Durable,
                    "beside-30k",
                    "p50_us",
                    3_000_000,
                    5.0,
                ),
                ("supdb", Durable, "mix100s-A", "ops_per_s", 10_000_000, rate),
                ("lmdb", Durable, "mix100s-A", "ops_per_s", 10_000_000, 100.0),
                ("supdb", Durable, "ycsb1-B", "ops_per_s", 10_000_000, 80.0),
                ("lmdb", Durable, "ycsb1-B", "ops_per_s", 10_000_000, 100.0),
                ("supdb", Durable, "scan", "entries_per_s", 10_000_000, 9.0),
                ("lmdb", Durable, "scan", "entries_per_s", 10_000_000, 1.0),
                (
                    "supdb",
                    Durable,
                    "load",
                    "bytes_on_disk_per_byte",
                    3_000_000,
                    2.0,
                ),
                (
                    "lmdb",
                    Durable,
                    "load",
                    "bytes_on_disk_per_byte",
                    3_000_000,
                    1.0,
                ),
            ]
        };
        let free = row(&ms(1.0));
        assert!(limited(std::slice::from_ref(&free)).is_err());
        let mut bounded = row(&ms(50.0));
        bounded.machine.mem_limit_bytes = Some(1 << 30);
        // Ahead in one round of three, and behind on the whole.
        let mixed = bounded
            .measurements
            .iter_mut()
            .find(|m| m.arm == "supdb" && m.workload == "ycsb1-B");
        mixed.unwrap().samples[1] = 110.0;
        let (short, whole) = limited(&[free, bounded]).unwrap();
        assert_eq!(
            short,
            "Under a memory limit of 1 GiB, with 3M to 10M keys, 0.3 to 1.1 GiB of records, Supdb \
             loses 3 of 7 cells. These are its rates and latencies lost there, how many \
             more on mixed rounds, and the farthest behind any of them is:\n\n\
             | Under a memory limit | RocksDB | LMDB |\n|---|---|---|\n\
             | In reads beside updates offered at a fixed rate | none of 1 | 1 of 2, 0.020x at 3M |\n\
             | In the mixes | not run | 1 of 1, 0.50x at 10M |\n\
             | In YCSB's workloads | not run | 0 of 1 and 1 mixed, 0.89x at 10M |"
        );
        assert_eq!(
            whole,
            "| Under a memory limit | To | Lost | Mixed loss | Of | Farthest behind |\n\
             |---|---|---|---|---|---|\n\
             | In reads beside updates offered at a fixed rate, read rate | LMDB | 1 | 0 | 1 | 0.020x at 3M |\n\
             | In mix A, rate | LMDB | 1 | 0 | 1 | 0.50x at 10M |\n\
             | In YCSB B, rate | LMDB | 0 | 1 | 1 | 0.89x at 10M |"
        );
    }

    /// One cell under two memory limits is two of the count and one of the
    /// different ones; an unpaired cell is in neither, and said.
    #[test]
    fn a_cell_run_under_two_limits_is_counted_twice_and_said_to_be_one() {
        let r = row(&[
            ("supdb", Durable, "read", "reads_per_s", 10_000, 2.0),
            ("lmdb", Durable, "read", "reads_per_s", 10_000, 1.0),
        ]);
        let mut two = cells_of(&[r.clone(), r]);
        assert!(rule(&two).contains("so the 2 cells are 1 different ones. Another 0 have"));
        two[1].standing.verdict = Verdict::Unpaired;
        assert!(rule(&two).contains("so the 1 cells are 1 different ones. Another 1 have"));
        assert_eq!(
            counts(&two),
            BTreeMap::from([("LMDB", BTreeMap::from([(Verdict::Won, 1)]))])
        );
    }

    /// The counts are of the arms that stand for their engine: what prices
    /// a setting of one is won or lost in none of them, nor said unpaired.
    #[test]
    fn an_arm_that_prices_a_setting_is_in_no_count() {
        let at = |arm, v| (arm, Durable, "read", "reads_per_s", 10_000, v);
        let mut r = row(&[
            at("supdb", 2.0),
            at("rocksdb-tuned", 1.0),
            at("rocksdb-tuned-smallbuffers", 9.0),
            at("rocksdb-tuned-block4k", 9.0),
        ]);
        let one = BTreeMap::from([("RocksDB", BTreeMap::from([(Verdict::Won, 1)]))]);
        assert_eq!(counts(&cells_of(std::slice::from_ref(&r))), one);
        r.measurements[2].samples.pop();
        assert!(rule(&cells_of(&[r])).contains("so the 1 cells are 1 different ones. Another 0"));
    }

    /// The machine, the sizes, the rounds, the shape of a record and what a
    /// commit holds are the rows', and rows that differ in one a single
    /// sentence says are refused.
    #[test]
    fn what_was_measured_on_is_the_rows_own() {
        let mut free = row(&[
            ("supdb", Durable, "read", "reads_per_s", 10_000, 2.0),
            ("supdb", Durable, "read", "reads_per_s", 3_000_000, 2.0),
        ]);
        free.machine.cpus = 4;
        free.machine.mem_total_kb = 16_473_128;
        free.machine.cpu_model = "Intel(R) A Processor".into();
        free.machine.virtualised = "hypervisor".into();
        let mut bounded = free.clone();
        bounded.machine.cpu_model = "B".into();
        bounded.machine.mem_limit_bytes = Some(1280 << 20);
        bounded.measurements.remove(0);
        let mut rows = [free, bounded];
        assert_eq!(
            setup(&rows).unwrap(),
            "The rows are of virtual machines with 4 CPUs (B and Intel A) and 16 GB of memory. In \
             memory stores hold 10K to 3M keys, over 3 rounds with every engine in one process, \
             interleaved. Under a memory limit of 1.25 GiB stores hold 3M keys, over 3 rounds \
             with each engine's round in a process of its own. Keys are sixteen digits, numbered \
             with no gap, and values are 100 bytes, 50% of them compressible. A commit holds \
             1,000 puts in the loads and 100 updates in the mixes."
        );
        rows[0].commits.mix = 1;
        assert!(setup(&rows).unwrap_err().contains("what a commit holds"));
        rows[1].commits.mix = 1;
        assert!(setup(&rows)
            .unwrap()
            .ends_with(" and 1 update in the mixes."));
        let of = |rows: &[Row]| brief(rows, &cells_of(rows)).unwrap();
        assert!(of(&rows).ends_with("the rows counted here hold none of it."));
        rows[1].measurements[0].workload = "ycsb1-A".into();
        assert!(of(&rows).ends_with("YCSB's own are counted apart."));
        assert!(setup(&rows)
            .unwrap()
            .ends_with(" in the loads, 1 update in the mixes and 1 write in YCSB's workloads."));
        rows[1].machine.cpus = 8;
        assert!(setup(&rows).unwrap_err().contains("their CPUs"));
    }

    /// The open after a crash is the largest store's, in the durable
    /// group's cold cell.
    #[test]
    fn the_open_after_a_crash_is_of_the_largest_store() {
        let (w, q) = ("recover", "cold_open_ms");
        let r = row(&[
            ("supdb", Durable, w, q, 10_000, 900.0),
            ("supdb", Durable, w, q, 3_000_000, 247.5),
            ("supdb-nocache", Durable, w, q, 3_000_000, 999.0),
            ("lmdb", Durable, w, q, 3_000_000, 1.57),
            ("rocksdb-tuned", Durable, w, q, 3_000_000, 9.26),
        ]);
        assert_eq!(
            reopen(&[r]).unwrap(),
            "The largest store reopened after a crash holds 3M keys. With a cold cache Supdb \
             opens it in 248 ms, against 9.3 ms for RocksDB and 1.6 ms for LMDB."
        );
    }

    /// The README's sentence of the two shares is what `bench cells` prints
    /// of the same row: one count, read two ways.
    #[test]
    fn the_first_versions_share_is_what_bench_cells_counts() {
        let cells = cells::of_runs(&here().join(cells::FIRST_RUNS), crate::Scale::Quick).unwrap();
        let sh = cells::shares(&cells).unwrap();
        assert!(sh.ran < sh.cells, "the premise: cells it cannot run");
        assert_eq!(
            first_sentence(&Row::read(&here().join(FIRST)).unwrap()).unwrap(),
            format!(
                "On today's suite at 10K to 300K keys, the first version can run {} of the {} \
                 cells. Of those {}, it wins {}% and today's engine {}%.",
                sh.ran,
                count(sh.cells),
                sh.ran,
                percent(sh.first, sh.ran),
                percent(sh.today_ran, sh.ran)
            )
        );
    }

    #[test]
    fn a_rung_is_written_as_the_readme_writes_it() {
        for (n, w) in [
            (10_000, "10K"),
            (300_000, "300K"),
            (1_000_000, "1M"),
            (10_000_000, "10M"),
            (1_500, "1500"),
            (999, "999"),
        ] {
            assert_eq!(keys(n), w);
        }
    }

    #[test]
    fn a_count_sets_off_its_thousands() {
        for (n, w) in [
            (0, "0"),
            (7, "7"),
            (999, "999"),
            (1000, "1,000"),
            (2612, "2,612"),
            (100000, "100,000"),
            (1234567, "1,234,567"),
        ] {
            assert_eq!(count(n), w);
        }
    }

    #[test]
    fn a_readme_with_no_rows_is_refused() {
        let text = readme_for().replace("<!-- rows:", "<!-- no rows:");
        assert!(check(&text, "", here()).is_err());
        let text = readme_for().replace("<!-- first-version:", "<!-- no first-version:");
        assert!(check(&text, "", here())
            .unwrap_err()
            .contains("first-version"));
        let text = readme_for().replace(ROWS[1], "runs/full/no-such-row.json");
        assert!(check(&text, "", here())
            .unwrap_err()
            .contains("no-such-row"));
    }
}
