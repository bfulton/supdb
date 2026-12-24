//! `bench long` end to end over small stores: each workload's run is one,
//! read from the row it wrote. The runs are processes of their own, as a
//! sitting's are.

use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(feature = "lmdb")]
use supdb_bench::bound::{Bound, Want};
use supdb_bench::long::{self, LongRow};
use supdb_bench::{moves, run};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("supdb-long-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn bench(args: &[&str], dir: &Path) -> (Option<i32>, String, String) {
    killed(args, dir, "")
}

/// `bench`, whose run is killed where `at` says (`run::KILL_AFTER`), as its
/// limit would.
fn killed(args: &[&str], dir: &Path, at: &str) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_bench"))
        .arg("long")
        .args(args)
        .env("TMPDIR", dir)
        .envs((!at.is_empty()).then_some((run::KILL_AFTER, at)))
        .output()
        .unwrap();
    let said = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code(), said(&out.stdout), said(&out.stderr))
}

/// The row a sitting wrote, by the path it printed.
fn row_at(stdout: &str) -> (PathBuf, LongRow) {
    let path = PathBuf::from(stdout.lines().next().expect("a path"));
    let row = long::read(&path).unwrap();
    (path, row)
}

/// Every workload over the engine and a comparator: a line of every second,
/// the engine's counts beside it, and what was owed at the end; a second
/// sitting's runs after the first's, and none of another shape.
#[test]
fn every_workload_is_a_line_by_the_second() {
    let dir = Dir::new("lines");
    let out = dir.0.join("runs");
    let out = out.to_str().unwrap();
    let base = [
        "--size", "20000", "--secs", "2", "--runs", "1", "--out", out,
    ];
    let (code, stdout, err) = bench(&[&base[..], &["--arms", "supdb,lmdb"]].concat(), &dir.0);
    assert_eq!(code, Some(0), "{err}");
    let (path, row) = row_at(&stdout);
    assert!(path.starts_with(dir.0.join("runs/long")));
    assert_eq!(row.runs.len(), 8, "four workloads of two arms");
    for r in &row.runs {
        let l = &r.line;
        let of = format!("{} {}", r.arm, r.workload);
        assert!(l.ops.len() >= 2 && l.asked.ops() > 0, "{of}");
        assert_eq!(l.slowest_us.len(), l.ops.len(), "{of}");
        assert!(l.asked.written() > 0, "{of} writes");
        for (name, read) in l.marks.iter().chain(&l.standing) {
            assert_eq!(read.len(), l.ops.len() + 1, "{of} {name}");
        }
        assert_eq!(l.marks.is_empty(), r.arm == "lmdb", "{of}");
        assert!(r.end.bytes_on_disk > 20_000 * 50, "{of}");
        // The mixes insert what the suite's count inserts and no more
        // (`run::tests::past_its_count_a_mix_inserts_no_new_key`).
        assert!(r.end.bytes_on_disk < 20_000 * 116 * 40, "{of}");
    }
    let at = path.to_str().unwrap();
    assert_eq!(row.idle_bytes.len(), 1);
    // Taken up, a row runs what it lacks and nothing it has.
    let again = ["--size", "20000", "--secs", "2", "--row", at];
    let more = ["--workloads", "updates-uniform", "--arms", "supdb"];
    let args = [&again[..], &more[..], &["--runs", "2"]].concat();
    let (code, _, err) = bench(&args, &dir.0);
    assert_eq!(code, Some(0), "{err}");
    let row = long::read(&path).unwrap();
    assert_eq!((row.runs.len(), row.runs[8].run), (9, 2), "a second run");
    let (code, _, err) = bench(&["--size", "30000", "--secs", "2", "--row", at], &dir.0);
    assert_eq!(code, Some(2));
    assert!(err.contains("the row is of 20000 keys"), "{err}");
    // Its figures and its table.
    let figures = dir.0.join("figures");
    let (code, table, err) = bench(
        &["--show", at, "--figures", figures.to_str().unwrap()],
        &dir.0,
    );
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(
        table
            .matches("| updates-uniform | a crash of the machine | supdb |")
            .count(),
        2
    );
    for w in &long::WORKLOADS[..4] {
        let svg = std::fs::read_to_string(figures.join(format!("long-{w}.svg"))).unwrap();
        assert!(svg.contains("LMDB") && svg.ends_with("</svg>\n"), "{w}");
    }
}

/// A sitting goes on past an arm that cannot run, and the row says which and
/// why though nothing ran after it; one that ran nothing fails, and leaves
/// its row.
#[test]
fn an_arm_that_cannot_run_is_in_the_row_with_why() {
    let dir = Dir::new("left-out");
    let out = dir.0.join("runs");
    let base = [
        "--size",
        "20000",
        "--secs",
        "1",
        "--runs",
        "1",
        "--out",
        out.to_str().unwrap(),
    ];
    let left = |row: &LongRow| -> Vec<(String, String)> {
        let of = |l: &(String, String, String)| (l.0.clone(), l.1.clone());
        row.left_out.iter().map(of).collect()
    };
    // FASTER takes values of a hundred bytes alone, and its turn is the last.
    let more = ["--arms", "supdb,faster", "--workloads", "updates-uniform"];
    let args = [&base[..], &more[..], &["--value-size", "1024"]].concat();
    let (code, stdout, err) = bench(&args, &dir.0);
    assert_eq!(code, Some(0), "{err}");
    let (_, row) = row_at(&stdout);
    let faster = |w: &str| vec![("faster".to_string(), w.to_string())];
    assert_eq!((row.runs.len(), left(&row)), (1, faster("updates-uniform")));
    assert!(row.left_out[0].2.contains("100-byte values"), "{row:?}");
    let more = ["--arms", "faster", "--workloads", "mix100s-E"];
    let (code, stdout, err) = bench(&[&base[..], &more[..]].concat(), &dir.0);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("no run was made"), "{err}");
    let (_, row) = row_at(&stdout);
    assert_eq!((row.runs.len(), left(&row)), (0, faster("mix100s-E")));
    assert_eq!(row.idle_bytes.len(), 1);
}

/// A sitting an arm fails in has said where its row is, and the row holds the
/// runs before it: here a held layout no partition takes, after the default.
/// An arm this build cannot open is refused before the first run.
#[test]
fn a_sitting_that_fails_leaves_the_runs_it_made() {
    let dir = Dir::new("fails");
    let out = dir.0.join("runs");
    let args = [
        "--size",
        "60000",
        "--value-size",
        "1024",
        "--secs",
        "1",
        "--runs",
        "1",
        "--out",
        out.to_str().unwrap(),
        "--workloads",
        "moves",
        "--no-limit",
        "--arms",
    ];
    for (of, made) in [("supdb,supdb-zstrideforced", 1), ("supdb,supdb-cipher", 0)] {
        let (code, stdout, err) = bench(&[&args[..], &[of]].concat(), &dir.0);
        assert_eq!(code, Some(2), "{err}");
        let (_, row) = row_at(&stdout);
        let arms: Vec<&str> = row.runs.iter().map(|r| r.arm.as_str()).collect();
        assert_eq!(arms, vec!["supdb"; made], "{err}");
    }
}

/// One run under a limit at a time on a machine, which a second is refused for.
static LIMITED: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Whether this host has cgroup v1's memory controller to make a limit with
/// (`tests/bound_isolation.rs`): one of v2 is bounded by whoever starts a run,
/// and there these tests say that they made none.
fn v1_memory_controller() -> bool {
    let of = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let v1 = |l: &str| (l.split(':').nth(1)).is_some_and(|c| c.split(',').any(|c| c == "memory"));
    of.lines().any(v1)
}

/// The moving store under its limit: each phase began with its memory read,
/// the grown one was read back from the disk, and the kernel's count of the
/// group's kills is there to be read. The store is LMDB's, which holds next to
/// nothing of its own, so that no engine's memory decides what the test reads.
#[cfg(feature = "lmdb")]
#[test]
fn the_moving_store_outgrows_its_limit() {
    if !v1_memory_controller() {
        eprintln!("no cgroup v1 memory controller here: the store is not moved under a limit");
        return;
    }
    let _alone = LIMITED.lock().unwrap_or_else(|e| e.into_inner());
    let dir = Dir::new("limited");
    let out = dir.0.join("runs");
    let args = [
        "--workloads",
        "moves",
        "--arms",
        "lmdb",
        "--size",
        "2400000",
    ];
    let more = [
        "--bound",
        "268435456",
        "--secs",
        "1",
        "--runs",
        "1",
        "--out",
    ];
    let args = [&args[..], &more[..], &[out.to_str().unwrap()]].concat();
    let (code, stdout, err) = bench(&args, &dir.0);
    assert_eq!(code, Some(0), "{err}");
    let (_, row) = row_at(&stdout);
    let l = &row.runs[0].line;
    assert_eq!(l.phases.len(), 7);
    for p in &l.phases {
        assert!(p.memory.is_some_and(|m| m.charge > 0), "{}", p.name);
    }
    assert!(l.phases[2].files > 268435456, "{}", l.phases[2].files);
    // The count a run's kill is told by is there to be read.
    let run = Bound::enter(256 << 20, Want::Limit).unwrap();
    let pass = run.pass(1).unwrap();
    assert_eq!(pass.bound().memory_kills(), Some(0));
    let back = l.refaulted_bytes().unwrap();
    assert!(back[2] > 0 && back[0] <= l.phases[1].files, "{back:?}");
    assert!(stdout.contains("What each phase read back in"), "{stdout}");
}

/// A run that is killed is in the row with what it had finished, and one
/// killed as its engine settles keeps the line of its pass.
#[test]
fn a_killed_run_says_what_it_had_finished() {
    let dir = Dir::new("killed");
    // Each sitting in a directory of its own, so that several run at once:
    // the ten seconds each counts its device idle are most of the test.
    let sitting = |of: &str, args: &[&str], at: &str| {
        let own = dir.0.join(of);
        std::fs::create_dir_all(&own).unwrap();
        let out = own.join("runs");
        let base = ["--secs", "1", "--runs", "1", "--arms", "supdb"];
        let args = [&base[..], &["--out", out.to_str().unwrap()], args].concat();
        killed(&args, &own, at)
    };
    let updates = ["--workloads", "updates-uniform", "--size", "20000"];
    let moving = ["--workloads", "moves", "--size", "60000"];
    std::thread::scope(|s| {
        for (w, past, seconds, begun) in [
            (&updates, "load", 0, false),
            (&updates, "read-through", 0, false),
            (&updates, "pass", 1, true),
            (&moving, "grow", 0, true),
        ] {
            let sitting = &sitting;
            s.spawn(move || {
                let args = [&w[..], &["--no-limit"]].concat();
                let (code, stdout, err) = sitting(past, &args, &format!("supdb:{past}:1"));
                assert_eq!(code, Some(137), "{past}: {err}");
                let (_, row) = row_at(&stdout);
                let r = &row.runs[0];
                assert!(r.killed && r.killed_past.as_deref() == Some(past), "{err}");
                assert_eq!(r.line.ops.len(), seconds, "{past}");
                assert_eq!(r.killed_after.is_some(), begun, "{past}");
                assert!(err.contains("killed under its limit"), "{err}");
                let through = err.contains("after its store was read through");
                assert_eq!(through, past == "read-through", "{err}");
                assert_eq!(r.killed_holding, None, "with no limit there is no group");
            });
        }
        // Another run's kill is not this one's.
        s.spawn(|| {
            let (code, _, err) = sitting("another", &updates, "supdb:load:2");
            assert_eq!(code, Some(0), "{err}");
        });
    });
    if !v1_memory_controller() {
        eprintln!("no cgroup v1 memory controller here: no run was made under a limit");
        return;
    }
    let _alone = LIMITED.lock().unwrap_or_else(|e| e.into_inner());
    let limit = ["--bound", "268435456"];
    let args = [&updates[..], &limit].concat();
    let (code, stdout, err) = sitting("limited", &args, "supdb:pass:1");
    assert_eq!(code, Some(137), "{err}");
    let r = &row_at(&stdout).1.runs[0];
    let h = r.killed_holding.expect("what its group held");
    // Its own bytes alone: the page cache may be all the device's.
    assert!(h.own > 1 << 20 && h.own + h.cache <= 256 << 20, "{h:?}");
    assert!(err.contains(", last seen holding "), "{err}");
    // The line began and ended with its memory read.
    assert!(r.line.memory_start.is_some_and(|m| m.charge > 0));
    assert!(r.line.memory.is_some_and(|m| m.charge > 0));
    // One that dies in its load is seen before it does.
    let args = ["--workloads", "updates-uniform", "--size", "1000000"];
    let args = [&args[..], &limit].concat();
    let (code, stdout, err) = sitting("in-load", &args, "supdb:load:1");
    assert_eq!(code, Some(137), "{err}");
    let r = &row_at(&stdout).1.runs[0];
    assert!(r.killed_holding.is_some_and(|h| h.own > 1 << 20), "{r:?}");
}

/// A run under a limit carries the room the groups above its own had left as
/// it began, one that is killed too, and a sitting says where that is less
/// than the limit. Where this host has cgroup v1's memory controller to make
/// the group above with (`tests/bound_isolation.rs`).
#[test]
fn a_run_says_what_room_the_groups_above_it_had() {
    struct Above(PathBuf);
    impl Drop for Above {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir(&self.0);
        }
    }
    let of = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let v1 = |l: &str| {
        let mut l = l.splitn(3, ':').skip(1);
        let memory = l.next()?.split(',').any(|c| c == "memory");
        l.next().filter(|_| memory).map(str::to_string)
    };
    let Some(own) = of.lines().find_map(v1) else {
        eprintln!("no cgroup v1 memory controller here: no group was made above a run");
        return;
    };
    let above = Path::new("/sys/fs/cgroup/memory")
        .join(own.trim_start_matches('/'))
        .join(format!("supdb-long-above-{}", std::process::id()));
    if let Err(e) = std::fs::create_dir(&above) {
        eprintln!("{}: {e}: no group was made above a run", above.display());
        return;
    }
    let above = Above(above);
    let dir = Dir::new("room");
    let bound: u64 = 256 << 20;
    // A group above with more room than the limit, and one with less.
    for (limit, at) in [
        (2 * bound, ""),
        (2 * bound, "supdb:pass:1"),
        (bound - 4096, ""),
    ] {
        std::fs::write(above.0.join("memory.limit_in_bytes"), limit.to_string()).unwrap();
        let out = Command::new("sh")
            .arg("-c")
            .arg("echo $$ > \"$0\"/cgroup.procs && exec \"$@\"")
            .arg(&above.0)
            .arg(env!("CARGO_BIN_EXE_bench"))
            .args(["long", "--arms", "supdb", "--workloads", "updates-uniform"])
            .args(["--size", "20000", "--secs", "1", "--runs", "1"])
            .args(["--bound", &bound.to_string(), "--out"])
            .arg(dir.0.join("runs"))
            .env("TMPDIR", &dir.0)
            .envs((!at.is_empty()).then_some((run::KILL_AFTER, at)))
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        let r = &row_at(&String::from_utf8_lossy(&out.stdout)).1.runs[0];
        assert_eq!(r.killed, !at.is_empty(), "{err}");
        let room = r.room_above.expect("a limited group above");
        assert!(room > 0 && room < limit, "{room} of {limit}");
        assert_eq!(err.contains("began with"), limit < bound, "{err}");
    }
}

/// A number that is none is refused, and never the default in its place. No
/// sitting begins: the last flag is one that is refused too.
#[test]
fn a_flag_that_is_no_number_is_refused() {
    let dir = Dir::new("flags");
    let refused = |flags: &[&str], said: &str| {
        let args = [&["--secs", "0", "--arms", "supdb"], flags].concat();
        let (code, _, err) = bench(&args, &dir.0);
        assert_eq!(code, Some(2), "{flags:?}");
        let first = err.lines().next().unwrap_or("");
        assert!(first.contains(said), "{flags:?}: {first}");
    };
    refused(
        &["--bound", "276MiB"],
        "takes a number of bytes, not \"276MiB\"",
    );
    refused(&["--bound"], "--bound takes a number of bytes");
    refused(&["--bound", "1000000"], "is below the");
    refused(&["--bound", "289406977"], "whole number of mebibytes");
    refused(&["--workloads", "moves"], "outgrows its limit");
    refused(&["--workload", "moves"], "bench long: takes no --workload");
    let shown = ["--show", "row.json", "--bogus"];
    let (code, _, err) = bench(&shown, &dir.0);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.starts_with("bench long: takes no --bogus"), "{err}");
    refused(&["--arms", "lmdb"], "--arms is given twice");
    refused(&["--workloads", "moves", "--no-limit"], "--secs 0");
    for flag in ["--size", "--value-size", "--runs", "--every"] {
        for flags in [&[flag, "1e6"][..], &[flag, "-1"], &[flag]] {
            refused(flags, &format!("{flag} takes a whole number"));
        }
    }
    for flag in ["--runs", "--every"] {
        refused(
            &[flag, "4294967297"],
            &format!("{flag} takes a whole number"),
        );
    }
    // With each of them a number, the refusal is the seconds'.
    let good = [
        "--bound",
        "289406976",
        "--size",
        "20_000",
        "--value-size",
        "100",
        "--runs",
        "1",
        "--every",
        "1",
    ];
    refused(&good, "--secs 0");
}

/// The moving store under the default and each layout held: seven phases of
/// the same keys, each layout serving what its name says, and the sum.
#[test]
fn the_moving_store_is_the_same_for_every_layout() {
    let dir = Dir::new("moves");
    let out = dir.0.join("runs");
    let (code, stdout, err) = bench(
        &[
            "--workloads",
            "moves",
            "--no-limit",
            "--size",
            "600000",
            "--secs",
            "1",
            "--runs",
            "1",
            "--out",
            out.to_str().unwrap(),
        ],
        &dir.0,
    );
    assert_eq!(code, Some(0), "{err}");
    let (path, row) = row_at(&stdout);
    let arms: Vec<&str> = row.runs.iter().map(|r| r.arm.as_str()).collect();
    assert_eq!(arms, moves::ARMS);
    // Eleven twelfths of the keys inserted, and as many deleted.
    for r in &row.runs {
        assert_eq!(r.line.phases.len(), 7, "{}", r.arm);
        assert_eq!(r.line.asked.written(), 1_100_000, "{}", r.arm);
        assert!(moves::rates(r).iter().all(|(_, n)| *n > 0.0), "{}", r.arm);
        // What answered, by the engine's counts over the whole pass.
        let all = |name: &str| r.line.moved(name).unwrap().iter().sum::<u64>();
        let (form, stride) = (all("form_reads"), all("stride_reads"));
        let scans = all("form_scans");
        let answered = (form > stride, stride > 0, scans > 0);
        match r.arm.as_str() {
            "supdb" => {}
            "supdb-nozpages" => assert_eq!((form, scans), (0, 0)),
            "supdb-zstrideforced" => assert!(answered.1 && answered.2, "{answered:?}"),
            _ => assert_eq!(answered, (true, false, true), "{}", r.arm),
        }
    }
    assert_eq!(moves::against_default(&row).len(), 4);
    let figures = dir.0.join("figures");
    let (path, to) = (path.to_str().unwrap(), figures.to_str().unwrap());
    let (code, _, err) = bench(&["--show", path, "--figures", to], &dir.0);
    assert_eq!(code, Some(0), "{err}");
    let svg = std::fs::read_to_string(figures.join("long-moves.svg")).unwrap();
    assert!(svg.contains("the stride form") && svg.ends_with("</svg>\n"));
}

/// A held layout that no partition takes is no run of the row: values too
/// long for a second form leave every partition raw.
#[test]
fn a_held_layout_no_partition_takes_is_refused() {
    let dir = Dir::new("declined");
    let args = "--workloads moves --no-limit --arms supdb-zstrideforced --value-size 1024 \
                --size 60000 --secs 1 --runs 1 --out";
    let args: Vec<&str> = args.split_whitespace().chain(dir.0.to_str()).collect();
    let (code, _, err) = bench(&args, &dir.0);
    assert_eq!(code, Some(2), "{err}");
    let why = "the form is forced and none of ";
    assert!(err.contains(why), "{err}");
}
