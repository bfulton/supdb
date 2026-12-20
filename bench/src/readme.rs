//! The README's results held to the rows they are read from (`bench
//! readme`).
//!
//! The README names its rows in a comment, `<!-- rows: PATH ... -->`, each
//! path from the README's own directory. Its results are what `cells` counts
//! of those rows: the table's cells by comparator and verdict, the cells
//! lost of all of them, and the bytes each engine's files take per byte
//! stored after the load, at each row's top rung. It names the row that
//! holds the first version beside today's engine the same way,
//! `<!-- first-version: PATH -->`, and its sentence of the two engines'
//! shares is what `cells::shares` counts of that row, over the rungs the row
//! ran. A figure that differs from the count fails, and the failure names
//! the figure.

use crate::cells::{self, Cell, Verdict, OWN};
use crate::row::Row;
use crate::stats::Samples;
use std::collections::BTreeMap;
use std::path::Path;

/// The verdicts in the order a table's columns may name them: every one a
/// cell can be read to, and not an unpaired cell's, which is no verdict
/// (`counts`).
const VERDICTS: [Verdict; 5] = [
    Verdict::Won,
    Verdict::MixedWin,
    Verdict::Level,
    Verdict::MixedLoss,
    Verdict::Lost,
];

/// The name the README gives a comparator arm's engine.
fn engine_of(comparator: &str) -> Option<&'static str> {
    if comparator.starts_with("lmdb") {
        Some("LMDB")
    } else if comparator.starts_with("rocksdb") {
        Some("RocksDB")
    } else if comparator == "faster" {
        Some("FASTER")
    } else {
        None
    }
}

/// The quantity the bytes sentence reads, of the load.
const BYTES: (&str, &str) = ("load", "bytes_on_disk_per_byte");

/// The paths a `<!-- KEY: ... -->` comment of the README names, as written.
fn named(text: &str, key: &str) -> Option<Vec<String>> {
    let open = format!("<!-- {key}:");
    let at = text.find(&open)?;
    let rest = &text[at + open.len()..];
    let end = rest.find("-->")?;
    Some(rest[..end].split_whitespace().map(str::to_string).collect())
}

/// The rows the README names, as written.
fn named_rows(text: &str) -> Option<Vec<String>> {
    named(text, "rows")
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

/// The sentence the README gives the first version's share of today's
/// cells and today's engine's, as the row it names counts them
/// (`cells::shares`): mixed wins are no wins, as in the table.
fn first_sentence(row: &Row) -> Result<String, String> {
    let (cells, _) = cells::of_row(&row.class(), row, &[]);
    let sh = cells::shares(&cells).ok_or("the row holds no arm of the first version")?;
    let sizes = || row.measurements.iter().filter_map(|m| m.size);
    let (lo, hi) = (
        sizes().min().ok_or("the row holds no rung")?,
        sizes().max().ok_or("the row holds no rung")?,
    );
    Ok(format!(
        "On today's suite at {} to {} keys, the first version wins {}% of cells, and today's engine wins {}%.",
        keys(lo),
        keys(hi),
        sh.percent(sh.first),
        sh.percent(sh.today)
    ))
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

/// Counts by engine and verdict, of the cells that have one: an unpaired
/// cell, whose arms' samples make no round, is neither won nor lost and is
/// in no count the README gives.
pub fn counts(cells: &[Cell]) -> BTreeMap<&'static str, BTreeMap<Verdict, usize>> {
    let mut by: BTreeMap<&'static str, BTreeMap<Verdict, usize>> = BTreeMap::new();
    for c in cells {
        if c.standing.verdict == Verdict::Unpaired {
            continue;
        }
        if let Some(e) = engine_of(&c.comparator) {
            *by.entry(e)
                .or_default()
                .entry(c.standing.verdict)
                .or_default() += 1;
        }
    }
    by
}

/// The most an engine's files take per byte stored after the load, over
/// the rows, each read at its own top rung: the median of the arms' reps,
/// the greatest arm's. The engine is supdb's arms (`OWN`) or a comparator's
/// family, compressed arms (`-lz4`) left out, since the sentence names them
/// apart.
pub fn bytes_per_byte(rows: &[Row], engine: &str) -> Option<f64> {
    let mut most: Option<f64> = None;
    for r in rows {
        let ours = |arm: &str| -> bool {
            if engine == "supdb" {
                OWN.contains(&arm)
            } else {
                engine_of(arm) == Some(engine_name(engine)) && !arm.ends_with("-lz4")
            }
        };
        let of: Vec<_> = r
            .measurements
            .iter()
            .filter(|m| (m.workload.as_str(), m.quantity.as_str()) == BYTES && ours(&m.arm))
            .collect();
        let Some(top) = of.iter().filter_map(|m| m.size).max() else {
            continue;
        };
        for m in of.iter().filter(|m| m.size == Some(top)) {
            let v = Samples::new(m.samples.clone()).median();
            most = Some(most.map_or(v, |a| a.max(v)));
        }
    }
    most
}

fn engine_name(engine: &str) -> &str {
    match engine {
        "lmdb" => "LMDB",
        "rocksdb" => "RocksDB",
        other => other,
    }
}

/// A figure as the README writes it: one decimal.
fn one(x: f64) -> String {
    format!("{x:.1}")
}

/// A count as the README writes it: thousands set off by commas.
fn count(n: usize) -> String {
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

/// The table under the header that begins `| Competitor |`: its columns'
/// verdicts, and each row's engine with its numbers as written.
/// A table's columns, by verdict, and its rows: an engine and its numbers.
type Table = (Vec<Verdict>, Vec<(String, Vec<String>)>);

fn table(text: &str) -> Result<Table, String> {
    let mut lines = text
        .lines()
        .skip_while(|l| !l.starts_with("| Competitor |"));
    let head = lines.next().ok_or("no table headed `| Competitor |`")?;
    let cols: Vec<&str> = head.trim_matches('|').split('|').map(str::trim).collect();
    let mut verdicts = Vec::new();
    for c in &cols[1..] {
        let v = VERDICTS
            .iter()
            .find(|v| v.word().eq_ignore_ascii_case(c))
            .ok_or(format!("the column `{c}` names no verdict"))?;
        verdicts.push(*v);
    }
    let mut body = Vec::new();
    for l in lines.skip(1) {
        if !l.starts_with('|') {
            break;
        }
        let cells: Vec<String> = l
            .trim_matches('|')
            .split('|')
            .map(|s| s.trim().to_string())
            .collect();
        // `[RocksDB](https://...)` or a bare name.
        let name = cells[0]
            .strip_prefix('[')
            .and_then(|s| s.split(']').next())
            .unwrap_or(&cells[0])
            .to_string();
        body.push((name, cells[1..].to_vec()));
    }
    Ok((verdicts, body))
}

/// The number written between `before` and `after`.
fn written<'a>(text: &'a str, before: &str, after: &str) -> Option<&'a str> {
    let at = text.find(before)? + before.len();
    let len = text[at..].find(after)?;
    Some(&text[at..at + len])
}

/// The figures the README writes that its rows do not give, each named;
/// empty where every one agrees. `dir` is the README's directory, from
/// which its rows' paths are read.
pub fn check(text: &str, dir: &Path) -> Result<Vec<String>, String> {
    let paths = named_rows(text).ok_or("no `<!-- rows: ... -->` comment names the rows")?;
    if paths.is_empty() {
        return Err("the rows comment names no row".into());
    }
    let mut rows = Vec::new();
    for p in &paths {
        rows.push(Row::read(&dir.join(p)).map_err(|e| format!("{p}: {e}"))?);
    }
    let cells = cells_of(&rows);
    let by = counts(&cells);
    let mut wrong = Vec::new();

    let (verdicts, body) = table(text)?;
    for (engine, vs) in &by {
        if !body.iter().any(|(n, _)| n == engine) {
            wrong.push(format!(
                "the rows hold cells against {engine} and the table has no row for it"
            ));
        }
        for (v, n) in vs {
            if *n > 0 && !verdicts.contains(v) {
                wrong.push(format!(
                    "{n} cells against {engine} are {} and no column says so",
                    v.word()
                ));
            }
        }
    }
    for (name, nums) in &body {
        let have = by.get(name.as_str());
        for (i, v) in verdicts.iter().enumerate() {
            let n = have.and_then(|h| h.get(v)).copied().unwrap_or(0);
            match nums.get(i) {
                Some(w) if *w == count(n) => {}
                w => wrong.push(format!(
                    "{name}, {}: the table says {}, the rows {n}",
                    v.word(),
                    w.map_or("nothing", |s| s.as_str())
                )),
            }
        }
    }

    let lost: usize = by.values().filter_map(|v| v.get(&Verdict::Lost)).sum();
    let total: usize = by.values().flat_map(|v| v.values()).sum();
    match written(text, "Supdb currently loses ", " cells") {
        Some(s) if s == format!("{} of {}", count(lost), count(total)) => {}
        s => wrong.push(format!(
            "the cells lost: the README says {}, the rows {} of {}",
            s.unwrap_or("nothing"),
            count(lost),
            count(total)
        )),
    }

    let figure = |engine: &str| bytes_per_byte(&rows, engine).map(one);
    match (
        written(text, "can be up to ", "x the size"),
        figure("supdb"),
    ) {
        (Some(w), Some(n)) if w == n => {}
        (w, n) => wrong.push(format!(
            "supdb's bytes per byte stored: the README says {}, the rows {}",
            w.unwrap_or("nothing"),
            n.as_deref().unwrap_or("nothing")
        )),
    }
    for (engine, before) in [
        ("lmdb", "while LMDB's are up to "),
        ("rocksdb", "and RocksDB's up to "),
    ] {
        match (written(text, before, "x"), figure(engine)) {
            (Some(w), Some(n)) if w == n => {}
            (w, n) => wrong.push(format!(
                "{}'s bytes per byte stored: the README says {}, the rows {}",
                engine_name(engine),
                w.unwrap_or("nothing"),
                n.as_deref().unwrap_or("nothing")
            )),
        }
    }
    match named(text, "first-version").as_deref() {
        Some([p]) => {
            let row = Row::read(&dir.join(p)).map_err(|e| format!("{p}: {e}"))?;
            let said = first_sentence(&row).map_err(|e| format!("{p}: {e}"))?;
            if !text.contains(&said) {
                wrong.push(format!(
                    "the first version's share: the README does not say \"{said}\""
                ));
            }
        }
        _ => {
            return Err("no `<!-- first-version: PATH -->` comment names one row".into());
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

    /// Two banked rows of the series, whole rosters of two engines, so
    /// the count is of real cells and runs past a thousand.
    const ROWS: [&str; 2] = [
        "runs/full/20261201T200633Z-5488cd3.json",
        "runs/full/20261031T175703Z-b1bd544.json",
    ];

    /// The banked row of the first version beside today's engine.
    const FIRST: &str = "runs/first-version/quick/20261219T145815Z-f0e2f38.json";

    fn rows() -> Vec<Row> {
        ROWS.iter()
            .map(|p| Row::read(&here().join(p)).unwrap())
            .collect()
    }

    fn readme_for() -> String {
        let rows = rows();
        let by = counts(&cells_of(&rows));
        let mut s = String::from("# Supdb\n\n## Results\n\n| Competitor | Won | Mixed win | Level | Mixed loss | Lost |\n|---|---|---|---|---|---|\n");
        let mut lost = 0;
        let mut total = 0;
        for (engine, vs) in &by {
            let n = |v| vs.get(&v).copied().unwrap_or(0);
            assert_eq!(
                n(Verdict::Unpaired),
                0,
                "the fixture's row has no unpaired cell"
            );
            s.push_str(&format!(
                "| [{engine}](https://example.org) | {} | {} | {} | {} | {} |\n",
                count(n(Verdict::Won)),
                count(n(Verdict::MixedWin)),
                count(n(Verdict::Level)),
                count(n(Verdict::MixedLoss)),
                count(n(Verdict::Lost))
            ));
            lost += n(Verdict::Lost);
            total += vs.values().sum::<usize>();
        }
        let b = |e| one(bytes_per_byte(&rows, e).unwrap());
        s.push_str(&format!(
            "\nSupdb currently loses {} of {} cells.\n\nSupdb files can be up to {}x the size of input data, while LMDB's are up to {}x and RocksDB's up to {}x, or less with compression.\n\n<!-- rows: {} -->\n",
            count(lost),
            count(total),
            b("supdb"),
            b("lmdb"),
            b("rocksdb"),
            ROWS.join(" ")
        ));
        let first = Row::read(&here().join(FIRST)).unwrap();
        s.push_str(&format!(
            "\n{}\n\n<!-- first-version: {FIRST} -->\n",
            first_sentence(&first).unwrap()
        ));
        // The fixture's premise: a count past a thousand, so a count written
        // without its comma is one the check sees.
        assert!(total >= 1000, "{total}");
        s
    }

    fn here() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn a_readme_written_from_its_rows_passes() {
        let text = readme_for();
        let rows = rows();
        // The fixture's premise: the three engines' figures differ, so a
        // figure read off the wrong engine fails.
        let figs: Vec<String> = ["supdb", "lmdb", "rocksdb"]
            .iter()
            .map(|e| one(bytes_per_byte(&rows, e).unwrap()))
            .collect();
        assert!(
            figs[0] != figs[1] && figs[1] != figs[2] && figs[0] != figs[2],
            "{figs:?}"
        );
        assert_eq!(check(&text, here()).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn every_figure_moved_is_named() {
        let text = readme_for();
        // The table, by the damage `--red` makes.
        let t = damaged(&text).unwrap();
        let w = check(&t, here()).unwrap();
        assert!(
            w.len() == 1 && w[0].contains(", won: the table says"),
            "{w:?}"
        );
        // The cells lost, and the cells of all.
        let lost = written(&text, "Supdb currently loses ", " cells")
            .unwrap()
            .to_string();
        let (l, all) = lost.split_once(" of ").unwrap();
        let num = |s: &str| s.replace(',', "").parse::<usize>().unwrap();
        for bad in [
            format!("{} of {all}", count(num(l) + 1)),
            format!("{l} of {}", count(num(all) + 1)),
            // The same count without its commas is not as the README writes it.
            format!("{} of {}", num(l), num(all)),
        ] {
            let t = text.replacen(&lost, &bad, 1);
            let w = check(&t, here()).unwrap();
            assert!(w.len() == 1 && w[0].starts_with("the cells lost"), "{w:?}");
        }
        // Each engine's bytes.
        let ours = written(&text, "can be up to ", "x the size")
            .unwrap()
            .to_string();
        let t = text.replacen(&format!("up to {ours}x"), "up to 9.9x", 1);
        let w = check(&t, here()).unwrap();
        assert!(w.len() == 1 && w[0].starts_with("supdb's bytes"), "{w:?}");
        for (before, engine) in [
            ("LMDB's are up to ", "LMDB's"),
            ("RocksDB's up to ", "RocksDB's"),
        ] {
            let theirs = written(&text, before, "x").unwrap().to_string();
            let t = text.replacen(&format!("{before}{theirs}x"), &format!("{before}9.9x"), 1);
            let w = check(&t, here()).unwrap();
            assert!(w.len() == 1 && w[0].starts_with(engine), "{w:?}");
        }
        // The first version's share, today's engine's, and the rungs.
        let first = first_sentence(&Row::read(&here().join(FIRST)).unwrap()).unwrap();
        let share = |after: &str| -> String {
            let n = written(&first, after, "%").unwrap();
            format!("{after}{n}%")
        };
        let bump = |part: &str| -> String {
            let (head, n) = part.trim_end_matches('%').rsplit_once(' ').unwrap();
            format!("{head} {}%", n.parse::<usize>().unwrap() + 1)
        };
        for part in [
            share("the first version wins "),
            share("today's engine wins "),
        ] {
            let t = text.replacen(&part, &bump(&part), 1);
            let w = check(&t, here()).unwrap();
            assert!(
                w.len() == 1 && w[0].starts_with("the first version's share"),
                "{w:?}"
            );
        }
        let t = text.replacen(" keys, the first version", "0 keys, the first version", 1);
        let w = check(&t, here()).unwrap();
        assert!(
            w.len() == 1 && w[0].starts_with("the first version's share"),
            "{w:?}"
        );
        // A verdict with cells and no column.
        let t = text.replacen(" Mixed win |", " Lost |", 1);
        let w = check(&t, here()).unwrap();
        assert!(
            w.iter().any(|s| s.contains("are mixed win and no column")),
            "{w:?}"
        );
        // An engine with cells and no row.
        let first = text
            .lines()
            .find(|l| l.starts_with("| ["))
            .unwrap()
            .to_string();
        let t = text.replacen(&format!("{first}\n"), "", 1);
        let w = check(&t, here()).unwrap();
        assert!(
            w.iter().any(|s| s.contains("the table has no row for it")),
            "{w:?}"
        );
    }

    /// An unpaired cell, whose arms' samples make no round, is in no count:
    /// not the table's, and not the cells the lost sentence counts. Nor
    /// may a column name it.
    #[test]
    fn an_unpaired_cell_is_in_no_count() {
        let mut cells = cells_of(&rows());
        let all =
            |cells: &[Cell]| -> usize { counts(cells).values().flat_map(|v| v.values()).sum() };
        let before = all(&cells);
        let c = cells
            .iter_mut()
            .find(|c| engine_of(&c.comparator).is_some())
            .unwrap();
        c.standing.verdict = Verdict::Unpaired;
        assert_eq!(all(&cells), before - 1);
        assert!(counts(&cells)
            .values()
            .all(|v| !v.contains_key(&Verdict::Unpaired)));
        let text = readme_for().replacen(" Mixed win |", " Unpaired |", 1);
        assert!(check(&text, here())
            .unwrap_err()
            .contains("`Unpaired` names no verdict"));
    }

    /// The README's sentence of the two shares is what `bench cells` prints
    /// of the same row: one count, read two ways.
    #[test]
    fn the_first_versions_share_is_what_bench_cells_counts() {
        let cells = cells::of_runs(&here().join(cells::FIRST_RUNS), crate::Scale::Quick).unwrap();
        let sh = cells::shares(&cells).unwrap();
        let said = first_sentence(&Row::read(&here().join(FIRST)).unwrap()).unwrap();
        assert!(
            said.contains(&format!(
                "the first version wins {}% of cells, and today's engine wins {}%.",
                sh.percent(sh.first),
                sh.percent(sh.today)
            )),
            "{said}"
        );
        assert!(
            said.starts_with("On today's suite at 10K to 300K keys,"),
            "{said}"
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
        assert!(check(&text, here()).is_err());
        let text = readme_for().replace("<!-- first-version:", "<!-- no first-version:");
        assert!(check(&text, here()).unwrap_err().contains("first-version"));
        let text = readme_for().replace(ROWS[1], "runs/full/no-such-row.json");
        assert!(check(&text, here()).unwrap_err().contains("no-such-row"));
    }
}
