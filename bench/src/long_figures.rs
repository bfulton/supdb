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
use crate::long::{death, LongRow, LongRun, Whole};
use crate::moves;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const W: f64 = 760.0;
const LEFT: f64 = 72.0;
const RIGHT: f64 = 170.0;
const TOP: f64 = 84.0;
const PANEL: f64 = 84.0;
const GAP: f64 = 40.0;
/// The height of a line of marks under a panel, and the ticks past which a
/// line of them is a band with their count.
const MARK: f64 = 12.0;
const TICKS: usize = 120;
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

/// A mark's count over the line, where it moved: how often it came, in the
/// mark's own unit.
fn grew(l: &Line, count: &str) -> Option<u64> {
    let read = l.marks.get(count)?;
    let n = read.last()?.saturating_sub(*read.first()?);
    (n > 0).then_some(n)
}

/// The marks of a run under its panel, a line a mark: a tick for each second
/// it came in, or a band from the first to the last where the ticks would
/// run together, and its count beside it.
fn marks(s: &mut String, l: &Line, base: f64, secs: f64) {
    let x = |t: usize| LEFT + (t as f64 + 0.5) / secs * PLOT;
    let there = MARKS.iter().filter(|(count, _)| grew(l, count).is_some());
    for (row, (count, name)) in there.enumerate() {
        let (at, n) = (moved(l, count), grew(l, count).unwrap_or(0));
        let y = base + 4.0 + row as f64 * MARK;
        let how = match *count {
            "stall_us" => format!("{name}, {:.1} s in all", n as f64 / 1e6),
            _ => format!("{name}, {n}"),
        };
        if at.len() > TICKS {
            let (from, to) = (x(at[0]), x(at[at.len() - 1]));
            let _ = writeln!(
                s,
                r#"<rect x="{from:.1}" y="{y:.1}" width="{:.1}" height="7" fill="{RULE}"/>"#,
                to - from
            );
        } else {
            let mut d = String::new();
            for t in at {
                let _ = write!(d, "M{:.1},{y:.1}v7 ", x(t));
            }
            curve(s, &d, INK, 1.0, "");
        }
        text(s, LEFT + PLOT + 8.0, y + 8.0, "start", MUTED, &how);
    }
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

/// The figure of one workload: how steady each arm was, and an empty panel
/// for each that cannot run it, with why.
pub fn steadiness(row: &LongRow, workload: &str) -> Option<String> {
    let arms = arms_of(row, workload);
    if arms.is_empty() {
        return None;
    }
    let left = row.left_out.iter().filter(|l| l.1 == workload);
    let mut without: Vec<(&str, &str, String)> = left
        .map(|(arm, _, why)| (arm.as_str(), "does not run here", why.clone()))
        .collect();
    let killed = |r: &&LongRun| r.workload == workload && r.killed;
    for r in row.runs.iter().filter(killed) {
        without.push((&r.arm, "killed", format!("run {}: {}", r.run, death(r))));
    }
    let under = |arm: &str| {
        let l = &runs_of(row, workload, arm)[0].line;
        MARKS.iter().filter(|(c, _)| grew(l, c).is_some()).count() as f64 * MARK
    };
    let panels: f64 = arms.iter().map(|a| PANEL + GAP + under(a)).sum();
    let h = TOP + panels + without.len() as f64 * (PANEL + GAP) + 24.0;
    let all = || {
        row.runs
            .iter()
            .filter(|r| r.workload == workload && !r.killed)
    };
    let secs = all().map(|r| r.line.ops.len()).max()?.max(1) as f64;
    let share = |arm: &str| {
        let runs = runs_of(row, workload, arm);
        let of = runs.iter().map(|r| Whole::of(&r.line).under_half * 100.0);
        of.fold(0.0f64, f64::max)
    };
    let steady: Vec<String> = (arms.iter())
        .map(|a| format!("{} {:.1}%", pretty(a), share(a)))
        .collect();
    let title = format!("{workload}: each engine's rate, second by second");
    let context = format!(
        "Seconds under half their own median, at most: {}",
        steady.join(", ")
    );
    let mut s = String::new();
    head(&mut s, h, &title, &context, row);
    text(&mut s, LEFT, TOP - 5.0, "start", MUTED, &store_said(row));
    let mut top = TOP + 10.0;
    let mut foot = top;
    for arm in &arms {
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
        marks(&mut s, &runs[0].line, base, secs);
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
        foot = base + under(arm);
        top = foot + GAP;
    }
    time_axis(&mut s, foot + 6.0, secs);
    for (arm, what, why) in &without {
        top += 10.0;
        rule(&mut s, LEFT, top + PANEL, LEFT + PLOT, top + PANEL, RULE);
        rule(&mut s, LEFT, top, LEFT, top + PANEL, RULE);
        text(
            &mut s,
            LEFT + PLOT + 8.0,
            top + 10.0,
            "start",
            style(arm).0,
            pretty(arm),
        );
        text(&mut s, LEFT + PLOT + 8.0, top + 25.0, "start", MUTED, what);
        for (i, line) in wrapped(why, 84).iter().enumerate() {
            let y = top + 14.0 + 14.0 * i as f64;
            text(&mut s, LEFT + 8.0, y, "start", MUTED, line);
        }
        top += PANEL + GAP - 10.0;
    }
    s.push_str("</svg>\n");
    Some(s)
}

/// Text in lines of at most `wide` characters, broken at spaces.
fn wrapped(what: &str, wide: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in what.split(' ') {
        let last = lines.last_mut().expect("a line");
        if last.is_empty() {
            *last = word.into();
        } else if last.len() + 1 + word.len() <= wide {
            last.push(' ');
            last.push_str(word);
        } else {
            lines.push(word.into());
        }
    }
    lines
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
    let first = runs_of(row, moves::MOVES, base)[0];
    // What the panels cannot say: the mark under them, and each held layout
    // that has none, its run killed.
    let mut notes = Vec::new();
    if MARKS[3..]
        .iter()
        .any(|m| !moved(&first.line, m.0).is_empty())
    {
        notes.push("\u{25b2} the default changed its layout".to_string());
    }
    for r in (row.runs.iter()).filter(|r| r.workload == moves::MOVES && r.killed) {
        notes.push(format!("{}, run {}: {}", layout(&r.arm), r.run, death(r)));
    }
    let foot = TOP + 14.0 + held.len() as f64 * (PANEL + GAP) - GAP;
    let h = foot + GAP + 10.0 + 14.0 * notes.len() as f64;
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
    for (name, at) in &first.phases {
        let x = LEFT + *at as f64 / secs * PLOT;
        text(&mut s, x + 2.0, TOP + 4.0, "start", MUTED, name);
        rule(&mut s, x, TOP + 8.0, x, foot, RULE);
    }
    for (i, arm) in held.iter().enumerate() {
        let top = TOP + 14.0 + i as f64 * (PANEL + GAP);
        let bottom = top + PANEL;
        let y = |n: f64| bottom - (n.max(10f64.powf(d0)).log10() - d0) / (d1 - d0) * PANEL;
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
    time_axis(&mut s, foot + 10.0, secs);
    for (i, note) in notes.iter().enumerate() {
        let y = foot + GAP + 6.0 + 14.0 * i as f64;
        text(&mut s, LEFT, y, "start", MUTED, note);
    }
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
            let _ = writeln!(
                s,
                "| {} | {} | {} | {} |",
                r.workload,
                r.arm,
                r.run,
                death(r)
            );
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
    if let Some(most) = row.idle_bytes.iter().max() {
        let _ = writeln!(
            s,
            "\nThe device wrote {most} bytes over ten idle seconds at most."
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::long::tests::{row_of, run_of};

    /// A mark that came in few seconds is a tick each, one that came in more
    /// than can be told apart is a band, and each has its whole count.
    #[test]
    fn a_mark_is_ticks_until_they_run_together() {
        let mut r = run_of("supdb", "mix100s-A", 1, &vec![10; 300]);
        let counts = |step: u64| (0..=300u64).map(|t| t / step * 2).collect::<Vec<_>>();
        r.line.marks.insert("merges".into(), counts(100));
        r.line.marks.insert("flushes".into(), counts(1));
        r.line.marks.insert("to_raw".into(), vec![7; 301]);
        assert_eq!(moved(&r.line, "merges"), [99, 199, 299]);
        let svg = steadiness(&row_of(vec![r]), "mix100s-A").unwrap();
        assert!(svg.contains(">merge, 6<") && svg.contains(">flush, 600<"));
        assert!(
            !svg.contains("to raw"),
            "a count that never moved is no mark"
        );
        assert_eq!(svg.matches("v7 ").count(), 3, "a tick a merge's second");
        assert_eq!(svg.matches("height=\"7\"").count(), 1, "a band of flushes");
    }

    /// An arm that cannot run the workload has a panel that says why.
    #[test]
    fn an_arm_that_cannot_run_has_an_empty_panel_with_why() {
        let mut row = row_of(vec![run_of("supdb", "mix100s-E", 1, &[1, 2])]);
        let out = |w: &str| ("faster".to_string(), w.to_string(), "no scan".to_string());
        row.left_out = vec![out("mix100s-E"), out("mix100s-A")];
        let mut dead = run_of("lmdb", "mix100s-E", 1, &[]);
        (dead.killed, dead.killed_after) = (true, Some(41.7));
        row.runs.push(dead);
        let svg = steadiness(&row, "mix100s-E").unwrap();
        assert_eq!(svg.matches("does not run here").count(), 1);
        assert!(svg.contains(">no scan<") && svg.contains(">FASTER<"));
        assert!(svg.contains(">run 1: killed under its limit after 42 s<"));
        assert!(tables(&row).contains("| lmdb | 1 | killed under its limit after 42 s |"));
        assert_eq!(wrapped("a bb ccc d", 4), ["a bb", "ccc", "d"]);
    }

    /// The figure of the moving store says the best held layout and by how
    /// much, and its table each one's.
    #[test]
    fn the_best_held_layout_is_named() {
        let of = |arm: &str, ops: &[u64]| {
            let mut r = run_of(arm, moves::MOVES, 1, ops);
            r.phases = vec![("reads".into(), 0), ("scans".into(), 1)];
            r
        };
        let mut row = row_of(vec![
            of("supdb", &[1_000, 40]),
            of("supdb-nozpages", &[500, 40]),
            of("supdb-zpages", &[2_000, 80]),
        ]);
        let svg = moving(&row).unwrap();
        assert!(svg.contains("behind the compact form") && svg.contains("50% of the time"));
        assert!(tables(&row).contains("| supdb-nozpages | 1 | 500 | 40 | 1.50x |"));
        assert!(!svg.contains("changed its layout"), "it never did");
        // Its lowest tick stands on the axis, at the panel's foot, under
        // the slowest second.
        let ten = format!(r#"y="{:.1}""#, TOP + 18.0 + PANEL);
        assert!(svg.lines().any(|l| l.contains(&ten) && l.contains(">10<")));
        row.runs.pop();
        let mut dead = of("supdb-zpages", &[]);
        (dead.killed, dead.killed_after) = (true, Some(571.3));
        row.runs.push(dead);
        let turns = [("to_compact".to_string(), vec![0, 1, 1])];
        row.runs[0].line.marks.extend(turns);
        let svg = moving(&row).unwrap();
        assert!(svg.contains("ahead of every layout held"));
        assert!(svg.contains("the compact form, run 1: killed under its limit after 571 s"));
        assert!(svg.contains("\u{25b2} the default changed its layout"));
        row.runs.remove(0);
        assert_eq!(moving(&row), None, "nothing to stand against");
    }
}
