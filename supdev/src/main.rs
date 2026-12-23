//! `supdev`: one command for the work on the tree, a front over its
//! scripts. It defines no check, no group and no measurement: each verb
//! runs the script that does, with the arguments it was given.
//!
//!     supdev setup [GROUP...]            sh scripts/deps.sh, gated on its last line
//!     supdev check dev|ci|main          sh scripts/check.sh, a tier of it
//!     supdev check [GROUP...]            sh scripts/check.sh
//!     supdev check --list                the groups scripts/check.sh names
//!     supdev measure A B SIZE [options]  sh bench/scripts/pair.sh
//!     supdev cells [options]             the suite's `bench cells`
//!
//! `cells` reads and writes no row: it is the suite's own listing of
//! where the engine stands against each comparator, cell by cell, from
//! the rows banked under `bench/runs/` (`bench/src/cells.rs`, the one
//! definition of a cell's verdict), run through cargo in `bench/`, which
//! builds the suite where it is not built.
//!
//! The verdict is the child's: `supdev` exits with its exit. A child that
//! did not run (it is not there or cannot be executed, `sh` could not be
//! started, a signal ended it) is told apart from one that ran and
//! failed, by the words `did not run` and exit 2, which is what the
//! scripts themselves answer where a check did not run. `setup` holds one thing more: a
//! `scripts/deps.sh` that exits 0 without `all deps ready` as its last
//! line has not said the host is ready, and that is exit 1.
//!
//! The tree is the nearest directory at or above the working directory
//! that holds `scripts/check.sh`, or the one `SUPDEV_ROOT` names. The
//! script runs in the working directory `supdev` was started in, and is
//! not handed `RUSTUP_TOOLCHAIN`: each directory's `rust-toolchain.toml`
//! names its compiler.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

const USAGE: &str = "\
usage: supdev setup [GROUP...]            scripts/deps.sh, gated on its `all deps ready` line
       supdev check dev|ci|main          scripts/check.sh, a tier of it
       supdev check [GROUP...]            scripts/check.sh
       supdev check --list                the groups scripts/check.sh names
       supdev measure A B SIZE [options]  bench/scripts/pair.sh
       supdev cells [--scale S] [--counts] the suite's cells against each comparator, from bench/runs";

const DEPS: &str = "scripts/deps.sh";
const CHECK: &str = "scripts/check.sh";
const PAIR: &str = "bench/scripts/pair.sh";

/// What `scripts/deps.sh` ends with where the host is ready.
const READY: &str = "all deps ready";

/// The exit for a script that did not run, and for a call `supdev` could
/// not read: the scripts' own code for a check that did not run.
const DID_NOT_RUN: i32 = 2;

/// How a script ended.
enum Outcome {
    /// It ran, and this is its exit.
    Exited(i32),
    /// It did not run to an exit of its own, and why.
    DidNotRun(String),
}

fn outcome(status: ExitStatus) -> Outcome {
    if let Some(code) = status.code() {
        return Outcome::Exited(code);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return Outcome::DidNotRun(format!("killed by signal {sig}"));
        }
    }
    Outcome::DidNotRun(format!("ended with no exit of its own ({status})"))
}

/// `sh SCRIPT ARGS`, the script's output the caller's own; with `last`,
/// its standard output is passed on line by line and the last line that
/// is not empty is kept there.
fn run(root: &Path, script: &str, args: &[String], last: Option<&mut Vec<u8>>) -> Outcome {
    let path = root.join(script);
    if !path.is_file() {
        return Outcome::DidNotRun(format!("no file {}", path.display()));
    }
    let mut cmd = Command::new("sh");
    cmd.arg(&path).args(args);
    child(cmd, "sh", last)
}

/// The command run to its end, `program` what it is called where it
/// could not be started.
fn child(mut cmd: Command, program: &str, last: Option<&mut Vec<u8>>) -> Outcome {
    // `cargo supdev` comes through rustup's proxy, which names the root's
    // toolchain in RUSTUP_TOOLCHAIN for everything it starts, and that
    // outranks every other directory's rust-toolchain.toml (bench/vendor/v0's,
    // a base tree's).
    cmd.env_remove("RUSTUP_TOOLCHAIN");
    if last.is_some() {
        cmd.stdout(Stdio::piped());
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::DidNotRun(format!("{program} could not be started: {e}")),
    };
    if let (Some(last), Some(out)) = (last, child.stdout.take()) {
        let mut out = BufReader::new(out);
        let mut stdout = std::io::stdout();
        let mut line = Vec::new();
        loop {
            line.clear();
            match out.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {
                    // A reader of ours that went away is no reason to stop
                    // the script: its exit is still the verdict.
                    let _ = stdout.write_all(&line).and_then(|()| stdout.flush());
                    let text = line.trim_ascii();
                    if !text.is_empty() {
                        last.clear();
                        last.extend_from_slice(text);
                    }
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Outcome::DidNotRun(format!("its output could not be read: {e}"));
                }
            }
        }
    }
    match child.wait() {
        Ok(status) => outcome(status),
        Err(e) => Outcome::DidNotRun(format!("it could not be waited for: {e}")),
    }
}

/// The script's verdict as `supdev`'s exit, said on standard error where
/// it is not 0.
fn verdict(script: &str, outcome: Outcome) -> i32 {
    match outcome {
        Outcome::Exited(0) => 0,
        Outcome::Exited(code) => {
            eprintln!("supdev: {script} exited {code}");
            code
        }
        Outcome::DidNotRun(why) => {
            eprintln!("supdev: {script} did not run: {why}");
            DID_NOT_RUN
        }
    }
}

fn setup(root: &Path, args: &[String]) -> i32 {
    let mut last = Vec::new();
    match run(root, DEPS, args, Some(&mut last)) {
        Outcome::Exited(0) if !last.starts_with(READY.as_bytes()) => {
            eprintln!(
                "supdev: {DEPS} exited 0 without `{READY}` as its last line: the host is not known ready"
            );
            1
        }
        outcome => verdict(DEPS, outcome),
    }
}

/// What `cells` runs, as its verdict names it.
const CELLS: &str = "bench cells";

/// `bench cells --runs runs ARGS`, by cargo in `bench/`, where cargo
/// reads the suite's own configuration: the cargo that started `supdev`
/// where one did (`CARGO`), else the one on the path.
fn cells(root: &Path, args: &[String]) -> Outcome {
    let bench = root.join("bench");
    if !bench.join("Cargo.toml").is_file() {
        return Outcome::DidNotRun(format!("no file {}", bench.join("Cargo.toml").display()));
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(&cargo);
    cmd.current_dir(&bench)
        .args(["run", "--quiet", "--release", "--bin", "bench", "--"])
        .args(["cells", "--runs", "runs"])
        .args(args);
    child(cmd, &cargo.to_string_lossy(), None)
}

/// The groups `scripts/check.sh` names: its default set, the words of its
/// `ALL=` line, and every label of its loop's `case`, in the script's
/// order. Read from the script's text, so a group it gains is listed and
/// none is named here.
fn groups(check_sh: &str) -> Result<(Vec<String>, Vec<String>), String> {
    let default: Vec<String> = check_sh
        .lines()
        .find_map(|l| l.strip_prefix("ALL=\"")?.strip_suffix('"'))
        .ok_or("no `ALL=\"...\"` line")?
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let mut lines = check_sh.lines().skip_while(|l| *l != "  case \"$g\" in");
    lines.next().ok_or("no `case \"$g\" in`")?;
    let mut all = Vec::new();
    let mut closed = false;
    for l in lines {
        if l == "  esac" {
            closed = true;
            break;
        }
        // A label of the loop's own case stands at its indent; a case
        // inside a group stands deeper.
        let Some(label) = l.strip_prefix("    ").and_then(|l| l.strip_suffix(')')) else {
            continue;
        };
        if label.starts_with(' ') || label == "*" {
            continue;
        }
        for g in label.split('|').map(str::trim) {
            if g.is_empty() || !g.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
                return Err(format!("a label it cannot read: {l}"));
            }
            all.push(g.to_string());
        }
    }
    if !closed {
        return Err("a `case \"$g\" in` with no `esac`".into());
    }
    if let Some(g) = default.iter().find(|g| !all.contains(g)) {
        return Err(format!("`{g}` is in `ALL` and is no label of the case"));
    }
    if default.is_empty() {
        return Err("an empty `ALL`".into());
    }
    Ok((default, all))
}

fn list(root: &Path) -> i32 {
    let path = root.join(CHECK);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("supdev: {} could not be read: {e}", path.display());
            return DID_NOT_RUN;
        }
    };
    match groups(&text) {
        Ok((default, all)) => {
            println!("default: {}", default.join(" "));
            let rest: Vec<&str> = all
                .iter()
                .filter(|g| !default.contains(g))
                .map(String::as_str)
                .collect();
            println!("by name: {}", rest.join(" "));
            0
        }
        Err(e) => {
            eprintln!("supdev: the groups of {CHECK} could not be read: {e}");
            DID_NOT_RUN
        }
    }
}

/// The tree: `SUPDEV_ROOT`, or the nearest directory at or above the
/// working directory that holds `scripts/check.sh`.
fn root() -> Result<PathBuf, String> {
    if let Some(r) = std::env::var_os("SUPDEV_ROOT") {
        return Ok(PathBuf::from(r));
    }
    let cwd = std::env::current_dir().map_err(|e| format!("no working directory: {e}"))?;
    cwd.ancestors()
        .find(|d| d.join(CHECK).is_file())
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("no {CHECK} at or above {}", cwd.display()))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((verb, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        std::process::exit(DID_NOT_RUN);
    };
    if matches!(verb.as_str(), "help" | "--help" | "-h") {
        println!("{USAGE}");
        return;
    }
    if !matches!(verb.as_str(), "setup" | "check" | "measure" | "cells") {
        eprintln!("supdev: no verb `{verb}`\n{USAGE}");
        std::process::exit(DID_NOT_RUN);
    }
    let root = match root() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("supdev: {verb} did not run: {e}");
            std::process::exit(DID_NOT_RUN);
        }
    };
    let code = match verb.as_str() {
        "setup" => setup(&root, rest),
        "check" if rest == ["--list"] => list(&root),
        "check" => verdict(CHECK, run(&root, CHECK, rest, None)),
        "cells" => verdict(CELLS, cells(&root, rest)),
        _ => verdict(PAIR, run(&root, PAIR, rest, None)),
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::groups;

    const SCRIPT: &str = "ALL=\"build test\"\nfor g in $groups; do\n  case \"$g\" in\n    build)\n      case \"$x\" in\n        all | build)\n          ;;\n      esac\n      ;;\n    test)\n      ;;\n    cross-arm | machine)\n      ;;\n    *)\n      exit 2\n      ;;\n  esac\ndone\n";

    #[test]
    fn the_groups_are_the_scripts_default_line_and_its_cases_labels() {
        let (default, all) = groups(SCRIPT).expect("the script reads");
        assert_eq!(default, ["build", "test"]);
        // Two groups under one label are two, a case inside a group is
        // none, and the catch-all is no group.
        assert_eq!(all, ["build", "test", "cross-arm", "machine"]);
    }

    #[test]
    fn a_script_whose_groups_cannot_be_read_is_refused_by_what_is_missing() {
        let red = |from: &str, to: &str, want: &str| {
            let text = SCRIPT.replace(from, to);
            assert_ne!(text, SCRIPT, "{from}");
            let e = groups(&text).expect_err(want);
            assert!(e.contains(want), "{e}");
        };
        red("ALL=\"build test\"\n", "", "no `ALL=");
        red("ALL=\"build test\"", "ALL=\"\"", "an empty `ALL`");
        red("  case \"$g\" in\n", "", "no `case");
        red("  esac\ndone", "done", "no `esac`");
        red("    test)", "    Test)", "a label it cannot read");
        // A default group the case does not know is a script that would
        // refuse its own default set.
        red(
            "ALL=\"build test\"",
            "ALL=\"build lint\"",
            "`lint` is in `ALL`",
        );
    }

    /// The tree's own script, read as it stands: the reader is held to
    /// the text it is for, whatever groups that names.
    #[test]
    fn the_trees_own_script_reads() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/check.sh");
        let text = std::fs::read_to_string(path).expect("scripts/check.sh reads");
        let (default, all) = groups(&text).expect("its groups read");
        assert!(
            !default.is_empty() && all.len() > default.len(),
            "{default:?} {all:?}"
        );
        // Every label is a group the script runs or refuses by its own
        // words, never the catch-all's: the script's refusal names the
        // group it was given.
        for g in &all {
            assert!(text.contains(&format!("say \"{g}\"")), "{g} has no `say`");
        }
    }
}
