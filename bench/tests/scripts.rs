//! The suite's shell and Python scripts over stubs of what they run: what
//! each refuses, says and puts back, with no store made.
#![cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("supdb-scripts-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn stub(at: &Path, text: &str) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(at, format!("#!/bin/sh\n{text}\n")).unwrap();
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn script(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("scripts")
        .join(name)
}

fn said(o: &Output) -> (Option<i32>, String, String) {
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (o.status.code(), text(&o.stdout), text(&o.stderr))
}

/// A bounded roster refuses a binary of no commit, whose stamp is a line of
/// the build and one of the LMDB it links, before it runs a pass.
#[test]
fn a_bounded_roster_refuses_a_binary_of_no_commit() {
    let dir = scratch("ooc");
    for stamp in ["abc1234-dirty", "unknown"] {
        let ran = dir.join("ran");
        stub(
            &dir.join("release/bench"),
            &format!(
                "[ \"$1\" = stamp ] || {{ touch '{}'; exit 9; }}\necho '{stamp} rustc 1; x'\necho 'LMDB 0.9.70'",
                ran.display()
            ),
        );
        let out = Command::new("sh")
            .arg(script("ooc.sh"))
            .arg("1073741824")
            .env("CARGO_TARGET_DIR", &dir)
            .env_remove("OOC_DIRTY")
            .output()
            .unwrap();
        let (code, _, err) = said(&out);
        assert_eq!(code, Some(2), "{stamp}: {err}");
        assert!(
            err.contains("refused") && err.contains(&format!("stamped {stamp};")),
            "{err}"
        );
        assert!(!ran.exists(), "{stamp}: a pass ran");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A bounded run called from any directory makes its room by the suite's own
/// script, refuses to run where that failed, and hands on what became of the
/// run: a kill is 137, and a run that banked no rung is 1, its own 0 included.
#[test]
fn a_bounded_run_makes_room_and_hands_on_its_end() {
    let dir = scratch("ooc-end");
    let scripts = dir.join("bench/scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::copy(script("ooc.sh"), scripts.join("ooc.sh")).unwrap();
    stub(
        &scripts.join("target.sh"),
        &format!("echo '{}'", dir.display()),
    );
    let (room, ran) = (dir.join("room"), dir.join("ran"));
    let banked = "echo 'banked rungs through 1'";
    for (room_ends, says, ends, want) in [
        (0, banked, 0, 0),
        (0, ":", 137, 137),
        (0, ":", 0, 1),
        (0, banked, 3, 1),
        (1, banked, 0, 2),
    ] {
        let _ = std::fs::remove_file(&room);
        let _ = std::fs::remove_file(&ran);
        stub(
            &scripts.join("room.sh"),
            &format!("echo \"$1\" > '{}'; exit {room_ends}", room.display()),
        );
        stub(
            &dir.join("release/bench"),
            &format!(
                "[ \"$1\" = stamp ] && {{ echo 'abc1234 rustc 1; x'; exit 0; }}\ntouch '{}'\n{says}\nexit {ends}",
                ran.display()
            ),
        );
        let out = Command::new("sh")
            .arg("bench/scripts/ooc.sh")
            .arg("1073741824")
            .current_dir(&dir)
            .output()
            .unwrap();
        let (code, _, err) = said(&out);
        assert_eq!(code, Some(want), "{says}, exit {ends}: {err}");
        let read_back = std::fs::read_to_string(&room).unwrap_or_default();
        assert!(read_back.trim_end().ends_with("release/bench"), "{err}");
        assert_eq!(ran.exists(), room_ends == 0, "{err}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Two builds paired: a quantity a round of either did not measure is named
/// with the rounds that did, one that is zero in the first build is shown,
/// and a pairing of nothing is a failure.
#[test]
fn a_pairing_of_two_builds_says_what_it_could_not_pair() {
    let dir = scratch("pair");
    let of = |quantities: &[(&str, f64)]| {
        let each: Vec<String> = quantities
            .iter()
            .map(|(q, v)| {
                format!(r#"{{"arm":"a","workload":"w","quantity":"{q}","size":1,"samples":[{v}]}}"#)
            })
            .collect();
        format!(r#"{{"measurements":[{}]}}"#, each.join(","))
    };
    // The row's directory is what follows `--out`; a build's second row may
    // differ from its first.
    let build = |name: &str, first: &str, then: &str| {
        let at = dir.join(name);
        stub(
            &at,
            &format!(
                "while [ \"$1\" != --out ]; do shift; done\nmkdir -p \"$2/quick\"\n\
                 if [ -e '{0}.ran' ]; then r='{then}'; else r='{first}'; fi\ntouch '{0}.ran'\n\
                 printf '%s' \"$r\" > \"$2/quick/row.json\"",
                at.display()
            ),
        );
        at
    };
    let pair = |a: &Path, b: &Path| {
        let out = Command::new("python3")
            .arg(script("pair_builds.py"))
            .args([a, b])
            .arg("1")
            .env("ROUNDS", "2")
            .output()
            .unwrap();
        said(&out)
    };
    let whole = of(&[("rate", 2.0), ("tail", 4.0), ("count", 0.0)]);
    let a = build("a", &whole, &whole);
    let b = build(
        "b",
        &of(&[("rate", 3.0), ("tail", 4.0), ("count", 7.0)]),
        &of(&[("rate", 3.0), ("count", 7.0)]),
    );
    let (code, out, err) = pair(&a, &b);
    assert_eq!(code, Some(0), "{err}");
    let line = |q: &str| {
        let of: Vec<&str> = out.lines().filter(|l| l.contains(q)).collect();
        assert_eq!(of.len(), 1, "{q}: {out}");
        of[0].split_whitespace().collect::<Vec<_>>().join(" ")
    };
    assert_eq!(line("a w rate"), "a w rate 1.500 2 of 2 1.500 1.500");
    assert_eq!(
        line("a w tail"),
        "a w tail not paired: in 2 of 2 rounds of A and 1 of B"
    );
    assert_eq!(line("a w count"), "a w count 0 in A, 7 in B 2 of 2 - -");
    let c = build("c", &of(&[("other", 1.0)]), &of(&[("other", 1.0)]));
    let (code, _, err) = pair(&a, &c);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("no quantity is in every round"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A build with a release of LMDB that a signal stops puts the lock file it
/// patched back.
#[test]
fn a_stopped_build_of_a_release_puts_the_lock_file_back() {
    for (signal, code) in [("TERM", 143), ("INT", 130)] {
        let dir = scratch(&format!("lmdb-{signal}"));
        let (bin, bench) = (dir.join("bin"), dir.join("bench"));
        let at = bench.join("scripts/lmdb-release.sh");
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::copy(script("lmdb-release.sh"), &at).unwrap();
        std::fs::write(bench.join("Cargo.lock"), "committed\n").unwrap();
        let lib = dir.join("crate/lmdb/libraries/liblmdb");
        std::fs::create_dir_all(&lib).unwrap();
        stub(
            &bin.join("cargo"),
            &format!(
                "case \"$1\" in\nmetadata) echo '{{\"packages\":[{{\"name\":\"lmdb-master-sys\",\
                 \"manifest_path\":\"{}/crate/Cargo.toml\"}}]}}' ;;\n\
                 build) echo patched > Cargo.lock; kill -{signal} $PPID ;;\nesac",
                dir.display()
            ),
        );
        stub(
            &bin.join("curl"),
            "while [ \"$1\" != -o ]; do shift; done\necho '#define MDB_VERSION_MAJOR 1' > \"$2\"",
        );
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let out = Command::new("sh")
            .arg(&at)
            .arg("1.0.2")
            .env("PATH", path)
            .output()
            .unwrap();
        let lock = std::fs::read_to_string(bench.join("Cargo.lock")).unwrap();
        let (got, _, err) = said(&out);
        assert_eq!(
            (lock.as_str(), got),
            ("committed\n", Some(code)),
            "{signal}: {err}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A pairing by hand is of the tree's own binary, or of one the caller names,
/// and its head file has the binary's stamp first.
#[test]
fn a_pairing_by_hand_is_of_the_trees_binary_or_a_named_one() {
    let dir = scratch("byhand");
    let head = Command::new("git").args(["rev-parse", "HEAD"]).output();
    let head = said(&head.unwrap()).1.trim().to_string();
    let run = |sha: &str, named: bool| {
        let at = dir.join("target/release/bench");
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        stub(
            &at,
            &format!(
                "case $1 in stamp) echo '{sha} rustc; flags';; *) echo '1 quantities: x';; esac"
            ),
        );
        let mut c = Command::new("sh");
        c.arg(script("pair.sh")).args(["a", "b", "1"]);
        c.env("OUT", dir.join("out"));
        c.env("CARGO_TARGET_DIR", dir.join("target"));
        c.env_remove("BIN");
        if named {
            c.env("BIN", &at);
        }
        let out = said(&c.output().unwrap());
        let _ = std::fs::remove_file(&at);
        out
    };
    let first = || {
        let text = std::fs::read_to_string(dir.join("out/a-vs-b-1-head.txt")).unwrap();
        text.lines().next().unwrap().to_string()
    };
    let (code, _, err) = run("0000000", false);
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("is of 0000000"), "{err}");
    assert!(!dir.join("out").exists());
    for (sha, named) in [(head.as_str(), false), ("0000000", true)] {
        let (code, _, err) = run(sha, named);
        assert_eq!(code, Some(0), "{err}");
        assert_eq!(first(), format!("{sha} rustc; flags"));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The chart draws the RocksDB the counts are of (`cells::rocksdb_in`), by
/// the row's limit and day, and refuses a row that holds the other alone.
#[test]
fn the_chart_draws_the_rocksdb_that_stands() {
    let dir = scratch("charts");
    // What it draws with, which reading a row does not touch.
    let stubs = "import sys\n\
         from unittest.mock import MagicMock\n\
         for m in ('', '.pyplot', '.colors', '.lines', '.patches', '.ticker'):\n\
         \x20   sys.modules['matplotlib' + m] = MagicMock()\n\
         sys.path.insert(0, sys.argv[1])\n\
         import charts\n\
         row, _, _ = charts.load_row(sys.argv[2])\n\
         print(row['_arms'].get(('RocksDB', 'durable')), row['_arms'].get(('RocksDB', 'buffered')))\n";
    let run = dir.join("run.py");
    std::fs::write(&run, stubs).unwrap();
    let drawn = |utc: &str, limit: Option<u64>, arms: &[&str]| {
        let ms: Vec<_> = (arms.iter())
            .map(|a| {
                let g = if a.contains("nosync") {
                    "buffered"
                } else {
                    "durable"
                };
                serde_json::json!({"arm": a, "guarantee": g, "workload": "read", "size": 10_000,
                    "quantity": "reads_per_s_1t", "unit": "op/s", "samples": [1.0, 1.0, 1.0]})
            })
            .collect();
        let row = serde_json::json!({"utc": utc, "measurements": ms,
            "machine": {"mem_limit_bytes": limit}});
        let at = dir.join("row.json");
        std::fs::write(&at, row.to_string()).unwrap();
        let out = Command::new("python3")
            .arg(&run)
            .arg(script(""))
            .arg(&at)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .output()
            .unwrap();
        said(&out)
    };
    let (new, old) = ("20261225T000000Z", "20261224T045043Z");
    let (keeps, flushes) = ("rocksdb-tuned-memtable", "rocksdb-tuned");
    let nosync = ["rocksdb-tuned-nosync-memtable", "rocksdb-tuned-nosync"];
    let all = [keeps, flushes, nosync[0], nosync[1]];
    let two = |a: &str, b: &str| (Some(0), format!("{a} {b}\n"), String::new());
    assert_eq!(drawn(new, None, &all), two(keeps, nosync[0]));
    assert_eq!(drawn(new, Some(1 << 30), &all), two(flushes, nosync[1]));
    assert_eq!(drawn(old, None, &all), two(flushes, nosync[1]));
    assert_eq!(drawn(new, None, &["lmdb"]), two("None", "None"));
    let (code, _, err) = drawn(new, None, &[keeps, nosync[1]]);
    assert_eq!(code, Some(1), "{err}");
    let why = format!("holds {} and not {}, which stands", nosync[1], nosync[0]);
    assert!(err.contains(&why), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}
