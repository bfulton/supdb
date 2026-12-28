//! A pass in a process of its own answers the row the pass in this process
//! answers (`Plan::fresh_process`): the same quantities, each with the
//! same number of samples, from the smallest rung of the quick scale, one
//! rep after the warmup. The child is this crate's own binary, `bench
//! one-pass SPEC`, so the test runs it as `run` does.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

mod common;

/// A cell's workload, arm, size and quantity.
type Cell = (String, String, Option<u64>, String);

/// A cell's workload, arm and quantity.
fn parts(k: &Cell) -> (&str, &str, &str) {
    (&k.0, &k.1, &k.3)
}

fn bench() -> Command {
    Command::new(env!("CARGO_BIN_EXE_bench"))
}

/// The row a run wrote under `out`, and the samples of each of its cells.
fn row_keys(out: &Path) -> (serde_json::Value, BTreeMap<Cell, usize>) {
    let dir = out.join("quick");
    let mut rows: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("no rows under {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(rows.len(), 1, "one row under {}: {rows:?}", dir.display());
    let text = std::fs::read_to_string(rows.remove(0)).unwrap();
    let row: serde_json::Value = serde_json::from_str(&text).unwrap();
    let cells = row["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                (
                    m["workload"].as_str().unwrap().to_string(),
                    m["arm"].as_str().unwrap().to_string(),
                    m["size"].as_u64(),
                    m["quantity"].as_str().unwrap().to_string(),
                ),
                m["samples"].as_array().unwrap().len(),
            )
        })
        .collect();
    (row, cells)
}

fn run_quick(out: &Path, mode: &str) {
    std::fs::create_dir_all(out).unwrap();
    let status = bench()
        .args([
            "run", "--scale", "quick", "--top", "10000", "--reps", "1", "--arms", "supdb", mode,
            "--out",
        ])
        .arg(out)
        .status()
        .unwrap();
    assert!(status.success(), "bench run {mode}: {status}");
}

#[test]
fn a_pass_in_its_own_process_answers_the_row_the_pass_in_this_one_does() {
    let root = std::env::temp_dir().join(format!("supdb-next-freshproc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let fresh = root.join("fresh");
    let one = root.join("one");
    run_quick(&fresh, "--fresh-process");
    run_quick(&one, "--one-process");
    let (of_a, mut a) = row_keys(&fresh);
    let (of_b, mut b) = row_keys(&one);
    // What a rep is without by the machine's doing, the row says.
    common::count_said(&mut a, &of_a, &b, parts);
    common::count_said(&mut b, &of_b, &a, parts);
    assert!(
        a.keys()
            .any(|(_, arm, size, _)| arm == "supdb" && *size == Some(10000)),
        "the arm's quantities are in the row: {a:?}"
    );
    assert_eq!(
        a.keys().collect::<Vec<_>>(),
        b.keys().collect::<Vec<_>>(),
        "the same quantities either way"
    );
    for (k, n) in &a {
        assert_eq!(
            *n, b[k],
            "the same sample count either way: {k:?} has {n} and {}",
            b[k]
        );
        if k.1 == "supdb" {
            assert_eq!(
                *n, 1,
                "one sample an arm quantity after the warmup: {k:?} has {n}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// The child command refuses to run without its spec, or with one it
/// cannot read, with a status `run` tells apart from the bound's kill.
#[test]
fn the_pass_command_without_its_spec_is_refused() {
    let status = bench().arg("one-pass").status().unwrap();
    assert_eq!(status.code(), Some(2));
    let status = bench()
        .args(["one-pass", "/nonexistent/supdb-next-no-such-spec.json"])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}

/// The run's number a duet gives both its sides is read before anything else
/// is done (`duet::scatter`): one that is no number ends the binary there.
#[test]
fn a_duets_run_is_read_before_anything_is_done() {
    let out = bench()
        .arg("stamp")
        .env("BENCH_DUET_RUN", "none")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("BENCH_DUET_RUN is a run's number"), "{said}");
    assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
}

/// Every pass of a row and of a pairing copies long values to the place its
/// rep has, the same for each arm, in this process or in one of its own, and a
/// numbered run's passes to the run's.
#[test]
fn a_reps_long_values_go_to_one_place_for_every_arm() {
    let root = std::env::temp_dir().join(format!("supdb-next-sinkplace-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let places = |command: &str, mode: &str, run: Option<&str>| {
        let mut c = bench();
        c.arg(command);
        if command == "run" {
            c.args(["--scale", "quick", "--top", "10000", "--bottom", "10000"]);
            c.arg("--out").arg(&root);
        } else {
            c.args(["--size", "10000"]);
        }
        c.args(["--reps", "2", "--arms", "supdb,lmdb", "--passes", "scan"]);
        c.arg(mode);
        c.env("SUPDB_SCAN_OPS", "1").env_remove("BENCH_DUET_RUN");
        if let Some(run) = run {
            c.env("BENCH_DUET_RUN", run);
        }
        let out = c.output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{command} {mode}: {said}");
        let mut got: Vec<(usize, String, usize)> = said
            .lines()
            .filter_map(|l| l.strip_prefix("sinkplace "))
            .map(|l| {
                let w: Vec<&str> = l.split(' ').collect();
                (w[1].parse().unwrap(), w[0].into(), w[2].parse().unwrap())
            })
            .collect();
        got.sort();
        got.dedup();
        got.retain(|(rep, ..)| *rep > 0);
        got
    };
    let of = |first: usize, second: usize| -> Vec<(usize, String, usize)> {
        [(1, first), (2, second)]
            .iter()
            .flat_map(|(rep, p)| ["lmdb", "supdb"].map(|a| (*rep, a.to_string(), *p)))
            .collect()
    };
    // The fractions of the first two multiples of two's square root.
    let by_rep = of(106 * 16, 212 * 16);
    for command in ["run", "ab"] {
        for mode in ["--fresh-process", "--one-process"] {
            assert_eq!(places(command, mode, None), by_rep, "{command} {mode}");
        }
    }
    assert_eq!(
        places("run", "--one-process", Some("2")),
        of(212 * 16, 212 * 16)
    );
    let _ = std::fs::remove_dir_all(&root);
}
