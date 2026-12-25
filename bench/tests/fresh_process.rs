//! A pass in a process of its own answers the row the pass in this process
//! answers (`Plan::fresh_process`): the same quantities, each with the
//! same number of samples, from the smallest rung of the quick scale, one
//! rep after the warmup. The child is this crate's own binary, `bench
//! one-pass SPEC`, so the test runs it as `run` does.

use std::path::Path;
use std::process::Command;

fn bench() -> Command {
    Command::new(env!("CARGO_BIN_EXE_bench"))
}

type Keys = std::collections::BTreeMap<(String, String, Option<u64>, String), usize>;

/// The row a run wrote under `out`, by its cells (`keys_of`).
fn row_keys(out: &Path) -> Keys {
    let dir = out.join("quick");
    let mut rows: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("no rows under {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(rows.len(), 1, "one row under {}: {rows:?}", dir.display());
    let text = std::fs::read_to_string(rows.remove(0)).unwrap();
    keys_of(&serde_json::from_str(&text).unwrap())
}

/// A row's (workload, arm, size, quantity) to its sample count, a rep whose
/// cell the row names among what it left out counted with the samples: what a
/// snapshot kept has no value where two rewrites alike grew the store apart,
/// which a pass can meet and the next not. A cell missing without a word is
/// not here.
fn keys_of(row: &serde_json::Value) -> Keys {
    let mut keys = Keys::new();
    for m in row["measurements"].as_array().unwrap() {
        let key = (
            m["workload"].as_str().unwrap().to_string(),
            m["arm"].as_str().unwrap().to_string(),
            m["size"].as_u64(),
            m["quantity"].as_str().unwrap().to_string(),
        );
        let had = keys.insert(key, m["samples"].as_array().unwrap().len());
        assert_eq!(had, None, "one cell twice in a row");
    }
    for left in row["left_out"].as_array().into_iter().flatten() {
        // "WORKLOAD QUANTITY at SIZE, rep REP: WHY"; what the row says of an
        // arm it left out whole is of no cell.
        let said = left[1].as_str().unwrap();
        let cell = said.split_once(", rep ").and_then(|(cell, _)| {
            let (cell, size) = cell.split_once(" at ")?;
            let (workload, quantity) = cell.split_once(' ')?;
            Some((workload, quantity, size.parse().ok()?))
        });
        if let Some((workload, quantity, size)) = cell {
            let arm = left[0].as_str().unwrap().to_string();
            let key = (workload.to_string(), arm, Some(size), quantity.to_string());
            *keys.entry(key).or_default() += 1;
        }
    }
    keys
}

/// A cell a row says it has no value for is one of the row's, and one it
/// lacks without a word is not.
#[test]
fn a_cell_named_among_those_left_out_is_one_of_the_rows() {
    let row = |samples: &[f64], left: serde_json::Value| {
        let cell = |quantity: &str, samples: &[f64]| {
            serde_json::json!({
                "workload": "snapshot-hold", "arm": "supdb", "size": 10000,
                "quantity": quantity, "samples": samples,
            })
        };
        let mut all = vec![cell("kept_memory_bytes_per_byte", &[1.0])];
        all.extend((!samples.is_empty()).then(|| cell("kept_disk_bytes_per_byte", samples)));
        keys_of(&serde_json::json!({"measurements": all, "left_out": left}))
    };
    let named = |rep: u32| {
        let cell = "snapshot-hold kept_disk_bytes_per_byte at 10000";
        serde_json::json!(["supdb", format!("{cell}, rep {rep}: grew it apart")])
    };
    let whole = row(&[1.0], serde_json::json!([]));
    assert_eq!(whole.len(), 2);
    assert_eq!(row(&[], serde_json::json!([named(1)])), whole, "named");
    let without = row(&[], serde_json::json!([]));
    assert_ne!(without, whole, "without a word");
    let arm = serde_json::json!([["lmdb", "a key of 600 bytes is past what it takes"]]);
    assert_eq!(row(&[], arm), without, "an arm's word is of no cell");
    let two = row(&[1.0, 2.0], serde_json::json!([]));
    assert_eq!(row(&[1.0], serde_json::json!([named(2)])), two, "a rep's");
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
    let a = row_keys(&fresh);
    let b = row_keys(&one);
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
