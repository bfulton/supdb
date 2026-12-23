//! The figures and the tables of the long passes (`long`), drawn from a row
//! as `figures` draws the series': the same type, inks and colours, direct
//! labels and no legend.
//!
//! A workload is one figure, a panel an arm, one above the other on one
//! axis of time. A panel's height is the arm's rate over the median second
//! of its run, since what the figure asks is how steady an engine is and
//! not how fast: the median is said beside it. A run is a line of its own,
//! one over another where there are several, and never an average. Under a
//! panel are its marks: the seconds an engine's own count moved in.
//!
//! `moves` is one figure too, a panel for each layout held from the start,
//! the held layout in grey and the default over it on one logarithmic axis.

use crate::figures::{dash_attr, esc, pretty, si, style, BLUE, FONT, GREY, INK, MUTED, RULE};
use crate::line::Line;
use crate::long::{LongRow, LongRun, Whole};
use crate::moves;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const W: f64 = 760.0;
const LEFT: f64 = 72.0;
const RIGHT: f64 = 170.0;
const TOP: f64 = 84.0;
const PANEL: f64 = 84.0;
const GAP: f64 = 40.0;
const PLOT: f64 = W - LEFT - RIGHT;
/// A panel's top, in medians of the arm's own seconds.
const TALL: f64 = 2.0;

/// An engine's counts a mark stands for, with what the figure calls each.
/// supdb's are `Db::seal_waits` and `Db::zpage_counts`, RocksDB's its
/// `cfstats` and `dbstats`; LMDB and FASTER start no work of their own and
/// have none.
const MARKS: [(&str, &str); 5] = [
    ("flushes", "flush"),
    ("merges", "merge"),
    ("stall_us", "stall"),
    ("to_compact", "to compact"),
    ("to_raw", "to raw"),
];

fn head(s: &mut String, h: f64, title: &str, context: &str, row: &LongRow) {
    let provenance = format!(
        "{} · {} · {}-{}-{}",
        row.machine.class(),
        &row.sha[..row.sha.len().min(7)],
        &row.utc[..4],
        &row.utc[4..6],
        &row.utc[6..8]
    );
    let _ = writeln!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{h}" viewBox="0 0 {W} {h}" font-family="{FONT}" fill="{INK}">
<rect width="{W}" height="{h}" fill="white"/>
<text x="{LEFT}" y="28" font-size="15" font-weight="600">{}</text>
<text x="{LEFT}" y="47" font-size="12">{}</text>
<text x="{LEFT}" y="64" font-size="11" fill="{MUTED}">{}</text>"#,
        esc(title),
        esc(context),
        esc(&provenance)
    );
}

fn text(s: &mut String, x: f64, y: f64, anchor: &str, col: &str, what: &str) {
    let _ = writeln!(
        s,
        r#"<text x="{x:.1}" y="{y:.1}" font-size="11" text-anchor="{anchor}" fill="{col}">{}</text>"#,
        esc(what)
    );
}

fn rule(s: &mut String, x1: f64, y1: f64, x2: f64, y2: f64, col: &str) {
    let _ = writeln!(
        s,
        r#"<line x1="{x1:.1}" y1="{y1:.1}" x2="{x2:.1}" y2="{y2:.1}" stroke="{col}" stroke-width="1"/>"#
    );
}

/// The axis of time under the last panel, `secs` long.
fn time_axis(s: &mut String, y: f64, secs: f64) {
    let step = [10.0, 30.0, 60.0, 120.0, 300.0, 600.0]
        .into_iter()
        .find(|t| secs / t <= 8.0)
        .unwrap_or(3600.0);
    let (unit, div) = if step < 60.0 {
        ("s", 1.0)
    } else {
        ("min", 60.0)
    };
    let mut t = 0.0;
    while t <= secs {
        let x = LEFT + t / secs * PLOT;
        rule(s, x, y, x, y + 5.0, RULE);
        text(s, x, y + 18.0, "middle", MUTED, &format!("{:.0}", t / div));
        t += step;
    }
    text(s, LEFT + PLOT + 8.0, y + 18.0, "start", MUTED, unit);
}

fn path(points: impl Iterator<Item = (f64, f64)>) -> String {
    let mut d = String::new();
    for (i, (x, y)) in points.enumerate() {
        let _ = write!(d, "{}{x:.1},{y:.1} ", if i == 0 { "M" } else { "L" });
    }
    d
}

fn curve(s: &mut String, d: &str, col: &str, width: f64, dash: &str) {
    let _ = writeln!(
        s,
        r#"<path d="{d}" fill="none" stroke="{col}" stroke-width="{width}" stroke-linejoin="round"{}/>"#,
        dash_attr(dash)
    );
}

/// The seconds in which a count moved, of a list as read at the start and
/// at each second's end.
pub fn moved(l: &Line, count: &str) -> Vec<usize> {
    let read = l.marks.get(count).map_or(&[][..], |v| v);
    (read.windows(2).enumerate())
        .filter(|(_, w)| w[1] > w[0])
        .map(|(i, _)| i)
        .collect()
}

fn arms_of<'a>(row: &'a LongRow, workload: &str) -> Vec<&'a str> {
    let mut arms: Vec<&str> = Vec::new();
    for r in row
        .runs
        .iter()
        .filter(|r| r.workload == workload && !r.killed)
    {
        if !arms.contains(&r.arm.as_str()) {
            arms.push(&r.arm);
        }
    }
    // In the order of the figures: the engine first, and by name.
    arms.sort_by_key(|a| (!a.starts_with("supdb"), *a));
    arms
}

fn runs_of<'a>(row: &'a LongRow, workload: &str, arm: &str) -> Vec<&'a LongRun> {
    (row.runs.iter())
        .filter(|r| r.workload == workload && r.arm == arm && !r.killed)
        .collect()
}

fn store_said(row: &LongRow) -> String {
    let limit = match row.machine.mem_limit_bytes {
        Some(b) => format!("under {} MiB of memory", b >> 20),
        None => "in memory".into(),
    };
    format!(
        "{} keys of {} bytes, {limit}",
        si(row.size as f64),
        row.value_size
    )
}

/// `n` runs, in a caption's words.
fn runs_said(n: usize) -> String {
    match n {
        1 => "one run".into(),
        n => format!("{n} runs, a line each"),
    }
}

/// The figure of one workload: how steady each arm was.
pub fn steadiness(row: &LongRow, workload: &str) -> Option<String> {
    let arms = arms_of(row, workload);
    if arms.is_empty() {
        return None;
    }
    let h = TOP + arms.len() as f64 * (PANEL + GAP) + 24.0;
    let all = || {
        row.runs
            .iter()
            .filter(|r| r.workload == workload && !r.killed)
    };
    let secs = all().map(|r| r.line.ops.len()).max().unwrap_or(1).max(1) as f64;
    // The title says the arm whose worst seconds were the most.
    let share = |arm: &str| {
        let runs = runs_of(row, workload, arm);
        let sum: f64 = runs.iter().map(|r| Whole::of(&r.line).under_half).sum();
        sum / runs.len().max(1) as f64
    };
    let said = |arm: &str| format!("{} {:.1}%", pretty(arm), share(arm) * 100.0);
    let title = format!(
        "{workload}: seconds under half an engine's own median, {}",
        said(arms[0])
    );
    let context = format!(
        "Operations each second over the run's median second, {}",
        store_said(row)
    );
    let mut s = String::new();
    head(&mut s, h, &title, &context, row);
    for (i, arm) in arms.iter().enumerate() {
        let top = TOP + i as f64 * (PANEL + GAP);
        let base = top + PANEL;
        let y = |v: f64| base - v.min(TALL) / TALL * PANEL;
        rule(&mut s, LEFT, base, LEFT + PLOT, base, RULE);
        rule(&mut s, LEFT, top, LEFT, base, RULE);
        for (v, l) in [(0.0, "0"), (1.0, "median"), (2.0, "twice")] {
            rule(&mut s, LEFT - 5.0, y(v), LEFT, y(v), RULE);
            text(&mut s, LEFT - 9.0, y(v) + 4.0, "end", MUTED, l);
        }
        let (col, _) = style(arm);
        let runs = runs_of(row, workload, arm);
        for r in &runs {
            let median = Whole::of(&r.line).median.max(1) as f64;
            let at = |(t, n): (usize, &u64)| {
                (LEFT + (t as f64 + 0.5) / secs * PLOT, y(*n as f64 / median))
            };
            let d = path(r.line.ops.iter().enumerate().map(at));
            curve(&mut s, &d, col, 1.2, "");
        }
        // The marks of the first run: a run's marks beside another's line
        // would be read as its own.
        let mut row_of = 0;
        for (count, name) in MARKS {
            let at = moved(&runs[0].line, count);
            if at.is_empty() {
                continue;
            }
            let yy = base + 5.0 + row_of as f64 * 6.0;
            let mut d = String::new();
            for t in &at {
                let x = LEFT + (*t as f64 + 0.5) / secs * PLOT;
                let _ = write!(d, "M{x:.1},{yy:.1}v4 ");
            }
            curve(
                &mut s,
                &d,
                if row_of % 2 == 0 { INK } else { MUTED },
                1.0,
                "",
            );
            let _ = writeln!(
                s,
                r#"<text x="{:.1}" y="{:.1}" font-size="7" text-anchor="end" fill="{MUTED}">{name}</text>"#,
                LEFT - 4.0,
                yy + 4.5
            );
            row_of += 1;
        }
        let lx = LEFT + PLOT + 8.0;
        text(&mut s, lx, top + 10.0, "start", col, pretty(arm));
        for (j, r) in runs.iter().take(4).enumerate() {
            let w = Whole::of(&r.line);
            let said = format!(
                "median {}/s, worst {}",
                si(w.median as f64),
                si(w.worst as f64)
            );
            text(
                &mut s,
                lx,
                top + 25.0 + 13.0 * j as f64,
                "start",
                MUTED,
                &said,
            );
        }
        let y = top + 25.0 + 13.0 * runs.len().min(4) as f64;
        text(&mut s, lx, y, "start", MUTED, &runs_said(runs.len()));
    }
    let foot = TOP + arms.len() as f64 * (PANEL + GAP) - GAP + 26.0;
    time_axis(&mut s, foot.max(h - 30.0), secs);
    s.push_str("</svg>\n");
    Some(s)
}

/// The figure of `moves`: the default over each layout held from the start.
pub fn moving(row: &LongRow) -> Option<String> {
    let arms = arms_of(row, moves::MOVES);
    let base = moves::ARMS[0];
    let held: Vec<&str> = arms.iter().copied().filter(|a| *a != base).collect();
    if held.is_empty() || !arms.contains(&base) {
        return None;
    }
    let behind = moves::against_default(row);
    let of = |arm: &str| -> Vec<f64> {
        (behind.iter().filter(|((a, _), _)| a == arm))
            .map(|(_, f)| *f)
            .collect()
    };
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let best = held
        .iter()
        .copied()
        .filter(|a| !of(a).is_empty())
        .min_by(|a, b| mean(&of(a)).total_cmp(&mean(&of(b))))?;
    let factor = mean(&of(best));
    let title = if factor < 1.0 {
        format!(
            "The default ends behind {}, which does its work in {:.0}% of the time",
            layout(best),
            factor * 100.0
        )
    } else {
        format!(
            "The default ends ahead of every layout held: the best, {}, takes {factor:.2}x its time",
            layout(best)
        )
    };
    let context = format!(
        "Operations a second, the default in blue over a held layout in grey, {}",
        store_said(row)
    );
    let h = TOP + 14.0 + held.len() as f64 * (PANEL + GAP) + 10.0;
    let runs: Vec<&LongRun> = arms
        .iter()
        .flat_map(|a| runs_of(row, moves::MOVES, a))
        .collect();
    let secs = runs.iter().map(|r| r.line.ops.len()).max()?.max(1) as f64;
    let top_rate = runs
        .iter()
        .flat_map(|r| &r.line.ops)
        .max()
        .copied()?
        .max(10) as f64;
    let low = runs
        .iter()
        .flat_map(|r| &r.line.ops)
        .filter(|n| **n > 0)
        .min()
        .copied()?;
    let (d0, d1) = ((low as f64).log10().floor(), top_rate.log10().ceil());
    let mut s = String::new();
    head(&mut s, h, &title, &context, row);
    let first = runs_of(row, moves::MOVES, base)[0];
    for (name, at) in &first.phases {
        let x = LEFT + *at as f64 / secs * PLOT;
        text(&mut s, x + 2.0, TOP + 4.0, "start", MUTED, name);
        let foot = TOP + 14.0 + held.len() as f64 * (PANEL + GAP) - GAP;
        rule(&mut s, x, TOP + 8.0, x, foot, RULE);
    }
    for (i, arm) in held.iter().enumerate() {
        let top = TOP + 14.0 + i as f64 * (PANEL + GAP);
        let bottom = top + PANEL;
        let y = |n: f64| bottom - (n.max(low as f64).log10() - d0) / (d1 - d0) * PANEL;
        rule(&mut s, LEFT, bottom, LEFT + PLOT, bottom, RULE);
        rule(&mut s, LEFT, top, LEFT, bottom, RULE);
        let mut e = d0;
        while e <= d1 {
            let v = 10f64.powf(e);
            rule(&mut s, LEFT - 5.0, y(v), LEFT, y(v), RULE);
            text(&mut s, LEFT - 9.0, y(v) + 4.0, "end", MUTED, &si(v));
            e += 1.0;
        }
        let mut draw = |arm: &str, col: &str, width: f64| {
            for r in runs_of(row, moves::MOVES, arm) {
                let at =
                    |(t, n): (usize, &u64)| (LEFT + (t as f64 + 0.5) / secs * PLOT, y(*n as f64));
                let d = path(r.line.ops.iter().enumerate().map(at));
                curve(&mut s, &d, col, width, "");
            }
        };
        draw(arm, GREY, 1.6);
        draw(base, BLUE, 1.2);
        for (count, _) in &MARKS[3..] {
            for t in moved(&first.line, count) {
                let x = LEFT + (t as f64 + 0.5) / secs * PLOT;
                let _ = writeln!(
                    s,
                    r#"<path d="M{x:.1},{bottom:.1}l-4,8h8z" fill="{BLUE}"/>"#
                );
            }
        }
        let lx = LEFT + PLOT + 8.0;
        text(&mut s, lx, top + 10.0, "start", GREY, layout(arm));
        for (j, f) in of(arm).iter().take(3).enumerate() {
            let said = format!("{f:.2}x the default's time");
            text(
                &mut s,
                lx,
                top + 25.0 + 13.0 * j as f64,
                "start",
                MUTED,
                &said,
            );
        }
    }
    let foot = TOP + 14.0 + held.len() as f64 * (PANEL + GAP) - GAP;
    time_axis(&mut s, foot + 10.0, secs);
    s.push_str("</svg>\n");
    Some(s)
}

/// A held layout as a reader knows it.
fn layout(arm: &str) -> &str {
    match arm {
        "supdb-nozpages" => "the raw form",
        "supdb-zpages" => "the compact form",
        "supdb-zpagesrecordraw" => "the record-coded form",
        "supdb-zstrideforced" => "the stride form",
        other => other,
    }
}

/// The row as tables, printed from it: a line a run, and for `moves` each
/// phase's rate and each held layout's time beside the default's.
pub fn tables(row: &LongRow) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "{}, {} s, {} at {}",
        store_said(row),
        row.secs,
        row.machine.class(),
        &row.sha[..row.sha.len().min(7)]
    );
    let _ = writeln!(
        s,
        "\n| workload | arm | run | median second | worst | under half | slowest call ms | \
         device GB | owed GB | settled s | flushes | merges | stalled s | layout switches |\n\
         |---|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|"
    );
    for r in &row.runs {
        if r.killed {
            let _ = writeln!(s, "| {} | {} | {} | killed |", r.workload, r.arm, r.run);
            continue;
        }
        let w = Whole::of(&r.line);
        let grew = |count: &str| {
            let read = r.line.marks.get(count)?;
            Some(read.last()?.saturating_sub(*read.first()?))
        };
        let n = |v: Option<u64>| v.map_or("-".to_string(), |v| v.to_string());
        let gb = |v: Option<u64>| v.map_or("-".to_string(), |v| format!("{:.2}", v as f64 / 1e9));
        let end = &r.end;
        let wrote = end.device_stop.zip(end.device_start);
        let slowest = r.line.slowest_us.iter().fold(0.0f64, |a, b| a.max(*b));
        let switched = grew("to_compact").map(|a| a + grew("to_raw").unwrap_or(0));
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {} | {:.1}% | {:.1} | {} | {} | {:.1} | {} | {} | {} | {} |",
            r.workload,
            r.arm,
            r.run,
            w.median,
            w.worst,
            w.under_half * 100.0,
            slowest / 1e3,
            gb(wrote.map(|(b, a)| b.saturating_sub(a))),
            gb(end.owed()),
            end.settle_secs,
            n(grew("flushes")),
            n(grew("merges")),
            grew("stall_us").map_or("-".into(), |u| format!("{:.1}", u as f64 / 1e6)),
            n(switched)
        );
    }
    for (arm, workload, why) in &row.left_out {
        let _ = writeln!(s, "\n{arm} runs no {workload}: {why}.");
    }
    let moving: Vec<&LongRun> = (row.runs.iter())
        .filter(|r| r.workload == moves::MOVES && !r.killed)
        .collect();
    if let Some(first) = moving.first() {
        let names: Vec<&str> = first.phases.iter().map(|p| p.0.as_str()).collect();
        let _ = writeln!(
            s,
            "\n| arm | run | {} | time for the default's work |\n|---|--:|{}--:|",
            names.join(" | "),
            "--:|".repeat(names.len())
        );
        let behind = moves::against_default(row);
        for r in &moving {
            let rates: Vec<String> = moves::rates(r).iter().map(|(_, n)| si(n.round())).collect();
            let f = behind.get(&(r.arm.clone(), r.run));
            let _ = writeln!(
                s,
                "| {} | {} | {} | {} |",
                r.arm,
                r.run,
                rates.join(" | "),
                f.map_or("-".into(), |f| format!("{f:.2}x"))
            );
        }
    }
    s
}

/// Every figure of the row, written under `out`.
pub fn render(row: &LongRow, out: &Path) -> Result<Vec<PathBuf>, String> {
    let at = |e: std::io::Error| format!("{}: {e}", out.display());
    std::fs::create_dir_all(out).map_err(at)?;
    let regime = match row.machine.mem_limit_bytes {
        Some(_) => "-limited",
        None => "",
    };
    let mut written = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    for r in &row.runs {
        if !names.contains(&r.workload.as_str()) {
            names.push(&r.workload);
        }
    }
    for name in names {
        let svg = match name {
            moves::MOVES => moving(row),
            _ => steadiness(row, name),
        };
        if let Some(svg) = svg {
            let path = out.join(format!("long-{name}{regime}.svg"));
            std::fs::write(&path, svg).map_err(at)?;
            written.push(path);
        }
    }
    Ok(written)
}
