//! The README's results written from the rows they are read from (`bench
//! readme`).
//!
//! The README names its rows in a comment, `<!-- rows: PATH ... -->`, each
//! path from the README's own directory, and the same way the row that holds
//! the first version beside today's engine (`first-version`), the rows of
//! random ids and the rows of numbered keys of the same commits (`ids`,
//! `numbered`). Every figure of its results is one this module counts from
//! those rows, and it writes the sentence or the table the figure stands in
//! (`said`), so that what the words claim is what was counted. Each stands
//! between two comments that name it (`opens`), where `bench readme --write`
//! writes it, and `bench readme` fails, naming each, where the README does
//! not hold one word for word. So new rows ask for their names in the
//! comment and one command. `--print` prints the passages alone.
//!
//! How the rows were run and how a cell is read are passages too, of the
//! suite's own README (`METHOD`), held there the same way.
//!
//! Every passage of the README is a line of a table there, with the rows it
//! is counted from, how to take each again and what another machine should
//! give (`claims`). A passage the table has no line for is an error, as a
//! row that is gone is.
//!
//! Between them, in the results' two sections and the method's (`HELD`), the
//! pages may say nothing else about a figure or a comparator: a digit or a
//! comparator's name that is in no written passage fails too. Anywhere else
//! in the README a percentage, a factor or a time in milliseconds outside
//! every passage fails (`measured`). A claim made in words with no figure
//! passes unread.

use crate::band::{self, Kind as Measure, Moved, Pair};
use crate::cells::{self, percent, Cell, Verdict, AHEAD, NO_ROUND_UNDER, OWN};
use crate::figures::of_a_commit;
use crate::row::{Guarantee, Measurement, Row};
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
const HELD: [(Page, &str); 5] = [
    (Page::Readme, "## Results"),
    (Page::Readme, "## How a change is accepted"),
    (Page::Method, "## What the README counts"),
    (Page::Method, "## What Supdb loses"),
    (Page::Method, "## Checking a claim"),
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

/// The name the README gives the engine a cell's comparator stands for, none
/// for an arm that prices a setting of one and is in no count.
fn engine_of(c: &Cell) -> Option<&'static str> {
    made_by(&c.comparator).filter(|_| c.stands)
}

/// The same of an arm of a row.
fn engine_in(row: &Row, arm: &str) -> Option<&'static str> {
    made_by(arm).filter(|_| cells::stands_for_engine(row, arm))
}

/// The engine of a comparator arm, one that prices a setting of it too.
fn made_by(comparator: &str) -> Option<&'static str> {
    if comparator.starts_with("lmdb") {
        Some("LMDB")
    } else if comparator.starts_with("rocksdb") {
        Some("RocksDB")
    } else if comparator.starts_with("faster") {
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
        .filter_map(|c| Some((engine_of(c)?, c)))
}

/// Counts by verdict.
type Counts = BTreeMap<Verdict, usize>;

/// Counts by engine and verdict of the cells the README counts.
pub fn counts(cells: &[Cell]) -> BTreeMap<&'static str, Counts> {
    let mut by: BTreeMap<&'static str, Counts> = BTreeMap::new();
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

/// The kinds one place loses: how many of each, and the words.
type LostAt<'a> = Vec<(Tally, &'a str)>;

/// Where a kind of cell is measured, in words, and what of it, by its
/// workload and its quantity: what a loss is named by. An error for one
/// with no words here, so a workload the suite gains is named before the
/// README counts its losses.
fn kind_of(workload: &str, quantity: &str) -> Result<Kind, String> {
    // The open from a cold cache is the second of its store: the first, after
    // the kill, replayed the log, and the store was closed.
    if quantity == "cold_open_ms" {
        return Ok((
            "in the open of a closed store".into(),
            "time from a cold cache",
        ));
    }
    let at = match workload {
        "load" => "in the ordered load".into(),
        "load-shuffled" => "in the shuffled load".into(),
        "load-put" => "in the ordered load by `put`".into(),
        "read" | "read-latency" => "in point reads".into(),
        "read-absent" => "in point reads of absent keys".into(),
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
            } else if w == "mix100-D" {
                // Its reads are uniform where the family's others are not.
                "in mix D with uniform keys".into()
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
        "bytes_on_disk_per_byte" => "stored bytes",
        "device_bytes_per_byte" => "bytes written",
        "kept_disk_bytes_per_byte" => "bytes kept",
        "held_disk_bytes_per_byte" => "growth of its files",
        "device_read_bytes_per_op" => "bytes read",
        q => return Err(format!("the README has no words for the quantity {q}")),
    };
    Ok((at, of))
}

/// What a commit survives before anything syncs it, by the guarantee both
/// arms of a cell give.
fn survives(g: Guarantee) -> &'static str {
    match g {
        Guarantee::Durable => "a power cut",
        Guarantee::Buffered => "its process's death",
        Guarantee::Memory => "nothing until a checkpoint",
    }
}

/// The median of how far ahead the cells of a verdict are, or how far
/// behind: `9.5x`, and a dash where there is none.
fn at_median(cells: &[&Cell], verdict: Verdict) -> String {
    let by: Vec<f64> = cells
        .iter()
        .filter(|c| c.standing.verdict == verdict)
        .filter_map(|c| ratio(c))
        .map(|f| f.max(1.0 / f))
        .collect();
    if by.is_empty() {
        "-".into()
    } else {
        format!("{}x", figure(Samples::new(by).median()))
    }
}

/// A cell's factor: the mean of its rounds' (`Standing::mean`), or the ratio
/// of the medians where the arms have no rounds; none where the cell went to
/// the arm that alone held the rate offered, whose reads were beside other
/// writes than the other's.
fn ratio(c: &Cell) -> Option<f64> {
    (!c.standing.by_rate).then(|| c.standing.mean.unwrap_or(c.standing.factor))
}

/// Of `lost` cells, those lost for the rate offered and not held, in words;
/// nothing where there are none.
fn unheld(n: usize) -> String {
    match n {
        0 => String::new(),
        n => format!(", {n} with the rate offered not held"),
    }
}

/// The table of the cells by comparator, by what a commit of both stores
/// survives, and by verdict, with how far the median cell won is ahead and
/// the median cell lost behind; and what the cells against FASTER are of.
fn table(cells: &[Cell]) -> String {
    let mut s = String::from("| Competitor | A commit survives |");
    for v in VERDICTS {
        let _ = write!(s, " {} |", capital(v.word()));
    }
    s.push_str(" Median win | Median loss |\n|---|---|");
    s.push_str(&"---|".repeat(VERDICTS.len() + 2));
    for (engine, address) in ENGINES {
        for g in [Guarantee::Durable, Guarantee::Buffered, Guarantee::Memory] {
            let of: Vec<&Cell> = counted(cells)
                .filter(|(e, c)| *e == engine && c.guarantee == g)
                .map(|(_, c)| c)
                .collect();
            if of.is_empty() {
                continue;
            }
            let _ = write!(s, "\n| [{engine}]({address}) | {} |", survives(g));
            for v in VERDICTS {
                let n = of.iter().filter(|c| c.standing.verdict == v).count();
                let _ = write!(s, " {} |", count(n));
            }
            let _ = write!(
                s,
                " {} | {} |",
                at_median(&of, Verdict::Won),
                at_median(&of, Verdict::Lost)
            );
        }
    }
    let faster = || counted(cells).filter(|(e, _)| *e == "FASTER");
    let of_faster = faster().count();
    if of_faster > 0 {
        let _ = write!(
            s,
            "\n\nAgainst FASTER nothing of Supdb's is durable until a `sync`, and each write is seen \
             by itself as it is made, as FASTER's is, where Supdb's other cells are of batches seen \
             whole. Those {} cells are of a store that keeps no log (`SyncPolicy::Unlogged`) and \
             takes each write by itself (`Atomicity::Write`)",
            count(of_faster)
        );
        let handles = faster()
            .filter(|(_, c)| c.workload.starts_with("threads-"))
            .count();
        if handles > 0 {
            let _ = write!(
                s,
                "; {} of them are of threads that write through handles of their own",
                count(handles)
            );
        }
        s.push('.');
    }
    let after = faster().filter(|(_, c)| by_a_checkpoint(c)).count();
    if after > 0 {
        let _ = write!(
            s,
            " FASTER's checkpoint, the one its release takes, is part of what was measured: {} of \
             the cells are loads that wait for it or updates that follow it, each key's first \
             copying its record, and a FASTER that takes none is faster in most of those it was \
             paired in ([by how much](bench/ARMS.md#faster)).",
            count(after)
        );
    }
    s
}

/// Whether a cell of FASTER's is a rate its checkpoint after a load holds
/// down: the load's own, which waits for it, or of the updates of the passes
/// that follow it.
fn by_a_checkpoint(c: &Cell) -> bool {
    match c.workload.as_str() {
        "load" | "load-shuffled" | "load-put" => c.quantity == "ops_per_s",
        "scan-lag" | "beside-rewrite" => c.quantity.starts_with("updates_per_s"),
        _ => false,
    }
}

/// How many times behind a rate or a latency is named by itself.
const FAR: f64 = 10.0;

/// One kind of cell to one engine: how many are lost, how many more on mixed
/// rounds, how many there are,
/// and how many times behind the farthest of those lost, or on mixed rounds,
/// is as it was measured; zero for a kind that is no rate or latency.
#[derive(Clone, Copy, Default)]
struct Tally {
    lost: usize,
    mixed: usize,
    of: usize,
    far: f64,
    /// Those lost that the competitor alone held the rate offered in.
    unheld: usize,
}

impl Tally {
    /// Whether the pages name the kind: one lost in more than half its
    /// cells, or behind by over `FAR` times in one.
    fn named(self) -> bool {
        2 * self.lost > self.of || self.far > FAR
    }
}

fn tallies(cells: &[Cell]) -> Result<BTreeMap<&'static str, BTreeMap<Kind, Tally>>, String> {
    let mut by: BTreeMap<_, BTreeMap<Kind, Tally>> = BTreeMap::new();
    for (e, c) in counted(cells) {
        let kind = kind_of(&c.workload, &c.quantity)?;
        let n = by.entry(e).or_default().entry(kind).or_default();
        n.of += 1;
        n.lost += usize::from(c.standing.verdict == Verdict::Lost);
        n.mixed += usize::from(c.standing.verdict == Verdict::MixedLoss);
        let behind = matches!(c.standing.verdict, Verdict::Lost | Verdict::MixedLoss);
        if behind && cells::is_time(&c.quantity) {
            n.far = ratio(c).map_or(n.far, |f| n.far.max(1.0 / f));
            n.unheld += usize::from(c.standing.by_rate);
        }
    }
    Ok(by)
}

/// The kinds of cell a store loses, a line an engine: those lost in more
/// than half their cells, and every rate and latency with a cell behind by
/// more than ten times as it was measured, lost or on mixed rounds, with how
/// far the farthest is. Their counts are the method's (`losses`).
fn loses(cells: &[Cell]) -> Result<String, String> {
    let by = tallies(cells)?;
    let mut s = format!(
        "These are the kinds of cell it loses more than half of, and the rates and latencies \
         it is behind in by over {FAR:.0}x in any cell, with how far at most ([how many of each](bench/README.md#what-supdb-loses)):\n"
    );
    for (e, _) in ENGINES {
        let Some(kinds) = by.get(e) else { continue };
        let (lost, all) = kinds
            .values()
            .fold((0, 0), |a, n| (a.0 + n.lost, a.1 + n.of));
        let mut at: BTreeMap<&str, Vec<(usize, String)>> = BTreeMap::new();
        for ((place, what), n) in kinds.iter().filter(|(_, n)| n.named()) {
            let far = if n.far > FAR {
                format!(" ({}x)", figure(n.far))
            } else if n.unheld == 0 {
                String::new()
            } else if n.unheld == n.lost {
                " (the rate offered not held)".into()
            } else {
                format!(
                    " ({} of {} with the rate offered not held)",
                    n.unheld, n.lost
                )
            };
            at.entry(place)
                .or_default()
                .push((n.lost, format!("{what}{far}")));
        }
        let mut at: Vec<_> = at.into_iter().collect();
        let sum = |k: &[(usize, String)]| k.iter().map(|n| n.0).sum::<usize>();
        at.sort_by(|a, b| sum(&b.1).cmp(&sum(&a.1)).then(a.0.cmp(b.0)));
        let said: Vec<String> = at
            .iter_mut()
            .map(|(place, k)| {
                k.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                let k: Vec<String> = k.iter().map(|k| k.1.clone()).collect();
                format!("{place}, {}", listed(&k))
            })
            .collect();
        let _ = write!(
            s,
            "\n- To {e}, {} of {} cells{}{}.",
            count(lost),
            count(all),
            if said.is_empty() { "" } else { ": " },
            said.join("; ")
        );
    }
    Ok(s)
}

/// The count of the cells RocksDB's lost only by what it had allocated ahead,
/// beside the counts it is in; nothing where there are none.
fn allocated(rows: &[Row]) -> String {
    match by_what_it_allocated(rows) {
        0 => String::new(),
        n => format!(
            "\n\nRocksDB's stored bytes hold the 4 MiB it allocates for its manifest and gives \
             back when it closes. Without them it would be ahead in {} more cells.",
            count(n)
        ),
    }
}

/// What FASTER writes whole, however little of it is used: a page of its log
/// (`kOffsetBits` of `core/address.h`) and one of its index's overflow
/// (`core/malloc_fixed_page_size.h`).
const FASTER_PAGES: u64 = (32 + 64) << 20;

/// How many of the cells of bytes won from FASTER are of stores smaller than
/// the pages it writes whole, whose bytes are those pages'; nothing where
/// there are none.
fn whole_pages(rows: &[Row]) -> String {
    let cells = beside_rows(rows);
    let won = |c: &Cell| engine_of(c) == Some("FASTER") && c.standing.verdict == Verdict::Won;
    let under =
        |r: &Row, c: &Cell| !cells::is_time(&c.quantity) && c.size * record_of(r) < FASTER_PAGES;
    let all = cells.iter().filter(|(_, c)| won(c)).count();
    let of: Vec<u64> = (cells.iter())
        .filter(|(r, c)| won(c) && under(r, c))
        .map(|(_, c)| c.size)
        .collect();
    let Some(most) = of.iter().max() else {
        return String::new();
    };
    format!(
        "\n\nFASTER writes its log in whole pages of 32 MiB and its index's checkpoint in one of 64, \
         more than the records of a store of {} keys take. {} of the {} cells won from it are of \
         the bytes of stores no larger, and the rates of their loads are in part of those pages too.",
        keys(*most),
        count(of.len()),
        count(all)
    )
}

/// That the bytes written are of the ordered load alone, where the rows count
/// them of no other workload; nothing where they do, or count none.
fn written_of(rows: &[Row]) -> String {
    let of: BTreeSet<&str> = rows
        .iter()
        .flat_map(|r| &r.measurements)
        .filter(|m| m.quantity == "device_bytes_per_byte")
        .map(|m| m.workload.as_str())
        .collect();
    if of != BTreeSet::from(["load"]) {
        return String::new();
    }
    "\n\nThe ordered load is the only one whose bytes written these rows count. For the shuffled \
     load and random updates, [pairings beside \
     RocksDB](docs/measurements.md#bytes-the-device-writes-beside-rocksdb) do."
        .into()
}

/// The most memory a store of Supdb's that is counted keeps for a held
/// snapshot, as a factor of the bytes stored, which is no cell; nothing where
/// it keeps none or a competitor keeps as much.
fn kept_in_memory(rows: &[Row]) -> String {
    let most = |own: bool| {
        rows.iter()
            .flat_map(|r| {
                ["kept_memory_bytes_per_byte", "held_memory_bytes_per_byte"]
                    .into_iter()
                    .flat_map(move |q| medians(r, "snapshot-hold", q))
                    .filter(move |(arm, ..)| {
                        OWN.contains(arm) == own && (own || engine_in(r, arm).is_some())
                    })
            })
            .map(|(.., v)| v)
            .fold(0.0, f64::max)
    };
    let (own, theirs) = (most(true), most(false));
    if own <= theirs || own < 0.1 {
        return String::new();
    }
    format!(
        "\n\nIn no count is the memory a held snapshot makes it keep: up to {} bytes for each byte \
         stored, where a competitor kept at most {}.",
        times(own),
        times(theirs)
    )
}

/// The cells lost, of all and to each engine, and the kinds of cell more
/// than half lost to it or behind by over ten times in one, which are those
/// the README names, a line an engine, the most lost first; then how many
/// losses those lines leave out.
fn losses(cells: &[Cell]) -> Result<String, String> {
    let by = tallies(cells)?;
    let of = |e: &str| -> (usize, usize) {
        by.get(e)
            .into_iter()
            .flat_map(|k| k.values())
            .fold((0, 0), |a, n| (a.0 + n.lost, a.1 + n.of))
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
        "Of every cell, in memory and under a limit, Supdb loses {} of {}: {}. Another {} are mixed \
         losses. These are the kinds it loses more than half of, or is behind in by over \
         {FAR:.0}x in any cell, with how many it loses of how many, \
         and how many more on mixed rounds:\n",
        count(lost),
        count(all),
        listed(&each),
        count(
            counted(cells)
                .filter(|(_, c)| c.standing.verdict == Verdict::MixedLoss)
                .count()
        )
    );
    let mut covered = 0;
    for e in held {
        // Where: what is lost there, the most lost first in each.
        let mut at: BTreeMap<&str, LostAt> = BTreeMap::new();
        for ((place, what), n) in by[e].iter().filter(|(_, n)| n.named()) {
            at.entry(place).or_default().push((*n, what));
            covered += n.lost;
        }
        if at.is_empty() {
            let _ = write!(s, "\n- To {e}: none.");
            continue;
        }
        let mut places: Vec<(&str, LostAt)> = at.into_iter().collect();
        for (_, k) in &mut places {
            k.sort_by(|a, b| b.0.lost.cmp(&a.0.lost).then(a.1.cmp(b.1)));
        }
        let sum = |k: &LostAt| k.iter().map(|n| n.0.lost).sum::<usize>();
        places.sort_by(|a, b| sum(&b.1).cmp(&sum(&a.1)).then(a.0.cmp(b.0)));
        let said: Vec<String> = places
            .iter()
            .map(|(place, k)| {
                let k: Vec<String> = k
                    .iter()
                    .map(|(n, what)| {
                        let mixed = match n.mixed {
                            0 => String::new(),
                            m => format!(" and {m} mixed"),
                        };
                        format!("{what} ({} of {}{mixed}{})", n.lost, n.of, unheld(n.unheld))
                    })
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

/// How many times ahead the competitor is, by Supdb's factor over it, with
/// `near_one`'s decimals, so that a little behind does not read as level.
fn behind(factor: f64) -> String {
    format!("{}x", near_one(1.0 / factor))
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
/// those lost either way is, with its rung: infinite where each of them is
/// lost by a rate offered and not held, which has no factor (`ratio`).
#[derive(Clone, Copy)]
struct Behind {
    lost: usize,
    mixed: usize,
    of: usize,
    far: f64,
    at: u64,
    /// Those lost that the competitor alone held the rate offered in, which
    /// are behind by no ratio.
    unheld: usize,
}

impl Behind {
    const NONE: Behind = Behind {
        lost: 0,
        mixed: 0,
        of: 0,
        far: f64::INFINITY,
        at: 0,
        unheld: 0,
    };

    fn with(self, b: Behind) -> Behind {
        let far = if b.far < self.far { b } else { self };
        Behind {
            lost: self.lost + b.lost,
            mixed: self.mixed + b.mixed,
            of: self.of + b.of,
            far: far.far,
            at: far.at,
            unheld: self.unheld + b.unheld,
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
        "in the mixes with adjacent hot keys, and D with uniform keys".into()
    } else {
        kind_of(workload, "ops_per_s")?.0
    })
}

/// The passes that a store which stays in memory under its limit reads
/// nothing in.
const ALONE: [&str; 2] = ["read", "scan"];

/// What a row's passes at a rung read from the device an operation, by their
/// own threads (`read_bytes_per_op`) or behind them (`bg_read_bytes_per_op`).
fn device_reads(r: &Row, size: u64) -> impl Iterator<Item = (&Measurement, f64)> {
    r.measurements
        .iter()
        .filter(move |m| m.size == Some(size) && m.quantity.contains("read_bytes_per_op"))
        .flat_map(|m| m.samples.iter().map(move |b| (m, *b)))
}

/// Whether a row's stores at a rung stayed in memory under its limit: its
/// point reads and its scans alone say what they read from the device, and
/// none of any arm's that is counted read a byte an operation.
fn stayed_in_memory(r: &Row, size: u64) -> bool {
    let counts = |arm: &str| OWN.contains(&arm) || engine_in(r, arm).is_some();
    let mut read = device_reads(r, size)
        .filter(|(m, _)| ALONE.contains(&m.workload.as_str()) && counts(&m.arm))
        .peekable();
    read.peek().is_some() && read.all(|(_, b)| b < 1.0)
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
        let behind = ratio(c).filter(|_| lost + mixed > 0);
        let one = Behind {
            lost,
            mixed,
            of: 1,
            far: behind.unwrap_or(f64::INFINITY),
            at: c.size,
            unheld: usize::from(lost > 0 && c.standing.by_rate),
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
    let far = |b: &Behind| match b.far.is_finite() {
        true => format!("{} at {}", behind(b.far), keys(b.at)),
        false => "-".into(),
    };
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
    let mut stayed: BTreeSet<u64> = BTreeSet::new();
    let mut within = 0;
    let mut device: BTreeSet<String> = BTreeSet::new();
    for r in &bounded {
        for (_, c) in counted(&cells::of_row(&r.class(), r, &[]).0) {
            if stayed_in_memory(r, c.size) {
                stayed.insert(c.size);
                within += 1;
            }
        }
    }
    for r in &bounded {
        for size in stayed.iter().filter(|s| stayed_in_memory(r, **s)) {
            for (m, _) in device_reads(r, *size).filter(|(m, b)| {
                *b >= 1.0 && (OWN.contains(&&*m.arm) || cells::COMPARATORS.contains(&&*m.arm))
            }) {
                device.insert(place_of(&m.workload)?);
            }
        }
    }
    let device: Vec<String> = device.into_iter().collect();
    let device = if device.is_empty() {
        String::new()
    } else {
        format!("The device was read {}. ", listed(&device))
    };
    let stayed: Vec<String> = stayed.into_iter().map(keys).collect();
    let stayed = if stayed.is_empty() {
        String::new()
    } else {
        format!(
            "Of those cells {} are at {} keys, where the store fits under the limit: its passes of \
             point reads and of scans alone read under a byte an operation from the device. {device}",
            count(within),
            listed(&stayed)
        )
    };
    let mut short = format!(
        "Under a memory limit of {}, with {} keys, {} GiB of records, Supdb loses {} of {} cells. \
         {stayed}These are the rates and latencies it loses under the limit, how many \
         more on mixed rounds, and by how many times the competitor is ahead at most, its rate over \
         Supdb's or Supdb's latency over its:\n\n| Under a memory limit | {} |\n|---|{}",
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
        .filter(|(_, p)| p.values().any(|b| b.lost + b.mixed > 0))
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
                    let by = match b.far.is_finite() {
                        true => format!(", by {}", behind(b.far)),
                        false => String::new(),
                    };
                    let _ = write!(
                        short,
                        " {} of {}{mixed}{}{by} |",
                        b.lost,
                        b.of,
                        unheld(b.unheld)
                    );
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
        "| Under a memory limit | To | Lost | Mixed loss | Of | Behind by at most |\n\
         |---|---|---|---|---|---|",
    );
    for (((place, what), e), b) in &kinds {
        let _ = write!(
            whole,
            "\n| {}, {what} | {e} | {}{} | {} | {} | {} |",
            capital(place),
            b.lost,
            unheld(b.unheld),
            b.mixed,
            b.of,
            far(b)
        );
    }
    Ok((short, whole))
}

/// What the tables of factors have a line for: the words, the workloads and
/// the quantity.
type Line = (&'static str, &'static [&'static str], &'static str);

/// The passes in which one thread reads while another updates as fast as its
/// engine lets it.
const BESIDE: &[&str] = &["beside", crate::run::BESIDE_WORKLOAD];

/// Those in which the other's updates are offered at a rate, alike for every
/// engine (`run::BESIDE_RATES`): another question, so a line of its own. A row
/// that holds these has no cell of the reads in the others
/// (`cells::diagnostic`).
const PACED: &[&str] = &["beside-10k", "beside-30k", "beside-100k"];

const POINT_READS: Line = ("Point reads", &["read"], "reads_per_s");
const SCANS: Line = ("Scans of 100 entries", &["scan"], "entries_per_s");
const ORDERED: Line = ("Ordered load", &["load"], "ops_per_s");
const SHUFFLED: Line = ("Shuffled load", &["load-shuffled"], "ops_per_s");
const MIX_C: Line = ("Mix C, all reads", &["mix100s-C"], "ops_per_s");
const MIX_E: Line = ("Mix E, scans of 50", &["mix100s-E"], "ops_per_s");
const READS_BESIDE: Line = ("Reads beside a writer", BESIDE, "reads_per_s");
const UPDATES_BESIDE: Line = ("Updates beside a reader", BESIDE, "updates_per_s");
const READS_PACED: Line = ("Reads beside updates at a rate", PACED, "reads_per_s");
const OPEN: Line = (
    "Open after a kill, files cached",
    &["recover", "recover-shuffled"],
    "open_ms",
);

const LINES: [Line; 20] = [
    POINT_READS,
    SCANS,
    ORDERED,
    SHUFFLED,
    ("Mix A, half updates", &["mix100s-A"], "ops_per_s"),
    ("Mix B, 5% updates", &["mix100s-B"], "ops_per_s"),
    MIX_C,
    ("Mix D, reads of the latest", &["mix100s-D"], "ops_per_s"),
    MIX_E,
    ("Mix F, read-modify-write", &["mix100s-F"], "ops_per_s"),
    ("YCSB A, half updates", &["ycsb1-A"], "ops_per_s"),
    ("YCSB B, 5% updates", &["ycsb1-B"], "ops_per_s"),
    ("YCSB C, all reads", &["ycsb1-C"], "ops_per_s"),
    ("YCSB D, reads of the latest", &["ycsb1-D"], "ops_per_s"),
    ("YCSB E, scans of 1 to 100", &["ycsb1-E"], "ops_per_s"),
    ("YCSB F, read-modify-write", &["ycsb1-F"], "ops_per_s"),
    READS_BESIDE,
    UPDATES_BESIDE,
    READS_PACED,
    OPEN,
];

/// A column of a table of factors: its name, and the arms it is of.
type Column = (&'static str, &'static [&'static str]);

/// The columns of the table of factors: the engine's name, and the arms it
/// is run as beside the durable default, or beside FASTER's guarantee. An
/// arm whose commits are written and not synced is in the counts alone. Of
/// RocksDB's two with its block-based files, a row's is the one that stands
/// for it there (`cells::rocksdb_in`).
const COLUMNS: [Column; 5] = [
    ("LMDB", &["lmdb", "lmdb-nordahead"]),
    ("RocksDB", &["rocksdb-tuned", "rocksdb-tuned-memtable"]),
    (LZ4, &["rocksdb-tuned-lz4"]),
    (PLAIN, &["rocksdb-plain"]),
    ("FASTER", &["faster"]),
];

/// Where each is in `COLUMNS`.
const OF_LMDB: usize = 0;
const OF_ROCKSDB: usize = 1;
const OF_PLAIN: usize = 3;
const OF_FASTER: usize = 4;

/// The columns of stores with no ordered scan: a hash table's, and that of
/// files which find a key by its hash.
const SCANLESS: [&str; 2] = [PLAIN, "FASTER"];

/// RocksDB's configurations with synced commits, as the method's table of them
/// names them: the ones in `COLUMNS` and those that price a setting beside
/// them, which are in no count.
const ROCKSDBS: [Column; 6] = [
    (
        "Its last writes kept in memory",
        &["rocksdb-tuned-memtable"],
    ),
    ("Flushed after a load", &["rocksdb-tuned"]),
    (
        "Write buffers sized to the store",
        &["rocksdb-tuned-smallbuffers"],
    ),
    ("LZ4", &["rocksdb-tuned-lz4"]),
    ("LZ4 in blocks of 4 KiB", &["rocksdb-tuned-lz4-block4k"]),
    ("PlainTable", &["rocksdb-plain"]),
];

/// Where a store stands to its memory, as the tables of factors part them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Free,
    /// Under a limit its records take less than half of.
    Small,
    /// Under a limit its records take half of up to twice.
    Near,
    /// Under a limit its records are twice or more.
    Past,
}

/// The places in the order the pages take them.
const PLACES: [Place; 4] = [Place::Free, Place::Small, Place::Near, Place::Past];

/// A record's bytes: its key's and its value's.
fn record_of(r: &Row) -> u64 {
    (r.keys.key_len() + r.value_size) as u64
}

/// What a store's records take of its row's memory limit, where it has one.
fn of_limit(r: &Row, size: u64) -> Option<f64> {
    let limit = r.machine.mem_limit_bytes?;
    Some((size * record_of(r)) as f64 / limit as f64)
}

fn place(r: &Row, size: u64) -> Place {
    match of_limit(r, size) {
        None => Place::Free,
        Some(x) if x < 0.5 => Place::Small,
        Some(x) if x < 2.0 => Place::Near,
        Some(_) => Place::Past,
    }
}

/// A place in words, by the stores of it the rows hold: `In memory, 10K to
/// 3M keys`; none where they hold none.
fn place_words(rows: &[Row], at: Place) -> Option<String> {
    let mut sizes = BTreeSet::new();
    let mut shares = BTreeSet::new();
    for r in rows {
        for size in r.measurements.iter().filter_map(|m| m.size) {
            if place(r, size) == at {
                sizes.insert(size);
                shares.extend(of_limit(r, size).map(|x| format!("{x:.2}")));
            }
        }
    }
    let of = format!("{} keys", span(keys(*sizes.first()?), keys(*sizes.last()?)));
    let shares: Vec<String> = shares.into_iter().collect();
    Some(match at {
        Place::Free => format!("In memory, {of}"),
        Place::Past => format!("{of}, {} times the memory limit", listed(&shares)),
        _ => format!("{of}, {} of the memory limit", listed(&shares)),
    })
}

/// A place in a sentence, by the stores of it the rows hold: `in memory`,
/// `at 3M keys under a memory limit`.
fn place_in(rows: &[Row], at: Place) -> String {
    if at == Place::Free {
        return "in memory".into();
    }
    let sizes: BTreeSet<u64> = (rows.iter())
        .flat_map(|r| {
            r.measurements
                .iter()
                .filter_map(move |m| Some((r, m.size?)))
        })
        .filter(|(r, size)| place(r, *size) == at)
        .map(|(_, size)| size)
        .collect();
    let of = (sizes.first().zip(sizes.last())).map(|(lo, hi)| span(keys(*lo), keys(*hi)));
    format!("at {} keys under a memory limit", of.unwrap_or_default())
}

/// Several cells' factors as one: the geometric mean, and the least and the
/// most.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Factor {
    mean: f64,
    least: f64,
    most: f64,
}

impl Factor {
    fn of(by: &[f64]) -> Option<Factor> {
        (!by.is_empty()).then(|| Factor {
            mean: (by.iter().map(|f| f.ln()).sum::<f64>() / by.len() as f64).exp(),
            least: by.iter().copied().fold(f64::INFINITY, f64::min),
            most: by.iter().copied().fold(0.0, f64::max),
        })
    }

    /// `2.2x (1.5 to 3.6)`, each figure as `said` writes it.
    fn words(&self, said: fn(f64) -> String) -> String {
        let [mean, least, most] = [self.mean, self.least, self.most].map(said);
        format!("{mean}x ({least} to {most})")
    }
}

/// A factor over a competitor: 0.030, 0.98, 2.2, 16.
fn times(x: f64) -> String {
    if x < 0.0995 {
        format!("{x:.3}")
    } else if x < 0.995 {
        format!("{x:.2}")
    } else {
        figure(x)
    }
}

/// A factor most of whose kind are near one, and so with two decimals up to
/// ten, the two ends of a range alike: 0.041, 0.98, 1.11, 2.30, 15.
fn near_one(x: f64) -> String {
    if (0.0995..9.995).contains(&x) {
        format!("{x:.2}")
    } else {
        times(x)
    }
}

/// The factors of a line's cells at a place, over `cells`: `between`'s of a
/// pair of arms or `of_row`'s, each beside the row it is of.
fn factor(cells: &[(&Row, Cell)], line: &Line, at: Place, arms: &[&str]) -> Option<Factor> {
    let by: Vec<f64> = cells
        .iter()
        .filter(|(r, c)| place(r, c.size) == at && arms.contains(&&*c.comparator))
        .filter(|(_, c)| line.1.contains(&&*c.workload) && cells::base(&c.quantity) == line.2)
        .filter_map(|(_, c)| c.standing.mean)
        .collect();
    Factor::of(&by)
}

/// A line's figure at a place, as `said` writes it, or the word for having
/// none where the arms ran and no cell of theirs has a ratio, as where one of
/// two did not hold the rate offered; none where no arm ran, or where `cells`
/// are of the arms that are counted and none of them is.
fn figured(
    rows: &[Row],
    cells: &[(&Row, Cell)],
    line: &Line,
    at: Place,
    arms: &[&str],
    said: fn(f64) -> String,
) -> Option<String> {
    if let Some(f) = factor(cells, line, at, arms) {
        return Some(f.words(said));
    }
    let counted = cells.iter().all(|(_, c)| c.stands);
    let ran = |r: &Row| {
        let paced = cells::is_paced(r);
        r.measurements.iter().any(|m| {
            m.size.is_some_and(|z| place(r, z) == at)
                && arms.contains(&&*m.arm)
                && (!counted || made_by(&m.arm).is_none() || engine_in(r, &m.arm).is_some())
                && line.1.contains(&&*m.workload)
                && cells::base(&m.quantity) == line.2
                && !cells::diagnostic(paced, &m.workload, &m.quantity)
        })
    };
    rows.iter().any(ran).then(|| "no ratio".into())
}

/// What the tables of factors leave out for a rate offered that one arm alone
/// held, over the lines and arms they are of, in a sentence; nothing where
/// they leave out none.
fn left_by_rate<'a>(
    cells: impl Iterator<Item = &'a (&'a Row, Cell)>,
    lines: &[Line],
    other: &str,
) -> String {
    let (mut own, mut theirs) = (0, 0);
    for (_, c) in cells.filter(|(_, c)| c.standing.by_rate) {
        let of = |l: &Line| l.1.contains(&&*c.workload) && cells::base(&c.quantity) == l.2;
        if lines.iter().any(of) {
            match c.standing.verdict {
                Verdict::Won => own += 1,
                _ => theirs += 1,
            }
        }
    }
    if own + theirs == 0 {
        return String::new();
    }
    format!(
        " Reads beside updates at a rate that one of the two alone held are in no mean here: {} \
         in all, the rate held by Supdb in {} and by {other} in {}.",
        count(own + theirs),
        count(own),
        count(theirs)
    )
}

/// Every named row's cells that are counted, each beside its row.
fn beside_rows(rows: &[Row]) -> Vec<(&Row, Cell)> {
    let mut of = beside_rows_all(rows);
    of.retain(|(_, c)| c.stands);
    of
}

/// The same with the cells of the arms that price a setting, in no count.
fn beside_rows_all(rows: &[Row]) -> Vec<(&Row, Cell)> {
    rows.iter()
        .flat_map(|r| {
            let of = cells::of_row(&r.class(), r, &[]).0;
            of.into_iter().map(move |c| (r, c))
        })
        .collect()
}

/// A table for each place the rows hold, of Supdb's rate over each of
/// `columns`, a line of `LINES` each, and the lines that are in the table in
/// memory and, no store under a limit having run them, in no other. A line that
/// any store under a limit ran is in each of their tables, `not run` where it
/// was not.
fn tables(rows: &[Row], cells: &[(&Row, Cell)], columns: &[Column]) -> (String, Vec<&'static str>) {
    let has = |line: &Line, at: Place| {
        (columns.iter()).any(|(_, arms)| figured(rows, cells, line, at, arms, times).is_some())
    };
    let bounded = |line: &Line| PLACES[1..].iter().any(|at| has(line, *at));
    let mut s = String::new();
    for at in PLACES {
        let Some(words) = place_words(rows, at) else {
            continue;
        };
        let columns: Vec<&Column> = (columns.iter())
            .filter(|(_, arms)| {
                let has = |l: &Line| figured(rows, cells, l, at, arms, times).is_some();
                LINES.iter().any(has)
            })
            .collect();
        if columns.is_empty() {
            continue;
        }
        let names: Vec<&str> = columns.iter().map(|c| c.0).collect();
        let _ = write!(
            s,
            "\n\n| {words} | {} |\n|---|{}",
            names.join(" | "),
            "---|".repeat(names.len())
        );
        for line in &LINES {
            let here = match at {
                Place::Free => has(line, at) || bounded(line),
                _ => bounded(line),
            };
            if !here {
                continue;
            }
            let _ = write!(s, "\n| {} |", line.0);
            for (e, arms) in &columns {
                let words = match figured(rows, cells, line, at, arms, times) {
                    Some(f) => f,
                    None if SCANLESS.contains(e) && line.0.contains("cans") => "no scans".into(),
                    None => "not run".into(),
                };
                let _ = write!(s, " {words} |");
            }
        }
    }
    let limits = PLACES[1..]
        .iter()
        .any(|at| place_words(rows, *at).is_some());
    let free = LINES.iter().filter(|l| limits && has(l, Place::Free));
    (s, free.filter(|l| !bounded(l)).map(|l| l.0).collect())
}

/// A line's name as a sentence takes it, less the gloss after its comma: the
/// letter of a mix and of a workload of YCSB's own is a name, and has no
/// article.
fn in_words(line: &str) -> String {
    let name = line.split(',').next().unwrap_or(line);
    match name.strip_prefix("Mix ") {
        Some(letter) => format!("mix {letter}"),
        None if name.starts_with("YCSB") => name.to_string(),
        None => format!("the {}", name.to_lowercase()),
    }
}

/// The lines that no store under a limit ran, in a sentence; nothing where
/// there are none.
fn not_under_a_limit(lines: &[&str]) -> String {
    let mut of: Vec<String> = Vec::new();
    for line in lines {
        let words = match line {
            l if l.starts_with("YCSB") => "YCSB's own workloads".to_string(),
            l => in_words(l),
        };
        if !of.contains(&words) {
            of.push(words);
        }
    }
    match of.is_empty() {
        true => String::new(),
        false => format!(" Rows under a limit leave out {}.", listed(&of)),
    }
}

/// The lines of the tables in which a RocksDB that is in no count is ahead of
/// Supdb by a cell's margin on average, and the one counted there is not: each
/// with how it was configured and Supdb's rate over it.
fn turned_by_another(rows: &[Row]) -> Vec<String> {
    let cells = beside_rows_all(rows);
    let behind = |f: &Factor| f.mean * AHEAD < 1.0;
    let mut out = Vec::new();
    for at in PLACES {
        for line in &LINES {
            let counted = (cells.iter())
                .filter(|(_, c)| c.stands)
                .cloned()
                .collect::<Vec<_>>();
            let beside = (cells.iter())
                .filter(|(_, c)| !c.stands)
                .cloned()
                .collect::<Vec<_>>();
            let stands = [OF_ROCKSDB, 2, OF_PLAIN]
                .iter()
                .filter_map(|e| factor(&counted, line, at, COLUMNS[*e].1));
            if stands.into_iter().any(|f| behind(&f)) {
                continue;
            }
            for (how, arms) in ROCKSDBS {
                if let Some(f) = factor(&beside, line, at, arms).filter(behind) {
                    out.push(format!(
                        "{} {}, {} with {}",
                        in_words(line.0),
                        place_in(rows, at),
                        f.words(times),
                        how.to_lowercase()
                    ));
                }
            }
        }
    }
    out
}

/// Every configuration of RocksDB's with synced commits that the rows hold,
/// those in no count too, a column each in the tables of factors.
fn rocksdbs(rows: &[Row]) -> Option<String> {
    let cells: Vec<(&Row, Cell)> = (beside_rows_all(rows).into_iter())
        .filter(|(_, c)| c.guarantee == Guarantee::Durable)
        .collect();
    let (tables, _) = tables(rows, &cells, &ROCKSDBS);
    (!tables.is_empty()).then(|| {
        format!(
            "RocksDB is run in several configurations ([what each is](ARMS.md#rocksdbs-settings)). \
             In memory the README counts the one that keeps its last writes in memory after a load, \
             and its PlainTable; under a limit it counts the one flushed after a load, uncompressed \
             and with LZ4. Supdb's rate over each:{tables}"
        )
    })
}

/// Supdb's rate over each competitor's, by workload: in memory, and where
/// the store is under half of its memory limit, about as large, and several
/// times it.
fn factors(rows: &[Row]) -> Result<String, String> {
    let cells = beside_rows(rows);
    // The picture above the tables is of the arms that sync each commit.
    let undrawn = (cells.iter())
        .any(|(_, c)| engine_of(c) == Some("FASTER"))
        .then_some("FASTER, which syncs no commit, is not drawn. ");
    let mut s = undrawn.unwrap_or_default().to_string();
    s.push_str("Supdb's rate over the competitor's, so that under 1x is behind:");
    let (tables, free) = tables(rows, &cells, &COLUMNS);
    s.push_str(&tables);
    let _ = write!(
        s,
        "\n\nEach is the geometric mean over sizes{} and threads, with the range after it, an open's \
         rate being one over its time.{}{} Commits are synced, but beside FASTER, where nothing \
         is durable until a checkpoint of its or a `sync` of Supdb's.{} Mixes draw their keys as \
         [YCSB]({YCSB}) does and commit {} at a time, where YCSB{} commits each.",
        if rows.iter().any(|r| r.machine.mem_limit_bytes.is_some()) {
            ", limits"
        } else {
            ""
        },
        left_by_rate(
            cells
                .iter()
                .filter(|(_, c)| COLUMNS.iter().any(|(_, a)| a.contains(&&*c.comparator))),
            &LINES,
            "the competitor"
        ),
        not_under_a_limit(&free),
        match storage(rows)? {
            Some(Storage { asks: false, .. }) => {
                " On these machines a sync waits for the device to take the write and asks for no \
                 flush of its cache ([how the stores were \
                 mounted](bench/README.md#what-the-readme-counts))."
            }
            _ => "",
        },
        of_a_commit(agreed(rows, "what a commit holds", |r| r.commits.mix)?, "update"),
        if holds_ycsb(rows) {
            ", in the lines under its name,"
        } else {
            ""
        }
    );
    if LINES.iter().any(|l| {
        let past = [Place::Near, Place::Past];
        (past.iter()).any(|at| factor(&cells, l, *at, COLUMNS[OF_FASTER].1).is_some())
    }) {
        let _ = write!(s, " {ONE_AT_A_TIME}");
    }
    // Under a limit the arm that stands for RocksDB keeps no memtable.
    if (cells.iter())
        .any(|(_, c)| c.comparator.ends_with("-memtable") && MIX_E.1.contains(&&*c.workload))
    {
        let _ = write!(s, " {E_COMES_LAST}");
    }
    s.push_str(&processors(rows));
    let turned = turned_by_another(rows);
    if !turned.is_empty() {
        let _ = write!(
            s,
            " RocksDB [configured otherwise](bench/README.md#what-the-readme-counts), in no count, \
             is ahead of Supdb in {}.",
            listed(&turned)
        );
    }
    if rows.iter().any(flushes_in_memory) {
        s.push_str(
            " In memory RocksDB's loads end with a flush the suite no longer asks it for, and it \
             loads and reads small stores faster without \
             ([how much](bench/EVIDENCE.md#rocksdbs-settings-paired)).",
        );
    }
    if rows.iter().any(new_logs_under_a_limit) {
        s.push_str(
            " Under a limit it loads faster than here as the suite now opens it \
             ([how much](bench/EVIDENCE.md#recycled-logs-under-a-memory-limit)).",
        );
    }
    Ok(s)
}

/// How FASTER is driven where its log does not hold the store.
const ONE_AT_A_TIME: &str =
    "A read of FASTER's that has to wait for the device is completed before its thread begins the \
     next, where FASTER can have many under way.";

/// What the order of the mixes (`run::MIX_ORDER`) leaves RocksDB's scans in
/// the last of them, where its memtable is kept.
const E_COMES_LAST: &str =
    "The mixes follow one another over one store and E is the last, where YCSB loads a store for \
     its own E: in memory RocksDB's scans there step over the versions of hot keys that the mixes \
     before left in its memtable, which [others of its \
     settings](bench/ARMS.md#rocksdbs-settings) flush sooner.";

/// How many processors each engine kept busy in the loads and the mixes in
/// memory, each driven by one thread: the time all its threads took over the
/// pass's own. Nothing where the rows do not say.
fn processors(rows: &[Row]) -> String {
    let mut of: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for r in rows.iter().filter(|r| r.machine.mem_limit_bytes.is_none()) {
        for w in ["load", "load-shuffled"].iter().chain(MIXES.1) {
            let rate: BTreeMap<(&str, u64), f64> = medians(r, w, "ops_per_s")
                .map(|(a, _, z, v)| ((a, z), v))
                .collect();
            for (a, _, z, us) in medians(r, w, "cpu_us_per_op") {
                let engine = match OWN.contains(&a) {
                    true => Some("Supdb"),
                    false => engine_in(r, a),
                };
                if let Some((e, v)) = engine.zip(rate.get(&(a, z))) {
                    of.entry(e).or_default().push(us * v / 1e6);
                }
            }
        }
    }
    let said: Vec<String> = (["Supdb"].into_iter())
        .chain(ENGINES.iter().map(|(e, _)| *e))
        .filter_map(|e| {
            let f = Factor::of(of.get(e)?)?;
            Some(format!("{} in {e}", span(figure(f.least), figure(f.most))))
        })
        .collect();
    match said.len() {
        0 | 1 => String::new(),
        _ => format!(
            " One thread drives a load or a mix, and an engine's own threads work beside it. In \
             memory the processors kept busy were {}.",
            listed(&said)
        ),
    }
}

/// The filesystem the rows' stores were on and whether a sync there asks the
/// device to flush its cache.
struct Storage {
    words: String,
    asks: bool,
}

/// The stores' filesystem by what the rows recorded of it; none where they
/// recorded nothing, and an error where they were on two.
fn storage(rows: &[Row]) -> Result<Option<Storage>, String> {
    let mut kinds = BTreeSet::new();
    for m in rows.iter().map(|r| &r.machine) {
        let Some(mount) = m.filesystem.as_deref() else {
            continue;
        };
        let kind = mount.split(' ').next().unwrap_or(mount);
        let cache = m.write_cache.as_deref().unwrap_or("not said");
        kinds.insert((kind, m.sync_flushes().unwrap_or(true), cache));
    }
    let mut kinds = kinds.into_iter();
    let Some((kind, asks, cache)) = kinds.next() else {
        return Ok(None);
    };
    if kinds.next().is_some() {
        return Err(
            "the rows' stores were on two kinds of storage, and one sentence says it".into(),
        );
    }
    Ok(Some(Storage {
        words: match asks {
            true => format!(
                "{kind}, on a device whose cache is {cache}. A sync waits for the device to take \
                 the write and to flush its cache"
            ),
            false => format!(
                "{kind} mounted `nobarrier`, on a device whose cache is {cache}. A sync waits for \
                 the device to take the write and asks for no flush of its cache, as on a device \
                 whose cache outlives a power cut: every synced rate here is of that, for every \
                 engine alike"
            ),
        },
        asks,
    }))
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

/// What an open from a cold cache costs on the largest store the rows reopen,
/// loaded in order and loaded in random order where the row has both: the
/// second open of a store that was killed, the first having replayed its log
/// and been closed. The durable default against each engine by its
/// fastest durable configuration in the same row, one that is in no count too,
/// and where several rows reopen it, of the one the default is slowest in,
/// after either load: a loss is told against what is to be beaten.
fn reopen(rows: &[Row]) -> Result<String, String> {
    let loads = [
        ("recover", "in order"),
        ("recover-shuffled", "in random order"),
    ];
    let all =
        |r, load| medians(r, load, "cold_open_ms").filter(|(_, g, _, _)| *g == Guarantee::Durable);
    let top = rows
        .iter()
        .flat_map(|r| loads.iter().flat_map(move |(w, _)| all(r, w)))
        .map(|(_, _, z, _)| z)
        .max()
        .ok_or("no row reopens a store after a crash")?;
    let fastest = |r, load, of: &dyn Fn(&str) -> bool| {
        all(r, load)
            .filter(|(a, _, z, _)| *z == top && of(a))
            .map(|(_, _, _, v)| v)
            .reduce(f64::min)
    };
    let own = |r, load| fastest(r, load, &|a| a == OWN[0]);
    let (row, _) = rows
        .iter()
        .flat_map(|r| loads.iter().filter_map(move |(w, _)| Some((r, own(r, w)?))))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .ok_or("the default reopens no store at the top")?;
    let said: Vec<String> = loads
        .iter()
        .filter_map(|(load, order)| {
            let mine = own(row, load)?;
            let theirs: Vec<String> = ENGINES
                .iter()
                .filter_map(|(e, _)| {
                    let v = fastest(row, load, &|a| made_by(a) == Some(e))?;
                    Some(format!("{} ms for {e}", figure(v)))
                })
                .collect();
            let (mine, theirs) = (figure(mine), listed(&theirs));
            Some(format!("loaded {order}, in {mine} ms, against {theirs}"))
        })
        .collect();
    Ok(format!(
        "The largest store opened again with a cold cache holds {} keys. It was killed, opened once, \
         which replayed its log, and closed before its files were dropped from the cache. Supdb \
         opened it then, on the machine it was measured on, {}.",
        keys(top),
        said.join("; and ")
    ))
}

/// Whether an arm is one of an engine's as a table of the most of
/// something names engines, in a row.
fn in_table(row: &Row, engine: &str, arm: &str) -> bool {
    let lz4 = arm.ends_with("-lz4");
    match engine {
        "Supdb" => OWN.contains(&arm),
        LZ4 => cells::COMPARATORS.contains(&arm) && lz4,
        e => cells::COMPARATORS.contains(&arm) && !lz4 && engine_in(row, arm) == Some(e),
    }
}

/// The most an engine's files take per byte stored, over the rows and
/// every rung from `from` keys up: the median of an arm's rounds, the
/// greatest arm's. Supdb's arms are the guarantees' own (`OWN`), and
/// RocksDB's compressed arms are an engine of their own here.
pub fn bytes_per_byte(rows: &[Row], engine: &str, of: (&str, &str), from: u64) -> Option<f64> {
    rows.iter()
        .flat_map(|r| {
            medians(r, of.0, of.1).filter(move |(a, _, z, _)| in_table(r, engine, a) && *z >= from)
        })
        .map(|(_, _, _, v)| v)
        .reduce(f64::max)
}

/// The table of the most memory each engine holds a byte stored, at the
/// largest store of the rows in memory and of those under each limit: the
/// anonymous bytes at their peak across the load and across mix A, and its
/// files in memory: the page cache after the load and at its most across mix
/// A, with the memory files as each ends, which the kernel cannot take back.
/// The two of a moment are one arm's in one row, the pair with the greatest
/// sum, so that they are of a configuration that ran. None where no row holds
/// the counts.
fn held_in_memory(rows: &[Row]) -> Option<String> {
    let engines = ["Supdb", "LMDB", "RocksDB", LZ4, "FASTER"];
    let moments: [[(&str, &[&str]); 2]; 2] = [
        [
            ("across the load, anonymous", &["anon_peak_bytes_load"]),
            (
                "after the load, files in memory",
                &["cache_bytes_load", "shmem_bytes_load"],
            ),
        ],
        [
            ("across mix A, anonymous", &["anon_peak_bytes_mix"]),
            (
                "across mix A, files in memory",
                &["cache_bytes_mix", "shmem_bytes_mix"],
            ),
        ],
    ];
    let mut lines = String::new();
    let limits: BTreeSet<Option<u64>> = rows.iter().map(|r| r.machine.mem_limit_bytes).collect();
    for limit in limits {
        let kind = match limit {
            None => "In memory".to_string(),
            Some(b) => format!("Under a memory limit of {} GiB", gib(b)),
        };
        let of = || rows.iter().filter(|r| r.machine.mem_limit_bytes == limit);
        let killed = || of().flat_map(|r| r.memory_killed.iter().map(move |k| (r, k)));
        for moment in moments {
            // What each arm held in each row, a byte stored.
            let mut held: BTreeMap<(usize, &str, u64), [Option<f64>; 2]> = BTreeMap::new();
            for (at, r) in of().enumerate() {
                let record = (r.keys.key_len() + r.value_size) as f64;
                for (i, (_, quantities)) in moment.into_iter().enumerate() {
                    for (arm, _, size, v) in
                        (quantities.iter()).flat_map(|q| medians(r, crate::memory::WORKLOAD, q))
                    {
                        let cells = held.entry((at, arm, size)).or_default();
                        *cells[i].get_or_insert(0.0) += v / (size as f64 * record);
                    }
                }
            }
            // A rung every pass was killed at is one with an answer too.
            let sizes = held
                .keys()
                .map(|k| k.2)
                .chain(killed().map(|(_, k)| k.size));
            let Some(top) = sizes.max() else {
                continue;
            };
            held.retain(|k, _| k.2 == top);
            let any_killed = killed().any(|(_, k)| k.size == top);
            for (i, (words, _)) in moment.into_iter().enumerate() {
                if !any_killed && held.values().all(|cells| cells[i].is_none()) {
                    continue;
                }
                let _ = write!(lines, "\n| {kind}, {} keys, {words} |", keys(top));
                for e in engines {
                    // Killed in one rep is killed: the reps that lived are of
                    // the least it needed.
                    if killed().any(|(r, k)| k.size == top && in_table(r, e, &k.arm)) {
                        lines.push_str(" killed |");
                        continue;
                    }
                    let sum = |cells: &[Option<f64>; 2]| cells.iter().flatten().sum::<f64>();
                    let most = (held.iter())
                        .filter(|((at, arm, _), _)| {
                            of().nth(*at).is_some_and(|r| in_table(r, e, arm))
                        })
                        .map(|(_, cells)| cells)
                        .max_by(|a, b| sum(a).total_cmp(&sum(b)));
                    let _ = match most.map(|cells| cells[i]) {
                        Some(Some(v)) => write!(lines, " {}x |", figure(v)),
                        Some(None) => write!(lines, " not read |"),
                        None => write!(lines, " not run |"),
                    };
                }
            }
        }
    }
    // What the word means, where the table has it.
    let word = match lines.contains(" killed |") {
        true => {
            "\n\nKilled is an engine whose process needed more memory than the limit in the pass \
             that reads what is held, beyond the pages of its files, which the kernel takes back."
        }
        false => "",
    };
    (!lines.is_empty()).then(|| {
        format!(
            "| Most memory held per byte stored | {} |\n|---|{}{lines}{word}",
            engines.join(" | "),
            "---|".repeat(engines.len())
        )
    })
}

/// RocksDB's compressed arms, as the table of bytes names them.
const LZ4: &str = "RocksDB with LZ4";
const PLAIN: &str = "RocksDB's PlainTable";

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
    if rows.iter().any(|r| r.machine.virtualised == "unknown") {
        return Err("a row does not say whether its machine is virtual".into());
    }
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

/// What a commit holds, in words: `1,000 new keys in the loads and ...`.
fn commit_of(rows: &[Row]) -> Result<String, String> {
    let commits = agreed(rows, "what a commit holds", |r| r.commits)?;
    let mut held = vec![
        format!("{} in the loads", of_a_commit(commits.load, "new key")),
        format!("{} in the mixes", of_a_commit(commits.mix, "update")),
    ];
    if holds_ycsb(rows) {
        held.push(format!(
            "{} in YCSB's workloads",
            of_a_commit(commits.ycsb, "write")
        ));
    }
    Ok(listed(&held))
}

/// A machine's memory in GB, rounded.
fn memory(r: &Row) -> u64 {
    (r.machine.mem_total_kb as f64 / 1e6).round() as u64
}

/// A machine's processor less its marks: `Intel Xeon @ 2.10GHz`.
fn model(r: &Row) -> String {
    ["(R)", "(TM)", " Processor", " CPU"]
        .iter()
        .fold(r.machine.cpu_model.clone(), |m, mark| m.replace(mark, ""))
}

/// The machine, the sizes, the processes and rounds, the shape of a record,
/// what a commit holds and how long a pass is: what every figure is measured
/// on, a line each.
fn setup(rows: &[Row]) -> Result<String, String> {
    let models: BTreeSet<String> = rows.iter().map(model).collect();
    let models: Vec<String> = models.into_iter().collect();
    let mut s = format!(
        "| The rows counted | |\n|---|---|\n| Machines | {} of {} CPUs ({}) and {} GB of memory |",
        host_of(rows)?,
        agreed(rows, "their CPUs", |r| r.machine.cpus)?,
        listed(&models),
        agreed(rows, "their memory", memory)?
    );
    let (bounded, free): (Vec<&Row>, Vec<&Row>) = rows
        .iter()
        .partition(|r| r.machine.mem_limit_bytes.is_some());
    for (group, under) in [(free, false), (bounded, true)] {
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
        let place = if under {
            format!("Stores under a memory limit of {}", limits(&group))
        } else {
            "Stores in memory".into()
        };
        let _ = write!(
            s,
            "\n| {place} | {} keys, over {reps} rounds, {process} |",
            span(keys(lo), keys(hi))
        );
    }
    if let Some(on) = storage(rows)? {
        let _ = write!(s, "\n| Storage | {} |", on.words);
    }
    let _ = write!(
        s,
        "\n| Records | {} |\n| A commit | {} |\n| A pass | {} |\n| Mixes A to F | the proportions of \
         [YCSB]({YCSB})'s workloads A to F. One family draws its keys as YCSB does; in the other the \
         hot keys lie side by side, and D's are uniform. {} |",
        shape_of(rows)?,
        commit_of(rows)?,
        passes(rows)?,
        if holds_ycsb(rows) {
            "YCSB's own workloads, a commit a write, are counted apart"
        } else {
            "YCSB itself commits each write alone, and no row counted here holds that"
        }
    );
    Ok(s)
}

/// How long the default's pass under a cell lasted, by the median of its
/// rounds, and the workload and rung it is of; none for a cell that is no
/// time, and in a row that did not record it.
fn pass_of(r: &Row, c: &Cell) -> Option<f64> {
    let (workload, secs) = match crate::run::secs_cell(&c.workload, &c.quantity) {
        Some(cell) => cell,
        None => (
            c.workload.clone(),
            format!("secs{}", &c.quantity[cells::base(&c.quantity).len()..]),
        ),
    };
    r.measurements
        .iter()
        .find(|m| {
            m.arm == c.own
                && m.guarantee == c.guarantee
                && m.size == Some(c.size)
                && m.workload == workload
                && m.quantity == secs
        })
        .map(|m| Samples::new(m.samples.clone()).median())
}

/// How long a pass lasts, over every rate and latency counted whose pass's
/// time is recorded: the rule, what it does not hold of the cells counted
/// (`run::min_pass_governs`, and the passes at a rate offered, which last as
/// long as their updates are offered for), the median and the longest.
fn passes(rows: &[Row]) -> Result<String, String> {
    const EVENTS: [&str; 2] = ["open_ms", "cold_open_ms"];
    let mut all: Vec<(f64, String, u64)> = Vec::new();
    let mut counts: BTreeSet<&str> = BTreeSet::new();
    let (mut events, mut ycsb) = (false, false);
    for r in rows {
        for (_, c) in counted(&cells::of_row(&r.class(), r, &[]).0) {
            if !cells::is_time(&c.quantity) {
                continue;
            }
            if EVENTS.contains(&cells::base(&c.quantity)) {
                events = true;
                continue;
            }
            let of = crate::run::secs_cell(&c.workload, &c.quantity);
            let phase = of.map_or(c.workload.clone(), |p| p.0);
            if phase.starts_with("ycsb1-") {
                ycsb = true;
            } else if crate::run::is_beside_paced(&phase) {
                counts.insert("a pass at a rate offered");
            } else if !crate::run::min_pass_governs(&phase) {
                counts.insert(if phase == crate::run::LAG_BURST {
                    "a burst of updates"
                } else {
                    "a cold read"
                });
            }
            if let Some(secs) = pass_of(r, c) {
                all.push((secs, kind_of(&c.workload, &c.quantity)?.0, c.size));
            }
        }
    }
    let longest = all
        .iter()
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .ok_or("no row says how long a pass lasted")?;
    let half = Samples::new(all.iter().map(|p| p.0).collect()).median();
    let mut but = Vec::new();
    if !counts.is_empty() {
        let ends = if counts.len() > 1 {
            "end at their"
        } else {
            "ends at its"
        };
        let of: Vec<&str> = counts.into_iter().collect();
        but.push(format!("{}, which {ends} count", of.join(" and ")));
    }
    if ycsb {
        but.push(format!(
            "YCSB's own workloads, which end at their count or at {} s",
            crate::ycsb::BOUND_SECS
        ));
    }
    if events {
        but.push("an open, which is one event".into());
    }
    let but = if but.is_empty() {
        String::new()
    } else {
        format!(", but for {}", but.join(", and "))
    };
    Ok(format!(
        "makes its count of operations and goes on until it has lasted {} s{but}. Of the {} rates and \
         latencies with a pass's time recorded, half rest on a pass of Supdb's of {half:.2} s or \
         less, and the longest, {} of {} keys, takes {} s",
        crate::run::MIN_PASS_SECS,
        count(all.len()),
        longest.1,
        keys(longest.2),
        figure(longest.0)
    ))
}

/// Which Supdb the cells are of: a count an arm, in the words that say what
/// it moves from the defaults. An error for an arm with no words here.
fn configured(cells: &[Cell]) -> Result<String, String> {
    let mut by: BTreeMap<usize, usize> = BTreeMap::new();
    for (_, c) in counted(cells) {
        let at = OWN
            .iter()
            .position(|a| *a == c.own)
            .ok_or(format!("{} is no arm of Supdb's that is counted", c.own))?;
        *by.entry(at).or_default() += 1;
    }
    let mut s =
        String::from(
            "Every arm of Supdb's is opened without its blocks' checksums, which no comparator \
             checks on a read either ([what each verifies](ARMS.md#what-each-engine-verifies)). What \
             else each moves:\n\n\
             | Supdb's arm | Cells | What it moves from the defaults |\n|---|---|---|",
        );
    for (at, n) in by {
        let moves = match OWN[at] {
            "supdb" => "nothing: every commit is synced",
            "supdb-nosync" => {
                "each commit is written to the log and not synced (`SyncPolicy::EveryN`)"
            }
            "supdb-ingest" => {
                "each commit is written to the log and not synced (`SyncPolicy::EveryN`), and \
                 merging is left to the background threads (`Options::partition_on_flush` off), \
                 which a load's clock does not wait for"
            }
            "supdb-heldpartinplace" => {
                "against FASTER: no log is kept and nothing is durable until a `sync` \
                 (`SyncPolicy::Unlogged`), each write is seen by itself as it is made \
                 (`Atomicity::Write`), and the table writes go to holds twice the store's records \
                 (`Options::shared_table_bytes`) with its index sized ahead \
                 (`Options::shared_index_slots`), as FASTER's log and index are"
            }
            a => return Err(format!("no words say what {a} moves from the defaults")),
        };
        let _ = write!(s, "\n| `{}` | {} | {moves} |", OWN[at], count(n));
    }
    Ok(s)
}

/// What chance decides, by two arms that do the same work: the default and
/// the one with its second layout off, in memory, where none is built. How
/// many verdicts between them are not level, and how far one arm stands from
/// the other a round at a time, over every rate of the round.
fn chance(rows: &[Row]) -> Result<String, String> {
    let twin = "supdb-nozpages";
    let free: Vec<&Row> = rows
        .iter()
        .filter(|r| r.machine.mem_limit_bytes.is_none())
        .collect();
    let cells: Vec<Cell> = free
        .iter()
        .flat_map(|r| cells::between(&r.class(), r, OWN[0], &[twin]))
        .filter(|c| cells::is_time(&c.quantity) && c.standing.verdict != Verdict::Unpaired)
        .collect();
    let of = |verdicts: [Verdict; 2]| {
        let of = cells.iter();
        count(
            of.filter(|c| verdicts.contains(&c.standing.verdict))
                .count(),
        )
    };
    let mut by_round = Vec::new();
    for r in &free {
        by_round.extend(rounds_beside(r, OWN[0], twin));
    }
    let f = Factor::of(&by_round).ok_or(format!("no row in memory holds {twin}"))?;
    Ok(format!(
        "How much of this is chance shows between two arms that do the same work: Supdb, and Supdb \
         with its second layout off, in memory, where none is built. Of {} rates and latencies \
         between them the rule calls {} won or lost and another {} a mixed win or loss. The cells of an arm's round move together: \
         taken a round at a time, one repetition at one size with all its rates at once, the first stands at {:.2}x to {:.2}x of the \
         second. So a verdict rests on its rounds, and many cells that agree are not as many pieces \
         of evidence.",
        count(cells.len()),
        of([Verdict::Won, Verdict::Lost]),
        of([Verdict::MixedWin, Verdict::MixedLoss]),
        f.least,
        f.most
    ))
}

/// One arm's rates over another's a round at a time, a round being one rep of
/// each arm at one size: the geometric mean over every rate both hold at that
/// size in as many samples as the row's rounds, but those
/// that are no cell (`cells::diagnostic`): a rate offered is alike by its
/// offer.
fn rounds_beside(r: &Row, a: &str, b: &str) -> Vec<f64> {
    let reps = rounds(r);
    let paced = cells::is_paced(r);
    let rates = |arm: &str| -> BTreeMap<_, &[f64]> {
        r.measurements
            .iter()
            .filter(|m| !cells::diagnostic(paced, &m.workload, &m.quantity))
            .filter(|m| m.arm == arm && cells::base(&m.quantity).ends_with("_per_s"))
            .filter(|m| m.samples.len() == reps && m.samples.iter().all(|v| *v > 0.0))
            .map(|m| ((&m.workload, &m.quantity, m.size), &m.samples[..]))
            .collect()
    };
    let (a, b) = (rates(a), rates(b));
    let sizes: BTreeSet<Option<u64>> = a.keys().map(|k| k.2).collect();
    sizes
        .into_iter()
        .flat_map(|size| (0..reps).map(move |i| (size, i)))
        .filter_map(|(size, i)| {
            let by: Vec<f64> = a
                .iter()
                .filter(|(k, _)| k.2 == size)
                .filter_map(|(k, mine)| Some(mine[i] / b.get(k)?[i]))
                .collect();
            Factor::of(&by).map(|f| f.mean)
        })
        .collect()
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
fn rule(rows: &[Row], cells: &[Cell]) -> String {
    let unpaired = cells
        .iter()
        .filter(|c| c.standing.verdict == Verdict::Unpaired && engine_of(c).is_some())
        .count();
    let (over, under) = (over(), under());
    format!(
        "A cell is one measure of one workload at one size against one competitor. It is counted \
         once for each durability, each configuration of the competitor and each memory limit it \
         ran under, so the {} cells are {} different ones. Another {} have no verdict, a round of \
         theirs being missing.{}{} Supdb wins a cell when it is more than {over}% ahead on average \
         and more than {under}% behind in no round, and a mixed win is ahead on average with a \
         round more than {under}% behind. {}Losses mirror these, and the rest are level.",
        count(counted(cells).count()),
        count(distinct(cells)),
        count(unpaired),
        short_tails(rows),
        loaded_again(cells),
        offered(cells)
    )
}

/// How many of the cells counted are of the ordered load made by `put`
/// (`run::LOAD_PUT_WORKLOAD`) against an engine with one call for a new key
/// and for a value replaced, whose load it is over again; nothing where none
/// are.
fn loaded_again(cells: &[Cell]) -> String {
    let n = counted(cells)
        .filter(|(engine, c)| *engine != "LMDB" && c.workload == crate::run::LOAD_PUT_WORKLOAD)
        .count();
    if n == 0 {
        return String::new();
    }
    format!(
        " Of those counted {} are of the ordered load made a second time, by `put`, against \
         RocksDB and FASTER, which have one call for a new key and for a value replaced: to them \
         it is the first load over again.",
        count(n)
    )
}

/// The tails that are in no count since too few samples stood under them in
/// a round (`figures::tail_holds`), and in how many Supdb is behind by what
/// they read; nothing where none are.
fn short_tails(rows: &[Row]) -> String {
    let tail =
        |c: &Cell| crate::figures::samples_needed(&c.quantity).is_some() && engine_of(c).is_some();
    let (mut left, mut behind) = (0, 0);
    for r in rows {
        let of = |r: &Row| cells::of_row(&r.class(), r, &[]).0;
        let at = |c: &Cell| {
            let key = [&c.workload, &c.quantity, &c.own, &c.comparator].map(String::clone);
            (key, c.size)
        };
        let held: BTreeSet<_> = of(r).iter().filter(|c| tail(c)).map(at).collect();
        // The same row, as though every tail had samples enough.
        let mut all = r.clone();
        for m in &mut all.measurements {
            if crate::run::is_ops(&m.quantity) || crate::run::is_tail_count(&m.quantity) {
                m.samples.fill(f64::from(u32::MAX));
            }
        }
        for c in of(&all)
            .iter()
            .filter(|c| tail(c) && !held.contains(&at(c)))
        {
            left += 1;
            behind += usize::from(matches!(
                c.standing.verdict,
                Verdict::Lost | Verdict::MixedLoss
            ));
        }
    }
    if left == 0 {
        return String::new();
    }
    format!(
        " Another {} are of tail latencies with too few samples in a round to hold their quantile, \
         and are in no count; Supdb is behind in {} of them.",
        count(left),
        count(behind)
    )
}

/// What wins a cell of a rate offered, where a counted cell went by it: the
/// other rule is of rates and times, which an arm that missed the rate has
/// none of.
fn offered(cells: &[Cell]) -> &'static str {
    if counted(cells).any(|(_, c)| c.standing.by_rate) {
        "Where updates are offered at a rate, a cell is won by the store that held the rate in \
         every round where the other did not, whatever its reads. "
    } else {
        ""
    }
}

/// What a reader of the counts is misled without, under them: what a cell
/// is, how many are one another's repeats, what they were measured on, how
/// long a pass lasts and what a verdict rests on. The whole of it is the
/// method's (`setup`, `rule`, `chance`).
fn brief(rows: &[Row], cells: &[Cell]) -> Result<String, String> {
    let reps: BTreeSet<usize> = rows.iter().map(rounds).collect();
    let end = |n: Option<&usize>| n.map(usize::to_string).ok_or("no round");
    Ok(format!(
        "A cell is one measure of one workload at one size against one competitor. It is won when \
         Supdb is more than {}% ahead on average and more than {}% behind in no round. {}The {} \
         cells are {} different measurements, counted again for each durability, configuration of \
         the competitor and memory limit. Each is over {} rounds, on {} of {} CPUs and {} GB of \
         memory, and rests on those rounds: the cells of one round move together. {}{}. A pass \
         {}. The rows are of {}. [How the rows were run and are read](bench/README.md#what-the-readme-counts) is a page \
         of its own.",
        over(),
        under(),
        offered(cells),
        count(counted(cells).count()),
        count(distinct(cells)),
        span(end(reps.first())?, end(reps.last())?),
        host_of(rows)?,
        agreed(rows, "their CPUs", |r| r.machine.cpus)?,
        agreed(rows, "their memory", memory)?,
        shape_of(rows)?,
        in_bytes(rows)?,
        passes(rows)?,
        made(rows)?
    ))
}

/// What the stores in memory take as records, and the shared caches of the
/// processors they were measured on; nothing where no row is in memory.
fn in_bytes(rows: &[Row]) -> Result<String, String> {
    let free: Vec<Row> = (rows.iter())
        .filter(|r| r.machine.mem_limit_bytes.is_none())
        .cloned()
        .collect();
    if free.is_empty() {
        return Ok(String::new());
    }
    let (least, most) = rungs(&free.iter().collect::<Vec<_>>())?;
    let record = agreed(&free, "a record's bytes", record_of)?;
    let caches: BTreeSet<usize> = free.iter().map(|r| r.machine.l3).collect();
    let caches: Vec<String> = (caches.iter())
        .map(|b| format!("{:.0}", *b as f64 / 1e6))
        .collect();
    let mb = |keys: u64| figure((keys * record) as f64 / 1e6);
    Ok(format!(
        ", so that the stores in memory hold {} to {} MB of records, beside a cache the processor's \
         cores share of {} MB",
        mb(least),
        mb(most),
        listed(&caches)
    ))
}

/// The day a row was taken, in words.
fn day(r: &Row) -> Result<String, String> {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let of = |at: std::ops::Range<usize>| r.utc.get(at)?.parse::<usize>().ok();
    (|| {
        let month = MONTHS.get(of(4..6)?.checked_sub(1)?)?;
        Some(format!("{} {month} {}", of(6..8)?, of(0..4)?))
    })()
    .ok_or(format!("no day in {}", r.utc))
}

/// When the rows were taken and of which commits.
fn made(rows: &[Row]) -> Result<String, String> {
    let mut days: Vec<(String, String)> = Vec::new();
    for r in rows {
        days.push((r.utc.clone(), day(r)?));
    }
    days.sort();
    days.dedup_by(|a, b| a.1 == b.1);
    let days: Vec<String> = days.into_iter().map(|d| d.1).collect();
    let commits: BTreeSet<String> = (rows.iter())
        .map(|r| format!("`{}`", r.sha.chars().take(7).collect::<String>()))
        .collect();
    let commits: Vec<String> = commits.into_iter().collect();
    Ok(format!(
        "{}, at {} {}",
        listed(&days),
        if commits.len() == 1 {
            "commit"
        } else {
            "commits"
        },
        listed(&commits)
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

/// What Supdb is worth and what it costs, in the words the README opens
/// with: its reads beside each engine's in memory, and what its choice of a
/// layout is worth where the store is about as large as its memory limit, by
/// the shape of the rows' keys, which that worth depends on. Its last sentence
/// is what Supdb pays in: reads beside a writer where the rows say FASTER is
/// ahead there, and an error where they no longer say so of stored bytes or of
/// an open, or say otherwise of the bytes written, which its link holds until
/// a row does.
fn opening(rows: &[Row]) -> Result<String, String> {
    let cells = beside_rows(rows);
    let free = |line: &Line, e: usize| factor(&cells, line, Place::Free, COLUMNS[e].1);
    let (lmdb, rocks, faster) = (OF_LMDB, OF_ROCKSDB, OF_FASTER);
    let need = |line: &Line, e: usize| {
        free(line, e).ok_or(format!(
            "no row in memory holds {} beside {}",
            line.0.to_lowercase(),
            COLUMNS[e].0
        ))
    };
    let open = need(&OPEN, lmdb)?.mean;
    let stored = |e| bytes_per_byte(rows, e, ("load", "bytes_on_disk_per_byte"), LARGE);
    if open >= 1.0 || stored("Supdb") <= stored("LMDB") {
        return Err("the opening says Supdb pays in stored bytes and in reopen time".into());
    }
    let wrote = |e| bytes_per_byte(rows, e, ("load-shuffled", "device_bytes_per_byte"), LARGE);
    let least = ["LMDB", "RocksDB"]
        .into_iter()
        .filter_map(wrote)
        .reduce(f64::min);
    if wrote("Supdb").zip(least).is_some_and(|(own, b)| own <= b) {
        return Err("the opening says Supdb pays in bytes written under random writes".into());
    }
    let keyed = match agreed(rows, "their keys' shape", |r| r.keys)? {
        KeyShape::Numbered => "[numbered keys](bench/README.md#what-the-readme-counts)",
        KeyShape::Ids => "random ids",
        KeyShape::Long => "keys under one long prefix",
    };
    // Rows that offer the writer a rate have no cell of the reads beside one
    // that goes at its own (`cells::diagnostic`).
    let reads = match free(&READS_BESIDE, faster) {
        Some(f) => f,
        None => free(&READS_PACED, faster).ok_or("no reads beside a writer beside FASTER's")?,
    };
    let last = if reads.mean * AHEAD < 1.0 {
        ", in reopen time and in reads beside a writer"
    } else {
        " and in reopen time"
    };
    // Of every kind of rate measured beside FASTER, and not of the tables' lines
    // alone.
    let mut beside: Vec<String> = Vec::new();
    for at in [Place::Free, Place::Small] {
        let of = beside_faster(&cells, at)?;
        if of.is_empty() {
            continue;
        }
        let ahead = of.iter().filter(|(_, f)| f.mean * AHEAD < 1.0).count();
        let kinds = match beside.is_empty() {
            true => "kinds of work measured beside it ",
            false => "",
        };
        beside.push(format!(
            "{ahead} of the {} {kinds}{}",
            of.len(),
            place_in(rows, at)
        ));
    }
    // What the averages are over: the sizes and the threads of its reads.
    let of_reads = || {
        cells.iter().filter(|(r, c)| {
            place(r, c.size) == Place::Free
                && c.workload == POINT_READS.1[0]
                && cells::base(&c.quantity) == POINT_READS.2
        })
    };
    let sizes: BTreeSet<u64> = of_reads().map(|(_, c)| c.size).collect();
    let (least, most) = (
        sizes.first().ok_or("no point read is in memory")?,
        sizes.last().ok_or("no point read is in memory")?,
    );
    let threads = of_reads().filter_map(|(_, c)| crate::run::threads_of(&c.quantity));
    let threads = threads.max().unwrap_or(1);
    let large: Vec<_> = of_reads()
        .filter(|(_, c)| c.size >= LARGE)
        .cloned()
        .collect();
    let large = (*least < LARGE)
        .then(|| factor(&large, &POINT_READS, Place::Free, COLUMNS[faster].1))
        .flatten()
        .map_or(String::new(), |f| {
            format!(", {}x from {} keys", times(f.mean), keys(LARGE))
        });
    let plain = free(&POINT_READS, OF_PLAIN).map_or(String::new(), |f| {
        format!(
            " ({}x with its PlainTable, which has no scans)",
            times(f.mean)
        )
    });
    let layout = beside_twin(rows, "supdb-nozpages");
    let near = |line: &Line| {
        factor(&layout, line, Place::Near, &["supdb-nozpages"])
            .ok_or("no row under a memory limit holds the default without its second layout")
    };
    Ok(format!(
        "In memory, on average over {} keys and {}, it answers point reads at {}x LMDB's rate and \
         {}x RocksDB's{plain}, and scans at {}x LMDB's and {}x RocksDB's. With no log, and each \
         write seen by itself as FASTER's is, it answers point reads at {}x FASTER's rate{large}. \
         FASTER, which has no scans, is over {}% ahead of it on average in {} \
         ([which](bench/README.md#what-supdb-loses)). Once a store of {keyed} is \
         about as large as its memory limit, the layout it picks reads at {}x the rate of the one it \
         started with, and scans at {}x. It pays in stored bytes, in \
         [bytes written](docs/design.md#amplification) under random writes{last}.",
        span(keys(*least), keys(*most)),
        if threads == 1 {
            "one thread".to_string()
        } else {
            format!("1 to {threads} threads")
        },
        times(need(&POINT_READS, lmdb)?.mean),
        times(need(&POINT_READS, rocks)?.mean),
        times(need(&SCANS, lmdb)?.mean),
        times(need(&SCANS, rocks)?.mean),
        times(need(&POINT_READS, faster)?.mean),
        over(),
        listed(&beside),
        times(near(&POINT_READS)?.mean),
        times(near(&SCANS)?.mean)
    ))
}

/// Every kind of rate counted beside FASTER at a place, in `kind_of`'s words,
/// with Supdb's over FASTER's over its sizes and its threads; an error for a
/// workload with no words.
fn beside_faster(cells: &[(&Row, Cell)], at: Place) -> Result<Vec<(String, Factor)>, String> {
    let mut of: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for (_, c) in (cells.iter()).filter(|(r, c)| {
        engine_of(c) == Some("FASTER")
            && place(r, c.size) == at
            && cells::base(&c.quantity).ends_with("_per_s")
    }) {
        let (place, what) = kind_of(&c.workload, &c.quantity)?;
        let kind = match what {
            "rate" => place,
            // FASTER has no scans: what it does there is the burst.
            "update rate" if c.workload == "scan-lag" => "in bursts of updates".into(),
            // Beside a writer there are two rates, and anywhere else one.
            "read rate" if !c.workload.starts_with("beside") => place,
            what => format!("{place}, {what}"),
        };
        if let Some(f) = ratio(c) {
            of.entry(kind).or_default().push(f);
        }
    }
    Ok(of
        .into_iter()
        .filter_map(|(k, v)| Some((k, Factor::of(&v)?)))
        .collect())
}

/// The kinds of work FASTER is ahead in on average, by a cell's margin, a line
/// a place, the farthest behind first: what the README's opening counts.
/// Nothing where no row holds FASTER.
fn led_by_faster(rows: &[Row]) -> Result<Option<String>, String> {
    let cells = beside_rows(rows);
    let mut lines = String::new();
    for at in PLACES {
        let of = beside_faster(&cells, at)?;
        if of.is_empty() {
            continue;
        }
        let all = of.len();
        let mut led: Vec<(String, Factor)> = (of.into_iter())
            .filter(|(_, f)| f.mean * AHEAD < 1.0)
            .collect();
        led.sort_by(|a, b| a.1.mean.total_cmp(&b.1.mean));
        let kinds: Vec<String> = (led.iter())
            .map(|(k, f)| format!("{k}, {}", f.words(near_one)))
            .collect();
        let _ = write!(
            lines,
            "\n- {}, {} of {all}{}.",
            capital(&place_in(rows, at)),
            led.len(),
            match kinds.is_empty() {
                true => String::new(),
                false => format!(": {}", kinds.join("; ")),
            }
        );
    }
    Ok((!lines.is_empty()).then(|| {
        format!(
            "FASTER's rate is over {}% ahead of Supdb's, on average over sizes and threads, in these \
             kinds of the work measured beside it, each with Supdb's rate over FASTER's and the \
             range after it:\n{lines}",
            over()
        )
    }))
}

/// What the shape of a key changes: Supdb's shares over random ids, and
/// over numbered keys in the same cells of rows of the same commits, which
/// is what holds the engine still between the two. Commits none of `rows`,
/// the table's, is of are said to be others, and how many of the cells were
/// taken on two processors, whose difference is in the shares too.
///
/// The method's table, and the README's sentence: over the cells of one
/// processor alone, and none where those are not of every engine.
fn shapes(rows: &[Row], ids: &[Row], numbered: &[Row]) -> Result<(Option<String>, String), String> {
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
    let then: Vec<&Row> = ids.iter().chain(numbered).collect();
    let worth = layout_by_shape(numbered, ids);
    let leads = leads_by_shape(numbered, ids);
    type Key = (
        (String, Option<u64>),
        (String, String, u64),
        (String, String),
    );
    let at = |rows: &[Row]| -> Result<BTreeMap<Key, (String, Cell)>, String> {
        let mut at = BTreeMap::new();
        for r in rows {
            for c in cells::of_row(&r.class(), r, &[]).0 {
                // An arm that prices a setting is in no share, and so in no
                // count of the cells the shares are over.
                if c.standing.verdict == Verdict::Unpaired || engine_of(&c).is_none() {
                    continue;
                }
                let of = (r.sha.clone(), r.machine.mem_limit_bytes);
                let cell = (c.workload.clone(), c.quantity.clone(), c.size);
                let arms = (c.own.clone(), c.comparator.clone());
                if at
                    .insert((of, cell, arms), (r.machine.class(), c))
                    .is_some()
                {
                    return Err(format!(
                        "two rows of one shape of key hold one cell at {}, and one of them would \
                         be left out",
                        r.sha
                    ));
                }
            }
        }
        Ok(at)
    };
    let (mut ids, mut numbered) = (at(ids)?, at(numbered)?);
    ids.retain(|k, _| numbered.contains_key(k));
    numbered.retain(|k, _| ids.contains_key(k));
    if ids.is_empty() {
        return Err("the rows of ids and of numbered keys share no cell".into());
    }
    let both = ids.len();
    let apart: BTreeSet<Key> = (ids.iter())
        .filter(|(k, c)| numbered[*k].0 != c.0)
        .map(|(k, _)| k.clone())
        .collect();
    let by = |of: &BTreeMap<Key, (String, Cell)>, one: bool| {
        let of = of.iter().filter(|(k, _)| !one || !apart.contains(*k));
        counts(&of.map(|(_, c)| c.1.clone()).collect::<Vec<_>>())
    };
    let alike = by(&ids, true);
    let short = ENGINES.iter().all(|(e, _)| alike.contains_key(e)).then(|| {
        format!(
            "Over random ids Supdb wins {}, where numbered keys on the same processor, at the same \
             commits, give {}.",
            listed(&shares_of(&alike)),
            listed(&shares_of(&by(&numbered, true)))
        )
    });
    let (ids, numbered) = (by(&ids, false), by(&numbered, false));
    let mut table = format!(
        "What the keys' shape changes is counted over the {} cells that rows of both kinds hold at \
         the same commits{}.{} Supdb wins:\n\n| Keys |",
        count(both),
        if commits(rows).is_disjoint(&measured) {
            ", which are not the commits of the rows above"
        } else {
            ""
        },
        if apart.is_empty() {
            String::new()
        } else {
            format!(
                " For {} of them the two rows were taken on different processors, which is in the \
                 difference too.",
                count(apart.len())
            )
        }
    );
    let held: Vec<&str> = ENGINES
        .iter()
        .map(|(e, _)| *e)
        .filter(|e| ids.contains_key(e))
        .collect();
    let _ = write!(
        table,
        " {} |\n|---|{}",
        held.join(" | "),
        "---|".repeat(held.len())
    );
    for (words, by) in [("Numbered", &numbered), ("Random ids", &ids)] {
        let _ = write!(table, "\n| {words} |");
        for e in &held {
            let won = by[e].get(&Verdict::Won).copied().unwrap_or(0);
            let _ = write!(table, " {}% |", percent(won, by[e].values().sum()));
        }
    }
    if let Some(worth) = worth {
        let _ = write!(table, "\n\n{worth}");
    }
    if let Some((_, leads)) = leads {
        let _ = write!(table, "\n\n{leads}");
    }
    if ids.contains_key("RocksDB") {
        if let Some(how) = opened_then(rows, &then)? {
            let _ = write!(table, "\n\n{how}");
        }
    }
    Ok((short, table))
}

/// What the second layout is worth over each shape of key where the store is
/// about as large as its memory limit: the default's rate over its own
/// without it, two arms of one row, so of one machine. None where a shape's
/// rows do not hold both.
fn layout_by_shape(numbered: &[Row], ids: &[Row]) -> Option<String> {
    let arm = "supdb-nozpages";
    let mut s = String::from(
        "Where the store is about as large as its memory limit, the second layout is worth, as \
         Supdb's rate over its own without it in the same rows:\n\n\
         | Keys | Point reads | Scans |\n|---|---|---|",
    );
    for (words, rows) in [("Numbered", numbered), ("Random ids", ids)] {
        let cells = beside_twin(rows, arm);
        let near = |line: &Line| {
            let f = factor(&cells, line, Place::Near, &[arm])?;
            Some(f.words(near_one))
        };
        let _ = write!(
            s,
            "\n| {words} | {} | {} |",
            near(&POINT_READS)?,
            near(&SCANS)?
        );
    }
    Some(s)
}

/// Supdb's lead in its reads over each engine, a shape of key at a time, where
/// the store is about as large as its memory limit: the README's sentence of
/// the one over the other, and the method's table. None where the rows of a
/// shape hold no such cell.
fn leads_by_shape(numbered: &[Row], ids: &[Row]) -> Option<(String, String)> {
    let lines = [POINT_READS, SCANS, MIX_C, MIX_E];
    let columns = [COLUMNS[OF_LMDB], COLUMNS[OF_ROCKSDB], COLUMNS[OF_FASTER]];
    let (dense, hashed) = (beside_rows(numbered), beside_rows(ids));
    let (mut over, mut led) = (Vec::new(), Vec::new());
    let mut table = format!(
        "There Supdb's rate over the competitor's is, over numbered keys and over random ids:\n\n\
         | | {} |\n|---|{}",
        columns.map(|c| c.0).join(" | "),
        "---|".repeat(columns.len())
    );
    for line in &lines {
        let of: Vec<_> = (columns.iter())
            .map(|(_, arms)| {
                let at = |cells: &[(&Row, Cell)]| factor(cells, line, Place::Near, arms);
                Some((at(&dense)?, at(&hashed)?))
            })
            .collect();
        if of.iter().all(Option::is_none) {
            continue;
        }
        let _ = write!(table, "\n| {} |", line.0);
        for ((e, _), pair) in columns.iter().zip(of) {
            let _ = match pair {
                Some((dense, hashed)) => {
                    over.push(hashed.mean / dense.mean);
                    if hashed.mean * AHEAD < 1.0 {
                        led.push(format!(
                            "{e} leads {}, Supdb at {} of its rate over ids and {} over numbered \
                             keys",
                            in_words(line.0),
                            hashed.words(times),
                            dense.words(times)
                        ));
                    }
                    write!(
                        table,
                        " {} and {} |",
                        dense.words(times),
                        hashed.words(times)
                    )
                }
                None => write!(table, " - |"),
            };
        }
    }
    let share = Factor::of(&over)?;
    let short = format!(
        "Over random ids, in rows of the same commits near the memory limit, its factors in point \
         reads, scans and mixes C and E were {}x those over numbered keys on average, {} to {} \
         ([each](bench/README.md#what-the-readme-counts)).{}",
        times(share.mean),
        times(share.least),
        times(share.most),
        match led.is_empty() {
            true => String::new(),
            false => format!(" There {}.", led.join("; ")),
        }
    );
    Some((short, table))
}

/// How the RocksDB of the rows the keys' shapes were measured by, `then`, was
/// opened, where that is not how the counted rows' was: by what they record,
/// and for the two commits whose rows record nothing by those commits' code.
/// An error for a row of another commit that says nothing; a row that holds
/// no tuned RocksDB has nothing to say.
fn opened_then(rows: &[Row], then: &[&Row]) -> Result<Option<String>, String> {
    let then: Vec<&Row> = then.iter().copied().filter(|r| holds_tuned(r)).collect();
    if then.is_empty() {
        return Ok(None);
    }
    let alike =
        "RocksDB was opened alike for both kinds of row, and not as in the rows above: with ";
    let silent = |r: &&&Row| audited_of_rocksdb(r, "write_buffer_bytes").next().is_none();
    let Some(r) = then.iter().find(silent) else {
        let of: Vec<Row> = then.iter().map(|r| (*r).clone()).collect();
        let theirs = write_buffers(&of)?;
        return Ok((theirs != write_buffers(rows)?).then(|| format!("{alike}{theirs}.")));
    };
    if !then
        .iter()
        .all(|r| ["5488cd3", "acf1c2a"].iter().any(|c| r.sha.starts_with(c)))
    {
        return Err(format!(
            "{} does not say how RocksDB was opened, nor does this",
            r.file_name()
        ));
    }
    Ok(Some(format!(
        "{alike}four write buffers of 128 MiB, which nothing flushed after a load, so in a small \
         store its reads were of memory and its open after a crash replayed the whole load."
    )))
}

/// Whether a row holds a tuned RocksDB, under any of its names.
fn holds_tuned(r: &Row) -> bool {
    let mut of = r.measurements.iter();
    of.any(|m| m.arm.starts_with("rocksdb-tuned"))
}

/// What `supdb-cache256` holds its block cache to, which is also what a
/// RocksDB in memory had in every row from before a row recorded it.
const BOUND: &str = "256 MB";

/// What an arm's settings were, by the audit its row records.
fn audited<'a>(r: &'a Row, arm: &'a str, quantity: &'a str) -> impl Iterator<Item = f64> + 'a {
    r.measurements
        .iter()
        .filter(move |m| m.arm == arm && m.quantity == quantity)
        .flat_map(|m| m.samples.iter().copied())
}

/// What the settings of the arms that stand for RocksDB were, by the audit the
/// row records: a row of one guarantee alone records one arm's.
fn audited_of_rocksdb<'a>(r: &'a Row, quantity: &'a str) -> impl Iterator<Item = f64> + 'a {
    let arms = cells::rocksdb_in(r).map(|(stands, _)| stands);
    arms.into_iter().flat_map(move |a| audited(r, a, quantity))
}

/// The size of the tuned RocksDB's block cache in memory, in words. An error
/// where the rows have two, which one sentence cannot say.
fn cache_in_memory(rows: &[Row]) -> Result<String, String> {
    let words: BTreeSet<String> = rows
        .iter()
        .filter(|r| r.machine.mem_limit_bytes.is_none() && holds_tuned(r))
        .flat_map(|r| {
            let mut of: Vec<f64> = audited_of_rocksdb(r, "block_cache_bytes").collect();
            if of.is_empty() {
                of.push(f64::from(256 << 20));
            }
            let third = r.machine.mem_total_kb as f64 * 1024.0 / 3.0;
            of.into_iter().map(move |b| {
                if (b / third - 1.0).abs() < 0.05 {
                    "a third of the machine's memory".to_string()
                } else {
                    format!("{:.0} MB", b / f64::from(1 << 20))
                }
            })
        })
        .collect();
    let mut words = words.into_iter();
    match (words.next(), words.next()) {
        (Some(one), None) => Ok(one),
        _ => Err("the rows' RocksDB has two sizes of block cache in memory".into()),
    }
}

/// The write buffers the counted RocksDB was opened with, in words: by what
/// the rows record and not by the arm's name, which has stood for more than
/// one configuration. An error where a row records none, and where the rows
/// hold two configurations, which would be counted as one RocksDB. An arm that
/// prices a setting is in no count, and its buffers are not asked.
fn write_buffers(rows: &[Row]) -> Result<String, String> {
    let shipped = f64::from(64 << 20);
    let mut all = Vec::new();
    for r in rows {
        let arms: BTreeSet<&str> = r
            .measurements
            .iter()
            .map(|m| m.arm.as_str())
            .filter(|a| a.starts_with("rocksdb-tuned") && engine_in(r, a).is_some())
            .collect();
        for arm in arms {
            let before = all.len();
            all.extend(audited(r, arm, "write_buffer_bytes"));
            if all.len() == before {
                return Err(format!(
                    "{} does not say what write buffers {arm} had",
                    r.file_name()
                ));
            }
        }
    }
    let own = all.iter().filter(|b| **b == shipped).count();
    if all.is_empty() {
        Err("no row holds a tuned RocksDB".into())
    } else if own == all.len() {
        Ok("the write buffers it ships with, 64 MiB".into())
    } else if own == 0 {
        let of = |pick: fn(f64, f64) -> f64| all.iter().copied().reduce(pick).unwrap_or(0.0) / 1e6;
        Ok(format!(
            "write buffers of {} to {} MB, sized to the store",
            figure(of(f64::min)),
            figure(of(f64::max))
        ))
    } else {
        Err("the rows' RocksDB has two kinds of write buffers".into())
    }
}

/// How many cells under a limit Supdb wins from an arm, and of how many.
fn won_under_a_limit(rows: &[Row], comparator: &str) -> (usize, usize) {
    let of: Vec<Cell> = rows
        .iter()
        .filter(|r| r.machine.mem_limit_bytes.is_some())
        .flat_map(|r| cells::of_row(&r.class(), r, &[]).0)
        .filter(|c| c.comparator == comparator && c.standing.verdict != Verdict::Unpaired)
        .collect();
    let won = |c: &&Cell| c.standing.verdict == Verdict::Won;
    (of.iter().filter(won).count(), of.len())
}

/// Which of RocksDB's cells are against it uncompressed under a limit, a
/// shape few would run, and how those against it compressed read; nothing
/// where no row holds both.
fn uncompressed(rows: &[Row]) -> String {
    let (won, of) = won_under_a_limit(rows, "rocksdb-tuned");
    let (won_lz4, of_lz4) = won_under_a_limit(rows, "rocksdb-tuned-lz4");
    if of == 0 || of_lz4 == 0 {
        return String::new();
    }
    format!(
        "\n\nUnder a memory limit {} of RocksDB's cells are against it uncompressed, where Supdb \
         wins {}; of its {} against RocksDB with LZ4 it wins {}.",
        count(of),
        count(won),
        count(of_lz4),
        count(won_lz4)
    )
}

/// How many cells more would be lost if the best of the RocksDBs a row in
/// memory ran stood in each: those the arm that stands does not win from Supdb
/// and another with the same durability does, by what they are of. Nothing
/// where no row ran a second.
fn better_of_two(rows: &[Row]) -> String {
    let mut both = 0;
    let mut more: BTreeMap<&str, usize> = BTreeMap::new();
    let mut ran: BTreeSet<&str> = BTreeSet::new();
    for r in rows.iter().filter(|r| r.machine.mem_limit_bytes.is_none()) {
        let of = cells::of_row(&r.class(), r, &[]).0;
        for (stands, _) in cells::rocksdb_in(r) {
            for c in of.iter().filter(|c| c.comparator == stands) {
                let others: Vec<&Cell> = (of.iter())
                    .filter(|o| {
                        made_by(&o.comparator) == Some("RocksDB")
                            && o.comparator != stands
                            && (&o.workload, &o.quantity, &o.own, o.size, o.guarantee)
                                == (&c.workload, &c.quantity, &c.own, c.size, c.guarantee)
                    })
                    .collect();
                if others.is_empty() {
                    continue;
                }
                both += 1;
                ran.extend(others.iter().filter_map(|o| configured_as(&o.comparator)));
                let lost = |v: Verdict| v == Verdict::Lost;
                if !lost(c.standing.verdict) && others.iter().any(|o| lost(o.standing.verdict)) {
                    *more.entry(sort_of(c)).or_default() += 1;
                }
            }
        }
    }
    if both == 0 {
        return String::new();
    }
    let all: usize = more.values().sum();
    let mut more: Vec<(&str, usize)> = more.into_iter().collect();
    more.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let more: Vec<String> = more.iter().map(|(k, n)| format!("{n} {k}")).collect();
    let ran: Vec<String> = ran.into_iter().map(String::from).collect();
    format!(
        " In memory the RocksDB counted keeps its last writes in its memory tables after a load. It \
         also runs {} ([each](bench/README.md#what-the-readme-counts)). Were the best of them to \
         stand in each of the {} cells that hold several, {} more would be lost{}.",
        listed(&ran),
        count(both),
        count(all),
        match more.is_empty() {
            true => String::new(),
            false => format!(": {}", listed(&more)),
        }
    )
}

/// A RocksDB that is in no count, by what sets it apart from the one that
/// keeps its last writes in memory; none for one with no words.
fn configured_as(arm: &str) -> Option<&'static str> {
    let arm = arm.replace("-nosync", "");
    Some(match arm.as_str() {
        "rocksdb-tuned" => "flushed after a load",
        "rocksdb-tuned-smallbuffers" => "with write buffers sized to the store",
        "rocksdb-plain" => "with its PlainTable",
        "rocksdb-tuned-memtable" => "with its last writes kept in memory",
        _ => return None,
    })
}

/// What a cell is of, in a word or two: what a count of cells is broken by.
fn sort_of(c: &Cell) -> &'static str {
    match c.workload.as_str() {
        "load" | "load-shuffled" | "load-put" => "in loads",
        "recover" | "recover-shuffled" => "in opens after a crash",
        "scan-lag" | "lag-burst" => "in bursts of updates and the scans after them",
        "snapshot-hold" => "under a held snapshot",
        w if w.starts_with("ycsb1-") => "in YCSB's workloads",
        w if w.starts_with("mix100") => "in mixes",
        w if w.starts_with("beside") => "beside a writer",
        _ => "in reads and scans",
    }
}

/// What the comparators' memory and compression change: Supdb's rates and
/// latencies against RocksDB in memory with and without a bound on its own
/// block cache, and its cells under a limit against RocksDB uncompressed and
/// compressed.
fn settings(rows: &[Row]) -> Result<(String, String), String> {
    let bounded = "supdb-cache256";
    // Whether each cell is won, by the row and the cell it is.
    let verdicts = |own: &str| -> BTreeMap<_, bool> {
        rows.iter()
            .enumerate()
            .filter(|(_, r)| r.machine.mem_limit_bytes.is_none())
            .flat_map(|(i, r)| {
                cells::between(&r.class(), r, own, &[cells::rocksdb_in(r)[0].0])
                    .into_iter()
                    .map(move |c| (i, c))
            })
            .filter(|(_, c)| cells::is_time(&c.quantity) && c.standing.verdict != Verdict::Unpaired)
            .map(|(i, c)| {
                let won = c.standing.verdict == Verdict::Won;
                ((i, c.guarantee, c.workload, c.quantity, c.size), won)
            })
            .collect()
    };
    // Of the cells both arms have a verdict of: a tail of a rep of too few
    // commits, or a rate neither side held, leaves one of them without.
    let free_all = verdicts(OWN[0]);
    let both: Vec<(bool, bool)> = verdicts(bounded)
        .into_iter()
        .filter_map(|(k, held)| Some((held, *free_all.get(&k)?)))
        .collect();
    let n = both.len();
    if n == 0 {
        return Err("no cell of a bounded cache's and of the default's".into());
    }
    let held = both.iter().filter(|(held, _)| *held).count();
    let free_won = both.iter().filter(|(_, free)| *free).count();
    let limited = |comparator: &str| {
        let (won, of) = won_under_a_limit(rows, comparator);
        format!("{} of {}", count(won), count(of))
    };
    let cache = cache_in_memory(rows)?;
    let buffers = write_buffers(rows)?;
    let free = rows.iter().filter(|r| r.machine.mem_limit_bytes.is_none());
    let eighth = free.map(|r| r.machine.mem_total_kb * 1024 / 8).min();
    let eighth = eighth.ok_or("no row is in memory")? as f64 / 1e9;
    let largest = bytes_of_largest(rows);
    let short = format!(
        "Supdb reads through the kernel's page cache, as LMDB does. Its \
         [block cache](docs/glossary.md) holds merged results of scans and no disk blocks, starts at \
         an eighth of the machine's memory, about {eighth:.0} GB here{}, and grows into what the \
         store's files leave free. RocksDB reads through its block cache, {cache} in the rows in \
         memory, and has {buffers}.{}",
        if largest / 1e9 < eighth {
            " and more than any of the stores in memory"
        } else {
            ""
        },
        better_of_two(rows)
    );
    let whole = format!(
        "With Supdb's block cache held to {BOUND}, {}it wins {held} of {n} durable rates and \
         latencies against RocksDB in memory, and {free_won} of them as it opens. Under a memory \
         limit it wins {} cells against RocksDB uncompressed (its default, Snappy, is not linked \
         here), and {} against RocksDB with LZ4 at every level.",
        if cache == BOUND {
            "as RocksDB's is, "
        } else {
            ""
        },
        limited("rocksdb-tuned"),
        limited("rocksdb-tuned-lz4")
    );
    Ok((short, whole))
}

/// The most bytes the default's files take after a load, over the rows in
/// memory.
fn bytes_of_largest(rows: &[Row]) -> f64 {
    rows.iter()
        .filter(|r| r.machine.mem_limit_bytes.is_none())
        .flat_map(|r| {
            let record = record_of(r) as f64;
            medians(r, "load", "bytes_on_disk_per_byte")
                .filter(|(a, ..)| *a == OWN[0])
                .map(move |(_, _, size, v)| v * record * size as f64)
        })
        .fold(0.0, f64::max)
}

/// From when a row's stored bytes leave out what an engine allocated ahead of
/// its writes (`engines::held_bytes`), and from when every store is read
/// through before FASTER's bursts (`Row::utc`).
const HELD_BYTES_FROM: &str = "20261224T045044Z";
const READ_THROUGH_FROM: &str = "20261224T045044Z";

/// How many of the cells counted won, mixed or level of RocksDB's stored
/// bytes are lost once the 4 MiB it allocates for its manifest are taken off
/// them, in the rows that counted them.
fn by_what_it_allocated(rows: &[Row]) -> usize {
    let stored = "bytes_on_disk_per_byte";
    let lost = |c: &Cell| c.standing.verdict == Verdict::Lost;
    rows.iter()
        .filter(|r| *r.utc < *HELD_BYTES_FROM)
        .map(|r| {
            let mut less = r.clone();
            let record = (r.keys.key_len() + r.value_size) as f64;
            for m in &mut less.measurements {
                let Some(size) = m.size.filter(|_| m.quantity == stored) else {
                    continue;
                };
                if made_by(&m.arm) == Some("RocksDB") {
                    let ahead = f64::from(4 << 20) / (size as f64 * record);
                    m.samples.iter_mut().for_each(|v| *v -= ahead);
                }
            }
            let less = cells_of(std::slice::from_ref(&less));
            let of = cells_of(std::slice::from_ref(r));
            let turns = |c: &&Cell| {
                let same = |l: &&Cell| {
                    (&l.workload, &l.quantity, l.size) == (&c.workload, &c.quantity, c.size)
                        && (l.guarantee, &l.own, &l.comparator)
                            == (c.guarantee, &c.own, &c.comparator)
                };
                c.quantity == stored && !lost(c) && less.iter().find(same).is_some_and(lost)
            };
            let turned = counted(&of).map(|(_, c)| c).filter(turns).count();
            turned
        })
        .sum()
}

/// Whether a row in memory is of the RocksDB that flushes after its loads,
/// from before the one that does not stood for it.
fn flushes_in_memory(r: &Row) -> bool {
    let (stands, _) = cells::rocksdb_in(r)[0];
    r.machine.mem_limit_bytes.is_none()
        && stands == "rocksdb-tuned"
        && r.measurements.iter().any(|m| m.arm == stands)
}

/// Whether a row under a limit is of a RocksDB that keeps no retired log to
/// write over: one that stands for it, of either compression, was opened
/// without, or the row does not say how it was.
fn new_logs_under_a_limit(r: &Row) -> bool {
    let keeps = |arm: &str| {
        let mut of = r.opened.iter().filter(|(a, _)| a == arm);
        of.any(|(_, how)| how.split("; ").any(|s| s == "recycle_log_file_num=1"))
    };
    r.machine.mem_limit_bytes.is_some()
        && (r
            .measurements
            .iter()
            .filter(|m| m.guarantee == Guarantee::Durable))
        .any(|m| engine_in(r, &m.arm) == Some("RocksDB") && !keeps(&m.arm))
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
        let counts = |r: &Row| engine_in(r, arm).is_some();
        if !rows.iter().any(counts) || ran.contains(arm) {
            continue;
        }
        out.push(match arm {
            "rocksdb-plain" => "RocksDB's PlainTable".to_string(),
            "lmdb-nosync-writemap" => {
                "LMDB's writable map where commits are not synced".to_string()
            }
            a => {
                let lacks = rows.iter().filter(|r| counts(r));
                if let Some(why) = lacks.flat_map(cells::rocksdb_missing).map(|w| w.1).next() {
                    return Err(why);
                }
                return Err(format!("the README has no words for the comparator {a}"));
            }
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
    let mut said = Vec::new();
    if !out.is_empty() {
        said.push(format!(
            "{held}The suite also runs {}, which these rows are too old to hold.",
            listed(&out)
        ));
    }
    if !held.is_empty() {
        said.push(
            "Nor do they hold the HyperClockCache, the `bytes_per_sync` and the recycled log it \
             now opens RocksDB with. Today's settings read faster on several threads and load in \
             random order slower ([each](ARMS.md#rocksdbs-settings))."
                .into(),
        );
    }
    let clocked = |m: &Measurement| m.workload == "read" && m.quantity == "reads_per_s";
    if rows.iter().any(|r| r.measurements.iter().any(clocked)) {
        said.push(
            "The time of a point read on one thread holds two reads of the clock in these rows, \
             for every engine, which brings their rates closer together than they are. The suite \
             now times each read in a pass of its own ([how](DESIGN.md#workloads))."
                .into(),
        );
    }
    // Which RocksDB the rows in memory have, where it is the older one.
    if rows.iter().any(flushes_in_memory) {
        said.push(
            "RocksDB in the rows in memory here writes its memory tables to files at the end of a \
             load. One that keeps them, as nothing asks it to flush, loads and reads small stores faster, \
             and is what the suite now counts there ([each](EVIDENCE.md#rocksdbs-settings-paired))."
                .into(),
        );
    }
    if rows.iter().any(new_logs_under_a_limit) {
        said.push(
            "RocksDB in the rows under a memory limit here writes each log to a new file. Over a \
             retired one, which the suite now has it keep there too, it loads faster, most in \
             order ([how much](EVIDENCE.md#recycled-logs-under-a-memory-limit))."
                .into(),
        );
    }
    let ahead = by_what_it_allocated(rows);
    if ahead > 0 {
        said.push(format!(
            "RocksDB allocates 4 MiB for its manifest and gives them back when it closes, and \
             these rows counted them in its stored bytes: without them {} more of those cells \
             would be lost.",
            count(ahead)
        ));
    }
    // FASTER's memory is on small pages in a row that does not say otherwise.
    let faster = "faster";
    let holds = |r: &&Row| r.measurements.iter().any(|m| m.arm == faster);
    let huge = |r: &&Row| (r.opened.iter()).any(|(a, how)| a == faster && how.contains("2 MiB"));
    let of: Vec<&Row> = rows.iter().filter(holds).collect();
    let small = of.iter().filter(|r| !huge(r)).count();
    if small > 0 {
        if small < of.len() {
            return Err("the rows' FASTER is on pages of two sizes".into());
        }
        said.push(
            "FASTER in these rows had its memory on pages of 4 KiB; on the pages of 2 MiB the \
             suite now gives it, it reads faster \
             ([how much](ARMS.md#supdb-under-fasters-guarantee))."
                .into(),
        );
    }
    let bursts = |r: &&&Row| {
        *r.utc < *READ_THROUGH_FROM && (r.measurements.iter()).any(|m| m.workload == "scan-lag")
    };
    if of.iter().any(|r| bursts(&r)) {
        said.push(
            "Its bursts of updates came with no read of the store first, which the suite now \
             makes and which speeds FASTER's and not Supdb's \
             ([how much](EVIDENCE.md#the-store-read-through-before-the-mixes-and-the-bursts)), \
             and its keys were hashed in twice the steps, which reads slower \
             ([how much](ARMS.md#faster))."
                .into(),
        );
    }
    Ok((!said.is_empty()).then(|| said.join(" ")))
}

/// What the rows leave out that a reader would ask for: the workloads one
/// comparator alone runs, how that one is driven, the held-out workload, by
/// the counts of `held_out`, the row that holds it, where one is named, and
/// the reads beside a writer at its own speed; none where they leave out none
/// of it.
fn gaps(rows: &[Row], held_out: Option<&Row>) -> Result<Option<String>, String> {
    let arms = |of: &dyn Fn(&str) -> bool| -> BTreeSet<&str> {
        rows.iter()
            .flat_map(|r| r.measurements.iter().map(move |m| (r, m)))
            .filter(|(_, m)| of(&m.workload))
            .filter(|(_, m)| cells::COMPARATORS.contains(&m.arm.as_str()))
            .filter_map(|(r, m)| engine_in(r, &m.arm))
            .collect()
    };
    let mut out: Vec<String> = Vec::new();
    if arms(&|w| w.starts_with("threads-")) == BTreeSet::from(["FASTER"]) {
        out.push("Several threads that write one store are measured against FASTER alone.".into());
    }
    if arms(&|_| true).contains("FASTER") {
        out.push(ONE_AT_A_TIME.into());
    }
    if arms(&|w| w.starts_with("heldout")).is_empty() {
        const WHAT: &str = "The suite has a held-out workload, of random ids with one to sixteen \
                            values a key, which no default was chosen on";
        out.push(match held_out {
            None => format!("{WHAT}, and no row here holds it."),
            Some(r) => format!("{WHAT}. {}", of_the_held_out(r)?),
        });
    }
    let paced = |of: fn(&str) -> bool| !arms(&|w| of(w)).is_empty();
    match (
        paced(crate::run::is_beside_unpaced),
        paced(crate::run::is_beside_paced),
    ) {
        (true, false) => out.push(
            "Beside a writer, these rows let each engine write as fast as it can, so those cells \
             compare engines that made different numbers of updates; the suite now offers every \
             engine the same rates of updates, and no row here holds them."
                .into(),
        ),
        (true, true) => {
            let (lost, of) = beside_unpaced(rows);
            if of > 0 {
                out.push(format!(
                    "The times of a reader beside a writer that goes at its own speed are recorded and \
                     in no count, since each engine made a different number of updates: counted, \
                     they would be {} cells more, {} of them lost.",
                    count(of),
                    count(lost)
                ));
            }
        }
        _ => {}
    }
    Ok((!out.is_empty()).then(|| {
        out.push("What else no row holds is in the [roadmap](../ROADMAP.md#evidence).".into());
        out.join(" ")
    }))
}

/// The held-out workload's cells in the row that holds it, in no other count.
fn of_the_held_out(r: &Row) -> Result<String, String> {
    let cells = cells::of_row(&r.class(), r, &[]).0;
    let of: Vec<&Cell> = counted(&cells)
        .map(|(_, c)| c)
        .filter(|c| c.workload.starts_with("heldout"))
        .collect();
    let sizes: BTreeSet<u64> = of.iter().map(|c| c.size).collect();
    let (lo, hi) = (sizes.first().zip(sizes.last()))
        .ok_or(format!("{} holds no held-out workload", r.file_name()))?;
    let each: Vec<String> = (VERDICTS.iter())
        .filter_map(|v| {
            let n = of.iter().filter(|c| c.standing.verdict == *v).count();
            (n > 0).then(|| format!("{n} {}", v.word()))
        })
        .collect();
    Ok(format!(
        "It is in no count here. Of its {} cells at {} keys, in a row of its own, {}.",
        count(of.len()),
        span(keys(*lo), keys(*hi)),
        listed(&each)
    ))
}

/// The times of a reader beside a writer that goes at its own speed, and of
/// that writer's commits, which are no cells in a row that offers rates
/// (`cells::diagnostic`): how many Supdb would lose of them, and how many they
/// are. A row less its passes at a rate is one that counts them.
fn beside_unpaced(rows: &[Row]) -> (usize, usize) {
    let mut of = (0, 0);
    for r in rows.iter().filter(|r| cells::is_paced(r)) {
        let mut less = r.clone();
        (less.measurements).retain(|m| !crate::run::is_beside_paced(&m.workload));
        for (_, c) in counted(&cells::of_row(&r.class(), &less, &[]).0) {
            if cells::diagnostic(true, &c.workload, &c.quantity) {
                of.0 += usize::from(c.standing.verdict == Verdict::Lost);
                of.1 += 1;
            }
        }
    }
    of
}

/// The default's cells against one arm of its own with a choice taken away,
/// each beside its row.
fn beside_twin<'a>(rows: &'a [Row], arm: &str) -> Vec<(&'a Row, Cell)> {
    rows.iter()
        .flat_map(|r| {
            let of = cells::between(&r.class(), r, OWN[0], &[arm]);
            of.into_iter().map(move |c| (r, c))
        })
        .collect()
}

/// The mixes that draw their keys as YCSB does, as one line.
const MIXES: Line = (
    "Mixes A to F",
    &[
        "mix100s-A",
        "mix100s-B",
        "mix100s-C",
        "mix100s-D",
        "mix100s-E",
        "mix100s-F",
    ],
    "ops_per_s",
);

/// What a choice is worth, a line each: what is taken away, the arm without
/// it, and the workloads that say so, those it costs in as well as those it
/// pays in.
const CHOICES: [(&str, &str, &[Line]); 2] = [
    (
        "The second layout",
        "supdb-nozpages",
        &[
            POINT_READS,
            SCANS,
            MIXES,
            READS_BESIDE,
            UPDATES_BESIDE,
            READS_PACED,
            ORDERED,
            SHUFFLED,
        ],
    ),
    (
        "The cache of merged scans",
        "supdb-nocache",
        &[
            (
                "Scans after a burst of updates",
                &["scan-lag"],
                "entries_per_s",
            ),
            ("Updates in the burst", &["scan-lag"], "updates_per_s"),
            MIXES,
            READS_BESIDE,
            UPDATES_BESIDE,
            READS_PACED,
        ],
    ),
];

/// What the default's choices are worth: its rate over its own with each
/// taken away, by where the store stands to its memory, and its regret
/// against the best fixed layout of each cell (`cells::best_fixed`).
fn selection(rows: &[Row]) -> Result<String, String> {
    let places: Vec<(Place, String)> = [Place::Free, Place::Small, Place::Near, Place::Past]
        .into_iter()
        .filter_map(|p| Some((p, place_words(rows, p)?)))
        .collect();
    let names: Vec<&str> = places.iter().map(|p| p.1.as_str()).collect();
    let mut s = format!(
        "What a choice is worth is Supdb's rate over its own with the choice taken away, the \
         geometric mean over sizes, limits and threads, with the range after it:\n\n\
         | Taken away | Rate | {} |\n|---|---|{}",
        names.join(" | "),
        "---|".repeat(names.len())
    );
    let mut left = String::new();
    for (what, arm, lines) in CHOICES {
        let cells = beside_twin(rows, arm);
        if cells.is_empty() {
            return Err(format!("the rows hold no {arm}"));
        }
        left.push_str(&left_by_rate(
            cells.iter(),
            lines,
            if arm == "supdb-nozpages" {
                "the arm without the second layout"
            } else {
                "the arm without the cache"
            },
        ));
        let mut what = what;
        for line in lines {
            let of: Vec<_> = places
                .iter()
                .map(|(at, _)| figured(rows, &cells, line, *at, &[arm], near_one))
                .collect();
            if of.iter().all(Option::is_none) {
                continue;
            }
            let _ = write!(s, "\n| {what} | {} |", line.0);
            what = "";
            for f in of {
                let _ = write!(s, " {} |", f.unwrap_or("not run".into()));
            }
        }
    }
    let mut regrets = Vec::new();
    for (at, words) in &places {
        let best: Vec<Cell> = rows
            .iter()
            .flat_map(|r| {
                let mut of = cells::best_fixed(&r.class(), r);
                of.retain(|c| place(r, c.size) == *at);
                of
            })
            .collect();
        if let Some(r) = cells::regret(&best) {
            regrets.push(format!(
                "\n| {words} | {} | {}x | {}x |",
                count(r.cells),
                near_one(r.median),
                near_one(r.p90)
            ));
        }
    }
    if regrets.is_empty() {
        return Err("the rows hold no arm that fixes a layout".into());
    }
    let _ = write!(
        s,
        "\n\nThe mixes are those that draw their keys as YCSB does. In memory no second layout is \
         built, and a store given one there reads slower \
         ([measured](docs/measurements.md#the-hot-partitions-served-raw)).{left} The table below is the time \
         the default takes over that of the best of the arms that hold a layout or the cache \
         fixed, picked for each cell on the other rounds than the one compared. No arm holds the \
         second layout from the start ([open](ROADMAP.md#evidence)).\n\n\
         | | Cells | Median | 90th percentile |\n|---|---|---|---|{}",
        regrets.concat()
    );
    Ok(s)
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
    let day = day(row)?;
    Ok(format!(
        "On the suite of {day} at {} keys, [the first version](bench/ARMS.md#the-first-version) can \
         run {} of the {} cells. Of those {}, it wins {}% and the engine of that day {}%.",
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
    /// Of commits measured on several machines each, which say how far a
    /// cell moves between two.
    pub band: Vec<Row>,
    /// Of the held-out workload, where one is named.
    pub held_out: Option<Row>,
}

/// Every passage the rows give, in each page's order.
pub fn said(rows: &[Row], of: &Beside) -> Result<Vec<Said>, String> {
    let cells = cells_of(rows);
    let band = Band::of(&of.band)?;
    let (limited_short, limited_whole) = limited(rows)?;
    let (keys_short, keys_whole) = shapes(rows, &of.ids, &of.numbered)?;
    let (cache_short, cache_whole) = settings(rows)?;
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
        one("what it is worth", opening(rows)?),
        one("its rate over each competitor's", factors(rows)?),
        one("the table of cells", table(&cells) + &uncompressed(rows)),
        one("what a cell rests on", brief(rows, &cells)?),
        one(
            "what it loses",
            loses(&cells)?
                + &allocated(rows)
                + &whole_pages(rows)
                + &written_of(rows)
                + &kept_in_memory(rows),
        ),
        one("the caches beside each other", cache_short),
        one("what a choice is worth", selection(rows)?),
        one("the first version's share", first_sentence(&of.first)?),
        method("what was measured on", setup(rows)?),
        method("what a cell is", rule(rows, &cells)),
        method("what chance decides", chance(rows)?),
        method("which Supdb the cells are of", configured(&cells)?),
        method("the keys' shapes beside each other", keys_whole),
        method("what cache and compression change", cache_whole),
    ];
    if let Some((text, _)) = leads_by_shape(&of.numbered, &of.ids) {
        said.insert(2, one("its rate over random ids", text));
    }
    if let Some(text) = keys_short {
        said.push(one("what the keys' shape changes", text));
    }
    if let Some(text) = rocksdbs(rows) {
        said.push(method("RocksDB as each row opened it", text));
    }
    if let Some(text) = absent(rows)? {
        said.push(method("the comparators no row holds", text));
    }
    if let Some(text) = gaps(rows, of.held_out.as_ref())? {
        said.push(method("what the rows leave out", text));
    }
    said.push(method("the cells lost", losses(&cells)?));
    if let Some(text) = led_by_faster(rows)? {
        said.push(method("where FASTER leads", text));
    }
    said.extend([
        method("the cells lost under a memory limit", limited_short),
        method("every kind lost under a memory limit", limited_whole),
        method("the open after a crash", reopen(rows)?),
        method("the table of bytes", bytes(rows)?),
    ]);
    if let Some(text) = held_in_memory(rows) {
        said.push(method("the table of memory", text));
    }
    said.push(method("what another machine gives", band.table()?));
    Ok(said)
}

/// The comment that names the held-out workload's row, which a README may be
/// without.
const HELD_OUT: &str = "held-out";

/// A row and its path from the suite's directory, by the comment of the
/// README's that names it.
type Named = BTreeMap<&'static str, Vec<(String, Row)>>;

/// The README's passages, each against the comments whose rows it is counted
/// from, the README's section it is in, and what another machine should give
/// for it. An error for a passage with no line here, so one the README gains
/// says how it is checked before it is held.
fn expected(what: &str, band: &Band) -> Result<(Vec<&'static str>, &'static str, String), String> {
    let results = "results";
    let unheld = band.unheld();
    let shares = || format!("each share within {} points", band.points());
    let verdicts = || {
        let m = band.all();
        format!(
            "{} of {} cells with another verdict, and {}",
            count(m.turned),
            count(m.cells),
            shares()
        )
    };
    let within = |k: Measure| -> Result<String, String> {
        let m = band
            .of_kind(k)
            .ok_or(format!("the band holds no {}", k.words()))?;
        Ok(format!(
            "the order, and a ratio within {:.2}x in nine cells of ten",
            m.p90
        ))
    };
    // Nothing under a limit was measured on several machines, until a band's
    // row was.
    let bounded = if band.bounded {
        ""
    } else {
        "; under a memory limit not known"
    };
    let cells = &(unheld.clone() + bounded);
    Ok(match what {
        "what it is worth" => (vec!["rows"], "", within(Measure::Rate)? + cells),
        "its rate over each competitor's" => {
            let open = band
                .of_kind(Measure::Open)
                .ok_or("the band holds no open")?;
            let open = format!(", an open after a crash within {:.2}x", open.p90);
            let rates = within(Measure::Rate)?;
            (vec!["rows"], results, rates + &open + cells)
        }
        "the table of cells" | "what it loses" => (vec!["rows"], results, verdicts() + cells),
        "what a cell rests on" | "the caches beside each other" => {
            (vec!["rows"], results, "said of the rows alone".into())
        }
        "what the keys' shape changes" => (vec!["ids", "numbered"], results, shares() + &unheld),
        "its rate over random ids" => (
            vec!["ids", "numbered"],
            results,
            "a share under 1x; under a memory limit not known".into(),
        ),
        "what a choice is worth" => {
            let (median, p90) = band.regret()?;
            (
                vec!["rows"],
                "how-it-chooses-a-layout",
                format!(
                    "a ratio within {:.2}x in nine cells of ten; against the best arm, the median \
                     within {median:.2}x and the 90th percentile within {p90:.2}x{bounded}",
                    band.of_kind(Measure::Rate).map_or(1.0, |m| m.p90)
                ),
            )
        }
        // A pair's cells are of the arms counted, and the first version's are
        // in none.
        "the first version's share" => (
            vec!["first-version"],
            "how-a-change-is-accepted",
            shares() + &unheld + "; for the first version not known",
        ),
        w => return Err(format!("no line says how the README's `{w}` is checked")),
    })
}

/// How a row is taken again: the command, from the suite's directory, with
/// the arm that stands for RocksDB today beside a row's that had it not.
fn again(r: &Row) -> Result<String, String> {
    let (lo, hi) = rungs(&[r])?;
    let mut c = match r.machine.mem_limit_bytes {
        Some(b) => format!("sh scripts/ooc.sh {b}"),
        None => format!("target/release/bench run --scale {}", r.scale.as_str()),
    };
    // The bounded scale has a bottom of its own, and the others start at
    // the ladder's.
    if r.machine.mem_limit_bytes.is_some() || lo > crate::ladder(1)[0] {
        let _ = write!(c, " --bottom {lo}");
    }
    let _ = write!(c, " --top {hi}");
    if r.keys != KeyShape::Numbered {
        let _ = write!(c, " --keys {}", r.keys.name());
    }
    if let Some(l) = r.pass_limit_secs {
        let _ = write!(c, " --pass-limit {l}");
    }
    if r.measurements
        .iter()
        .any(|m| m.workload.starts_with("heldout"))
    {
        c.push_str(" --release");
    }
    // The arms take turns, so which they are is part of the row: its own,
    // in the order of its kind's roster, as every host names it: this
    // build's own has no FASTER where none is built.
    let roster: &[&str] = match r.machine.mem_limit_bytes {
        Some(_) => &crate::engines::OOC_ARMS_EVERYWHERE,
        None => &crate::engines::ARMS_EVERYWHERE,
    };
    let arms: BTreeSet<&str> = r.measurements.iter().map(|m| m.arm.as_str()).collect();
    let mut arms: Vec<&str> = arms.into_iter().filter(|a| *a != "floor").collect();
    if r.machine.mem_limit_bytes.is_none() {
        for (stands, beside) in cells::rocksdb_in(r) {
            if arms.contains(&stands) && !arms.contains(&beside) {
                arms.push(beside);
            }
        }
    }
    let turn = |a: &str| roster.iter().position(|b| *b == a);
    arms.sort_by_key(|a| turn(a).unwrap_or(usize::MAX));
    let _ = write!(c, " --arms {}", arms.join(","));
    if arms.iter().any(|a| cells::FIRST.contains(a)) {
        c = format!("sh scripts/v0.sh && {c}");
    }
    Ok(c)
}

/// The hours a row's timed passes lasted, every arm's and every recorded
/// round's; none where it did not record them.
pub fn timed_hours(r: &Row) -> Option<f64> {
    let secs: f64 = r
        .measurements
        .iter()
        .filter(|m| m.quantity == "secs" || m.quantity.starts_with("secs_"))
        .flat_map(|m| &m.samples)
        .sum();
    (secs > 0.0).then_some(secs / 3600.0)
}

/// Every claim of the README's against what checks it: a line for each of
/// its passages, with the rows it is counted from and what another machine
/// should give, and a line for each row, with the machine it was taken on,
/// the command that takes it again, and the time and the disk that asks.
fn claims(said: &[Said], named: &Named, band: &Band) -> Result<String, String> {
    let mut letters: BTreeMap<&str, Vec<char>> = BTreeMap::new();
    let mut takes = String::new();
    // A row two counts name is one row, of one letter.
    let mut lettered: BTreeMap<&str, char> = BTreeMap::new();
    for key in ["rows", "ids", "numbered", "first-version", HELD_OUT] {
        let of = match named.get(key) {
            None if key == HELD_OUT => continue,
            of => of.ok_or(format!("no {key}"))?,
        };
        for (path, r) in of {
            let next = char::from(b'A' + lettered.len() as u8);
            let letter = *lettered.entry(path).or_insert(next);
            letters.entry(key).or_default().push(letter);
            if letter != next {
                continue;
            }
            let holds = |w: &str| r.measurements.iter().any(|m| m.workload == w);
            let record = r.keys.key_len() + r.value_size;
            let need = crate::run::disk_for(rungs(&[r])?.1 * record as u64, holds("snapshot-hold"));
            let _ = write!(
                takes,
                "\n| {letter} | [`{}`]({path}) | {}, {} CPUs, {} GB | `{}` | {} | {} GB |",
                r.file_name(),
                model(r),
                r.machine.cpus,
                memory(r),
                again(r)?,
                timed_hours(r).map_or("not recorded".into(), |h| format!("{} h", figure(h))),
                figure(need as f64 / 1e9)
            );
        }
    }
    let mut lines = String::new();
    let mut here: BTreeSet<char> = lettered.into_values().collect();
    for s in said.iter().filter(|s| s.page == Page::Readme) {
        let (keys, section, gives) = expected(s.what, band)?;
        let rows: BTreeSet<char> = keys
            .iter()
            .flat_map(|k| letters.get(k).into_iter().flatten())
            .copied()
            .collect();
        here.retain(|l| !rows.contains(l));
        let rows: Vec<String> = rows.iter().map(char::to_string).collect();
        let at = if section.is_empty() {
            "../README.md".to_string()
        } else {
            format!("../README.md#{section}")
        };
        let _ = write!(
            lines,
            "\n| [{}]({at}) | {} | {gives} |",
            capital(s.what),
            rows.join(", ")
        );
    }
    // The rows no passage of the README's is counted from, by what they are for.
    let alone = |keys: &[&str], what: &str| {
        let of: BTreeSet<char> = (keys.iter())
            .flat_map(|k| letters.get(k).into_iter().flatten())
            .filter(|l| here.contains(l))
            .copied()
            .collect();
        let verb = if of.len() == 1 { "is" } else { "are" };
        let of: Vec<String> = of.iter().map(char::to_string).collect();
        match of.is_empty() {
            true => String::new(),
            false => format!(
                " {} {verb} counted on this page alone, for {what}.",
                listed(&of)
            ),
        }
    };
    let here = alone(
        &["rows", "ids", "numbered", "first-version"],
        "the keys' shape",
    ) + &alone(&[HELD_OUT], "the held-out workload");
    Ok(format!(
        "Each line is a passage of the README's that claims a figure, the rows it is counted from, \
         and what the same rows taken on another machine should give, by the pairs of Linux \
         machines in the last table here:\n\n\
         | The README's passage | Rows | Expect |\n|---|---|---|{lines}\n\n\
         Each row is of the commit its name ends in.{here} The time is of its timed passes alone, without \
         what lies between them, nor the first round of a run in memory, which is not recorded. The disk is what the run asks \
         to find free. A row in memory is taken again with the RocksDB that keeps its memory \
         table beside the one it holds, since that is the one the suite now counts there.\n\n\
         | | Row | Machine | Taken again by | Timed passes | Disk |\n|---|---|---|---|---|---|{takes}"
    ))
}

/// The rows that measured one commit on several machines, a pair of machines
/// at a time.
pub struct Band {
    /// The two machines' platforms, the cells they share, and the default's
    /// regret against its best fixed choice on each (`cells::regret`).
    pairs: Vec<(String, Vec<Pair>, [cells::Regret; 2])>,
    commits: usize,
    rungs: (u64, u64),
    bounded: bool,
}

/// A row's platform, as far as two machines differ by it.
fn platform(r: &Row) -> &'static str {
    match (
        r.machine.cpu_model.starts_with("Apple"),
        &r.machine.arch[..],
    ) {
        (true, _) => "macOS on ARM",
        (_, "aarch64") => "Linux on ARM",
        _ => "Linux on x86-64",
    }
}

/// The cells two rows share, against the arms that stand for their engines:
/// those the shares are over (`Band::points`).
fn standing_beside(a: &Row, b: &Row) -> Vec<Pair> {
    let mut pairs = band::beside(a, b);
    pairs.retain(|p| engine_of(&p.here).is_some());
    pairs
}

impl Band {
    fn of(rows: &[Row]) -> Result<Band, String> {
        let mut commits: BTreeMap<&str, Vec<&Row>> = BTreeMap::new();
        for r in rows {
            commits.entry(&r.sha).or_default().push(r);
        }
        let mut pairs = Vec::new();
        for (sha, of) in &commits {
            if of.len() < 2 {
                return Err(format!(
                    "the band's {sha} was measured on one machine, which is no pair"
                ));
            }
            for (i, a) in of.iter().enumerate() {
                for b in &of[i + 1..] {
                    let mut on = [platform(a), platform(b)];
                    on.sort_unstable();
                    let regret = |r: &Row| {
                        cells::regret(&cells::best_fixed(&r.class(), r))
                            .ok_or(format!("{}: no layout held fixed", r.file_name()))
                    };
                    pairs.push((
                        format!("{} and {}", on[0], on[1]),
                        standing_beside(a, b),
                        [regret(a)?, regret(b)?],
                    ));
                }
            }
        }
        if !pairs.iter().any(|p| Self::linux(&p.0)) {
            return Err("the band has no pair of Linux machines, which the README's are".into());
        }
        let refs: Vec<&Row> = rows.iter().collect();
        Ok(Band {
            pairs,
            commits: commits.len(),
            rungs: rungs(&refs)?,
            bounded: rows.iter().any(|r| r.machine.mem_limit_bytes.is_some()),
        })
    }

    fn linux(on: &str) -> bool {
        !on.contains("macOS")
    }

    /// The pairs of two Linux machines, as every row the README counts is of.
    fn alike(&self) -> impl Iterator<Item = &(String, Vec<Pair>, [cells::Regret; 2])> {
        self.pairs.iter().filter(|p| Self::linux(&p.0))
    }

    fn of_kind(&self, kind: Measure) -> Option<Moved> {
        let pairs: Vec<Pair> = self.alike().flat_map(|p| p.1.clone()).collect();
        band::moved(&pairs, Some(kind))
    }

    fn all(&self) -> Moved {
        let pairs: Vec<Pair> = self.alike().flat_map(|p| p.1.clone()).collect();
        band::moved(&pairs, None).unwrap_or(Moved {
            cells: 0,
            crossed: 0,
            turned: 0,
            median: 1.0,
            p90: 1.0,
            most: 1.0,
        })
    }

    /// What is said of the engines no pair of Linux machines holds a cell
    /// against: how far those move is not known.
    fn unheld(&self) -> String {
        let mut s = String::new();
        for (e, _) in ENGINES {
            let mut pairs = self.alike().flat_map(|p| &p.1);
            if !pairs.any(|p| engine_of(&p.here) == Some(e)) {
                let _ = write!(s, "; against {e} not known");
            }
        }
        s
    }

    /// The most a share against one engine moved between two machines, in
    /// points.
    fn points(&self) -> usize {
        self.alike()
            .flat_map(|(_, pairs, _)| {
                ENGINES.iter().filter_map(|(e, _)| {
                    let of: Vec<&Pair> = pairs
                        .iter()
                        .filter(|p| engine_of(&p.here) == Some(e))
                        .collect();
                    band::share_moved(&of)
                })
            })
            .max()
            .unwrap_or(0)
    }

    /// The most the regret's median and its 90th percentile moved.
    fn regret(&self) -> Result<(f64, f64), String> {
        let ratio = |a: f64, b: f64| (a / b).max(b / a);
        self.alike()
            .map(|(_, _, [a, b])| (ratio(a.median, b.median), ratio(a.p90, b.p90)))
            .reduce(|m, r| (m.0.max(r.0), m.1.max(r.1)))
            .ok_or("no pair".into())
    }

    /// How far each kind of cell moved, for each pair of platforms.
    fn table(&self) -> Result<String, String> {
        let mut by: BTreeMap<&str, Vec<Pair>> = BTreeMap::new();
        for (on, pairs, _) in &self.pairs {
            by.entry(on).or_default().extend(pairs.iter().cloned());
        }
        let mut s = format!(
            "{} commits were each measured on several machines, over stores of {} keys{}. This \
             is how far a cell's ratio, Supdb's over the competitor's, moved between two machines at \
             one commit, how many cells were ahead on one and behind on the other, and how many had another \
             verdict:\n\n\
             | Between | Measure | Cells | Ahead and behind | Another verdict | Median | 90th percentile | Most |\n\
             |---|---|---|---|---|---|---|---|",
            count(self.commits),
            span(keys(self.rungs.0), keys(self.rungs.1)),
            if self.bounded {
                ""
            } else {
                " and none under a memory limit"
            }
        );
        for (on, pairs) in &by {
            for kind in Measure::ALL {
                let Some(m) = band::moved(pairs, Some(kind)) else {
                    continue;
                };
                let _ = write!(
                    s,
                    "\n| {on} | {} | {} | {} | {} | {:.2}x | {:.2}x | {}x |",
                    kind.words(),
                    count(m.cells),
                    count(m.crossed),
                    count(m.turned),
                    m.median,
                    m.p90,
                    figure(m.most)
                );
            }
        }
        Ok(s)
    }
}

/// The rows a README names, by the comment that names each, with each one's
/// path from the suite's directory. Refused by name, whatever the others
/// hold, is a row the gate fails for what it is (`gate::refused_alone`), in the
/// gate's words, and one that holds no LMDB where another comparator syncs.
/// `dir` is the README's, from which its paths are read.
fn read_named(text: &str, dir: &Path) -> Result<Named, String> {
    let mut out = Named::new();
    for key in ["rows", "ids", "numbered", "first-version", "band", HELD_OUT] {
        let Some(paths) = named(text, key).filter(|p| !p.is_empty()) else {
            if key == HELD_OUT {
                continue;
            }
            return Err(format!("no `<!-- {key}: PATH ... -->` comment names a row"));
        };
        let rows: Result<Vec<_>, String> = paths
            .iter()
            .map(|p| {
                let r = Row::read(&dir.join(p)).map_err(|e| format!("{p}: {e}"))?;
                // The first version's row is run with a limit by plan.
                let limit = r.pass_limit_secs.filter(|_| key == "first-version");
                if let Some(no) = crate::gate::refused_alone(&r, limit).first() {
                    return Err(format!("{}: {no}", r.file_name()));
                }
                let synced: BTreeSet<_> = (r.measurements.iter())
                    .filter(|m| m.guarantee == Guarantee::Durable)
                    .filter_map(|m| engine_in(&r, &m.arm))
                    .collect();
                if !synced.is_empty() && !synced.contains("LMDB") {
                    return Err(format!("{} holds no LMDB that syncs", r.file_name()));
                }
                Ok((p.trim_start_matches("bench/").to_string(), r))
            })
            .collect();
        out.insert(key, rows?);
    }
    Ok(out)
}

/// The passages the rows a README names give it. `dir` is the README's
/// directory, from which its rows' paths are read.
pub fn said_of(text: &str, dir: &Path) -> Result<Vec<Said>, String> {
    let named = read_named(text, dir)?;
    let rows = |key: &str| -> Vec<Row> { named[key].iter().map(|(_, r)| r.clone()).collect() };
    let first = <[Row; 1]>::try_from(rows("first-version")).map_err(|r| {
        format!(
            "the first-version comment names {} rows and not one",
            r.len()
        )
    })?;
    let [first] = first;
    let held_out = match named.get(HELD_OUT).map_or(&[][..], |of| &of[..]) {
        [] => None,
        [(_, one)] => Some(one.clone()),
        of => return Err(format!("the {HELD_OUT} comment names {} rows", of.len())),
    };
    let beside = Beside {
        first,
        ids: rows("ids"),
        numbered: rows("numbered"),
        band: rows("band"),
        held_out,
    };
    let mut said = said(&rows("rows"), &beside)?;
    let text = claims(&said, &named, &Band::of(&beside.band)?)?;
    said.push(Said {
        page: Page::Method,
        what: "how each claim is checked",
        text,
    });
    Ok(said)
}

/// What a reader of the README's rows is told and no check fails on: a row
/// of the table's or of the ids' that a newer one could stand for, and a
/// commit this clone does not hold.
pub fn notes(text: &str, dir: &Path) -> Result<Vec<String>, String> {
    let named = read_named(text, dir)?;
    let mut out = Vec::new();
    let paths = |key: &str| self::named(text, key).unwrap_or_default();
    for key in ["rows", "ids"] {
        for (p, (_, r)) in paths(key).iter().zip(&named[key]) {
            let at = dir.join(p);
            let beside = at.parent().unwrap_or(dir);
            let mut newer: Vec<String> = std::fs::read_dir(beside)
                .map_err(|e| format!("{}: {e}", beside.display()))?
                .flatten()
                .filter_map(|f| f.file_name().into_string().ok())
                .filter(|n| n.ends_with(".json") && *n > r.file_name())
                .collect();
            newer.sort_unstable();
            for n in newer.iter().rev() {
                let other = Row::read(&beside.join(n)).map_err(|e| format!("{n}: {e}"))?;
                if stands_for(&other, r) {
                    out.push(format!("{p} is not the newest of its kind: {n} is newer"));
                    break;
                }
            }
        }
    }
    let shas: BTreeMap<&str, &str> = named
        .values()
        .flat_map(|rows| rows.iter().map(|(p, r)| (r.sha.as_str(), p.as_str())))
        .collect();
    for (sha, path) in shas {
        let there = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["cat-file", "-e", &format!("{sha}^{{commit}}")])
            .stderr(std::process::Stdio::null())
            .status();
        if there.is_ok_and(|s| !s.success()) {
            out.push(format!(
                "{path} is of a commit this clone does not hold, {sha}: \
                 git fetch origin '+refs/pull/*/head:refs/remotes/pull/*'"
            ));
        }
    }
    Ok(out)
}

/// Whether a row could stand where another is named: of its scale, limit and
/// record, up to its top rung, with every arm it holds.
fn stands_for(new: &Row, old: &Row) -> bool {
    let of = |r: &Row| {
        (
            r.machine.mem_limit_bytes,
            r.keys,
            r.value_size,
            r.compress.to_bits(),
            r.pass_limit_secs.map(f64::to_bits),
            r.measurements.iter().filter_map(|m| m.size).max(),
        )
    };
    let arms =
        |r: &Row| -> BTreeSet<String> { r.measurements.iter().map(|m| m.arm.clone()).collect() };
    of(new) == of(old) && arms(new).is_superset(&arms(old))
}

/// Whether a line of prose holds a figure a run would give: a number and a
/// percent sign, a factor's `x` or milliseconds, whatever marks it is set in.
fn measured(line: &str) -> bool {
    line.split(|c: char| c.is_whitespace() || "()|,;:*`~_\"".contains(c))
        .scan("", |before, w| {
            let w = w.trim_end_matches('.');
            let number = |s: &str| !s.is_empty() && s.parse::<f64>().is_ok();
            let ends = |mark: &str| w.strip_suffix(mark).is_some_and(number);
            let is = ends("%") || ends("x") || ends("ms") || (w == "ms" && number(before));
            *before = w;
            Some(is)
        })
        .any(|is| is)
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

/// The comment before a passage's place in its page, and the one after it.
fn opens(what: &str) -> String {
    format!("<!-- printed: {what} -->")
}
const CLOSES: &str = "<!-- /printed -->";

/// A passage's place in its page: what stands between its two comments.
fn stands(text: &str, what: &str) -> Option<std::ops::Range<usize>> {
    let open = opens(what);
    let from = text.find(&open)? + open.len();
    let to = from + text[from..].find(CLOSES)?;
    // A place that another's opening is in has lost its end.
    (!text[from..to].contains("<!-- printed: ")).then_some(from..to)
}

/// The README and the method's page with every passage the README's rows give
/// written in its place (`bench readme --write`), and an empty place where
/// the rows no longer give one. An error for a passage with no place.
pub fn written(text: &str, method: &str, dir: &Path) -> Result<(String, String), String> {
    let said = said_of(text, dir)?;
    let mut pages = [
        (Page::Readme, text.to_string()),
        (Page::Method, method.to_string()),
    ];
    for (page, text) in &mut pages {
        let mut empty = String::new();
        let mut rest = text.as_str();
        while let Some(at) = rest.find(CLOSES) {
            let place = &rest[..at];
            let open = place
                .find("<!-- printed: ")
                .and_then(|i| Some(i + place[i..].find("-->")? + 3))
                .ok_or(format!("{} ends a place it does not open", page.words()))?;
            empty.push_str(&place[..open]);
            empty.push_str("\n\n");
            empty.push_str(CLOSES);
            rest = &rest[at + CLOSES.len()..];
        }
        *text = empty + rest;
        for s in said.iter().filter(|s| s.page == *page) {
            let at = stands(text, s.what).ok_or(format!(
                "{} has no place for `{}`",
                page.words(),
                opens(s.what)
            ))?;
            text.replace_range(at, &format!("\n\n{}\n\n", s.text));
        }
    }
    let [(_, readme), (_, method)] = pages;
    Ok((readme, method))
}

/// What the README and the method's page say that the README's rows do not
/// give, and what they give that the pages do not say, each named; empty
/// where they agree.
pub fn check(text: &str, method: &str, dir: &Path) -> Result<Vec<String>, String> {
    Ok(against(&said_of(text, dir)?, text, method))
}

/// What the two pages do not say of `said`, and say besides it (`check`).
fn against(said: &[Said], text: &str, method: &str) -> Vec<String> {
    let of = |p: Page| match p {
        Page::Readme => text,
        Page::Method => method,
    };
    let mut wrong = Vec::new();
    for s in said {
        match stands(of(s.page), s.what) {
            None => wrong.push(format!(
                "{}: {} has no place for it, `{}`",
                s.what,
                s.page.words(),
                opens(s.what)
            )),
            Some(at) if of(s.page)[at.clone()].trim() != s.text => wrong.push(format!(
                "{}: {} does not say:\n{}",
                s.what,
                s.page.words(),
                s.text
            )),
            Some(_) => {}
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
    // The rest of the README, less its code and what is held above.
    let mut rest = text.to_string();
    for s in said.iter().filter(|s| s.page == Page::Readme) {
        rest = rest.replacen(&s.text, "", 1);
    }
    let rest = without(&without(&rest, "```", "\n```"), "<!--", "-->");
    for l in without(&rest, "](", ")").lines().filter(|l| measured(l)) {
        let said = format!("the README says what no row was counted for: {}", l.trim());
        if !wrong.iter().any(|w| w.ends_with(l.trim())) {
            wrong.push(said);
        }
    }
    wrong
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
                .get(3)
                .and_then(|p| p.trim().replace(',', "").parse::<usize>().ok())
            {
                parts[3] = format!(" {} ", count(n + 1));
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

    /// The banked rows the README counts, in memory and under two limits, the
    /// arms that sync and the others in a row each: a count of real cells, past
    /// a thousand, of every engine.
    const ROWS: [&str; 4] = [
        "runs/full/20261219T134122Z-4c44eb6.json",
        "runs/full/20261219T180759Z-4c44eb6.json",
        "runs/ooc/20261219T114529Z-31ad7f1.json",
        "runs/ooc/20261219T163730Z-31ad7f1.json",
    ];

    /// The banked row of the first version beside today's engine.
    const FIRST: &str = "runs/first-version/quick/20261219T145815Z-f0e2f38.json";
    /// The newest of them, which `bench cells` reads.
    const FIRST_NOW: &str = "runs/first-version/quick/20270101T034003Z-6bee8d8.json";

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

    /// One commit's banked rows from each hosted platform.
    const BAND: [&str; 3] = [
        "runs/quick/20261217T155603Z-51cbf0b.json",
        "runs/quick/20261217T160406Z-51cbf0b.json",
        "runs/quick/20261217T163028Z-51cbf0b.json",
    ];

    fn band_of(rows: &[&str]) -> Result<Band, String> {
        let rows: Vec<Row> = rows
            .iter()
            .map(|p| Row::read(&here().join(p)).unwrap())
            .collect();
        Band::of(&rows)
    }

    /// A passage in its place, as a page holds it.
    fn placed(s: &Said) -> String {
        format!("{}\n\n{}\n\n{CLOSES}", opens(s.what), s.text)
    }

    /// A page of the method's passages.
    fn method_for() -> String {
        let said = said_of(&named_rows(), here()).unwrap();
        let of: Vec<String> = said
            .into_iter()
            .filter(|s| s.page == Page::Method)
            .map(|s| placed(&s))
            .collect();
        let [counts @ .., band, claims] = &of[..] else {
            panic!("{of:?}")
        };
        format!(
            "# The suite\n\nIt takes 1 row.\n\n## What the README counts\n\n{}\n\n\
             ## What Supdb loses\n\nIn words.\n\n## Checking a claim\n\n{claims}\n\n{band}\n\n## Checks\n\nOf 3 groups.\n",
            counts.join("\n\n")
        )
    }

    fn named_rows() -> String {
        format!(
            "<!-- rows: {} -->\n\n<!-- ids: {IDS} -->\n\n<!-- numbered: {NUMBERED} -->\n\n\
             <!-- first-version: {FIRST} -->\n\n<!-- band: {} -->\n",
            ROWS.join(" "),
            BAND.join(" ")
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
            .map(|s| placed(&s))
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
        let said = said_of(&text, here()).unwrap();
        for s in &said {
            let with = |t: &str| {
                let (r, m) = match s.page {
                    Page::Readme => (text.replacen(&s.text, t, 1), method.clone()),
                    Page::Method => (text.clone(), method.replacen(&s.text, t, 1)),
                };
                against(&said, &r, &m)
            };
            let digits: Vec<usize> = s
                .text
                .char_indices()
                .filter(|(_, c)| c.is_ascii_digit())
                .map(|(i, _)| i)
                .collect();
            let wordy = ["the comparators no row holds", "what the rows leave out"];
            assert!(!digits.is_empty() || wordy.contains(&s.what), "{}", s.what);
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
            ("supdb-heldpartinplace", Memory, load, q, 10_000, 2.5),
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

    /// Memory is said at the largest store of each kind of row, as the most
    /// of an engine's arms a byte stored, and not at all by rows without it.
    #[test]
    fn the_most_memory_is_of_the_largest_store() {
        const RECORD: f64 = 116.0;
        let (anon, cache) = ("anon_peak_bytes_mix", "cache_bytes_mix");
        let of = |arm, q, size: u64, x: f64| {
            let g = Durable;
            (arm, g, "memory", q, size, x * size as f64 * RECORD)
        };
        let of = row(&[
            of("supdb", anon, 100_000, 9.0),
            of("supdb", anon, LARGE, 2.0),
            of("supdb-ingest", anon, LARGE, 3.0),
            of("supdb-nozpages", anon, LARGE, 8.0),
            of("lmdb", cache, LARGE, 1.0),
        ]);
        let said = held_in_memory(std::slice::from_ref(&of)).unwrap();
        let lines: Vec<&str> = said.lines().skip(2).collect();
        assert_eq!(
            lines,
            [
                "| In memory, 1M keys, across mix A, anonymous | 3.0x | not read | not run | \
                 not run | not run |",
                "| In memory, 1M keys, across mix A, files in memory | not read | 1.0x | not run | \
                 not run | not run |",
            ]
        );
        // An arm the limit killed in a rep of it is said to be killed, though
        // another rep left a cell.
        let mut limited = of.clone();
        limited.machine.mem_limit_bytes = Some(1 << 28);
        limited.memory_killed = vec![crate::row::Kill {
            arm: "supdb".into(),
            size: LARGE,
            rep: 1,
            after_phase: None,
            rss_bytes: None,
            cache_bytes: None,
            shared_bytes: None,
            utc: String::new(),
            retaken: false,
            memory: true,
        }];
        let said = held_in_memory(&[of, limited.clone()]).unwrap();
        for line in [
            "| In memory, 1M keys, across mix A, anonymous | 3.0x | not read |",
            "| Under a memory limit of 0.25 GiB, 1M keys, across mix A, anonymous | killed | not \
             read |",
            "| Under a memory limit of 0.25 GiB, 1M keys, across mix A, files in memory | killed | 1.0x |",
        ] {
            assert!(said.contains(line), "{said}");
        }
        // Pages of its files over the limit kill nobody.
        assert_eq!(said.matches("Killed is an engine").count(), 1);
        assert!(said.contains("beyond the pages of its files"), "{said}");
        assert!(!said.contains("store and program together"), "{said}");
        // A kill at a smaller store is not the largest one's, which stood.
        let mut smaller = limited.clone();
        smaller.memory_killed[0].size = 100_000;
        let said = held_in_memory(&[smaller]).unwrap();
        let line = "| Under a memory limit of 0.25 GiB, 1M keys, across mix A, anonymous | 3.0x |";
        assert!(said.contains(line), "{said}");
        // And where the kill is all there is of its rung.
        limited.memory_killed[0].size = 3 * LARGE;
        let said = held_in_memory(&[limited]).unwrap();
        let line =
            "| Under a memory limit of 0.25 GiB, 3M keys, across the load, anonymous | killed | not run |";
        assert!(said.contains(line), "{said}");
        let none = row(&[("supdb", Durable, "load", "ops_per_s", LARGE, 2.0)]);
        assert_eq!(held_in_memory(&[none]), None);
    }

    /// An engine's two cells of a moment are one arm's in one row, the pair
    /// that held the most, its memory files among its files, each limit has
    /// lines of its own, and the words say which cell is a peak across the load
    /// and which is read after it.
    #[test]
    fn what_is_held_is_of_one_arm_under_one_limit() {
        let held = |limit: Option<u64>, arms: &[(&str, f64, f64)]| {
            let mut cells = Vec::new();
            for (arm, anon, cache) in arms {
                for (q, x) in [("anon_peak_bytes_load", anon), ("cache_bytes_load", cache)] {
                    let bytes = x * LARGE as f64 * 116.0;
                    cells.push((*arm, Durable, "memory", q, LARGE, bytes));
                }
            }
            let mut r = row(&cells);
            r.machine.mem_limit_bytes = limit;
            r
        };
        let two = held(None, &[("lmdb", 1.0, 3.0), ("lmdb-nosync", 2.0, 1.0)]);
        // Another machine's row, whose arm holds more of one and less in all.
        let other = held(None, &[("lmdb", 3.5, 0.2)]);
        // And an arm whose files are half of them memory files.
        let mut small = held(
            Some(1 << 30),
            &[("lmdb", 0.5, 2.0), ("lmdb-nosync", 0.4, 3.0)],
        );
        let mut files = small.measurements[1].clone();
        assert_eq!(
            (&*files.arm, &*files.quantity),
            ("lmdb", "cache_bytes_load")
        );
        files.quantity = "shmem_bytes_load".into();
        small.measurements.push(files);
        let large = held(Some(1280 << 20), &[("lmdb", 5.0, 0.7)]);
        let said = held_in_memory(&[two, other, large, small]).unwrap();
        let cells: Vec<(&str, &str)> = said
            .lines()
            .skip(2)
            .map(|l| {
                let of: Vec<&str> = l.split(" | ").collect();
                (of[0], of[2])
            })
            .collect();
        assert_eq!(
            cells,
            [
                ("| In memory, 1M keys, across the load, anonymous", "1.0x"),
                (
                    "| In memory, 1M keys, after the load, files in memory",
                    "3.0x"
                ),
                (
                    "| Under a memory limit of 1 GiB, 1M keys, across the load, anonymous",
                    "0.5x"
                ),
                (
                    "| Under a memory limit of 1 GiB, 1M keys, after the load, files in memory",
                    "4.0x"
                ),
                (
                    "| Under a memory limit of 1.25 GiB, 1M keys, across the load, anonymous",
                    "5.0x"
                ),
                (
                    "| Under a memory limit of 1.25 GiB, 1M keys, after the load, files in memory",
                    "0.7x"
                ),
            ]
        );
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
            (
                "supdb-heldpartinplace",
                Memory,
                "mix100s-F",
                rate,
                10_000,
                1.0,
            ),
            ("faster", Memory, "mix100s-F", rate, 10_000, 3.0),
        ];
        let said = |ms: &[_]| losses(&cells_of(&[row(ms)]));
        assert_eq!(
            said(&ms).unwrap(),
            "Of every cell, in memory and under a limit, Supdb loses 4 of 7: 0 of 1 to RocksDB, 3 of 5 to LMDB and 1 of 1 to FASTER. \
             Another 0 are mixed losses. These are the kinds it loses more than half of, or is behind in by over 10x in any cell, with how many it loses of how many, and how many more on mixed rounds:\n\n\
             - To RocksDB: none.\n\
             - To LMDB: in the ordered load, stored bytes (2 of 3).\n\
             - To FASTER: in mix F, rate (1 of 1).\n\n\
             The other 1 lost cells are of kinds it loses half of or fewer."
        );
        let mut cells = cells_of(&[row(&ms)]);
        cells[0].standing.verdict = Verdict::MixedLoss;
        let text = losses(&cells).unwrap();
        assert!(text.contains(" Another 1 are mixed losses."), "{text}");
        ms.push(("supdb", Durable, "a-new-one", rate, 10_000, 1.0));
        ms.push(("lmdb", Durable, "a-new-one", rate, 10_000, 1.0));
        assert!(said(&ms).unwrap_err().contains("the workload a-new-one"));
    }

    /// The opening's factors are of the rows, in memory and near the limit, and
    /// it is refused where the rows no longer say what it says Supdb pays.
    #[test]
    fn what_it_is_worth_is_of_its_reads_and_what_it_pays_is_held() {
        let with = |stored: f64, open: f64, beside: f64| {
            let (r, s) = ("reads_per_s", "entries_per_s");
            let mut ms = vec![
                ("supdb", Durable, "read", r, LARGE, 40.0),
                ("lmdb", Durable, "read", r, LARGE, 20.0),
                ("rocksdb-tuned", Durable, "read", r, LARGE, 4.0),
                ("supdb", Durable, "scan", s, LARGE, 30.0),
                ("lmdb", Durable, "scan", s, LARGE, 20.0),
                ("rocksdb-tuned", Durable, "scan", s, LARGE, 2.0),
                ("supdb", Durable, "recover", "open_ms", LARGE, open),
                ("lmdb", Durable, "recover", "open_ms", LARGE, 1.0),
                ("supdb-heldpartinplace", Memory, "read", r, LARGE, 40.0),
                ("faster", Memory, "read", r, LARGE, 10.0),
                (
                    "supdb-heldpartinplace",
                    Memory,
                    "load",
                    "ops_per_s",
                    LARGE,
                    1.0,
                ),
                ("faster", Memory, "load", "ops_per_s", LARGE, 2.0),
                // Ahead by less than a cell's own margin is not ahead.
                (
                    "supdb-heldpartinplace",
                    Memory,
                    "mix100s-A",
                    "ops_per_s",
                    LARGE,
                    0.97,
                ),
                ("faster", Memory, "mix100s-A", "ops_per_s", LARGE, 1.0),
                ("supdb-heldpartinplace", Memory, "beside", r, LARGE, beside),
                ("faster", Memory, "beside", r, LARGE, 1.0),
                (
                    "supdb-heldpartinplace",
                    Memory,
                    "read",
                    "reads_per_s_3t",
                    LARGE,
                    40.0,
                ),
                ("faster", Memory, "read", "reads_per_s_3t", LARGE, 10.0),
            ];
            for (arm, bytes) in [("supdb", stored), ("lmdb", 1.0)] {
                ms.push((arm, Durable, "load", "bytes_on_disk_per_byte", LARGE, bytes));
            }
            ms
        };
        let ms = |stored: f64, open: f64| with(stored, open, 0.5);
        let near = |of: f64| {
            let mut r = row(&[
                ("supdb", Durable, "read", "reads_per_s", 10 * LARGE, 9.0),
                (
                    "supdb-nozpages",
                    Durable,
                    "read",
                    "reads_per_s",
                    10 * LARGE,
                    1.0,
                ),
                ("supdb", Durable, "scan", "entries_per_s", 10 * LARGE, 24.0),
                (
                    "supdb-nozpages",
                    Durable,
                    "scan",
                    "entries_per_s",
                    10 * LARGE,
                    2.0,
                ),
            ]);
            r.machine.mem_limit_bytes = Some((10.0 * 116.0 * LARGE as f64 / of) as u64);
            r
        };
        assert_eq!(
            opening(&[row(&ms(2.0, 5.0)), near(1.0)]).unwrap(),
            "In memory, on average over 1M keys and 1 to 3 threads, it answers point reads at 2.0x \
             LMDB's rate and 10x RocksDB's, and scans at 1.5x LMDB's and 15x RocksDB's. With no \
             log, and each write seen by itself as FASTER's is, it answers point reads at 4.0x \
             FASTER's rate. FASTER, which has no scans, is over 5% ahead of it on average in 2 of \
             the 4 kinds of work measured beside it in memory \
             ([which](bench/README.md#what-supdb-loses)). Once a store \
             of [numbered keys](bench/README.md#what-the-readme-counts) is about as large as its \
             memory limit, the layout it picks reads at 9.0x the rate of the one it started with, \
             and scans at 12x. It pays in stored bytes, in [bytes \
             written](docs/design.md#amplification) under random writes, in reopen time and in reads \
             beside a writer."
        );
        // Where the rows hold smaller stores too, what the largest give FASTER
        // is said beside the average.
        let mut small = ms(2.0, 5.0);
        small.push((
            "supdb-heldpartinplace",
            Memory,
            "read",
            "reads_per_s",
            10_000,
            160.0,
        ));
        small.push(("faster", Memory, "read", "reads_per_s", 10_000, 2.5));
        let said = opening(&[row(&small), near(1.0)]).unwrap();
        for want in [
            "over 10K to 1M keys",
            "10x FASTER's rate, 4.0x from 1M keys. FASTER",
        ] {
            assert!(said.contains(want), "{want}: {said}");
        }
        // RocksDB's PlainTable is told where a row holds it, and what FASTER
        // leads in where a store is far under its limit, by every kind of rate
        // and not by the tables' lines alone.
        let mut plain = ms(2.0, 5.0);
        plain.push(("rocksdb-plain", Durable, "read", "reads_per_s", LARGE, 8.0));
        let mut under = row(&[
            (
                "supdb-heldpartinplace",
                Memory,
                "read-absent",
                "reads_per_s",
                3 * LARGE,
                1.0,
            ),
            (
                "faster",
                Memory,
                "read-absent",
                "reads_per_s",
                3 * LARGE,
                2.0,
            ),
            (
                "supdb-heldpartinplace",
                Memory,
                "read",
                "reads_per_s",
                3 * LARGE,
                2.0,
            ),
            ("faster", Memory, "read", "reads_per_s", 3 * LARGE, 1.0),
        ]);
        under.machine.mem_limit_bytes = Some(1 << 30);
        let said = opening(&[row(&plain), near(1.0), under]).unwrap();
        for want in [
            "10x RocksDB's (5.0x with its PlainTable, which has no scans), and scans",
            "in 2 of the 4 kinds of work measured beside it in memory and 1 of the 2 at 3M keys \
             under a memory limit ([which]",
        ] {
            assert!(said.contains(want), "{want}: {said}");
        }
        // It pays in reads beside a writer where FASTER is ahead there by a
        // cell's own margin, and not where it is not: by the reads beside
        // updates at a rate where the row offers one, which leaves the reads
        // beside a writer at its own speed no cell.
        let paced = |behind: f64| {
            let mut ms = with(2.0, 5.0, 0.5);
            ms.push((
                "supdb-heldpartinplace",
                Memory,
                "beside-10k",
                "reads_per_s",
                LARGE,
                behind,
            ));
            ms.push(("faster", Memory, "beside-10k", "reads_per_s", LARGE, 1.0));
            for m in &mut ms {
                if m.2 == "beside" {
                    m.2 = crate::run::BESIDE_WORKLOAD;
                }
            }
            ms
        };
        for (ms, pays) in [
            (with(2.0, 5.0, 0.5), true),
            (with(2.0, 5.0, 0.97), false),
            (paced(0.5), true),
            (paced(0.97), false),
        ] {
            let said = opening(&[row(&ms), near(1.0)]).unwrap();
            let end = if pays {
                " under random writes, in reopen time and in reads beside a writer."
            } else {
                " under random writes and in reopen time."
            };
            assert!(said.ends_with(end), "{said}");
        }
        let mut none = ms(2.0, 5.0);
        none.retain(|m| m.2 != "beside");
        let e = opening(&[row(&none), near(1.0)]).unwrap_err();
        assert!(e.contains("reads beside a writer"), "{e}");
        for (stored, open) in [(1.0, 5.0), (2.0, 0.5)] {
            let e = opening(&[row(&ms(stored, open)), near(1.0)]).unwrap_err();
            assert!(e.contains("says Supdb pays"), "{e}");
        }
        // A store a third of its limit is not about as large, nor one of four
        // times it.
        for of in [0.33, 4.0] {
            let e = opening(&[row(&ms(2.0, 5.0)), near(of)]).unwrap_err();
            assert!(e.contains("without its second layout"), "{of}: {e}");
        }
        // Nor does it pay in bytes written where a row says it writes fewer.
        let wrote = |ours: f64| {
            let mut ms = ms(2.0, 5.0);
            for (arm, b) in [("supdb", ours), ("lmdb", 9.0), ("rocksdb-tuned", 4.0)] {
                ms.push((
                    arm,
                    Durable,
                    "load-shuffled",
                    "device_bytes_per_byte",
                    LARGE,
                    b,
                ));
            }
            opening(&[row(&ms), near(1.0)])
        };
        assert!(wrote(5.0).is_ok());
        let e = wrote(3.0).unwrap_err();
        assert!(e.contains("bytes written"), "{e}");
        // Random ids are said to be what they are.
        let ids = [row(&ms(2.0, 5.0)), near(1.0)].map(|mut r| {
            r.keys = KeyShape::Ids;
            r
        });
        assert!(opening(&ids)
            .unwrap()
            .contains("Once a store of random ids is"));
        assert!(opening(&[near(1.0)]).unwrap_err().contains("in memory"));
    }

    /// A factor is over the cells of its line, its place and its column
    /// alone, by the rounds' mean; an open's is one over its time; and each
    /// place has a table.
    #[test]
    fn a_line_says_how_long_its_scans_are_and_every_mix_has_one() {
        let plan = crate::run::Plan::new(crate::Scale::Full, vec![], LARGE, 4);
        assert_eq!(SCANS.0, format!("Scans of {} entries", plan.scan_len));
        assert_eq!(MIX_E.0, format!("Mix E, scans of {}", crate::run::MIX_SCAN));
        for mix in ["A", "B", "C", "D", "E", "F"] {
            let of = |l: &&Line| l.1 == [format!("mix100s-{mix}")];
            let line: Vec<_> = LINES.iter().filter(of).collect();
            assert_eq!(line.len(), 1, "mix {mix}");
            assert!(line[0].0.starts_with(&format!("Mix {mix}, ")));
        }
    }

    /// A tail with too few samples under it is in no cell, and is counted, by
    /// whether Supdb is behind in it.
    #[test]
    fn a_tail_too_short_for_its_quantile_is_counted_apart() {
        let of = |ours: f64, samples: f64| {
            let at = |arm, q, v| (arm, Durable, "read", q, 10_000, v);
            row(&[
                at("supdb", "p99_us", ours),
                at("lmdb", "p99_us", 1.0),
                at("lmdb-writemap", "p99_us", 1.0),
                at("supdb", "ops", samples),
                at("lmdb", "ops", 1e6),
                at("lmdb-writemap", "ops", 1e6),
            ])
        };
        assert_eq!(short_tails(&[of(9.0, 100.0)]), "");
        let said = short_tails(&[of(9.0, 99.0), of(0.1, 99.0), of(1.0, 99.0)]);
        assert!(
            said.contains("Another 3 are of tail latencies")
                && said.contains("behind in 1 of them"),
            "{said}"
        );
    }

    /// The cells of FASTER's that its checkpoint after a load holds down are
    /// said: the loads' rates and the updates' of the passes after, no other
    /// quantity of theirs, no other pass and no other engine's.
    #[test]
    fn the_cells_fasters_checkpoint_holds_down_are_counted() {
        let of = |arm| {
            [
                ("load", "ops_per_s"),
                ("load-shuffled", "ops_per_s"),
                ("load-put", "ops_per_s"),
                ("scan-lag", "updates_per_s_lag10pct"),
                ("beside-rewrite", "updates_per_s"),
                ("load", "bytes_on_disk_per_byte"),
                ("read", "reads_per_s"),
            ]
            .map(|(w, q)| (arm, Guarantee::Buffered, w, q, 10_000, 1.0))
        };
        let own = of("supdb-heldpartinplace");
        let said = |other| table(&cells_of(&[row(&[own, of(other)].concat())]));
        let text = said("faster");
        assert!(text.contains(": 5 of the cells are loads"), "{text}");
        assert!(!said("rocksdb-tuned-nosync").contains("checkpoint"));
    }

    /// The best of a row's RocksDBs costs the cells that one beside takes and
    /// the one that stands does not, a guarantee at a time, by what they are
    /// of; and a row under a limit, whose two are both counted, has none.
    #[test]
    fn the_best_of_rocksdbs_arms_is_priced() {
        let at = |arm, g, size, v| (arm, g, "read", "reads_per_s", size, v);
        let mut ms = Vec::new();
        // Lost to the one beside alone, to both, to the standing one alone, to
        // neither.
        for (size, flushes, keeps) in [
            (10_000, 1.0, 9.0),
            (30_000, 9.0, 9.0),
            (100_000, 9.0, 1.0),
            (300_000, 1.0, 1.0),
        ] {
            ms.push(at("supdb", Durable, size, 4.0));
            ms.push(at("rocksdb-tuned", Durable, size, flushes));
            ms.push(at("rocksdb-tuned-memtable", Durable, size, keeps));
        }
        let said = |ms: &[_], more: &str| {
            let said = better_of_two(&[row(ms)]);
            assert!(said.contains(more), "{said}");
        };
        said(
            &ms,
            " It also runs with its last writes kept in memory ([each](bench/README.md#what-the-readme-counts)). \
             Were the best of them to stand in each of the 4 cells that hold several, 1 more would \
             be lost: 1 in reads and scans.",
        );
        // A third takes a cell neither of the two does, and not one twice; and
        // a cell of another sort is told by it.
        let mut three = ms.clone();
        three.push(at("rocksdb-tuned-smallbuffers", Durable, 300_000, 9.0));
        three.push(at("rocksdb-tuned-smallbuffers", Durable, 10_000, 9.0));
        for (arm, v) in [
            ("supdb", 1.0),
            ("rocksdb-tuned", 1.0),
            ("rocksdb-plain", 9.0),
        ] {
            three.push((arm, Durable, "mix100s-A", "ops_per_s", 10_000, v));
        }
        said(
            &three,
            "each of the 5 cells that hold several, 3 more would be lost: 2 in reads and scans and \
             1 in mixes.",
        );
        let mut bounded = row(&three);
        bounded.machine.mem_limit_bytes = Some(1 << 30);
        assert_eq!(better_of_two(&[bounded]), "");
        ms.push(at("supdb-nosync", Guarantee::Buffered, 10_000, 4.0));
        ms.push(at("rocksdb-tuned-nosync", Guarantee::Buffered, 10_000, 1.0));
        ms.push(at(
            "rocksdb-tuned-nosync-memtable",
            Guarantee::Buffered,
            10_000,
            9.0,
        ));
        said(&ms, "of the 5 cells that hold several, 2 more would");
        ms.retain(|m| !m.0.ends_with("-memtable"));
        assert_eq!(better_of_two(&[row(&ms)]), "");
    }

    /// A row in memory from the arm that keeps its memtable on is tabled by
    /// that arm, and one from before says which RocksDB it holds.
    #[test]
    fn the_tables_read_the_rocksdb_that_stands_in_a_row() {
        let q = "bytes_on_disk_per_byte";
        let ms = [
            ("supdb", Durable, "load", q, LARGE, 1.0),
            ("rocksdb-tuned", Durable, "load", q, LARGE, 5.0),
            ("rocksdb-tuned-memtable", Durable, "load", q, LARGE, 3.0),
            ("supdb", Durable, "read", "reads_per_s", LARGE, 10.0),
            ("rocksdb-tuned", Durable, "read", "reads_per_s", LARGE, 5.0),
            (
                "rocksdb-tuned-memtable",
                Durable,
                "read",
                "reads_per_s",
                LARGE,
                2.0,
            ),
        ];
        let old = row(&ms);
        let mut new = row(&ms);
        new.rocksdb_keeps = true;
        let most = |r: &Row| bytes_per_byte(std::slice::from_ref(r), "RocksDB", ("load", q), 0);
        assert_eq!((most(&old), most(&new)), (Some(5.0), Some(3.0)));
        let read = |r: &Row| {
            let cells = beside_rows(std::slice::from_ref(r));
            assert!(cells.iter().all(|(_, c)| c.stands));
            factor(&cells, &POINT_READS, Place::Free, COLUMNS[1].1).map(|f| f.words(times))
        };
        assert_eq!(read(&old).as_deref(), Some("2.0x (2.0 to 2.0)"));
        assert_eq!(read(&new).as_deref(), Some("5.0x (5.0 to 5.0)"));
        let ran = |r: &Row| {
            let r = std::slice::from_ref(r);
            figured(
                r,
                &beside_rows(r),
                &POINT_READS,
                Place::Free,
                COLUMNS[1].1,
                times,
            )
        };
        assert!(ran(&new).is_some());
        new.measurements.retain(|m| !m.arm.ends_with("-memtable"));
        assert_eq!(
            ran(&new),
            None,
            "the arm beside it is no RocksDB of a table"
        );
        let buffers = |r: &Row| {
            let mut r = r.clone();
            let mut audit = r.measurements[1].clone();
            audit.workload = crate::run::AUDIT_WORKLOAD.into();
            audit.quantity = "write_buffer_bytes".into();
            audit.samples = vec![67_108_864.0; 3];
            r.measurements.push(audit);
            r.measurements
                .extend(cells::COMPARATORS.map(|arm| Measurement {
                    arm: arm.into(),
                    ..r.measurements[1].clone()
                }));
            absent(&[r]).unwrap().unwrap_or_default()
        };
        let says = "writes its memory tables to files at the end";
        assert!(buffers(&old).contains(says));
        let mut new = row(&ms);
        new.rocksdb_keeps = true;
        assert!(!buffers(&new).contains(says));
    }

    /// The cells under a limit against RocksDB uncompressed are told apart
    /// from those against it compressed, where rows hold both.
    #[test]
    fn rocksdbs_uncompressed_cells_under_a_limit_are_counted_apart() {
        let at = |arm, size, v| (arm, Durable, "read", "reads_per_s", size, v);
        let ms = [
            at("supdb", 10_000, 4.0),
            at("rocksdb-tuned", 10_000, 1.0),
            at("rocksdb-tuned-lz4", 10_000, 1.0),
            at("supdb", 30_000, 4.0),
            at("rocksdb-tuned", 30_000, 1.0),
            at("supdb", 100_000, 4.0),
            at("rocksdb-tuned", 100_000, 9.0),
            at("rocksdb-tuned-lz4", 100_000, 9.0),
        ];
        let limited = |ms: &[_]| {
            let mut r = row(ms);
            r.machine.mem_limit_bytes = Some(1 << 30);
            uncompressed(&[r])
        };
        assert_eq!(
            limited(&ms),
            "\n\nUnder a memory limit 3 of RocksDB's cells are against it uncompressed, where \
             Supdb wins 2; of its 2 against RocksDB with LZ4 it wins 1."
        );
        assert_eq!(limited(&ms[..2]), "", "no LZ4");
        assert_eq!(uncompressed(&[row(&ms)]), "", "no limit");
    }

    /// A row a page names is refused where it lacks the arm that stands for
    /// RocksDB.
    #[test]
    fn a_named_row_without_the_rocksdb_that_stands_is_refused() {
        let dir = std::env::temp_dir().join(format!("supdb-readme-unstood-{}", std::process::id()));
        let reads = |arm| (arm, Durable, "read", "reads_per_s", 10_000, 1.0);
        let named = |arm| {
            let mut r = row(&[reads("lmdb"), reads("rocksdb-tuned"), reads(arm)]);
            r.rocksdb_keeps = true;
            r.pass_limit_secs = None;
            let path = r.write(&dir).unwrap();
            let path = path.strip_prefix(&dir).unwrap().display().to_string();
            let text: String = ["rows", "ids", "numbered", "first-version", "band"]
                .iter()
                .map(|key| format!("<!-- {key}: {path} -->\n"))
                .collect();
            read_named(&text, &dir).map(|n| n.len())
        };
        std::fs::create_dir_all(&dir).unwrap();
        let (whole, without) = (named("rocksdb-tuned-memtable"), named("supdb"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(whole, Ok(5));
        let why = without.unwrap_err();
        assert!(why.contains("not rocksdb-tuned-memtable,"), "{why}");
    }

    /// The memory a held snapshot makes the store keep is said by the most it
    /// was, and not where it kept none or a competitor kept as much.
    #[test]
    fn the_memory_a_held_snapshot_keeps_is_said() {
        let of = |ours: f64, theirs: f64| {
            let q = "held_memory_bytes_per_byte";
            let at = |arm, size, v| (arm, Durable, "snapshot-hold", q, size, v);
            kept_in_memory(&[row(&[
                at("supdb", 10_000, -2.0),
                at("supdb", 30_000, ours),
                at("lmdb", 30_000, theirs),
                at("supdb-nozpages", 30_000, 9.0),
                at("supdb-heldpartinplace", 10_000, ours / 2.0),
                at("supdb-ingest", 10_000, ours * 1.05),
            ])])
        };
        let said = of(1.6, 0.01);
        assert!(
            said.contains("up to 1.7 bytes") && said.contains("at most 0.010"),
            "{said}"
        );
        for (ours, theirs) in [(1.6, 1.7), (0.05, 0.0), (-1.0, 0.0)] {
            assert_eq!(of(ours, theirs), "");
        }
    }

    /// The rows' days and commits, the bytes of their stores and the caches
    /// under them are the rows' own.
    #[test]
    fn the_rows_say_their_day_their_commit_and_their_bytes() {
        let of = |utc: &str, sha: &str, l3: usize, size: u64| {
            let mut r = row(&[("supdb", Durable, "read", "reads_per_s", size, 1.0)]);
            (r.utc, r.sha, r.machine.l3) = (utc.into(), sha.into(), l3);
            r
        };
        let a = of("20261219T134122Z", "abcdef0123", 528_482_304, 3_000_000);
        let b = of("20270102T000000Z", "0123456789", 272_629_760, 10_000);
        assert_eq!(
            made(std::slice::from_ref(&a)).unwrap(),
            "19 December 2026, at commit `abcdef0`"
        );
        let both = [a.clone(), b, a];
        assert_eq!(
            made(&both).unwrap(),
            "19 December 2026 and 2 January 2027, at commits `0123456` and `abcdef0`"
        );
        let said = in_bytes(&both).unwrap();
        assert!(
            said.contains("1.2 to 348 MB") && said.ends_with("of 273 and 528 MB"),
            "{said}"
        );
        assert!(made(&[of("2026", "a", 1, 1)]).is_err());
        let mut limited = both[0].clone();
        limited.machine.mem_limit_bytes = Some(1 << 30);
        assert_eq!(in_bytes(&[limited]).unwrap(), "");
    }

    #[test]
    fn a_rate_over_a_competitors_is_of_its_line_and_its_place() {
        let read = |arm, g, size, v| (arm, g, "read", "reads_per_s", size, v);
        let three = |arm, g, v| (arm, g, "read", "reads_per_s_3t", 10_000, v);
        let ms = [
            read("supdb", Durable, 10_000, 8.0),
            three("supdb", Durable, 2.0),
            read("lmdb", Durable, 10_000, 1.0),
            three("lmdb", Durable, 1.0),
            // In the counts alone: a store that is all in memory.
            read("lmdb-writemap", Durable, 10_000, 800.0),
            read("supdb-ingest", Guarantee::Buffered, 10_000, 1.0),
            read("lmdb-nosync", Guarantee::Buffered, 10_000, 100.0),
            read("supdb-heldpartinplace", Memory, 10_000, 1.0),
            read("faster", Memory, 10_000, 4.0),
            ("supdb", Durable, "scan", "entries_per_s", 10_000, 3.0),
            ("lmdb", Durable, "scan", "entries_per_s", 10_000, 1.0),
            ("supdb", Durable, "recover", "open_ms", 10_000, 50.0),
            ("lmdb", Durable, "recover", "open_ms", 10_000, 1.0),
        ];
        let under = |size: u64, ours: f64| {
            let mut r = row(&[
                read("supdb", Durable, size, ours),
                read("lmdb", Durable, size, 1.0),
                read("rocksdb-tuned-lz4", Durable, size, 0.5),
            ]);
            r.machine.mem_limit_bytes = Some(1 << 30);
            r
        };
        let rows = [row(&ms), under(3_000_000, 0.5), under(10_000_000, 16.0)];
        let said = factors(&rows).unwrap();
        for want in [
            "| In memory, 10K keys | LMDB | FASTER |\n|---|---|---|\n\
             | Point reads | 4.0x (2.0 to 8.0) | 0.25x (0.25 to 0.25) |\n\
             | Scans of 100 entries | 3.0x (3.0 to 3.0) | no scans |\n\
             | Open after a kill, files cached | 0.020x (0.020 to 0.020) | not run |\n\n",
            // The places under a limit have the lines one of them has, and
            // those none has are told.
            "| 3M keys, 0.32 of the memory limit | LMDB | RocksDB with LZ4 |\n|---|---|---|\n\
             | Point reads | 0.50x (0.50 to 0.50) | 1.0x (1.0 to 1.0) |\n\n",
            " Rows under a limit leave out the scans of 100 entries and the open after a kill.",
            "| 10M keys, 1.08 of the memory limit | LMDB | RocksDB with LZ4 |\n|---|---|---|\n\
             | Point reads | 16x (16 to 16) | 32x (32 to 32) |\n",
        ] {
            assert!(said.contains(want), "{want}\nis not in\n{said}");
        }
        assert!(!said.contains("| Mix"), "a line no row has: {said}");
        // A line one place under a limit has is in each of their tables.
        let mut scanned = under(10_000_000, 16.0);
        let mut more = row(&[
            ("supdb", Durable, "scan", "entries_per_s", 10_000_000, 6.0),
            ("lmdb", Durable, "scan", "entries_per_s", 10_000_000, 2.0),
        ]);
        scanned.measurements.append(&mut more.measurements);
        let said_more = factors(&[row(&ms), under(3_000_000, 0.5), scanned]).unwrap();
        for want in [
            "| Point reads | 0.50x (0.50 to 0.50) | 1.0x (1.0 to 1.0) |\n\
             | Scans of 100 entries | not run | not run |\n\n",
            "| Scans of 100 entries | 3.0x (3.0 to 3.0) | not run |",
            " Rows under a limit leave out the open after a kill.",
        ] {
            assert!(said_more.contains(want), "{want}\nis not in\n{said_more}");
        }
        assert!(said.starts_with("FASTER, which syncs no commit, is not drawn. Supdb's"));
        // A store of several times its limit has a table of its own.
        let said = factors(&[row(&ms), under(10_000_000, 16.0), under(30_000_000, 2.0)]).unwrap();
        for want in [
            "| 10M keys, 1.08 of the memory limit | LMDB | RocksDB with LZ4 |\n|---|---|---|\n\
             | Point reads | 16x (16 to 16) | 32x (32 to 32) |\n",
            "| 30M keys, 3.24 times the memory limit | LMDB | RocksDB with LZ4 |\n|---|---|---|\n\
             | Point reads | 2.0x (2.0 to 2.0) | 4.0x (4.0 to 4.0) |\n",
        ] {
            assert!(said.contains(want), "{want}\nis not in\n{said}");
        }
    }

    /// What the order of the mixes leaves in RocksDB's memtable is said where
    /// the arm that stands for it keeps one, and of mix E alone: not of a row
    /// where the arm that does is one of its others.
    #[test]
    fn what_the_mixes_before_e_leave_rocksdb_is_said() {
        let (keeps, tuned) = ("rocksdb-tuned-memtable", "rocksdb-tuned");
        let of = |w, rocks: &[&str], stands: &str| {
            let at = |arm, v| (arm, Durable, w, "ops_per_s", 10_000, v);
            let arms: Vec<_> = (rocks.iter().map(|a| at(*a, 1.0)))
                .chain([at("supdb", 2.0)])
                .collect();
            let mut r = row(&arms);
            r.rocksdb_keeps = stands == keeps;
            factors(&[r]).unwrap().contains(E_COMES_LAST)
        };
        assert!(of("mix100s-E", &[keeps], keeps));
        assert!(of("mix100s-E", &[tuned, keeps], keeps));
        for (w, rocks, stands) in [
            ("mix100s-A", &[keeps][..], keeps),
            ("mix100s-E", &[tuned], tuned),
            ("mix100s-E", &[tuned, keeps], tuned),
        ] {
            assert!(!of(w, rocks, stands), "{w} {rocks:?} {stands}");
        }
    }

    /// The counts are split by what a commit survives, with the median cell
    /// won and lost beside them, and the threads' cells against FASTER said.
    #[test]
    fn the_cells_are_counted_by_what_a_commit_survives() {
        let read = |arm, g, size, v| (arm, g, "read", "reads_per_s", size, v);
        let buffered = Guarantee::Buffered;
        let t = "threads-A";
        let mut ms = vec![
            read("lmdb", Durable, 10_000, 1.0),
            read("lmdb", Durable, 30_000, 1.0),
            read("lmdb", Durable, 100_000, 1.0),
            read("lmdb", Durable, 300_000, 1.0),
            read("supdb", Durable, 10_000, 2.0),
            read("supdb", Durable, 30_000, 4.0),
            read("supdb", Durable, 100_000, 12.0),
            read("supdb", Durable, 300_000, 0.2),
            read("supdb-ingest", buffered, 10_000, 1.0),
            read("lmdb-nosync", buffered, 10_000, 1.0),
            read("supdb-heldpartinplace", Memory, 10_000, 3.0),
            read("faster", Memory, 10_000, 1.0),
        ];
        let of = |ms: &[_]| table(&cells_of(&[row(ms)]));
        let head =
            "| Competitor | A commit survives | Won | Mixed win | Level | Mixed loss | Lost | \
                    Median win | Median loss |\n|---|---|---|---|---|---|---|---|---|";
        let lmdb = "[LMDB](https://github.com/LMDB/lmdb)";
        let faster = "[FASTER](https://github.com/microsoft/FASTER)";
        let lines = format!(
            "{head}\n| {lmdb} | a power cut | 3 | 0 | 0 | 0 | 1 | 4.0x | 5.0x |\n\
             | {lmdb} | its process's death | 0 | 0 | 1 | 0 | 0 | - | - |\n\
             | {faster} | nothing until a checkpoint | 1 | 0 | 0 | 0 | 0 | 3.0x | - |"
        );
        let said = of(&ms);
        assert!(
            said.starts_with(&format!("{lines}\n\nAgainst FASTER")),
            "{said}"
        );
        assert!(said.contains("Those 1 cells are of"), "{said}");
        assert!(!said.contains("of threads"), "{said}");
        ms.push((
            "supdb-heldpartinplace",
            Memory,
            t,
            "ops_per_s_2t",
            10_000,
            1.0,
        ));
        ms.push(("faster", Memory, t, "ops_per_s_2t", 10_000, 1.0));
        let said = of(&ms);
        let words =
            "\n\nAgainst FASTER nothing of Supdb's is durable until a `sync`, and each write is seen \
             by itself";
        assert!(said.contains(words), "{said}");
        assert!(said.contains("Those 2 cells are of"), "{said}");
        assert!(said.contains("; 1 of them are of threads"), "{said}");
        assert!(!of(&ms[..2]).contains("Against FASTER"));
    }

    /// A kind is named where most of its cells are lost, or one time by over
    /// ten on any machine, and a loss of neither is in the count alone.
    #[test]
    fn what_it_loses_is_named_by_its_kinds() {
        let read = |arm, w, q, size, v| (arm, Durable, w, q, size, v);
        let mut ms = Vec::new();
        let on = [10_000, 30_000, 100_000];
        // Stored bytes lost everywhere, scans once by a little, reads once by
        // far, and the device's bytes a read once by far, which is no time.
        for (i, size) in on.into_iter().enumerate() {
            let once = |v: f64| if i == 0 { v } else { 1.0 };
            for (arm, bytes, scan, reads, device) in [
                ("supdb", 2.0, once(0.5), once(0.01), once(9000.0)),
                ("lmdb", 1.0, 1.0, 1.0, 1.0),
            ] {
                ms.push(read(arm, "load", "bytes_on_disk_per_byte", size, bytes));
                ms.push(read(arm, "scan", "entries_per_s", size, scan));
                ms.push(read(arm, "read", "reads_per_s", size, reads));
                ms.push(read(arm, "read", "read_bytes_per_op", size, device));
                ms.push(read(arm, "read", "bg_read_bytes_per_op", size, 1.0));
            }
        }
        // One lost and one won: half of a kind, which is not more than half.
        ms.push(read("rocksdb-tuned", "scan", "entries_per_s", on[0], 1.0));
        ms.push(read("rocksdb-tuned", "scan", "entries_per_s", on[1], 0.1));
        let said = loses(&cells_of(&[row(&ms)])).unwrap();
        assert_eq!(
            said,
            "These are the kinds of cell it loses more than half of, and the rates and latencies \
             it is behind in by over 10x in any cell, with how far at most ([how many of each](bench/README.md#what-supdb-loses)):\n\n\
             - To RocksDB, 1 of 2 cells.\n\
             - To LMDB, 6 of 12 cells: in the ordered load, stored bytes; in point reads, read rate (100x)."
        );
    }

    /// A latency lost once in three is named where it is behind by over ten
    /// times as it was measured, whatever a latency moves by between two
    /// machines, and on mixed rounds too; one behind by less is not.
    #[test]
    fn a_loss_past_ten_times_is_named_by_its_own_ratio() {
        let behind = |behind: f64, verdict: Verdict| {
            let mut ms = Vec::new();
            // The farthest first, a lesser one after it, and two cells won.
            for (size, p99) in [
                (10_000, behind),
                (30_000, 3.0),
                (100_000, 0.5),
                (300_000, 0.5),
                (1_000_000, 0.5),
            ] {
                ms.push(("supdb", Durable, "beside", "p99_us", size, p99));
                ms.push(("rocksdb-tuned", Durable, "beside", "p99_us", size, 1.0));
                for arm in ["supdb", "rocksdb-tuned"] {
                    ms.push((arm, Durable, "beside", "reads", size, 1000.0));
                }
            }
            let mut cells = cells_of(&[row(&ms)]);
            let one = cells.iter_mut().find(|c| c.size == 10_000).unwrap();
            assert_eq!(one.standing.verdict, Verdict::Lost, "the premise");
            one.standing.verdict = verdict;
            cells
        };
        let said = |far, verdict| loses(&behind(far, verdict)).unwrap();
        let named = "while one thread reads and another updates, p99 read latency (14x).";
        assert!(said(13.8, Verdict::Lost).ends_with(named));
        assert!(said(13.8, Verdict::MixedLoss).ends_with(named));
        let not = said(9.9, Verdict::Lost);
        assert!(not.ends_with("- To RocksDB, 2 of 5 cells."), "{not}");
        assert!(!said(13.8, Verdict::Won).contains("p99"));
        // One lost in most of its cells by less is named with no figure.
        let mut most = behind(3.0, Verdict::Lost);
        most.retain(|c| c.size < 300_000);
        let most = loses(&most).unwrap();
        assert!(most.ends_with("updates, p99 read latency."), "{most}");
        // The method's page says how many of it are lost.
        let cells = behind(13.8, Verdict::Lost);
        let counts = losses(&cells).unwrap();
        assert!(
            counts.contains("updates, p99 read latency (2 of 5)."),
            "{counts}"
        );
        assert!(counts.contains("The other 0 lost cells"), "{counts}");
        // The most lost of one place is first, before the order of the words.
        let mut two = cells.clone();
        for c in &cells {
            for _ in 0..2 {
                let mut c = c.clone();
                (c.quantity, c.standing.verdict) = ("reads_per_s".into(), Verdict::Lost);
                two.push(c);
            }
        }
        let first = losses(&two).unwrap();
        assert!(
            first.contains("updates, read rate (10 of 10) and p99 read latency (2 of 5)."),
            "{first}"
        );
        // And how many are behind on mixed rounds, which are not lost.
        let counts = losses(&behind(13.8, Verdict::MixedLoss)).unwrap();
        assert!(
            counts.contains("p99 read latency (1 of 5 and 1 mixed)."),
            "{counts}"
        );
    }

    /// The family whose hot keys lie side by side draws its D uniformly, and
    /// is not said to have hot keys there.
    #[test]
    fn a_mix_is_named_by_how_it_draws_its_keys() {
        for (w, words) in [
            ("mix100s-D", "in mix D"),
            ("mix100-D", "in mix D with uniform keys"),
            ("mix100-A", "in mix A with adjacent hot keys"),
            ("ycsb1-D", "in YCSB D"),
        ] {
            assert_eq!(kind_of(w, "ops_per_s").unwrap().0, words);
        }
        assert!(kind_of("no-such-workload", "ops_per_s").is_err());
    }

    /// A pass's length is the default's own under the cell it is of, a
    /// latency's too, and a cell of a row that records none is in no median.
    #[test]
    fn how_long_a_pass_is_is_said_from_the_rows() {
        let (w, long) = ("read", "load-shuffled");
        let r = row(&[
            ("supdb", Durable, w, "reads_per_s_3t", 10_000, 2.0),
            ("supdb", Durable, w, "p99_us_3t", 10_000, 2.0),
            ("supdb", Durable, long, "ops_per_s", 30_000, 2.0),
            ("supdb", Durable, "scan", "entries_per_s", 10_000, 2.0),
            ("supdb", Durable, w, "secs_3t", 10_000, 0.75),
            // One thread's pass, which no cell here is of.
            ("supdb", Durable, w, "secs", 10_000, 20.0),
            ("supdb", Durable, long, "secs", 30_000, 12.4),
            ("lmdb", Durable, w, "reads_per_s_3t", 10_000, 1.0),
            ("lmdb", Durable, w, "p99_us_3t", 10_000, 1.0),
            ("lmdb", Durable, long, "ops_per_s", 30_000, 1.0),
            ("lmdb", Durable, "scan", "entries_per_s", 10_000, 1.0),
            ("lmdb", Durable, w, "secs_3t", 10_000, 90.0),
            ("lmdb", Durable, long, "secs", 30_000, 90.0),
        ]);
        assert_eq!(
            passes(std::slice::from_ref(&r)).unwrap(),
            "makes its count of operations and goes on until it has lasted 0.1 s. Of the 3 rates and \
             latencies with a pass's time recorded, half rest on a pass of Supdb's of 0.75 s or \
             less, and the longest, in the shuffled load of 30K keys, takes 12 s"
        );
        // What the minimum does not hold is named where the rows have it.
        let mut ms = Vec::new();
        for arm in ["supdb", "lmdb"] {
            let burst = "updates_per_s_lag10pct";
            ms.push((arm, Durable, "scan-lag", burst, 10_000, 1.0));
            ms.push((arm, Durable, "lag-burst", "secs_lag10pct", 10_000, 0.0002));
        }
        let mut with = r.clone();
        with.measurements.extend(row(&ms).measurements);
        let said = passes(&[with.clone()]).unwrap();
        let burst = " until it has lasted 0.1 s, but for a burst of updates, which ends at its \
                     count. Of the 4 ";
        assert!(said.contains(burst), "{said}");
        let mut ms = Vec::new();
        for arm in ["supdb", "lmdb"] {
            ms.push((arm, Durable, "read-cold", "p50_us", 10_000, 1.0));
            ms.push((arm, Durable, "read-cold", "secs", 10_000, 0.003));
            ms.push((arm, Durable, "recover", "open_ms", 10_000, 1.0));
        }
        with.measurements.extend(row(&ms).measurements);
        let said = passes(&[with]).unwrap();
        let both =
            ", but for a burst of updates and a cold read, which end at their count, and an \
                    open, which is one event. Of the 5 ";
        assert!(said.contains(both), "{said}");
        // A pass at a rate offered lasts as long as its updates do.
        let mut paced = r.clone();
        let mut ms = Vec::new();
        for arm in ["supdb", "lmdb"] {
            ms.push((arm, Durable, "beside-10k", "reads_per_s", 10_000, 1.0));
            ms.push((arm, Durable, "beside-10k", "updates_per_s", 10_000, 1e4));
        }
        paced.measurements.extend(row(&ms).measurements);
        let said = passes(&[paced]).unwrap();
        let at = ", but for a pass at a rate offered, which ends at its count";
        assert!(said.contains(at), "{said}");
        let mut none = r;
        none.measurements
            .retain(|m| !m.quantity.starts_with("secs"));
        assert!(passes(&[none]).unwrap_err().contains("how long a pass"));
    }

    /// A cell that went to the arm that alone held the rate offered is counted
    /// where every cell is, and is behind or ahead by no ratio anywhere; and
    /// the reads beside a rate are never in the line of those beside a writer
    /// that keeps to none.
    #[test]
    fn a_cell_of_a_rate_one_arm_held_is_counted_and_has_no_ratio() {
        let made = |arm, w, v| (arm, Durable, w, "updates_per_s", 10_000, v);
        let reads = |arm, w, v| (arm, Durable, w, "reads_per_s", 10_000, v);
        let ms = [
            // LMDB alone held the hundred thousand, both the ten.
            made("supdb", "beside-100k", 4_000.0),
            reads("supdb", "beside-100k", 50.0),
            made("lmdb", "beside-100k", 100_000.0),
            reads("lmdb", "beside-100k", 1.0),
            made("supdb", "beside-10k", 10_000.0),
            reads("supdb", "beside-10k", 3.0),
            made("lmdb", "beside-10k", 10_000.0),
            reads("lmdb", "beside-10k", 1.0),
            // Neither RocksDB nor the arm without the layout held a rate, and
            // the arm without the cache held one alone.
            made("rocksdb-tuned", "beside-100k", 1.0),
            reads("rocksdb-tuned", "beside-100k", 1.0),
            ("supdb", Durable, "read", "reads_per_s", 10_000, 2.0),
            (
                "supdb-nozpages",
                Durable,
                "read",
                "reads_per_s",
                10_000,
                2.0,
            ),
            made("supdb-nozpages", "beside-100k", 1.0),
            reads("supdb-nozpages", "beside-100k", 1.0),
            made("supdb-nocache", "beside-100k", 100_000.0),
            reads("supdb-nocache", "beside-100k", 1.0),
            // As fast as each could write, which these rows read no rate of.
            reads("supdb", "beside-rewrite", 700.0),
            reads("lmdb", "beside-rewrite", 1.0),
        ];
        let mut r = row(&ms);
        r.machine.mem_limit_bytes = Some(2_000_000);
        let rows = [r.clone()];
        let said = factors(&rows).unwrap();
        for want in [
            "| Reads beside updates at a rate | 3.0x (3.0 to 3.0) | no ratio |",
            "over its time. Reads beside updates at a rate that one of the two alone held are in no \
             mean here: 1 in all, the rate held by Supdb in 0 and by the competitor in 1. Commits",
        ] {
            assert!(said.contains(want), "{want}\nis not in\n{said}");
        }
        assert!(!said.contains("Reads beside a writer"), "{said}");
        let said = selection(&rows).unwrap();
        let want = "| Reads beside updates at a rate | no ratio |";
        assert_eq!(said.matches(want).count(), 2, "{said}");
        assert!(
            said.contains(" by Supdb in 0 and by the arm without the cache in 1."),
            "{said}"
        );
        // The reads are fifty times LMDB's, and the updates a twenty-fifth.
        let cells = cells_of(&rows);
        let of = kind_of("beside-100k", "reads_per_s").unwrap();
        let n = tallies(&cells).unwrap()["LMDB"][&of];
        assert_eq!((n.lost, n.unheld, n.of, n.far), (1, 1, 2, 0.0));
        let lost: Vec<&Cell> = cells
            .iter()
            .filter(|c| c.standing.verdict == Verdict::Lost)
            .collect();
        assert_eq!(at_median(&lost, Verdict::Lost), "-");
        let (short, whole) = limited(&rows).unwrap();
        for (want, text) in [
            (" 1 of 2, 1 with the rate offered not held |", &short),
            (
                " read rate | LMDB | 1, 1 with the rate offered not held | 0 | 2 | - |",
                &whole,
            ),
        ] {
            assert!(text.contains(want), "{want}\nis not in\n{text}");
        }
        // Alone, it is a kind lost, and says why.
        let mut alone = r;
        alone.measurements.retain(|m| m.workload == "beside-100k");
        let cells = cells_of(&[alone]);
        let said = loses(&cells).unwrap();
        assert!(
            said.contains("read rate (the rate offered not held)"),
            "{said}"
        );
        let said = losses(&cells).unwrap();
        let want = "read rate (1 of 1, 1 with the rate offered not held)";
        assert!(said.contains(want), "{said}");
    }

    /// Two decimals up to ten, so that one range has one number of them.
    #[test]
    fn a_range_near_one_has_one_number_of_decimals() {
        let f = Factor::of(&[1.9, 2.3]).unwrap();
        assert_eq!(f.words(near_one), "2.09x (1.90 to 2.30)");
        assert_eq!((behind(0.5), behind(0.08)), ("2.00x".into(), "12x".into()));
    }

    /// Two arms that do the same work are counted in memory alone, and set
    /// beside each other a round at a time over every rate.
    #[test]
    fn what_chance_decides_is_counted_between_equal_arms() {
        let (w, q) = ("read", "reads_per_s");
        let mut r = row(&[
            ("supdb", Durable, w, q, 10_000, 1.0),
            ("supdb", Durable, "scan", "entries_per_s", 10_000, 4.0),
            ("supdb", Durable, w, "p99_us", 10_000, 9.0),
            ("supdb-nozpages", Durable, w, q, 10_000, 1.0),
            (
                "supdb-nozpages",
                Durable,
                "scan",
                "entries_per_s",
                10_000,
                1.0,
            ),
            ("supdb-nozpages", Durable, w, "p99_us", 10_000, 9.0),
            ("supdb", Durable, w, "ops", 10_000, 100.0),
            ("supdb-nozpages", Durable, w, "ops", 10_000, 100.0),
            // Ahead on average and behind in a round: mixed, not decided.
            ("supdb-nozpages", Durable, w, "p50_us", 10_000, 1.0),
            ("supdb", Durable, w, "p50_us", 10_000, 1.0),
        ]);
        r.measurements[0].samples = vec![1.0, 1.0, 0.25];
        r.measurements.last_mut().unwrap().samples = vec![0.5, 0.5, 2.0];
        assert_eq!(
            rounds_beside(&r, "supdb", "supdb-nozpages"),
            [2.0, 2.0, 1.0]
        );
        let mut bounded = row(&[
            ("supdb", Durable, w, q, 10_000, 9.0),
            ("supdb-nozpages", Durable, w, q, 10_000, 1.0),
        ]);
        bounded.machine.mem_limit_bytes = Some(1 << 30);
        let said = chance(&[r, bounded.clone()]).unwrap();
        assert!(
            said.contains(
                " Of 4 rates and latencies between them the rule calls 2 won or lost \
                 and another 1 a mixed win or loss."
            ),
            "{said}"
        );
        assert!(said.contains(" at 1.00x to 2.00x of the second."), "{said}");
        assert!(chance(&[bounded]).is_err());
    }

    /// A round is of one size: two sizes whose rounds lean opposite ways are
    /// two rounds each, and are not averaged into none.
    #[test]
    fn a_round_is_of_one_size() {
        let mut ms = Vec::new();
        for size in [10_000, 30_000] {
            for arm in ["supdb", "supdb-nozpages"] {
                ms.push((arm, Durable, "read", "reads_per_s", size, 1.0));
            }
        }
        let mut r = row(&ms);
        r.measurements[0].samples = vec![2.0, 1.0, 1.0];
        r.measurements[2].samples = vec![0.5, 1.0, 1.0];
        assert_eq!(
            rounds_beside(&r, "supdb", "supdb-nozpages"),
            [2.0, 1.0, 1.0, 0.5, 1.0, 1.0]
        );
        let said = chance(&[r]).unwrap();
        assert!(said.contains(" at 0.50x to 2.00x of the second."), "{said}");
    }

    /// The rounds of two equal arms are read by the rates that are cells: the
    /// updates offered at a rate are alike because they were offered so.
    #[test]
    fn a_rate_offered_is_no_rate_of_a_round() {
        let mut ms = Vec::new();
        for (arm, v) in [("supdb", 2.0), ("supdb-nozpages", 1.0)] {
            ms.push((arm, Durable, "beside-10k", "reads_per_s", 10_000, v));
            ms.push((arm, Durable, "beside-10k", "updates_per_s", 10_000, 1e4));
            ms.push((arm, Durable, "beside-rewrite", "reads_per_s", 10_000, 1.0));
        }
        let by = rounds_beside(&row(&ms), "supdb", "supdb-nozpages");
        assert_eq!(by.len(), 3);
        assert!(by.iter().all(|f| (f - 2.0).abs() < 1e-9), "{by:?}");
    }

    /// What two rows share is counted over the arms the shares are of: one
    /// that prices a setting of its engine is in neither.
    #[test]
    fn cells_against_a_priced_setting_are_in_no_total() {
        let ms: Vec<_> = ["supdb", "lmdb", "rocksdb-tuned-smallbuffers"]
            .into_iter()
            .map(|arm| (arm, Durable, "read", "reads_per_s", 10_000, 1.0))
            .collect();
        let (numbered, mut ids) = (row(&ms), row(&ms));
        assert_eq!(band::beside(&numbered, &numbered).len(), 2, "the premise");
        assert_eq!(standing_beside(&numbered, &numbered).len(), 1);
        ids.keys = KeyShape::Ids;
        let of = std::slice::from_ref::<Row>;
        let (_, whole) = shapes(of(&numbered), of(&ids), of(&numbered)).unwrap();
        assert!(whole.contains("counted over the 1 cells"), "{whole}");
    }

    /// The cells are parted by which Supdb they are of, and an arm with no
    /// words is refused.
    #[test]
    fn which_supdb_a_cell_is_of_is_counted() {
        let (w, q) = ("read", "reads_per_s");
        let mut cells = cells_of(&[row(&[
            ("supdb", Durable, w, q, 10_000, 1.0),
            ("supdb", Durable, w, q, 30_000, 1.0),
            ("lmdb", Durable, w, q, 10_000, 1.0),
            ("lmdb", Durable, w, q, 30_000, 1.0),
            ("supdb-heldpartinplace", Memory, w, q, 10_000, 1.0),
            ("faster", Memory, w, q, 10_000, 1.0),
        ])]);
        let said = configured(&cells).unwrap();
        assert!(said.contains("\n| `supdb` | 2 | nothing"), "{said}");
        assert!(
            said.contains("\n| `supdb-heldpartinplace` | 1 | against FASTER"),
            "{said}"
        );
        let rows = |l: &&str| l.starts_with("| `");
        assert_eq!(said.lines().filter(rows).count(), 2, "{said}");
        cells[0].own = "supdb-new".into();
        assert!(configured(&cells).unwrap_err().contains("supdb-new"));
        for arm in OWN {
            cells[0].own = arm.into();
            assert!(configured(&cells).is_ok(), "{arm}");
        }
    }

    /// Every passage is written in its place and nothing else is touched: a
    /// page with its places empty, or with another passage in each, is
    /// written as the rows give it, and a place the rows give nothing for is
    /// emptied. A page with a place gone is refused.
    #[test]
    fn a_page_is_written_from_its_rows() {
        let (text, method) = (readme_for(), method_for());
        let (mut old, mut before) = (text.clone(), method.clone());
        for s in said_of(&text, here()).unwrap() {
            let page = match s.page {
                Page::Readme => &mut old,
                Page::Method => &mut before,
            };
            *page = page.replacen(&s.text, "Of 7 cells.\n\nAnd more.", 1);
        }
        assert!(old != text && before != method);
        assert!(!check(&old, &before, here()).unwrap().is_empty());
        let as_written = (text.clone(), method.clone());
        assert_eq!(written(&old, &before, here()).unwrap(), as_written);
        assert_eq!(written(&text, &method, here()).unwrap(), as_written);

        let stale = |t: &str| format!("{method}\n<!-- printed: gone -->{t}{CLOSES}\n");
        let (_, emptied) = written(&text, &stale("\n\n9 cells.\n\n"), here()).unwrap();
        assert_eq!(emptied, stale("\n\n"));

        let gone = text.replacen(&opens("what it loses"), "", 1);
        assert!(written(&gone, &method, here()).is_err());
        let w = wrong(&gone);
        assert!(
            w[0].starts_with("what it loses: the README has no place"),
            "{w:?}"
        );
        // A place that has lost its end runs into the next.
        let i = text.find(CLOSES).unwrap();
        let mut open = text.clone();
        open.replace_range(i..i + CLOSES.len(), "");
        assert!(wrong(&open)[0].contains("has no place for it"));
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
        let (text, whole) = said(&ids, &numbered).unwrap();
        assert_eq!(text, None, "it is of one engine of the three");
        assert_eq!(
            whole,
            "What the keys' shape changes is counted over the 1 cells that rows of both kinds hold \
             at the same commits, which are not the commits of the rows above. Supdb wins:\n\n\
             | Keys | LMDB |\n|---|---|\n| Numbered | 100% |\n| Random ids | 0% |"
        );
        // What the second layout is worth near the limit is said a shape at a
        // time, where both shapes' rows hold it.
        let near = |read: f64, scan: f64, keys| {
            let mut ms = vec![
                ("supdb", Durable, "read", "reads_per_s", 10_000_000, read),
                ("supdb", Durable, "scan", "entries_per_s", 10_000_000, scan),
            ];
            for (w, q) in [("read", "reads_per_s"), ("scan", "entries_per_s")] {
                ms.push(("supdb-nozpages", Durable, w, q, 10_000_000, 1.0));
                ms.push(("lmdb", Durable, w, q, 10_000_000, 1.0));
            }
            let mut r = row(&ms);
            r.machine.mem_limit_bytes = Some(1 << 30);
            r.keys = keys;
            r
        };
        let (dense, hashed) = (
            near(12.0, 11.0, KeyShape::Numbered),
            near(5.0, 8.0, KeyShape::Ids),
        );
        let (_, whole) = said(&hashed, &dense).unwrap();
        let worth = "\n\n| Keys | Point reads | Scans |\n|---|---|---|\n\
                     | Numbered | 12x (12 to 12) | 11x (11 to 11) |\n\
                     | Random ids | 5.00x (5.00 to 5.00) | 8.00x (8.00 to 8.00) |";
        assert!(whole.contains(worth), "{whole}");
        // And so is its lead there, the README's sentence by their shares.
        let leads = "over random ids:\n\n| | LMDB | RocksDB | FASTER |\n|---|---|---|---|\n\
                     | Point reads | 12x (12 to 12) and 5.0x (5.0 to 5.0) | - | - |\n\
                     | Scans of 100 entries | 11x (11 to 11) and 8.0x (8.0 to 8.0) | - | - |";
        assert!(whole.ends_with(leads), "{whole}");
        let (short, _) = leads_by_shape(of(&dense), of(&hashed)).unwrap();
        // The root of 5/12 times 8/11, and the two.
        assert!(
            short.contains("were 0.55x those") && short.contains("average, 0.42 to 0.73 ("),
            "{short}"
        );
        // One ahead over ids is named with the line it leads, a mix by its
        // letter.
        for (w, q, line) in [
            ("read", "reads_per_s", "the point reads"),
            ("mix100s-C", "ops_per_s", "mix C"),
        ] {
            let mut ahead = hashed.clone();
            let mut over = dense.clone();
            for (r, v) in [(&mut ahead, 4.0), (&mut over, 1.0)] {
                r.measurements.retain(|m| m.workload != w);
                let arms = [("supdb", Durable, w, q, 10_000_000, 1.0)];
                let other = [("lmdb", Durable, w, q, 10_000_000, v)];
                r.measurements.extend(row(&arms).measurements);
                r.measurements.extend(row(&other).measurements);
            }
            let (short, _) = leads_by_shape(of(&over), of(&ahead)).unwrap();
            let said = format!(" There LMDB leads {line}, Supdb at 0.25x (0.25 to 0.25) of its");
            assert!(short.contains(&said), "{said}\n{short}");
        }
        assert!(
            leads_by_shape(of(&numbered), of(&ids)).is_none(),
            "in memory"
        );
        let (_, same) = shapes(of(&numbered), of(&ids), of(&numbered)).unwrap();
        assert!(same.contains(" the same commits. Supdb wins:"), "{same}");
        assert!(said(&numbered, &numbered).is_err());
        assert!(said(&ids, &ids).is_err());
        // Two rows of ids that hold one cell: neither stands for the other.
        let twice = [ids.clone(), ids.clone()];
        let e = shapes(of(&table), &twice, of(&numbered)).unwrap_err();
        assert!(e.contains("two rows of one shape"), "{e}");
        let mut limited = numbered.clone();
        limited.machine.mem_limit_bytes = Some(1 << 30);
        assert!(said(&ids, &limited).unwrap_err().contains("share no cell"));
        let mut later = numbered.clone();
        later.sha = "another".into();
        assert!(said(&ids, &later)
            .unwrap_err()
            .contains("different commits"));
    }

    /// The README says what the keys' shape changes of rows taken on one
    /// processor and of every engine, by what they give and in no direction
    /// of its own; the method's table says how many cells are of two.
    #[test]
    fn the_keys_shape_is_said_of_one_processor_alone() {
        let of = |ours: f64, keys| {
            let (w, q, z) = ("read", "reads_per_s", 10_000);
            let mut r = row(&[
                ("supdb", Durable, w, q, z, ours),
                ("lmdb", Durable, w, q, z, 1.0),
                ("rocksdb-tuned", Durable, w, q, z, 1.0),
                ("supdb-heldpartinplace", Memory, w, q, z, ours),
                ("faster", Memory, w, q, z, 1.0),
                (
                    "rocksdb-tuned",
                    Durable,
                    crate::run::AUDIT_WORKLOAD,
                    "write_buffer_bytes",
                    z,
                    1e6,
                ),
            ]);
            r.keys = keys;
            r
        };
        let said = |i: &Row, n: &Row| {
            let of = std::slice::from_ref;
            shapes(of(n), of(i), of(n)).unwrap()
        };
        let share =
            |n: u8| format!("{n}% against RocksDB, {n}% against LMDB and {n}% against FASTER");
        for (i, n) in [(9.0, 0.1), (0.1, 9.0)] {
            let (ids, numbered) = (of(i, KeyShape::Ids), of(n, KeyShape::Numbered));
            let won = |x: f64| share(if x > 1.0 { 100 } else { 0 });
            let (short, whole) = said(&ids, &numbered);
            assert_eq!(
                short.unwrap(),
                format!(
                    "Over random ids Supdb wins {}, where numbered keys on the same processor, at \
                     the same commits, give {}.",
                    won(i),
                    won(n)
                )
            );
            assert!(!whole.contains("processors"), "{whole}");
            let mut there = numbered.clone();
            there.machine.cpu_model = "another".into();
            let (short, whole) = said(&ids, &there);
            assert_eq!(short, None);
            assert!(
                whole.contains(" For 3 of them the two rows were taken on different processors"),
                "{whole}"
            );
            // Two commits, one of them measured on two processors: the
            // sentence is of the other, and the table of both.
            let later = |r: &Row| {
                let mut r = r.clone();
                r.sha = "later".into();
                r
            };
            let (both, twice) = (
                [ids.clone(), later(&of(n, KeyShape::Ids))],
                [numbered.clone(), later(&there)],
            );
            let (short, whole) = shapes(&twice, &both, &twice).unwrap();
            assert!(short
                .unwrap()
                .contains(&format!("ids Supdb wins {},", won(i))));
            assert!(whole.contains("over the 6 cells"), "{whole}");
            assert!(whole.contains(" For 3 of them the two rows"), "{whole}");
        }
    }

    /// Rows of both shapes that one processor took put the sentence in the
    /// README.
    #[test]
    fn the_keys_shape_is_a_passage_of_the_readmes() {
        let named = read_named(&named_rows(), here()).unwrap();
        let rows = |key: &str| -> Vec<Row> { named[key].iter().map(|(_, r)| r.clone()).collect() };
        let numbered = rows("rows");
        let mut ids = numbered.clone();
        ids.iter_mut().for_each(|r| r.keys = KeyShape::Ids);
        let mut of = Beside {
            first: rows("first-version").remove(0),
            ids,
            numbered,
            band: rows("band"),
            held_out: None,
        };
        let what = "what the keys' shape changes";
        let on = |of: &Beside| {
            let said = said(&rows("rows"), of).unwrap();
            let at = said.iter().find(|s| s.what == what);
            at.map(|s| s.page == Page::Readme)
        };
        assert_eq!(on(&of), Some(true));
        for r in &mut of.ids {
            r.machine.cpu_model = "another".into();
        }
        assert_eq!(on(&of), None, "no one processor took both");
    }

    /// The bound on Supdb's cache is read in memory, over the rows that hold
    /// its arm, and compressed RocksDB apart from RocksDB under a limit.
    #[test]
    fn a_cache_as_large_and_compression_are_counted_apart() {
        let (w, q) = ("read", "reads_per_s");
        let audit = |arm, q, v| (arm, Durable, crate::run::AUDIT_WORKLOAD, q, 10_000, v);
        let buffer = |v| audit("rocksdb-tuned", "write_buffer_bytes", v);
        let free = row(&[
            ("supdb", Durable, w, q, 10_000, 3.0),
            ("supdb", Durable, w, q, 30_000, 3.0),
            ("supdb-cache256", Durable, w, q, 10_000, 3.0),
            ("supdb-cache256", Durable, w, q, 30_000, 1.0),
            ("rocksdb-tuned", Durable, w, q, 10_000, 2.0),
            ("rocksdb-tuned", Durable, w, q, 30_000, 2.0),
            buffer(464e3),
        ]);
        let mut bounded = row(&[
            ("supdb", Durable, w, q, 10_000, 3.0),
            ("supdb-cache256", Durable, w, q, 10_000, 3.0),
            ("rocksdb-tuned", Durable, w, q, 10_000, 9.0),
            ("rocksdb-tuned-lz4", Durable, w, q, 10_000, 1.0),
            buffer(32e6),
            audit("rocksdb-tuned-lz4", "write_buffer_bytes", 1e6),
        ]);
        bounded.machine.mem_limit_bytes = Some(1 << 30);
        let other = row(&[
            ("supdb", Durable, w, q, 10_000, 1.0),
            ("rocksdb-tuned", Durable, w, q, 10_000, 9.0),
            buffer(1e6),
        ]);
        let mut large = free.clone();
        large.machine.mem_total_kb = 16_473_128;
        let stored = |v| {
            row(&[("supdb", Durable, "load", "bytes_on_disk_per_byte", LARGE, v)])
                .measurements
                .remove(0)
        };
        large.measurements.push(stored(2.0));
        let (short, text) = settings(&[large.clone(), bounded.clone(), other]).unwrap();
        assert!(
            text.contains(
                " held to 256 MB, as RocksDB's is, it wins 1 of 2 durable rates and latencies \
                 against RocksDB in memory, and 2 of them as it opens."
            ),
            "{text}"
        );
        assert!(
            text.contains("it wins 0 of 1 cells against RocksDB uncompressed (its default, Snappy, is not linked here), and 1 of 1 against RocksDB with LZ4 at every level."),
            "{text}"
        );
        assert!(short.contains(", about 2 GB here and more than any of the stores in memory, and"));
        assert!(
            short.ends_with(
                " its block cache, 256 MB in the rows in memory, and has write buffers of 0.5 to \
                 32 MB, sized to the store."
            ),
            "{short}"
        );
        // The two counts are of the same cells: one that either has no
        // verdict of, as a tail of a rep of too few commits, is in neither.
        let tail = |commits| {
            let (w, q, n) = ("load-put", "commit_p99_us", 10_000);
            row(&[
                ("supdb", Durable, w, q, n, 1.0),
                ("supdb", Durable, w, "commits", n, commits),
                ("supdb-cache256", Durable, w, q, n, 1.0),
                ("supdb-cache256", Durable, w, "commits", n, 100.0),
                ("rocksdb-tuned", Durable, w, q, n, 2.0),
                ("rocksdb-tuned", Durable, w, "commits", n, 100.0),
            ])
            .measurements
        };
        for (commits, said) in [
            (100.0, " wins 2 of 3 durable rates and latencies"),
            (90.0, " wins 1 of 2 durable rates and latencies"),
        ] {
            let mut with = large.clone();
            with.measurements.extend(tail(commits));
            let (_, text) = settings(&[with]).unwrap();
            assert!(text.contains(said), "{commits}: {text}");
        }
        let mut fewer = large.clone();
        fewer
            .measurements
            .retain(|m| m.arm != "supdb-cache256" || m.size == Some(30_000));
        let (_, text) = settings(&[fewer]).unwrap();
        let one =
            " wins 0 of 1 durable rates and latencies against RocksDB in memory, and 1 of them ";
        assert!(text.contains(one), "{text}");
        let mut none = large.clone();
        none.measurements.retain(|m| m.arm != "supdb-cache256");
        let e = settings(&[none]).unwrap_err();
        assert_eq!(e, "no cell of a bounded cache's and of the default's");
        // A store larger than the cache starts is not less than it.
        large.measurements.push(stored(20.0));
        let (short, _) = settings(&[large.clone()]).unwrap();
        assert!(short.contains(", about 2 GB here, and grows"), "{short}");
        assert!(settings(&[bounded]).is_err());
        // A cache a third of the memory is one, and Supdb's is then not held
        // to the same; two sizes in memory are no sentence, a row from before
        // the size was recorded being one of 256 MB.
        let third = 16_473_128.0 * 1024.0 / 3.0;
        let mut theirs = large.clone();
        let add = row(&[audit("rocksdb-tuned", "block_cache_bytes", third)]);
        theirs.measurements.extend(add.measurements);
        let (short, text) = settings(&[theirs.clone()]).unwrap();
        assert!(short.contains("cache, a third of the machine's memory in the rows"));
        assert!(text.contains(" held to 256 MB, it wins"), "{text}");
        theirs.measurements.last_mut().unwrap().samples = vec![f64::from(1 << 30)];
        let (short, _) = settings(&[theirs.clone()]).unwrap();
        assert!(short.contains("cache, 1024 MB in the rows"), "{short}");
        let e = settings(&[theirs, large]).unwrap_err();
        assert!(e.contains("two sizes of block cache"), "{e}");
    }

    /// Which RocksDB is counted is read from the rows: the buffers it ships
    /// with, or ones sized to the store, never both under one name, and never
    /// from a row that does not say.
    #[test]
    fn the_write_buffers_counted_are_the_rows() {
        let of = |arm: &str, mib: f64| {
            let audit = crate::run::AUDIT_WORKLOAD;
            let q = "write_buffer_bytes";
            row(&[(arm, Durable, audit, q, 10_000, mib * f64::from(1 << 20))])
        };
        let (shipped, sized) = (of("rocksdb-tuned", 64.0), of("rocksdb-tuned", 1.0));
        let lz4 = of("rocksdb-tuned-lz4", 64.0);
        assert_eq!(
            write_buffers(&[shipped.clone(), lz4.clone()]).unwrap(),
            "the write buffers it ships with, 64 MiB"
        );
        assert_eq!(
            write_buffers(std::slice::from_ref(&sized)).unwrap(),
            "write buffers of 1.0 to 1.0 MB, sized to the store"
        );
        let e = write_buffers(&[sized.clone(), lz4]).unwrap_err();
        assert!(e.contains("two kinds"), "{e}");
        let silent = row(&[("rocksdb-tuned", Durable, "read", "reads_per_s", 10_000, 1.0)]);
        let e = write_buffers(&[shipped.clone(), silent.clone()]).unwrap_err();
        assert!(e.contains("does not say"), "{e}");

        // Nor does another arm of the row say it for one that is silent.
        let mut half = silent.clone();
        half.measurements
            .extend(of("rocksdb-tuned-lz4", 64.0).measurements);
        let e = write_buffers(&[half]).unwrap_err();
        assert!(e.contains("does not say"), "{e}");

        // The rows the keys' shapes are read from say how theirs was opened
        // where it was not alike, and two commits' rows are said for them.
        let above = std::slice::from_ref(&sized);
        assert_eq!(opened_then(above, &[&sized]).unwrap(), None);
        let how = opened_then(above, &[&shipped]).unwrap().unwrap();
        assert!(how.ends_with(": with the write buffers it ships with, 64 MiB."));
        let mut old = silent;
        old.sha = "of another commit".into();
        assert!(opened_then(above, &[&old]).is_err());
        // A row that holds no RocksDB has none to say it of.
        let mut other = row(&[("faster", Memory, "read", "reads_per_s", 10_000, 1.0)]);
        other.sha = "of another commit".into();
        assert_eq!(opened_then(above, &[&sized, &other]).unwrap(), None);
        assert_eq!(opened_then(above, &[&other]).unwrap(), None);
        let mut third = row(&[(
            "rocksdb-tuned",
            Durable,
            crate::run::AUDIT_WORKLOAD,
            "block_cache_bytes",
            10_000,
            f64::from(1 << 30),
        )]);
        third.machine.mem_total_kb = 3 << 20;
        let cache = cache_in_memory(&[third.clone(), other]).unwrap();
        assert_eq!(cache, "a third of the machine's memory");
        // One that holds it and does not say has what a row had before any did.
        assert!(cache_in_memory(&[third, old.clone()]).is_err());
        old.sha = "5488cd3c".into();
        let how = opened_then(above, &[&old]).unwrap().unwrap();
        assert!(how.contains("four write buffers of 128 MiB"), "{how}");
    }

    /// An arm that prices the buffers is of another size than the arm that is
    /// counted, and neither makes two of the RocksDB nor is asked for its own.
    #[test]
    fn the_buffers_of_an_arm_that_prices_them_are_not_the_counted_ones() {
        let audit = crate::run::AUDIT_WORKLOAD;
        let of = |arm, bytes| (arm, Durable, audit, "write_buffer_bytes", 10_000, bytes);
        let silent = |arm| (arm, Durable, "read", "reads_per_s", 10_000, 1.0);
        let r = row(&[
            of("rocksdb-tuned", f64::from(64 << 20)),
            of("rocksdb-tuned-smallbuffers", 1e6),
            silent("rocksdb-tuned-nosync-smallbuffers"),
        ]);
        let shipped = "the write buffers it ships with, 64 MiB";
        assert_eq!(write_buffers(&[r]).unwrap(), shipped);
    }

    /// A row that offers its updates at a rate has its reads beside a writer
    /// from the passes at a rate, and no line for the updates.
    #[test]
    fn reads_beside_a_writer_are_of_the_rate_offered_where_a_row_offers_one() {
        let rate = |arm, w, q, v| (arm, Durable, w, q, 10_000, v);
        let mut ms = Vec::new();
        for (arm, free, paced) in [
            ("supdb", 90.0, 6.0),
            ("supdb-nozpages", 1.0, 3.0),
            ("lmdb", 1.0, 2.0),
        ] {
            ms.push(rate(arm, "beside-rewrite", "reads_per_s", free));
            ms.push(rate(arm, "beside-rewrite", "updates_per_s", free));
            ms.push(rate(arm, "beside-10k", "reads_per_s", paced));
            ms.push(rate(arm, "beside-10k", "updates_per_s", 1e4));
        }
        for arm in ["supdb", "supdb-nocache"] {
            ms.push(rate(arm, "scan-lag", "entries_per_s_lag10pct", 1.0));
        }
        let r = [row(&ms)];
        let said = [factors(&r).unwrap(), selection(&r).unwrap()];
        assert!(said[0].contains("\n| Reads beside updates at a rate | 3.0x (3.0 to 3.0) |"));
        assert!(said[1].contains(
            "| The second layout | Reads beside updates at a rate | 2.00x (2.00 to 2.00) |"
        ));
        for s in said {
            assert!(!s.contains("Updates beside a reader"), "{s}");
            assert!(!s.contains("Reads beside a writer"), "{s}");
        }
        // And of a pass by the name it has had since, where none is offered.
        let old = [row(&ms
            .into_iter()
            .filter(|m| m.2 != "beside-10k")
            .collect::<Vec<_>>())];
        let s = factors(&old).unwrap();
        assert!(
            s.contains("| Reads beside a writer | 90x (90 to 90) |"),
            "{s}"
        );
        assert!(
            s.contains("| Updates beside a reader | 90x (90 to 90) |"),
            "{s}"
        );
    }

    /// What the rows leave out is said until a row holds it.
    #[test]
    fn what_the_rows_leave_out_is_said_until_a_row_holds_it() {
        let at = |arm, w| (arm, Durable, w, "ops_per_s", 10_000, 1.0);
        let of = |ms: &[_]| gaps(&[row(ms)], None).unwrap();
        let (several, waits, held) = ("Several threads", "completed before", "held-out");
        let faster = [at("faster", "threads-A"), at("supdb", "heldout")];
        let text = of(&faster).unwrap();
        for want in [several, waits, held] {
            assert!(text.contains(want), "{want}: {text}");
        }
        let both = [
            &faster[..],
            &[at("lmdb", "threads-A"), at("lmdb", "heldout")],
        ]
        .concat();
        let text = of(&both).unwrap();
        assert!(!text.contains(several) && !text.contains(held), "{text}");
        assert!(text.contains(waits), "{text}");
        assert!(text.ends_with("(../ROADMAP.md#evidence)."), "{text}");
        assert_eq!(of(&both[2..]), None);
        // A writer at each engine's own pace is said to be, until a row
        // offers a rate; a row with no writer has nothing to say of one.
        let own = [at("lmdb", "beside"), at("lmdb", "heldout")];
        let text = of(&own).unwrap();
        assert!(text.contains("different numbers of updates"), "{text}");
        assert_eq!(of(&[own[0], own[1], at("lmdb", "beside-10k")]), None);
    }

    /// Where a row offers rates, the times of a reader beside a writer at its
    /// own speed are told with what they would count; what is a cell there
    /// already, the bytes the writer's device wrote, is not.
    #[test]
    fn a_writer_at_its_own_speed_is_told_by_what_it_would_count() {
        let mut ms = Vec::new();
        for (arm, reads, updates, paced) in [("supdb", 1.0, 2.0, 2.0), ("lmdb", 3.0, 1.0, 1.0)] {
            let w = crate::run::BESIDE_WORKLOAD;
            ms.push((arm, Durable, w, "reads_per_s", 10_000, reads));
            ms.push((arm, Durable, w, "updates_per_s", 10_000, updates));
            ms.push((arm, Durable, w, "device_bytes_per_byte", 10_000, 1.0));
            ms.push((arm, Durable, "beside-10k", "reads_per_s", 10_000, paced));
        }
        assert_eq!(beside_unpaced(&[row(&ms)]), (1, 2));
        let text = gaps(&[row(&ms)], None).unwrap().unwrap();
        assert!(
            text.contains("counted, they would be 2 cells more, 1 of them lost."),
            "{text}"
        );
        ms.retain(|m| m.2 != "beside-10k");
        assert_eq!(beside_unpaced(&[row(&ms)]), (0, 0), "they are cells there");
    }

    /// The held-out workload is told by the counts of the row that holds it,
    /// of no other workload of that row's.
    #[test]
    fn the_held_out_workload_is_told_by_its_own_row() {
        let counted = row(&[("supdb", Durable, "read", "reads_per_s", 10_000, 1.0)]);
        let of = |ours: [f64; 2]| {
            let mut ms = Vec::new();
            for (size, v) in [10_000, 300_000].into_iter().zip(ours) {
                ms.push(("supdb", Durable, "heldout", "ops_per_s", size, v));
                ms.push(("lmdb", Durable, "heldout", "ops_per_s", size, 2.0));
            }
            ms.push(("supdb", Durable, "read", "reads_per_s", 10_000, 1.0));
            ms.push(("lmdb", Durable, "read", "reads_per_s", 10_000, 9.0));
            let held = row(&ms);
            gaps(std::slice::from_ref(&counted), Some(&held))
                .unwrap()
                .unwrap()
        };
        let text = of([4.0, 1.0]);
        assert!(
            text.contains(
                "which no default was chosen on. It is in no count here. Of its 2 cells at 10K to \
                 300K keys, in a row of its own, 1 won and 1 lost."
            ),
            "{text}"
        );
        assert!(of([4.0, 4.0]).contains(", 2 won."), "{}", of([4.0, 4.0]));
        let none = gaps(std::slice::from_ref(&counted), Some(&counted));
        assert!(none.unwrap_err().contains("holds no held-out workload"));
    }

    /// Each kind of rate FASTER leads in is named with its place, by a cell's
    /// own margin, the farthest behind first; its latencies and bytes are not
    /// among them.
    #[test]
    fn what_faster_leads_in_is_named() {
        let (own, f) = ("supdb-heldpartinplace", "faster");
        let pair = |w, q, size, ours: f64| {
            [
                (own, Memory, w, q, size, ours),
                (f, Memory, w, q, size, 1.0),
            ]
        };
        let free = [
            pair("read", "reads_per_s", 10_000, 0.5),
            pair("read", "reads_per_s_3t", 10_000, 0.5),
            pair("load", "ops_per_s", 10_000, 0.25),
            pair("mix100s-A", "ops_per_s", 10_000, 0.97),
            pair("beside-rewrite", "updates_per_s", 10_000, 0.4),
            pair("scan-lag", "updates_per_s_upd1pct", 10_000, 0.45),
            pair("beside-rewrite", "p99_us", 10_000, 9.0),
            pair("load", "device_bytes_per_byte", 10_000, 9.0),
        ]
        .concat();
        let mut under = row(&pair("read", "reads_per_s", 3_000_000, 2.0));
        under.machine.mem_limit_bytes = Some(1 << 30);
        let text = led_by_faster(&[row(&free), under]).unwrap().unwrap();
        assert!(
            text.ends_with(
                "\n- In memory, 4 of 5: in the ordered load, 0.25x (0.25 to 0.25); while one thread \
                 reads and another updates, update rate, 0.40x (0.40 to 0.40); in bursts of updates, \
                 0.45x (0.45 to 0.45); in point reads, 0.50x (0.50 to 0.50).\n\
                 - At 3M keys under a memory limit, 0 of 1."
            ),
            "{text}"
        );
        let none = [("supdb", Durable, "read", "reads_per_s", 10_000, 1.0)];
        assert_eq!(led_by_faster(&[row(&none)]).unwrap(), None);
    }

    /// The bytes won from FASTER in stores its whole pages are larger than are
    /// counted, and those of a larger store and its rates are not.
    #[test]
    fn what_fasters_whole_pages_decide_is_told() {
        let (own, f) = ("supdb-heldpartinplace", "faster");
        let at = |w, q, size, ours, theirs| {
            [
                (own, Memory, w, q, size, ours),
                (f, Memory, w, q, size, theirs),
            ]
        };
        let bytes = "device_bytes_per_byte";
        let ms = [
            at("load", bytes, 10_000, 1.0, 9.0),
            at("load", bytes, 300_000, 1.0, 2.0),
            at("load", bytes, 1_000_000, 1.0, 2.0),
            at("load-shuffled", bytes, 10_000, 9.0, 1.0),
            at("read", "reads_per_s", 10_000, 9.0, 1.0),
        ]
        .concat();
        let text = whole_pages(&[row(&ms)]);
        assert!(
            text.contains("the records of a store of 300K keys take. 2 of the 4 cells won from it"),
            "{text}"
        );
        assert_eq!(whole_pages(&[row(&ms[6..])]), "");
    }

    /// Each of RocksDB's configurations has a column, those in no count too,
    /// of the commits that are synced; and one that is ahead where the one
    /// counted is not is named beside the README's tables.
    #[test]
    fn every_rocksdb_run_is_tabled_and_one_ahead_is_named() {
        let read = |arm, g, v| (arm, g, "read", "reads_per_s", 10_000, v);
        let open = |arm, v| (arm, Durable, "recover", "open_ms", 10_000, v);
        let mut r = row(&[
            read("supdb", Durable, 8.0),
            read("rocksdb-tuned-memtable", Durable, 1.0),
            read("rocksdb-tuned", Durable, 2.0),
            read("rocksdb-tuned-smallbuffers", Durable, 4.0),
            read("supdb-nosync", Guarantee::Buffered, 8.0),
            read(
                "rocksdb-tuned-nosync-smallbuffers",
                Guarantee::Buffered,
                80.0,
            ),
            open("supdb", 2.0),
            open("rocksdb-tuned-memtable", 4.0),
            open("rocksdb-tuned-smallbuffers", 1.0),
        ]);
        r.rocksdb_keeps = true;
        let text = rocksdbs(std::slice::from_ref(&r)).unwrap();
        for want in [
            "| In memory, 10K keys | Its last writes kept in memory | Flushed after a load | Write \
             buffers sized to the store |",
            "| Point reads | 8.0x (8.0 to 8.0) | 4.0x (4.0 to 4.0) | 2.0x (2.0 to 2.0) |",
            "| Open after a kill, files cached | 2.0x (2.0 to 2.0) | not run | 0.50x (0.50 to 0.50) |",
        ] {
            assert!(text.contains(want), "{want}\nis not in\n{text}");
        }
        assert_eq!(
            turned_by_another(std::slice::from_ref(&r)),
            ["the open after a kill in memory, 0.50x (0.50 to 0.50) with write buffers sized to \
              the store"]
        );
        // Ahead where the one that is counted is ahead too is no other story.
        for m in &mut r.measurements {
            if m.arm == "rocksdb-tuned-memtable" && m.quantity == "open_ms" {
                m.samples = vec![1.0; 3];
            }
        }
        assert_eq!(turned_by_another(&[r]), Vec::<String>::new());
    }

    /// How many processors a load or a mix kept busy is told by engine, of the
    /// stores in memory, by its time over the pass's own.
    #[test]
    fn the_processors_a_pass_kept_busy_are_told() {
        let at = |arm, g, w, rate, us| {
            [
                (arm, g, w, "ops_per_s", 10_000, rate),
                (arm, g, w, "cpu_us_per_op", 10_000, us),
            ]
        };
        let ms = [
            at("supdb", Durable, "load", 1e6, 1.5),
            at("supdb", Durable, "mix100s-A", 1e6, 2.5),
            at("supdb", Durable, "load-shuffled", 1e6, 2.0),
            at("faster", Memory, "load", 2e6, 0.25),
            // No pass of one thread that writes, and an arm in no table.
            at("supdb", Durable, "read", 1e6, 9.0),
            at("supdb-nocache", Durable, "load", 1e6, 9.0),
        ]
        .concat();
        let text = processors(&[row(&ms)]);
        assert!(
            text.ends_with("kept busy were 1.5 to 2.5 in Supdb and 0.5 in FASTER."),
            "{text}"
        );
        let mut under = row(&ms);
        under.machine.mem_limit_bytes = Some(1 << 30);
        assert_eq!(processors(&[under]), "");
    }

    /// What a sync reaches is told by how the stores were mounted, and rows of
    /// two kinds of storage are refused.
    #[test]
    fn what_a_sync_reaches_is_told_by_the_mount() {
        let on = |mount: Option<&str>, cache: Option<&str>| {
            let mut r = row(&[("supdb", Durable, "read", "reads_per_s", 10_000, 1.0)]);
            r.machine.filesystem = mount.map(String::from);
            r.machine.write_cache = cache.map(String::from);
            r
        };
        let back = Some("write back");
        let bare = storage(&[on(Some("ext4 rw,nobarrier"), back)])
            .unwrap()
            .unwrap();
        assert!(
            !bare.asks && bare.words.contains("asks for no flush"),
            "{}",
            bare.words
        );
        let flushed = storage(&[on(Some("ext4 rw,relatime"), back)])
            .unwrap()
            .unwrap();
        assert!(flushed.asks && flushed.words.contains("and to flush its cache"));
        assert!(storage(&[on(None, None)]).unwrap().is_none());
        let two = [
            on(Some("ext4 rw,nobarrier"), back),
            on(Some("ext4 rw"), back),
        ];
        assert!(storage(&two).is_err());
    }

    /// A comparator of the roster that no row holds is said to be missing,
    /// until one does.
    #[test]
    fn a_comparator_no_row_holds_is_named_until_one_does() {
        let all: Vec<_> = crate::engines::ARMS_EVERYWHERE
            .into_iter()
            .filter(|a| cells::COMPARATORS.contains(a))
            .map(|a| (a, Durable, "read", "reads_per_s_1t", 10_000, 1.0))
            .collect();
        let buffered = |gone: &[&str], buffer: Option<[f64; 2]>| {
            let of: Vec<_> = all
                .iter()
                .copied()
                .filter(|m| !gone.contains(&m.0))
                .collect();
            let mut r = row(&of);
            r.rocksdb_keeps = true;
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
            r.opened = vec![("faster".into(), "pages of 2 MiB".into())];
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
             memory, which these rows are too old to hold. Nor do they hold the HyperClockCache, \
             the `bytes_per_sync` and the recycled log it now opens RocksDB with. Today's settings \
             read faster on several threads and load in random order slower \
             ([each](ARMS.md#rocksdbs-settings))."
        );
        assert!(buffered(&[], None).is_err(), "buffers no row says");
        // FASTER on the kernel's own pages is said, and of two sizes refused.
        let of = |pages: Option<&str>| {
            let mut r = row(&all);
            let tuned = r.measurements.iter().find(|m| m.arm == "rocksdb-tuned");
            let shipped = Measurement {
                workload: crate::run::AUDIT_WORKLOAD.into(),
                quantity: "write_buffer_bytes".into(),
                samples: vec![67_108_864.0; 2],
                ..tuned.unwrap().clone()
            };
            r.measurements.push(shipped);
            r.opened = (pages.iter())
                .map(|p| ("faster".into(), p.to_string()))
                .collect();
            r
        };
        let says =
            |rows: &[Row]| absent(rows).map(|s| s.is_some_and(|s| s.contains("of 4 KiB; on")));
        assert_eq!(says(&[of(None), of(None)]), Ok(true));
        assert_eq!(says(&[of(Some("the kernel's pages"))]), Ok(true));
        assert_eq!(says(&[of(Some("pages of 2 MiB"))]), Ok(false));
        assert!(says(&[of(None), of(Some("pages of 2 MiB"))]).is_err());
        // A rate whose window held the clock is said, and of any row.
        let clocked = |quantity: &str| {
            let mut r = of(Some("pages of 2 MiB"));
            for m in r.measurements.iter_mut().filter(|m| m.workload == "read") {
                m.quantity = quantity.into();
            }
            r
        };
        let said = |rows: &[Row]| {
            absent(rows)
                .unwrap()
                .is_some_and(|s| s.contains("the clock"))
        };
        assert!(!said(&[clocked("reads_per_s_1t")]));
        assert!(said(&[clocked("reads_per_s_1t"), clocked("reads_per_s")]));
    }

    /// The bytes RocksDB allocated ahead are taken off the rows that counted
    /// them: a cell they alone kept from being lost is told, in both
    /// guarantees, and none of a row that leaves them out, nor one another
    /// comparator's bytes decide.
    #[test]
    fn the_cells_rocksdbs_allocation_decides_are_told() {
        let q = "bytes_on_disk_per_byte";
        let ahead = f64::from(4 << 20) / (10_000.0 * 116.0);
        let of = |own: f64, rocksdb: f64, lmdb: f64| {
            row(&[
                ("supdb", Durable, "load", q, 10_000, own),
                ("rocksdb-tuned", Durable, "load", q, 10_000, rocksdb),
                ("lmdb", Durable, "load", q, 10_000, lmdb),
                ("supdb-nosync", Guarantee::Buffered, "load", q, 10_000, own),
                (
                    "rocksdb-tuned-nosync",
                    Guarantee::Buffered,
                    "load",
                    q,
                    10_000,
                    rocksdb,
                ),
            ])
        };
        let two = of(1.3, 1.0 + ahead, 1.0 + ahead);
        assert_eq!(by_what_it_allocated(&[two.clone(), two.clone()]), 4);
        assert!(allocated(std::slice::from_ref(&two)).contains("ahead in 2 more cells"));
        // Lost already, or won without them too.
        assert_eq!(
            by_what_it_allocated(&[of(ahead + 1.0, ahead + 0.5, 9.0)]),
            0
        );
        assert_eq!(by_what_it_allocated(&[of(1.3, 2.0 + ahead, 9.0)]), 0);
        // Under a limit the same RocksDB stands whatever the day.
        let mut new = two;
        new.machine.mem_limit_bytes = Some(1 << 30);
        assert_eq!(by_what_it_allocated(std::slice::from_ref(&new)), 2);
        new.utc = HELD_BYTES_FROM.into();
        assert_eq!(by_what_it_allocated(std::slice::from_ref(&new)), 0);
        assert_eq!(allocated(&[new]), "");
    }

    #[test]
    fn the_bytes_written_are_said_to_be_the_ordered_loads_while_no_other_is_counted() {
        let of = |workloads: &[&'static str]| {
            let of = workloads.iter();
            let of = of.map(|w| ("supdb", Durable, *w, "device_bytes_per_byte", 10_000, 1.0));
            written_of(&[row(&of.collect::<Vec<_>>())])
        };
        assert!(of(&["load"]).contains("the only one"));
        assert_eq!(of(&["load", "load-shuffled"]), "");
        assert_eq!(of(&["load-shuffled"]), "");
        assert_eq!(of(&[]), "");
    }

    /// A row under a limit says so of a RocksDB that stands and was opened
    /// with no retired log to write over, or does not say; one in memory, one
    /// that kept one, and an arm that prices a setting do not.
    #[test]
    fn rocksdbs_new_logs_under_a_limit_are_told() {
        let of = |limit, opened: &[(&str, &str)]| {
            let all = [
                "rocksdb-tuned",
                "rocksdb-tuned-lz4",
                "rocksdb-tuned-smallbuffers",
            ];
            let mut r = row(&all.map(|a| (a, Durable, "load", "ops_per_s", 10_000, 1.0)));
            r.machine.mem_limit_bytes = limit;
            let own = |(a, how): &(&str, &str)| (a.to_string(), how.to_string());
            r.opened = opened.iter().map(own).collect();
            new_logs_under_a_limit(&r)
        };
        let limit = Some(1 << 30);
        let one = "a=2; recycle_log_file_num=1; b=3";
        let (tuned, lz4) = ("rocksdb-tuned", "rocksdb-tuned-lz4");
        assert!(of(limit, &[]));
        assert!(!of(None, &[]));
        assert!(!of(limit, &[(tuned, one), (lz4, one)]));
        assert!(of(limit, &[(tuned, one)]));
        assert!(of(
            limit,
            &[(tuned, one), (lz4, "a=2; recycle_log_file_num=16")]
        ));
        // One that syncs nothing keeps none by design (`engines::rocks_said`).
        let mut r = row(&[(
            "rocksdb-tuned-nosync",
            Guarantee::Buffered,
            "load",
            "ops_per_s",
            10_000,
            1.0,
        )]);
        r.machine.mem_limit_bytes = limit;
        assert!(!new_logs_under_a_limit(&r));
    }

    /// A row from before every store was read through says so of FASTER's
    /// bursts, and one that holds none, or is newer, does not.
    #[test]
    fn fasters_bursts_from_before_the_read_through_are_told() {
        let of = |workload, utc: &str| {
            let mut r = row(&[("faster", Memory, workload, "updates_per_s", 10_000, 1.0)]);
            r.utc = utc.into();
            r.opened = vec![("faster".into(), "pages of 2 MiB".into())];
            // The arms this row lacks are not what is asked about.
            let one = r.measurements[0].clone();
            r.measurements
                .extend(crate::engines::ARMS_EVERYWHERE.iter().map(|a| Measurement {
                    arm: a.to_string(),
                    workload: "audit".into(),
                    ..one.clone()
                }));
            r
        };
        let said = |r: Row| {
            let mut r = r;
            let shipped = Measurement {
                arm: "rocksdb-tuned".into(),
                workload: crate::run::AUDIT_WORKLOAD.into(),
                quantity: "write_buffer_bytes".into(),
                samples: vec![67_108_864.0; 3],
                ..r.measurements[0].clone()
            };
            r.measurements.push(shipped);
            let all = absent(&[r]).unwrap().unwrap_or_default();
            all.contains("Its bursts of updates came with no read of the store first")
        };
        assert!(said(of("scan-lag", "20261224T045043Z")));
        assert!(!said(of("scan-lag", READ_THROUGH_FROM)));
        assert!(!said(of("read", "20261224T045043Z")));
    }

    /// A run cut by what a commit survives has a row of the buffered arms
    /// alone, which records its RocksDB's settings by the arm it holds.
    #[test]
    fn a_row_of_the_buffered_arms_says_how_its_rocksdb_was_opened() {
        let audit = crate::run::AUDIT_WORKLOAD;
        let third = f64::from(1 << 30);
        let of = |arms: &[(&str, Guarantee)]| {
            let all: Vec<_> = arms
                .iter()
                .flat_map(|&(a, g)| {
                    [
                        (a, g, "read", "reads_per_s", 10_000, 1.0),
                        (a, g, audit, "block_cache_bytes", 10_000, third),
                        (a, g, audit, "write_buffer_bytes", 10_000, 67_108_864.0),
                    ]
                })
                .collect();
            let mut r = row(&all);
            r.machine.mem_total_kb = 3 << 20;
            r.rocksdb_keeps = true;
            r.sha = "of another commit".into();
            r
        };
        let durable = ("rocksdb-tuned-memtable", Durable);
        let buffered = ("rocksdb-tuned-nosync-memtable", Guarantee::Buffered);
        let cut = [of(&[durable, buffered]), of(&[durable]), of(&[buffered])];
        assert_eq!(
            cache_in_memory(&cut).as_deref(),
            Ok("a third of the machine's memory")
        );
        assert_eq!(opened_then(&cut, &[&cut[2]]), Ok(None));
        // One that records nothing is still told of.
        let mut silent = cut[2].clone();
        silent.measurements.retain(|m| m.workload != audit);
        assert!(cache_in_memory(&[cut[0].clone(), silent.clone()]).is_err());
        assert!(opened_then(&cut, &[&silent]).is_err());
    }

    /// A named row that holds no RocksDB beside another comparator is refused
    /// though another named row holds it, and so is one short of its reps; one
    /// of a guarantee alone is whole.
    #[test]
    fn a_named_row_that_lacks_what_it_should_hold_is_refused() {
        let dir = std::env::temp_dir().join(format!("supdb-readme-named-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let of = |arms: &[&'static str]| {
            let cell = |a: &&'static str| (*a, Durable, "read", "reads_per_s", 10_000, 1.0);
            let mut r = row(&arms.iter().map(cell).collect::<Vec<_>>());
            r.pass_limit_secs = None;
            r
        };
        let whole = of(&["lmdb", "rocksdb-tuned"]);
        let without = of(&["lmdb"]);
        let mut short = whole.clone();
        let mut asked = crate::row::Asked {
            bottom: 10_000,
            top: 10_000,
            reps: 3,
        };
        short.asked = Some(asked);
        let named = |second: &Row| {
            let mut text = String::new();
            for (i, r) in [&whole, second].into_iter().enumerate() {
                let json = serde_json::to_string(r).unwrap();
                std::fs::write(dir.join(format!("{i}.json")), json).unwrap();
            }
            for key in ["rows", "ids", "numbered", "first-version", "band"] {
                let of = if key == "rows" {
                    "0.json 1.json"
                } else {
                    "0.json"
                };
                let _ = writeln!(text, "<!-- {key}: {of} -->");
            }
            read_named(&text, &dir).map(|n| n["rows"].len())
        };
        assert_eq!(named(&whole), Ok(2));
        assert_eq!(named(&short), Ok(2));
        let why = named(&without).unwrap_err();
        assert!(why.contains("holds no rocksdb-tuned, which"), "{why}");
        asked.reps = 4;
        short.asked = Some(asked);
        let why = named(&short).unwrap_err();
        assert!(
            why.contains("what its run was asked for: 10000 keys: 3 of the 4"),
            "{why}"
        );
        let why = named(&of(&["rocksdb-tuned"])).unwrap_err();
        assert!(why.contains("holds no LMDB that syncs"), "{why}");
        let mut killed = whole.clone();
        killed.killed = vec![crate::row::Kill {
            arm: "lmdb".into(),
            size: 10_000,
            rep: 1,
            after_phase: None,
            rss_bytes: None,
            cache_bytes: None,
            shared_bytes: None,
            utc: String::new(),
            retaken: true,
            memory: false,
        }];
        let why = named(&killed).unwrap_err();
        assert!(
            why.contains("KILLED: 1 pass killed under the bound (lmdb at rep 1 of 10000"),
            "{why}"
        );
        // The first version's row alone may have been run with a limit.
        let mut limited = whole.clone();
        limited.pass_limit_secs = Some(5.0);
        let why = named(&limited).unwrap_err();
        assert!(
            why.contains("LIMITED: the mixes ran under a limit of 5 s"),
            "{why}"
        );
        std::fs::write(dir.join("2.json"), serde_json::to_string(&limited).unwrap()).unwrap();
        let text = ["rows", "ids", "numbered", "first-version", "band"].map(|key| {
            let of = if key == "first-version" { "2" } else { "0" };
            format!("<!-- {key}: {of}.json -->\n")
        });
        assert!(read_named(&text.concat(), &dir).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Rows of a day when another RocksDB stood, with none of it, are refused
    /// by the arm they lack and the row.
    #[test]
    fn rows_without_the_rocksdb_that_stands_are_refused_by_its_name() {
        let mut r = row(&[
            ("supdb", Durable, "read", "reads_per_s", 10_000, 2.0),
            ("lmdb", Durable, "read", "reads_per_s", 10_000, 1.0),
        ]);
        r.rocksdb_keeps = true;
        let mut faster = r.measurements[0].clone();
        faster.arm = "faster".into();
        let stands = |a: &&str| a.starts_with("rocksdb");
        for a in crate::engines::ARMS_EVERYWHERE
            .iter()
            .filter(|a| !stands(a))
        {
            faster.arm = a.to_string();
            r.measurements.push(faster.clone());
        }
        let why = absent(&[r]).unwrap_err();
        assert!(
            why.contains("no rocksdb-tuned-memtable, which stands for RocksDB"),
            "{why}"
        );
    }

    /// Rows of two tuned RocksDBs, one with write buffers of the store's size
    /// and one with its own, are refused: no one sentence is true of both.
    #[test]
    fn rows_of_two_tuned_rocksdbs_are_refused() {
        let of = |buffer: f64| {
            let all: Vec<_> = crate::engines::ARMS_EVERYWHERE
                .into_iter()
                .filter(|a| engine_in(&row(&[]), a).is_some())
                .map(|a| (a, Durable, "read", "reads_per_s", 10_000, 1.0))
                .collect();
            let mut r = row(&all);
            let tuned = |m: &&Measurement| m.arm == "rocksdb-tuned";
            let one = r.measurements.iter().find(tuned).unwrap().clone();
            r.measurements.push(Measurement {
                workload: crate::run::AUDIT_WORKLOAD.into(),
                quantity: "write_buffer_bytes".into(),
                samples: vec![buffer; 2],
                ..one
            });
            r
        };
        let (small, own) = (464_000.0, 67_108_864.0);
        let said = |rows: &[Row]| absent(rows).err();
        let two = "the rows' tuned RocksDB is two configurations";
        assert_eq!(said(&[of(small), of(own)]).as_deref(), Some(two));
        assert_eq!(said(&[of(small), of(small)]), None);
        assert_eq!(said(&[of(own), of(own)]), None);
    }

    /// A choice's worth is the default's rate over its own without it, a line
    /// a workload and a column a place, and the regret is over the arms that
    /// fix a layout alone.
    #[test]
    fn a_choice_is_worth_its_rate_over_its_own_without_it() {
        let read = |arm, size, v| (arm, Durable, "read", "reads_per_s", size, v);
        let lag = |arm, v| {
            (
                arm,
                Durable,
                "scan-lag",
                "entries_per_s_lag10pct",
                10_000,
                v,
            )
        };
        let free = row(&[
            read("supdb", 10_000, 50.0),
            read("supdb-nozpages", 10_000, 100.0),
            read("supdb-settle", 10_000, 900.0),
            lag("supdb", 6.0),
            lag("supdb-nocache", 2.0),
            ("supdb", Durable, "beside", "reads_per_s", 10_000, 4.0),
            (
                "supdb-nocache",
                Durable,
                "beside",
                "reads_per_s",
                10_000,
                100.0,
            ),
        ]);
        let mut near = row(&[
            read("supdb", 10_000_000, 60.0),
            read("supdb-nozpages", 10_000_000, 4.0),
        ]);
        near.machine.mem_limit_bytes = Some(1 << 30);
        let said = selection(&[free.clone(), near]).unwrap();
        for want in [
            "| Taken away | Rate | In memory, 10K keys | 10M keys, 1.08 of the memory limit |\n\
             |---|---|---|---|\n\
             | The second layout | Point reads | 0.50x (0.50 to 0.50) | 15x (15 to 15) |\n",
            "\n| The cache of merged scans | Scans after a burst of updates | 3.00x (3.00 to 3.00) | \
             not run |\n",
            "\n|  | Reads beside a writer | 0.040x (0.040 to 0.040) | not run |\n",
            // Over 1/3, 2 and 25, and over 1/15.
            "\n| In memory, 10K keys | 3 | 2.00x | 20x |\n\
             | 10M keys, 1.08 of the memory limit | 1 | 0.067x | 0.067x |",
        ] {
            assert!(said.contains(want), "{want}\nis not in\n{said}");
        }
        assert!(!said.contains("every arm"), "{said}");
        assert!(selection(&[row(&[read("supdb", 10_000, 1.0)])]).is_err());
        // A choice is read where it costs as well as where it pays, so each is
        // told by the mixes and by both threads of a reader beside a writer.
        for (what, _, lines) in CHOICES {
            for want in [
                "Mixes A to F",
                READS_BESIDE.0,
                UPDATES_BESIDE.0,
                READS_PACED.0,
            ] {
                assert!(lines.iter().any(|l| l.0 == want), "{what}: {want}");
            }
        }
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
             loses 3 of 7 cells. These are the rates and latencies it loses under the limit, how many \
             more on mixed rounds, and by how many times the competitor is ahead at most, its rate over \
             Supdb's or Supdb's latency over its:\n\n\
             | Under a memory limit | RocksDB | LMDB |\n|---|---|---|\n\
             | In reads beside updates offered at a fixed rate | none of 1 | 1 of 2, by 50x |\n\
             | In the mixes | not run | 1 of 1, by 2.00x |\n\
             | In YCSB's workloads | not run | 0 of 1 and 1 mixed, by 1.12x |"
        );
        assert_eq!(
            whole,
            "| Under a memory limit | To | Lost | Mixed loss | Of | Behind by at most |\n\
             |---|---|---|---|---|---|\n\
             | In reads beside updates offered at a fixed rate, read rate | LMDB | 1 | 0 | 1 | 50x at 3M |\n\
             | In mix A, rate | LMDB | 1 | 0 | 1 | 2.00x at 10M |\n\
             | In YCSB B, rate | LMDB | 0 | 1 | 1 | 1.12x at 10M |"
        );
    }

    /// A cell of an offered rate that one engine alone held is won and lost
    /// by that, and both rules say so where a counted cell is one; a loss of
    /// one is counted under a limit with no factor, the updates' ratio being
    /// none of a read's.
    #[test]
    fn a_rate_offered_and_not_held_is_said_and_given_no_factor() {
        let of = |missed: &str, reads: f64| {
            let mut r = row(&[
                (
                    "supdb",
                    Durable,
                    "beside-100k",
                    "updates_per_s",
                    10_000,
                    1e5,
                ),
                ("lmdb", Durable, "beside-100k", "updates_per_s", 10_000, 1e5),
                ("supdb", Durable, "beside-100k", "reads_per_s", 10_000, 9.0),
                ("lmdb", Durable, "beside-100k", "reads_per_s", 10_000, reads),
                ("supdb", Durable, "beside-100k", "secs", 10_000, 1.0),
            ]);
            for m in &mut r.measurements {
                if m.arm == missed && m.quantity == "updates_per_s" {
                    m.samples[1] = 5_000.0;
                }
            }
            r
        };
        let says = "that held the rate in every round where the other did not";
        for (missed, said) in [("lmdb", true), ("", false)] {
            let r = of(missed, 1.0);
            let rows = [r];
            let cells = cells_of(&rows);
            assert_eq!(rule(&rows, &cells).contains(says), said, "{missed}");
            assert_eq!(brief(&rows, &cells).unwrap().contains(says), said);
        }
        let won = table(&cells_of(&[of("lmdb", 1.0)]));
        assert!(won.contains("| 1 | 0 | 0 | 0 | 0 | - | - |"), "{won}");
        let lost = |rows: Vec<Row>| {
            let mut rows = rows;
            for r in &mut rows {
                r.machine.mem_limit_bytes = Some(1 << 30);
            }
            let held = loses(&cells_of(&rows)).unwrap();
            let (short, whole) = limited(&rows).unwrap();
            let last = |s: &str| s.lines().last().unwrap().to_string();
            (last(&short), last(&whole), held)
        };
        let at = "In reads beside updates offered at a fixed rate";
        let (short, whole, held) = lost(vec![of("supdb", 9.0)]);
        assert_eq!(
            short,
            format!("| {at} | 1 of 1, 1 with the rate offered not held |")
        );
        assert_eq!(
            whole,
            format!("| {at}, read rate | LMDB | 1, 1 with the rate offered not held | 0 | 1 | - |")
        );
        assert!(!held.contains("20x"), "{held}");
        // Beside a loss both held, that one's factor is the kind's.
        let (short, whole, _) = lost(vec![of("supdb", 9.0), of("", 18.0)]);
        assert_eq!(
            short,
            format!("| {at} | 2 of 2, 1 with the rate offered not held, by 2.00x |")
        );
        assert_eq!(
            whole,
            format!("| {at}, read rate | LMDB | 2, 1 with the rate offered not held | 0 | 2 | 2.00x at 10K |")
        );
    }

    /// A store that fits under its limit is said to: by what every arm's
    /// reads and scans took from the device there, and not where none says.
    #[test]
    fn a_store_that_fits_under_its_limit_is_said_to() {
        let bytes = "read_bytes_per_op_3t";
        let of = |small: f64, scan: f64| {
            let mut ms = Vec::new();
            for size in [3_000_000, 10_000_000] {
                ms.push(("supdb", Durable, "read", "reads_per_s", size, 1.0));
                ms.push(("lmdb", Durable, "read", "reads_per_s", size, 9.0));
                ms.push(("supdb", Durable, "read", bytes, size, 0.0));
            }
            ms.push(("lmdb", Durable, "read", bytes, 3_000_000, small));
            ms.push(("lmdb", Durable, "scan", bytes, 3_000_000, scan));
            ms.push(("lmdb", Durable, "read", bytes, 10_000_000, 400.0));
            // Passes that write read the device while the two alone do not,
            // by their own threads or behind them.
            ms.push(("lmdb", Durable, "mix100s-A", bytes, 3_000_000, 90.0));
            let behind = "bg_read_bytes_per_op_lag100pct";
            ms.push(("supdb", Durable, "scan-lag", behind, 3_000_000, 9_000.0));
            // Not at that size, and under a byte.
            ms.push(("supdb", Durable, "load", bytes, 10_000_000, 50.0));
            ms.push(("supdb", Durable, "beside", bytes, 3_000_000, 0.8));
            let mut r = row(&ms);
            r.machine.mem_limit_bytes = Some(1 << 30);
            limited(&[r]).unwrap().0
        };
        let fits = " cells. Of those cells 1 are at 3M keys, where the store fits under the limit";
        let said = of(0.0, 0.0);
        assert!(said.contains(fits), "{said}");
        let read = ": its passes of point reads and of scans alone read under a byte an operation \
                    from the device. The device was read in scans after a burst of updates \
                    and in the mixes. ";
        assert!(said.contains(read), "{said}");
        for out in [of(2.0, 0.0), of(0.0, 2.0)] {
            assert!(!out.contains("fits under"), "{out}");
        }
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
        assert!(rule(&[], &two).contains("so the 2 cells are 1 different ones. Another 0 have"));
        two[1].standing.verdict = Verdict::Unpaired;
        assert!(rule(&[], &two).contains("so the 1 cells are 1 different ones. Another 1 have"));
        assert_eq!(
            counts(&two),
            BTreeMap::from([("LMDB", BTreeMap::from([(Verdict::Won, 1)]))])
        );
    }

    /// The ordered load made by `put` is said to be a comparator's first
    /// load over again where the comparator has one call for both, and not
    /// of LMDB, whose ordered load has a call of its own.
    #[test]
    fn a_load_made_twice_by_one_call_is_said_to_be() {
        let of = |w, other| {
            let at = |arm, v| (arm, Durable, w, "ops_per_s", 10_000, v);
            rule(&[], &cells_of(&[row(&[at("supdb", 2.0), at(other, 1.0)])]))
        };
        let again = "Of those counted 1 are of the ordered load made a second time";
        let said = ["rocksdb-tuned", "lmdb"].map(|a| of("load-put", a).contains(again));
        assert_eq!(said, [true, false]);
        assert!(!of("load", "rocksdb-tuned").contains("second time"));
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
        assert!(
            rule(&[], &cells_of(&[r])).contains("so the 1 cells are 1 different ones. Another 0")
        );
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
        let secs = ("supdb", Durable, "read", "secs", 10_000, 0.2);
        let theirs = ("lmdb", Durable, "read", "reads_per_s", 10_000, 1.0);
        for m in [secs, theirs] {
            rows[0].measurements.extend(row(&[m]).measurements);
        }
        assert_eq!(
            setup(&rows).unwrap(),
            "| The rows counted | |\n|---|---|\n\
             | Machines | virtual machines of 4 CPUs (B and Intel A) and 16 GB of memory |\n\
             | Stores in memory | 10K to 3M keys, over 3 rounds, every engine in one process, \
             interleaved |\n\
             | Stores under a memory limit of 1.25 GiB | 3M keys, over 3 rounds, each engine's round \
             in a process of its own |\n\
             | Records | Keys are sixteen digits, numbered with no gap, and values are 100 bytes, \
             50% of them compressible |\n\
             | A commit | 1,000 new keys in the loads and 100 updates in the mixes |\n\
             | A pass | makes its count of operations and goes on until it has lasted 0.1 s. Of the \
             1 rates and latencies with a pass's time recorded, half rest on a pass of Supdb's of 0.20 s or less, and the longest, in \
             point reads of 10K keys, takes 0.2 s |\n\
             | Mixes A to F | the proportions of [YCSB](https://github.com/brianfrankcooper/YCSB)'s \
             workloads A to F. One family draws its keys as YCSB does; in the other the hot keys lie \
             side by side, and D's are uniform. YCSB itself commits each write alone, and no row \
             counted here holds that |"
        );
        rows[0].commits.mix = 1;
        assert!(setup(&rows).unwrap_err().contains("what a commit holds"));
        rows[1].commits.mix = 1;
        let of = |rows: &[Row]| setup(rows).unwrap();
        assert!(of(&rows).contains(" and 1 update in the mixes |"));
        rows[1].measurements[0].workload = "ycsb1-A".into();
        assert!(of(&rows).ends_with("a commit a write, are counted apart |"));
        assert!(of(&rows)
            .contains(" in the loads, 1 update in the mixes and 1 write in YCSB's workloads |"));
        let brief = brief(&rows, &cells_of(&rows)).unwrap();
        assert!(
            brief.contains(
                "Each is over 3 rounds, on virtual machines of 4 CPUs and 16 GB of memory, and rests \
                 on those rounds"
            ),
            "{brief}"
        );
        assert!(brief.contains(". A pass makes its count of operations and goes on until"));
        rows[0].machine.virtualised = "unknown".into();
        assert!(setup(&rows).unwrap_err().contains("is virtual"));
        rows[0].machine.virtualised = "hypervisor".into();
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
            // An engine's fastest configuration is the one to beat.
            ("rocksdb-tuned-lz4", Durable, w, q, 3_000_000, 5.0),
            ("lmdb-nordahead", Durable, w, q, 3_000_000, 1.2),
        ]);
        assert_eq!(
            reopen(std::slice::from_ref(&r)).unwrap(),
            "The largest store opened again with a cold cache holds 3M keys. It was killed, opened \
             once, which replayed its log, and closed before its files were dropped from the cache. \
             Supdb opened it then, on the machine it was measured on, loaded in order, in 248 ms, \
             against 5.0 ms for RocksDB and 1.2 ms for LMDB."
        );
        // The store loaded in random order is told beside it.
        let mut both = r.clone();
        both.measurements.extend(
            row(&[
                ("supdb", Durable, "recover-shuffled", q, 3_000_000, 382.0),
                ("lmdb", Durable, "recover-shuffled", q, 3_000_000, 1.5),
            ])
            .measurements,
        );
        let said = reopen(&[both]).unwrap();
        assert!(
            said.contains("loaded in order, in 248 ms, against 5.0 ms for RocksDB")
                && said
                    .ends_with("; and loaded in random order, in 382 ms, against 1.5 ms for LMDB."),
            "{said}"
        );
        // The row is the one slowest after either load, the random one too.
        let two = |ordered, shuffled| {
            row(&[
                ("supdb", Durable, w, q, 3_000_000, ordered),
                ("lmdb", Durable, w, q, 3_000_000, 1.0),
                ("supdb", Durable, "recover-shuffled", q, 3_000_000, shuffled),
                ("lmdb", Durable, "recover-shuffled", q, 3_000_000, 1.0),
            ])
        };
        let (by_order, by_random) = (two(300.0, 310.0), two(100.0, 400.0));
        for rows in [
            [by_order.clone(), by_random.clone()],
            [by_random.clone(), by_order.clone()],
        ] {
            let said = reopen(&rows).unwrap();
            assert!(
                said.contains(" 100 ms,") && said.contains(" 400 ms,"),
                "{said}"
            );
        }
        let said = reopen(&[by_order, two(320.0, 90.0)]).unwrap();
        assert!(said.contains(" 320 ms,"), "{said}");
        // One that prices a setting, and is in no count, is a configuration.
        let mut small = r.clone();
        small.measurements.extend(
            row(&[("rocksdb-tuned-smallbuffers", Durable, w, q, 3_000_000, 2.5)]).measurements,
        );
        assert!(reopen(&[small]).unwrap().contains(" 2.5 ms for RocksDB"));
        // Another machine's row of that store, faster in the default and
        // slower in the others, gives none of its own to the sentence.
        let other = row(&[
            ("supdb", Durable, w, q, 3_000_000, 200.0),
            ("lmdb", Durable, w, q, 3_000_000, 50.0),
            ("rocksdb-tuned", Durable, w, q, 3_000_000, 60.0),
        ]);
        let one = reopen(std::slice::from_ref(&r)).unwrap();
        assert_eq!(reopen(&[other.clone(), r.clone()]).unwrap(), one);
        assert_eq!(reopen(&[r, other]).unwrap(), one);
    }

    /// The README's sentence of the two shares is what `bench cells` prints
    /// of the same row: one count, read two ways.
    #[test]
    fn the_first_versions_share_is_what_bench_cells_counts() {
        let row = Row::read(&here().join(FIRST_NOW)).unwrap();
        // Its class's, a processor's newest: the one `bench cells` counts by itself.
        let mut cells = cells::of_runs(&here().join(cells::FIRST_RUNS), crate::Scale::Quick)
            .unwrap()
            .cells;
        cells.retain(|c| c.utc == row.utc);
        let sh = cells::shares(&cells).unwrap();
        assert!(sh.ran < sh.cells, "the premise: cells it cannot run");
        assert_eq!(
            first_sentence(&row).unwrap(),
            format!(
                "On the suite of {} at 10K to 300K keys, [the first version](bench/ARMS.md#the-first-version) can run {} of the {} \
                 cells. Of those {}, it wins {}% and the engine of that day {}%.",
                day(&row).unwrap(),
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

    /// Each passage of the README's is one line of the table of claims, with
    /// the rows it is counted from and a command for each; a passage with no
    /// line is an error, and a page without the table is refused.
    #[test]
    fn every_claim_has_a_line_and_every_row_a_command() {
        let said = said_of(&named_rows(), here()).unwrap();
        let table = &said.last().unwrap().text;
        for s in said.iter().filter(|s| s.page == Page::Readme) {
            let line = format!("\n| [{}](", capital(s.what));
            assert_eq!(table.matches(&line).count(), 1, "{}", s.what);
        }
        // A row has one line, whatever counts name it.
        let shapes: BTreeSet<&str> = [IDS, NUMBERED]
            .into_iter()
            .flat_map(str::split_whitespace)
            .collect();
        let mut named = shapes.clone();
        named.extend(ROWS);
        named.insert(FIRST);
        assert_eq!(table.matches("](runs/").count(), named.len());
        let letter = |p: &str| -> char {
            let at = format!("]({p}) |");
            let mut of = table.lines().filter(|l| l.contains(&at));
            let line = of.next().unwrap_or_else(|| panic!("no line of {p}"));
            line.chars().nth(2).unwrap()
        };
        let letters: BTreeSet<char> = named.iter().map(|p| letter(p)).collect();
        assert_eq!(letters.len(), named.len(), "{table}");
        // The README's sentence on random ids is of the rows of both shapes.
        let both: BTreeSet<char> = shapes.iter().map(|p| letter(p)).collect();
        let both: Vec<String> = both.iter().map(char::to_string).collect();
        assert!(
            table.contains(&format!("| {} |", both.join(", "))),
            "{table}"
        );
        assert!(!table.contains("counted on this page alone"), "{table}");
        for (row, command) in [
            (
                ROWS[0],
                "target/release/bench run --scale full --top 1000000 --arms supdb,supdb-nozpages,",
            ),
            (
                ROWS[1],
                "target/release/bench run --scale full --top 1000000 --arms supdb-nosync,",
            ),
            (
                ROWS[2],
                "target/release/bench run --scale full --bottom 3000000 --top 3000000 --arms supdb,",
            ),
            (
                "runs/ooc/20261219T114529Z-31ad7f1.json",
                "sh scripts/ooc.sh 1073741824 --bottom 3000000 --top 10000000 --arms \
                 supdb,supdb-nocache,",
            ),
            (
                "runs/ooc/20261202T072813Z-5488cd3.json",
                "sh scripts/ooc.sh 1342177280 --bottom 3000000 --top 10000000 --keys ids --arms ",
            ),
            // Its own arms and no other, one the roster has dropped last.
            (
                "runs/full/20261204T032744Z-acf1c2a.json",
                "target/release/bench run --scale full --top 3000000 --keys ids --arms \
                 faster,supdb-heldnoframes",
            ),
        ] {
            let r = Row::read(&here().join(row)).unwrap();
            let said = again(&r).unwrap();
            assert!(said.starts_with(command), "{said}");
            let named: BTreeSet<&str> = said.rsplit(' ').next().unwrap().split(',').collect();
            let mut held: BTreeSet<&str> = r.measurements.iter().map(|m| &m.arm[..]).collect();
            held.remove("floor");
            // And the RocksDB that stands in memory today, beside its twin.
            if r.machine.mem_limit_bytes.is_none() {
                for arm in ["rocksdb-tuned-memtable", "rocksdb-tuned-nosync-memtable"] {
                    if held.contains(arm.trim_end_matches("-memtable")) {
                        held.insert(arm);
                    }
                }
            }
            assert_eq!(named, held, "{row}");
        }
        let first = again(&Row::read(&here().join(FIRST)).unwrap()).unwrap();
        assert!(first.starts_with("sh scripts/v0.sh && target/release/bench run --scale quick"));
        assert!(first.contains(" --pass-limit 5 --arms "), "{first}");
        assert!(first.ends_with(",supdb-v0,supdb-v0held"), "{first}");
        assert!(!first.contains("floor"), "{first}");

        let band = band_of(&BAND).unwrap();
        let none = expected("a sentence nobody lists", &band).unwrap_err();
        assert!(
            none.contains("`a sentence nobody lists` is checked"),
            "{none}"
        );
        let gone = method_for().replacen("| [What it is worth](", "| [What it was worth](", 1);
        let wrong = check(&readme_for(), &gone, here()).unwrap();
        assert!(
            wrong[0].starts_with("how each claim is checked: "),
            "{wrong:?}"
        );
        let text = named_rows().replace(ROWS[1], "runs/full/20260101T000000Z-4c44eb6.json");
        let e = said_of(&text, here()).unwrap_err();
        assert!(e.contains("20260101T000000Z-4c44eb6.json: "), "{e}");
    }

    /// The band is of the machines that measured one commit: a commit of one
    /// machine is refused, and what the README's rows should expect is of
    /// Linux pairs alone, each kind by itself.
    #[test]
    fn the_band_is_of_one_commit_on_several_machines() {
        let e = band_of(&BAND[..1]).err().unwrap();
        assert!(e.contains("measured on one machine"), "{e}");
        // A Mac and one Linux machine, and so no pair of Linux ones.
        assert!(band_of(&BAND[..2])
            .err()
            .unwrap()
            .contains("no pair of Linux"));
        let band = band_of(&BAND).unwrap();
        assert_eq!(band.pairs.len(), 3);
        let rows: Vec<Row> = BAND[1..]
            .iter()
            .map(|p| Row::read(&here().join(p)).unwrap())
            .collect();
        let pairs = band::beside(&rows[0], &rows[1]);
        for kind in Measure::ALL {
            assert_eq!(band.of_kind(kind), band::moved(&pairs, Some(kind)));
        }
        assert_eq!(band.all().cells, pairs.len());
        // An open moves by more than a rate, and the table that holds both
        // says each.
        let of = |k| format!("within {:.2}x", band.of_kind(k).unwrap().p90);
        let (_, _, gives) = expected("its rate over each competitor's", &band).unwrap();
        assert_ne!(of(Measure::Rate), of(Measure::Open), "the premise");
        assert!(gives.contains(&of(Measure::Rate)) && gives.contains(&of(Measure::Open)));
        // And the table of verdicts by the cells whose verdict is another.
        let turned = pairs.iter().filter(|p| {
            let of = |c: &Cell| c.standing.verdict;
            of(&p.here) != of(&p.there)
        });
        let (_, _, gives) = expected("the table of cells", &band).unwrap();
        let n = format!(
            "{} of {} cells with another verdict",
            count(turned.count()),
            count(pairs.len())
        );
        assert!(gives.starts_with(&n), "{gives}");
        assert!(band.points() > 0 && band.points() < 20, "{}", band.points());
        let (median, p90) = band.regret().unwrap();
        assert!(median >= 1.0 && p90 >= median, "{median} {p90}");
        let table = band.table().unwrap();
        let of = |f: fn(&Moved) -> usize| f(&band.of_kind(Measure::Rate).unwrap());
        let rates = format!(
            "Linux on x86-64 | Rates | {} | {} | {} |",
            count(of(|m| m.cells)),
            count(of(|m| m.crossed)),
            count(of(|m| m.turned))
        );
        assert_ne!(of(|m| m.crossed), of(|m| m.turned), "the premise");
        assert!(table.contains(&rates), "{table}");
        assert!(table.starts_with("1 commits were each"), "{table}");
        assert!(table.contains("10K to 300K keys and none under a memory limit."));
        assert_eq!(
            table
                .matches("\n| Linux on ARM and Linux on x86-64 | ")
                .count(),
            4
        );

        let (_, _, limited) = expected("what it loses", &band).unwrap();
        assert!(
            limited.ends_with("; under a memory limit not known"),
            "{limited}"
        );
        // No machine of the band runs FASTER, nor the first version, and what
        // has a figure of either says so.
        for what in [
            "what it is worth",
            "its rate over each competitor's",
            "the table of cells",
            "what it loses",
            "what the keys' shape changes",
            "the first version's share",
        ] {
            let (_, _, gives) = expected(what, &band).unwrap();
            assert!(
                gives.contains("; against FASTER not known"),
                "{what}: {gives}"
            );
        }
        let (_, _, first) = expected("the first version's share", &band).unwrap();
        assert!(
            first.ends_with("; for the first version not known"),
            "{first}"
        );
        let (_, _, own) = expected("what a choice is worth", &band).unwrap();
        assert!(!own.contains("FASTER"), "{own}");

        let mut bounded = band;
        // As if one of the two machines' competitors had been FASTER.
        for p in bounded.pairs.iter_mut().filter(|p| Band::linux(&p.0)) {
            p.1[0].here.comparator = "faster".into();
        }
        bounded.bounded = true;
        let (_, _, limited) = expected("what it loses", &bounded).unwrap();
        assert!(limited.ends_with(" points"), "{limited}");
    }

    /// The most a share or a regret moved is the most over the engines and
    /// the pairs of Linux machines, wherever in them it is.
    #[test]
    fn the_most_that_moved_is_of_every_engine_and_every_pair() {
        let pairs = |lmdb: usize, rocksdb: usize| -> Vec<Pair> {
            let row = |arm: &str, own: f64| {
                let ms: Vec<_> = (0..10)
                    .flat_map(|i| {
                        let size = 10_000 * (i + 1);
                        [
                            ("supdb", Durable, "read", "reads_per_s", size, own),
                            (arm, Durable, "read", "reads_per_s", size, 1.0),
                        ]
                    })
                    .collect();
                row(&ms)
            };
            // Won in all ten here, and lost in the first of them there.
            let of = |arm: &str, lost: usize| {
                let (here, there) = (row(arm, 2.0), row(arm, 2.0));
                let mut pairs = band::beside(&here, &there);
                assert_eq!(pairs.len(), 10, "the premise");
                for p in &mut pairs[..lost] {
                    p.there.standing.verdict = Verdict::Lost;
                }
                pairs
            };
            [of("lmdb", lmdb), of("rocksdb-tuned", rocksdb)].concat()
        };
        let regret = |median, p90| cells::Regret {
            cells: 1,
            median,
            p90,
        };
        let linux = "Linux on ARM and Linux on x86-64";
        let of = |mut pairs: Vec<(String, Vec<Pair>, [cells::Regret; 2])>| {
            let band = |pairs| Band {
                pairs,
                commits: 1,
                rungs: (10_000, 100_000),
                bounded: false,
            };
            let forth = band(pairs.clone());
            pairs.reverse();
            let back = band(pairs);
            assert_eq!(forth.points(), back.points());
            assert_eq!(forth.regret().unwrap(), back.regret().unwrap());
            (forth.points(), forth.regret().unwrap())
        };
        let mac = "Linux on ARM and macOS on ARM";
        let all = vec![
            (
                linux.to_string(),
                pairs(1, 3),
                [regret(1.0, 2.0), regret(1.0, 3.0)],
            ),
            (
                linux.to_string(),
                pairs(2, 0),
                [regret(1.0, 2.0), regret(1.25, 2.0)],
            ),
            (
                mac.to_string(),
                pairs(9, 9),
                [regret(1.0, 1.0), regret(9.0, 9.0)],
            ),
        ];
        assert_eq!(of(all), (30, (1.25, 1.5)));
    }

    /// The hours are of every round's every timed pass, and none where the
    /// row did not record them.
    #[test]
    fn the_hours_are_of_every_round() {
        let mut r = row(&[
            ("supdb", Durable, "read", "secs", 10_000, 3600.0),
            ("lmdb", Durable, "read", "secs_2t", 10_000, 1800.0),
            ("lmdb", Durable, "read", "reads_per_s", 10_000, 1e9),
        ]);
        assert_eq!(timed_hours(&r), Some(4.5));
        r.measurements.remove(0);
        r.measurements.remove(0);
        assert_eq!(timed_hours(&r), None);
    }

    /// A row's rounds are its fullest arm's, and a measurement is one at
    /// each size, however many arms and guarantees repeat it.
    #[test]
    fn rounds_and_different_measurements_are_counted() {
        let (w, q) = ("read", "reads_per_s");
        let mut r = row(&[
            ("supdb", Durable, w, q, 10_000, 2.0),
            ("supdb", Durable, w, q, 30_000, 2.0),
            ("lmdb", Durable, w, q, 10_000, 1.0),
            ("lmdb", Durable, w, q, 30_000, 1.0),
            ("supdb-ingest", Guarantee::Buffered, w, q, 10_000, 2.0),
            ("lmdb-nosync", Guarantee::Buffered, w, q, 10_000, 1.0),
        ]);
        let cells = cells_of(std::slice::from_ref(&r));
        assert_eq!((counted(&cells).count(), distinct(&cells)), (3, 2));
        r.measurements[1].samples.pop();
        assert_eq!(rounds(&r), 3);
    }

    /// A figure a run would give is refused anywhere in the README, and a
    /// number that is no such figure is not.
    #[test]
    fn a_measured_figure_outside_every_passage_is_refused() {
        for l in [
            "It is 2x faster.",
            "saves 12.5%",
            "opens in 9 ms",
            "(30%)",
            "**8x** faster",
            "`12%` smaller",
            "~3x",
            "opens in 9ms",
            "_4x_",
            "\"5%\"",
        ] {
            assert!(measured(l), "{l}");
        }
        for l in [
            "a store past 10 GiB",
            "version 2",
            "a cache of 256 MB",
            "ms",
            "x86",
            "`x86_64`",
            "`ms`",
            "items",
        ] {
            assert!(!measured(l), "{l}");
        }
        let text = readme_for().replace("With 3 tests.", "With 3 tests, 4x faster.");
        let wrong = wrong(&text);
        assert_eq!(wrong.len(), 1, "{wrong:?}");
        assert!(wrong[0].ends_with("With 3 tests, 4x faster."), "{wrong:?}");
        let text = readme_for().replace("With 3 tests.", "```\nlet a = 4x\n```");
        assert_eq!(super::tests::wrong(&text), Vec::<String>::new());
    }

    /// A row a newer one could stand for is said, a newer one of another
    /// shape, top or roster is not; and a commit the clone lacks is said
    /// with what fetches it.
    #[test]
    fn a_row_that_is_not_the_newest_is_said() {
        let old = Row::read(&here().join(ROWS[0])).unwrap();
        let mut new = old.clone();
        assert!(stands_for(&new, &old));
        new.keys = KeyShape::Ids;
        assert!(!stands_for(&new, &old));
        let mut new = old.clone();
        new.machine.mem_limit_bytes = Some(1 << 30);
        assert!(!stands_for(&new, &old));
        let mut new = old.clone();
        new.measurements.retain(|m| m.arm != "lmdb");
        assert!(!stands_for(&new, &old));
        assert!(stands_for(&old, &new));

        let root = std::env::temp_dir().join(format!("supdb-next-readme-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("runs/full")).unwrap();
        for p in named_rows()
            .split_whitespace()
            .filter(|p| p.ends_with(".json"))
        {
            std::fs::create_dir_all(root.join(p).parent().unwrap()).unwrap();
            std::fs::copy(here().join(p), root.join(p)).unwrap();
        }
        // A row of `old` at another time, in the scratch copy.
        let at = |utc: &str| -> String {
            let mut row = old.clone();
            row.utc = utc.into();
            let name = format!("runs/full/{}", row.file_name());
            std::fs::write(root.join(&name), serde_json::to_string(&row).unwrap()).unwrap();
            name
        };
        // The rows the shapes are compared over are as old as their twins.
        let text = named_rows().replace(
            &format!("numbered: {NUMBERED}"),
            &format!("numbered: {}", at("20200101T000000Z")),
        );
        let of = |notes: Vec<String>| -> Vec<String> {
            let newest = |n: &String| n.contains("not the newest");
            notes.into_iter().filter(newest).collect()
        };
        assert_eq!(of(notes(&text, &root).unwrap()), Vec::<String>::new());
        let newer = at("29990101T000000Z");
        let said = of(notes(&text, &root).unwrap());
        assert_eq!(said.len(), 1, "{said:?}");
        let newer = newer.trim_start_matches("runs/full/");
        assert!(
            said[0].starts_with(ROWS[0]) && said[0].contains(newer),
            "{said:?}"
        );
        // A repository of its own, which holds none of the commits.
        let git = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status();
        assert!(git.unwrap().success());
        let said = notes(&text, &root).unwrap();
        let lacks = |n: &&String| n.contains("this clone does not hold");
        let commits: BTreeSet<&str> = text
            .split_whitespace()
            .filter_map(|p| p.strip_suffix(".json")?.rsplit('-').next())
            .collect();
        assert!(commits.len() > 2, "{commits:?}");
        assert_eq!(said.iter().filter(lacks).count(), commits.len(), "{said:?}");
        assert!(said
            .iter()
            .any(|n| n.contains("git fetch origin '+refs/pull/")));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
