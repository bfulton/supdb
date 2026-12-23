//! `bench run --print-plan`: the arms and the rungs a run would measure,
//! as the run chooses them, and nothing measured. The duet takes
//! its tests from it (`scripts/duet.py`), so the plan it prints is the run's
//! own.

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

/// A bounded row is without an arm its bound has no room for, and refuses
/// one named: under a quarter of a gigabyte FASTER has no log beside its
/// index at either rung, and under five both its arms have, the one with a
/// read cache its pages for that too.
#[test]
fn a_bound_leaves_out_an_arm_it_has_no_room_for() {
    let ooc = |bound: &str, more: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_bench"))
            .args(["run", "--scale", "ooc", "--print-plan", "--bound", bound])
            .args(more)
            .output()
            .unwrap();
        let said = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status.code(), said(&out.stdout), said(&out.stderr))
    };
    let (small, large) = ("268435456", "1342177280");
    let (code, all, err) = ooc(large, &[]);
    assert_eq!(code, Some(0), "{err}");
    let (code, less, err) = ooc(small, &[]);
    assert_eq!(code, Some(0), "{err}");
    let arms = |text: &str| -> Vec<String> {
        let line = text.lines().next().unwrap();
        let named = line.strip_prefix("arms ").unwrap();
        named.split(',').map(String::from).collect()
    };
    let (fasters, others): (Vec<String>, Vec<String>) = arms(&all)
        .into_iter()
        .partition(|a| a.starts_with("faster"));
    assert_eq!(arms(&less), others);
    if !engines::ARMS.contains(&"faster") {
        assert!(fasters.is_empty(), "{fasters:?}");
        return;
    }
    assert_eq!(fasters, ["faster", "faster-readcache"]);
    for arm in fasters {
        let (code, _, err) = ooc(small, &["--arms", &format!("supdb,{arm}")]);
        assert_eq!(code, Some(2), "{arm}");
        assert!(
            err.contains("at 3000000 keys a bound of 268435456"),
            "{arm}: {err}"
        );
    }
}

/// What `run` refuses, `--print-plan` refuses alike, with nothing printed:
/// a plan is the run's under every option.
#[test]
fn the_plan_is_refused_where_the_run_is() {
    for args in [
        &["--value-size", "0"][..],
        &["--release", "--passes", "load"][..],
        &["--arms", "faster", "--value-size", "1024"][..],
        &["--compress", "2"][..],
        &["--passes", "nothing-of-the-kind"][..],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_bench"))
            .args(["run", "--scale", "quick", "--print-plan"])
            .args(args)
            .output()
            .unwrap();
        // `faster` is named only where it is built.
        if args.contains(&"faster") && !engines::ARMS.contains(&"faster") {
            continue;
        }
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty(), "{args:?} printed a plan");
    }
}

/// The plan under `--value-size` is the run's: a real run at the smallest
/// rung measures exactly the arms and rungs its plan printed, and no arm
/// that cannot take the records. The run is of a load and the reads alone,
/// of a millisecond each: what is held is the rows and not what is in them.
#[test]
fn a_runs_rows_are_its_plan() {
    let opts = [
        "--top",
        "10000",
        "--bottom",
        "10000",
        "--value-size",
        "1024",
    ];
    let (arms, rungs) = plan(&opts);
    assert!(
        arms.iter().all(|a| engines::takes_record(a, 16, 1024)),
        "{arms:?}"
    );
    let dir = std::env::temp_dir().join(format!("supdb-next-plan-run-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let tmp = dir.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bench"))
        .args(["run", "--scale", "quick", "--reps", "1"])
        .args(["--passes", "load,read", "--min-pass-ms", "1", "--out"])
        .arg(dir.join("runs"))
        .args(opts)
        .env("TMPDIR", &tmp)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows: Vec<_> = std::fs::read_dir(dir.join("runs/passes/quick"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = supdb_bench::row::Row::read(&rows[0]).unwrap();
    let short = supdb_bench::gate::short_passes(&row);
    assert!(!short.is_empty(), "every pass lasted the series' least");
    let mut got: Vec<(String, u64)> = row
        .measurements
        .iter()
        .filter(|m| m.size.is_some() && m.arm != supdb_bench::run::FLOOR_ARM)
        .map(|m| (m.arm.clone(), m.size.unwrap()))
        .collect();
    got.sort();
    got.dedup();
    let mut want: Vec<(String, u64)> = arms
        .iter()
        .flat_map(|a| rungs.iter().map(move |r| (a.clone(), *r)))
        .collect();
    want.sort();
    assert_eq!(got, want, "the row's arms and rungs are its plan's");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The value a line of `bench run ARGS --print-plan` names.
fn plan_value(args: &[&str], name: &str) -> u64 {
    let out = Command::new(env!("CARGO_BIN_EXE_bench"))
        .arg("run")
        .args(args)
        .arg("--print-plan")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    text.lines()
        .find_map(|l| l.strip_prefix(&format!("{name} ")))
        .unwrap_or_else(|| panic!("no {name} line in {text:?}"))
        .parse()
        .unwrap()
}

/// The full scale's top and the scan floor's file are sized by the records
/// the run writes: the values `--value-size` names and the keys `--keys`
/// names, never the suite's hundred bytes and sixteen.
#[test]
fn the_top_and_the_floor_follow_the_records_asked_for() {
    use supdb_bench::run::{full_top, scan_floor_bytes};
    use supdb_bench::workload::KeyShape;
    let long = KeyShape::parse("long").unwrap().key_len();
    let mem = supdb_bench::env::capture().mem_total_kb;
    assert_eq!(
        plan_value(&["--scale", "full"], "top"),
        full_top(mem, 16 + 100)
    );
    assert_eq!(
        plan_value(&["--scale", "full", "--value-size", "1000"], "top"),
        full_top(mem, 16 + 1000)
    );
    assert_eq!(
        plan_value(
            &["--scale", "full", "--keys", "long", "--value-size", "1000"],
            "top"
        ),
        full_top(mem, long + 1000)
    );
    for (args, record) in [
        (&["--scale", "quick"][..], 16 + 100),
        (&["--scale", "quick", "--value-size", "1000"][..], 16 + 1000),
        (
            &["--scale", "quick", "--keys", "long", "--value-size", "40"][..],
            long + 40,
        ),
    ] {
        let floor = plan_value(args, "floor");
        assert_eq!(floor, 300_000 * record as u64, "{args:?}");
        assert_eq!(floor, scan_floor_bytes(300_000, record), "{args:?}");
    }
}
