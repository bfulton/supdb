//! A row of today's roster holds every cell the banked rows' windows look
//! for (`gate::Report::gone`): an arm, a pass or a quantity taken out of the
//! suite and not named in `gate::TAKEN_AWAY`, or renamed and not mapped,
//! fails here and not at the next row of a machine class on main.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use supdb_bench::row::Row;
use supdb_bench::{engines, gate, run};

/// The cells of the engine's a run of today's suite records at one rung, as
/// (workload, quantity) with a thread count out of the name: the default
/// arm's, the buffered arm's, which a crash can take batches from, and the
/// held arm's where FASTER builds. Between them they make every pass a row
/// makes, on every host.
fn todays() -> BTreeSet<(String, String, bool)> {
    let out = std::env::temp_dir().join(format!("supdb-next-roster-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let mut arms = vec!["supdb", "supdb-ingest"];
    arms.extend(
        engines::ARMS
            .iter()
            .filter(|a| **a == "supdb-heldpartinplace"),
    );
    let status = Command::new(env!("CARGO_BIN_EXE_bench"))
        .args(["run", "--scale", "quick", "--reps", "1", "--top", "10000"])
        .args(["--bottom", "10000", "--min-pass-ms", "1", "--arms"])
        .arg(arms.join(","))
        .arg("--out")
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success(), "{status}");
    let row = rows(&out.join("quick")).remove(0);
    let _ = std::fs::remove_dir_all(&out);
    // Linux alone says a process's anonymous bytes, and the last-level cache
    // a machine has, which the cold reads are made past.
    let untold = (["load", "read", "scan", "mix"].iter())
        .map(|p| ("memory".into(), format!("anon_peak_bytes_{p}"), false))
        .chain([("read-cold".into(), "reads_per_s".into(), false)])
        .filter(|_| !cfg!(target_os = "linux"));
    row.measurements
        .iter()
        .filter(|m| m.size.is_some())
        .map(|m| {
            let threads = run::threads_of(&m.quantity);
            let base = threads.map(|n| m.quantity.trim_end_matches(&format!("_{n}t")));
            (
                m.workload.clone(),
                base.unwrap_or(&m.quantity).to_string(),
                threads.is_some_and(|n| n > 1),
            )
        })
        .chain(untold)
        .collect()
}

fn rows(dir: &Path) -> Vec<Row> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    files.iter().map(|p| Row::read(p).unwrap()).collect()
}

#[test]
fn a_row_of_todays_roster_holds_what_every_window_looks_for() {
    let runs = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
    let cells = todays();
    let mut newest: BTreeMap<String, Row> = BTreeMap::new();
    for r in rows(&runs.join("quick")) {
        newest.insert(r.class(), r);
    }
    let mut full = 0;
    for (class, mut row) in newest {
        // The class's next row: its rungs, today's arms and today's cells, a
        // threaded one at each count a machine of its cores runs.
        let rungs: BTreeSet<u64> = row.measurements.iter().filter_map(|m| m.size).collect();
        let shape = row
            .measurements
            .iter()
            .find(|m| m.arm == "supdb" && m.size.is_some())
            .unwrap()
            .clone();
        row.utc = "99990101T000000Z".into();
        row.measurements.clear();
        for arm in engines::ARMS_EVERYWHERE {
            for (w, q, threaded) in &cells {
                let names = if *threaded {
                    run::thread_counts(row.machine.cpus)
                        .iter()
                        .map(|&n| run::threaded_quantity(q, n))
                        .collect()
                } else if run::threads_of(&format!("{q}_1t")).is_some() {
                    vec![q.clone(), format!("{q}_1t")]
                } else {
                    vec![q.clone()]
                };
                for quantity in names {
                    for z in &rungs {
                        let mut m = shape.clone();
                        (m.workload, m.arm) = (w.clone(), arm.to_string());
                        (m.quantity, m.size) = (quantity.clone(), Some(*z));
                        row.measurements.push(m);
                    }
                }
            }
        }
        let report = gate::gate(&row, &runs).unwrap();
        let of_class = report.prior_rows + report.other_minimum + report.other_syncs;
        full += usize::from(of_class >= gate::MIN_HISTORY);
        assert!(report.gone.is_empty(), "{class}: {:#?}", report.gone);
    }
    assert!(full >= 2, "the premise, classes of a full window: {full}");
}
