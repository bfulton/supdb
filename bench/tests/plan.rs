//! `bench run --print-plan`: the arms and the rungs a run would measure,
//! as the run chooses them, and nothing measured. The quick gate splits a
//! row into slices by it and is held to covering the row
//! (`scripts/quick-gate.sh`), so the plan it prints is the run's own.

use std::process::Command;
use supdb_bench::engines;

fn plan(args: &[&str]) -> (Vec<String>, Vec<u64>) {
    let out_dir = std::env::temp_dir().join(format!("supdb-next-plan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out_dir);
    let out = Command::new(env!("CARGO_BIN_EXE_bench"))
        .args(["run", "--scale", "quick", "--print-plan", "--out"])
        .arg(&out_dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Nothing measured, so nothing written.
    assert!(!out_dir.exists());
    let text = String::from_utf8(out.stdout).unwrap();
    let line = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{name} ")))
            .unwrap_or_else(|| panic!("no {name} line in {text:?}"))
            .to_string()
    };
    let arms = line("arms").split(',').map(str::to_string).collect();
    let rungs = line("rungs")
        .split(',')
        .map(|r| r.parse().unwrap())
        .collect();
    (arms, rungs)
}

#[test]
fn the_plan_is_the_roster_over_the_quick_ladder() {
    let (arms, rungs) = plan(&[]);
    assert_eq!(
        arms,
        engines::ARMS
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
    );
    assert_eq!(rungs, vec![10_000, 30_000, 100_000, 300_000]);
}

#[test]
fn the_plan_follows_the_arms_the_rungs_and_the_keys_asked_for() {
    let (arms, rungs) = plan(&[
        "--arms",
        "lmdb,supdb",
        "--top",
        "100000",
        "--bottom",
        "30000",
    ]);
    assert_eq!(arms, vec!["lmdb", "supdb"]);
    assert_eq!(rungs, vec![30_000, 100_000]);
    // An arm that cannot take the keys is out of the roster's plan as it
    // is out of the row.
    let long = supdb_bench::workload::KeyShape::parse("long").unwrap();
    let (arms, _) = plan(&["--keys", "long"]);
    let want: Vec<String> = engines::ARMS
        .iter()
        .filter(|a| engines::takes_record(a, long.key_len(), supdb_bench::run::VALUE_SIZE))
        .map(|s| s.to_string())
        .collect();
    assert_eq!(arms, want);
}
