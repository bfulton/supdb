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

/// A pairing by hand is of the tree's own binary, or of one the caller names;
/// its head file has the binary's stamp first; and a second sitting's binary is
/// the first's, wherever the tree has gone since, as are its variables and its
/// options.
#[test]
fn a_pairing_by_hand_is_of_the_trees_binary_or_a_named_one() {
    let dir = scratch("byhand");
    // A tree of its own, whose commits and edits are this test's.
    let tree = dir.join("tree");
    std::fs::create_dir_all(tree.join("bench/scripts")).unwrap();
    std::fs::create_dir_all(tree.join("src")).unwrap();
    // Everything the build reads.
    let sources = [
        "src/lib.rs",
        "Cargo.toml",
        "Cargo.lock",
        ".cargo/config.toml",
        "rust-toolchain.toml",
        "bench/src/lib.rs",
        "bench/Cargo.toml",
        "bench/Cargo.lock",
        "bench/build.rs",
        "bench/.cargo/config.toml",
        "bench/shim/a.c",
        "bench/vendor/b/b.h",
    ];
    for f in sources {
        std::fs::create_dir_all(tree.join(f).parent().unwrap()).unwrap();
        std::fs::write(tree.join(f), "one").unwrap();
    }
    let pair = tree.join("bench/scripts/pair.sh");
    std::fs::copy(script("pair.sh"), &pair).unwrap();
    stub(
        &tree.join("bench/scripts/target.sh"),
        &format!("echo '{}'", dir.join("target").display()),
    );
    let git = |args: &[&str]| {
        let who = [
            "user.name=t",
            "user.email=t@localhost",
            "commit.gpgsign=false",
        ];
        let mut c = Command::new("git");
        c.current_dir(&tree)
            .args(who.iter().flat_map(|w| ["-c", w]));
        let (code, out, err) = said(&c.args(args).output().unwrap());
        assert_eq!(code, Some(0), "{args:?}: {err}");
        out.trim().to_string()
    };
    let commit = || {
        git(&["add", "-A"]);
        git(&["commit", "-qm", "x", "--allow-empty"]);
        git(&["rev-parse", "HEAD"])
    };
    git(&["init", "-q"]);
    let one = commit();
    let head = dir.join("out/a-vs-b-1-head.txt");
    let run = |sha: &str, named: bool, resume: bool| {
        let at = dir.join("target/release/bench");
        let stamp = match sha {
            "" => "exit 2".to_string(),
            _ => format!("echo '{sha} rustc; flags'"),
        };
        let text = format!("case $1 in stamp) {stamp};; *) echo '1 quantities: x';; esac");
        stub(&at, &text);
        let mut c = Command::new("sh");
        c.arg(&pair).args(["a", "b", "1"]);
        c.env("OUT", dir.join("out"));
        c.env_remove("BIN").env_remove("RESUME");
        if named {
            c.env("BIN", &at);
        }
        if resume {
            c.env("RESUME", "1");
        }
        said(&c.output().unwrap())
    };
    let first = || {
        let text = std::fs::read_to_string(&head).unwrap();
        text.lines().next().unwrap().to_string()
    };
    let stamped = |sha: &str| format!("{sha} rustc; flags");
    let refused = |sha: &str, named, resume, why: &str| {
        let (code, _, err) = run(sha, named, resume);
        assert_eq!(code, Some(2), "{sha}: {err}");
        assert!(err.contains(why), "{sha}: {err}");
    };
    let runs = |sha: &str, named, resume| {
        let (code, _, err) = run(sha, named, resume);
        assert_eq!(code, Some(0), "{sha}: {err}");
    };
    let dirty = format!("{one}-dirty");
    refused("0000000", false, false, "is of 0000000");
    refused(&dirty, false, false, "build it, or name it");
    refused("", false, false, "is of no stamp: ");
    assert!(!dir.join("out").exists());
    // One the caller names is what the head file says of it.
    for sha in ["0000000", &dirty] {
        runs(sha, true, false);
        assert_eq!(first(), stamped(sha));
    }
    runs("", true, false);
    assert!(first().starts_with("no stamp: "), "{}", first());
    runs(&one, false, false);
    assert_eq!(first(), stamped(&one));
    // Taken up at a later commit: the first sitting's binary and no other.
    let two = commit();
    assert_ne!(one, two);
    runs(&one, false, true);
    runs(&one, true, true);
    for named in [false, true] {
        refused(&two, named, true, &format!("under way is of {one}"));
    }
    assert_eq!(first(), stamped(&one));
    let resumed = |set: &[&str], more: &[&str]| {
        let mut c = Command::new("sh");
        c.arg(&pair).args(set).args(["a", "b", "1"]).args(more);
        c.env("OUT", dir.join("out")).env("RESUME", "1");
        c.env("BIN", dir.join("target/release/bench"));
        said(&c.output().unwrap())
    };
    runs(&one, true, true);
    assert_eq!(resumed(&[], &[]).0, Some(0));
    for (set, more, why) in [
        (&["X=1"][..], &[][..], "this run \"set: X=1\""),
        (&[], &["--reps", "3"], "this run \"options: --reps 3\""),
    ] {
        let (code, _, err) = resumed(set, more);
        assert_eq!(code, Some(2), "{err}");
        assert!(err.contains(why), "{err}");
    }
    // The other order of the arms under one name, and a head file that is gone.
    let named = std::fs::read_to_string(&head).unwrap();
    std::fs::write(&head, named.replace("arms: a b", "arms: b a")).unwrap();
    refused(&one, true, true, "has \"arms: b a\"");
    std::fs::remove_file(&head).unwrap();
    let table = |sitting: u32| dir.join(format!("out/a-vs-b-1-{sitting}.out"));
    refused(&one, true, true, "1.out has no head file");
    std::fs::remove_file(table(1)).unwrap();
    refused(&one, true, true, "2.out has no head file");
    assert!(!head.exists());
    // Begun again and cut in its first sitting, it has no earlier run's second.
    let at = dir.join("target/release/bench");
    let stamp = stamped(&two);
    let text = format!("case $1 in stamp) echo '{stamp}';; *) exit 1;; esac");
    stub(&at, &text);
    let (code, _, err) = said(
        &Command::new("sh")
            .arg(&pair)
            .args(["a", "b", "1"])
            .env("OUT", dir.join("out"))
            .env("BIN", &at)
            .env_remove("RESUME")
            .output()
            .unwrap(),
    );
    assert_eq!(code, Some(1), "{err}");
    assert_eq!(first(), stamp);
    assert!(!table(2).exists());
    // The tree's own binary beside sources edited since.
    runs(&two, false, false);
    for f in sources {
        std::fs::write(tree.join(f), "two").unwrap();
        refused(&two, false, false, "sources are edited since");
        git(&["checkout", "-q", "--", f]);
    }
    std::fs::write(tree.join(sources[0]), "two").unwrap();
    runs(&two, true, false);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The chart draws the RocksDB the counts are of (`cells::rocksdb_in`), by
/// the row's limit and build, and refuses a row that holds the other alone.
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
    let drawn = |keeps: bool, limit: Option<u64>, arms: &[&str]| {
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
        let row = serde_json::json!({"utc": "u", "rocksdb_keeps": keeps, "measurements": ms,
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
    let (new, old) = (true, false);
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
