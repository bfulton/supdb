//! A run cut short is taken up from its ledger (`bench run --resume`), a
//! cut rep is taken again whole, and a pass killed under the bound is a
//! cell of the row and not the end of the run. The runs are this crate's
//! own binary at the smallest rung of the quick scale, each pass in a
//! process of its own, the cut and the kill chosen through the runner's
//! seams (`SUPDB_BENCH_STOP_AFTER`, `SUPDB_BENCH_KILL_AFTER`) rather than
//! waited for. Every run gets a temp directory of its own, since a run
//! sweeps every stale working directory under its temp directory first.
//!
//! The tests run one at a time (`alone`). A run here is a row's passes, the
//! cold reads among them, and the cold reads hold a premise about the
//! machine the run is on (`run::cold_reads`): their control rounds read
//! faster than their churned ones. A run beside another does not have it.
//! The other's churn walks every core, and the reader is taken off its own
//! in the control rounds it timed. The run these tests make took a cold
//! cell again in none of 80 alone, in 4 of 118 with four of it at once and
//! in 16 of 152 with seven, and 9 of those 144 runs ended on the cell's
//! refusal, the words one of these tests had failed a gate by (`bench run
//! --scale quick --top 10000 --reps 1 --arms supdb,lmdb --fresh-process
//! --out DIR`, its `coldread` lines that say `taken again`, at `87b88c05`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;

fn bench() -> Command {
    Command::new(env!("CARGO_BIN_EXE_bench"))
}

/// One test of this binary at a time, each holding this to its end: no run
/// of one is beside a run of another.
fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ALONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A directory of this test's own, empty.
fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("supdb-next-resume-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// `bench run` at ten thousand keys over `arms`, each pass in a process
/// of its own, under `env`, with its stores under `tmp`.
fn run(
    out: &Path,
    tmp: &Path,
    arms: &str,
    reps: &str,
    env: &[(&str, &str)],
    extra: &[&str],
) -> Output {
    std::fs::create_dir_all(out).unwrap();
    let mut c = bench();
    c.args([
        "run",
        "--scale",
        "quick",
        "--top",
        "10000",
        "--reps",
        reps,
        "--arms",
        arms,
        "--fresh-process",
        "--out",
    ])
    .arg(out)
    .args(extra)
    .env("TMPDIR", tmp);
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().unwrap()
}

fn resume(dir: &Path, tmp: &Path, extra: &[&str]) -> Output {
    bench()
        .args(["run", "--resume"])
        .arg(dir)
        .args(extra)
        .env("TMPDIR", tmp)
        .output()
        .unwrap()
}

fn text(o: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&o.stdout).to_string(),
        String::from_utf8_lossy(&o.stderr).to_string(),
    )
}

/// The one row under `dir`, parsed.
fn row_in(dir: &Path) -> serde_json::Value {
    let mut rows: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("no rows under {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    assert_eq!(rows.len(), 1, "one row under {}: {rows:?}", dir.display());
    serde_json::from_str(&std::fs::read_to_string(rows.remove(0)).unwrap()).unwrap()
}

/// The ledger's first sitting put on a machine of another kernel; the one it
/// was on.
fn elsewhere(ledger: &Path) -> serde_json::Value {
    let head = ledger.join("head.json");
    let mut h: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&head).unwrap()).unwrap();
    let kernel = h["machine"]["kernel"].take();
    h["machine"]["kernel"] = "an earlier one".into();
    std::fs::write(&head, serde_json::to_string_pretty(&h).unwrap()).unwrap();
    kernel
}

/// (workload, arm, quantity) to its sample count.
fn counts(row: &serde_json::Value) -> BTreeMap<(String, String, String), usize> {
    row["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                (
                    m["workload"].as_str().unwrap().to_string(),
                    m["arm"].as_str().unwrap().to_string(),
                    m["quantity"].as_str().unwrap().to_string(),
                ),
                m["samples"].as_array().unwrap().len(),
            )
        })
        .collect()
}

/// A cell's workload, arm and quantity.
fn parts(k: &(String, String, String)) -> (&str, &str, &str) {
    (&k.0, &k.1, &k.2)
}

/// The reps a row says it is without are counted, of each kind of cell a rep
/// can lack, and no other.
#[test]
fn a_rep_is_missing_unless_the_row_says_it_is_without_it() {
    let of = |w: &str, q: &str| (w.to_string(), "supdb".to_string(), q.to_string());
    let rate = "beside-100k reads, tails and bytes read at 10000, rep";
    let kept = "snapshot-hold kept_disk_bytes_per_byte at 10000, rep";
    let left = |cell: &str, arm: &str, reps: &[usize]| {
        let said = reps.iter().map(|r| (arm, format!("{cell} {r}: why")));
        serde_json::json!({ "left_out": said.collect::<Vec<_>>() })
    };
    let cold = |_: &str, arm: &str, reps: &[usize]| {
        let said = reps
            .iter()
            .map(|r| serde_json::json!({"arm": arm, "rep": r}));
        serde_json::json!({ "cold_refused": said.collect::<Vec<_>>() })
    };
    type Says<'a> = &'a dyn Fn(&str, &str, &[usize]) -> serde_json::Value;
    let kinds: [(_, &str, Says); 3] = [
        (of("beside-100k", "p99_us"), rate, &left),
        (of("snapshot-hold", "kept_disk_bytes_per_byte"), kept, &left),
        (of("read-cold", "reads_per_s"), "", &cold),
    ];
    // Beside them, of each workload, a cell no rep is without.
    let mut whole: BTreeMap<_, _> = kinds.iter().map(|(k, ..)| (k.clone(), 2)).collect();
    for (w, q) in [
        ("beside-100k", "updates_per_s"),
        ("beside-10k", "p99_us"),
        ("snapshot-hold", "kept_memory_bytes_per_byte"),
        ("read-cold", "ops"),
    ] {
        whole.insert(of(w, q), 2);
    }
    for (cell, words, says) in &kinds {
        let after = |held: usize, row: serde_json::Value| {
            let mut short = whole.clone();
            short.insert(cell.clone(), held);
            short.retain(|_, n| *n > 0);
            common::count_said(&mut short, &row, &whole, parts);
            short
        };
        assert_eq!(after(1, says(words, "supdb", &[2])), whole, "{cell:?}");
        assert_eq!(after(0, says(words, "supdb", &[1, 2])), whole, "{cell:?}");
        for silent in [serde_json::json!({}), says(words, "lmdb", &[2])] {
            assert_eq!(after(1, silent)[cell], 1, "{cell:?}: lost with no word");
        }
        assert_eq!(after(0, says(words, "supdb", &[1]))[cell], 1, "{cell:?}");
    }
}

/// The one ledger under `out/inflight`.
fn ledger_in(out: &Path) -> PathBuf {
    let dir = out.join("inflight");
    let mut v: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("no ledger under {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(v.len(), 1, "one ledger under {}: {v:?}", dir.display());
    v.remove(0)
}

/// A run cut after its first rep is taken up at its second, and the row
/// it composes is the uninterrupted run's for every arm quantity, with
/// the floors of both sittings and the sitting recorded; the ledger is
/// gone once the row is written.
#[test]
fn a_run_cut_between_reps_is_taken_up_at_the_next_and_composes_the_row() {
    let _alone = alone();
    let base = scratch("between");
    let (out, tmp) = (base.join("out"), base.join("tmp"));
    std::fs::create_dir_all(&tmp).unwrap();
    let cut = run(
        &out,
        &tmp,
        "supdb",
        "2",
        &[("SUPDB_BENCH_STOP_AFTER", "10000-1")],
        &[],
    );
    let (_, err) = text(&cut);
    assert_eq!(cut.status.code(), Some(1), "the cut run fails: {err}");
    assert!(
        err.contains("SUPDB_BENCH_STOP_AFTER: stopped after rep 1 of 10000"),
        "{err}"
    );
    let ledger = ledger_in(&out);
    for f in [
        "head.json",
        "floors-0.json",
        "pass-10000-1-supdb.json",
        "rep-10000-1.json",
    ] {
        assert!(ledger.join(f).exists(), "{f} in the ledger");
    }
    assert!(!ledger.join("pass-10000-2-supdb.json").exists());
    assert!(
        !out.join("quick").exists(),
        "no row banked from a run of no whole rung"
    );

    let taken = resume(&ledger, &tmp, &[]);
    let (_, err) = text(&taken);
    assert!(taken.status.success(), "the resume: {err}");
    assert!(
        err.contains("taken up at rep 2 of 10000, sitting 2"),
        "{err}"
    );
    assert!(
        err.contains("rep 2  supdb"),
        "rep 2 ran in the resumed run: {err}"
    );
    assert!(
        !err.contains("rep 1  supdb"),
        "rep 1 was replayed, not run: {err}"
    );
    assert!(!ledger.exists(), "the ledger goes with the row");
    let row = row_in(&out.join("quick"));
    let r = row["resumptions"]
        .as_array()
        .expect("the sitting is recorded");
    assert_eq!(r.len(), 1);
    assert_eq!(r[0]["size"], 10000);
    assert_eq!(r[0]["rep"], 2);
    assert!(r[0].get("passes_kept").is_none());
    assert!(row.get("killed").is_none());

    // Against the same run in one sitting.
    let plain = base.join("plain");
    let one = run(&plain, &tmp, "supdb", "2", &[], &[]);
    assert!(one.status.success(), "{}", text(&one).1);
    let p = row_in(&plain.join("quick"));
    assert!(
        p.get("resumptions").is_none(),
        "a run in one sitting records none"
    );
    let (mut a, mut b) = (counts(&row), counts(&p));
    // What a rep is without by the machine's doing, the row says.
    common::count_said(&mut a, &row, &b, parts);
    common::count_said(&mut b, &p, &a, parts);
    assert_eq!(
        a.keys().collect::<Vec<_>>(),
        b.keys().collect::<Vec<_>>(),
        "the same quantities"
    );
    for (k, n) in &a {
        if k.1 == "floor" {
            // Two sittings of floors, each a warmup and two reps, against one.
            if k.0 == "page-floor" {
                assert_eq!(
                    (*n, b[k]),
                    (6, 4),
                    "{k:?}: the start floors twice, the reps' floors once"
                );
            } else if k.0 == "wal-floor-rung" {
                assert_eq!((*n, b[k]), (2, 2), "{k:?}: the reps' own, once each");
            } else {
                assert_eq!((*n, b[k]), (4, 2), "{k:?}: floors of both sittings");
            }
        } else {
            assert_eq!((*n, b[k]), (2, 2), "{k:?}: two reps either way");
        }
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// A rep cut between two arms is taken again whole from its first arm,
/// since the arms are interleaved within a rep; with `--resume-passes`
/// the passes it holds are kept and only the rest run.
#[test]
fn a_rep_cut_between_arms_is_taken_again_whole_unless_passes_are_kept() {
    let _alone = alone();
    let base = scratch("within");
    let (out, tmp) = (base.join("out"), base.join("tmp"));
    std::fs::create_dir_all(&tmp).unwrap();
    let cut = run(
        &out,
        &tmp,
        "supdb,lmdb",
        "1",
        &[("SUPDB_BENCH_STOP_AFTER", "10000-1-supdb")],
        &[],
    );
    let (_, err) = text(&cut);
    assert_eq!(cut.status.code(), Some(1), "{err}");
    assert!(
        err.contains("stopped after the pass of supdb at rep 1 of 10000"),
        "{err}"
    );
    let ledger = ledger_in(&out);
    assert!(ledger.join("pass-10000-1-supdb.json").exists());
    assert!(!ledger.join("pass-10000-1-lmdb.json").exists());
    assert!(!ledger.join("rep-10000-1.json").exists(), "the rep is cut");

    // Kept: lmdb runs, supdb is replayed.
    let kept_base = scratch("kept");
    let kept_out = kept_base.join("out");
    std::fs::create_dir_all(&kept_out).unwrap();
    copy_dir(&out, &kept_out);
    let kept = resume(&ledger_in(&kept_out), &tmp, &["--resume-passes"]);
    let (_, err) = text(&kept);
    assert!(kept.status.success(), "{err}");
    assert!(err.contains("rep 1  lmdb"), "lmdb ran: {err}");
    assert!(!err.contains("rep 1  supdb"), "supdb was kept: {err}");
    assert!(!err.contains("taken again whole"), "{err}");
    // Its rep is of two sittings, so it is no row of the series.
    assert!(!kept_out.join("quick").exists());
    let row = row_in(&kept_out.join("passes").join("quick"));
    assert_eq!(row["resumptions"][0]["passes_kept"], true);
    let c = counts(&row);
    assert_eq!(
        c[&("read".into(), "supdb".into(), "reads_per_s_1t".into())],
        1
    );
    assert_eq!(
        c[&("read".into(), "lmdb".into(), "reads_per_s_1t".into())],
        1
    );

    // Whole: both arms run again, in the plan's order.
    let whole = resume(&ledger, &tmp, &[]);
    let (_, err) = text(&whole);
    assert!(whole.status.success(), "{err}");
    assert!(
        err.contains("rep 1 at 10000 was cut after supdb; taken again whole"),
        "{err}"
    );
    let supdb_at = err.find("rep 1  supdb").expect("supdb ran again");
    let lmdb_at = err.find("rep 1  lmdb").expect("lmdb ran");
    assert!(supdb_at < lmdb_at, "supdb first, as the plan orders them");
    let row = row_in(&out.join("quick"));
    let c = counts(&row);
    assert_eq!(
        c[&("read".into(), "supdb".into(), "reads_per_s_1t".into())],
        1
    );
    assert_eq!(
        c[&("read".into(), "lmdb".into(), "reads_per_s_1t".into())],
        1
    );
    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&kept_base);
}

/// A rep runs its arms in the rep's own order (`run::rep_order`): the
/// first in the plan's, and of two arms the second rep the other way, so
/// that neither follows the other's pass in every rep.
#[test]
fn a_rep_runs_its_arms_in_its_own_order() {
    let _alone = alone();
    let base = scratch("order");
    let (out, tmp) = (base.join("out"), base.join("tmp"));
    std::fs::create_dir_all(&tmp).unwrap();
    let o = run(&out, &tmp, "supdb,lmdb", "2", &[], &["--passes", "load"]);
    let (_, err) = text(&o);
    assert!(o.status.success(), "{err}");
    let at = |what: &str| {
        err.find(what)
            .unwrap_or_else(|| panic!("no {what:?} in {err}"))
    };
    assert!(
        at("rep 1  supdb") < at("rep 1  lmdb"),
        "the first rep in the plan's order: {err}"
    );
    assert!(
        at("rep 2  lmdb") < at("rep 2  supdb"),
        "the second rep the other way: {err}"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// A resume is held to the ledger's binary and refuses a plan of its own.
#[test]
fn a_resume_refuses_another_binary_and_a_plan_of_its_own() {
    let _alone = alone();
    let base = scratch("refuse");
    let (out, tmp) = (base.join("out"), base.join("tmp"));
    std::fs::create_dir_all(&tmp).unwrap();
    let cut = run(
        &out,
        &tmp,
        "supdb",
        "1",
        &[("SUPDB_BENCH_STOP_AFTER", "10000-1-supdb")],
        &[],
    );
    assert_eq!(cut.status.code(), Some(1), "{}", text(&cut).1);
    let ledger = ledger_in(&out);
    let with_arms = resume(&ledger, &tmp, &["--arms", "lmdb"]);
    assert_eq!(with_arms.status.code(), Some(2), "{}", text(&with_arms).1);
    assert!(text(&with_arms)
        .1
        .contains("takes its plan from the ledger"));
    let fewer = resume(&ledger, &tmp, &["--reps", "0"]);
    assert_eq!(fewer.status.code(), Some(2), "{}", text(&fewer).1);
    let other_out = resume(&ledger, &tmp, &["--out", "elsewhere"]);
    assert_eq!(other_out.status.code(), Some(2), "{}", text(&other_out).1);
    for flags in [
        &["--passes", "load"][..],
        &["--without", "lag"],
        &["--print-plan"],
    ] {
        let planned = resume(&ledger, &tmp, flags);
        let (_, err) = text(&planned);
        assert_eq!(planned.status.code(), Some(2), "{flags:?}: {err}");
        assert!(err.contains("takes its plan from the ledger"), "{err}");
    }
    // Another binary: the head's stamp, changed by hand.
    let head = ledger.join("head.json");
    let mut h: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&head).unwrap()).unwrap();
    h["sha"] = serde_json::Value::String("0000000deadbeef".into());
    std::fs::write(&head, serde_json::to_string_pretty(&h).unwrap()).unwrap();
    let other = resume(&ledger, &tmp, &[]);
    let (_, err) = text(&other);
    assert_eq!(other.status.code(), Some(1), "{err}");
    assert!(
        err.contains("refused") && err.contains("0000000deadbeef"),
        "{err}"
    );
    assert!(ledger.exists(), "a refused resume leaves the ledger");
    let _ = std::fs::remove_dir_all(&base);
}

/// A pass killed in its own process is a cell of the row: the run goes
/// on to the next arm, the row carries the kill with the phase it fell
/// after, it is written under `killed/` and not beside the series, and
/// the command exits with the kill's status.
#[test]
fn a_killed_pass_is_a_cell_of_the_row_and_the_run_goes_on() {
    let _alone = alone();
    let base = scratch("killed");
    let (out, tmp) = (base.join("out"), base.join("tmp"));
    std::fs::create_dir_all(&tmp).unwrap();
    let o = run(
        &out,
        &tmp,
        "supdb,lmdb",
        "1",
        &[("SUPDB_BENCH_KILL_AFTER", "supdb:load")],
        &[],
    );
    let (stdout, err) = text(&o);
    assert_eq!(o.status.code(), Some(137), "{err}");
    assert!(
        err.contains("supdb           KILLED under the bound after load"),
        "{err}"
    );
    assert!(
        err.contains("rep 1  lmdb"),
        "the run went on to lmdb: {err}"
    );
    assert!(
        err.contains("killed: supdb at rep 1 of 10000 keys after load"),
        "{err}"
    );
    assert!(
        stdout.contains("killed/quick/"),
        "the row's path names killed/: {stdout}"
    );
    assert!(
        !out.join("quick").exists(),
        "nothing beside the series: {err}"
    );
    let row = row_in(&out.join("killed").join("quick"));
    let k = row["killed"].as_array().expect("the kill is in the row");
    assert_eq!(k.len(), 1);
    assert_eq!(k[0]["arm"], "supdb");
    assert_eq!(k[0]["size"], 10000);
    assert_eq!(k[0]["rep"], 1);
    assert_eq!(k[0]["after_phase"], "load");
    let c = counts(&row);
    assert!(c.keys().any(|k| k.1 == "lmdb"), "lmdb's cells are kept");
    assert!(!c.keys().any(|k| k.1 == "supdb"), "the killed arm has none");
    assert!(!out.join("inflight").join("x").exists());
    assert!(
        std::fs::read_dir(out.join("inflight"))
            .map(|d| d.count() == 0)
            .unwrap_or(true),
        "the ledger goes with the row"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// A kill in a rep that is then cut stays the row's when the rep is
/// taken again whole: the retake runs the killed arm again and measures
/// it, and the row carries the kill marked retaken beside those cells,
/// goes under `killed/`, and the command exits with the kill's status.
/// The gate reads the kept kill and fails the row on it, naming it, with
/// no history to judge any cell against.
#[test]
fn a_kill_in_a_rep_cut_and_taken_again_stays_the_rows_and_fails_the_gate() {
    let _alone = alone();
    let base = scratch("retaken");
    let (out, tmp) = (base.join("out"), base.join("tmp"));
    std::fs::create_dir_all(&tmp).unwrap();
    // The first take: supdb killed after its load, the run cut after it,
    // before lmdb, so the rep is cut with a kill in it.
    let cut = run(
        &out,
        &tmp,
        "supdb,lmdb",
        "1",
        &[
            ("SUPDB_BENCH_KILL_AFTER", "supdb:load:1"),
            ("SUPDB_BENCH_STOP_AFTER", "10000-1-supdb"),
        ],
        &[],
    );
    let (_, err) = text(&cut);
    assert_eq!(cut.status.code(), Some(1), "{err}");
    assert!(
        err.contains("supdb           KILLED under the bound after load"),
        "{err}"
    );
    let ledger = ledger_in(&out);
    assert!(ledger.join("kill-10000-1-supdb.json").exists());
    assert!(!ledger.join("rep-10000-1.json").exists(), "the rep is cut");

    // The retake, with nothing to kill it: both arms run and measure.
    let taken = resume(&ledger, &tmp, &[]);
    let (stdout, err) = text(&taken);
    assert!(
        err.contains("rep 1 at 10000 was cut after supdb; taken again whole"),
        "{err}"
    );
    assert!(err.contains("rep 1  supdb"), "supdb ran again: {err}");
    assert!(err.contains("rep 1  lmdb"), "lmdb ran: {err}");
    assert_eq!(taken.status.code(), Some(137), "the kill's status: {err}");
    assert!(
        err.contains(
            "killed: supdb at rep 1 of 10000 keys after load, in a rep cut and taken again"
        ),
        "{err}"
    );
    assert!(stdout.contains("killed/quick/"), "{stdout}");
    assert!(
        !out.join("quick").exists(),
        "nothing beside the series: {err}"
    );
    let killed_dir = out.join("killed").join("quick");
    let row = row_in(&killed_dir);
    let k = row["killed"].as_array().expect("the kill is in the row");
    assert_eq!(k.len(), 1, "{k:?}");
    assert_eq!(k[0]["arm"], "supdb");
    assert_eq!(k[0]["rep"], 1);
    assert_eq!(k[0]["after_phase"], "load");
    assert_eq!(k[0]["retaken"], true);
    let c = counts(&row);
    assert_eq!(
        c[&("read".into(), "supdb".into(), "reads_per_s_1t".into())],
        1
    );
    assert_eq!(
        c[&("read".into(), "lmdb".into(), "reads_per_s_1t".into())],
        1
    );
    assert!(!ledger.exists(), "the ledger goes with the row");

    // The gate, over an empty series: every cell without a band, and the
    // row failed on its kill alone.
    let path = std::fs::read_dir(&killed_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .unwrap();
    // Without a cold read the machine may have refused, on which the gate
    // fails with a code of its own.
    let mut row = row;
    row["cold_refused"] = serde_json::json!([]);
    std::fs::write(&path, serde_json::to_string(&row).unwrap()).unwrap();
    let series = base.join("series");
    std::fs::create_dir_all(&series).unwrap();
    let g = bench()
        .arg("gate")
        .arg(&path)
        .arg("--cut")
        .arg("--runs")
        .arg(&series)
        .output()
        .unwrap();
    let (stdout, err) = text(&g);
    assert_eq!(g.status.code(), Some(1), "the gate fails: {stdout}{err}");
    assert!(
        stdout.contains("not judged: 0 prior rows of this class, the window is 10"),
        "{stdout}"
    );
    assert!(
        stdout.contains(
            "KILLED: 1 pass killed under the bound (supdb at rep 1 of 10000 keys after load, \
             in a rep cut and taken again)"
        ),
        "{stdout}"
    );
    // The same row without its kill, over the same empty series: held to
    // nothing, which is no pass, and answered with a code of its own.
    row["killed"] = serde_json::json!([]);
    let clean = base.join("clean.json");
    std::fs::write(&clean, serde_json::to_string(&row).unwrap()).unwrap();
    let g = bench()
        .arg("gate")
        .arg(&clean)
        .arg("--cut")
        .arg("--runs")
        .arg(&series)
        .output()
        .unwrap();
    let (stdout, err) = text(&g);
    assert_eq!(g.status.code(), Some(3), "not judged is 3: {stdout}{err}");
    assert!(
        stdout.trim_end().lines().last().is_some_and(
            |l| l.starts_with("not judged: 0 prior rows of this class, the window is 10")
        ),
        "{stdout}"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// The passes of the memory pass's own tests, and the seam that kills
/// supdb's in it.
const MEMORY: &[&str] = &["--passes", "load,read,memory"];
const IN_MEMORY: (&str, &str) = ("SUPDB_BENCH_KILL_AFTER", "supdb:memory_read:1");

/// What a row says of a kill in supdb's memory pass at rep 1 of `reps`: the
/// row is the series', every cell the arm's own pass measured is in it with
/// a sample a rep, and the kill is the memory pass's.
fn holds_a_memory_kill(row: &serde_json::Value, reps: usize) {
    assert!(row.get("killed").is_none(), "{:?}", row["killed"]);
    let k = row["memory_killed"].as_array().expect("the kill is told");
    assert_eq!(k.len(), 1, "{k:?}");
    assert_eq!(k[0]["arm"], "supdb");
    assert_eq!(k[0]["rep"], 1);
    assert_eq!(k[0]["after_phase"], "memory_read");
    let c = counts(row);
    let of = |w: &str, arm: &str, q: &str| c.get(&(w.into(), arm.into(), q.into())).copied();
    for arm in ["supdb", "lmdb"] {
        assert_eq!(of("read", arm, "reads_per_s_1t"), Some(reps), "{arm}");
    }
    let held = "anon_peak_bytes_load";
    // Linux alone says a process's anonymous bytes.
    let told = |n: usize| if cfg!(target_os = "linux") { n } else { 0 };
    assert_eq!(of("memory", "lmdb", held).unwrap_or(0), told(reps));
    assert_eq!(of("memory", "supdb", held).unwrap_or(0), told(reps - 1));
}

/// The arguments of a row under a limit, or none where this host has no
/// cgroup v1 memory controller to make one with, as `bound_isolation.rs`
/// says: a hosted runner has none, so the `bench` group makes these kills
/// on a host with v1 and the rule itself is held on every host by `run`'s
/// own test of the row.
fn limited() -> Option<Vec<&'static str>> {
    let of = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let v1 = |l: &str| (l.split(':').nth(1)).is_some_and(|c| c.split(',').any(|c| c == "memory"));
    if !of.lines().any(v1) {
        eprintln!(
            "no cgroup v1 memory controller here; no kill under a limit is made: \
             `bench` makes it on a host with v1, and run.rs holds the rule here"
        );
        return None;
    }
    let mut args = vec!["run", "--scale", "ooc", "--bound", "536870912"];
    args.extend([
        "--bottom",
        "10000",
        "--top",
        "10000",
        "--arms",
        "supdb,lmdb",
    ]);
    Some(args)
}

/// `bench run` with `args`, its rows under `out`.
fn bounded(args: &[&str], out: &Path, tmp: &Path, env: &[(&str, &str)]) -> Output {
    let mut c = bench();
    c.args(args).arg("--out").arg(out).env("TMPDIR", tmp);
    c.envs(env.iter().copied()).output().unwrap()
}

/// Under a limit, a kill in the memory pass is no kill of the arm, whose own
/// pass stood: the row is written beside the series with every cell of it,
/// the command ends well, and both it and the gate say whose kill it was.
#[test]
fn a_kill_in_the_memory_pass_is_the_memory_passes_alone() {
    let _alone = alone();
    let Some(args) = limited() else { return };
    let base = scratch("memory-killed");
    let (out, tmp) = (base.join("out"), base.join("tmp"));
    std::fs::create_dir_all(&tmp).unwrap();
    let args = [&args[..], &["--reps", "1"], MEMORY].concat();
    let o = bounded(&args, &out, &tmp, &[IN_MEMORY]);
    let (stdout, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    let said = "supdb in its memory pass at rep 1 of 10000 keys after its reads";
    assert!(err.contains(said), "{err}");
    let path = stdout.lines().last().unwrap();
    assert!(!path.contains("/killed/"), "{stdout}");
    let row = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    holds_a_memory_kill(&row, 1);
    let series = base.join("series");
    std::fs::create_dir_all(&series).unwrap();
    let g = bench()
        .arg("gate")
        .arg(path)
        .arg("--cut")
        .arg("--runs")
        .arg(&series)
        .output()
        .unwrap();
    let (stdout, err) = text(&g);
    assert_eq!(g.status.code(), Some(3), "not judged: {stdout}{err}");
    assert!(stdout.contains(said), "{stdout}");
    assert!(!stdout.contains("KILLED"), "{stdout}");
    let _ = std::fs::remove_dir_all(&base);
}

/// Under a limit every process of an arm of RocksDB's has one allocator heap,
/// in its own pass and in the one that loads the store a kill ends, and the
/// arms beside it have the heaps their threads are given.
#[test]
fn under_a_limit_rocksdb_has_one_heap() {
    let _alone = alone();
    let Some(mut args) = limited() else { return };
    *args.last_mut().unwrap() = "supdb,rocksdb-tuned-lz4";
    let base = scratch("heaps");
    let (out, tmp) = (base.join("out"), base.join("tmp"));
    std::fs::create_dir_all(&tmp).unwrap();
    let passes = ["--reps", "1", "--passes", "load,recover,read,read-threaded"];
    let o = bounded(&[&args[..], &passes].concat(), &out, &tmp, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o).1);
    let row = row_in(&out.join("passes/ooc"));
    let heaps = |arm: &str| {
        let of = row["measurements"].as_array().unwrap().iter();
        let mut of = of.filter(|m| m["quantity"] == "malloc_heaps" && m["arm"] == arm);
        let m = of
            .next()
            .unwrap_or_else(|| panic!("{arm} says nothing of its heaps"));
        assert_eq!(m["workload"], "bound-start");
        m["samples"][0].as_f64().unwrap()
    };
    assert_eq!(heaps("rocksdb-tuned-lz4"), 1.0);
    assert!(heaps("supdb") > 1.0, "{}", heaps("supdb"));
    let _ = std::fs::remove_dir_all(&base);
}

/// With no limit on the row the same kill is the machine's or somebody's, and
/// fails the row as one of the arm's own pass does.
#[test]
fn a_kill_in_the_memory_pass_with_no_limit_fails_the_row() {
    let _alone = alone();
    let base = scratch("memory-unlimited");
    let (out, tmp) = (base.join("out"), base.join("tmp"));
    std::fs::create_dir_all(&tmp).unwrap();
    let o = run(&out, &tmp, "supdb,lmdb", "1", &[IN_MEMORY], MEMORY);
    let (stdout, err) = text(&o);
    assert_eq!(o.status.code(), Some(137), "{err}");
    let path = stdout.lines().last().unwrap();
    assert!(path.contains("/killed/"), "{stdout}");
    let row: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(row.get("memory_killed").is_none(), "{row}");
    assert_eq!(row["killed"][0]["after_phase"], "memory_read");
    let _ = std::fs::remove_dir_all(&base);
}

/// The memory pass's kill outlives a cut: after its rep, whole in the
/// ledger, and inside it, where the rep is taken again.
#[test]
fn a_kill_in_the_memory_pass_is_kept_across_a_cut() {
    let _alone = alone();
    let Some(args) = limited() else { return };
    for (name, stop, reps, retaken) in [
        ("whole", "10000-1", 2, false),
        ("inside", "10000-1-supdb", 1, true),
    ] {
        let base = scratch(&format!("memory-{name}"));
        let (out, tmp) = (base.join("out"), base.join("tmp"));
        std::fs::create_dir_all(&tmp).unwrap();
        let env = [IN_MEMORY, ("SUPDB_BENCH_STOP_AFTER", stop)];
        let n = reps.to_string();
        let args = [&args[..], &["--reps", &n]].concat();
        let cut = bounded(&args, &out, &tmp, &env);
        assert_eq!(cut.status.code(), Some(1), "{name}: {}", text(&cut).1);
        let taken = resume(&ledger_in(&out), &tmp, &[]);
        assert_eq!(taken.status.code(), Some(0), "{name}: {}", text(&taken).1);
        let row = row_in(&out.join("ooc"));
        let k = &row["memory_killed"][0];
        assert_eq!(k["retaken"].as_bool().unwrap_or(false), retaken, "{name}");
        if retaken {
            let of = |q: &str| ("memory".to_string(), "supdb".to_string(), q.to_string());
            assert_eq!(counts(&row)[&of("anon_peak_bytes_load")], 1);
        } else {
            holds_a_memory_kill(&row, reps);
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// `bench ab` of supdb and lmdb, two reps in fresh processes with no limit.
fn pairing(passes: &str, kill: &str, tmp: &Path) -> Output {
    let mut c = bench();
    c.args([
        "ab",
        "--arms",
        "supdb,lmdb",
        "--size",
        "10000",
        "--reps",
        "2",
    ]);
    c.args([
        "--fresh-process",
        "--pairs",
        "reads_per_s",
        "--passes",
        passes,
    ]);
    c.env("TMPDIR", tmp).env("SUPDB_BENCH_KILL_AFTER", kill);
    c.output().unwrap()
}

/// A pairing under fresh processes loses a killed rep's pair and goes
/// on, and says so with the kill's status.
#[test]
fn a_pairing_loses_a_killed_reps_pair_and_goes_on() {
    let _alone = alone();
    let base = scratch("ab");
    let tmp = base.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let o = pairing("load,read", "supdb:load:1", &tmp);
    let (stdout, err) = text(&o);
    assert_eq!(o.status.code(), Some(137), "{err}");
    assert!(
        err.contains("rep 1/2  supdb KILLED under the bound after load; the rep's pair is lost"),
        "{err}"
    );
    assert!(
        err.contains("1 of 2 reps killed under the bound: rep 1 supdb after load"),
        "{err}"
    );
    assert!(
        stdout.contains("read reads_per_s_1t"),
        "the table is the pairs that ran: {stdout}"
    );
    // The pair printed is named by its rep, the second of the two.
    let pairs: Vec<&str> = stdout.lines().filter(|l| l.starts_with("  rep ")).collect();
    assert!(
        !pairs.is_empty() && pairs.iter().all(|l| l.starts_with("  rep   2 ")),
        "{stdout}"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// With no limit a kill in a pairing's memory pass is the machine's or
/// somebody's, and has the kill's status as a row's does.
#[test]
fn a_pairing_fails_on_a_kill_in_the_memory_pass_with_no_limit() {
    let _alone = alone();
    let base = scratch("ab-memory");
    let tmp = base.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let o = pairing("load,read,memory", "supdb:memory_read:1", &tmp);
    let (_, err) = text(&o);
    assert_eq!(o.status.code(), Some(137), "{err}");
    let said = "1 of 2 reps killed under the bound: rep 1 supdb";
    assert!(err.contains(said), "{err}");
    assert!(!err.contains("its own pass stands"), "{err}");
    let _ = std::fs::remove_dir_all(&base);
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

/// A refused cold cell is its pass's, kept in the ledger beside it: a run
/// cut after a rep whose cell was refused and taken up names that refusal
/// in its row, replayed, beside the one the resumed rep makes, with no
/// sample of either. The cells are handed to the passes
/// (`SUPDB_BENCH_COLD_CELL`), each in a process of its own.
#[test]
fn a_refused_cold_cell_is_replayed_into_the_row_a_resume_writes() {
    let _alone = alone();
    if supdb_bench::run::cold_cache_bytes().is_none() {
        eprintln!("the machine read no last-level cache: no cold cell");
        return;
    }
    let base = scratch("refused");
    let (out, tmp) = (base.join("out"), base.join("tmp"));
    std::fs::create_dir_all(&tmp).unwrap();
    let seam = ("SUPDB_BENCH_COLD_CELL", "refuse");
    let cut = run(
        &out,
        &tmp,
        "supdb",
        "2",
        &[("SUPDB_BENCH_STOP_AFTER", "10000-1"), seam],
        &[],
    );
    let (_, err) = text(&cut);
    assert_eq!(cut.status.code(), Some(1), "the cut run fails: {err}");
    let ledger = ledger_in(&out);
    assert!(ledger.join("refused-10000-1-supdb.json").exists());
    let taken = bench()
        .args(["run", "--resume"])
        .arg(&ledger)
        .env("TMPDIR", &tmp)
        .env(seam.0, seam.1)
        .output()
        .unwrap();
    let (_, err) = text(&taken);
    assert!(taken.status.success(), "the resume: {err}");
    let row = row_in(&out.join("quick"));
    let reps: Vec<u64> = row["cold_refused"]
        .as_array()
        .expect("the refusals are named")
        .iter()
        .map(|r| {
            assert_eq!(r["arm"], "supdb");
            r["rep"].as_u64().unwrap()
        })
        .collect();
    assert_eq!(reps, vec![1, 2], "rep 1's replayed, rep 2's made: {row}");
    assert!(
        !counts(&row).contains_key(&(
            "read-cold".to_string(),
            "supdb".to_string(),
            "reads_per_s".to_string()
        )),
        "no sample of a refused cell"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// A run in one process that is taken up past its warmup makes a round first
/// that nothing records, since the process it goes on in is a new one.
#[test]
fn a_run_taken_up_in_one_process_warms_it_first() {
    let _alone = alone();
    let base = scratch("warm");
    let (out, tmp) = (base.join("out"), base.join("tmp"));
    std::fs::create_dir_all(&tmp).unwrap();
    let begin = |stop: &str| {
        bench()
            .args("run --scale quick --top 10000 --reps 2 --arms supdb --one-process".split(' '))
            .args(["--passes", "load,read", "--out"])
            .arg(&out)
            .env("TMPDIR", &tmp)
            .env("SUPDB_BENCH_STOP_AFTER", stop)
            .output()
            .unwrap()
    };
    // Each round is said with what its load read, by the rung it is at.
    let rounds = |err: &str| -> Vec<String> {
        let of = |l: &str| {
            let (size, rest) = l.split_once("size")?.1.trim().split_once(' ')?;
            let (rep, rate) = rest
                .split_once("a round unrecorded before rep ")?
                .1
                .split_once(" (")?;
            let rate = rate.split_once("load ")?.1.trim().split(' ').next()?;
            (rate.parse::<u64>().ok()? > 0).then(|| format!("{size} before {rep}"))
        };
        err.lines().filter_map(of).collect()
    };
    let cut = begin("10000-1");
    assert_eq!(cut.status.code(), Some(1), "{}", text(&cut).1);
    assert!(!text(&cut).1.contains("a round unrecorded"));
    // The first sitting was on a machine of another kernel.
    let ledger = ledger_in(&out.join("passes"));
    let kernel = elsewhere(&ledger);
    // A second one, cut too, leaves the head the first one's.
    let cut = bench()
        .args(["run", "--resume"])
        .arg(&ledger)
        .args(["--reps", "3"])
        .env("TMPDIR", &tmp)
        .env("SUPDB_BENCH_STOP_AFTER", "10000-2")
        .output()
        .unwrap();
    let (_, err) = text(&cut);
    assert_eq!(cut.status.code(), Some(1), "{err}");
    assert_eq!(rounds(&err), ["10000 before 2"], "{err}");
    let taken = resume(&ledger, &tmp, &["--reps", "3"]);
    let (_, err) = text(&taken);
    assert!(taken.status.success(), "{err}");
    assert_eq!(rounds(&err), ["10000 before 3"], "{err}");
    let row = row_in(&out.join("passes/quick"));
    let read = ("read", "supdb", "reads_per_s_1t");
    let read = (read.0.to_string(), read.1.to_string(), read.2.to_string());
    assert_eq!(counts(&row)[&read], 3, "the round is in no cell");
    assert_eq!(row["asked"]["reps"], 3);
    assert_eq!(row["machine"]["kernel"], "an earlier one");
    assert_eq!(row["resumptions"][0]["machine"]["kernel"], kernel);
    // One cut in its warmup takes it again and needs no other.
    let cut = begin("10000-0-supdb");
    assert_eq!(cut.status.code(), Some(1), "{}", text(&cut).1);
    let taken = resume(&ledger_in(&out.join("passes")), &tmp, &[]);
    let (_, err) = text(&taken);
    assert!(taken.status.success(), "{err}");
    assert!(!err.contains("a round unrecorded"), "{err}");
    // Raised in its reps, every rung is taken up past its warmup, and each
    // has its round.
    let cut = bench()
        .args("run --scale quick --top 30000 --reps 1 --arms supdb --one-process".split(' '))
        .args(["--passes", "load", "--out"])
        .arg(&out)
        .env("TMPDIR", &tmp)
        .env("SUPDB_BENCH_STOP_AFTER", "30000-1")
        .output()
        .unwrap();
    assert_eq!(cut.status.code(), Some(1), "{}", text(&cut).1);
    // The row banked as its first rung ends is of the first sitting's machine.
    let ledger = ledger_in(&out.join("passes"));
    elsewhere(&ledger);
    let _ = std::fs::remove_dir_all(out.join("passes/quick"));
    let cut = bench()
        .args(["run", "--resume"])
        .arg(&ledger)
        .args(["--reps", "2"])
        .env("TMPDIR", &tmp)
        .env("SUPDB_BENCH_STOP_AFTER", "30000-2")
        .output()
        .unwrap();
    let (_, err) = text(&cut);
    assert_eq!(cut.status.code(), Some(1), "{err}");
    assert_eq!(rounds(&err), ["10000 before 2", "30000 before 2"], "{err}");
    let row = row_in(&out.join("passes/quick"));
    assert_eq!(row["machine"]["kernel"], "an earlier one");
    let _ = std::fs::remove_dir_all(&base);
}
