//! Figures: one program draws every figure from `runs/`, so a figure that
//! disagrees with the data is a bug here and not a stale file.
//!
//! The rules are DESIGN.md's, which are Doumont's: one message per figure
//! and the message is the title; a curve per arm over the size ladder,
//! never a bar; two axes and nothing else; direct labels, no legend; the
//! CI as a light band; one typeface, two sizes; black on white.
//!
//! An engine has one colour in every figure: blue for Supdb, orange for
//! LMDB, green for RocksDB and magenta for FASTER. Every pair of the first
//! three stands apart to a reader with normal vision and to a colour-blind
//! one, and every curve carries its name or a dash of its own besides. The
//! engine's arms that price one of its own mechanisms are cells of the row
//! (`bench cells`) and no curve: a figure compares engines.

use crate::cells::{
    at_rung, diagnostic, standing, Reps, Standing, Took, Verdict, READ_AMPLIFICATION, READ_PARTS,
};
use crate::row::{Guarantee, Row};
use crate::run::{FLOOR_ARM, VALUE_SIZE};
use crate::stats::{Samples, CI_CONF};
use crate::Scale;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

pub(crate) const INK: &str = "#1b1b1b";
pub(crate) const BLUE: &str = "#1f5fa8";
const ORANGE: &str = "#d9730d";
const GREEN: &str = "#12a085";
const MAGENTA: &str = "#b8327a";
pub(crate) const GREY: &str = "#8c8c8c";
pub(crate) const RULE: &str = "#c8c8c8";
pub(crate) const MUTED: &str = "#6b6b6b";
pub(crate) const FONT: &str =
    "-apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif";

const W: f64 = 760.0;
const H: f64 = 420.0;
const LEFT: f64 = 72.0;
const RIGHT: f64 = 150.0;
const TOP: f64 = 88.0;
const BOTTOM: f64 = 48.0;

/// How an arm is drawn: its engine's colour, and a dash.
pub(crate) fn style(arm: &str) -> (&'static str, &'static str) {
    match arm {
        "supdb" | "supdb-nosync" | "supdb-ingest" | "supdb-held" | "supdb-heldnoframes"
        | "supdb-heldpart" => (BLUE, ""),
        "lmdb" | "lmdb-nosync" | "lmdb-nosync-writemap" | "lmdb-nordahead" => (ORANGE, "7,3"),
        "lmdb-writemap" => (ORANGE, "1,3"),
        "rocksdb-tuned" | "rocksdb-tuned-nosync" | "rocksdb-nosync" => (GREEN, "2,3"),
        "rocksdb-tuned-lz4" => (GREEN, "7,3,2,3"),
        "rocksdb-tuned-smallbuffers" | "rocksdb-tuned-nosync-smallbuffers" => (GREEN, "5,2,1,2"),
        "rocksdb-tuned-memtable" | "rocksdb-tuned-nosync-memtable" => (GREEN, "9,2"),
        "rocksdb-tuned-lz4-block4k" => (GREEN, "1,3"),
        "rocksdb-plain" => (GREEN, "7,3"),
        "faster" => (MAGENTA, "7,3"),
        "faster-readcache" => (MAGENTA, "2,3"),
        _ => (GREY, "2,3"),
    }
}

/// Whether an arm is the engine with one of its own mechanisms changed: a
/// cell of the row, read by `bench cells`, and no curve of a figure.
fn prices_a_mechanism(arm: &str) -> bool {
    arm.starts_with("supdb") && style(arm).0 != BLUE
}

/// Whether `arm` is drawn in a figure whose row has `arms`: one curve of the
/// engine's a guarantee, the first of `cells::OWN`, so `supdb-ingest` is the
/// engine's only in a row without `supdb-nosync`.
fn is_a_curve(arm: &str, arms: &[String]) -> bool {
    !prices_a_mechanism(arm) && (arm != "supdb-ingest" || arms.iter().all(|a| a != "supdb-nosync"))
}

/// The comparator's name as a reader knows it.
pub(crate) fn pretty(arm: &str) -> &'static str {
    match arm {
        "supdb" => "supdb",
        "supdb-nozpages" => "supdb (no compact form)",
        "supdb-zpages" => "supdb (compact form)",
        "supdb-zpagesrecordraw" => "supdb (record-coded form)",
        "supdb-zstrideforced" => "supdb (stride form)",
        "supdb-noadvice" => "supdb (no advice)",
        "supdb-nocache" => "supdb (no block cache)",
        "supdb-forms" => "supdb (forms at ingest)",
        "supdb-nosnap" => "supdb (a snapshot per handle)",
        "supdb-settle" => "supdb (settle at commit, no forms)",
        "supdb-cache256" => "supdb (256 MB block cache)",
        "supdb-cache256tofit" => "supdb (256 MB cache, fitted)",
        "supdb-nosync" => "supdb (nosync)",
        "supdb-ingest" => "supdb (buffered)",
        "supdb-held" => "supdb (log held in memory)",
        "supdb-heldpart" => "supdb (log held in memory)",
        "supdb-heldnoframes" => "supdb (in memory until a sync)",
        "lmdb" => "LMDB",
        "lmdb-nordahead" => "LMDB (no readahead)",
        "lmdb-nosync" => "LMDB (nosync)",
        "lmdb-nosync-writemap" => "LMDB (nosync, writemap)",
        "rocksdb-tuned" => "RocksDB",
        "rocksdb-tuned-nosync" => "RocksDB (nosync)",
        "rocksdb-tuned-lz4" => "RocksDB (LZ4)",
        "rocksdb-tuned-memtable" => "RocksDB (memtable kept)",
        "rocksdb-tuned-nosync-memtable" => "RocksDB (memtable kept, nosync)",
        "rocksdb-tuned-smallbuffers" => "RocksDB (small write buffers)",
        "rocksdb-tuned-nosync-smallbuffers" => "RocksDB (small write buffers, nosync)",
        "rocksdb-tuned-lz4-block4k" => "RocksDB (LZ4, 4 KiB blocks)",
        "rocksdb-plain" => "RocksDB (PlainTable)",
        "lmdb-writemap" => "LMDB (writemap)",
        "rocksdb-nosync" => "RocksDB (untuned, nosync)",
        "faster" => "FASTER",
        "faster-readcache" => "FASTER (read cache)",
        _ => "?",
    }
}

/// The cell that asks today what a banked row's cell asked, by its name
/// now: a cell renamed when what it holds changed is read under either name
/// where one figure is drawn of one row, and is a series of its own
/// everywhere else.
fn asked_today<'a>(workload: &'a str, quantity: &'a str) -> (&'a str, &'a str) {
    match (workload, quantity) {
        ("read", "reads_per_s") => ("read", "reads_per_s_1t"),
        same => same,
    }
}

fn workload_noun(w: &str) -> &'static str {
    match w {
        "load" => "Ordered load",
        "load-shuffled" => "Shuffled load",
        "load-put" => "Ordered load, each key put",
        "read" => "Point reads",
        crate::run::READ_LATENCY => "Point reads, each timed",
        "multi" => "Reads of keys of eight values",
        "multi-latency" => "Reads of keys of eight values, each timed",
        "heldout" => "Reads of the held-out keys",
        "heldout-latency" => "Reads of the held-out keys, each timed",
        "read-cold" => "Point reads, cold: every core's caches walked over before each 256 gets, each key read once",
        crate::absent::WORKLOAD => "Point reads of keys the store does not hold",
        crate::memory::WORKLOAD => "What the engine holds in memory",
        "scan" => "Ordered scans",
        "scan-mixed" => "Ordered scans on the store the mixes leave",
        "scan-lag" => "Ordered scans against merge lag",
        "lag-burst" => "The lag sweep's bursts",
        "snapshot-hold" => "A snapshot held across a rewrite of the store",
        "recover" => "Recovery after a crash at the end of an ordered load",
        "recover-shuffled" => "Recovery after a crash at the end of a shuffled load",
        "beside" | "beside-rewrite" => "Point reads and commits while the store rewrites itself",
        "beside-10k" => "Point reads beside 10,000 updates a second",
        "beside-30k" => "Point reads beside 30,000 updates a second",
        "beside-100k" => "Point reads beside 100,000 updates a second",
        "mix100-A" => "Mix A, 50/50 read/update, 100 writes a commit, key-space zipfian",
        "mix100-B" => "Mix B, 95/5 read/update, 100 writes a commit, key-space zipfian",
        "mix100-C" => "Mix C, reads, key-space zipfian, on the store read through",
        "mix100-D" => "Mix D, 95/5 read/insert, 100 writes a commit, uniform reads",
        "mix100-E" => "Mix E, 95/5 scan/insert, 100 writes a commit, key-space zipfian",
        "mix100-F" => "Mix F, 50/50 read/read-modify-write, 100 writes a commit, key-space zipfian",
        "mix100s-A" => "Mix A, 50/50 read/update, 100 writes a commit, scrambled zipfian",
        "mix100s-B" => "Mix B, 95/5 read/update, 100 writes a commit, scrambled zipfian",
        "mix100s-C" => "Mix C, reads, scrambled zipfian, on the store read through",
        "mix100s-D" => "Mix D, 95/5 read latest/insert, 100 writes a commit",
        "mix100s-E" => "Mix E, 95/5 scan/insert, 100 writes a commit, scrambled zipfian",
        "mix100s-F" => "Mix F, 50/50 read/read-modify-write, 100 writes a commit, scrambled zipfian",
        "ycsb1-A" => "YCSB A, 50/50 read/update, a commit an operation",
        "ycsb1-B" => "YCSB B, 95/5 read/update, a commit an operation",
        "ycsb1-C" => "YCSB C, reads",
        "ycsb1-D" => "YCSB D, 95/5 read latest/insert, a commit an operation",
        "ycsb1-E" => "YCSB E, 95/5 scan/insert, a commit an operation",
        "ycsb1-F" => "YCSB F, 50/50 read/read-modify-write, a commit an operation",
        "threads-A" => "Reads and updates from several threads (50/50, scrambled zipfian)",
        "threads-A-uniform" => "Reads and updates from several threads (50/50, uniform)",
        "threads-RMW" => "Read-modify-writes from several threads (scrambled zipfian)",
        "threads-RMW-uniform" => "Read-modify-writes from several threads (uniform)",
        _ => "",
    }
}

/// The floors a run recorded, as medians: records per second written with a
/// barrier a batch, beside the rungs or, in a row without those, at the
/// sitting's start; bytes per second for one mapped sequential walk.
#[derive(Default, Clone, Copy)]
pub(crate) struct Floors {
    wal_ops_s: Option<f64>,
    scan_bytes_s: Option<f64>,
}

/// Which floor a figure is read against, in the figure's own unit, and
/// its label. A durable load is drawn beside the log's, a
/// reference and not a bound (`run::rung_wal_floor`); the mmap floor
/// bounds a scan, converted from bytes to entries of the row's `record`
/// bytes, key and value.
fn floor_for(
    workload: &str,
    quantity: &str,
    guarantee: Guarantee,
    floors: Floors,
    record: usize,
) -> Option<(f64, &'static str)> {
    match (workload, quantity, guarantee) {
        ("load" | "load-shuffled" | "load-put", "ops_per_s", Guarantee::Durable) => {
            floors.wal_ops_s.map(|f| (f, "one barrier a batch"))
        }
        ("scan", "entries_per_s", _) => floors
            .scan_bytes_s
            .map(|f| (f / record as f64, "mmap floor")),
        _ => None,
    }
}

pub(crate) struct Point {
    pub(crate) size: u64,
    median: f64,
    lo: f64,
    hi: f64,
    /// The reps the three are of, which a standing against a comparator
    /// is read from (`cells::standing`).
    pub(crate) samples: Vec<f64>,
    /// The reps the arm ran at the rung (`reps_run`).
    whole: usize,
    /// What the arm took of an offered rate, where the workload offers one.
    pub(crate) took: Option<Took>,
}

impl Point {
    fn new(size: u64, samples: &[f64], whole: usize) -> Point {
        let s = Samples::new(samples.to_vec());
        let (lo, hi) = s.median_ci(CI_CONF);
        Point {
            size,
            median: s.median(),
            lo,
            hi,
            samples: s.values,
            whole,
            took: None,
        }
    }

    pub(crate) fn reps(&self) -> Reps<'_> {
        Reps {
            samples: &self.samples,
            whole: self.whole,
            took: self.took,
        }
    }
}

/// The reps each arm of a row ran at each rung: the most samples any of
/// its quantities holds there. A sample is pushed a rep, in the reps'
/// order, so a quantity that holds as many is whole and its sample i is
/// rep i; one that holds fewer was left out of some rep (a cold cell
/// refused, a count with no reading), and which is not the samples' to say.
fn reps_run(row: &Row) -> BTreeMap<(&str, u64), usize> {
    let mut run: BTreeMap<(&str, u64), usize> = BTreeMap::new();
    for m in &row.measurements {
        if let Some(size) = m.size {
            let n = run.entry((m.arm.as_str(), size)).or_default();
            *n = (*n).max(m.samples.len());
        }
    }
    run
}

pub(crate) struct Curve {
    pub(crate) arm: String,
    pub(crate) points: Vec<Point>,
}

impl Curve {
    /// The arm's reps at a rung, where it has the rung.
    pub(crate) fn at(&self, size: u64) -> Option<Reps<'_>> {
        self.points.iter().find(|p| p.size == size).map(Point::reps)
    }
}

/// One comparison of a row: a workload's quantity within a guarantee, a
/// curve an arm in the order they are drawn. What a figure is of, and
/// what `bench cells` reads a rung at a time.
pub(crate) struct Comparison {
    pub(crate) workload: String,
    pub(crate) quantity: String,
    unit: String,
    pub(crate) guarantee: Guarantee,
    pub(crate) curves: Vec<Curve>,
    /// Whether it is a diagnostic of its row and no cell
    /// (`cells::diagnostic`).
    pub(crate) diagnostic: bool,
}

/// (workload, quantity, unit, guarantee) -> arm -> points.
type Groups = BTreeMap<(String, String, String, Guarantee), BTreeMap<String, Vec<Point>>>;

#[derive(Clone, Debug)]
pub struct Rendered {
    pub path: PathBuf,
    pub title: String,
    /// The guarantee the figure compares within.
    guarantee: Guarantee,
    /// When the row it was drawn from was banked.
    utc: String,
}

/// Render the figures of `scale` for each class under `runs/`, into
/// `out/<class-slug>/`: each guarantee's from the class's newest row that
/// draws any of that guarantee. A row is of the arms it ran, and a row of
/// some of the roster's (`bench run --arms`) is the newest of the
/// guarantees it carries and of no other: the full rows of the memory
/// group alone, banked after a row of the whole roster, took the durable
/// and the buffered figures off the page with them when a class's figures
/// were its newest row's. Then the copies: into `out/latest/` among the
/// classes of the suite's own shape, and into `out/latest-ids/` among the
/// classes of ids, each guarantee's figures from the class whose row of
/// them is the newest, so a document can embed a figure by a path that
/// survives a change of host (`docs/figures/`, the README). The index
/// lists the classes' own files. Returns what was written. A function of
/// the rows alone: drawn twice from the same rows it writes the same
/// bytes, which is what lets the gate hold a committed set to them
/// (`scripts/figures.sh --check`).
pub fn render_all(runs: &Path, out: &Path, scale: Scale) -> io::Result<Vec<Rendered>> {
    let mut written: Vec<Rendered> = Vec::new();
    let latest = newest_rows(runs, scale, |class, row, drawn| {
        let sub = out.join(class.replace('/', "_"));
        std::fs::create_dir_all(&sub)?;
        let w = render_row(row, &sub, drawn)?;
        let took = w.iter().map(|r| r.guarantee).collect();
        written.extend(w);
        Ok(took)
    })?;
    if !written.is_empty() {
        write_index(out, &written)?;
    }
    // The copies, among the classes of the suite's own shape: the series
    // the documents' figures are of. A row of another shape of keys or
    // values is a series beside it, drawn under its own class above, and
    // takes this copy only where no class of the suite's shape is there
    // to; the classes of ids take a copy of their own beside it
    // (`LATEST_IDS`), so that every figure of numbered keys has the same
    // figure of ids at a path that survives a change of host. Each
    // guarantee's figures come from the class whose row of them is the
    // newest.
    let suite = latest.values().any(|r| r.suite_shape());
    let want = |dir: &str, r: &Row| {
        if dir == LATEST_IDS {
            r.keys == crate::workload::KeyShape::Ids && r.value_size == VALUE_SIZE
        } else {
            r.suite_shape() || !suite
        }
    };
    for dir in [LATEST, LATEST_IDS] {
        let to = out.join(dir);
        for g in GUARANTEES {
            let newest = latest
                .iter()
                .filter(|(_, r)| want(dir, r))
                .filter_map(|(class, _)| {
                    let from = out.join(class.replace('/', "_"));
                    written
                        .iter()
                        .filter(|r| r.guarantee == g && r.path.starts_with(&from))
                        .map(|r| r.utc.clone())
                        .max()
                        .map(|utc| (utc, from))
                })
                .max();
            let Some((_, from)) = newest else { continue };
            std::fs::create_dir_all(&to)?;
            for r in written.clone() {
                if r.guarantee == g && r.path.starts_with(&from) {
                    let name = r.path.file_name().expect("a figure has a file name");
                    let copy = to.join(name);
                    std::fs::copy(&r.path, &copy)?;
                    written.push(Rendered { path: copy, ..r });
                }
            }
        }
    }
    written.extend(render_overview(runs, scale, out)?);
    if scale == Scale::Ooc {
        let ratio_rows = bounded_rows(runs, scale)?;
        written.extend(render_ratios(&ratio_rows, out)?);
    }
    Ok(written)
}

/// The bounded rows of `scale` the ratio figure is of, the newest first: for
/// each machine and shape of keys and values, every row at the commit of the
/// newest, since a class's sizes may each be a row of their own. The rows a
/// bound killed an arm in are read beside the banked ones: a ratio the
/// roster did not fit is drawn as the kill it is.
fn bounded_rows(runs: &Path, scale: Scale) -> io::Result<Vec<Row>> {
    let mut files: Vec<(PathBuf, bool)> = Vec::new();
    for (dir, killed) in [
        (runs.to_path_buf(), false),
        (runs.join(crate::row::KILLED_DIR), true),
    ] {
        if let Ok(rd) = std::fs::read_dir(dir.join(scale.as_str())) {
            let paths = rd.flatten().map(|e| e.path());
            let rows = paths.filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"));
            files.extend(rows.map(|p| (p, killed)));
        }
    }
    // A row's file is named by when it was measured.
    files.sort_by(|a, b| b.0.file_name().cmp(&a.0.file_name()));
    let mut newest: BTreeMap<String, String> = BTreeMap::new();
    let mut out = Vec::new();
    for (p, killed) in files {
        let r = Row::read(&p)?;
        let refused = !killed
            && !(crate::gate::empty_phases(&r).is_empty()
                && crate::gate::short_passes(&r).is_empty());
        if refused || r.machine.mem_limit_bytes.is_none() {
            continue;
        }
        let of = newest
            .entry(r.class_unbounded())
            .or_insert_with(|| r.sha.clone());
        if *of == r.sha {
            out.push(r);
        }
    }
    Ok(out)
}

/// The rows of `scale` a class is read by, handed to `each` class by
/// class and newest first with the guarantees a newer row of the class
/// took: each guarantee's is the class's newest row that `each` answers
/// with it, and a row with a phase that did no operation is none
/// (`gate::empty_phases`). Returns each class's newest row. The one walk,
/// so that the figures and `bench cells` are of the same rows.
pub(crate) fn newest_rows(
    runs: &Path,
    scale: Scale,
    mut each: impl FnMut(&str, &Row, &[Guarantee]) -> io::Result<Vec<Guarantee>>,
) -> io::Result<BTreeMap<String, Row>> {
    let dir = runs.join(scale.as_str());
    // A class's rows by when they were banked, and its newest row, which
    // the copies are chosen by and the ratio figures drawn from. The other
    // rows are read again one at a time below: a scale's rows together
    // are hundreds of megabytes parsed.
    let mut latest: BTreeMap<String, Row> = BTreeMap::new();
    let mut classes: BTreeMap<String, Vec<(String, PathBuf)>> = BTreeMap::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let r = Row::read(&p)?;
            // A row with a phase that did no operation is refused as a
            // killed one is (`gate::empty_phases`), and so is one with a
            // pass under the minimum (`gate::short_passes`): none of it is
            // drawn.
            if !crate::gate::empty_phases(&r).is_empty()
                || !crate::gate::short_passes(&r).is_empty()
            {
                continue;
            }
            let c = r.class();
            classes
                .entry(c.clone())
                .or_default()
                .push((r.utc.clone(), p));
            match latest.get(&c) {
                Some(have) if have.utc >= r.utc => {}
                _ => {
                    latest.insert(c, r);
                }
            }
        }
    }
    for (class, rows) in &mut classes {
        rows.sort_by(|a, b| b.cmp(a));
        let mut drawn: Vec<Guarantee> = Vec::new();
        for (i, (_, path)) in rows.iter().enumerate() {
            if GUARANTEES.iter().all(|g| drawn.contains(g)) {
                break;
            }
            let took = if i == 0 {
                each(class, &latest[class.as_str()], &drawn)?
            } else {
                each(class, &Row::read(path)?, &drawn)?
            };
            for g in took {
                if !drawn.contains(&g) {
                    drawn.push(g);
                }
            }
        }
    }
    Ok(latest)
}

/// The name of the figure of the three durable engines over the ladder
/// (`render_overview`).
pub const OVERVIEW_FIGURE: &str = "overview";

/// The overview's arms of a row, in the order its key names them.
fn overview_arms(row: &Row) -> [&'static str; 3] {
    ["supdb", "lmdb", crate::cells::rocksdb_in(row)[0].0]
}

/// The overview's panels but its mixes: workload, quantity and words. The
/// mixes stand before the last.
const OVERVIEW: [(&str, &str, &str); 5] = [
    ("load", "ops_per_s", "Load in key order, keys/s"),
    ("load-shuffled", "ops_per_s", "Load shuffled, keys/s"),
    ("read", "reads_per_s_1t", "Point reads, reads/s"),
    ("scan", "entries_per_s", "Ordered scans, entries/s"),
    (
        "recover-shuffled",
        "open_ms",
        "Open after a crash, ms (less is better)",
    ),
];

/// The mixes the overview draws, by letter, with their words.
const OVERVIEW_MIXES: [(char, &str); 3] = [
    ('A', "half updates"),
    ('B', "5% updates"),
    ('F', "half RMW"),
];

/// The families the overview draws its mixes from, the first the row holds
/// whole: YCSB's own workloads, and the mixes that draw as YCSB does and
/// commit a hundred writes at a time, each with the name its panels call it
/// by.
const OVERVIEW_FAMILIES: [(&str, &str); 2] = [(crate::ycsb::FAMILY, "YCSB"), ("mix100s", "Mix")];

/// The overview's panels in their order, its mixes of one family.
fn overview_panels((family, name): (&str, &str)) -> Vec<(String, String, String)> {
    let own = |(w, q, words): (&str, &str, &str)| (w.into(), q.into(), words.into());
    let mixes = OVERVIEW_MIXES.map(|(letter, words)| {
        (
            format!("{family}-{letter}"),
            "ops_per_s".into(),
            format!("{name} {letter}, {words}, ops/s"),
        )
    });
    let (before, after) = OVERVIEW.split_at(4);
    before
        .iter()
        .copied()
        .map(own)
        .chain(mixes)
        .chain(after.iter().copied().map(own))
        .collect()
}

/// Small multiples of the durable engines over the ladder, from the newest
/// row of the suite's shape that holds every panel for every arm over the
/// scale's whole ladder, into `LATEST`, and from the newest such row of ids
/// into `LATEST_IDS`: one panel a workload, one machine, and the sittings said
/// where there was more than one.
/// Nothing where no row holds it.
fn render_overview(runs: &Path, scale: Scale, out: &Path) -> io::Result<Vec<Rendered>> {
    let Ok(rd) = std::fs::read_dir(runs.join(scale.as_str())) else {
        return Ok(Vec::new());
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    // A row's file is named by when it was measured.
    files.sort();
    let mut rendered: Vec<Rendered> = Vec::new();
    let mut wanted = vec![LATEST, LATEST_IDS];
    for p in files.iter().rev() {
        if wanted.is_empty() {
            break;
        }
        let row = Row::read(p)?;
        let dir = if row.suite_shape() {
            LATEST
        } else if row.keys == crate::workload::KeyShape::Ids
            && row.value_size == VALUE_SIZE
            && row.compress == crate::run::COMPRESS
        {
            LATEST_IDS
        } else {
            continue;
        };
        if !wanted.contains(&dir) {
            continue;
        }
        let Some(svg) = overview(&row) else { continue };
        wanted.retain(|w| *w != dir);
        let to = out.join(dir);
        std::fs::create_dir_all(&to)?;
        let path = to.join(format!("{}-{OVERVIEW_FIGURE}.svg", scale.as_str()));
        std::fs::write(&path, svg)?;
        rendered.push(Rendered {
            path,
            title: OVERVIEW_FIGURE.into(),
            guarantee: Guarantee::Durable,
            utc: row.utc,
        });
    }
    Ok(rendered)
}

/// The overview of one row, or `None` where a panel lacks an arm or a rung
/// of the row's ladder.
fn overview(row: &Row) -> Option<String> {
    OVERVIEW_FAMILIES
        .into_iter()
        .find_map(|family| overview_of(row, family))
}

/// The overview with its mixes of one family.
fn overview_of(row: &Row, family: (&str, &str)) -> Option<String> {
    let of = overview_panels(family);
    let arms = overview_arms(row);
    let (comparisons, _) = comparisons(row, &[]);
    let mut panels: Vec<Vec<&Curve>> = Vec::new();
    for (workload, quantity, _) in &of {
        let c = comparisons.iter().find(|c| {
            asked_today(&c.workload, &c.quantity) == (workload.as_str(), quantity.as_str())
                && c.guarantee == Guarantee::Durable
        })?;
        panels.push(
            arms.iter()
                .map(|a| c.curves.iter().find(|k| k.arm == *a))
                .collect::<Option<_>>()?,
        );
    }
    let sizes: Vec<u64> = panels[0][0].points.iter().map(|p| p.size).collect();
    let same = |c: &Curve| c.points.iter().map(|p| p.size).eq(sizes.iter().copied());
    // A curve wants three rungs, and a panel wants its arms at the same.
    if sizes.len() < 3 || !panels.iter().flatten().all(|c| same(c)) {
        return None;
    }
    let (smin, smax) = (sizes[0], sizes[sizes.len() - 1]);

    const COLS: usize = 4;
    const PW: f64 = 228.0;
    const PH: f64 = 200.0;
    const TOP_AT: f64 = 78.0;
    // Inside a panel: the plot's place and its size.
    const PL: f64 = 44.0;
    const PT: f64 = 30.0;
    const PLOT_W: f64 = 170.0;
    const PLOT_H: f64 = 130.0;
    let width = 12.0 + COLS as f64 * PW;
    let height = TOP_AT + (panels.len().div_ceil(COLS)) as f64 * PH + 4.0;
    let mut s = String::new();
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" font-family="{FONT}" fill="{INK}">
<title>Supdb, LMDB and RocksDB over the ladder of store sizes, every commit durable</title>
<rect width="{width}" height="{height}" fill="white"/>"#,
    );
    // The key: a stroke as each curve has it, and the engine's name.
    let mut kx = 12.0;
    for arm in arms {
        let (col, dash) = style(arm);
        let _ = writeln!(
            s,
            r#"<line x1="{kx}" y1="20" x2="{}" y2="20" stroke="{col}" stroke-width="2.2"{}/>
<text x="{}" y="24.5" font-size="13" font-weight="600">{}</text>"#,
            kx + 30.0,
            dash_attr(dash),
            kx + 37.0,
            match arm {
                "supdb" => "Supdb",
                "lmdb" => "LMDB",
                _ => "RocksDB",
            }
        );
        kx += 118.0;
    }
    let reps = panels[0][0].points[0].samples.len();
    let _ = writeln!(
        s,
        r#"<text x="12" y="46" font-size="11" fill="{MUTED}">{}</text>
<text x="12" y="61" font-size="11" fill="{MUTED}">{}</text>"#,
        esc(&format!(
            "One thread, {}-byte values. Commits are durable: {} each in the loads, {}. Across: keys in the store. Median of {reps} rounds, and its interval.",
            row.value_size,
            of_a_commit(row.commits.load, "new key"),
            if family.0 == crate::ycsb::FAMILY {
                format!("{} in YCSB", of_a_commit(row.commits.ycsb, "write"))
            } else {
                format!("{} in the mixes", of_a_commit(row.commits.mix, "update"))
            }
        )),
        esc(&format!(
            "{} · {} · {}-{}-{}{}",
            row.class(),
            &row.sha[..row.sha.len().min(7)],
            &row.utc[..4],
            &row.utc[4..6],
            &row.utc[6..8],
            match row.resumptions.len() {
                0 => String::new(),
                n => format!(" · {} sittings, each round of one", n + 1),
            }
        ))
    );
    let (lx0, lx1) = ((smin as f64).log10(), (smax as f64).log10());
    for (i, (curves, (_, _, words))) in panels.iter().zip(&of).enumerate() {
        let ox = 12.0 + (i % COLS) as f64 * PW + PL;
        let oy = TOP_AT + (i / COLS) as f64 * PH + PT;
        let ymax = curves
            .iter()
            .flat_map(|c| c.points.iter().map(|p| p.hi))
            .fold(1e-9, f64::max);
        let (ytop, yticks) = nice_axis(ymax);
        let x = |size: u64| ox + 4.0 + ((size as f64).log10() - lx0) / (lx1 - lx0) * PLOT_W;
        let y = |v: f64| oy + PLOT_H - v / ytop * PLOT_H;
        let _ = writeln!(
            s,
            r#"<text x="{}" y="{}" font-size="12" font-weight="600">{}</text>"#,
            ox - PL,
            oy - 14.0,
            esc(words)
        );
        for t in &yticks {
            let yy = oy + PLOT_H - t / ytop * PLOT_H;
            let _ = writeln!(
                s,
                r#"<line x1="{ox}" y1="{yy:.1}" x2="{}" y2="{yy:.1}" stroke="{}" stroke-width="1"/>
<text x="{}" y="{:.1}" font-size="10" text-anchor="end" fill="{MUTED}">{}</text>"#,
                ox + PLOT_W + 8.0,
                if *t == 0.0 { RULE } else { "#ececec" },
                ox - 5.0,
                yy + 3.5,
                si(*t)
            );
        }
        let mut decade = 10u64.pow(lx0.ceil() as u32);
        while decade <= smax {
            let _ = writeln!(
                s,
                r#"<text x="{:.1}" y="{}" font-size="10" text-anchor="middle" fill="{MUTED}">{}</text>"#,
                x(decade),
                oy + PLOT_H + 14.0,
                pow_label(decade)
            );
            decade *= 10;
        }
        for c in curves {
            let mut d = String::new();
            for (i, p) in c.points.iter().enumerate() {
                let op = if i == 0 { "M" } else { "L" };
                let _ = write!(d, "{op}{:.1},{:.1} ", x(p.size), y(p.hi));
            }
            for p in c.points.iter().rev() {
                let _ = write!(d, "L{:.1},{:.1} ", x(p.size), y(p.lo));
            }
            let _ = writeln!(
                s,
                r#"<path d="{d}Z" fill="{}" fill-opacity="0.12"/>"#,
                style(&c.arm).0
            );
        }
        // Supdb's curve last, over the others.
        for c in curves.iter().rev() {
            let (col, dash) = style(&c.arm);
            let mut d = String::new();
            for (i, p) in c.points.iter().enumerate() {
                let op = if i == 0 { "M" } else { "L" };
                let _ = write!(d, "{op}{:.1},{:.1} ", x(p.size), y(p.median));
            }
            let _ = writeln!(
                s,
                r#"<path d="{d}" fill="none" stroke="{col}" stroke-width="2" stroke-linejoin="round"{}/>"#,
                dash_attr(dash)
            );
        }
    }
    s.push_str("</svg>\n");
    Some(s)
}

/// What a commit holds, in words: `1,000 puts`, `1 update`.
pub(crate) fn of_a_commit(n: u64, what: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{} {what}{s}", crate::readme::count(n as usize))
}

/// A stroke's dash as an attribute, or nothing for a whole line.
pub(crate) fn dash_attr(dash: &str) -> String {
    if dash.is_empty() {
        String::new()
    } else {
        format!(r#" stroke-dasharray="{dash}""#)
    }
}

/// The name of the figure of a bounded read against the store's ratio to
/// its bound, and of its copy under `LATEST` (`render_ratios`).
pub const RATIO_FIGURE: &str = "ooc-read-reads_per_s-by-ratio";

/// A store of `size` records of `r`'s shape over `r`'s bound: the
/// records' bytes, key and value, as the ratio figure's x.
fn store_to_bound(r: &Row, size: u64) -> f64 {
    let bound = r.machine.mem_limit_bytes.expect("a bounded row") as f64;
    size as f64 * (r.keys.key_len() + r.value_size) as f64 / bound
}

/// The figures of a bounded point read against the store's ratio to its
/// bound: for each machine and shape of keys and values whose rows at the
/// newest row's commit reach two ratios or more, every rung of each a
/// point at its records' bytes over the bound, the newest row's where two
/// hold one, and a line joining the rungs of one row and no others, since
/// two rows may be of two machines, into
/// `out/<class without the bound>/`. The newest suite-shaped set's figure
/// takes a copy under `LATEST`, and the same machine's rows of values that
/// do not compress (`/c0`) theirs beside it, suffixed `-c0`, so bench/DESIGN.md
/// embeds the first by a path that survives a change of host. A row the bound
/// killed an arm in (`runs/killed/`) is read as the others are: its arms
/// that ran are points, and each kill is drawn at its ratio, marked and
/// named, so the figure never drops the point that most needs reading.
fn render_ratios(bounded: &[Row], out: &Path) -> io::Result<Vec<Rendered>> {
    let mut groups: BTreeMap<String, Vec<&Row>> = BTreeMap::new();
    for r in bounded {
        groups.entry(r.class_unbounded()).or_default().push(r);
    }
    let mut written = Vec::new();
    let mut drawn: BTreeMap<String, (String, Rendered)> = BTreeMap::new();
    for (group, rows) in &groups {
        let mut arms: BTreeMap<String, Vec<At>> = BTreeMap::new();
        // The row each arm's rung is taken from: the newest that holds it.
        let mut held: BTreeSet<(String, u64, u64)> = BTreeSet::new();
        let mut kills: Vec<(String, f64, String)> = Vec::new();
        for (of, r) in rows.iter().enumerate() {
            let run = reps_run(r);
            let bound = r.machine.mem_limit_bytes.expect("a bounded row");
            let mut here: Vec<(String, u64, u64)> = Vec::new();
            for k in &r.killed {
                let at = (k.arm.clone(), bound, k.size);
                if !held.contains(&at) && !here.contains(&at) {
                    kills.push((k.arm.clone(), store_to_bound(r, k.size), k.after()));
                    here.push(at);
                }
            }
            for m in r.measurements.iter().filter(|m| {
                asked_today(&m.workload, &m.quantity) == ("read", "reads_per_s_1t")
                    && m.guarantee == Guarantee::Durable
                    && !prices_a_mechanism(&m.arm)
            }) {
                let Some(size) = m.size else { continue };
                let at = (m.arm.clone(), bound, size);
                if held.contains(&at) {
                    continue;
                }
                arms.entry(m.arm.clone()).or_default().push(At {
                    ratio: store_to_bound(r, size),
                    point: Point::new(size, &m.samples, run[&(m.arm.as_str(), size)]),
                    row: of,
                });
                here.push(at);
            }
            held.extend(here);
        }
        let ratios: Vec<f64> = arms
            .values()
            .flatten()
            .map(|a| a.ratio)
            .chain(kills.iter().map(|(_, x, _)| *x))
            .collect();
        let distinct = ratios
            .iter()
            .map(|x| (x * 100.0).round() as u64)
            .collect::<BTreeSet<_>>();
        if distinct.len() < 2 {
            continue;
        }
        let newest = rows
            .iter()
            .max_by_key(|r| r.utc.clone())
            .expect("a group has a row");
        let order = arm_order(arms.keys());
        let mut curves: Vec<(String, Vec<At>)> = order
            .iter()
            .filter_map(|a| {
                arms.remove(a).map(|mut pts| {
                    pts.sort_by(|a, b| a.ratio.total_cmp(&b.ratio));
                    (a.clone(), pts)
                })
            })
            .collect();
        curves.reverse();
        kills.sort_by(|a, b| {
            a.1.partial_cmp(&b.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.0.cmp(&b.0))
        });
        let (svg, title) = ratio_figure(newest, group, rows, &curves, &kills);
        let sub = out.join(group.replace('/', "_"));
        std::fs::create_dir_all(&sub)?;
        let path = sub.join(format!("{RATIO_FIGURE}.svg"));
        std::fs::write(&path, &svg)?;
        let r = Rendered {
            path,
            title,
            guarantee: Guarantee::Durable,
            utc: newest.utc.clone(),
        };
        drawn.insert(group.clone(), (newest.utc.clone(), r.clone()));
        written.push(r);
    }
    // The copies: the newest suite-shaped group's, and the same machine's
    // group of values that do not compress.
    let newest_suite = groups
        .iter()
        .filter(|(g, rows)| drawn.contains_key(*g) && rows[0].suite_shape())
        .max_by_key(|(g, _)| drawn[*g].0.clone())
        .map(|(g, rows)| (g.clone(), rows[0]));
    if let Some((g, row)) = newest_suite {
        let to = out.join(LATEST);
        std::fs::create_dir_all(&to)?;
        let mut c0 = row.clone();
        c0.compress = 0.0;
        for (group, suffix) in [(g, ""), (c0.class_unbounded(), "-c0")] {
            if let Some((_, r)) = drawn.get(&group) {
                let copy = to.join(format!("{RATIO_FIGURE}{suffix}.svg"));
                std::fs::copy(&r.path, &copy)?;
                written.push(Rendered {
                    path: copy,
                    ..r.clone()
                });
            }
        }
    }
    Ok(written)
}

/// A rung of the ratio figure: its store over its bound, what was read there,
/// and which of the group's rows it is of.
struct At {
    ratio: f64,
    point: Point,
    row: usize,
}

/// An arm's rungs a row at a time, each row's in the order of the ratio.
fn by_row(pts: &[At]) -> Vec<Vec<&At>> {
    let rows: BTreeSet<usize> = pts.iter().map(|a| a.row).collect();
    rows.iter()
        .map(|r| pts.iter().filter(|a| a.row == *r).collect())
        .collect()
}

/// One figure of a bounded read against the store's ratio to its bound:
/// the ratio on a log axis ticked at one, two, five and ten and their
/// decades, the rate linear from zero, a curve per arm labelled at its
/// right end, the CI as a band; the title supdb's factor against each
/// comparator at the largest ratio.
fn ratio_figure(
    newest: &Row,
    group: &str,
    drawn_rows: &[&Row],
    curves: &[(String, Vec<At>)],
    kills: &[(String, f64, String)],
) -> (String, String) {
    let xs: Vec<f64> = curves
        .iter()
        .flat_map(|(_, p)| p.iter().map(|a| a.ratio))
        .chain(kills.iter().map(|(_, x, _)| *x))
        .collect();
    let xmin = xs.iter().copied().fold(f64::INFINITY, f64::min);
    let xmax = xs.iter().copied().fold(0.0, f64::max);
    let ymax = curves
        .iter()
        .flat_map(|(_, p)| p.iter().map(|a| a.point.hi))
        .fold(0.0f64, f64::max)
        .max(1e-9);
    let (ytop, yticks) = nice_axis(ymax);
    let plot_w = W - LEFT - RIGHT;
    let plot_h = H - TOP - BOTTOM;
    let (lx0, lx1) = (xmin.log10() - 0.08, xmax.log10() + 0.08);
    let x = |r: f64| LEFT + (r.log10() - lx0) / (lx1 - lx0) * plot_w;
    let y = |v: f64| TOP + plot_h - (v / ytop) * plot_h;
    // The message: supdb against each comparator at the largest ratio.
    let at = |arm: &str| {
        curves
            .iter()
            .find(|(a, _)| a == arm)
            .and_then(|(_, p)| p.iter().find(|a| (a.ratio - xmax).abs() < 1e-9))
            .map(|a| a.point.reps())
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(m) = at("supdb") {
        // Each comparator drawn that stands for its engine, in their order.
        let drawn = |c: &&&str| curves.iter().any(|(a, _)| a == **c);
        for comp in (crate::cells::COMPARATORS.iter())
            .filter(|c| (drawn_rows.iter()).any(|r| crate::cells::stands_for_engine(r, c)))
            .filter(drawn)
        {
            // A rate, and the cell's verdict by the one rule.
            let Some(standing) = at(comp).and_then(|c| standing("reads_per_s", m, c)) else {
                continue;
            };
            let part = match said(&standing, pretty(comp)) {
                Some((Verdict::Level, name)) => format!("level with {name}"),
                Some((_, phrase)) => phrase,
                None => continue,
            };
            // The word once, where one after another is ahead: three of them
            // with it are wider than the figure.
            let again = " ahead of ";
            parts.push(match parts.last() {
                Some(p) if p.contains(again) || p.contains("× of ") => part.replace(again, " of "),
                _ => part,
            });
        }
    }
    let killed: Vec<String> = kills
        .iter()
        .filter(|(a, _, _)| a == "supdb")
        .map(|(_, x, _)| format!("{x:.1}×"))
        .collect();
    let title = match (killed.is_empty(), parts.is_empty()) {
        (false, _) => format!(
            "supdb was killed under its bound at {}",
            killed.join(" and ")
        ),
        (true, true) => format!("Point reads at {xmax:.1}× the bound"),
        (true, false) => format!("At {xmax:.1}× its bound supdb reads {}", parts.join(", ")),
    };
    let context = "Point reads under a memory bound, throughput against the store's records over the bound, durable per batch";
    // The bounds the rows ran under and the divisors their counts were
    // divided by (`Plan::at_rung`), each as the rows record it.
    let rows = drawn_rows.len();
    let bounds: BTreeSet<u64> = drawn_rows
        .iter()
        .filter_map(|r| r.machine.mem_limit_bytes)
        .map(|b| b >> 20)
        .collect();
    let divisors: BTreeSet<u64> = drawn_rows
        .iter()
        .flat_map(|r| &r.measurements)
        .filter(|m| m.workload == crate::run::AUDIT_WORKLOAD && m.quantity == "ops_div")
        .flat_map(|m| m.samples.iter().map(|d| *d as u64))
        .collect();
    let list = |set: &BTreeSet<u64>| {
        set.iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let divided = if divisors.is_empty() {
        String::new()
    } else {
        format!(" · counts divided by {}", list(&divisors))
    };
    let provenance = format!(
        "{group} · {} · bounds {} MiB{divided} · {} · {}-{}-{}",
        if rows == 1 {
            "1 row".to_string()
        } else {
            format!("{rows} rows")
        },
        list(&bounds),
        &newest.sha[..newest.sha.len().min(7)],
        &newest.utc[..4],
        &newest.utc[4..6],
        &newest.utc[6..8],
    );
    let mut s = String::new();
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" viewBox="0 0 {W} {H}" font-family="{FONT}" fill="{INK}">
<rect width="{W}" height="{H}" fill="white"/>
<text x="{LEFT}" y="28" font-size="{}" font-weight="600">{}</text>
<text x="{LEFT}" y="47" font-size="12">{}</text>
<text x="{}" y="64" font-size="11" fill="{MUTED}">{}</text>"#,
        if title.chars().count() > 90 { 13 } else { 15 },
        esc(&title),
        esc(context),
        LEFT - 62.0,
        esc(&provenance)
    );
    let mut notes = Vec::new();
    if rows > 1 {
        notes.push(
            "A line joins the sizes of one row; two rows may be of two machines of the class."
                .to_string(),
        );
    }
    let sittings: Vec<usize> = drawn_rows.iter().map(|r| r.resumptions.len() + 1).collect();
    let most = sittings.iter().max().copied().unwrap_or(1);
    if most > 1 {
        notes.push(format!(
            "A row is of {} sittings, each round of one.",
            if sittings.iter().all(|n| *n == most) {
                most.to_string()
            } else {
                format!("up to {most}")
            }
        ));
    }
    if !notes.is_empty() {
        let _ = writeln!(
            s,
            r#"<text x="{LEFT}" y="{}" font-size="11" fill="{MUTED}">{}</text>"#,
            TOP - 8.0,
            esc(&notes.join(" "))
        );
    }
    let _ = writeln!(
        s,
        r#"<line x1="{LEFT}" y1="{}" x2="{}" y2="{}" stroke="{RULE}" stroke-width="1"/>
<line x1="{LEFT}" y1="{TOP}" x2="{LEFT}" y2="{}" stroke="{RULE}" stroke-width="1"/>"#,
        TOP + plot_h,
        LEFT + plot_w,
        TOP + plot_h,
        TOP + plot_h
    );
    let mut decade = 10f64.powf(xmin.log10().floor());
    while decade <= xmax * 1.0001 {
        for m in [1.0, 2.0, 5.0] {
            let t = decade * m;
            if t < xmin * 0.999 || t > xmax * 1.001 {
                continue;
            }
            let xx = x(t);
            let _ = writeln!(
                s,
                r#"<line x1="{xx:.1}" y1="{}" x2="{xx:.1}" y2="{}" stroke="{RULE}" stroke-width="1"/>
<text x="{xx:.1}" y="{}" font-size="11" text-anchor="middle" fill="{MUTED}">{}×</text>"#,
                TOP + plot_h,
                TOP + plot_h + 6.0,
                TOP + plot_h + 20.0,
                if t >= 1.0 {
                    format!("{t:.0}")
                } else {
                    format!("{t:.1}")
                }
            );
        }
        decade *= 10.0;
    }
    let _ = writeln!(
        s,
        r#"<text x="{}" y="{}" font-size="11" text-anchor="end" fill="{MUTED}">store / bound</text>"#,
        LEFT + plot_w,
        TOP + plot_h + 36.0
    );
    for t in &yticks {
        let yy = y(*t);
        let _ = writeln!(
            s,
            r#"<line x1="{}" y1="{yy:.1}" x2="{LEFT}" y2="{yy:.1}" stroke="{RULE}" stroke-width="1"/>
<text x="{}" y="{:.1}" font-size="11" text-anchor="end" fill="{MUTED}">{}</text>"#,
            LEFT - 5.0,
            LEFT - 9.0,
            yy + 4.0,
            si(*t)
        );
    }
    let _ = writeln!(
        s,
        r#"<text x="{}" y="{}" font-size="11" text-anchor="start" fill="{MUTED}">reads/s</text>"#,
        LEFT - 62.0,
        TOP - 8.0
    );
    for (arm, pts) in curves {
        let (col, _) = style(arm);
        for of in by_row(pts).iter().filter(|of| of.len() > 1) {
            let hi = of.iter().map(|a| (a.ratio, a.point.hi));
            let lo = of.iter().rev().map(|a| (a.ratio, a.point.lo));
            let mut d = String::new();
            for (i, (r, v)) in hi.chain(lo).enumerate() {
                let op = if i == 0 { "M" } else { "L" };
                let _ = write!(d, "{op}{:.1},{:.1} ", x(r), y(v));
            }
            d.push('Z');
            let _ = writeln!(s, r#"<path d="{d}" fill="{col}" fill-opacity="0.10"/>"#);
        }
    }
    let mut labels: Vec<(f64, String, &str)> = Vec::new();
    for (arm, pts) in curves {
        let (col, dash) = style(arm);
        let dash_attr = dash_attr(dash);
        let width = if arm.starts_with("supdb") { 2.0 } else { 1.6 };
        for of in by_row(pts) {
            let mut d = String::new();
            for (i, a) in of.iter().enumerate() {
                let op = if i == 0 { "M" } else { "L" };
                let _ = write!(d, "{op}{:.1},{:.1} ", x(a.ratio), y(a.point.median));
            }
            if of.len() > 1 {
                let _ = writeln!(
                    s,
                    r#"<path d="{d}" fill="none" stroke="{col}" stroke-width="{width}" stroke-linejoin="round" stroke-linecap="round"{dash_attr}/>"#
                );
            }
            for a in of {
                let _ = writeln!(
                    s,
                    r#"<line x1="{0:.1}" y1="{1:.1}" x2="{0:.1}" y2="{2:.1}" stroke="{col}" stroke-width="1"/>
<circle cx="{0:.1}" cy="{3:.1}" r="3" fill="{col}"/>"#,
                    x(a.ratio),
                    y(a.point.lo),
                    y(a.point.hi),
                    y(a.point.median)
                );
            }
        }
        if let Some(last) = pts.last() {
            labels.push((y(last.point.median), pretty(arm).to_string(), col));
        }
    }
    labels.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    const GAP: f64 = 13.0;
    let (ymin, ymax_) = (TOP + 4.0, TOP + plot_h - 2.0);
    let mut placed: Vec<f64> = labels.iter().map(|l| l.0.clamp(ymin, ymax_)).collect();
    for i in 1..placed.len() {
        if placed[i] - placed[i - 1] < GAP {
            placed[i] = placed[i - 1] + GAP;
        }
    }
    if let Some(last) = placed.last().copied() {
        if last > ymax_ {
            let shift = last - ymax_;
            for p in placed.iter_mut() {
                *p -= shift;
            }
        }
    }
    for i in (0..placed.len().saturating_sub(1)).rev() {
        if placed[i + 1] - placed[i] < GAP {
            placed[i] = placed[i + 1] - GAP;
        }
    }
    let lx = LEFT + plot_w + 8.0;
    for ((_, text, col), py) in labels.iter().zip(&placed) {
        let _ = writeln!(
            s,
            r#"<text x="{lx:.1}" y="{:.1}" font-size="11" fill="{col}">{}</text>"#,
            py + 4.0,
            esc(text)
        );
    }
    // Each kill at its ratio on the axis, a cross in the arm's colour and
    // its name above, stacked where several fell at one ratio.
    let mut stacked: BTreeMap<u64, usize> = BTreeMap::new();
    for (arm, r, after) in kills {
        let (col, _) = style(arm);
        let (xx, yy) = (x(*r), TOP + plot_h);
        let n = stacked.entry((r * 1000.0).round() as u64).or_insert(0);
        let ty = yy - 10.0 - 13.0 * *n as f64;
        *n += 1;
        let _ = writeln!(
            s,
            r#"<path d="M{:.1},{:.1} L{:.1},{:.1} M{:.1},{:.1} L{:.1},{:.1}" stroke="{col}" stroke-width="2"/>
<text x="{xx:.1}" y="{ty:.1}" font-size="11" text-anchor="end" fill="{col}">{} killed{}</text>"#,
            xx - 4.0,
            yy - 4.0,
            xx + 4.0,
            yy + 4.0,
            xx - 4.0,
            yy + 4.0,
            xx + 4.0,
            yy - 4.0,
            esc(pretty(arm)),
            esc(after)
        );
    }
    s.push_str("</svg>\n");
    (s, title)
}

/// The guarantees a figure compares within, each drawn from its own newest
/// row (`render_all`).
const GUARANTEES: [Guarantee; 3] = [Guarantee::Durable, Guarantee::Buffered, Guarantee::Memory];

/// The directory under a scale's figures that holds a copy of the newest
/// class's set.
pub const LATEST: &str = "latest";

/// The directory under a scale's figures that holds a copy of the newest
/// set of ids (`KeyShape::Ids`), beside `LATEST`: the same figures over keys
/// that are no run of numbers.
pub const LATEST_IDS: &str = "latest-ids";

/// The order a figure's curves are drawn in, the first last and so on
/// top: the arms either roster names, in the rosters' order with the
/// default first (a bounded row's arms are not all in `ARMS`), then any
/// arm of the row that neither names, by name. A row is history and the
/// rosters are today's, so they order the curves and never choose them:
/// a comparator retired since a row was banked is still that row's. The
/// rosters are taken as a host that builds every arm has them
/// (`engines::drawn_order`), not as this build does, so the order is a
/// function of the row and the renderer on every host.
fn arm_order<'a>(present: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut order: Vec<String> = crate::engines::drawn_order()
        .iter()
        .map(|a| a.to_string())
        .collect();
    let mut rest: Vec<String> = present.filter(|a| !order.contains(*a)).cloned().collect();
    rest.sort();
    order.extend(rest);
    order
}

/// The samples a quantile needs before a figure draws it: a hundred for a
/// p99, a thousand for a p99.9, and none for any other quantity.
pub fn samples_needed(quantity: &str) -> Option<u64> {
    match quantity {
        "p99_us" | "commit_p99_us" => Some(100),
        "p999_us" | "commit_p999_us" => Some(1000),
        _ => None,
    }
}

/// Whether `m`, where it is a tail, was taken over samples enough to hold
/// its quantile in every rep, by the count its row records beside it: a
/// commit tail's `commits`, the rewrite's read tail's `reads`, any other
/// read tail's phase `ops`. A tail whose row records no count is not drawn.
pub fn tail_holds(row: &Row, m: &crate::row::Measurement) -> bool {
    let Some(need) = samples_needed(&m.quantity) else {
        return true;
    };
    let count = if m.quantity.starts_with("commit_") {
        "commits"
    } else if crate::run::is_beside_unpaced(&m.workload) || crate::run::is_beside_paced(&m.workload)
    {
        "reads"
    } else {
        "ops"
    };
    row.measurements
        .iter()
        .find(|c| {
            c.workload == m.workload && c.arm == m.arm && c.size == m.size && c.quantity == count
        })
        .is_some_and(|c| !c.samples.is_empty() && c.samples.iter().all(|n| *n >= need as f64))
}

/// Gives each arm of a workload that offers a rate what it took of it
/// (`Took`), from the updates it made in every rep: an arm has held the
/// rate where it held it in all of them. One that did not has no reads or
/// tails of the reps it missed, and stands in those quantities by the miss
/// (`cells::standing`), beside the arms that have them.
fn mark_missed(groups: &mut Groups) {
    let mut took: BTreeMap<(String, Guarantee, String, u64), Took> = BTreeMap::new();
    for ((workload, quantity, _, guarantee), arms) in groups.iter() {
        let offered = crate::run::offered_rate(workload);
        let Some(offered) = offered.filter(|_| quantity == "updates_per_s") else {
            continue;
        };
        for (arm, p) in arms
            .iter()
            .flat_map(|(a, ps)| ps.iter().map(move |p| (a, p)))
        {
            let held = |made: &f64| crate::run::held_rate(offered, *made);
            took.insert(
                (workload.clone(), *guarantee, arm.clone(), p.size),
                Took {
                    held: p.samples.iter().all(held),
                    made: p.median,
                },
            );
        }
    }
    for ((workload, quantity, _, guarantee), arms) in groups.iter_mut() {
        if quantity == "updates_per_s" {
            continue;
        }
        let of = took
            .iter()
            .filter(|((w, g, ..), _)| w == workload && g == guarantee);
        for ((_, _, arm, size), t) in of {
            let points = arms.entry(arm.clone()).or_default();
            match points.iter_mut().find(|p| p.size == *size) {
                Some(p) => p.took = Some(*t),
                None if !t.held => points.push(Point {
                    took: Some(*t),
                    ..Point::new(*size, &[], 0)
                }),
                None => {}
            }
        }
        arms.retain(|_, points| !points.is_empty());
    }
}

/// The row's comparisons, but for the guarantees in `drawn`, which a newer
/// row of its class gave, and the row's floors.
pub(crate) fn comparisons(row: &Row, drawn: &[Guarantee]) -> (Vec<Comparison>, Floors) {
    let mut groups: Groups = BTreeMap::new();
    let run = reps_run(row);
    // (workload, suffix, guarantee, arm, rung) -> the two parts' samples
    // and unit.
    type Part<'a> = Option<(&'a Vec<f64>, &'a String)>;
    let mut parts: BTreeMap<(&str, &str, Guarantee, &str, u64), [Part; 2]> = BTreeMap::new();
    let mut floors = Floors::default();
    let mut rungs: Vec<f64> = Vec::new();
    for m in row.measurements.iter().filter(|m| {
        !crate::gate::is_audit(&m.workload)
            && !crate::run::is_ops(&m.quantity)
            && !crate::run::is_secs(&m.quantity)
            && !crate::run::is_cpu(&m.quantity)
            && !crate::run::is_tail_count(&m.quantity)
            && tail_holds(row, m)
    }) {
        // Before its interval is drawn: an older row is read for the
        // guarantees no newer one drew, which is most often none of its.
        if m.arm == FLOOR_ARM && m.size.is_some() {
            if m.workload == crate::run::WAL_FLOOR_RUNG {
                rungs.push(Samples::new(m.samples.clone()).median());
            }
            continue;
        }
        if m.size.is_some() && drawn.contains(&m.guarantee) {
            continue;
        }
        let Some(size) = m.size else {
            if m.arm == FLOOR_ARM {
                let med = Samples::new(m.samples.clone()).median();
                match m.workload.as_str() {
                    "wal-floor" => floors.wal_ops_s = Some(med),
                    "scan-floor" => floors.scan_bytes_s = Some(med),
                    _ => {}
                }
            }
            continue;
        };
        groups
            .entry((
                m.workload.clone(),
                m.quantity.clone(),
                m.unit.clone(),
                m.guarantee,
            ))
            .or_default()
            .entry(m.arm.clone())
            .or_default()
            .push(Point::new(size, &m.samples, run[&(m.arm.as_str(), size)]));
        // Read amplification's part, by the phase, the arm and the rung
        // it is of.
        let part = READ_PARTS
            .iter()
            .position(|p| crate::run::count_of(&m.quantity) == Some(*p));
        if let Some(part) = part {
            let suffix = &m.quantity[READ_PARTS[part].len()..];
            parts
                .entry((
                    m.workload.as_str(),
                    suffix,
                    m.guarantee,
                    m.arm.as_str(),
                    size,
                ))
                .or_default()[part] = Some((&m.samples, &m.unit));
        }
    }
    // Read amplification (`cells::READ_AMPLIFICATION`): the two parts
    // summed round by round, where an arm holds both for the same rounds.
    for ((workload, suffix, guarantee, arm, size), both) in parts {
        let [Some((own, unit)), Some((rest, _))] = both else {
            continue;
        };
        let whole = run[&(arm, size)];
        if own.len() != rest.len() || own.len() != whole {
            continue;
        }
        let sum: Vec<f64> = own.iter().zip(rest.iter()).map(|(a, b)| a + b).collect();
        groups
            .entry((
                workload.to_string(),
                format!("{READ_AMPLIFICATION}{suffix}"),
                unit.to_string(),
                guarantee,
            ))
            .or_default()
            .entry(arm.to_string())
            .or_default()
            .push(Point::new(size, &sum, whole));
    }
    mark_missed(&mut groups);
    let paced = crate::cells::is_paced(row);
    let mut out = Vec::new();
    for ((workload, quantity, unit, guarantee), mut arms) in groups {
        let order = arm_order(arms.keys());
        let mut curves: Vec<Curve> = order
            .iter()
            .filter_map(|a| arms.remove(a).map(|pts| (a.clone(), pts)))
            .map(|(arm, mut points)| {
                points.sort_by_key(|p| p.size);
                Curve { arm, points }
            })
            .collect();
        curves.reverse();
        // A figure is a comparison within a guarantee, and the memory
        // guarantee's two arms do not run the same workloads: FASTER has
        // no scan and reopens no store (`engines::ALLOWED_GAPS`), so the
        // held arm's scans, its E and its recoveries have nothing beside
        // them, and a row from before the held arm holds FASTER alone.
        // Those are cells of the row and no figure.
        if guarantee == Guarantee::Memory && curves.len() < 2 {
            continue;
        }
        out.push(Comparison {
            diagnostic: diagnostic(paced, &workload, &quantity),
            workload,
            quantity,
            unit,
            guarantee,
            curves,
        });
    }
    // Beside the rungs where the row has it there, over them all: the
    // figure's line is one.
    if !rungs.is_empty() {
        floors.wal_ops_s = Some(Samples::new(rungs).median());
    }
    (out, floors)
}

/// The row's figures into `out`, but for the guarantees in `drawn`, which
/// a newer row of its class drew.
fn render_row(row: &Row, out: &Path, drawn: &[Guarantee]) -> io::Result<Vec<Rendered>> {
    let (comparisons, floors) = comparisons(row, drawn);
    let mut written = Vec::new();
    for Comparison {
        workload,
        quantity,
        unit,
        guarantee,
        mut curves,
        diagnostic,
    } in comparisons
    {
        // A miss is a standing and no number to draw.
        for c in &mut curves {
            c.points.retain(|p| p.took.is_none_or(|t| t.held));
        }
        curves.retain(|c| !c.points.is_empty());
        let arms: Vec<String> = curves.iter().map(|c| c.arm.clone()).collect();
        curves.retain(|c| is_a_curve(&c.arm, &arms));
        if curves.is_empty() {
            continue;
        }
        let g = match guarantee {
            Guarantee::Durable => "durable",
            Guarantee::Buffered => "buffered",
            Guarantee::Memory => "memory",
        };
        let name = format!("{}-{workload}-{quantity}-{g}.svg", row.scale.as_str());
        let (svg, title) = figure(
            row, &workload, &quantity, &unit, guarantee, &curves, floors, diagnostic,
        );
        let path = out.join(name);
        std::fs::write(&path, svg)?;
        written.push(Rendered {
            path,
            title,
            guarantee,
            utc: row.utc.clone(),
        });
    }
    Ok(written)
}

#[allow(clippy::too_many_arguments)]
fn figure(
    row: &Row,
    workload: &str,
    quantity: &str,
    unit: &str,
    guarantee: Guarantee,
    curves: &[Curve],
    floors: Floors,
    diagnostic: bool,
) -> (String, String) {
    let record = row.keys.key_len() + row.value_size;
    let floor = floor_for(workload, quantity, guarantee, floors, record);
    let sizes: Vec<u64> = curves
        .iter()
        .flat_map(|c| c.points.iter().map(|p| p.size))
        .collect();
    let (smin, smax) = (
        *sizes.iter().min().unwrap_or(&10_000),
        *sizes.iter().max().unwrap_or(&10_000),
    );
    let ymax_curves = curves
        .iter()
        .flat_map(|c| c.points.iter().map(|p| p.hi))
        .fold(0.0f64, f64::max)
        .max(1e-9);
    // A floor within reach of the curves is drawn to scale; one far above
    // them would flatten every curve into the axis, so it is stated instead.
    let floor_on_scale = floor.filter(|(f, _)| *f <= ymax_curves * 3.0);
    let ymax = floor_on_scale.map_or(ymax_curves, |(f, _)| f.max(ymax_curves));
    let (ytop, yticks) = nice_axis(ymax);

    let plot_w = W - LEFT - RIGHT;
    let plot_h = H - TOP - BOTTOM;
    let (lx0, lx1) = ((smin as f64).log10() - 0.08, (smax as f64).log10() + 0.08);
    let x = |size: u64| LEFT + ((size as f64).log10() - lx0) / (lx1 - lx0) * plot_w;
    let y = |v: f64| TOP + plot_h - (v / ytop) * plot_h;

    let (title, context) = message(workload, guarantee, quantity, curves, smax, diagnostic);
    let provenance = format!(
        "{} · {} · {}-{}-{} · {}",
        row.class(),
        &row.sha[..row.sha.len().min(7)],
        &row.utc[..4],
        &row.utc[4..6],
        &row.utc[6..8],
        reps_said(row, workload, quantity, curves),
    );

    let mut s = String::new();
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" viewBox="0 0 {W} {H}" font-family="{FONT}" fill="{INK}">
<rect width="{W}" height="{H}" fill="white"/>
<text x="{LEFT}" y="28" font-size="15" font-weight="600">{}</text>
<text x="{LEFT}" y="47" font-size="12">{}</text>
<text x="{LEFT}" y="64" font-size="11" fill="{MUTED}">{}</text>"#,
        esc(&title),
        esc(&context),
        esc(&provenance)
    );

    // Axes: two lines and nothing else.
    let _ = writeln!(
        s,
        r#"<line x1="{LEFT}" y1="{}" x2="{}" y2="{}" stroke="{RULE}" stroke-width="1"/>
<line x1="{LEFT}" y1="{TOP}" x2="{LEFT}" y2="{}" stroke="{RULE}" stroke-width="1"/>"#,
        TOP + plot_h,
        LEFT + plot_w,
        TOP + plot_h,
        TOP + plot_h
    );
    // x ticks: decades labelled, the 3x rungs as minor ticks.
    let mut rung = 10_000u64;
    let mut odd = false;
    while rung <= smax {
        if rung >= smin {
            let xx = x(rung);
            let major = !odd;
            let _ = writeln!(
                s,
                r#"<line x1="{xx:.1}" y1="{}" x2="{xx:.1}" y2="{}" stroke="{RULE}" stroke-width="1"/>"#,
                TOP + plot_h,
                TOP + plot_h + if major { 6.0 } else { 3.0 }
            );
            if major {
                let _ = writeln!(
                    s,
                    r#"<text x="{xx:.1}" y="{}" font-size="11" text-anchor="middle" fill="{MUTED}">{}</text>"#,
                    TOP + plot_h + 20.0,
                    pow_label(rung)
                );
            }
        }
        rung = if odd { rung * 10 / 3 } else { rung * 3 };
        odd = !odd;
    }
    let _ = writeln!(
        s,
        r#"<text x="{}" y="{}" font-size="11" text-anchor="end" fill="{MUTED}">keys</text>"#,
        LEFT + plot_w,
        TOP + plot_h + 36.0
    );
    // y ticks
    for t in &yticks {
        let yy = y(*t);
        let _ = writeln!(
            s,
            r#"<line x1="{}" y1="{yy:.1}" x2="{LEFT}" y2="{yy:.1}" stroke="{RULE}" stroke-width="1"/>
<text x="{}" y="{:.1}" font-size="11" text-anchor="end" fill="{MUTED}">{}</text>"#,
            LEFT - 5.0,
            LEFT - 9.0,
            yy + 4.0,
            si(*t)
        );
    }
    let _ = writeln!(
        s,
        r#"<text x="{}" y="{}" font-size="11" text-anchor="start" fill="{MUTED}">{}</text>"#,
        LEFT - 62.0,
        TOP - 8.0,
        esc(unit)
    );

    // The memory line: where the raw payload crosses the machine's memory.
    let mem_keys = (row.machine.mem_total_kb as f64 * 1024.0 / record as f64) as u64;
    if mem_keys > smin && mem_keys < smax * 2 {
        let xx = x(mem_keys.min(smax));
        let _ = writeln!(
            s,
            r#"<line x1="{xx:.1}" y1="{TOP}" x2="{xx:.1}" y2="{}" stroke="{RULE}" stroke-width="1"/>
<text x="{:.1}" y="{}" font-size="11" fill="{MUTED}">memory</text>"#,
            TOP + plot_h,
            xx + 4.0,
            TOP + 12.0
        );
    }

    // The floor: a dotted rule where it fits, a note where it does not.
    if let Some((f, label)) = floor {
        if floor_on_scale.is_some() {
            let yy = y(f);
            let _ = writeln!(
                s,
                r#"<line x1="{LEFT}" y1="{yy:.1}" x2="{}" y2="{yy:.1}" stroke="{MUTED}" stroke-width="1" stroke-dasharray="2,3"/>
<text x="{}" y="{:.1}" font-size="11" text-anchor="end" fill="{MUTED}">{label}</text>"#,
                LEFT + plot_w,
                LEFT + plot_w,
                yy - 4.0
            );
        } else {
            let _ = writeln!(
                s,
                r#"<text x="{}" y="{}" font-size="11" text-anchor="end" fill="{MUTED}">{label} {}{}, off scale</text>"#,
                LEFT + plot_w,
                TOP + 12.0,
                si(f),
                esc(unit)
            );
        }
    }

    // Bands, then curves, then labels -- so ink is never under a band.
    for c in curves {
        let (col, _) = style(&c.arm);
        if c.points.len() < 2 {
            continue;
        }
        let mut d = String::new();
        for (i, p) in c.points.iter().enumerate() {
            let _ = write!(
                d,
                "{}{:.1},{:.1} ",
                if i == 0 { "M" } else { "L" },
                x(p.size),
                y(p.hi)
            );
        }
        for p in c.points.iter().rev() {
            let _ = write!(d, "L{:.1},{:.1} ", x(p.size), y(p.lo));
        }
        d.push('Z');
        let _ = writeln!(s, r#"<path d="{d}" fill="{col}" fill-opacity="0.10"/>"#);
    }
    let mut labels: Vec<(f64, String, &str)> = Vec::new();
    for c in curves {
        let (col, dash) = style(&c.arm);
        let mut d = String::new();
        for (i, p) in c.points.iter().enumerate() {
            let _ = write!(
                d,
                "{}{:.1},{:.1} ",
                if i == 0 { "M" } else { "L" },
                x(p.size),
                y(p.median)
            );
        }
        let dash_attr = dash_attr(dash);
        let width = if c.arm.starts_with("supdb") { 2.0 } else { 1.6 };
        let _ = writeln!(
            s,
            r#"<path d="{d}" fill="none" stroke="{col}" stroke-width="{width}" stroke-linejoin="round" stroke-linecap="round"{dash_attr}/>"#
        );
        // A curve of one rung is a point.
        if let [only] = &c.points[..] {
            let _ = writeln!(
                s,
                r#"<circle cx="{:.1}" cy="{:.1}" r="4" fill="{col}"/>"#,
                x(only.size),
                y(only.median)
            );
        }
        if let Some(last) = c.points.last() {
            labels.push((y(last.median), pretty(&c.arm).to_string(), col));
        }
    }
    // Direct labels at the right end, pushed apart when they collide and
    // kept inside the plot's height: a downward pass, then the cluster is
    // pulled back up if it ran off the bottom, then an upward pass.
    labels.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    const GAP: f64 = 13.0;
    let (ymin, ymax_) = (TOP + 4.0, TOP + plot_h - 2.0);
    let mut placed: Vec<f64> = labels.iter().map(|l| l.0.clamp(ymin, ymax_)).collect();
    for i in 1..placed.len() {
        if placed[i] - placed[i - 1] < GAP {
            placed[i] = placed[i - 1] + GAP;
        }
    }
    if let Some(last) = placed.last().copied() {
        if last > ymax_ {
            let shift = last - ymax_;
            for p in placed.iter_mut() {
                *p -= shift;
            }
        }
    }
    for i in (0..placed.len().saturating_sub(1)).rev() {
        if placed[i + 1] - placed[i] < GAP {
            placed[i] = placed[i + 1] - GAP;
        }
    }
    let lx = LEFT + plot_w + 8.0;
    for ((yy, text, col), py) in labels.iter().zip(&placed) {
        if (py - yy).abs() > 6.0 {
            let _ = writeln!(
                s,
                r#"<line x1="{:.1}" y1="{yy:.1}" x2="{:.1}" y2="{py:.1}" stroke="{col}" stroke-width="0.75"/>"#,
                lx - 6.0,
                lx - 2.0
            );
        }
        let _ = writeln!(
            s,
            r#"<text x="{lx:.1}" y="{:.1}" font-size="11" fill="{col}">{}</text>"#,
            py + 4.0,
            esc(text)
        );
    }
    s.push_str("</svg>\n");
    (s, title)
}

/// How a title says a cell's standing against the comparator `name`: by
/// the verdict, with the rounds' mean factor, which is the average the
/// verdict is taken on, turned so that it is over one. Ahead where the
/// cell is won, behind where it is lost, either said to be on mixed
/// rounds where a round went far the other way; the name alone where it is level, for
/// the caller to say; and nothing where the arms have no rounds.
fn said(standing: &Standing, name: &str) -> Option<(Verdict, String)> {
    let phrase = match (standing.verdict, standing.mean) {
        (Verdict::Level, _) => name.to_string(),
        (Verdict::Won, Some(mean)) => format!("{mean:.1}× ahead of {name}"),
        (Verdict::MixedWin, Some(mean)) => format!("{mean:.1}× ahead of {name} on mixed rounds"),
        (Verdict::MixedLoss, Some(mean)) => {
            format!("{:.1}× behind {name} on mixed rounds", 1.0 / mean)
        }
        (Verdict::Lost, Some(mean)) => format!("{:.1}× behind {name}", 1.0 / mean),
        _ => return None,
    };
    Some((standing.verdict, phrase))
}

/// The title is the message: supdb's default against each comparator at
/// the top rung, as a factor in whichever direction the quantity is good,
/// so "ahead" always means better and the factor is never below one. The
/// second line is the context the message is read in. Which of ahead,
/// level and behind a comparator is said with is the cell's verdict
/// against it, by its rounds (`cells::standing`; DESIGN.md, "Figures"),
/// which `bench cells` lists at every rung; the factor beside the word is
/// the rounds' mean (`said`). A comparator the rung has no rounds in
/// common with is not named.
fn message(
    workload: &str,
    guarantee: Guarantee,
    quantity: &str,
    curves: &[Curve],
    top: u64,
    diagnostic: bool,
) -> (String, String) {
    let noun = workload_noun(workload);
    let what = match quantity {
        "ops_per_s" | "reads_per_s" | "entries_per_s" => "throughput".to_string(),
        "p99_us" => "p99 latency".to_string(),
        "p50_us" => "median latency".to_string(),
        "p999_us" => "p99.9 latency".to_string(),
        "commit_p99_us" => "p99 latency of a commit".to_string(),
        "commit_p999_us" => "p99.9 latency of a commit".to_string(),
        "updates_per_s" => "the rewrite's throughput".to_string(),
        "open_ms" => "time to open".to_string(),
        "open_read_bytes" => "bytes read by an open".to_string(),
        "cold_open_ms" => "time to open cold".to_string(),
        "cold_open_read_bytes" => "bytes read by a cold open".to_string(),
        "cold_open_noverify_ms" => "time to open cold, unchecked".to_string(),
        "cold_open_noverify_read_bytes" => "bytes read by a cold open, unchecked".to_string(),
        "cold_open_firstread_ms" => "time to open cold, checked at first read".to_string(),
        "cold_open_firstread_read_bytes" => {
            "bytes read by a cold open, checked at first read".to_string()
        }
        "cold_open_first_read_us" => "first read after a cold open".to_string(),
        "cold_open_noverify_first_read_us" => "first read after a cold open, unchecked".to_string(),
        "cold_open_firstread_first_read_us" => {
            "first read after a cold open, checked at first read".to_string()
        }
        "replayed_log_bytes" => "log bytes replayed".to_string(),
        "replayed_table_bytes" => "record bytes replayed".to_string(),
        "seal_threshold_bytes" => "seal threshold".to_string(),
        "first_read_us" => "first read".to_string(),
        "early_read_us" => "a read of the first hundred".to_string(),
        "first_scan_us" => "first scan".to_string(),
        "first_commit_us" => "first commit".to_string(),
        "restart_ms" => "time to open and serve first operations".to_string(),
        "cold_restart_ms" => "time to open cold and serve first operations".to_string(),
        "cold_restart_noverify_ms" => {
            "time to open cold and serve first operations, unchecked".to_string()
        }
        "cold_restart_firstread_ms" => {
            "time to open cold and serve first operations, checked at first read".to_string()
        }
        "unrecovered_batches" => "acknowledged batches not recovered".to_string(),
        "device_bytes_per_byte" => "device bytes per byte".to_string(),
        "handed_bytes_per_byte" => "bytes handed the kernel per byte".to_string(),
        "fs_bytes_per_byte" => "filesystem's own bytes per byte".to_string(),
        "bytes_on_disk_per_byte" => "bytes on disk per byte".to_string(),
        "kept_disk_bytes_per_byte" => "bytes on disk kept per byte".to_string(),
        "kept_memory_bytes_per_byte" => "anonymous bytes kept per byte".to_string(),
        "held_disk_bytes_per_byte" => "file growth under the hold per byte".to_string(),
        "held_memory_bytes_per_byte" => "anonymous growth under the hold per byte".to_string(),
        q if crate::gate::is_memory(q) => {
            // The page cache is read as a phase ends, and across the mix
            // (`memory`).
            let (what, point) = q.split_once("_bytes_").unwrap_or((q, ""));
            let what = match (what, point) {
                ("cache", "mix") => "page cache of its files at its most across",
                ("cache", _) => "page cache of its files after",
                ("shmem", _) => "bytes of memory files after",
                _ => "anonymous bytes at their peak across",
            };
            let phase = match point {
                "load" => "the load",
                "read" => "the point reads",
                "scan" => "the scans",
                _ => "mix A",
            };
            format!("{what} {phase}")
        }
        q => match (
            q.strip_prefix(READ_AMPLIFICATION),
            crate::run::threads_of(q),
        ) {
            (Some(""), _) => "device bytes read per operation, every thread's".to_string(),
            (Some(suffix), _) => format!(
                "device bytes read per operation, every thread's ({})",
                suffix.trim_start_matches('_')
            ),
            (None, Some(1)) => "throughput on one thread".to_string(),
            (None, Some(t)) => format!("aggregate throughput on {t} threads"),
            (None, None) => q.to_string(),
        },
    };
    let g = match guarantee {
        Guarantee::Durable => "durable per batch",
        Guarantee::Buffered => "buffered",
        Guarantee::Memory => "in memory until a checkpoint",
    };
    let context = format!("{noun}, {what}, {g}, to {} keys", pow_label(top));
    let mut ahead = Vec::new();
    let mut behind = Vec::new();
    let mut level = Vec::new();
    // The guarantee's own engine arm against each comparator, by the one
    // rule (`cells::standing`).
    // A diagnostic is no cell: its title says what it shows and no more.
    let against = if diagnostic {
        Vec::new()
    } else {
        at_rung(quantity, curves, top).map_or(Vec::new(), |(_, against)| against)
    };
    for (comp, standing) in against {
        match said(&standing, pretty(comp)) {
            Some((Verdict::Level, name)) => level.push(name),
            Some((Verdict::Won | Verdict::MixedWin, phrase)) => ahead.push(phrase),
            Some((_, phrase)) => behind.push(phrase),
            // No rounds the two arms share, so no word for it.
            None => {}
        }
    }
    let mut parts = Vec::new();
    if !ahead.is_empty() {
        parts.push(ahead.join(" and "));
    }
    if !level.is_empty() {
        parts.push(format!("level with {}", level.join(" and ")));
    }
    if !behind.is_empty() {
        parts.push(behind.join(" and "));
    }
    let title = if parts.is_empty() {
        format!("{noun} at {} keys", pow_label(top))
    } else {
        format!("At {} keys supdb is {}", pow_label(top), parts.join(", "))
    };
    (title, context)
}

/// `10⁴`, `3×10⁴`, `10⁵` ...
fn pow_label(n: u64) -> String {
    let sup = |d: u32| -> char { "⁰¹²³⁴⁵⁶⁷⁸⁹".chars().nth(d as usize).unwrap() };
    let e = (n as f64).log10().floor() as u32;
    let m = n as f64 / 10f64.powi(e as i32);
    let exp: String = e
        .to_string()
        .chars()
        .map(|c| sup(c.to_digit(10).unwrap()))
        .collect();
    if (m - 1.0).abs() < 1e-9 {
        format!("10{exp}")
    } else {
        format!("{m:.0}×10{exp}")
    }
}

/// A round axis top and four or five round ticks.
fn nice_axis(max: f64) -> (f64, Vec<f64>) {
    let raw = max / 4.0;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .iter()
        .map(|m| m * mag)
        .find(|s| *s >= raw)
        .unwrap_or(mag * 10.0);
    let top = (max / step).ceil() * step;
    let mut ticks = Vec::new();
    let mut t = 0.0;
    while t <= top + step * 0.01 {
        ticks.push(t);
        t += step;
    }
    (top, ticks)
}

pub(crate) fn si(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let (div, suf) = if v >= 1e9 {
        (1e9, "G")
    } else if v >= 1e6 {
        (1e6, "M")
    } else if v >= 1e3 {
        (1e3, "k")
    } else {
        (1.0, "")
    };
    let x = v / div;
    let s = if x.fract() == 0.0 {
        format!("{x:.0}")
    } else {
        format!("{x:.1}")
    };
    format!("{s}{suf}")
}

pub(crate) fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn write_index(out: &Path, written: &[Rendered]) -> io::Result<()> {
    let mut h = String::from(
        "<!doctype html><meta charset=utf-8><title>supdb figures</title>\
         <style>body{font-family:system-ui;margin:2rem;max-width:800px}img{display:block;margin:1.5rem 0}</style>\n",
    );
    for r in written {
        let rel = r.path.strip_prefix(out).unwrap_or(&r.path);
        let _ = writeln!(
            h,
            "<img src=\"{}\" alt=\"{}\">",
            rel.display(),
            esc(&r.title)
        );
    }
    std::fs::write(out.join("index.html"), h)
}

/// What a figure's caption says of its reps: the median and its interval
/// over the reps every drawn arm's every point has, or, where the arms or
/// the rungs hold different counts, the range of counts and the range of
/// the intervals' coverage, so no caption names one arm's count for all.
fn reps_said(row: &Row, workload: &str, quantity: &str, curves: &[Curve]) -> String {
    let counts: BTreeSet<usize> = row
        .measurements
        .iter()
        .filter(|m| m.workload == workload && m.quantity == quantity)
        .filter(|m| curves.iter().any(|c| c.arm == m.arm))
        .map(|m| m.samples.len())
        .collect();
    // A quantity derived from the row's has no measurement of its own:
    // its reps are its points'.
    let counts = if counts.is_empty() {
        curves
            .iter()
            .flat_map(|c| c.points.iter().map(|p| p.samples.len()))
            .collect()
    } else {
        counts
    };
    let cov = |n: usize| crate::stats::coverage(n, CI_CONF) * 100.0;
    match (counts.first(), counts.last()) {
        (Some(&a), Some(&b)) if a == b => {
            format!("median and its {:.0}% interval over {a} reps", cov(a))
        }
        (Some(&a), Some(&b)) => format!(
            "median and its {:.0}% to {:.0}% interval over {a} to {b} reps by arm and rung",
            cov(a),
            cov(b)
        ),
        _ => "no reps".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A caption names the reps every drawn arm holds, and the range where
    /// the arms differ: a figure whose first arm held one sample read "0%
    /// interval over 1 reps" over arms of five.
    #[test]
    fn a_captions_reps_are_every_drawn_arms() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("runs/quick");
        let mut paths: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        paths.sort();
        let mut row = Row::read(&paths[0]).unwrap();
        let (w, q) = ("read".to_string(), "reads_per_s".to_string());
        let arms: Vec<String> = row
            .measurements
            .iter()
            .filter(|m| m.workload == w && m.quantity == q)
            .map(|m| m.arm.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        assert!(arms.len() >= 2, "{arms:?}");
        let curves: Vec<Curve> = arms
            .iter()
            .map(|a| Curve {
                arm: a.clone(),
                points: vec![],
            })
            .collect();
        let n = row
            .measurements
            .iter()
            .find(|m| m.workload == w && m.quantity == q)
            .unwrap()
            .samples
            .len();
        let said = reps_said(&row, &w, &q, &curves);
        assert!(said.ends_with(&format!(" over {n} reps")), "{said}");
        // One arm's first cell cut to a sample: the caption says the range,
        // whichever arm comes first.
        let m = row
            .measurements
            .iter_mut()
            .find(|m| m.workload == w && m.quantity == q && m.arm == arms[0])
            .unwrap();
        m.samples.truncate(1);
        let said = reps_said(&row, &w, &q, &curves);
        assert!(said.contains(&format!("over 1 to {n} reps")), "{said}");
        // An arm not drawn is not counted.
        let said = reps_said(&row, &w, &q, &curves[1..]);
        assert!(said.ends_with(&format!(" over {n} reps")), "{said}");
    }

    /// Every threaded mix has its words in a figure's headline: the four
    /// were drawn with none, so a figure said its thread count and not
    /// which mix or which keys.
    #[test]
    fn every_threaded_mix_has_its_words() {
        let mixes = crate::run::threaded_workloads();
        assert_eq!(mixes.len(), 4, "{mixes:?}");
        for w in mixes {
            assert_ne!(workload_noun(&w), "", "{w} is drawn with no words");
        }
    }

    /// Every arm a roster names has its name in a legend: `supdb-nozpages`
    /// joined both rosters and was drawn as "?" in every figure after.
    #[test]
    fn every_roster_arm_has_a_legend_name() {
        use crate::engines::{ARMS, OOC_ARMS};
        for arm in ARMS.iter().chain(OOC_ARMS.iter()) {
            assert_ne!(pretty(arm), "?", "{arm} has no name in a legend");
        }
    }

    /// A figure of what is held says the moment it was read at: the peak
    /// across a phase, the page cache as one ends, and its most across the
    /// mix.
    #[test]
    fn a_figure_of_memory_names_the_moment_it_was_read_at() {
        for (quantity, words) in [
            ("anon_peak_bytes_load", "at their peak across the load"),
            ("anon_peak_bytes_mix", "at their peak across mix A"),
            ("cache_bytes_load", "page cache of its files after the load"),
            ("cache_bytes_read", "of its files after the point reads"),
            ("cache_bytes_scan", "of its files after the scans"),
            ("cache_bytes_mix", "of its files at its most across mix A"),
        ] {
            let g = Guarantee::Durable;
            let (_, said) = message(crate::memory::WORKLOAD, g, quantity, &[], 10_000, true);
            assert!(said.contains(words), "{quantity}: {said}");
        }
    }

    #[test]
    fn power_labels() {
        assert_eq!(pow_label(10_000), "10⁴");
        assert_eq!(pow_label(30_000), "3×10⁴");
        assert_eq!(pow_label(1_000_000), "10⁶");
    }

    #[test]
    fn nice_axes_end_on_a_round_number_above_the_max() {
        let (top, ticks) = nice_axis(6_500_184.0);
        assert!(top >= 6_500_184.0);
        assert!(ticks.len() >= 4 && ticks.len() <= 6, "{ticks:?}");
        assert_eq!(ticks[0], 0.0);
    }

    /// The curves' order is the same on a host that builds FASTER and on
    /// one that does not: the arms of FASTER's guarantee, which this
    /// build's rosters name only where FASTER is built, are drawn in their
    /// roster's order everywhere and not by name, and what this build's
    /// rosters hold is in the drawn order as it is in theirs. On a host
    /// with FASTER the two orders are one, so the lists cannot drift where
    /// both are compiled; the hosts without it are where the first half
    /// fails if the order is taken from the build again.
    #[test]
    fn the_curves_order_does_not_depend_on_which_arms_this_host_builds() {
        let present: Vec<String> = ["faster", "supdb-heldpart", "supdb-heldnoframes", "supdb"]
            .iter()
            .map(|a| a.to_string())
            .collect();
        let order = arm_order(present.iter());
        let at = |a: &str| order.iter().position(|o| o == a).unwrap();
        assert!(
            at("supdb") < at("supdb-heldnoframes")
                && at("supdb-heldnoframes") < at("faster")
                && at("faster") < at("supdb-heldpart"),
            "{order:?}"
        );
        let drawn = crate::engines::drawn_order();
        let built = crate::engines::every_arm();
        let places: Vec<usize> = built
            .iter()
            .map(|a| {
                drawn
                    .iter()
                    .position(|d| d == a)
                    .unwrap_or_else(|| panic!("{a} is built here and drawn nowhere"))
            })
            .collect();
        assert!(
            places.windows(2).all(|w| w[0] < w[1]),
            "{built:?} in {drawn:?}"
        );
        #[cfg(faster)]
        assert_eq!(drawn, built);
    }

    /// An arm a banked row carries that today's rosters do not name is
    /// still drawn, after the rosters' arms, and the default leads.
    #[test]
    fn a_row_keeps_the_arms_the_rosters_no_longer_name() {
        let present: Vec<String> = ["zz-retired", "supdb", "rocksdb-nosync"]
            .iter()
            .map(|a| a.to_string())
            .collect();
        let order = arm_order(present.iter());
        assert_eq!(order[0], crate::engines::ARMS[0]);
        let at = |a: &str| order.iter().position(|o| o == a);
        let roster = crate::engines::drawn_order().len();
        for retired in ["rocksdb-nosync", "zz-retired"] {
            if !crate::engines::drawn_order().contains(&retired) {
                assert!(
                    at(retired).is_some_and(|i| i >= roster),
                    "{retired}: {order:?}"
                );
            }
        }
        assert!(at("rocksdb-nosync") < at("zz-retired"));
        assert_eq!(order.len(), order.iter().collect::<BTreeSet<_>>().len());
    }

    /// Two classes' rows under one scale: every class gets its figures, and
    /// `latest/` holds a byte-identical copy of the newer row's class and
    /// nothing of the older. Drawn again from the same rows, the same bytes.
    #[test]
    fn the_latest_copy_is_the_newest_rows_class_and_the_drawing_is_a_function_of_the_rows() {
        let root =
            std::env::temp_dir().join(format!("supdb-next-figlatest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let runs = root.join("runs");
        let row = |utc: &str, cpu: &str| {
            let mut machine = crate::env::capture();
            machine.cpu_model = cpu.to_string();
            machine.mem_limit_bytes = None;
            let m = |arm: &str, v: f64| crate::row::Measurement {
                workload: "read".to_string(),
                arm: arm.to_string(),
                guarantee: Guarantee::Durable,
                size: Some(10_000),
                quantity: "reads_per_s".to_string(),
                unit: "reads/s".to_string(),
                samples: vec![v, v * 1.1, v * 0.9],
            };
            Row {
                utc: utc.to_string(),
                sha: "0123456".to_string(),
                rustc: "test".to_string(),
                scale: Scale::Quick,
                machine,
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
                measurements: vec![m("supdb", 2.0e6), m("lmdb", 1.0e6)],
            }
        };
        let older = row("20260101T000000Z", "Old Host");
        let newer = row("20260102T000000Z", "New Host");
        older.write(&runs).unwrap();
        newer.write(&runs).unwrap();
        let out = root.join("figs");
        let written = render_all(&runs, &out, Scale::Quick).unwrap();
        let latest = out.join(LATEST);
        let newer_dir = out.join(newer.class().replace('/', "_"));
        let older_dir = out.join(older.class().replace('/', "_"));
        assert!(older_dir.is_dir() && newer_dir.is_dir(), "{written:?}");
        let names = |d: &Path| -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        };
        assert_eq!(names(&latest), names(&newer_dir));
        for n in names(&latest) {
            assert_eq!(
                std::fs::read(latest.join(&n)).unwrap(),
                std::fs::read(newer_dir.join(&n)).unwrap(),
                "{n} is a copy of the newer class's"
            );
            assert!(
                std::fs::read_to_string(latest.join(&n))
                    .unwrap()
                    .contains(&newer.class()),
                "{n} is stamped with the newer row's class"
            );
        }
        assert!(!std::fs::read_to_string(out.join("index.html"))
            .unwrap()
            .contains(LATEST));
        let again = root.join("figs-again");
        render_all(&runs, &again, Scale::Quick).unwrap();
        for n in names(&latest) {
            assert_eq!(
                std::fs::read(latest.join(&n)).unwrap(),
                std::fs::read(again.join(LATEST).join(&n)).unwrap(),
                "{n}: drawn twice from the same rows, the same bytes"
            );
        }
        // A row of ids banked after both is a class of its own and is not
        // the latest: the copy stays the numbered keys' newest.
        let mut ids = row("20260103T000000Z", "New Host");
        ids.keys = crate::workload::KeyShape::Ids;
        ids.write(&runs).unwrap();
        let with_ids = root.join("figs-ids");
        render_all(&runs, &with_ids, Scale::Quick).unwrap();
        let ids_dir = with_ids.join(ids.class().replace('/', "_"));
        assert!(ids_dir.is_dir() && ids.class() != newer.class());
        assert_eq!(names(&with_ids.join(LATEST)), names(&latest));
        for n in names(&latest) {
            assert_eq!(
                std::fs::read(latest.join(&n)).unwrap(),
                std::fs::read(with_ids.join(LATEST).join(&n)).unwrap(),
                "{n}: the latest is the numbered keys' with a newer row of ids beside it"
            );
        }
        // And the row of ids takes the copy beside it, the same figures by
        // the same names, of the ids' class; a row of values of another
        // length takes neither.
        assert_eq!(names(&with_ids.join(LATEST_IDS)), names(&ids_dir));
        for n in names(&with_ids.join(LATEST_IDS)) {
            assert!(
                std::fs::read_to_string(with_ids.join(LATEST_IDS).join(&n))
                    .unwrap()
                    .contains(&ids.class()),
                "{n} is the ids' copy"
            );
        }
        for keys in [
            crate::workload::KeyShape::Numbered,
            crate::workload::KeyShape::Ids,
        ] {
            let mut long = row("20260104T000000Z", "New Host");
            long.value_size = 1024;
            long.keys = keys;
            long.write(&runs).unwrap();
            let with_long = root.join("figs-long");
            let _ = std::fs::remove_dir_all(&with_long);
            render_all(&runs, &with_long, Scale::Quick).unwrap();
            for (dir, of) in [(LATEST, &newer), (LATEST_IDS, &ids)] {
                assert!(!names(&with_long.join(dir)).is_empty());
                for n in names(&with_long.join(dir)) {
                    let text = std::fs::read_to_string(with_long.join(dir).join(&n)).unwrap();
                    assert!(text.contains(&of.class()), "{dir}/{n} is {}'s", of.class());
                    assert!(
                        !text.contains("/v1024"),
                        "{dir}/{n} is no row of other values"
                    );
                }
            }
            std::fs::remove_file(runs.join("quick").join(long.file_name())).unwrap();
        }
        // Alone under a runs directory, the row of ids is what there is.
        let only = root.join("runs-ids");
        ids.write(&only).unwrap();
        let only_out = root.join("figs-only-ids");
        render_all(&only, &only_out, Scale::Quick).unwrap();
        for n in names(&only_out.join(LATEST)) {
            assert!(
                std::fs::read_to_string(only_out.join(LATEST).join(&n))
                    .unwrap()
                    .contains(&ids.class()),
                "{n} is the ids' where nothing else is"
            );
        }
        assert!(!names(&only_out.join(LATEST)).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Every file under `dir`, at any depth.
    fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out.sort();
        out
    }

    /// The figure of a bounded read against the store's ratio to its bound
    /// is drawn from the rows of one machine and one shape under several
    /// bounds at the newest row's commit, a point at each rung's records
    /// over its row's bound, and takes a copy under `LATEST`, and one
    /// suffixed `-c0` from the same machine's rows of values that do not
    /// compress; a row of another commit is in neither.
    #[test]
    fn the_ratio_figure_is_drawn_from_one_commits_rows_under_several_bounds() {
        let root = std::env::temp_dir().join(format!("supdb-next-figratio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let runs = root.join("runs");
        let row = |utc: &str, sha: &str, bound_mib: u64, compress: f64, reads: f64| {
            let mut machine = crate::env::capture();
            machine.cpu_model = "Ratio Host".to_string();
            machine.mem_limit_bytes = Some(bound_mib << 20);
            let m = |arm: &str, v: f64| crate::row::Measurement {
                workload: "read".to_string(),
                arm: arm.to_string(),
                guarantee: Guarantee::Durable,
                size: Some(10_000_000),
                quantity: "reads_per_s".to_string(),
                unit: "reads/s".to_string(),
                samples: vec![v, v * 1.1, v * 0.9],
            };
            Row {
                utc: utc.to_string(),
                sha: sha.to_string(),
                rustc: "test".to_string(),
                scale: Scale::Ooc,
                machine,
                killed: vec![],
                memory_killed: vec![],
                cold_refused: vec![],
                cut: vec![],
                pass_limit_secs: None,
                min_pass_secs: None,
                resumptions: vec![],
                keys: Default::default(),
                value_size: crate::run::VALUE_SIZE,
                compress,
                build: String::new(),
                left_out: Vec::new(),
                opened: Vec::new(),
                asked: None,
                commits: Default::default(),
                fresh_process: None,
                rocksdb_keeps: false,
                measurements: vec![m("supdb", reads), m("lmdb-nordahead", reads / 2.0)],
            }
        };
        // Two bounds at one commit, each compressibility; a third bound at
        // an older commit, which the figure leaves out.
        for (utc, sha, mib, c, v) in [
            ("20260101T000000Z", "aaaaaaa", 256, 0.5, 9.0e5),
            ("20260102T000000Z", "bbbbbbb", 553, 0.5, 3.0e5),
            ("20260102T010000Z", "bbbbbbb", 1106, 0.5, 6.0e5),
            ("20260102T020000Z", "bbbbbbb", 553, 0.0, 2.0e5),
            ("20260102T030000Z", "bbbbbbb", 1106, 0.0, 4.0e5),
        ] {
            let mut r = row(utc, sha, mib, c, v);
            // One row was taken up again.
            if (mib, c) == (553, 0.5) && sha == "bbbbbbb" {
                r.resumptions = vec![crate::row::Resumption {
                    utc: utc.to_string(),
                    size: 10_000_000,
                    rep: 2,
                    passes_kept: false,
                    machine: None,
                }];
            }
            // Every comparator, and one that prices a setting, in the figure
            // of the values that do not compress.
            for (arm, by) in [
                ("rocksdb-tuned", 4.0),
                ("rocksdb-tuned-lz4", 3.0),
                ("rocksdb-tuned-lz4-block4k", 2.5),
            ] {
                if c == 0.0 {
                    let mut m = r.measurements[0].clone();
                    m.arm = arm.to_string();
                    m.samples.iter_mut().for_each(|x| *x /= by);
                    r.measurements.push(m);
                }
            }
            r.write(&runs).unwrap();
        }
        // The divisors each row's audit records, and a buffered arm the
        // durable figure leaves out.
        for (utc, d) in [("20260102T000000Z", 10.0), ("20260102T010000Z", 18.0)] {
            let path = runs.join("ooc").join(format!("{utc}-bbbbbbb.json"));
            let mut r: Row =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let mut m = r.measurements[0].clone();
            m.workload = crate::run::AUDIT_WORKLOAD.to_string();
            m.quantity = "ops_div".to_string();
            m.samples = vec![d];
            r.measurements.push(m);
            let mut b = r.measurements[0].clone();
            b.arm = "lmdb-nosync".to_string();
            b.guarantee = Guarantee::Buffered;
            b.samples = vec![9.0e9; 3];
            r.measurements.push(b);
            // A memory pass killed there, which is no kill of the arm.
            r.memory_killed = vec![crate::row::Kill {
                arm: "supdb".to_string(),
                size: 10_000_000,
                rep: 1,
                after_phase: None,
                rss_bytes: None,
                cache_bytes: None,
                shared_bytes: None,
                utc: utc.to_string(),
                retaken: false,
                memory: true,
            }];
            std::fs::write(&path, serde_json::to_string(&r).unwrap()).unwrap();
        }
        // Ten times the bound at the same commit, where the bound killed
        // supdb after its scans and LMDB ran: a row under `runs/killed/`.
        let mut killed = row("20260102T040000Z", "bbbbbbb", 110, 0.5, 1.0e5);
        killed.measurements.retain(|m| m.arm != "supdb");
        killed.killed = vec![crate::row::Kill {
            arm: "supdb".to_string(),
            size: 10_000_000,
            rep: 1,
            after_phase: Some("scan_2t".to_string()),
            rss_bytes: None,
            cache_bytes: None,
            shared_bytes: None,
            utc: "20260102T050000Z".to_string(),
            retaken: false,
            memory: false,
        }];
        killed.write(&runs).unwrap();
        assert!(runs
            .join(crate::row::KILLED_DIR)
            .join("ooc")
            .join(killed.file_name())
            .is_file());
        let out = root.join("figs");
        render_all(&runs, &out, Scale::Ooc).unwrap();
        let latest = out.join(LATEST).join(format!("{RATIO_FIGURE}.svg"));
        let c0 = out.join(LATEST).join(format!("{RATIO_FIGURE}-c0.svg"));
        let text = std::fs::read_to_string(&latest).unwrap();
        // Three rows of a size each: a mark for each arm's rung, and no line
        // from one row, and so from one machine, to another.
        let lines = |t: &str| t.matches("stroke-linejoin").count();
        assert_eq!((text.matches("<circle").count(), lines(&text)), (5, 0));
        assert!(
            text.contains(
                "3 rows · bounds 110, 553, 1106 MiB · counts divided by 10, 18 · bbbbbbb"
            ),
            "{text}"
        );
        assert!(text.contains("may be of two machines"), "{text}");
        // A durable figure: the buffered arm beside it in the rows is not
        // drawn.
        assert!(!text.contains(pretty("lmdb-nosync")), "{text}");
        assert!(
            text.contains("supdb was killed under its bound at 10.1×"),
            "{text}"
        );
        assert!(text.contains("supdb killed after scan_2t"), "{text}");
        assert_eq!(text.matches("killed").count(), 2, "{text}");
        assert!(text.contains(">10×<"), "{text}");
        assert!(text.contains(">1×<") && text.contains(">2×<"), "{text}");
        let c0 = std::fs::read_to_string(&c0).unwrap();
        assert!(c0.contains("/c0"));
        assert!(text.contains("A row is of up to 2 sittings"), "{text}");
        assert!(!c0.contains("sittings"), "{c0}");
        // The title names each comparator that stands for its engine.
        let title = "supdb reads 2.0× ahead of LMDB (no readahead), 4.0× of RocksDB, \
                     3.0× of RocksDB (LZ4)<";
        assert!(c0.contains(title), "{c0}");
        // Another size under a bound that has a row, in a row of its own: both
        // are drawn. The row that holds both sizes is newer than either, and
        // joins them.
        let mut small = row("20260102T060000Z", "bbbbbbb", 1106, 0.5, 8.0e5);
        for m in &mut small.measurements {
            m.size = Some(3_000_000);
        }
        small.write(&runs).unwrap();
        render_all(&runs, &out, Scale::Ooc).unwrap();
        let text = std::fs::read_to_string(&latest).unwrap();
        assert_eq!((text.matches("<circle").count(), lines(&text)), (7, 0));
        let mut both = row("20260102T070000Z", "bbbbbbb", 1106, 0.5, 6.5e5);
        both.measurements.extend(small.measurements.clone());
        let both = both.write(&runs).unwrap();
        render_all(&runs, &out, Scale::Ooc).unwrap();
        let text = std::fs::read_to_string(&latest).unwrap();
        assert_eq!((text.matches("<circle").count(), lines(&text)), (7, 2));
        std::fs::remove_file(both).unwrap();
        std::fs::remove_file(runs.join("ooc").join(small.file_name())).unwrap();
        render_all(&runs, &out, Scale::Ooc).unwrap();
        // Of long keys, the ratio is of the records' bytes, the key's 64
        // with the value's hundred: 10,000,000 records of 164 bytes over
        // 110 MiB.
        let long_runs = root.join("long-runs");
        for entry in walk(&runs) {
            let mut r: Row =
                serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
            r.keys = crate::workload::KeyShape::Long;
            r.write(&long_runs).unwrap();
        }
        let long_out = root.join("long-figs");
        render_all(&long_runs, &long_out, Scale::Ooc).unwrap();
        let class = walk(&long_out)
            .into_iter()
            .find(|p| {
                p.ends_with(format!("{RATIO_FIGURE}.svg")) && !p.starts_with(long_out.join(LATEST))
            })
            .expect("a long-keyed ratio figure");
        let text = std::fs::read_to_string(&class).unwrap();
        assert!(text.contains("killed under its bound at 14.2×"), "{text}");
        // Drawn again from the same rows, the same bytes.
        let again = root.join("again");
        render_all(&runs, &again, Scale::Ooc).unwrap();
        assert_eq!(
            std::fs::read(&latest).unwrap(),
            std::fs::read(again.join(LATEST).join(format!("{RATIO_FIGURE}.svg"))).unwrap()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A row of one guarantee's arms is the newest of that guarantee alone.
    /// Banked after a row of the whole roster in its class, it draws its
    /// own figures and leaves the other guarantee's standing from the row
    /// before it, and `latest/` takes each guarantee from the class whose
    /// row of it is the newest. The full rows of the memory group at
    /// `acf1c2a` took the durable figures the README embeds out of
    /// `full/latest/` when a class's figures were its newest row's.
    #[test]
    fn a_row_of_one_guarantee_leaves_the_others_figures_from_the_row_before() {
        let root =
            std::env::temp_dir().join(format!("supdb-next-figgroups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let runs = root.join("runs");
        let (dur, mem) = (Guarantee::Durable, Guarantee::Memory);
        let row = |utc: &str, cpu: &str, sha: &str, groups: &[Guarantee]| {
            let mut machine = crate::env::capture();
            machine.cpu_model = cpu.to_string();
            machine.mem_limit_bytes = None;
            let m = |arm: &str, guarantee: Guarantee, v: f64| crate::row::Measurement {
                workload: "read".to_string(),
                arm: arm.to_string(),
                guarantee,
                size: Some(10_000),
                quantity: "reads_per_s".to_string(),
                unit: "reads/s".to_string(),
                samples: vec![v, v * 1.1, v * 0.9],
            };
            let mut measurements = Vec::new();
            if groups.contains(&dur) {
                measurements.extend([m("supdb", dur, 2.0e6), m("lmdb", dur, 1.0e6)]);
            }
            if groups.contains(&mem) {
                measurements.extend([m("supdb-held", mem, 3.0e6), m("faster", mem, 2.0e6)]);
            }
            Row {
                utc: utc.to_string(),
                sha: sha.to_string(),
                rustc: "test".to_string(),
                scale: Scale::Full,
                machine,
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
                measurements,
            }
        };
        // One class: the whole roster, then the memory group alone.
        let whole = row("20260101T000000Z", "This Host", "aaaaaaa", &[dur, mem]);
        let part = row("20260103T000000Z", "This Host", "ccccccc", &[mem]);
        // Another class, between the two: its durable row is the newest.
        let other = row("20260102T000000Z", "That Host", "bbbbbbb", &[dur]);
        assert_eq!(whole.class(), part.class());
        assert_ne!(whole.class(), other.class());
        for r in [&whole, &part, &other] {
            r.write(&runs).unwrap();
        }
        let out = root.join("figs");
        render_all(&runs, &out, Scale::Full).unwrap();
        let (durable, memory) = (
            "full-read-reads_per_s-durable.svg",
            "full-read-reads_per_s-memory.svg",
        );
        let text = |d: &Path, n: &str| std::fs::read_to_string(d.join(n)).unwrap();
        let this = out.join(part.class().replace('/', "_"));
        let that = out.join(other.class().replace('/', "_"));
        let latest = out.join(LATEST);
        // The class of the two rows: the memory figure is the newer row's,
        // the durable one the older's, which the newer does not draw.
        assert!(
            text(&this, memory).contains("ccccccc") && !text(&this, memory).contains("aaaaaaa")
        );
        assert!(text(&this, durable).contains("aaaaaaa"));
        assert!(!that.join(memory).exists() && text(&that, durable).contains("bbbbbbb"));
        // The copy: each guarantee from the class whose row of it is newest.
        assert_eq!(text(&latest, memory), text(&this, memory));
        assert_eq!(text(&latest, durable), text(&that, durable));
        // The index lists each class's files once.
        let index = text(&out, "index.html");
        assert_eq!(index.matches(durable).count(), 2, "{index}");
        assert_eq!(index.matches(memory).count(), 1, "{index}");
        // With the newer class's durable row gone, the copy's durable
        // figure is the older row's of the class that has one.
        std::fs::remove_dir_all(runs.join("full")).unwrap();
        for r in [&whole, &part] {
            r.write(&runs).unwrap();
        }
        let alone = root.join("figs-alone");
        render_all(&runs, &alone, Scale::Full).unwrap();
        assert!(text(&alone.join(LATEST), durable).contains("aaaaaaa"));
        assert!(text(&alone.join(LATEST), memory).contains("ccccccc"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_tail_is_drawn_only_where_its_count_holds_its_quantile() {
        let root = std::env::temp_dir().join(format!("supdb-next-figtail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let m = |workload: &str, quantity: &str, size: u64, v: f64| crate::row::Measurement {
            workload: workload.to_string(),
            arm: "supdb".to_string(),
            guarantee: Guarantee::Durable,
            size: Some(size),
            quantity: quantity.to_string(),
            unit: "x".to_string(),
            samples: vec![v, v, v],
        };
        // At ten thousand keys every count holds its quantile; at thirty
        // thousand none does: 99 reads under a p99, 99 commits under a
        // load's, the rewrite's 99 reads under its p99 and p99.9, and its
        // 999 commits under its commits' p99.9.
        let mut ms = Vec::new();
        for (size, n) in [(10_000u64, 0.0), (30_000, 1.0)] {
            ms.extend([
                m("read", "p99_us", size, 5.0),
                m("read", "ops", size, 100.0 - n),
                m("load", "commit_p99_us", size, 9.0),
                m("load", "commits", size, 100.0 - n),
            ]);
            // By its name today and by a banked row's.
            for beside in ["beside-rewrite", "beside"] {
                let reads = if n == 0.0 { 1000.0 } else { 99.0 };
                ms.extend([
                    m(beside, "p99_us", size, 7.0),
                    m(beside, "p999_us", size, 8.0),
                    m(beside, "reads", size, reads),
                    m(beside, "commit_p999_us", size, 9.0),
                    m(beside, "commits", size, 1000.0 - n),
                ]);
            }
        }
        let mut machine = crate::env::capture();
        machine.mem_limit_bytes = None;
        let row = Row {
            utc: "20260101T000000Z".to_string(),
            sha: "0123456".to_string(),
            rustc: "test".to_string(),
            scale: Scale::Quick,
            machine,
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
            measurements: ms,
        };
        for q in &row.measurements {
            let holds = tail_holds(&row, q);
            let counted = crate::run::is_ops(&q.quantity) || crate::run::is_tail_count(&q.quantity);
            if !counted {
                assert_eq!(
                    holds,
                    q.size == Some(10_000),
                    "{} {} at {:?}",
                    q.workload,
                    q.quantity,
                    q.size
                );
            }
        }
        // A tail whose row records no count beside it is not drawn.
        let mut bare = row.clone();
        bare.measurements.retain(|q| {
            !crate::run::is_ops(&q.quantity) && !crate::run::is_tail_count(&q.quantity)
        });
        assert!(bare.measurements.iter().all(|q| !tail_holds(&bare, q)));
        // Drawn: the tails' figures hold the one rung, the counts no figure.
        std::fs::create_dir_all(&root).unwrap();
        let drawn = render_row(&row, &root, &[]).unwrap();
        let names: Vec<String> = drawn
            .iter()
            .map(|r| r.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().all(|n| !n.contains("-ops-")
                && !n.contains("-commits-")
                && !n.contains("-reads-")),
            "{names:?}"
        );
        let fig = std::fs::read_to_string(root.join("quick-read-p99_us-durable.svg")).unwrap();
        assert!(
            !fig.contains("3×10⁴"),
            "the rung whose count cannot hold it"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The overview is of a row that holds every panel for every engine at
    /// every rung, and an arm that prices one mechanism is on no figure.
    #[test]
    fn the_overview_is_of_a_whole_row_and_no_figure_draws_a_mechanisms_arm() {
        let [ycsb, mixes] = OVERVIEW_FAMILIES;
        let whole_of = |families: &[(&str, &str)], leave: Option<(&str, &str, u64)>| {
            let mut ms = Vec::new();
            let mut of: Vec<_> = families.iter().flat_map(|f| overview_panels(*f)).collect();
            of.sort();
            of.dedup();
            for (workload, quantity, _) in &of {
                for (i, arm) in ["supdb", "lmdb", "rocksdb-tuned"].iter().enumerate() {
                    for size in [10_000, 30_000, 100_000] {
                        if leave == Some((workload.as_str(), *arm, size)) {
                            continue;
                        }
                        let v = 1.0e6 / (i + 1) as f64;
                        ms.push(crate::row::Measurement {
                            workload: workload.to_string(),
                            arm: arm.to_string(),
                            guarantee: Guarantee::Durable,
                            size: Some(size),
                            quantity: quantity.to_string(),
                            unit: "x/s".to_string(),
                            samples: vec![v, v * 1.1, v * 0.9],
                        });
                    }
                }
            }
            Row {
                utc: "20260101T000000Z".to_string(),
                sha: "0123456".to_string(),
                rustc: "test".to_string(),
                scale: Scale::Quick,
                machine: crate::env::capture(),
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
                measurements: ms,
            }
        };
        let whole = |leave: Option<(&str, &str, u64)>| whole_of(&[mixes], leave);
        let svg = overview(&whole(None)).expect("a whole row has its overview");
        for (_, _, words) in overview_panels(mixes) {
            assert!(svg.contains(&esc(&words)), "a panel says {words:?}");
        }
        // YCSB's name is its own workloads', and no mix's that commits a
        // hundred writes at a time.
        assert!(!svg.contains("YCSB"));
        // The RocksDB drawn is the one that stands for it in the row.
        let mut today = whole(None);
        today.rocksdb_keeps = true;
        today.machine.mem_limit_bytes = None;
        assert!(overview(&today).is_none(), "no arm that keeps its memtable");
        for m in &mut today.measurements {
            if m.arm == "rocksdb-tuned" {
                m.arm = "rocksdb-tuned-memtable".into();
            }
        }
        assert!(overview(&today).unwrap().contains(">RocksDB</text>"));
        // And what a commit holds is said, as the row was run.
        assert!(svg.contains(": 1,000 new keys each in the loads, 100 updates in the mixes."));
        let mut one = whole(None);
        one.commits.mix = 1;
        assert!(overview(&one)
            .unwrap()
            .contains(": 1,000 new keys each in the loads, 1 update in the mixes."));
        // A band and a curve an engine a panel.
        assert_eq!(svg.matches("<path").count(), 2 * 3 * 8);
        for (workload, _, _) in overview_panels(mixes) {
            assert!(
                overview(&whole(Some((&workload, "lmdb", 30_000)))).is_none(),
                "{workload} without a rung of one engine"
            );
        }
        // A row that holds YCSB's own draws those, and one that holds them
        // in part the mixes.
        let both = overview(&whole_of(&[ycsb, mixes], None)).unwrap();
        assert!(both.contains("YCSB A, half updates, ops/s") && !both.contains("Mix A"));
        assert!(both.contains(": 1,000 new keys each in the loads, 1 write in YCSB."));
        let part = whole_of(&[ycsb, mixes], Some(("ycsb1-B", "lmdb", 30_000)));
        assert_eq!(overview(&part).unwrap(), svg);
        // The newest whole row of each shape of key has its overview, at one
        // name in the copies' two directories; a row that wants a rung, or
        // of other values, takes neither's place.
        let root =
            std::env::temp_dir().join(format!("supdb-next-figoverview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let runs = root.join("runs");
        let ids = crate::workload::KeyShape::Ids;
        let put = |utc: &str, keys, value_size, leave| {
            let mut r = whole(leave);
            (r.utc, r.keys, r.value_size) = (utc.to_string(), keys, value_size);
            r.write(&runs).unwrap();
        };
        let v = crate::run::VALUE_SIZE;
        let lacks = Some(("load", "lmdb", 30_000));
        put("20260101T000000Z", Default::default(), v, None);
        put("20260102T000000Z", ids, v, None);
        put("20260103T000000Z", ids, v, lacks);
        put("20260104T000000Z", ids, 1024, None);
        put("20260105T000000Z", Default::default(), v, lacks);
        let drawn = render_overview(&runs, Scale::Quick, &root.join("figs")).unwrap();
        let mut at: Vec<(PathBuf, &str)> =
            drawn.iter().map(|r| (r.path.clone(), &r.utc[..])).collect();
        at.sort();
        let name = "quick-overview.svg";
        let to = |dir: &str| root.join("figs").join(dir).join(name);
        assert_eq!(
            at,
            [
                (to(LATEST), "20260101T000000Z"),
                (to(LATEST_IDS), "20260102T000000Z")
            ]
        );
        assert!(at.iter().all(|(p, _)| p.exists()));
        let _ = std::fs::remove_dir_all(&root);
        // One curve of the engine's a guarantee.
        let drawn = |without: &str| -> Vec<String> {
            let mut arms: Vec<String> = crate::engines::ARMS_EVERYWHERE.map(String::from).to_vec();
            arms.retain(|a| a.starts_with("supdb") && a != without);
            let of = arms.clone();
            arms.retain(|a| is_a_curve(a, &of));
            arms
        };
        assert_eq!(drawn(""), ["supdb", "supdb-nosync", "supdb-heldnoframes"]);
        let before = drawn("supdb-nosync");
        assert_eq!(before, ["supdb", "supdb-ingest", "supdb-heldnoframes"]);
    }

    /// The memory guarantee's figures are the pair's: drawn where the held
    /// arm and FASTER both have the cell, with the engine's arm as "supdb"
    /// in the headline and FASTER named, and not drawn where one of them
    /// stands alone -- the held arm's scans, and every cell of a row from
    /// before the held arm.
    #[test]
    fn the_memory_groups_figures_are_the_pairs_and_no_arms_alone() {
        let root =
            std::env::temp_dir().join(format!("supdb-next-figmemory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let m = |workload: &str, quantity: &str, arm: &str, g: Guarantee, v: f64| {
            crate::row::Measurement {
                workload: workload.to_string(),
                arm: arm.to_string(),
                guarantee: g,
                size: Some(10_000),
                quantity: quantity.to_string(),
                unit: "x/s".to_string(),
                samples: vec![v, v * 1.1, v * 0.9],
            }
        };
        let row = |measurements| {
            let mut machine = crate::env::capture();
            machine.mem_limit_bytes = None;
            Row {
                utc: "20260101T000000Z".to_string(),
                sha: "0123456".to_string(),
                rustc: "test".to_string(),
                scale: Scale::Quick,
                machine,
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
                measurements,
            }
        };
        let mem = Guarantee::Memory;
        let both = row(vec![
            m("read", "reads_per_s", "supdb-held", mem, 3.0e6),
            m("read", "reads_per_s", "faster", mem, 2.0e6),
            m("mix100-F", "ops_per_s", "supdb-held", mem, 1.0e6),
            m("mix100-F", "ops_per_s", "faster", mem, 2.0e6),
            m("scan", "entries_per_s", "supdb-held", mem, 5.0e7),
            m("read", "reads_per_s", "supdb", Guarantee::Durable, 2.0e6),
            m("read", "reads_per_s", "lmdb", Guarantee::Durable, 1.0e6),
        ]);
        let out = root.join("both");
        std::fs::create_dir_all(&out).unwrap();
        let drawn = render_row(&both, &out, &[]).unwrap();
        let title = |name: &str| {
            drawn
                .iter()
                .find(|r| r.path.file_name().unwrap().to_string_lossy() == name)
                .map(|r| r.title.clone())
        };
        assert_eq!(
            title("quick-read-reads_per_s-memory.svg").as_deref(),
            Some("At 10⁴ keys supdb is 1.5× ahead of FASTER"),
            "{drawn:?}"
        );
        assert_eq!(
            title("quick-mix100-F-ops_per_s-memory.svg").as_deref(),
            Some("At 10⁴ keys supdb is 2.0× behind FASTER"),
            "{drawn:?}"
        );
        assert_eq!(title("quick-scan-entries_per_s-memory.svg"), None);
        assert_eq!(
            title("quick-read-reads_per_s-durable.svg").as_deref(),
            Some("At 10⁴ keys supdb is 2.0× ahead of LMDB")
        );
        assert_eq!(drawn.len(), 3, "{drawn:?}");
        let svg = std::fs::read_to_string(out.join("quick-read-reads_per_s-memory.svg")).unwrap();
        for text in [
            "in memory until a checkpoint",
            "FASTER",
            "supdb (log held in memory)",
        ] {
            assert!(svg.contains(text), "the pair's figure says {text:?}");
        }
        // A floor taken at a rung is no engine's curve and no figure of its
        // own: over the rungs it is the durable load's reference, before the
        // one of the sitting's start.
        let d = Guarantee::Durable;
        let mut start = m("wal-floor", "ops_per_s", FLOOR_ARM, d, 9.0e6);
        start.size = None;
        let mut far = m("wal-floor-rung", "ops_per_s", FLOOR_ARM, d, 3.0e6);
        far.size = Some(30_000);
        let mut loads = vec![
            m("load", "ops_per_s", "supdb", d, 2.0e6),
            m("load", "ops_per_s", "lmdb", d, 1.0e6),
            start,
        ];
        let line = |ms: &[crate::row::Measurement]| {
            let (cs, floors) = comparisons(&row(ms.to_vec()), &[]);
            assert_eq!(cs.len(), 1, "the load's figure alone");
            assert_eq!(cs[0].curves.len(), 2);
            floor_for("load", "ops_per_s", d, floors, 116).unwrap().0
        };
        assert_eq!(line(&loads), 9.0e6, "a row without the rungs' own");
        loads.push(m("wal-floor-rung", "ops_per_s", FLOOR_ARM, d, 1.0e6));
        loads.push(far);
        assert_eq!(line(&loads), 2.0e6);
        // An arm that did not hold an offered rate in every rep has no
        // point under it, and a figure all of whose arms missed is none.
        let beside = |supdb: f64| {
            let (w, q) = ("beside-10k", "reads_per_s");
            let of = |q, arm, v| m(w, q, arm, Guarantee::Durable, v);
            row(vec![
                of("updates_per_s", "supdb", supdb),
                of("updates_per_s", "lmdb", 1.0),
                of(q, "supdb", 2.0e6),
                of(q, "lmdb", 1.0e6),
            ])
        };
        let out = root.join("missed");
        std::fs::create_dir_all(&out).unwrap();
        let reads = |supdb| -> Vec<Rendered> {
            let mut drawn = render_row(&beside(supdb), &out, &[]).unwrap();
            drawn.retain(|d| d.path.to_string_lossy().contains("reads_per_s"));
            drawn
        };
        let held = reads(2.0e4);
        assert_eq!(held.len(), 1);
        let svg = std::fs::read_to_string(&held[0].path).unwrap();
        assert!(svg.contains(pretty("supdb")) && !svg.contains(pretty("lmdb")));
        assert!(reads(1.0).is_empty());
        // FASTER alone, as every row before the held arm has it.
        let alone = row(vec![
            m("read", "reads_per_s", "faster", mem, 2.0e6),
            m("read", "reads_per_s", "supdb", Guarantee::Durable, 2.0e6),
            m("read", "reads_per_s", "lmdb", Guarantee::Durable, 1.0e6),
        ]);
        let out = root.join("alone");
        std::fs::create_dir_all(&out).unwrap();
        let drawn = render_row(&alone, &out, &[]).unwrap();
        assert_eq!(drawn.len(), 1, "{drawn:?}");
        assert!(drawn[0]
            .path
            .ends_with("quick-read-reads_per_s-durable.svg"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn si_suffixes() {
        assert_eq!(si(2_000_000.0), "2M");
        assert_eq!(si(1_500.0), "1.5k");
        assert_eq!(si(0.3), "0.3");
    }
}
