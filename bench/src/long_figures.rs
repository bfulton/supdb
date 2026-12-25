//! The figures and the tables of the long passes (`long`), drawn from a row
//! as `figures` draws the series': the same type, inks and colours, direct
//! labels and no legend.
//!
//! A workload is one figure, a panel an arm, one above the other on one
//! axis of time. A panel's height is the arm's rate over the mean of its
//! run, since what the figure asks is how steady an engine is and not how
//! fast: the mean is said beside it. A run is a line of its own,
//! one over another where there are several, and never an average. Under a
//! panel are each run's marks: the seconds an engine's own count moved in.
//!
//! `moves` is one figure too, a panel for each layout held from the start,
//! the held layout in grey and the default over it on one logarithmic axis.

use crate::engines;
use crate::figures::{dash_attr, esc, pretty, si, style, BLUE, FONT, GREY, INK, MUTED, RULE};
use crate::line::Line;
use crate::long::{death, LongRow, LongRun, Whole};
use crate::moves;
use crate::row::Guarantee;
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
/// The height a second with nothing done is under the least rate.
const NOTHING: f64 = 12.0;
/// The height of the line that names a guarantee.
const NAMED: f64 = 18.0;
const PLOT: f64 = W - LEFT - RIGHT;
/// A panel's top, in means of the arm's own run: a second past it is drawn
/// at it, and the panel says how many are.
const TALL: f64 = 2.0;

/// An engine's counts a mark stands for, with what the figure calls each.
/// supdb's are `Db::seal_waits`, `Db::upkeep_counts` and `Db::zpage_counts`,
/// RocksDB's its `cfstats` and `dbstats`. LMDB starts no work of its own, and
/// FASTER hands its log's pages to the kernel and gives no count of them, so
/// neither has any.
const MARKS: [(&str, &str); 6] = [
    ("flushes", "flush"),
    ("merges", "merge"),
    ("stall_us", "stall"),
    ("to_second_form", "to a second form"),
    ("converted", "converted"),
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

/// The lines of marks a run has under its panel.
fn marked(l: &Line) -> f64 {
    let engine = MARKS.iter().filter(|(c, _)| grew(l, c).is_some()).count();
    (engine + usize::from(l.inserts_ended.is_some())) as f64 * MARK
}

/// The marks of a run under its panel, each said to be `of` it, a line a mark: a tick for each second
/// it came in, or a band from the first to the last where the ticks would
/// run together, and its count beside it.
fn marks(s: &mut String, l: &Line, of: &str, base: f64, secs: f64) {
    let x = |t: usize| LEFT + (t as f64 + 0.5) / secs * PLOT;
    let there = MARKS.iter().filter(|(count, _)| grew(l, count).is_some());
    for (row, (count, name)) in there.enumerate() {
        let (at, n) = (moved(l, count), grew(l, count).unwrap_or(0));
        let y = base + 4.0 + row as f64 * MARK;
        let how = match *count {
            "stall_us" => format!("{of}{name}, {:.1} s in all", n as f64 / 1e6),
            _ => format!("{of}{name}, {n}"),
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
    // The workload's own, last: from there on it writes keys that are there.
    if let Some(at) = l.inserts_ended {
        let y = base + 4.0 + marked(l) - MARK;
        curve(
            s,
            &format!("M{:.1},{y:.1}v7 ", x(at as usize)),
            INK,
            1.0,
            "",
        );
        let how = format!("{of}inserts done at {at:.0} s");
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
    // By what a commit survives, and within it in the order of the figures:
    // the engine first, and by name.
    arms.sort_by_key(|a| (engines::guarantee(a), !a.starts_with("supdb"), *a));
    arms
}

/// What a commit of `arm` survives, in a figure's and a table's words.
fn survives(arm: &str) -> &'static str {
    match engines::guarantee(arm) {
        Some(Guarantee::Durable) => "a commit survives a crash of the machine",
        Some(Guarantee::Buffered) => "a commit survives its process alone",
        Some(Guarantee::Memory) => "a commit survives nothing until a checkpoint",
        None => "an arm of another suite",
    }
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
    let left = row.left_out.iter().filter(|l| l.1 == workload);
    let mut without: Vec<(&str, &str, String)> = left
        .map(|(arm, _, why)| (arm.as_str(), "does not run here", why.clone()))
        .collect();
    let killed = |r: &&LongRun| r.workload == workload && r.killed;
    for r in row.runs.iter().filter(killed) {
        without.push((&r.arm, "killed", format!("run {}: {}", r.run, death(r))));
    }
    if arms.is_empty() && without.is_empty() {
        return None;
    }
    let under = |arm: &str| -> f64 {
        let runs = runs_of(row, workload, arm);
        runs.iter().map(|r| marked(&r.line)).sum()
    };
    // Over the first panel of each guarantee, a line that names it.
    let named = |i: usize| i == 0 || survives(arms[i]) != survives(arms[i - 1]);
    let names = (0..arms.len()).filter(|i| named(*i)).count() as f64 * NAMED;
    let panels = names + arms.iter().map(|a| PANEL + GAP + under(a)).sum::<f64>();
    let h = TOP + panels + without.len() as f64 * (PANEL + GAP) + 24.0;
    let all = || {
        row.runs
            .iter()
            .filter(|r| r.workload == workload && !r.killed)
    };
    let secs = all().map(|r| r.line.ops.len()).max().unwrap_or(1).max(1) as f64;
    let title = format!("{workload}: each engine's rate, second by second");
    let context = match arms.is_empty() {
        true => "No engine finished it here",
        false => {
            "Slow is a second under half its run's mean rate, and idle the longest stretch with \
             nothing done"
        }
    };
    let mut s = String::new();
    head(&mut s, h, &title, context, row);
    text(&mut s, LEFT, TOP - 5.0, "start", MUTED, &store_said(row));
    let mut top = TOP + 10.0;
    let mut foot = top;
    for (i, arm) in arms.iter().enumerate() {
        if named(i) {
            text(&mut s, LEFT, top + 8.0, "start", INK, survives(arm));
            top += NAMED;
        }
        let base = top + PANEL;
        let y = |v: f64| base - v.min(TALL) / TALL * PANEL;
        rule(&mut s, LEFT, base, LEFT + PLOT, base, RULE);
        rule(&mut s, LEFT, top, LEFT, base, RULE);
        for (v, l) in [(0.0, "0"), (1.0, "mean"), (2.0, "twice")] {
            rule(&mut s, LEFT - 5.0, y(v), LEFT, y(v), RULE);
            text(&mut s, LEFT - 9.0, y(v) + 4.0, "end", MUTED, l);
        }
        let (col, _) = style(arm);
        let runs = runs_of(row, workload, arm);
        for r in &runs {
            let mean = Whole::of(&r.line).mean.max(1.0);
            let at = |(t, n): (usize, &u64)| {
                (LEFT + (t as f64 + 0.5) / secs * PLOT, y(*n as f64 / mean))
            };
            let d = path(r.line.ops.iter().enumerate().map(at));
            curve(&mut s, &d, col, 1.2, "");
        }
        // Each run's marks are its own, and say so where there are several.
        let mut at = base;
        for r in &runs {
            let of = match runs.len() {
                1 => String::new(),
                _ => format!("run {}: ", r.run),
            };
            marks(&mut s, &r.line, &of, at, secs);
            at += marked(&r.line);
        }
        let lx = LEFT + PLOT + 8.0;
        text(&mut s, lx, top + 10.0, "start", col, pretty(arm));
        for (j, r) in runs.iter().take(4).enumerate() {
            let w = Whole::of(&r.line);
            let said = format!(
                "{}/s, {:.1}% slow, idle {} s",
                si(w.mean),
                w.under_half * 100.0,
                w.idle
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
        let past = |r: &&LongRun| {
            let most = Whole::of(&r.line).mean * TALL;
            r.line.ops.iter().filter(|n| **n as f64 > most).count()
        };
        let past: usize = runs.iter().map(past).sum();
        if past > 0 {
            let said = format!("{past} s past the top");
            text(&mut s, lx, y + 13.0, "start", MUTED, &said);
        }
        foot = base + under(arm);
        top = foot + GAP;
    }
    if !arms.is_empty() {
        time_axis(&mut s, foot + 6.0, secs);
    }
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

/// What the figure of `moves` says first, and under it: how many of the runs
/// the limit killed the default in, how many it was ahead of every layout in,
/// and the best layout's times over the default's, run by run.
fn stands(standing: &moves::Standing) -> (String, String) {
    let of = |n: usize, all: usize| match all {
        1 if n == 1 => "its run".to_string(),
        all if n == all => format!("all {all} runs"),
        all => format!("{n} of {all} runs"),
    };
    let ahead = match (standing.whole, standing.ahead) {
        (0, _) => "with no run beside a run of every layout held".to_string(),
        (all, n) => format!("ahead of every layout held in {}", of(n, all)),
    };
    let killed = of(standing.killed, standing.runs);
    let title = match standing.killed {
        0 => format!("The default ends {ahead}"),
        n if n == standing.runs => format!("The limit killed the default in {killed}"),
        _ => format!("The limit killed the default in {killed}; it ends {ahead}"),
    };
    let Some(best) = &standing.best else {
        return (title, "The layouts held, as far as they went".into());
    };
    let name = layout(&best.arm);
    let killed = match best.killed {
        0 => String::new(),
        n => format!(", and was killed in {n}"),
    };
    let under = match best.median.is_finite() {
        true if standing.whole == 1 => {
            format!(
                "The best of them, {name}, takes {:.2}x its time",
                best.median
            )
        }
        true => format!(
            "The best of them, {name}, takes {:.2}x its time in the median run, {:.2}x at the \
             least and {:.2}x at the most{killed}",
            best.median, best.least, best.most
        ),
        false => format!(
            "The best of them, {name}, was killed in {} of them",
            best.killed
        ),
    };
    (title, under)
}

/// The figure of `moves`: the default over each layout held from the start,
/// each run a line, with its own phases and its own switches of layout.
/// Without the default where the limit killed it, and none only where it was
/// never run.
pub fn moving(row: &LongRow) -> Option<String> {
    let standing = moves::standing(row)?;
    let (title, under) = stands(&standing);
    let arms = arms_of(row, moves::MOVES);
    let base = moves::ARMS[0];
    let mut panels: Vec<&str> = arms.iter().copied().filter(|a| *a != base).collect();
    if panels.is_empty() {
        // The default alone, where it alone finished.
        panels.extend(arms.iter().copied());
    }
    let defaults = runs_of(row, moves::MOVES, base);
    let behind = moves::against_default(row);
    let turned = |r: &LongRun| MARKS[3..].iter().any(|m| !moved(&r.line, m.0).is_empty());
    // What the panels cannot say: what is drawn, the mark under them, and
    // each run that has no line, killed.
    let mut notes = vec![match defaults.is_empty() {
        true => format!("Operations a second of a held layout, {}", store_said(row)),
        false => format!(
            "Operations a second, the default in blue over a held layout in grey, {}",
            store_said(row)
        ),
    }];
    if defaults.iter().any(|r| turned(r)) {
        let each = if defaults.len() > 1 {
            ", a row a run"
        } else {
            ""
        };
        notes.push(format!("\u{25b2} the default changed its layout{each}"));
    }
    let alone = standing.runs - standing.whole;
    if alone > 0 {
        let runs = if alone == 1 { "run" } else { "runs" };
        notes.push(format!(
            "{alone} {runs} of the default have no run of every layout beside them"
        ));
    }
    for r in (row.runs.iter()).filter(|r| r.workload == moves::MOVES && r.killed) {
        notes.push(format!("{}, run {}: {}", layout(&r.arm), r.run, death(r)));
    }
    // Under a panel, a row of switches for each run of the default; over it,
    // the names of its phases.
    let gap = 30.0 + 9.0 * defaults.len() as f64;
    let all = panels.len() as f64 * (PANEL + gap);
    let foot = TOP + 14.0 + all - gap + 9.0 * defaults.len() as f64;
    let h = foot + GAP + 10.0 + 14.0 * notes.len() as f64;
    let of_moves = (row.runs.iter()).filter(|r| r.workload == moves::MOVES && !r.killed);
    let lines: Vec<&Line> = of_moves.map(|r| &r.line).collect();
    let secs = lines.iter().map(|l| l.ops.len()).max().unwrap_or(1).max(1) as f64;
    let rates = || {
        lines
            .iter()
            .flat_map(|l| &l.ops)
            .copied()
            .filter(|n| *n > 0)
    };
    let top_rate = rates().max().unwrap_or(10).max(10) as f64;
    let low = rates().min().unwrap_or(1) as f64;
    let (d0, d1) = (low.log10().floor(), top_rate.log10().ceil());
    let mut s = String::new();
    head(&mut s, h, &title, &under, row);
    for (i, arm) in panels.iter().enumerate() {
        let top = TOP + 14.0 + i as f64 * (PANEL + gap);
        let bottom = top + PANEL;
        // A second with nothing done is on the axis, under every rate.
        let y = |n: f64| match n > 0.0 {
            true => bottom - NOTHING - (n.log10() - d0) / (d1 - d0) * (PANEL - NOTHING),
            false => bottom,
        };
        let x = |at: f64| LEFT + at / secs * PLOT;
        let held = runs_of(row, moves::MOVES, arm);
        // The phases are each run's own: an arm behind in its writes begins
        // the ones after them later.
        for (j, r) in held.iter().enumerate() {
            for p in &r.line.phases {
                if j == 0 {
                    text(&mut s, x(p.at) + 2.0, top - 3.0, "start", MUTED, &p.name);
                }
                rule(&mut s, x(p.at), top, x(p.at), bottom, RULE);
            }
        }
        rule(&mut s, LEFT, bottom, LEFT + PLOT, bottom, RULE);
        rule(&mut s, LEFT, top, LEFT, bottom, RULE);
        text(&mut s, LEFT - 9.0, bottom + 4.0, "end", MUTED, "0");
        let mut e = d0;
        while e <= d1 {
            let v = 10f64.powf(e);
            rule(&mut s, LEFT - 5.0, y(v), LEFT, y(v), RULE);
            text(&mut s, LEFT - 9.0, y(v) + 4.0, "end", MUTED, &si(v));
            e += 1.0;
        }
        let mut draw = |runs: &[&LongRun], col: &str, width: f64| {
            for r in runs {
                let at = |(t, n): (usize, &u64)| (x(t as f64 + 0.5), y(*n as f64));
                let d = path(r.line.ops.iter().enumerate().map(at));
                curve(&mut s, &d, col, width, "");
            }
        };
        if *arm != base {
            draw(&held, GREY, 1.6);
        }
        draw(&defaults, BLUE, 1.2);
        for (j, r) in defaults.iter().enumerate() {
            let y = bottom + 2.0 + 9.0 * j as f64;
            // Where the default's own phases began, a stroke into the panel.
            for p in &r.line.phases {
                rule(&mut s, x(p.at), top, x(p.at), top + 5.0, BLUE);
            }
            for (count, _) in &MARKS[3..] {
                for t in moved(&r.line, count) {
                    let x = x(t as f64 + 0.5);
                    let _ = writeln!(s, r#"<path d="M{x:.1},{y:.1}l-4,7h8z" fill="{BLUE}"/>"#);
                }
            }
        }
        let lx = LEFT + PLOT + 8.0;
        text(&mut s, lx, top + 10.0, "start", GREY, layout(arm));
        let of = behind.iter().filter(|((a, _), _)| a == arm);
        for (j, ((_, run), f)) in of.take(4).enumerate() {
            let said = match defaults.len() {
                1 => format!("{f:.2}x the default's time"),
                _ => format!("run {run}: {f:.2}x its time"),
            };
            let y = top + 25.0 + 13.0 * j as f64;
            text(&mut s, lx, y, "start", MUTED, &said);
        }
    }
    if !panels.is_empty() {
        time_axis(&mut s, foot + 4.0, secs);
    }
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
        "supdb" => "the default",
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
        "\n| workload | a commit survives | arm | run | mean a second | median second | worst | under half the mean | \
         longest idle s | slowest timed call ms | device GB | owed GB | settled s | flushes | merges | stalled s | layout switches | partitions moved | \
         inserts done s | counts read s |\n\
         |---|---|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|"
    );
    let mut runs: Vec<&LongRun> = row.runs.iter().collect();
    let first = |w: &str| row.runs.iter().position(|r| r.workload == w);
    runs.sort_by_key(|r| (first(&r.workload), engines::guarantee(&r.arm)));
    for r in runs {
        let until = survives(&r.arm).trim_start_matches("a commit survives ");
        if r.killed {
            let _ = writeln!(
                s,
                "| {} | {until} | {} | {} | {} |",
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
        // The store's own turns, and the partitions that changed form, which
        // one turn of the store makes many of.
        let turns = [MARKS[3].0, MARKS[5].0].map(grew);
        let switched = turns[0].map(|a| a + turns[1].unwrap_or(0));
        let _ = writeln!(
            s,
            "| {} | {until} | {} | {} | {:.0} | {} | {} | {:.1}% | {} | {:.1} | {} | {} | {:.1} | {} | {} | \
             {} | {} | {} | {} | {:.1} |",
            r.workload,
            r.arm,
            r.run,
            w.mean,
            w.median,
            w.worst,
            w.under_half * 100.0,
            w.idle,
            slowest / 1e3,
            gb(wrote.map(|(b, a)| b.saturating_sub(a))),
            gb(end.owed()),
            end.settle_secs,
            n(grew("flushes")),
            n(grew("merges")),
            grew("stall_us").map_or("-".into(), |u| format!("{:.1}", u as f64 / 1e6)),
            n(switched),
            n(grew(MARKS[4].0)),
            (r.line.inserts_ended).map_or("-".into(), |at| format!("{at:.0}")),
            r.line.sampling_secs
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
        let names: Vec<&str> = (first.line.phases.iter())
            .map(|p| p.name.as_str())
            .collect();
        let _ = writeln!(
            s,
            "\n| arm | run | {} | late s | time for the default's work |\n\
             |---|--:|{}--:|--:|",
            names.join(" | "),
            "--:|".repeat(names.len())
        );
        let behind = moves::against_default(row);
        for r in &moving {
            let rates: Vec<String> = moves::rates(r).iter().map(|(_, n)| si(n.round())).collect();
            let f = behind.get(&(r.arm.clone(), r.run));
            let _ = writeln!(
                s,
                "| {} | {} | {} | {:.1} | {} |",
                r.arm,
                r.run,
                rates.join(" | "),
                moves::late(r, row.secs),
                f.map_or("-".into(), |f| format!("{f:.2}x"))
            );
        }
        let back = |r: &&&LongRun| r.line.refaulted_bytes().is_some();
        for (i, r) in moving.iter().filter(back).enumerate() {
            if i == 0 {
                let _ = writeln!(
                    s,
                    "\nWhat each phase read back in after the limit had taken it, in megabytes:\n\n\
                     | arm | run | {} |\n|---|--:|{}",
                    names.join(" | "),
                    "--:|".repeat(names.len())
                );
            }
            let back = r.line.refaulted_bytes().unwrap_or_default();
            let back: Vec<String> = back
                .iter()
                .map(|b| format!("{:.1}", *b as f64 / 1e6))
                .collect();
            let _ = writeln!(s, "| {} | {} | {} |", r.arm, r.run, back.join(" | "));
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
    // And a workload no arm of the row could run, whose figure says why.
    let none = row.left_out.iter().map(|l| &l.1);
    for workload in row.runs.iter().map(|r| &r.workload).chain(none) {
        if !names.contains(&workload.as_str()) {
            names.push(workload);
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
    use crate::bound::page_size;
    use crate::line::Taken;
    use crate::long::tests::{phased, row_of, run_of};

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

    /// The second a mix's inserts ended in is a tick under its panel and a
    /// cell of the table, and a run that says nothing of it has neither.
    #[test]
    fn the_end_of_the_inserts_is_a_mark() {
        let with = |at: Option<f64>| {
            let mut r = run_of("supdb", "mix100s-E", 1, &[10; 100]);
            r.line.inserts_ended = at;
            let merges = (0..=100u64).map(|t| t / 50).collect();
            r.line.marks.insert("merges".into(), merges);
            r
        };
        let svg = steadiness(&row_of(vec![with(Some(33.4))]), "mix100s-E").unwrap();
        assert!(svg.contains(">inserts done at 33 s<"), "{svg}");
        // Under the engine's own line of marks.
        let foot = TOP + 10.0 + NAMED + PANEL + 4.0 + MARK;
        let tick = format!("M{:.1},{foot:.1}v7 ", LEFT + 33.5 / 100.0 * PLOT);
        assert_eq!(svg.matches(&tick).count(), 1, "{svg}");
        let without = steadiness(&row_of(vec![with(None)]), "mix100s-E").unwrap();
        assert!(!without.contains("inserts done"));
        let row = row_of(vec![with(Some(33.4)), with(None)]);
        let said = tables(&row);
        let cells: Vec<&str> = said
            .lines()
            .filter(|l| l.starts_with("| mix100s-E |"))
            .map(|l| l.rsplit(" | ").nth(1).unwrap())
            .collect();
        assert_eq!(cells, ["33", "-"], "{said}");
        // A run that says nothing of it is as one written without the field.
        let text = serde_json::to_string(&row).unwrap();
        assert_eq!(text.matches("inserts_ended").count(), 1);
        let back: LongRow = serde_json::from_str(&text).unwrap();
        assert_eq!(back.runs[1].line, row.runs[1].line);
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

    /// The points of every line in `col`, in the order drawn.
    fn lines(svg: &str, col: &str) -> Vec<Vec<(f64, f64)>> {
        let of = format!(r#"fill="none" stroke="{col}""#);
        let point = |p: &str| {
            let (x, y) = p[1..].split_once(',').expect("a point");
            (x.parse().unwrap(), y.parse().unwrap())
        };
        (svg.lines())
            .filter(|l| l.starts_with("<path d=\"M") && l.contains(&of))
            .map(|l| l["<path d=\"".len()..].split('"').next().unwrap())
            .map(|d| d.split_whitespace().map(point).collect())
            .collect()
    }

    /// A panel is in means of its run: a second at the mean is half way up it,
    /// one with nothing done at its foot, and one past its top is counted; an
    /// engine's stalls are said by all of its time; and each run's marks are
    /// under a name of its own.
    #[test]
    fn a_panel_is_a_run_beside_its_own_mean() {
        let mut one = run_of("supdb", "mix100s-A", 1, &[100, 0, 0, 0, 1_000, 100]);
        // Twelve hundred in six seconds: two hundred a second.
        one.line.secs = 6.0;
        one.line
            .marks
            .insert("merges".into(), vec![0, 0, 0, 1, 1, 1, 1]);
        let svg = steadiness(&row_of(vec![one.clone()]), "mix100s-A").unwrap();
        let got = &lines(&svg, style("supdb").0)[0];
        let foot = TOP + 10.0 + NAMED + PANEL;
        let want = [0.25, 0.0, 0.0, 0.0, 1.0, 0.25].map(|v| foot - v * PANEL);
        let ys: Vec<f64> = got.iter().map(|p| p.1).collect();
        assert_eq!(ys, want);
        assert!(svg.contains(">1 s past the top<"));
        assert!(svg.contains(">200/s, 50.0% slow, idle 3 s<"), "{svg}");
        assert!(svg.contains(">merge, 1<"));
        let mut two = one.clone();
        two.run = 2;
        two.line
            .marks
            .insert("merges".into(), vec![0, 4, 4, 4, 4, 4, 4]);
        two.line
            .marks
            .insert("flushes".into(), vec![0, 9, 9, 9, 9, 9, 9]);
        let svg = steadiness(&row_of(vec![one, two]), "mix100s-A").unwrap();
        for said in [
            ">run 1: merge, 1<",
            ">run 2: merge, 4<",
            ">run 2: flush, 9<",
        ] {
            assert!(svg.contains(said), "{svg}");
        }
        assert!(!svg.contains("run 1: flush"));
    }

    /// Where the limit killed every engine the figure is of that.
    #[test]
    fn a_workload_nothing_finished_has_a_figure() {
        let mut dead = run_of("supdb", "mix100s-A", 1, &[]);
        dead.killed = true;
        let svg = steadiness(&row_of(vec![dead]), "mix100s-A").unwrap();
        assert!(svg.contains("No engine finished it here"));
        assert!(svg.contains(">run 1: killed under its limit in its load<"));
        assert_eq!(steadiness(&row_of(Vec::new()), "mix100s-A"), None);
    }

    fn moves_of(arm: &str, run: u32, ops: &[u64], scans: f64) -> LongRun {
        let r = run_of(arm, moves::MOVES, run, ops);
        phased(r, &[("reads", 0.0), ("scans", scans)])
    }

    fn killed(arm: &str, run: u32) -> LongRun {
        let mut r = run_of(arm, moves::MOVES, run, &[]);
        (r.killed, r.killed_after) = (true, Some(571.3));
        r
    }

    /// The title says in how many runs the default is ahead of every layout,
    /// and the line under it the best layout's times, run by run and never a
    /// mean of them.
    #[test]
    fn the_runs_the_default_is_ahead_in_are_counted() {
        let base = |run| moves_of("supdb", run, &[1_000, 40], 1.0);
        let row = |held: &[LongRun]| {
            let runs = held.iter().flat_map(|h| [base(h.run), h.clone()]);
            row_of(runs.collect())
        };
        let zpages = |run, ops: &[u64]| moves_of("supdb-zpages", run, ops, 1.0);
        let svg = moving(&row(&[
            zpages(1, &[2_000, 80]),
            zpages(2, &[250, 8]),
            zpages(3, &[2_000, 80]),
        ]))
        .unwrap();
        assert!(svg.contains(">The default ends ahead of every layout held in 1 of 3 runs<"));
        assert!(svg.contains(
            ">The best of them, the compact form, takes 0.50x its time in the median run, 0.50x \
             at the least and 4.47x at the most<"
        ));
        assert!(svg.contains(">run 2: 4.47x its time<"), "{svg}");
        let svg = moving(&row(&[zpages(1, &[500, 20]), zpages(2, &[250, 10])])).unwrap();
        assert!(svg.contains(">The default ends ahead of every layout held in all 2 runs<"));
        assert!(svg.contains("takes 3.00x its time in the median run, 2.00x at the least"));
        let svg = moving(&row(&[zpages(1, &[2_000, 80])])).unwrap();
        assert!(svg.contains(">The default ends ahead of every layout held in 0 of 1 runs<"));
        assert!(
            svg.contains(">0.50x the default&#39;s time<")
                || svg.contains(">0.50x the default's time<")
        );
        assert!(svg.contains(">The best of them, the compact form, takes 0.50x its time<"));
        // Runs with no layout beside them are not said to be won.
        let mut more = row(&[zpages(1, &[500, 20])]);
        more.runs.extend([base(2), base(3)]);
        let svg = moving(&more).unwrap();
        assert!(svg.contains(">The default ends ahead of every layout held in its run<"));
        assert!(svg.contains(">2 runs of the default have no run of every layout beside them<"));
        // A layout the limit killed is one the default ended ahead of.
        let svg = moving(&row(&[killed("supdb-zpages", 1)])).unwrap();
        assert!(svg.contains(">The default ends ahead of every layout held in its run<"));
        assert!(svg.contains("the compact form, was killed in 1 of them"));
        assert_eq!(lines(&svg, BLUE).len(), 1, "the default alone");
    }

    /// A default the limit killed is the first thing the title says, and its
    /// layouts are drawn without it.
    #[test]
    fn a_killed_default_is_said_first() {
        let held = |run| moves_of("supdb-zpages", run, &[2_000, 80], 1.0);
        let mut row = row_of(vec![killed("supdb", 1), held(1)]);
        let svg = moving(&row).unwrap();
        assert!(svg.contains(">The limit killed the default in its run<"));
        assert!(svg.contains(">the default, run 1: killed under its limit after 571 s<"));
        assert_eq!((lines(&svg, GREY).len(), lines(&svg, BLUE).len()), (1, 0));
        row.runs
            .extend([moves_of("supdb", 2, &[1_000, 40], 1.0), held(2)]);
        let svg = moving(&row).unwrap();
        assert!(svg.contains(
            ">The limit killed the default in 1 of 2 runs; it ends ahead of every layout held in \
             0 of 2 runs<"
        ));
        assert_eq!((lines(&svg, GREY).len(), lines(&svg, BLUE).len()), (2, 1));
        row.runs.retain(|r| r.killed);
        assert!(moving(&row)
            .unwrap()
            .contains("The limit killed the default"));
        row.runs.clear();
        assert_eq!(moving(&row), None, "the default was never run");
    }

    /// Each run is drawn under its own phases and with its own switches, a
    /// row of them a run; a second with nothing done is on the axis, and the
    /// least rate over it.
    #[test]
    fn a_late_layout_is_drawn_under_its_own_phases() {
        let turned = |run, ops: &[u64], at: usize| {
            let mut r = moves_of("supdb", run, ops, 2.0);
            let count = (0..=ops.len()).map(|t| u64::from(t > at)).collect();
            r.line.marks.insert("converted".into(), count);
            r
        };
        let row = row_of(vec![
            turned(1, &[1_000, 1_000, 100, 10], 1),
            turned(2, &[1_000, 1_000, 100, 10], 3),
            moves_of("supdb-zpages", 1, &[1_000, 0, 1_000, 100], 2.5),
        ]);
        let svg = moving(&row).unwrap();
        let x = |at: f64| LEFT + at / 4.0 * PLOT;
        let (top, foot) = (TOP + 14.0, TOP + 14.0 + PANEL);
        let ruled = |at: f64, to: f64, col: &str| {
            let of = format!(
                r#"<line x1="{0:.1}" y1="{top:.1}" x2="{0:.1}" y2="{to:.1}" stroke="{col}""#,
                x(at)
            );
            svg.matches(&of).count()
        };
        assert_eq!((ruled(2.5, foot, RULE), ruled(2.0, foot, RULE)), (1, 0));
        assert_eq!(ruled(2.0, top + 5.0, BLUE), 2, "one of each run's");
        let name = format!(r#"<text x="{:.1}" y="{:.1}""#, x(2.5) + 2.0, top - 3.0);
        assert!(svg
            .lines()
            .any(|l| l.starts_with(&name) && l.contains(">scans<")));
        for (at, y) in [(1.5, foot + 2.0), (3.5, foot + 11.0)] {
            let mark = format!(r#"<path d="M{:.1},{y:.1}l-4,7h8z""#, x(at));
            assert_eq!(svg.matches(&mark).count(), 1, "{svg}");
        }
        assert!(svg.contains("changed its layout, a row a run<"));
        // From ten to a thousand, over the axis.
        let grey = &lines(&svg, GREY)[0];
        let ys: Vec<f64> = grey.iter().map(|p| p.1).collect();
        assert_eq!(
            ys,
            [top, foot, top, foot - NOTHING - (PANEL - NOTHING) / 2.0]
        );
        assert_eq!(lines(&svg, BLUE)[0][3].1, foot - NOTHING);
        assert_eq!(grey[0].0, (x(0.5) * 10.0).round() / 10.0);
    }

    /// The table has each phase's rate, what a run was late by and its time
    /// beside the default's.
    #[test]
    fn the_table_of_the_moving_store_is_by_the_phase() {
        let mut late = moves_of("supdb-nozpages", 1, &[500, 40], 1.0);
        late.line.secs = 2.25;
        late.line.phases[1].at = 1.25;
        // Every kind of switch is in the count of them.
        for ((kind, _), n) in MARKS[3..].iter().zip([1, 5, 2]) {
            late.line.marks.insert(kind.to_string(), vec![0, n]);
        }
        let mut row = row_of(vec![moves_of("supdb", 1, &[1_000, 40], 1.0), late]);
        row.secs = 1.0;
        let said = tables(&row);
        assert!(!said.contains("read back in"), "with no limit: {said}");
        // Under a limit, what each phase read back.
        let mut limited = row.clone();
        let l = &mut limited.runs[1].line;
        let read = |pages| {
            Some(Taken {
                refaults: pages,
                ..Taken::default()
            })
        };
        l.phases[0].memory = read(0);
        l.phases[1].memory = read(5_000_000 / page_size());
        l.memory = read(45_000_000 / page_size());
        let table = tables(&limited);
        assert!(table.contains("read back in"), "{table}");
        let line = table.lines().last().unwrap();
        assert!(line.starts_with("| supdb-nozpages | 1 | "), "{line}");
        assert_eq!(line.matches('|').count(), 5, "{line}");
        assert!(line.ends_with(" 40.0 |"), "{line}");
        let of = |l: &&str| l.starts_with("| moves |") && l.contains("| supdb-nozpages |");
        let switched = said
            .lines()
            .find(of)
            .map(|l| l.split('|').rev().skip(3).take(2).map(str::trim).collect());
        assert_eq!(switched, Some(vec!["5", "3"]), "{said}");
        assert!(said.contains("| supdb | 1 | 1k | 40 | 0.0 | - |"), "{said}");
        assert!(
            said.contains("| supdb-nozpages | 1 | 400 | 40 | 0.2 | 1.58x |"),
            "{said}"
        );
    }

    /// Arms of one promise stand together, under a line that names it, in the
    /// figure and in the table.
    #[test]
    fn the_arms_stand_by_what_a_commit_survives() {
        let of = |arm| run_of(arm, "mix100s-A", 1, &[5, 5]);
        let arms = ["faster", "supdb-heldnoframes", "lmdb", "supdb"];
        let row = row_of(arms.map(of).to_vec());
        let svg = steadiness(&row, "mix100s-A").unwrap();
        let at = |what: &str| svg.find(what).unwrap_or_else(|| panic!("{what}: {svg}"));
        let crash = at(">a commit survives a crash of the machine<");
        let none = at(">a commit survives nothing until a checkpoint<");
        assert_eq!(svg.matches(">a commit survives ").count(), 2);
        assert!(crash < at(">LMDB<") && at(">LMDB<") < none && none < at(">FASTER<"));
        let said = tables(&row);
        let table = |what: &str| said.find(what).unwrap_or_else(|| panic!("{what}: {said}"));
        let lmdb = table("| mix100s-A | a crash of the machine | lmdb |");
        assert!(lmdb < table("| mix100s-A | nothing until a checkpoint | faster |"));
    }

    /// Every workload of a row is a file, of the shape its kind has.
    #[test]
    fn every_workload_is_a_file() {
        let dir = std::env::temp_dir().join(format!("supdb-long-files-{}", std::process::id()));
        let mut row = row_of(vec![
            run_of("supdb", "mix100s-A", 1, &[1]),
            moves_of("supdb", 1, &[1, 1], 1.0),
        ]);
        row.machine.mem_limit_bytes = Some(1 << 28);
        let none = ("faster", "mix100s-E", "no scan");
        row.left_out = vec![(none.0.into(), none.1.into(), none.2.into())];
        let made = render(&row, &dir).unwrap();
        let names = made
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap());
        assert!(names.eq([
            "long-mix100s-A-limited.svg",
            "long-moves-limited.svg",
            "long-mix100s-E-limited.svg"
        ]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
