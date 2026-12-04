//! Figures: one program draws every figure from `runs/`, so a figure that
//! disagrees with the data is a bug here and not a stale file.
//!
//! The rules are DESIGN.md's, which are Doumont's: one message per figure
//! and the message is the title; a curve per arm over the size ladder,
//! never a bar; two axes and nothing else; direct labels, no legend; the
//! CI as a light band; one typeface, two sizes; black on white.
//!
//! Colour was computed, not eyeballed. An all-grey ladder failed the
//! normal-vision separation check between its two lightest greys (ΔE 13.4,
//! floor 15). Ink for the default, one accent for the shipping option, and
//! one grey for the comparators passes it (17.1) and the colour-blind check
//! (14.3) with every mark at 3:1 against the surface; the two comparators
//! share the grey and differ by dash and by their label. The validator also
//! reports that the palette is not a saturated categorical one, which is
//! true and intended.

use crate::gate::higher_is_better;
use crate::row::{Guarantee, Row};
use crate::run::{FLOOR_ARM, KEY_SIZE, VALUE_SIZE};
use crate::stats::{Samples, CI_CONF, CI_RESAMPLES};
use crate::Scale;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

const INK: &str = "#1b1b1b";
const ACCENT: &str = "#2b6cb0";
const GREY: &str = "#8c8c8c";
const RULE: &str = "#c8c8c8";
const MUTED: &str = "#6b6b6b";
const FONT: &str = "-apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif";

const W: f64 = 760.0;
const H: f64 = 420.0;
const LEFT: f64 = 72.0;
const RIGHT: f64 = 150.0;
const TOP: f64 = 88.0;
const BOTTOM: f64 = 48.0;

/// How an arm is drawn: colour and dash. The default in ink, the shipping
/// options in the accent with the second dashed, comparators in grey with
/// the second dashed.
fn style(arm: &str) -> (&'static str, &'static str) {
    match arm {
        "supdb" | "supdb-ingest" | "supdb-held" | "supdb-heldnoframes" | "supdb-heldpart" => {
            (INK, "")
        }
        "supdb-noadvice" => (ACCENT, ""),
        "supdb-nocache" => (ACCENT, "7,4"),
        "supdb-forms" => (ACCENT, "4,2"),
        "supdb-nosnap" => (ACCENT, "6,2"),
        "supdb-settle" => (ACCENT, "8,2"),
        "supdb-cache256" => (ACCENT, "2,3"),
        "lmdb" | "lmdb-nosync" | "faster" => (GREY, ""),
        "lmdb-nordahead" => (GREY, "4,2"),
        "rocksdb-tuned" | "rocksdb-tuned-nosync" | "rocksdb-nosync" => (GREY, "7,4"),
        "rocksdb-tuned-lz4" => (GREY, "1,3"),
        _ => (GREY, "2,3"),
    }
}

/// The comparator's name as a reader knows it.
fn pretty(arm: &str) -> &'static str {
    match arm {
        "supdb" => "supdb",
        "supdb-nozpages" => "supdb (no compact form)",
        "supdb-noadvice" => "supdb (no advice)",
        "supdb-nocache" => "supdb (no block cache)",
        "supdb-forms" => "supdb (forms at ingest)",
        "supdb-nosnap" => "supdb (a snapshot per handle)",
        "supdb-settle" => "supdb (settle at commit, no forms)",
        "supdb-cache256" => "supdb (256 MB block cache)",
        "supdb-cache256tofit" => "supdb (256 MB cache, fitted)",
        "supdb-ingest" => "supdb (buffered)",
        "supdb-held" => "supdb (log held in memory)",
        "supdb-heldpart" => "supdb (log held in memory)",
        "supdb-heldnoframes" => "supdb (in memory until a sync)",
        "lmdb" => "LMDB",
        "lmdb-nordahead" => "LMDB (no readahead)",
        "lmdb-nosync" => "LMDB (nosync)",
        "rocksdb-tuned" => "RocksDB",
        "rocksdb-tuned-nosync" => "RocksDB (nosync)",
        "rocksdb-tuned-lz4" => "RocksDB (LZ4)",
        "rocksdb-nosync" => "RocksDB (untuned, nosync)",
        "faster" => "FASTER",
        _ => "?",
    }
}

fn workload_noun(w: &str) -> &'static str {
    match w {
        "load" => "Ordered load",
        "load-shuffled" => "Shuffled load",
        "read" => "Point reads",
        "read-cold" => "Point reads, cold: every core's caches walked over before each 256 gets, each key read once",
        "scan" => "Ordered scans",
        "scan-mixed" => "Ordered scans on the store the mixes leave",
        "scan-lag" => "Ordered scans against merge lag",
        "lag-burst" => "The lag sweep's bursts",
        "recover" => "Recovery after a crash at the end of an ordered load",
        "recover-shuffled" => "Recovery after a crash at the end of a shuffled load",
        "ycsb-A" => "YCSB-A, update-heavy (50/50 read/update, zipfian)",
        "ycsb-B" => "YCSB-B, read-mostly (95/5 read/update, zipfian)",
        "ycsb-C" => "YCSB-C, read-only (zipfian), warm: on the store read through",
        "ycsb-D" => "YCSB-D, read-latest (95/5 read/insert)",
        "ycsb-E" => "YCSB-E, short ranges (95/5 scan/insert, zipfian)",
        "ycsb-F" => "YCSB-F, read-modify-write (50/50, zipfian)",
        "ycsbs-A" => "YCSB-A, update-heavy (50/50 read/update, scrambled zipfian)",
        "ycsbs-B" => "YCSB-B, read-mostly (95/5 read/update, scrambled zipfian)",
        "ycsbs-C" => "YCSB-C, read-only (scrambled zipfian), warm: on the store read through",
        "ycsbs-D" => "YCSB-D, read-latest (95/5 read/insert, latest)",
        "ycsbs-E" => "YCSB-E, short ranges (95/5 scan/insert, scrambled zipfian)",
        "ycsbs-F" => "YCSB-F, read-modify-write (50/50, scrambled zipfian)",
        "threads-A" => "Reads and updates from several threads (50/50, scrambled zipfian)",
        "threads-A-uniform" => "Reads and updates from several threads (50/50, uniform)",
        "threads-RMW" => "Read-modify-writes from several threads (scrambled zipfian)",
        "threads-RMW-uniform" => "Read-modify-writes from several threads (uniform)",
        _ => "",
    }
}

/// The floors a run recorded, as medians: records per second for one
/// durable framed append, bytes per second for one mapped sequential walk.
#[derive(Default, Clone, Copy)]
struct Floors {
    wal_ops_s: Option<f64>,
    scan_bytes_s: Option<f64>,
}

/// Which floor a figure is read against, in the figure's own unit, and
/// its label. The one-barrier floor bounds a durable load; the mmap floor
/// bounds a scan, converted from bytes to the suite's fixed entry size.
fn floor_for(
    workload: &str,
    quantity: &str,
    guarantee: Guarantee,
    floors: Floors,
) -> Option<(f64, &'static str)> {
    match (workload, quantity, guarantee) {
        ("load" | "load-shuffled", "ops_per_s", Guarantee::Durable) => {
            floors.wal_ops_s.map(|f| (f, "one-barrier floor"))
        }
        ("scan", "entries_per_s", _) => floors
            .scan_bytes_s
            .map(|f| (f / (KEY_SIZE + VALUE_SIZE) as f64, "mmap floor")),
        _ => None,
    }
}

struct Point {
    size: u64,
    median: f64,
    lo: f64,
    hi: f64,
}

struct Curve {
    arm: String,
    points: Vec<Point>,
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
/// were its newest row's. Then a copy into `out/latest/`, each guarantee's
/// figures from the class whose row of them is the newest, so a document
/// can embed a figure by a path that survives a change of host
/// (`docs/figures/`, the README). The index lists the classes' own files.
/// Returns what was written. A function of the rows alone: drawn twice
/// from the same rows it writes the same bytes, which is what lets the
/// gate hold a committed set to them (`scripts/figures.sh --check`).
pub fn render_all(runs: &Path, out: &Path, scale: Scale) -> io::Result<Vec<Rendered>> {
    let dir = runs.join(scale.as_str());
    // A class's rows by when they were banked, and whether its keys are
    // the numbered ones. The rows are read again one at a time below: a
    // scale's rows together are hundreds of megabytes parsed.
    let mut classes: BTreeMap<String, (bool, Vec<(String, PathBuf)>)> = BTreeMap::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let r = Row::read(&p)?;
            let class = classes
                .entry(r.class())
                .or_insert_with(|| (r.keys.is_numbered(), Vec::new()));
            class.1.push((r.utc, p));
        }
    }
    let mut written: Vec<Rendered> = Vec::new();
    for (class, (_, rows)) in &mut classes {
        rows.sort_by(|a, b| b.cmp(a));
        let sub = out.join(class.replace('/', "_"));
        std::fs::create_dir_all(&sub)?;
        let mut drawn: Vec<Guarantee> = Vec::new();
        for (_, path) in rows.iter() {
            if GUARANTEES.iter().all(|g| drawn.contains(g)) {
                break;
            }
            let w = render_row(&Row::read(path)?, &sub, &drawn)?;
            for r in &w {
                if !drawn.contains(&r.guarantee) {
                    drawn.push(r.guarantee);
                }
            }
            written.extend(w);
        }
    }
    if !written.is_empty() {
        write_index(out, &written)?;
    }
    // The copy, among the classes of the numbered keys: the series the
    // documents' figures are of. A row of another shape of keys is a series
    // beside it, drawn under its own class above, and takes this copy only
    // where no row of numbered keys is there to.
    let numbered = classes.values().any(|(numbered, _)| *numbered);
    let to = out.join(LATEST);
    for g in GUARANTEES {
        let newest = classes
            .iter()
            .filter(|(_, (n, _))| *n || !numbered)
            .filter_map(|(class, _)| {
                let from = out.join(class.replace('/', "_"));
                written
                    .iter()
                    .find(|r| r.guarantee == g && r.path.starts_with(&from))
                    .map(|r| (r.utc.clone(), from))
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
    Ok(written)
}

/// The guarantees a figure compares within, each drawn from its own newest
/// row (`render_all`).
const GUARANTEES: [Guarantee; 3] = [Guarantee::Durable, Guarantee::Buffered, Guarantee::Memory];

/// The directory under a scale's figures that holds a copy of the newest
/// class's set.
pub const LATEST: &str = "latest";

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

/// The row's figures into `out`, but for the guarantees in `drawn`, which
/// a newer row of its class drew.
fn render_row(row: &Row, out: &Path, drawn: &[Guarantee]) -> io::Result<Vec<Rendered>> {
    let mut groups: Groups = BTreeMap::new();
    let mut floors = Floors::default();
    for m in row
        .measurements
        .iter()
        .filter(|m| !crate::gate::is_audit(&m.workload))
    {
        // Before its interval is drawn: an older row is read for the
        // guarantees no newer one drew, which is most often none of its.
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
        let s = Samples::new(m.samples.clone());
        let (lo, hi) = s.median_ci(CI_CONF, CI_RESAMPLES);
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
            .push(Point {
                size,
                median: s.median(),
                lo,
                hi,
            });
    }
    let mut written = Vec::new();
    for ((workload, quantity, unit, guarantee), arms) in groups {
        let order = arm_order(arms.keys());
        let mut curves: Vec<Curve> = order
            .iter()
            .filter_map(|a| arms.get(a).map(|pts| (a.clone(), pts)))
            .map(|(arm, pts)| {
                let mut points: Vec<Point> = pts
                    .iter()
                    .map(|p| Point {
                        size: p.size,
                        median: p.median,
                        lo: p.lo,
                        hi: p.hi,
                    })
                    .collect();
                points.sort_by_key(|p| p.size);
                Curve { arm, points }
            })
            .collect();
        curves.reverse();
        let g = match guarantee {
            Guarantee::Durable => "durable",
            Guarantee::Buffered => "buffered",
            // A figure is a comparison within a guarantee, and this one's
            // two arms do not run the same workloads: FASTER has no scan
            // and reopens no store (`engines::ALLOWED_GAPS`), so the held
            // arm's scans, its E and its recoveries have nothing beside
            // them, and a row from before the held arm holds FASTER
            // alone. Those are cells of the row and no figure.
            Guarantee::Memory if curves.len() < 2 => continue,
            Guarantee::Memory => "memory",
        };
        let name = format!("{}-{workload}-{quantity}-{g}.svg", row.scale.as_str());
        let (svg, title) = figure(row, &workload, &quantity, &unit, guarantee, &curves, floors);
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

fn figure(
    row: &Row,
    workload: &str,
    quantity: &str,
    unit: &str,
    guarantee: Guarantee,
    curves: &[Curve],
    floors: Floors,
) -> (String, String) {
    let up = higher_is_better(quantity).unwrap_or(true);
    let floor = floor_for(workload, quantity, guarantee, floors);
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

    let (title, context) = message(workload, guarantee, quantity, curves, smax, up);
    let reps = row
        .measurements
        .iter()
        .find(|m| m.workload == workload && m.quantity == quantity)
        .map(|m| m.samples.len())
        .unwrap_or(0);
    let provenance = format!(
        "{} · {} · {}-{}-{} · median with {:.0}% CI over {} reps",
        row.class(),
        &row.sha[..row.sha.len().min(7)],
        &row.utc[..4],
        &row.utc[4..6],
        &row.utc[6..8],
        CI_CONF * 100.0,
        reps,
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
    let mem_keys =
        (row.machine.mem_total_kb as f64 * 1024.0 / (KEY_SIZE + VALUE_SIZE) as f64) as u64;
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
        let dash_attr = if dash.is_empty() {
            String::new()
        } else {
            format!(r#" stroke-dasharray="{dash}""#)
        };
        let width = if c.arm.starts_with("supdb") { 2.0 } else { 1.6 };
        let _ = writeln!(
            s,
            r#"<path d="{d}" fill="none" stroke="{col}" stroke-width="{width}" stroke-linejoin="round" stroke-linecap="round"{dash_attr}/>"#
        );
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

/// The title is the message: supdb's default against each comparator at
/// the top rung, as a factor in whichever direction the quantity is good,
/// so "ahead" always means better and the factor is never below one. The
/// second line is the context the message is read in. "Level" is within
/// five percent, which is inside this suite's noise on every machine so far.
fn message(
    workload: &str,
    guarantee: Guarantee,
    quantity: &str,
    curves: &[Curve],
    top: u64,
    up: bool,
) -> (String, String) {
    let at = |arm: &str| {
        curves
            .iter()
            .find(|c| c.arm == arm)
            .and_then(|c| c.points.iter().find(|p| p.size == top))
            .map(|p| p.median)
    };
    // The group's own engine arm: the default where it is durable, and
    // the one arm the engine has in each of the other two.
    let mine = at("supdb")
        .or_else(|| at("supdb-ingest"))
        .or_else(|| at("supdb-heldnoframes"))
        .or_else(|| at("supdb-held"))
        .or_else(|| at("supdb-heldpart"));
    let noun = workload_noun(workload);
    let what = match quantity {
        "ops_per_s" | "reads_per_s" | "entries_per_s" => "throughput".to_string(),
        "p99_us" => "p99 latency".to_string(),
        "open_ms" => "time to open".to_string(),
        "first_read_us" => "first read".to_string(),
        "unrecovered_batches" => "acknowledged batches not recovered".to_string(),
        "device_bytes_per_byte" => "device bytes per byte".to_string(),
        "bytes_on_disk_per_byte" => "bytes on disk per byte".to_string(),
        q => match crate::run::threads_of(q) {
            Some(t) => format!("aggregate throughput on {t} threads"),
            None => q.to_string(),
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
    for comp in [
        "lmdb",
        "lmdb-nordahead",
        "lmdb-nosync",
        "rocksdb-tuned",
        "rocksdb-tuned-lz4",
        "rocksdb-tuned-nosync",
        "rocksdb-nosync",
        "faster",
    ] {
        if let (Some(m), Some(c)) = (mine, at(comp)) {
            if c > 0.0 && m > 0.0 {
                let adv = if up { m / c } else { c / m };
                if (adv - 1.0).abs() < 0.05 {
                    level.push(pretty(comp).to_string());
                } else if adv >= 1.0 {
                    ahead.push(format!("{adv:.1}× ahead of {}", pretty(comp)));
                } else {
                    behind.push(format!("{:.1}× behind {}", 1.0 / adv, pretty(comp)));
                }
            }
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

fn si(v: f64) -> String {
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

fn esc(s: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(
            order.len(),
            order
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
        );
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
                resumptions: vec![],
                keys: Default::default(),
                build: String::new(),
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
                resumptions: vec![],
                keys: Default::default(),
                build: String::new(),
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
                resumptions: vec![],
                keys: Default::default(),
                build: String::new(),
                measurements,
            }
        };
        let mem = Guarantee::Memory;
        let both = row(vec![
            m("read", "reads_per_s", "supdb-held", mem, 3.0e6),
            m("read", "reads_per_s", "faster", mem, 2.0e6),
            m("ycsb-F", "ops_per_s", "supdb-held", mem, 1.0e6),
            m("ycsb-F", "ops_per_s", "faster", mem, 2.0e6),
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
            title("quick-ycsb-F-ops_per_s-memory.svg").as_deref(),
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
