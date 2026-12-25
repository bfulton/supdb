//! A run's store is opened under its pass's sizing and loaded as its arm
//! loads in order: the row's audit carries RocksDB's write buffer as the
//! store recorded it, RocksDB's own in the tuned arm and sized from the
//! run's keys and values in the arm of small buffers, and LMDB's appends, one a record of the ordered load.

use std::path::Path;
use std::process::Command;

/// The audit's `quantity` for `arm` at `size` in the one row under `out`.
fn audit(out: &Path, arm: &str, size: u64, quantity: &str) -> Vec<f64> {
    let dir = out.join("passes").join("quick");
    let rows: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("no rows under {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&rows[0]).unwrap()).unwrap();
    row["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| {
            m["workload"] == "bound-start"
                && m["arm"] == arm
                && m["size"] == size
                && m["quantity"] == quantity
        })
        .unwrap_or_else(|| panic!("no {quantity} for {arm} at {size}"))["samples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect()
}

#[test]
fn a_runs_stores_are_sized_by_its_records_and_loaded_by_append() {
    let root = std::env::temp_dir().join(format!("supdb-next-sizing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    // A small buffer at ten thousand keys is its floor of four commits, a
    // commit a thousand records of a sixteen-byte key and the value.
    for (value, buffer) in [(100u64, 4 * 1000 * 116), (200, 4 * 1000 * 216)] {
        let out = root.join(format!("v{value}"));
        let status = Command::new(env!("CARGO_BIN_EXE_bench"))
            .args([
                "run", "--scale", "quick", "--top", "10000", "--bottom", "10000",
            ])
            .args([
                "--reps",
                "1",
                "--passes",
                "load",
                "--arms",
                "rocksdb-tuned,rocksdb-tuned-smallbuffers,lmdb",
            ])
            .args(["--value-size", &value.to_string(), "--out"])
            .arg(&out)
            .env("TMPDIR", &root)
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
        for (arm, want) in [
            ("rocksdb-tuned", 64 << 20),
            ("rocksdb-tuned-smallbuffers", buffer),
        ] {
            assert_eq!(
                audit(&out, arm, 10_000, "write_buffer_bytes"),
                vec![want as f64],
                "{arm}, values of {value} bytes"
            );
        }
        assert_eq!(
            audit(&out, "lmdb", 10_000, "appended_per_record"),
            vec![1.0],
            "every record of the ordered load appended"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
