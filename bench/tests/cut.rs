//! The limit on a mix's length (`cut`, `bench run --pass-limit`), in a
//! binary of its own: the limit is the process's (`cut::set`), so a test
//! beside these that runs a mix would run it under the limit too.

use supdb_bench::run::{self, Passes, Plan};
use supdb_bench::Scale;

fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ALONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A row of the first version's held arm and LMDB at ten thousand keys,
/// the threaded mixes and the single-threaded ones, its stores under a
/// directory of the test's own.
fn row_under(limit: Option<f64>, name: &str) -> supdb_bench::row::Row {
    let tmp = std::env::temp_dir().join(format!("supdb-next-cut-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let mut plan = Plan::new(
        Scale::Quick,
        vec!["supdb-v0held".to_string(), "lmdb".to_string()],
        10_000,
        4,
    );
    plan.bottom = 10_000;
    plan.reps = 1;
    plan.passes = Passes::parse("load,mixes,mixes-threaded").unwrap();
    plan.min_pass_secs = 0.001;
    plan.pass_limit_secs = limit;
    let root = tmp.join("stores");
    std::fs::create_dir_all(&root).unwrap();
    let row = run::run(
        &plan,
        supdb_bench::env::capture(),
        &mut |s: &str| eprintln!("{s}"),
        None,
        &root,
        None,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
    row
}

fn ops_of(row: &supdb_bench::row::Row, arm: &str, workload: &str, quantity: &str) -> f64 {
    row.measurements
        .iter()
        .find(|m| m.arm == arm && m.workload == workload && m.quantity == quantity)
        .unwrap_or_else(|| panic!("{arm} {workload} {quantity}"))
        .samples[0]
}

/// Under a limit, a mix that would run past it stops there: the first
/// version's threaded mixes, whose every read after a write takes a
/// checkpoint of the store, are cut, each named in the row with the
/// operations it made of its count, which are the operations its cell is
/// over, and the row records the limit and the minimum and fails the gate. With no limit
/// nothing is cut and every mix makes its count.
#[test]
fn a_mix_past_the_limit_is_cut_and_named_in_the_row() {
    let _alone = alone();
    let limit = 0.05;
    let row = row_under(Some(limit), "on");
    assert_eq!(row.pass_limit_secs, Some(limit));
    assert_eq!(row.min_pass_secs, Some(0.001));
    assert!(row.rocksdb_keeps, "this build's RocksDB keeps its memtable");
    assert!(
        row.cut
            .iter()
            .any(|c| c.arm == "supdb-v0held" && c.phase.starts_with("threads-")),
        "{:?}",
        row.cut
    );
    for c in &row.cut {
        assert!(c.ops < c.count && c.ops > 0, "{c:?}");
        assert!(c.secs >= limit, "{c:?}");
        let (workload, suffix) = match c.phase.split_once('_') {
            Some((w, s)) => (w, format!("_{s}")),
            None => (c.phase.as_str(), String::new()),
        };
        assert_eq!(
            ops_of(&row, &c.arm, workload, &format!("ops{suffix}")),
            c.ops as f64,
            "{c:?}"
        );
    }
    let gated = supdb_bench::gate::gate(&row, std::path::Path::new("no-runs-here")).unwrap();
    assert!(gated.failed());
    assert!(gated.render().contains("LIMITED"), "{}", gated.render());

    let row = row_under(None, "off");
    assert_eq!(row.pass_limit_secs, None);
    assert_eq!(row.min_pass_secs, Some(0.001));
    assert!(row.cut.is_empty(), "{:?}", row.cut);
    let count = ops_of(&row, "supdb-v0held", "threads-A", "ops_3t");
    assert!(count >= 3.0 * 10_000.0, "{count}");
}
