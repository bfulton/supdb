//! `bench long` end to end over small stores: each workload's run is one,
//! read from the row it wrote. The runs are processes of their own, as a
//! sitting's are.

use std::path::{Path, PathBuf};
use std::process::Command;
use supdb_bench::long::{self, LongRow};
use supdb_bench::moves;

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
    let out = Command::new(env!("CARGO_BIN_EXE_bench"))
        .arg("long")
        .args(args)
        .env("TMPDIR", dir)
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
        // The mixes insert what the suite's count inserts and no more, so
        // the store does not follow the rate.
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
    assert_eq!(table.matches("| updates-uniform | supdb |").count(), 2);
    for w in &long::WORKLOADS[..4] {
        let svg = std::fs::read_to_string(figures.join(format!("long-{w}.svg"))).unwrap();
        assert!(svg.contains("LMDB") && svg.ends_with("</svg>\n"), "{w}");
    }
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
    let args = "--workloads moves --arms supdb-zstrideforced --value-size 1024 \
                --size 60000 --secs 1 --runs 1 --out";
    let args: Vec<&str> = args.split_whitespace().chain(dir.0.to_str()).collect();
    let (code, _, err) = bench(&args, &dir.0);
    assert_eq!(code, Some(2), "{err}");
    let why = "the form is forced and none of ";
    assert!(err.contains(why), "{err}");
}
