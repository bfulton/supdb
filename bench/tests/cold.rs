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
    churn_before_cold, churn_buffer_bytes, churn_caches, churn_contrast, cold_cache_bytes,
    cold_premise_holds, cold_reads, flush_own_caches, sign_test_holds, ColdCell, ColdReads,
    ColdStep, Plan, COLD_ROUND, COLD_ROUNDS,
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
    let sizing = engines::Sizing {
        map_gb: 1,
        keys: size,
        bound: None,
        value: plan.value_size as u64,
        batch: plan.batch as u64,
        key: 16,
        prefix: 0,
    };
    let mut e = engines::open_sized("lmdb-nosync", &root, &sizing).unwrap();
    let km = plan.keymap(size);
    let mut vrng = Rng::new(0xE1);
    let mut kb = [0u8; 16];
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
    let got = read(cold_reads(
        e.as_mut(),
        "lmdb-nosync",
        size,
        &km,
        &plan,
        &mut churn_before_cold,
    ))
    .unwrap_or_else(|err| panic!("the machine's churn: {err}"));
    assert_eq!((got.round, got.rounds), (COLD_ROUND, COLD_ROUNDS));
    assert_eq!(got.reads, COLD_ROUND * COLD_ROUNDS as u64);
    assert_eq!(churn_buffer_bytes(), 0, "a cell gives its buffers back");
    // The cell stands on its pairs: its churned rounds slower than the
    // unchurned ones beside them by the sign test, which is the premise
    // `cold_reads` holds and a stall of one round cannot carry. The mean
    // price of either set is no premise: a host stall of a few
    // milliseconds inside one control round raises the unchurned mean
    // past the cold one with every other pair unchanged
    // (`a_stalled_control_round_leaves_the_cell_standing_on_its_pairs`).
    assert!(cold_premise_holds(got.slower), "{got:?}");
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
        let got = read(cold_reads(
            e.as_mut(),
            "lmdb-nosync",
            size,
            &km,
            &plan,
            &mut disturb,
        ))
        .unwrap_or_else(|err| panic!("a disturbed first attempt: {err}"));
        got.first
            .as_ref()
            .map(|f| f.slower)
            .map(|first| (first, got))
    });
    let (first, got) = rescued.expect("a disturbed first attempt that failed the test");
    assert!(!cold_premise_holds(first));
    assert!(got.slower * 2 > got.rounds);
    // No churn at all: both attempts fail, and the cell is refused by its
    // words, never read.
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
        .map(|_| {
            read(cold_reads(
                e.as_mut(),
                "lmdb-nosync",
                size,
                &km,
                &plan,
                &mut liar,
            ))
        })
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
    assert!(
        !err_is_refusal(&cold_reads(
            e.as_mut(),
            "lmdb-nosync",
            63,
            &km,
            &plan,
            &mut |_| {}
        )),
        "a store too small is an error of the pass, not a refusal"
    );
    drop(e);
    let _ = std::fs::remove_dir_all(&root);
}

/// A cell read, or its refusal's words as the error: what a caller that
/// keeps a refused cell out of its samples is handed either way.
/// A store whose `stall`-th get after it is armed waits `ms`
/// milliseconds, as a vCPU the host takes for that long does: the stall
/// lands inside one timed round and no other.
struct Stalling {
    inner: Box<dyn engines::Engine>,
    armed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ms: u64,
}

impl engines::Engine for Stalling {
    fn name(&self) -> &'static str {
        "stalling"
    }
    fn features(&self) -> engines::Features {
        self.inner.features()
    }
    fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> engines::Res<()> {
        self.inner.write_batch(items)
    }
    fn get(&mut self, key: &[u8]) -> engines::Res<usize> {
        if self.armed.swap(false, std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(self.ms));
        }
        self.inner.get(key)
    }
    fn range(&mut self, from: &[u8], n: usize) -> engines::Res<usize> {
        self.inner.range(from, n)
    }
    fn sync(&mut self) -> engines::Res<()> {
        self.inner.sync()
    }
    fn size_bytes(&self) -> u64 {
        self.inner.size_bytes()
    }
    fn thread_reader(&self) -> engines::Res<engines::ReaderOpener> {
        self.inner.thread_reader()
    }
}

/// The phase the cold cell's test once failed in, made on purpose: one
/// get of one control round held 10 ms, as the host holds a vCPU. The
/// unchurned mean rises past the cold one, 10 ms over the control's
/// 8,192 gets, while every other pair stands as it stood, so the cell is
/// read and stands on its pairs; a test that asked the means for more
/// than the cell holds failed on it. The stall is in every attempt, so the
/// attempt the cell reads holds it whichever that is: the machine may
/// disturb a first attempt past its premise as well, which the cell takes
/// again as it is built to, and a retake is let stand only where that
/// attempt's control shows the machine, its wall past its own CPU by more
/// than the stall (2 of 5 runs beside four threads walking 64 MiB each
/// read their first attempt so, before the stall was every attempt's).
#[test]
fn a_stalled_control_round_leaves_the_cell_standing_on_its_pairs() {
    let _alone = alone();
    if cold_cache_bytes().is_none() {
        eprintln!("the machine read no last-level cache: no cold cell to test");
        return;
    }
    let root = std::env::temp_dir().join(format!("supdb-next-coldstall-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
    let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
    let size = 20_000;
    let armed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut e = Stalling {
        inner: engines::open("lmdb-nosync", &root, 1).unwrap(),
        armed: armed.clone(),
        ms: 10,
    };
    let km = plan.keymap(size);
    let mut vrng = Rng::new(0xE1);
    let mut kb = [0u8; 16];
    let mut batch = Batch::with_capacity(1000, plan.value_size);
    for i in 0..size {
        km.key_into(i, &mut kb);
        batch.push(&kb, payload.get(&mut vrng));
        if batch.len() == 1000 {
            batch.flush(&mut e).unwrap();
        }
    }
    batch.flush(&mut e).unwrap();
    engines::Engine::sync(&mut e).unwrap();
    // The fourth control round of each attempt, and nothing else.
    let mut controls = [0usize; 2];
    let mut before = |step: ColdStep| {
        if let ColdStep::Control(attempt) = step {
            let n = &mut controls[usize::from(attempt)];
            *n += 1;
            if *n == 4 {
                armed.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        churn_before_cold(step);
    };
    // The machine past the stall: a control whose thread was taken off its
    // core with work left (the stall's sleep is its own, never a
    // preemption), or whose wall stands past its own CPU by a stall's 10 ms
    // more than the stall's own sleep. An idle machine's control with the
    // stall stands about 11 ms past its CPU, preempted none (15.1 ms of
    // wall, 4.4 of CPU); one whose thread the four walkers held off its
    // vCPU, 40 ms past, preempted two and three times (49.8 against 9.2).
    let disturbed = |r: &ColdReads| {
        let w = &r.unchurned_window;
        w.preempted > 0 || w.wall_us > w.own_cpu_us + 2 * 10_000
    };
    let cell = cold_reads(&mut e, "lmdb-nosync", size, &km, &plan, &mut before)
        .unwrap_or_else(|err| panic!("a cell with one stalled control round: {err}"));
    let got = match cell {
        ColdCell::Read(got) => got,
        ColdCell::Refused(r) => {
            // The test's premise is a machine that disturbs one attempt at
            // most: where it disturbed both, the refusal is the cell's
            // right answer and no verdict on it.
            let first = r
                .last
                .first
                .as_deref()
                .expect("a refusal holds its first attempt");
            assert!(
                !(disturbed(first) && disturbed(&r.last)),
                "the machine disturbed both attempts past the stall: no verdict on the cell \
                 (first attempt's control: {}; second's: {})",
                first.unchurned_window,
                r.last.unchurned_window
            );
            panic!("a cell with one stalled control round: {}", r.words);
        }
    };
    // A first attempt taken again is the machine's, never the stall's.
    if let Some(f) = &got.first {
        assert!(
            disturbed(f),
            "taken again with no disturbance past the stall's: {got:?}"
        );
    }
    assert!(cold_premise_holds(got.slower), "{got:?}");
    // The stall is the control's: its mean is past the cold one's.
    assert!(got.unchurned_ns > got.cold_ns, "{got:?}");
    assert!(got.unchurned_window.wall_us >= 10_000, "{got:?}");
    drop(e);
    let _ = std::fs::remove_dir_all(&root);
}

fn read(cell: Result<ColdCell, String>) -> Result<ColdReads, String> {
    match cell? {
        ColdCell::Read(got) => Ok(got),
        ColdCell::Refused(r) => Err(r.words),
    }
}

/// Whether `cold_reads` refused the cell, as against reading it or failing.
fn err_is_refusal(cell: &Result<ColdCell, String>) -> bool {
    matches!(cell, Ok(ColdCell::Refused(_)))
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

/// The one row under `dir`.
fn only_row(dir: &Path) -> supdb_bench::row::Row {
    serde_json::from_str(&std::fs::read_to_string(only_in(dir)).unwrap()).unwrap()
}

/// The cold reads' samples in the one row under `dir`, by arm.
fn cold_samples(dir: &Path) -> std::collections::BTreeMap<String, Vec<f64>> {
    let row: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(only_in(dir)).unwrap()).unwrap();
    row["measurements"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["workload"] == "read-cold" && m["quantity"] != "ops")
        .map(|m| {
            // Beside the phase's operations (`ops`), its one quantity.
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
    (
        of("ns a get cold") || of("refused, no sample"),
        of("left out"),
    )
}

/// The two lines a run prints for the cell, as `run` formats them, each
/// read for what it is and neither for the other.
#[test]
fn a_cold_cell_left_out_is_not_read_as_one_that_ran() {
    let ran = "coldread supdb 10000: 412 ns a get cold, 301 unchurned, cold slower in 31 of 32 rounds of 256 gets";
    let left = "coldread supdb 10000: left out, the machine read no last-level cache";
    let refused = "coldread supdb 10000: refused, no sample: supdb at 10000: the cold reads ...";
    assert_eq!(cold_lines(ran, "supdb", 10000), (true, false));
    assert_eq!(cold_lines(refused, "supdb", 10000), (true, false));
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
    // Each arm's cell, each rep: a sample, or refused by the premise and
    // named in the row with its counts, which the host's placement can
    // earn (`run::cold_reads`); what the two let through is held by the
    // seam's run, the churn's own test and the gate's every-rep rule.
    let row = only_row(&out.join("passes").join("quick"));
    let cold = cold_samples(&out.join("passes").join("quick"));
    if has {
        for arm in &arms {
            let s = cold.get(*arm).cloned().unwrap_or_default();
            assert!(s.iter().all(|v| v.is_finite() && *v > 0.0), "{arm}: {s:?}");
            let refused: Vec<_> = row.cold_refused.iter().filter(|r| r.arm == *arm).collect();
            for r in &refused {
                assert!(r.words.contains("cannot say its reads were cold"), "{r:?}");
                assert!(
                    r.slower * 2 <= r.rounds || !cold_premise_holds(r.slower),
                    "{r:?}"
                );
            }
            assert_eq!(
                s.len() + refused.len(),
                2,
                "{arm}: a sample or a refusal a rep: {s:?}, {refused:?}"
            );
        }
    } else {
        assert!(cold.is_empty() && row.cold_refused.is_empty(), "{cold:?}");
    }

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
    // A pair is a rep both arms read; a rep with a refusal pairs nothing.
    let refused = err
        .lines()
        .filter(|l| l.contains("refused, no sample"))
        .count();
    assert!(
        stdout.contains("read-cold reads_per_s") == has || (has && refused >= 2),
        "the table's cold reads: {stdout}\n{err}"
    );

    // A run that leaves them out.
    let none = base.join("none");
    let o = run(&none, "load");
    assert!(o.status.success(), "{}", text(&o).1);
    assert!(cold_samples(&none.join("passes").join("quick")).is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

/// The churn evicts memory of no store's: a ring of the harness's own
/// memory chased warm and chased again after the churn, round by round,
/// reads the slower after it by the sign test (`run::churn_contrast`). A
/// churn broken outright would read every cold cell refused, which leaves
/// a run green; this is what says the churn is the one at fault.
#[test]
fn the_churn_makes_memory_of_no_stores_cold() {
    let _alone = alone();
    if cold_cache_bytes().is_none() {
        eprintln!("the machine read no last-level cache: no churn to test");
        return;
    }
    let got = churn_contrast(CHURN_TEST_ROUNDS);
    eprintln!(
        "churn contrast: slower in {} of {}, {:.0} ns a step warm, {:.0} after the churn",
        got.slower, got.rounds, got.warm_ns, got.cold_ns
    );
    assert!(
        sign_test_holds(got.slower, got.rounds),
        "the churn made the harness's own memory slower in {} of {} rounds, {:.0} ns a step \
         against {:.0} warm: it does not evict",
        got.slower,
        got.rounds,
        got.cold_ns,
        got.warm_ns
    );
    assert_eq!(churn_buffer_bytes(), 0, "the churn's buffers given back");
}

/// The churn test's rounds (`the_churn_makes_memory_of_no_stores_cold`).
const CHURN_TEST_ROUNDS: usize = COLD_ROUNDS;

/// What a row does with a refused cold cell, on any host: the pass is
/// handed its cell (`SUPDB_BENCH_COLD_CELL`), and a refused one leaves no
/// sample, is named in the row with its counts, and ends nothing; a read
/// one is a sample. Refused in some reps, the gate reads the host's;
/// refused in every rep, the store's (`gate::every_rep_refused`).
#[test]
fn a_refused_cold_cell_is_named_and_left_out_and_the_run_goes_on() {
    let _alone = alone();
    if cold_cache_bytes().is_none() {
        eprintln!("the machine read no last-level cache: no cold cell to hand a pass");
        return;
    }
    let base = std::env::temp_dir().join(format!("supdb-next-coldseam-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let tmp = base.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let arms = "supdb,lmdb-nosync";
    let run = |out: &Path, mode: &str| -> Output {
        bench()
            .args([
                "run", "--scale", "quick", "--top", "10000", "--reps", "2", "--arms",
            ])
            .arg(arms)
            .args(["--passes", "load,read-cold", "--out"])
            .arg(out)
            .env("TMPDIR", &tmp)
            .env("SUPDB_BENCH_COLD_CELL", mode)
            .output()
            .unwrap()
    };
    // By turns: each arm's warmup refused, its first rep read, its second
    // refused.
    let out = base.join("alternate");
    let o = run(&out, "alternate");
    let (_, err) = text(&o);
    assert!(o.status.success(), "a refusal ends no run: {err}");
    let dir = out.join("passes").join("quick");
    let row = only_row(&dir);
    let cold = cold_samples(&dir);
    for arm in arms.split(',') {
        assert_eq!(
            cold.get(arm).map(Vec::len),
            Some(1),
            "{arm}: the read rep alone: {cold:?}"
        );
        let named: Vec<_> = row.cold_refused.iter().filter(|r| r.arm == arm).collect();
        assert_eq!(named.len(), 1, "{arm}: {named:?}");
        let r = named[0];
        assert_eq!((r.size, r.rep, r.rounds), (10_000, 2, COLD_ROUNDS), "{r:?}");
        assert_eq!((r.first_slower, r.slower), (0, 0), "{r:?}");
        assert!(r.words.contains("SUPDB_BENCH_COLD_CELL"), "{r:?}");
        assert!(
            err.contains(&format!("coldread {arm} 10000: refused, no sample")),
            "{err}"
        );
    }
    assert!(supdb_bench::gate::every_rep_refused(&row).is_empty());

    // Every cell refused: no sample, both reps named, and the gate's rule.
    let out = base.join("refuse");
    let o = run(&out, "refuse");
    let (_, err) = text(&o);
    assert!(o.status.success(), "{err}");
    let dir = out.join("passes").join("quick");
    let row = only_row(&dir);
    assert!(cold_samples(&dir).is_empty());
    assert_eq!(row.cold_refused.len(), 4, "{:?}", row.cold_refused);
    let mut every = supdb_bench::gate::every_rep_refused(&row);
    every.sort();
    assert_eq!(
        every,
        vec![
            ("lmdb-nosync".to_string(), 10_000),
            ("supdb".to_string(), 10_000)
        ]
    );
    let _ = std::fs::remove_dir_all(&base);
}
