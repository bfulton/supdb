//! The cold reads' premise (`run::cold_reads`) and their way into a row, in
//! a binary of their own whose tests run one at a time (`alone`).
//!
//! The premise is read off the machine's caches, which every process on it
//! shares: a test beside this one that churns them (any pass with the cold
//! reads in it) makes the liar's unchurned store cold, and the liar's reads
//! then pass for cold ones -- four copies of the library's tests at once
//! read a liar's rounds at 437 ns against 366, the churned slower in 13 of
//! 16. And it is read off the reader's core: beside work that takes the
//! core in a control round, the control reads as dear as its cold round,
//! and a cell that ran is refused (`tests/resume.rs`, with the counts). So
//! every test that runs the cold reads with nothing else its subject is
//! here, where no test of the suite runs beside it. The machine's other
//! tenants a binary cannot exclude: beside four loops that spin, on four
//! cores, the run of `tests/resume.rs` took a cold cell again in 5 of 50
//! and in 9 of 60, and beside two in none of 50.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use supdb_bench::engines::{self, Batch};
use supdb_bench::run::{
    churn_before_cold, churn_buffer_bytes, churn_caches, cold_cache_bytes, cold_premise_holds,
    cold_reads, flush_own_caches, ColdStep, Plan, COLD_ROUND, COLD_ROUNDS,
};
use supdb_bench::workload::{Payload, Rng};
use supdb_bench::Scale;

/// One test of this binary at a time, each holding this to its end.
fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ALONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A cold cell whose churn did not take is refused, by its words, and
/// one whose churn took is not: the premise held at the fixture with
/// the churn handed in, a liar's that walks nothing before a cold round against the
/// machine's, over one store; and an attempt whose control the churn
/// reached is taken again and the cell stands. A store too small for
/// the rounds is refused before a get.
#[test]
fn cold_reads_whose_churn_did_not_take_are_refused() {
    let _alone = alone();
    // A machine that read no last-level cache has no cold cell
    // (`run::cold_cache_bytes`), which the library's test of the row holds;
    // there is no churn here to hold to its premise.
    if cold_cache_bytes().is_none() {
        eprintln!("the machine read no last-level cache: no cold cell to test");
        return;
    }
    let root = std::env::temp_dir().join(format!("supdb-next-coldliar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
    let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
    let size = 20_000;
    engines::set_store_keys(size);
    engines::set_store_bound(None);
    let mut e = engines::open("lmdb-nosync", &root, 1).unwrap();
    let km = plan.keymap(size);
    let mut vrng = Rng::new(0xE1);
    let mut kb = supdb_bench::workload::KeyBuf::default();
    let mut batch = Batch::with_capacity(1000, plan.value_size);
    for i in 0..size {
        km.key_into(i, &mut kb);
        batch.push(&kb, payload.get(&mut vrng));
        if batch.len() == 1000 {
            batch.flush(e.as_mut()).unwrap();
        }
    }
    batch.flush(e.as_mut()).unwrap();
    e.sync().unwrap();
    let got = cold_reads(
        e.as_mut(),
        "lmdb-nosync",
        size,
        &km,
        &plan,
        &mut churn_before_cold,
    )
    .unwrap_or_else(|err| panic!("the machine's churn: {err}"));
    assert_eq!((got.round, got.rounds), (COLD_ROUND, COLD_ROUNDS));
    assert_eq!(got.reads, COLD_ROUND * COLD_ROUNDS as u64);
    assert_eq!(churn_buffer_bytes(), 0, "a cell gives its buffers back");
    assert!(got.slower * 2 > got.rounds && got.cold_ns > got.unchurned_ns);
    // An attempt whose control the churn reached, as the machine
    // disturbs one: taken again, the second attempt's control left
    // alone, and the cell stands. Churned, the first attempt's control
    // reads about as cold as its cold rounds, slower in eight to eleven
    // of sixteen when there were sixteen, so it fails the test in most
    // tries and not all: the fixture tries up to five times for one that
    // does, and asserts it came.
    let mut disturb = |step: ColdStep| {
        if step == ColdStep::Control(1) {
            flush_own_caches();
        } else {
            churn_caches();
        }
    };
    let rescued = (0..5).find_map(|_| {
        let got = cold_reads(e.as_mut(), "lmdb-nosync", size, &km, &plan, &mut disturb)
            .unwrap_or_else(|err| panic!("a disturbed first attempt: {err}"));
        got.first
            .as_ref()
            .map(|f| f.slower)
            .map(|first| (first, got))
    });
    let (first, got) = rescued.expect("a disturbed first attempt that failed the test");
    assert!(!cold_premise_holds(first));
    assert!(got.slower * 2 > got.rounds);
    // No churn at all: both attempts fail, by their words.
    // The liar walks the core's own caches before the control, as the
    // machine's does, and nothing before a cold round.
    let mut liar = |step: ColdStep| {
        if let ColdStep::Control(_) = step {
            flush_own_caches();
        }
    };
    // A liar's attempt passes the test by chance about one time in a
    // hundred, so a cell passes it about one time in fifty: of two cells,
    // one is refused.
    let tries: Vec<_> = (0..2)
        .map(|_| cold_reads(e.as_mut(), "lmdb-nosync", size, &km, &plan, &mut liar))
        .collect();
    let err = match tries.into_iter().find_map(Result::err) {
        Some(err) => err,
        None => panic!("no churn, and two cold cells passed for cold"),
    };
    assert!(err.contains("cannot say its reads were cold"), "{err}");
    assert!(err.contains("the attempt before it"), "{err}");
    assert_eq!(
        churn_buffer_bytes(),
        0,
        "a refused cell gives its buffers back"
    );
    let err = cold_reads(e.as_mut(), "lmdb-nosync", 63, &km, &plan, &mut |_| {}).err();
    assert!(err.is_some_and(|e| e.contains("need 64 keys")));
    drop(e);
    let _ = std::fs::remove_dir_all(&root);
}

fn bench() -> Command {
    Command::new(env!("CARGO_BIN_EXE_bench"))
}

fn text(o: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&o.stdout).to_string(),
        String::from_utf8_lossy(&o.stderr).to_string(),
    )
}

/// The one entry of `dir`.
fn only_in(dir: &Path) -> PathBuf {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("nothing under {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(v.len(), 1, "one entry under {}: {v:?}", dir.display());
    v.remove(0)
}

/// The cold reads' samples in the one row under `dir`, by arm.
fn cold_samples(dir: &Path) -> std::collections::BTreeMap<String, Vec<f64>> {
    let row: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(only_in(dir)).unwrap()).unwrap();
    row["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["workload"] == "read-cold")
        .map(|m| {
            assert_eq!(m["quantity"], "reads_per_s", "the cold reads' one quantity");
            (
                m["arm"].as_str().unwrap().to_string(),
                m["samples"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_f64().unwrap())
                    .collect(),
            )
        })
        .collect()
}

/// What a run's stderr says of an arm's cold cell at a rung: that it ran,
/// by the line that carries its measure, and that it was left out, by the
/// line that says so. The two begin alike, `coldread ARM SIZE:`, so a look
/// for that much alone read a cell left out as one that ran, on every
/// machine that reads no last-level cache.
fn cold_lines(err: &str, arm: &str, size: u64) -> (bool, bool) {
    let head = format!("coldread {arm} {size}:");
    let of = |what: &str| err.lines().any(|l| l.contains(&head) && l.contains(what));
    (of("ns a get cold"), of("left out"))
}

/// The two lines a run prints for the cell, as `run` formats them, each
/// read for what it is and neither for the other.
#[test]
fn a_cold_cell_left_out_is_not_read_as_one_that_ran() {
    let ran = "coldread supdb 10000: 412 ns a get cold, 301 unchurned, cold slower in 31 of 32 rounds of 256 gets";
    let left = "coldread supdb 10000: left out, the machine read no last-level cache";
    assert_eq!(cold_lines(ran, "supdb", 10000), (true, false));
    assert_eq!(cold_lines(left, "supdb", 10000), (false, true));
    assert_eq!(cold_lines("", "supdb", 10000), (false, false));
    // Another arm's line, and another rung's, are not this cell's.
    assert_eq!(cold_lines(ran, "lmdb", 10000), (false, false));
    assert_eq!(cold_lines(ran, "supdb", 100000), (false, false));
}

/// A run's cold reads enter its row, a sample a rep, for an arm that scans
/// and for one that does not; a pairing carries them under the row's name;
/// and a run that leaves them out carries none, as no run does on a machine
/// that read no last-level cache. The runs are this crate's own binary at
/// the smallest rung of the quick scale, in one process as a row's are.
#[test]
fn a_runs_cold_reads_enter_its_row_and_a_pairing_carries_them() {
    let _alone = alone();
    let base = std::env::temp_dir().join(format!("supdb-next-coldrun-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let tmp = base.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let has = cold_cache_bytes().is_some();
    let mut arms = vec!["supdb", "lmdb-nosync"];
    if engines::ARMS.contains(&"faster") {
        arms.push("faster");
    }
    // A row of some passes, which a run writes under `passes/`.
    let run = |out: &Path, passes: &str| -> Output {
        bench()
            .args([
                "run", "--scale", "quick", "--top", "10000", "--reps", "2", "--arms",
            ])
            .arg(arms.join(","))
            .args(["--passes", passes, "--out"])
            .arg(out)
            .env("TMPDIR", &tmp)
            .output()
            .unwrap()
    };
    let out = base.join("out");
    let o = run(&out, "load,read-cold");
    let (_, err) = text(&o);
    assert!(o.status.success(), "{err}");
    assert_eq!(
        cold_lines(&err, "supdb", 10000),
        (has, !has),
        "the cold reads ran where the machine has the cell, and said they were left out where \
         it has not: {err}"
    );
    let cold = cold_samples(&out.join("passes").join("quick"));
    if has {
        for arm in &arms {
            let s = cold
                .get(*arm)
                .unwrap_or_else(|| panic!("{arm}: no cold reads in the row: {cold:?}"));
            assert_eq!(s.len(), 2, "{arm}: a sample a rep: {s:?}");
            assert!(s.iter().all(|v| v.is_finite() && *v > 0.0), "{arm}: {s:?}");
        }
    }
    assert_eq!(cold.len(), if has { arms.len() } else { 0 }, "{cold:?}");

    // A pairing carries them, under the row's workload and quantity.
    let ab = bench()
        .args([
            "ab",
            "--arms",
            "supdb,lmdb-nosync",
            "--size",
            "10000",
            "--reps",
            "2",
            "--passes",
            "load,read-cold",
        ])
        .env("TMPDIR", &tmp)
        .output()
        .unwrap();
    let (stdout, err) = text(&ab);
    assert!(ab.status.success(), "the pairing: {err}");
    assert!(stdout.contains("load ops_per_s"), "the table: {stdout}");
    assert_eq!(
        stdout.contains("read-cold reads_per_s"),
        has,
        "the table's cold reads: {stdout}"
    );

    // A run that leaves them out.
    let none = base.join("none");
    let o = run(&none, "load");
    assert!(o.status.success(), "{}", text(&o).1);
    assert!(cold_samples(&none.join("passes").join("quick")).is_empty());
    let _ = std::fs::remove_dir_all(&base);
}
