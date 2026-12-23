//! Each verb held to its child's verdict, with stand-in children: a tree
//! made for the test whose scripts are a line or two of shell, handed to
//! the binary by `SUPDEV_ROOT`. Nothing here runs a script of the real
//! tree.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The verbs with the script each runs.
const VERBS: [(&str, &str); 3] = [
    ("setup", "scripts/deps.sh"),
    ("check", "scripts/check.sh"),
    ("measure", "bench/scripts/pair.sh"),
];

/// What a `scripts/deps.sh` that found the host ready ends with.
const READY: &str = "echo 'all deps ready: rust node'";

/// A tree of stand-ins, removed when the test is done with it.
struct Tree(PathBuf);

impl Tree {
    fn new(name: &str) -> Tree {
        let dir = std::env::temp_dir().join(format!("supdev-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the tree's directory");
        Tree(dir)
    }

    /// The stand-in for `script`, its body shell.
    fn script(&self, script: &str, body: &str) -> &Tree {
        let path = self.0.join(script);
        std::fs::create_dir_all(path.parent().expect("a script under a directory"))
            .expect("the script's directory");
        std::fs::write(path, format!("{body}\n")).expect("the script");
        self
    }

    fn run(&self, args: &[&str]) -> Ran {
        ran(Command::new(env!("CARGO_BIN_EXE_supdev"))
            .args(args)
            .env("SUPDEV_ROOT", &self.0))
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Ran {
    code: Option<i32>,
    out: String,
    err: String,
}

fn ran(cmd: &mut Command) -> Ran {
    let Output {
        status,
        stdout,
        stderr,
    } = cmd.output().expect("supdev starts");
    Ran {
        code: status.code(),
        out: String::from_utf8(stdout).expect("its output is text"),
        err: String::from_utf8(stderr).expect("its errors are text"),
    }
}

/// The body of a stand-in for `verb` that ends as `end` says, after the
/// line `setup` gates on where the verb is `setup`: so that an exit that
/// is not 0 is read as the child's with the line there too.
fn ending(verb: &str, end: &str) -> String {
    if verb == "setup" {
        format!("{READY}\n{end}")
    } else {
        end.to_string()
    }
}

#[test]
fn a_child_that_exits_0_is_a_pass_and_was_handed_the_arguments_unchanged() {
    for (verb, script) in VERBS {
        let tree = Tree::new(&format!("zero-{verb}"));
        tree.script(
            script,
            &format!("printf '<%s>\\n' \"$@\"\n{}", ending(verb, "exit 0")),
        );
        let r = tree.run(&[verb, "lmdb", "a b", "--reps", "", "X=1"]);
        assert_eq!(r.code, Some(0), "{verb}: {}", r.err);
        assert!(
            r.out.starts_with("<lmdb>\n<a b>\n<--reps>\n<>\n<X=1>\n"),
            "{verb}: {}",
            r.out
        );
        assert_eq!(r.err, "", "{verb}");
    }
}

/// `cargo supdev` comes through rustup's proxy, which names the root's
/// toolchain in `RUSTUP_TOOLCHAIN` for whatever it starts.
#[test]
fn a_child_is_not_handed_the_toolchain_cargos_proxy_chose() {
    let refuse =
        "[ -z \"${RUSTUP_TOOLCHAIN:-}\" ] || { echo \"handed $RUSTUP_TOOLCHAIN\" >&2; exit 7; }";
    for (verb, script) in VERBS {
        let tree = Tree::new(&format!("toolchain-{verb}"));
        tree.script(script, &format!("{refuse}\n{}", ending(verb, "exit 0")));
        let r = ran(Command::new(env!("CARGO_BIN_EXE_supdev"))
            .arg(verb)
            .env("SUPDEV_ROOT", &tree.0)
            .env("RUSTUP_TOOLCHAIN", "1.0.0-none"));
        assert_eq!(r.code, Some(0), "{verb}: {}", r.err);
    }
}

#[test]
fn a_child_that_exits_nonzero_is_its_own_exit_and_is_said_to_have_run() {
    for (verb, script) in VERBS {
        for code in [1, 2, 3, 137] {
            let tree = Tree::new(&format!("nonzero-{verb}-{code}"));
            tree.script(script, &ending(verb, &format!("exit {code}")));
            let r = tree.run(&[verb]);
            assert_eq!(r.code, Some(code), "{verb}: {}", r.err);
            assert!(
                r.err.contains(&format!("{script} exited {code}")),
                "{verb}: {}",
                r.err
            );
            assert!(!r.err.contains("did not run"), "{verb}: {}", r.err);
        }
    }
    // A `scripts/deps.sh` that failed before its line failed by its own
    // exit: the line is asked of a child that exited 0 and of no other.
    let tree = Tree::new("nonzero-setup-no-line");
    tree.script("scripts/deps.sh", "echo 'unknown group: x' >&2\nexit 2");
    let r = tree.run(&["setup", "x"]);
    assert_eq!(r.code, Some(2), "{}", r.err);
    assert!(r.err.contains("scripts/deps.sh exited 2"), "{}", r.err);
}

#[test]
fn a_child_that_is_absent_did_not_run() {
    for (verb, script) in VERBS {
        // The tree stands, with the other verbs' scripts in it, each a
        // pass: the absent one is the one asked for.
        let tree = Tree::new(&format!("absent-{verb}"));
        for (v, s) in VERBS {
            if s != script {
                tree.script(s, &ending(v, "exit 0"));
            }
        }
        let r = tree.run(&[verb]);
        assert_eq!(r.code, Some(2), "{verb}: {}", r.err);
        assert!(
            r.err.contains(&format!("{script} did not run: no file ")),
            "{verb}: {}",
            r.err
        );
        assert!(!r.err.contains("exited"), "{verb}: {}", r.err);
    }
}

#[test]
fn a_child_killed_by_a_signal_did_not_run() {
    for (verb, script) in VERBS {
        for (name, number) in [("KILL", 9), ("TERM", 15)] {
            let tree = Tree::new(&format!("signal-{verb}-{name}"));
            // After the line `setup` gates on, so that the line alone is
            // no pass; and with a pass after it that is never reached.
            tree.script(
                script,
                &ending(verb, &format!("kill -{name} $$\nsleep 5\nexit 0")),
            );
            let r = tree.run(&[verb]);
            assert_eq!(r.code, Some(2), "{verb} {name}: {}", r.err);
            assert!(
                r.err
                    .contains(&format!("{script} did not run: killed by signal {number}")),
                "{verb} {name}: {}",
                r.err
            );
            assert!(!r.err.contains("exited"), "{verb} {name}: {}", r.err);
        }
    }
}

#[test]
fn a_setup_that_exits_0_without_its_line_is_no_pass() {
    // No line, the line with more after it, the line inside a longer one,
    // and the line on standard error: none is a `scripts/deps.sh` that
    // ended by saying the host is ready.
    for (name, body) in [
        ("none", "echo '== rust =='\nexit 0".to_string()),
        ("silent", "exit 0".to_string()),
        (
            "not-last",
            format!("{READY}\necho 'unknown group: x'\nexit 0"),
        ),
        (
            "inside",
            "echo 'not all deps ready: rust'\nexit 0".to_string(),
        ),
        ("stderr", format!("{READY} >&2\nexit 0")),
    ] {
        let tree = Tree::new(&format!("setup-{name}"));
        tree.script("scripts/deps.sh", &body);
        let r = tree.run(&["setup"]);
        assert_eq!(r.code, Some(1), "{name}: {}", r.err);
        assert!(
            r.err
                .contains("scripts/deps.sh exited 0 without `all deps ready` as its last line"),
            "{name}: {}",
            r.err
        );
    }
}

#[test]
fn a_setup_passes_its_childs_output_on_and_reads_the_line_through_blank_ones() {
    let tree = Tree::new("setup-line");
    tree.script(
        "scripts/deps.sh",
        &format!("echo '== rust =='\necho\n{READY}\necho\nexit 0"),
    );
    let r = tree.run(&["setup", "rust", "node"]);
    assert_eq!(r.code, Some(0), "{}", r.err);
    assert_eq!(r.out, "== rust ==\n\nall deps ready: rust node\n\n");
}

/// The other two verbs gate on no line: `setup`'s is `setup`'s alone.
#[test]
fn a_check_and_a_measure_gate_on_their_childs_exit_alone() {
    for (verb, script) in &VERBS[1..] {
        let tree = Tree::new(&format!("no-line-{verb}"));
        tree.script(script, "exit 0");
        let r = tree.run(&[verb]);
        assert_eq!(r.code, Some(0), "{verb}: {}", r.err);
    }
}

#[test]
fn the_groups_listed_are_read_from_the_script_and_the_script_is_not_run() {
    let tree = Tree::new("list");
    tree.script(
        "scripts/check.sh",
        "echo ran; exit 9\nALL=\"one two\"\n  case \"$g\" in\n    one)\n    two)\n    three | four)\n    *)\n  esac",
    );
    let r = tree.run(&["check", "--list"]);
    assert_eq!(r.code, Some(0), "{}", r.err);
    assert_eq!(r.out, "default: one two\nby name: three four\n");
    // A script with no groups to read is a list that did not run.
    tree.script("scripts/check.sh", "exit 0");
    let r = tree.run(&["check", "--list"]);
    assert_eq!(r.code, Some(2), "{}", r.err);
    assert!(
        r.err
            .contains("the groups of scripts/check.sh could not be read"),
        "{}",
        r.err
    );
}

/// With no `SUPDEV_ROOT` the tree is found from the working directory,
/// and the child runs in the directory the command was started in.
#[test]
fn the_tree_is_the_nearest_above_the_working_directory() {
    let tree = Tree::new("walk");
    tree.script("scripts/check.sh", "pwd -P\nexit 4");
    let below = tree.0.join("bench/src");
    std::fs::create_dir_all(&below).expect("a directory below the root");
    let supdev = |dir: &Path| {
        ran(Command::new(env!("CARGO_BIN_EXE_supdev"))
            .arg("check")
            .current_dir(dir)
            .env_remove("SUPDEV_ROOT"))
    };
    let r = supdev(&below);
    assert_eq!(r.code, Some(4), "{}", r.err);
    let real = std::fs::canonicalize(&below).expect("the directory resolves");
    assert_eq!(r.out.trim_end(), real.to_str().expect("a path of text"));
    // And where no tree stands above, the verb did not run.
    std::fs::remove_file(tree.0.join("scripts/check.sh")).expect("the script is removed");
    let r = supdev(&below);
    assert_eq!(r.code, Some(2), "{}", r.err);
    assert!(
        r.err
            .contains("check did not run: no scripts/check.sh at or above"),
        "{}",
        r.err
    );
}

/// A stand-in for cargo, which `cells` runs by the name `CARGO` gives:
/// a file of shell, executable or not.
fn cargo(tree: &Tree, body: &str, mode: u32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = tree.0.join("cargo-stand-in");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("the stand-in");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("its mode");
    path
}

/// A tree with a suite in it, as far as `cells` looks.
fn suite(name: &str) -> Tree {
    let tree = Tree::new(name);
    tree.script("scripts/check.sh", "exit 0");
    tree.script("bench/Cargo.toml", "");
    tree
}

fn cells(tree: &Tree, cargo: &Path, args: &[&str]) -> Ran {
    ran(Command::new(env!("CARGO_BIN_EXE_supdev"))
        .arg("cells")
        .args(args)
        .env("SUPDEV_ROOT", &tree.0)
        .env("CARGO", cargo))
}

#[test]
fn cells_is_the_suites_own_command_run_in_the_suites_directory() {
    let tree = suite("cells-zero");
    let stand_in = cargo(&tree, "pwd -P\nprintf '<%s>\\n' \"$@\"\nexit 0", 0o755);
    let r = cells(&tree, &stand_in, &["--scale", "quick", "--counts"]);
    assert_eq!(r.code, Some(0), "{}", r.err);
    let bench = std::fs::canonicalize(tree.0.join("bench")).expect("the suite's directory");
    assert_eq!(
        r.out,
        format!(
            "{}\n<run>\n<--quiet>\n<--release>\n<--bin>\n<bench>\n<-->\n<cells>\n<--runs>\n<runs>\n\
             <--scale>\n<quick>\n<--counts>\n",
            bench.display()
        )
    );
    assert_eq!(r.err, "");
}

#[test]
fn cells_exits_as_its_child_does_and_says_which_did_not_run() {
    let tree = suite("cells-verdicts");
    for code in [1, 2, 101] {
        let r = cells(&tree, &cargo(&tree, &format!("exit {code}"), 0o755), &[]);
        assert_eq!(r.code, Some(code), "{}", r.err);
        assert!(
            r.err.contains(&format!("bench cells exited {code}")),
            "{}",
            r.err
        );
        assert!(!r.err.contains("did not run"), "{}", r.err);
    }
    // Killed by a signal, with a pass after it that is never reached.
    let r = cells(
        &tree,
        &cargo(&tree, "kill -KILL $$\nsleep 5\nexit 0", 0o755),
        &[],
    );
    assert_eq!(r.code, Some(2), "{}", r.err);
    assert!(
        r.err
            .contains("bench cells did not run: killed by signal 9"),
        "{}",
        r.err
    );
    // Not executable: a file that would pass if it were run.
    let r = cells(&tree, &cargo(&tree, "exit 0", 0o644), &[]);
    assert_eq!(r.code, Some(2), "{}", r.err);
    assert!(
        r.err.contains("bench cells did not run: ") && r.err.contains("could not be started"),
        "{}",
        r.err
    );
    // Absent.
    let r = cells(&tree, &tree.0.join("no-cargo"), &[]);
    assert_eq!(r.code, Some(2), "{}", r.err);
    assert!(
        r.err.contains("bench cells did not run: ") && r.err.contains("could not be started"),
        "{}",
        r.err
    );
    // And a tree with no suite in it, the stand-in a pass that is not run.
    let bare = Tree::new("cells-no-suite");
    bare.script("scripts/check.sh", "exit 0");
    let r = cells(&bare, &cargo(&bare, "echo ran\nexit 0", 0o755), &[]);
    assert_eq!(r.code, Some(2), "{}", r.err);
    assert!(
        r.err.contains("bench cells did not run: no file ") && r.out.is_empty(),
        "{}",
        r.err
    );
}

#[test]
fn a_call_with_no_verb_or_an_unknown_one_runs_nothing() {
    let tree = Tree::new("verbs");
    for (verb, script) in VERBS {
        tree.script(script, &ending(verb, "echo ran\nexit 0"));
    }
    for args in [&[][..], &["checks"], &["cells-of"], &["--list"]] {
        let r = tree.run(args);
        assert_eq!(r.code, Some(2), "{args:?}: {}", r.err);
        assert!(r.err.contains("usage: supdev setup"), "{args:?}: {}", r.err);
        assert!(!r.out.contains("ran"), "{args:?}: {}", r.out);
    }
    let r = tree.run(&["help"]);
    assert_eq!(r.code, Some(0));
    assert!(r.out.contains("usage: supdev setup"), "{}", r.out);
}
