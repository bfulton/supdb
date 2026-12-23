//! The two passes a run makes on stores of their own, `read-absent` and
//! `memory`, through the binary: the cells they leave in a row, and which
//! runs have them.

use std::path::{Path, PathBuf};
use std::process::Command;
use supdb_bench::run;

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn dir(name: &str) -> Dir {
    let d = std::env::temp_dir().join(format!("supdb-memory-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Dir(d)
}

/// The row `bench run` wrote with these passes, by the path it printed last.
fn row(d: &Path, passes: &str) -> supdb_bench::row::Row {
    let out = Command::new(env!("CARGO_BIN_EXE_bench"))
        .args(["run", "--scale", "quick", "--arms", "supdb,lmdb"])
        .args(["--top", "10000", "--reps", "2", "--passes", passes, "--out"])
        .arg(d.join("runs"))
        .env("TMPDIR", d)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let said = String::from_utf8(out.stdout).unwrap();
    let path = said.lines().last().expect("a path");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A sample a rep of every quantity, for every arm, with the most held
/// across the mix no less than the store's cache alone would be, and the
/// absent reads on one thread and on each of the plan's.
#[test]
fn a_row_says_what_an_arm_holds_and_reads_what_is_not_there() {
    let d = dir("row");
    let row = row(&d.0, "read-absent,memory");
    let of = |arm: &str, workload: &str, quantity: &str| {
        (row.measurements.iter())
            .find(|m| m.arm == arm && m.workload == workload && m.quantity == quantity)
            .map(|m| m.samples.clone())
    };
    for arm in ["supdb", "lmdb"] {
        for point in ["load", "read", "scan", "mix"] {
            let got = of(arm, "memory", &format!("anon_peak_bytes_{point}")).unwrap();
            assert_eq!(got.len(), 2, "{arm} {point}: a sample a rep");
            // A process that runs holds a megabyte, and none of these holds
            // a hundred times its store.
            assert!(got.iter().all(|b| (1e6..116e6).contains(b)), "{got:?}");
        }
        let cached = |point: &str| of(arm, "memory", &format!("cache_bytes_{point}"));
        // A host that makes no group has none of it at any point.
        assert_eq!(cached("load").is_some(), cached("mix").is_some(), "{arm}");
        if let Some(got) = cached("scan") {
            // The store's records were written through the cache.
            assert!(got.iter().all(|b| *b > 5e5), "{arm}: {got:?}");
        }
        let cpus = std::thread::available_parallelism().unwrap().get();
        for threads in std::iter::once(1).chain(run::thread_counts(cpus)) {
            let q = format!("reads_per_s_{threads}t");
            let got = of(arm, "read-absent", &q).unwrap_or_else(|| panic!("{arm} has no {q}"));
            assert!(got.len() == 2 && got.iter().all(|r| *r > 0.0), "{got:?}");
        }
    }
}

/// A run that names neither has neither.
#[test]
fn a_run_without_the_passes_has_no_cell_of_them() {
    let d = dir("without");
    let row = row(&d.0, "read");
    let own = |w: &str| w == "read-absent" || w == "memory";
    assert!(!row.measurements.iter().any(|m| own(&m.workload)));
}
