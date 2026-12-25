//! `bench run` measures and writes a row; `bench machine` prints the host as
//! a row would record it.

use std::path::{Path, PathBuf};
use supdb_bench::bound::{Bound, Want};
use supdb_bench::ledger::{self, Ledger};
use supdb_bench::workload::KeyShape;
use supdb_bench::{
    cells, duet, engines, env, figures, gate, line, long, long_figures, memory, moves, readme, row,
    run, Scale,
};

/// Every allocation counted by its thread (`alloc_census`), in a build
/// made to ask whose memory the allocator kept and in no other.
#[cfg(feature = "alloc-census")]
#[global_allocator]
static ALLOC: supdb_bench::alloc_census::Counting = supdb_bench::alloc_census::Counting;

const USAGE: &str = "\
usage:
  bench run --scale quick|full [--out DIR] [--arms a,b,...] [--top KEYS] [--bottom KEYS] [--reps N]
            [--keys numbered|ids|long] [--value-size BYTES] [--compress FRACTION]
            [--fresh-process|--one-process] [--passes a,b,...|--without a,b,...] [--release]
            [--print-plan] [--min-pass-ms MS] [--pass-limit SECS]
  bench run --scale ooc --bound BYTES [--ops-div N] [the options above]
  bench run --resume DIR [--reps N] [--resume-passes]
  bench ab --arms A,B [--size KEYS] [--reps N] [--len ENTRIES] [--pairs TEXT] [--bound BYTES] [--passes a,b,...]
           [--ops-div N] [--compress FRACTION] [--keys numbered|ids|long] [--fresh-process|--one-process]
           [--min-pass-ms MS]
  bench db-bench-flags ARM KEYS
  bench db-bench-apart ARM KEYS DB_BENCH_STORE
  bench long [--workloads a,b,...] [--arms a,b,...] [--size KEYS] [--secs SECS] [--runs N] [--every N]
             [--bound BYTES|--quarter|--no-limit] [--keys numbered|ids] [--value-size BYTES] [--out DIR|--row ROW.json]
  bench long --show ROW.json [--figures DIR]
  bench gate ROW.json [--runs DIR] [--cut [--pass-limit SECS]]
  bench figures [--runs DIR] [--out DIR] [--scale quick|full|ooc]
  bench cells [--runs DIR] [--scale quick|full|ooc] [--counts]
  bench cells --fixed|--encrypted ROW.json... [--counts]
  bench cells --beside ROW.json MINE.json [--counts]
  bench readme [README.md] [--red|--print|--write]
  bench machine
  bench stamp

run    measures every arm over the size ladder and writes runs/<scale>/<utc>-<sha7>.json
       --out   directory holding runs/ (default: runs)
       --arms  comma-separated subset of the arms (default: all; at ooc the bounded roster);
               `enc` is the stores encrypted at rest beside their plain twins, in the build
               that holds the encrypted comparators (--no-default-features --features enc,cipher)
       --fresh-process  each arm's rep in a process of its own, --one-process all in this one
               (default: fresh at ooc, one in core; see Plan::fresh_process)
       --top   the ladder's top rung in keys (default: quick 300000; full sized to 1.5x memory;
               ooc 10000000)
       --bottom the ladder's bottom rung in keys (default: the whole ladder from 10000; ooc 3000000)
       --reps  repetitions per size and arm (default: quick 5, full 7, ooc 3)
       --keys  what the stores' keys are (default numbered: sixteen digits of the key's index,
               a dense run of numbers; ids: sixteen hex digits of a random 64-bit id; long:
               a namespace of 48 bytes every key shares, then the sixteen digits). A row of
               ids or long keys is a series of its own: its class ends in /kids or /klong,
               and the gate and the figures read it beside the numbered rows of the same
               machine, never with them
       --value-size the bytes of each value (default 100); a row of another length is a series
               of its own, its class ending in /v<BYTES>
       --compress the fraction of each value that compresses (default 0.5); a row of another is
               a series of its own, its class ending in /c<hundredths>
       --release a release's row: every pass and the held-out workload, which no pairing and
               no other row reads, so a default chosen on the rest is read on a shape it was
               not chosen on
       --print-plan print the arms and the rungs the run would measure, and measure nothing
       --min-pass-ms the least a timed pass lasts, in milliseconds (default 100): a pass makes
               its count and goes on with the same operations to it, and a store's load is
               made again until its loads have lasted it. Lower is for a look that is not the
               series' and for tests of small stores: `bench gate` refuses a row with a pass
               under the default
       --pass-limit the most a mix makes its operations for, in whole seconds, for every arm
               alike: a mix past it stops at its next hundredth operation and its cell is the
               operations it made over the seconds it ran; each pass cut is printed (passcut)
               and named in the row, which records the limit and is written under
               <out>/limited/<scale>/, where neither the gate nor the figures read
       --bound the memory the run may use, in bytes, enforced by a cgroup: required at ooc,
               refused at quick and full. It is each pass's: a pass is a process of its own
               in a group of its own with the bound on it, and the run is in none. Under
               cgroup v2 the run needs a delegated service to make them in (systemd-run
               -p Delegate=yes -p MemorySwapMax=0). The limit as read back goes into the
               row's class, and a bound too small for the floors is refused before the floors
       --ops-div what the read passes' operation counts are divided by at ooc (default 10
               times the store's size over the bound, and 10 at least; a number given is
               the divisor at every rung);
               loads and bursts are never divided, and no divided count goes below 1000
       --passes as for ab: the passes the row is made of, where it is not to be the series'
               whole row; it is then written under <out>/passes/<scale>/, which neither the
               gate nor the figures read. mixes-threaded, the gets and puts from several
               threads at once, is in no row unless named here
       --without the row's passes less the ones named, for a pairing against a build that does
               not name them; written under <out>/passes/<scale>/ as a row of some passes is
       --resume DIR  take up the run whose ledger is DIR (<out>/inflight/<utc>-<sha7>, what a run
               that was cut leaves): the same binary, class, bound, device and filesystem, the plan the ledger's,
               every whole rep kept and a cut rep taken again whole, its kills kept. --reps may raise the
               count; --resume-passes keeps a cut rep's passes, for a loop that is not the series'
       A pass killed under the bound is a cell of the row, which then goes under
       <out>/killed/<scale>/, and the command exits 137 once the row is written.
       Stores in memory are refused, on a filesystem there (tmpfs, ramfs) or on a RAM-backed
       block device (zram, loop): a row's rates are the disk's. Set TMPDIR to a directory on
       one. scripts/zram.sh runs ab on zram for counts.
ab     two arms in one process, alternating and paired rep by rep, for choosing
       between them rather than for the series: the order swaps every other rep
       so neither stands first more often by more than one rep, and the verdict is a sign test over
       the pairs. Reports the counts an engine keeps beside the timings.
       --size  keys (default 100000)   --reps  pairs after the warmup (default 16)
       --len   entries a scan takes (default 100). Swept, it separates what a
               scan pays once from what it pays per entry.
       --pairs every pair, rep by rep, of each quantity whose name holds TEXT.
       --bound as for run: the pairing under a memory bound, with the counts per
               operation a bounded row records paired like any other quantity.
       --passes a comma-separated subset of load, read, read-threaded, scan, scan-threaded,
               mixes, scan-mixed, mixes-scrambled, read-cold, lag, recover, mixes-threaded,
               beside, beside-paced, multi, load-put, ycsb, read-absent, memory (default: all
               but recover, mixes-threaded, ycsb and memory; read-cold and mixes-threaded run
               under no bound, and lag runs under one without its held snapshot),
               for a question one phase answers at a rung where the whole pass is an hour.
       --ops-div as for run, here at any scale (default 1): the read passes' counts
               divided, for a pairing at a rung where the whole pass is an hour.
       --min-pass-ms as for run: the least a timed pass lasts (default 100).
       --compress the fraction of each value that is a repeated phrase (default 0.5,
               the suite's); 0.0 is the incompressible control for a compact form.
       --keys  what the stores' keys are: numbered, sixteen decimal digits of the
               key's index and every row's (the default), or ids, sixteen hex digits of a
               random 64-bit id that ascends with the index, so no key is the next number
               after another and a key inserted later falls among the loaded ones, or long,
               a namespace of 48 bytes every key shares and then the sixteen digits, so
               neighbouring keys agree past sixteen bytes.
       --fresh-process each pass in a process of its own, --one-process both arms in this one
               (default: fresh under a bound, one in core); a pass killed under the bound
               loses its rep's pair, the pairing goes on, and the command exits 137.
       With the stores in memory the table names what they are on at its head and its foot:
       on a RAM-backed block device (scripts/zram.sh) the counts are the disk's own and the
       rates are not, and on a filesystem in memory neither are.
       An arm against itself (--arms supdb,supdb) is the control: what a
       verdict looks like when nothing differs.
long   passes of minutes, read by the second (DESIGN.md, Long passes), each a process of its own
       on a store of its own, written under runs/long/, which neither the gate nor the README's
       count of cells reads
       --workloads mix100s-A, mix100s-E, updates-uniform, ycsb1-A (default: the four), or moves
               alone: a store that outgrows its limit, is scanned, and shrinks, under the default
               and under each layout held
       --secs  of a pass (default 600), or of each of the seven phases of moves (default 180)
       --size  keys (default 10000000)   --runs  of each arm and workload, drawn apart (default 3)
       --every reads for each one timed (default 16)
       --bound as for run, --quarter a quarter of the store's records; moves wants one of them,
               or --no-limit for a run in memory that is no row
       --show  print a row's tables, and with --figures draw its figures into DIR
       --row   run what this row lacks of --runs, which the same binary wrote on a machine
               of the same class
gate   compares each cell of ROW to the last ten rows of its class and scale under runs/ (--runs,
       default runs) that hold its arm at its size; exits 4 where the row is no whole
       measurement: a cold cell refused in every rep, a pass that did nothing or was under the
       minimum, a cell of the engine's all ten hold and it lacks, no RocksDB of the arm that
       stands for it (`cells::rocksdb_in`), or less than its run was asked
       for; else 1 if any quantity is worse than every one of the ten, or if the row carries a
       pass killed under its bound or mixes that ran under a limit; 3, not judged, where no
       engine cell had ten prior rows of its class and its minimum length of a pass, which its
       last line names with how many more it wants, or a control withheld an engine cell's
       verdict, which is no pass; 2 where the row could not be read
       --cut   the row is some of a run's sizes or arms by plan: the cells of an arm at a size
               it holds nothing of are not missed
       --pass-limit with --cut, the limit in seconds its mixes were to run under, which then
               fails nothing
figures draws every figure for the latest row of each class at --scale (default full) into
       --out (default figures), from --runs (default runs)
cells  where the engine stands against each comparator, from the rows the figures are drawn
       from: for each class at --scale (default every scale) under --runs (default runs), the
       guarantee's own engine arm against each comparator at every rung: won, a mixed win,
       level, a mixed loss or lost over the reps' rounds, by the rule the figures' titles are
       worded by (DESIGN.md, Figures), or unpaired where the arms' samples are not the same
       rounds, counted by comparator and then listed a cell a line. The cells are the times
       and three amplifications (read, write, space); a bounded row's other counts an
       operation are diagnostics and are not listed. --counts for the counts alone. Reads
       the rows and writes nothing.
       --fixed of the rows named, the default against each arm that fixes one of its choices
               (cells::FIXED), times and amplifications apart, and against the best fixed
               layout of each cell by its regret; then the times lost to a fixed arm by more
               than a tenth, which --counts leaves out
       --encrypted of the rows named, which `run --arms enc` wrote: each store under a cipher
               against the encrypted comparators and its own plain twin, by the same rule
readme holds README.md (default ../README.md) to the rows it names: every passage they give is
       there word for word, or in bench/README.md beside it where the passage is of the method,
       and the results of either name no figure and no comparator besides. --print
       prints the passages, and --write writes each in its place in the two pages; --red damages one figure first and passes
       where that is refused
machine prints the machine fields as a row records them, and its derived class";

/// The least a timed pass lasts as `--min-pass-ms` names it, in seconds,
/// or none where it is not named (`Plan::min_pass_secs`).
fn min_pass_arg(a: &Args) -> Result<Option<f64>, String> {
    let Some(text) = a.get("--min-pass-ms") else {
        return Ok(None);
    };
    match a.num("--min-pass-ms") {
        Some(ms) => Ok(Some(ms as f64 / 1e3)),
        None => Err(format!(
            "--min-pass-ms takes a whole number of milliseconds, not {text:?}"
        )),
    }
}

/// The limit on a mix's length as `--pass-limit` names it, in seconds, or
/// none where it is not named (`Plan::pass_limit_secs`).
fn pass_limit_arg(a: &Args) -> Result<Option<f64>, String> {
    let Some(text) = a.get("--pass-limit") else {
        return Ok(None);
    };
    match a.num("--pass-limit") {
        Some(s) if s > 0 => Ok(Some(s as f64)),
        _ => Err(format!(
            "--pass-limit takes a whole number of seconds above zero, not {text:?}"
        )),
    }
}

/// The bound an argument names, checked and not yet entered: `None` with
/// no `--bound`, the bytes otherwise, or the refusal. A bound below
/// `MIN_BOUND_BYTES` is refused, since the floors cannot run under it; one
/// that is not a whole number of mebibytes is refused too,
/// since the row's class names the bound in exact mebibytes
/// (`Row::class`). Checked before anything is written, so a bad number
/// never costs the scan floor's file.
fn bound_arg(a: &Args) -> Result<Option<u64>, String> {
    if !a.has("--bound") {
        return Ok(None);
    }
    let text = a.get("--bound").unwrap_or("");
    let Some(bytes) = a.num("--bound") else {
        return Err(format!("--bound takes a number of bytes, not {text:?}"));
    };
    if bytes < run::MIN_BOUND_BYTES {
        return Err(format!(
            "refused: --bound {bytes} is below the {} bytes the floors alone need",
            run::MIN_BOUND_BYTES
        ));
    }
    if bytes % (1 << 20) != 0 {
        return Err(format!(
            "--bound {bytes} is not a whole number of mebibytes"
        ));
    }
    Ok(Some(bytes))
}

/// The whole number `flag` names: `None` without the flag, and a refusal
/// where what follows it is none.
fn number_arg(a: &Args, flag: &str) -> Result<Option<u32>, String> {
    if !a.has(flag) {
        return Ok(None);
    }
    match a.num(flag).map(u32::try_from) {
        Some(Ok(n)) => Ok(Some(n)),
        _ => Err(format!(
            "{flag} takes a whole number of at most {}, not {:?}",
            u32::MAX,
            a.get(flag).unwrap_or("")
        )),
    }
}

/// The bound entered: the group, or the refusal, which has the shape of
/// the ENOSPC refusal in `run` -- before anything is measured, and never
/// a row (or a pairing) without the bound in it. The counters a bounded
/// phase's counts are read from are probed once here, so a count that
/// cannot be read refuses by name before the floors rather than
/// recording a zero.
fn enter_bound(bytes: u64) -> Result<Bound, String> {
    let b = Bound::enter(bytes, Want::Limit)
        .map_err(|e| format!("refused: could not enter the bound: {e}"))?;
    // The group's path on stderr, for the wrapper that removes it if the
    // run is killed inside it (`scripts/ooc.sh`).
    eprintln!(
        "bench: bound {} bytes in group {}",
        b.limit(),
        b.group().display()
    );
    eprintln!(
        "bench: {}",
        match b.mode() {
            supdb_bench::bound::Mode::PerPass =>
                "each pass in a group of its own with the bound on it, this process in none",
            supdb_bench::bound::Mode::Shared =>
                "the passes share this process's group, which a wrapper bounded (cgroup v2, \
                 not delegated): each pass records what the group held at its start",
        }
    );
    run::probe_counts(&b).map_err(|e| format!("refused: {e}"))?;
    Ok(b)
}

/// The refusal of `--one-process` under `--bound`: a bound is each pass's
/// own process's (`bound::Bound::pass`), and a pass in this process has none.
const ONE_PROCESS_BOUND: &str =
    "refused: --one-process under --bound: the bound is each pass's own process's, and a pass in \
     this process would run outside it";

struct Args(Vec<String>);
/// What `bench run` and `bench ab` take, and whether a number follows, a
/// word, or nothing.
const NUMBERS: [&str; 10] = [
    "--top",
    "--bottom",
    "--reps",
    "--size",
    "--len",
    "--bound",
    "--ops-div",
    "--value-size",
    "--min-pass-ms",
    "--pass-limit",
];
const WORDS: [&str; 9] = [
    "--arms",
    "--passes",
    "--without",
    "--keys",
    "--compress",
    "--out",
    "--scale",
    "--resume",
    "--pairs",
];
const BARE: [&str; 5] = [
    "--fresh-process",
    "--one-process",
    "--print-plan",
    "--release",
    "--resume-passes",
];

/// Refuses an argument a command that reads rows does not take, and a path
/// past the `rows` it does: it would else read other rows than the line named.
fn only(a: &Args, command: &str, words: &[&str], bare: &[&str], rows: usize) -> Result<(), String> {
    let mut at = a.0.iter();
    let mut paths = 0;
    while let Some(arg) = at.next() {
        if words.contains(&arg.as_str()) {
            at.next().ok_or(format!("{arg} takes a value"))?;
        } else if !bare.contains(&arg.as_str()) {
            paths += 1;
            if arg.starts_with("--") || paths > rows {
                return Err(format!("bench {command} takes no {arg} here"));
            }
        }
    }
    Ok(())
}

/// What `bench long` takes, each with a value or bare.
const LONG: [&str; 13] = [
    "--workloads",
    "--arms",
    "--size",
    "--value-size",
    "--keys",
    "--secs",
    "--runs",
    "--every",
    "--bound",
    "--out",
    "--row",
    "--show",
    "--figures",
];
const LONG_BARE: [&str; 2] = ["--quarter", "--no-limit"];

/// Refuses an argument the command does not take, one given twice, and a
/// number that is none, each of which would else run the defaults under a
/// line that said not. The numbers of `bench long` it reads itself.
fn known(a: &Args, command: &str) -> Result<(), String> {
    let not_of = match command {
        "ab" => &[
            "--top",
            "--bottom",
            "--scale",
            "--out",
            "--without",
            "--resume",
            "--resume-passes",
            "--print-plan",
            "--release",
            "--value-size",
            "--pass-limit",
        ][..],
        "long" => &[],
        _ => &["--size", "--len", "--pairs"][..],
    };
    let (numbers, words, bare) = match command {
        "long" => (&[][..], &LONG[..], &LONG_BARE[..]),
        _ => (&NUMBERS[..], &WORDS[..], &BARE[..]),
    };
    let mut seen = Vec::new();
    let mut at = a.0.iter();
    while let Some(arg) = at.next() {
        let is = |of: &[&str]| of.contains(&arg.as_str()) && !not_of.contains(&arg.as_str());
        if seen.contains(&arg) {
            return Err(format!("{arg} is given twice"));
        }
        seen.push(arg);
        let number = is(numbers);
        if is(bare) {
            continue;
        }
        if !number && !is(words) {
            return Err(format!("takes no {arg}"));
        }
        let value = at.next().ok_or(format!("{arg} takes a value"))?;
        if number && value.replace('_', "").parse::<u64>().is_err() {
            return Err(format!("{arg} takes a whole number, not {value:?}"));
        }
    }
    Ok(())
}

impl Args {
    fn get(&self, n: &str) -> Option<&str> {
        self.0
            .iter()
            .position(|a| a == n)
            .and_then(|i| self.0.get(i + 1))
            .map(|s| s.as_str())
    }
    fn num(&self, n: &str) -> Option<u64> {
        self.get(n).and_then(|v| v.replace('_', "").parse().ok())
    }
    fn has(&self, n: &str) -> bool {
        self.0.iter().any(|a| a == n)
    }
}

fn main() {
    // The machine level the suite is compiled to (`.cargo/config.toml`)
    // against the host's, before anything runs: a binary of instructions
    // its host lacks dies of an illegal instruction wherever the first one
    // is, which names nothing. On x86-64 a constructor `build.rs` writes
    // has asked already, since RocksDB's C++ static initialisers run before
    // this and are the first such instructions; this is the answer on ARM.
    let missing = env::level_missing();
    if !missing.is_empty() {
        eprintln!(
            "bench: this binary is compiled to a machine level this host lacks ({}); the \
             suite's level is bench/.cargo/config.toml's",
            missing.join(", ")
        );
        std::process::exit(2);
    }
    // Before anything is allocated that a pass may read.
    duet::scatter();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(|s| s.as_str()) {
        Some("run") => cmd_run(Args(args[1..].to_vec())),
        // The recovery workloads' writer (`run::crash_load_child`), spawned
        // by a pass and killed by it: it returns only where it failed.
        Some("crash-load") => match args.get(1) {
            Some(spec) => match run::crash_load_child(std::path::Path::new(spec)) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("crash-load failed: {e}");
                    2
                }
            },
            None => {
                eprintln!("crash-load SPEC: the spec file a pass wrote is required");
                2
            }
        },
        // The recovery workloads' restart (`run::reopen_child`): one store
        // opened by a process started for it.
        Some("reopen") => match args.get(1) {
            Some(spec) => match run::reopen_child(std::path::Path::new(spec)) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("reopen failed: {e}");
                    2
                }
            },
            None => {
                eprintln!("reopen SPEC: the spec file a pass wrote is required");
                2
            }
        },
        // A pass's own process (`run::one_pass_child`), spawned by `run`.
        Some("one-pass") => match args.get(1) {
            Some(spec) => match run::one_pass_child(std::path::Path::new(spec)) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("one-pass failed: {e}");
                    2
                }
            },
            None => {
                eprintln!("one-pass SPEC: the spec file `run` wrote is required");
                2
            }
        },
        // A long run's own process (`long::child`), spawned by `long`.
        Some("long-pass") => match args.get(1).map(|s| long::child(Path::new(s))) {
            Some(Ok(())) => 0,
            Some(Err(e)) => {
                eprintln!("long-pass failed: {e}");
                2
            }
            None => {
                eprintln!("long-pass SPEC: the spec file `long` wrote is required");
                2
            }
        },
        // What an arm holds in memory, in its own process (`memory::child`),
        // spawned by the run beside the arm's pass.
        Some("memory-pass") => match args.get(1).map(|s| memory::child(Path::new(s))) {
            Some(Ok(())) => 0,
            Some(Err(e)) => {
                eprintln!("memory-pass failed: {e}");
                2
            }
            None => {
                eprintln!("memory-pass SPEC: the spec file `run` wrote is required");
                2
            }
        },
        Some("long") => match cmd_long(&Args(args[1..].to_vec())) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("bench long: {e}\n\n{USAGE}");
                2
            }
        },
        Some("ab") => cmd_ab(Args(args[1..].to_vec())),
        Some("gate") => cmd_gate(Args(args[1..].to_vec())),
        Some("figures") => cmd_figures(Args(args[1..].to_vec())),
        Some("cells") => cmd_cells(Args(args[1..].to_vec())),
        Some("readme") => cmd_readme(Args(args[1..].to_vec())),
        Some("machine") => cmd_machine(),
        // The options `rocksdb-tuned`, or an arm that prices one, is opened
        // with at KEYS, as db_bench takes them (`scripts/comparators.sh`).
        Some("db-bench-flags") => match (args.get(1), args.get(2).map(|n| n.parse())) {
            (Some(arm), Some(Ok(keys))) => match engines::db_bench_flags(arm, keys) {
                Ok(flags) => {
                    println!("{flags}");
                    0
                }
                Err(e) => {
                    eprintln!("bench db-bench-flags: {e}");
                    2
                }
            },
            _ => {
                eprintln!("{USAGE}");
                2
            }
        },
        // The options db_bench's store at DIR has that the arm's at KEYS has
        // not: a line each, and a failure where there is one.
        Some("db-bench-apart") => {
            match (args.get(1), args.get(2).map(|n| n.parse()), args.get(3)) {
                (Some(arm), Some(Ok(keys)), Some(dir)) => {
                    match engines::db_bench_apart(arm, keys, Path::new(dir)) {
                        Ok(apart) => {
                            apart.iter().for_each(|a| println!("{a}"));
                            i32::from(!apart.is_empty())
                        }
                        Err(e) => {
                            eprintln!("bench db-bench-apart: {e}");
                            2
                        }
                    }
                }
                _ => {
                    eprintln!("{USAGE}");
                    2
                }
            }
        }
        // The binary's stamp of the engine it was built from, of its
        // compiler and of the flags its engines were compiled with, as every
        // row carries them, the engine's first, and the LMDB it links: for a script that will not
        // bank a row of a tree with uncommitted changes (`scripts/ooc.sh`).
        Some("stamp") => {
            println!("{} {}; {}", run::sha(), run::rustc(), run::build());
            if let Some(v) = engines::lmdb_version() {
                println!("LMDB {v}");
            }
            0
        }
        _ => {
            eprintln!("{USAGE}");
            2
        }
    };
    std::process::exit(code);
}

fn cmd_machine() -> i32 {
    let m = env::capture();
    match serde_json::to_string_pretty(&m) {
        Ok(s) => println!("{s}"),
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    }
    let probe = row::Row {
        utc: String::new(),
        sha: String::new(),
        rustc: String::new(),
        scale: Scale::Quick,
        machine: m,
        killed: vec![],
        memory_killed: vec![],
        cold_refused: vec![],
        cut: vec![],
        pass_limit_secs: None,
        min_pass_secs: None,
        resumptions: vec![],
        keys: Default::default(),
        value_size: run::VALUE_SIZE,
        compress: run::COMPRESS,
        build: String::new(),
        left_out: Vec::new(),
        opened: Vec::new(),
        asked: None,
        commits: Default::default(),
        fresh_process: None,
        rocksdb_keeps: false,
        measurements: vec![],
    };
    println!("class: {}", probe.class());
    0
}

fn cmd_figures(a: Args) -> i32 {
    if let Err(e) = only(&a, "figures", &["--runs", "--out", "--scale"], &[], 0) {
        eprintln!("{e}\n\n{USAGE}");
        return 2;
    }
    let runs = PathBuf::from(a.get("--runs").unwrap_or("runs"));
    let out = PathBuf::from(a.get("--out").unwrap_or("figures"));
    let scale = a
        .get("--scale")
        .map(Scale::parse)
        .unwrap_or(Some(Scale::Full));
    let Some(scale) = scale else {
        eprintln!("--scale quick|full|ooc\n\n{USAGE}");
        return 2;
    };
    match figures::render_all(&runs, &out, scale) {
        Ok(w) if w.is_empty() => {
            println!(
                "no {} rows under {}; nothing drawn",
                scale.as_str(),
                runs.display()
            );
            0
        }
        Ok(w) => {
            for r in &w {
                println!("{}  {}", r.path.display(), r.title);
            }
            0
        }
        Err(e) => {
            eprintln!("figures: {e}");
            1
        }
    }
}

/// The rows a command line names, each with its class.
fn rows_named(a: &Args) -> Result<Vec<(String, row::Row)>, String> {
    let rows: Result<Vec<_>, String> =
        a.0.iter()
            .filter(|s| !s.starts_with("--"))
            .map(|p| {
                let r = row::Row::read(Path::new(p)).map_err(|e| format!("{p}: {e}"))?;
                Ok((r.class(), r))
            })
            .collect();
    match rows {
        Ok(r) if r.is_empty() => Err("no ROW.json is named".into()),
        r => r,
    }
}

/// One row's cells beside another's, as far as the two machines moved them
/// (`band`).
fn cells_beside(a: &Args) -> Result<(), String> {
    let rows = rows_named(a)?;
    let [(ours, here), (theirs, there)] = &rows[..] else {
        return Err(format!("--beside takes two rows, not {}", rows.len()));
    };
    let pairs = supdb_bench::band::beside(here, there);
    if pairs.is_empty() {
        return Err("the two rows share no cell".into());
    }
    println!(
        "{ours} {}\n{theirs} {}",
        here.file_name(),
        there.file_name()
    );
    if here.sha != there.sha {
        println!("of two commits, so what moved is not the machine's alone");
    }
    print!("{}", supdb_bench::band::render(&pairs, !a.has("--counts")));
    Ok(())
}

fn cmd_cells(a: Args) -> i32 {
    let named = ["--beside", "--fixed", "--encrypted"];
    let taken = if named.iter().any(|n| a.has(n)) {
        let bare = ["--beside", "--fixed", "--encrypted", "--counts"];
        only(&a, "cells", &[], &bare, usize::MAX)
    } else {
        only(&a, "cells", &["--runs", "--scale"], &["--counts"], 0)
    };
    if let Err(e) = taken {
        eprintln!("{e}\n\n{USAGE}");
        return 2;
    }
    if a.has("--beside") {
        return match cells_beside(&a) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("cells: {e}");
                2
            }
        };
    }
    if a.has("--fixed") || a.has("--encrypted") {
        let rows = match rows_named(&a) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("cells: {e}");
                return 2;
            }
        };
        let text = if a.has("--fixed") {
            cells::render_fixed(&rows, !a.has("--counts"))
        } else {
            rows.iter()
                .map(|(class, r)| {
                    let pairs = cells::render_encrypted(r, !a.has("--counts"));
                    format!("{class} {}\n{pairs}", r.utc)
                })
                .collect()
        };
        print!("{text}");
        return 0;
    }
    let runs = PathBuf::from(a.get("--runs").unwrap_or("runs"));
    let scales = match a.get("--scale") {
        None => vec![Scale::Quick, Scale::Full, Scale::Ooc],
        Some(s) => match Scale::parse(s) {
            Some(s) => vec![s],
            None => {
                eprintln!("--scale quick|full|ooc\n\n{USAGE}");
                return 2;
            }
        },
    };
    let mut any = false;
    for scale in scales {
        match cells::of_runs(&runs, scale) {
            Ok(c) => {
                let text = cells::render(scale, &c, !a.has("--counts"));
                any |= !text.is_empty();
                print!("{text}");
            }
            Err(e) => {
                eprintln!("cells: {e}");
                return 1;
            }
        }
    }
    if !any {
        println!(
            "no rows under {} with a cell against a comparator",
            runs.display()
        );
    }
    0
}

/// The README at `path` and the page beside it with their passages written
/// from the rows the README names (`readme::written`).
fn write_readme(text: &str, path: &Path, dir: &Path) -> Result<(), String> {
    let at = dir.join(readme::METHOD);
    let named = |p: &Path| {
        let p = p.display().to_string();
        move |e| format!("{p}: {e}")
    };
    let method = std::fs::read_to_string(&at).map_err(named(&at))?;
    let (readme, method) = readme::written(text, &method, dir)?;
    std::fs::write(path, readme).map_err(named(path))?;
    std::fs::write(&at, method).map_err(named(&at))?;
    println!("readme: {} and {} written", path.display(), at.display());
    Ok(())
}

/// The README's results against the rows it names (`readme::check`); with
/// `--red`, its table damaged by one first, which has to fail; with
/// `--print`, the passages the rows give, for the README to hold.
fn cmd_readme(a: Args) -> i32 {
    let path = PathBuf::from(
        a.0.iter()
            .find(|s| !s.starts_with("--"))
            .map_or("../README.md", String::as_str),
    );
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("readme: {}: {e}", path.display());
            return 1;
        }
    };
    let dir = path.parent().unwrap_or(Path::new("."));
    if a.has("--print") {
        return match readme::said_of(&text, dir) {
            Ok(said) => {
                for s in said {
                    println!("[{}: {}]\n{}\n", s.page.words(), s.what, s.text);
                }
                0
            }
            Err(e) => {
                eprintln!("readme: {e}");
                1
            }
        };
    }
    let red = a.has("--red");
    if a.has("--write") {
        return match write_readme(&text, &path, dir) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("readme: {e}");
                1
            }
        };
    }
    let text = if red {
        match readme::damaged(&text) {
            Some(t) => t,
            None => {
                eprintln!("readme --red: {} has no table to damage", path.display());
                return 1;
            }
        }
    } else {
        text
    };
    let method = dir.join(readme::METHOD);
    let method = match std::fs::read_to_string(&method) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("readme: {}: {e}", method.display());
            return 1;
        }
    };
    match readme::check(&text, &method, dir) {
        Ok(wrong) if red && wrong.is_empty() => {
            eprintln!("readme --red: a damaged table passed");
            1
        }
        Ok(wrong) if red => {
            println!("readme --red: the damaged table is refused ({})", wrong[0]);
            0
        }
        Ok(wrong) if wrong.is_empty() => {
            println!("readme: every figure and every comparator, here and in {}, is a passage the rows give", readme::METHOD);
            match readme::notes(&text, dir) {
                Ok(notes) => {
                    for n in notes {
                        println!("readme: note: {n}");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("readme: {e}");
                    1
                }
            }
        }
        Ok(wrong) => {
            for w in &wrong {
                eprintln!("readme: {w}");
            }
            1
        }
        Err(e) => {
            eprintln!("readme: {e}");
            1
        }
    }
}

fn cmd_gate(a: Args) -> i32 {
    let Some(path) = a.0.first().filter(|s| !s.starts_with("--")) else {
        eprintln!("gate needs the row to check\n\n{USAGE}");
        return 2;
    };
    if let Err(e) = only(&a, "gate", &["--runs", "--pass-limit"], &["--cut"], 1) {
        eprintln!("{e}\n\n{USAGE}");
        return 2;
    }
    let runs = PathBuf::from(a.get("--runs").unwrap_or("runs"));
    let row = match row::Row::read(std::path::Path::new(path)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("could not read {path}: {e}");
            return 2;
        }
    };
    let judged = if a.has("--cut") {
        let asked = match a.get("--pass-limit").map(str::parse::<f64>) {
            Some(Err(e)) => {
                eprintln!("--pass-limit: {e}\n\n{USAGE}");
                return 2;
            }
            Some(Ok(secs)) => Some(secs),
            None => None,
        };
        gate::gate_cut(&row, &runs, asked)
    } else {
        gate::gate(&row, &runs)
    };
    match judged {
        Ok(rep) => {
            print!("{}", rep.render());
            rep.exit_code()
        }
        Err(e) => {
            eprintln!("gate: {e}");
            2
        }
    }
}

/// The refusal of stores in memory for a command that writes a row, or
/// none. A row's durable rates wait for a device's sync and its out-of-core
/// rates are the faults an operation takes times the device's answer: a
/// filesystem in memory has neither, and on zram the answer is a tenth of
/// the disk's, its counts the same, which is what `scripts/zram.sh` runs
/// `ab` for.
fn ram_backed_refusal() -> Option<String> {
    let ram = env::ram_backed(&std::env::temp_dir())?;
    Some(format!(
        "the stores would be on {}, whose rates are nobody's; a row of the series is the \
         machine's disk's: set TMPDIR to a directory on a disk. For the counts, run a pairing \
         through scripts/zram.sh instead",
        ram.what()
    ))
}

/// The line a pairing with its stores in memory carries at its table's
/// head and foot, so a table read later says what its rates are not, and
/// its counts where no device took them.
fn ram_backed_line(ram: &env::RamBacked) -> String {
    let counts = match ram {
        env::RamBacked::Device(_) => "the counts are the disk's own, the rates are not",
        env::RamBacked::Filesystem(_) => "neither the rates nor the device's counts are a disk's",
    };
    format!("stores on {}: {counts}; quote none", ram.what())
}

/// `bench long`: a sitting of long passes (`long::sitting`), into a row of
/// its own or, with `--row`, after the runs of one of the same binary,
/// machine and shape, since a sitting of every arm is hours.
fn cmd_long(a: &Args) -> Result<i32, String> {
    // A row read back: its tables, and its figures where asked for.
    if let Some(p) = a.get("--show") {
        known(a, "long")?;
        let row = long::read(Path::new(p))?;
        print!("{}", long_figures::tables(&row));
        if let Some(out) = a.get("--figures") {
            for f in long_figures::render(&row, Path::new(out))? {
                println!("{}", f.display());
            }
        }
        return Ok(0);
    }
    if let Some(why) = ram_backed_refusal() {
        return Err(why);
    }
    let list = |flag: &str, all: &[&str]| -> Vec<String> {
        match a.get(flag) {
            Some(l) => l.split(',').map(|s| s.trim().to_string()).collect(),
            None => all.iter().map(|s| s.to_string()).collect(),
        }
    };
    let workloads = list("--workloads", &long::WORKLOADS[..4]);
    if let Some(w) = (workloads.iter()).find(|w| !long::WORKLOADS.contains(&w.as_str())) {
        return Err(format!("no long workload named {w}"));
    }
    let moving = workloads.iter().any(|w| w == moves::MOVES);
    if moving && workloads.len() > 1 {
        return Err("moves is a row of its own: its seconds are a phase's".into());
    }
    let keys = match a.get("--keys") {
        None | Some("numbered") => KeyShape::Numbered,
        Some("ids") => KeyShape::Ids,
        Some(k) => return Err(format!("--keys {k}: numbered or ids")),
    };
    let size = number_arg(a, "--size")?.map_or(10_000_000, u64::from);
    if size < 1_000 {
        return Err(format!("--size {size}: at least 1000 keys"));
    }
    let value_size = number_arg(a, "--value-size")?.map_or(run::VALUE_SIZE, |n| n as usize);
    let runs = number_arg(a, "--runs")?.unwrap_or(3).max(1);
    // A price of the clock and never a row's: one read in so many timed.
    let every = number_arg(a, "--every")?.unwrap_or(line::READS).max(1);
    let record = 16 + value_size as u64;
    let limit = match (a.has("--bound"), a.has("--quarter")) {
        (true, true) => return Err("--bound and --quarter are one question".into()),
        // Whole mebibytes, as a row's class names them.
        (false, true) => Some((size * record / 4) >> 20 << 20),
        _ => bound_arg(a)?,
    };
    if moving && limit.is_none() && !a.has("--no-limit") {
        return Err(
            "moves is of a store that outgrows its limit, and in memory the default has no layout \
             to choose: --quarter, --bound BYTES, or --no-limit for a run that is no row"
                .into(),
        );
    }
    let arms = list(
        "--arms",
        match (moving, limit) {
            (true, _) => &moves::ARMS,
            (false, Some(_)) => &long::LIMITED_ARMS,
            (false, None) => &long::ARMS,
        },
    );
    if let Some(arm) = arms.iter().find(|n| engines::guarantee(n).is_none()) {
        return Err(format!("no arm named {arm}"));
    }
    known(a, "long")?;
    let secs = match a.get("--secs") {
        Some(s) => s.parse().map_err(|_| format!("--secs {s}: a number"))?,
        None if moving => moves::SECS,
        None => long::SECS,
    };
    if !(1.0..=86_400.0).contains(&secs) {
        return Err(format!("--secs {secs}: from a second to a day"));
    }
    let bound = limit.map(enter_bound).transpose()?;
    let mut machine = env::capture();
    machine.mem_limit_bytes = bound.as_ref().map(Bound::limit);
    let mut row = long::LongRow {
        utc: row::utc_now(),
        sha: run::sha().into(),
        rustc: run::rustc().into(),
        build: run::build().into(),
        machine,
        size,
        keys,
        value_size,
        compress: run::COMPRESS,
        secs,
        every,
        runs: Vec::new(),
        idle_bytes: Vec::new(),
        left_out: Vec::new(),
    };
    let path = match a.get("--row") {
        Some(p) => {
            let path = PathBuf::from(p);
            let old = long::read(&path)?;
            old.takes(&row)?;
            row = old;
            path
        }
        None => {
            let sha7: String = row.sha.chars().take(7).collect();
            let out = PathBuf::from(a.get("--out").unwrap_or("runs"));
            out.join(long::DIR).join(format!("{}-{sha7}.json", row.utc))
        }
    };
    // Before the runs, which a failure in one of them leaves there.
    println!("{}", path.display());
    long::sitting(&mut row, &path, &arms, &workloads, runs, bound.as_ref())?;
    print!("{}", long_figures::tables(&row));
    if row.runs.is_empty() {
        eprintln!("bench long: no run was made: the row says why");
        return Ok(2);
    }
    Ok(if row.runs.iter().any(|r| r.killed) {
        137
    } else {
        0
    })
}

fn cmd_ab(a: Args) -> i32 {
    // The engine this binary links, its features first, at the head of
    // every run: a row of the build with the cipher is no row of the
    // build without it, and the row's `build` carries the same.
    eprintln!(
        "bench: supdb {} with features: {}",
        run::sha(),
        run::features()
    );
    if let Err(e) = known(&a, "ab") {
        eprintln!("bench ab: {e}\n\n{USAGE}");
        return 2;
    }
    let arms: Vec<String> = a
        .get("--arms")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let [a0, b0] = &arms[..] else {
        eprintln!("--arms takes exactly two, as A,B\n\n{USAGE}");
        return 2;
    };
    for arm in [a0, b0] {
        if engines::guarantee(arm).is_none() {
            eprintln!("no arm named {arm}\n\n{USAGE}");
            return 2;
        }
    }
    let size = a.num("--size").unwrap_or(100_000);
    let reps = a.num("--reps").unwrap_or(16).max(1) as usize;
    let passes = match a.get("--passes") {
        Some(list) => match run::Passes::parse(list).and_then(|p| p.under(a.has("--bound"))) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("{e}\n\n{USAGE}");
                return 2;
            }
        },
        // Every pass a pairing has always run: the recovery workloads are
        // two stores more an arm a rep, and a pairing runs them when it
        // names them.
        None => run::Passes::paired(),
    };
    // The bound first, before the machine capture and the plan's threads:
    // under cgroup v2 every process of the group is moved into a leaf of it,
    // and a bound the kernel refuses is refused before anything is measured.
    let bound = match bound_arg(&a).and_then(|b| b.map(enter_bound).transpose()) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("bench ab: {e}");
            return 2;
        }
    };
    let mut plan = run::Plan::new(
        Scale::Quick,
        vec![a0.clone(), b0.clone()],
        size,
        env::capture().cpus,
    );
    plan.bound = bound;
    plan.passes = passes;
    // Each pass in a process of its own under a bound, as a bounded row's
    // (`Plan::fresh_process`): a kill then takes the rep's pair and not
    // the pairing, and the allocator's residue of one arm's store is not
    // under the bound for the other's.
    plan.fresh_process = plan.bound.is_some();
    if a.has("--fresh-process") {
        plan.fresh_process = true;
    } else if a.has("--one-process") {
        plan.fresh_process = false;
    }
    if plan.bound.is_some() && !plan.fresh_process {
        eprintln!("bench ab: {ONE_PROCESS_BOUND}");
        return 2;
    }
    // The test's seam: memory this process touches and holds for the
    // pairing's length, which no pass's bound may see
    // (`tests/bound_isolation.rs`).
    let _ballast = run::parent_ballast();
    if let Some(l) = a.num("--len") {
        plan.scan_len = (l as usize).max(1);
    }
    match min_pass_arg(&a) {
        Ok(Some(m)) => plan.min_pass_secs = m,
        Ok(None) => {}
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            return 2;
        }
    }
    if a.get("--ops-div").is_some() {
        match a.num("--ops-div") {
            Some(d) if d >= 1 => plan.ops_div = d,
            _ => {
                eprintln!("--ops-div takes a divisor of at least 1\n\n{USAGE}");
                return 2;
            }
        }
    }
    if let Some(text) = a.get("--compress") {
        match text.parse::<f64>() {
            Ok(c) if (0.0..=1.0).contains(&c) => plan.compress = c,
            _ => {
                eprintln!("--compress takes a fraction from 0 to 1\n\n{USAGE}");
                return 2;
            }
        }
    }
    if let Some(text) = a.get("--keys") {
        match supdb_bench::workload::KeyShape::parse(text) {
            Some(k) => plan.keys = k,
            None => {
                eprintln!("--keys takes numbered, ids or long\n\n{USAGE}");
                return 2;
            }
        }
    }
    if let Some(arm) = [&a0, &b0]
        .into_iter()
        .find(|a| !engines::takes_record(a, plan.keys.key_len(), plan.value_size))
    {
        eprintln!(
            "bench ab: {arm} cannot take the {} keys: {}",
            plan.keys.name(),
            engines::why_not(plan.keys.key_len(), plan.value_size)
        );
        return 2;
    }
    eprintln!(
        "bench ab: {a0} against {b0} at {size} keys{}, scans of {}, {reps} pairs{}{}{}{}{}",
        match plan.keys {
            supdb_bench::workload::KeyShape::Numbered => String::new(),
            k => format!(" ({} for keys)", k.name()),
        },
        plan.scan_len,
        if plan.fresh_process {
            ", each pass in a process of its own"
        } else {
            " after a warmup"
        },
        match plan.bound_bytes() {
            Some(b) => format!(", under a bound of {b} bytes"),
            None => String::new(),
        },
        if plan.passes == run::Passes::paired() {
            String::new()
        } else {
            format!(", passes {}", a.get("--passes").unwrap_or_default())
        },
        if plan.ops_div > 1 {
            format!(", ops divided by {}", plan.ops_div)
        } else {
            String::new()
        },
        if (plan.compress - 0.5).abs() > f64::EPSILON {
            format!(", values {} compressible", plan.compress)
        } else {
            String::new()
        }
    );
    let ram = env::ram_backed(&std::env::temp_dir());
    if let Some(ram) = &ram {
        eprintln!("bench ab: {}", ram_backed_line(ram));
    }
    let mut log = std::io::stderr();
    let (got, killed) = match run::ab((a0, b0), size, reps, &plan, &mut log) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("bench ab: {e}");
            return 1;
        }
    };
    if let Some(ram) = &ram {
        println!("\n{}", ram_backed_line(ram));
    }
    println!(
        "\n{:<34} {:>13} {:>13} {:>8} {:>9} {:>8}",
        "quantity", a0, b0, "B/A", "B above A", "sign p"
    );
    let judged = |q: &&run::AbQuantity| !run::is_a_record(&q.quantity);
    let ps: Vec<f64> = got.iter().filter(judged).map(|q| q.p).collect();
    let held = run::holm(&ps, run::SIGN_ALPHA);
    let mut each = held.iter();
    for q in &got {
        let held = judged(&q).then(|| *each.next().expect("a verdict for each"));
        // A ratio is only the size of the thing; the sign test is whether
        // there is a thing. Marked where a coin would give this or worse
        // less than one time in twenty, and marked twice where that holds
        // for the table as a whole; a record of the pass is not marked.
        let ratio = if q.a != 0.0 { q.b / q.a } else { f64::NAN };
        println!(
            "{:<34} {:>13.4} {:>13.4} {:>7.3}x {:>5}/{:<3} {:>8.3}{}",
            q.quantity,
            q.a,
            q.b,
            ratio,
            q.up,
            q.n,
            q.p,
            match (held, q.p < 0.05) {
                (Some(true), _) => "  **",
                (Some(false), true) => "  *",
                _ => "",
            }
        );
    }
    let marked = ps.iter().filter(|p| **p < 0.05).count();
    println!(
        "\n{} quantities: {} are the pass's own records, and of the rest {marked} are marked *{}; \
{} marked **, which holds for the table as a whole (Holm)",
        got.len(),
        got.len() - ps.len(),
        // Under six pairs even all of them one way marks nothing.
        if reps < 6 {
            String::new()
        } else {
            format!(
                ", where a coin marks about {:.1}",
                ps.len() as f64 * run::coin_marks(reps)
            )
        },
        held.iter().filter(|h| **h).count()
    );
    let wanted = run::pairs_wanted(ps.len());
    if reps < wanted {
        println!(
            "{reps} pairs can mark nothing **, every pair one way or not: {} quantities want {wanted}",
            ps.len()
        );
    }
    if let Some(text) = a.get("--pairs") {
        for q in got.iter().filter(|q| q.quantity.contains(text)) {
            println!("\n{} by rep (A first on even reps):", q.quantity);
            for ((x, y), rep) in q.pairs.iter().zip(&q.reps) {
                let r = if *x != 0.0 { y / x } else { f64::NAN };
                println!("  rep {rep:>3}  {x:>15.2} {y:>15.2}  {r:>7.3}x");
            }
        }
    }
    if let Some(ram) = &ram {
        println!("\n{}", ram_backed_line(ram));
    }
    // Under a limit a memory pass's kill loses the pairs of what is held and
    // no others; with none it is the machine's (`run::row_of`).
    let limited = plan.bound.is_some();
    let (of_memory, killed): (Vec<_>, Vec<_>) = killed.iter().partition(|k| k.memory && limited);
    for k in of_memory {
        eprintln!("bench ab: killed: {}; its own pass stands", k.describe());
    }
    if !killed.is_empty() {
        eprintln!(
            "bench ab: {} of {reps} reps killed under the bound: {}; the table is the pairs that ran",
            killed.len(),
            killed
                .iter()
                .map(|k| format!("rep {} {}{}", k.rep, k.arm, k.after()))
                .collect::<Vec<_>>()
                .join(", ")
        );
        return 137;
    }
    0
}

/// The row written and its path printed; the status is the kill's, 137,
/// for a row with a pass killed under the bound (`run::PassOutcome`),
/// which a bounded run's wrapper reads as it read the kill before, and 0
/// for a row of the series.
fn finish(row: row::Row, out: &Path) -> i32 {
    match row.write(out) {
        Ok(p) => {
            println!("{}", p.display());
            for k in &row.memory_killed {
                eprintln!("killed: {}; its own pass stands", k.describe());
            }
            if row.killed.is_empty() {
                return 0;
            }
            for k in &row.killed {
                eprintln!("killed: {}", k.describe());
            }
            eprintln!(
                "{} passes were killed under the bound; the row is under {}/ and not the series': \
                 raise the bound",
                row.killed.len(),
                row::KILLED_DIR
            );
            137
        }
        Err(e) => {
            eprintln!("could not write the row: {e}");
            1
        }
    }
}

/// `bench run --resume DIR`: the run whose ledger is DIR taken up where it
/// was cut. The plan is the ledger's; the line may raise `--reps`, may
/// keep a cut rep's passes (`--resume-passes`), and may name the scale,
/// the bound and the runs directory only as the ledger has them. The
/// binary, the machine's class, the bound, and the stores' device and
/// filesystem are held to the ledger's
/// before anything is measured (`ledger::refusal`).
fn cmd_resume(dir: &Path, a: Args) -> i32 {
    let (ledger, head) = match Ledger::open(dir) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("bench run: --resume: {e}");
            return 2;
        }
    };
    for flag in [
        "--arms",
        "--top",
        "--bottom",
        "--ops-div",
        "--keys",
        "--value-size",
        "--compress",
        "--release",
        "--fresh-process",
        "--one-process",
        "--min-pass-ms",
        "--pass-limit",
        "--passes",
        "--without",
        "--print-plan",
    ] {
        if a.has(flag) {
            eprintln!(
                "{flag} with --resume: a resumed run takes its plan from the ledger\n\n{USAGE}"
            );
            return 2;
        }
    }
    if let Some(s) = a.get("--scale") {
        if Scale::parse(s) != Some(head.plan.scale) {
            eprintln!(
                "--scale {s} with a ledger of a {} run",
                head.plan.scale.as_str()
            );
            return 2;
        }
    }
    let Some(out) = ledger.out().map(Path::to_path_buf) else {
        eprintln!(
            "bench run: --resume: {} is not under a runs directory",
            dir.display()
        );
        return 2;
    };
    if let Some(o) = a.get("--out") {
        if Path::new(o) != out {
            eprintln!("--out {o} with a ledger under {}", out.display());
            return 2;
        }
    }
    let bound_bytes = head.plan.bound_bytes();
    if a.has("--bound") && a.num("--bound") != bound_bytes {
        eprintln!(
            "--bound {} with a ledger under a bound of {}",
            a.get("--bound").unwrap_or_default(),
            bound_bytes.map_or_else(|| "none".to_string(), |b| b.to_string())
        );
        return 2;
    }
    let reps = match a.num("--reps") {
        Some(r) if (r as usize) < head.plan.reps => {
            eprintln!(
                "--reps {r} is fewer than the ledger's {}; a resume may only add reps",
                head.plan.reps
            );
            return 2;
        }
        r => r,
    };
    let passes_only = a.has("--resume-passes");
    if let Some(why) = ram_backed_refusal() {
        eprintln!("bench run: refused: {why}");
        return 2;
    }
    // Then as a run: the root, the scan floor's file under a bound, the
    // bound, the capture, and the refusal before anything is measured.
    let root = match run::prepare_root() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("bench run: {e}");
            return 1;
        }
    };
    if bound_bytes.is_some() {
        let bytes = run::scan_floor_bytes(
            head.plan.top,
            head.plan.keys.key_len() + head.plan.value_size,
        );
        let path = match run::write_scan_floor(&root, bytes) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("bench run: the scan floor's file: {e}");
                return 1;
            }
        };
        if let Err(e) = run::drop_cache(&path) {
            eprintln!("bench run: the scan floor's file: {e}");
            return 1;
        }
    }
    let bound = match bound_bytes.map(enter_bound).transpose() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("bench run: {e}");
            let _ = std::fs::remove_dir_all(&root);
            return 1;
        }
    };
    let mut machine = env::capture();
    machine.mem_limit_bytes = bound.as_ref().map(Bound::limit);
    let refused = match run::build_of(&head.plan.arms) {
        Ok(build) => ledger::refusal(&head, run::sha(), run::rustc(), &build, &machine),
        Err(e) => Some(e),
    };
    if let Some(why) = refused {
        eprintln!("bench run: refused: {why}");
        let _ = std::fs::remove_dir_all(&root);
        return 1;
    }
    let mut plan = head.plan.clone();
    plan.bound = bound;
    if let Some(r) = reps {
        plan.reps = r as usize;
    }
    eprintln!(
        "bench run: resuming {} ({} scale, {} reps, arms {}, {} earlier sittings{}{})",
        ledger.dir().display(),
        plan.scale.as_str(),
        plan.reps,
        plan.arms.join(","),
        head.resumptions.len() + 1,
        match machine.mem_limit_bytes {
            Some(b) => format!(", bound {b} bytes"),
            None => String::new(),
        },
        if passes_only {
            ", a cut rep's passes kept"
        } else {
            ""
        }
    );
    let mut log = |s: &str| eprintln!("{s}");
    let resume = run::Resume {
        ledger,
        head,
        passes_only,
    };
    match run::run(&plan, machine, &mut log, Some(&out), &root, Some(resume)) {
        Ok(row) => finish(row, &out),
        Err(e) => {
            eprintln!("run failed: {e}");
            1
        }
    }
}

fn cmd_run(a: Args) -> i32 {
    // The engine this binary links, its features first, at the head of
    // every run: a row of the build with the cipher is no row of the
    // build without it, and the row's `build` carries the same.
    eprintln!(
        "bench: supdb {} with features: {}",
        run::sha(),
        run::features()
    );
    if let Err(e) = known(&a, "run") {
        eprintln!("bench run: {e}\n\n{USAGE}");
        return 2;
    }
    if let Some(dir) = a.get("--resume").map(PathBuf::from) {
        return cmd_resume(&dir, a);
    }
    if a.has("--resume-passes") {
        eprintln!("--resume-passes is for --resume DIR\n\n{USAGE}");
        return 2;
    }
    if let Some(why) = ram_backed_refusal() {
        eprintln!("bench run: refused: {why}");
        return 2;
    }
    let Some(scale) = a.get("--scale").and_then(Scale::parse) else {
        eprintln!("--scale quick|full|ooc is required\n\n{USAGE}");
        return 2;
    };
    // The bound is the ooc scale's and nothing else's: a quick or full row
    // under one would land in its class with the bound in it, and the
    // bounded scale without one would measure the machine's memory and
    // call it a bound.
    let bounded = scale == Scale::Ooc;
    match (bounded, a.get("--bound")) {
        (true, None) => {
            eprintln!("--bound BYTES is required at --scale ooc\n\n{USAGE}");
            return 2;
        }
        (false, Some(_)) => {
            eprintln!("--bound is for --scale ooc alone\n\n{USAGE}");
            return 2;
        }
        _ => {}
    }
    let min_pass = match min_pass_arg(&a) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            return 2;
        }
    };
    let pass_limit = match pass_limit_arg(&a) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            return 2;
        }
    };
    if !bounded && a.get("--ops-div").is_some() {
        eprintln!("--ops-div is for --scale ooc alone\n\n{USAGE}");
        return 2;
    }
    let ops_div = match a.get("--ops-div") {
        Some(_) => match a.num("--ops-div") {
            Some(d) if d >= 1 => d,
            _ => {
                eprintln!("--ops-div takes a divisor of at least 1\n\n{USAGE}");
                return 2;
            }
        },
        None => run::OOC_OPS_DIV,
    };
    // The keys' shape, refused here with the other options: an unknown one
    // would otherwise be a row of numbered keys under a flag that said not.
    let keys = match a.get("--keys") {
        Some(text) => match supdb_bench::workload::KeyShape::parse(text) {
            Some(k) => k,
            None => {
                eprintln!("--keys takes numbered, ids or long\n\n{USAGE}");
                return 2;
            }
        },
        None => supdb_bench::workload::KeyShape::Numbered,
    };
    // The bound's number, checked before anything is written: a bound
    // that is refused costs no scan floor's file, and the floor file is
    // written and synced before the bound is entered.
    let bound_bytes = match bound_arg(&a) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("bench run: {e}");
            return 1;
        }
    };
    let arms: Vec<String> = match a.get("--arms") {
        // The stores encrypted at rest, each beside its plain twin, both
        // guarantee groups: one name for the list, so that the row and the
        // check that opens every arm of it run the same arms.
        Some("enc") => engines::ENC_ARMS
            .iter()
            .chain(engines::ENC_BUFFERED_ARMS.iter())
            .map(|s| s.to_string())
            .collect(),
        Some(list) => list
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        None if bounded => engines::OOC_ARMS.iter().map(|s| s.to_string()).collect(),
        // The roster, less an arm that cannot take the keys' shape: a row
        // of that shape is a series of its own, without it.
        None => engines::ARMS
            .iter()
            .filter(|a| engines::takes_record(a, keys.key_len(), run::VALUE_SIZE))
            .map(|s| s.to_string())
            .collect(),
    };
    if arms.is_empty() {
        eprintln!("--arms names no arm\n\n{USAGE}");
        return 2;
    }
    if let Some(a) = arms
        .iter()
        .find(|a| !engines::takes_record(a, keys.key_len(), run::VALUE_SIZE))
    {
        eprintln!(
            "bench run: {a} cannot take the {} keys: {}",
            keys.name(),
            engines::why_not(keys.key_len(), run::VALUE_SIZE)
        );
        return 2;
    }
    let mut value_size = run::VALUE_SIZE;
    if let Some(text) = a.get("--value-size") {
        match a.num("--value-size") {
            Some(v) if (1..=1 << 20).contains(&v) => value_size = v as usize,
            _ => {
                eprintln!(
                    "--value-size takes a length in bytes from 1 to 1 MiB, not {text:?}\n\n{USAGE}"
                );
                return 2;
            }
        }
    }
    // The top before the bound, since the scan floor's file is sized by
    // it and written before the bound is entered; the full scale's top is
    // sized from the machine, read here once and again under the bound
    // below, where the row's capture is.
    let top = a.num("--top").unwrap_or(match scale {
        // Fixed, so that every quick row is of one ladder.
        Scale::Quick => 300_000,
        Scale::Full => run::full_top(env::capture().mem_total_kb, keys.key_len() + value_size),
        // The two rungs either side of a bound of a gigabyte or two at
        // the suite's hundred-and-sixteen bytes a record.
        Scale::Ooc => 10_000_000,
    });
    let bottom = match a.num("--bottom") {
        Some(b) => {
            // Refused rather than run, because a bottom above the top
            // leaves an empty ladder, and a row with no measurements in it
            // is a run that reports having measured.
            if supdb_bench::ladder_from(b, top).is_empty() {
                eprintln!(
                    "--bottom {b} is above the top rung {top}, so the ladder is empty\n\n{USAGE}"
                );
                return 2;
            }
            Some(b)
        }
        None if bounded => Some(3_000_000),
        None => None,
    };
    let reps = match a.num("--reps") {
        // Rep 0 is the warmup and is not recorded, so a plan needs at least
        // one more or it writes a row with no measurements.
        Some(r) if r < 1 => {
            eprintln!("--reps must be at least 1\n\n{USAGE}");
            return 2;
        }
        r => r,
    };
    // The values' length and compressibility, the passes and the process a
    // pass runs in, each refused here, before anything is made: a refusal
    // leaves no root and no group behind, and the plan printed below is
    // the run's under every option. The suite's 100 bytes, half of each a
    // phrase that compresses, unless named; a row of either named is a
    // series of its own (`Row::class`).
    let mut arms = arms;
    let mut compress = run::COMPRESS;
    if let Some(text) = a.get("--compress") {
        match text.parse::<f64>() {
            Ok(c) if (0.0..=1.0).contains(&c) => compress = c,
            _ => {
                eprintln!("--compress takes a fraction from 0 to 1, not {text:?}\n\n{USAGE}");
                return 2;
            }
        }
    }
    // A row of other values leaves out the arms that take only the
    // suite's records, and refuses one named.
    if value_size != run::VALUE_SIZE {
        if a.get("--arms").is_some() {
            if let Some(arm) = arms
                .iter()
                .find(|arm| !engines::takes_record(arm, keys.key_len(), value_size))
            {
                eprintln!(
                    "--arms names {arm}, which takes {}-byte values alone, not {value_size}\n\n{USAGE}",
                    run::VALUE_SIZE,
                );
                return 2;
            }
        }
        arms.retain(|arm| engines::takes_record(arm, keys.key_len(), value_size));
    }
    // A bounded row leaves out an arm the bound has no room for, and refuses
    // one named, before a pass of the roster's hours is spent.
    let rungs = supdb_bench::ladder_from(bottom.unwrap_or(0), top);
    let no_room = |arm: &String| engines::no_room(arm, &rungs, bound_bytes);
    if a.get("--arms").is_some() {
        if let Some((arm, why)) = arms.iter().find_map(|a| Some((a, no_room(a)?))) {
            eprintln!("--arms names {arm}, and {why}\n\n{USAGE}");
            return 2;
        }
    }
    arms.retain(|arm| no_room(arm).is_none());
    // A release's row: every pass of the series and the held-out workload,
    // which no pairing and no other row reads (`Passes::heldout`).
    let mut passes = None;
    if a.has("--release") {
        if a.get("--passes").is_some() {
            eprintln!("--release is a row of every pass, and takes no --passes\n\n{USAGE}");
            return 2;
        }
        passes = Some(run::Passes::release());
    }
    // A row of some passes is not a row of the series: the gate's window
    // and the figures read `<out>/<scale>/`, and a row there that lacks most
    // of its quantities would stand in both as one of the last ten. It is
    // written under `<out>/passes/<scale>/`, its ledger beside it.
    let some_passes = a.get("--passes").is_some() || a.get("--without").is_some();
    if let Some(list) = a.get("--passes") {
        match run::Passes::parse(list).and_then(|p| p.under(bounded)) {
            Ok(p) => passes = Some(p),
            Err(e) => {
                eprintln!("{e}\n\n{USAGE}");
                return 2;
            }
        }
    }
    // The row's passes less some: what a pairing's head runs where its
    // base does not name them (`Passes::without`).
    if let Some(list) = a.get("--without") {
        if a.get("--passes").is_some() || a.has("--release") {
            eprintln!("--without takes passes out of the row, and goes with neither --passes nor --release\n\n{USAGE}");
            return 2;
        }
        match run::Passes::of(scale).without(list) {
            Ok(p) => passes = Some(p),
            Err(e) => {
                eprintln!("{e}\n\n{USAGE}");
                return 2;
            }
        }
    }
    let fresh = if a.has("--fresh-process") {
        Some(true)
    } else if a.has("--one-process") {
        Some(false)
    } else {
        None
    };
    if bounded && fresh == Some(false) {
        eprintln!("bench run: {ONE_PROCESS_BOUND}");
        return 2;
    }
    if arms.is_empty() {
        eprintln!("bench run: no arm of the roster takes these records\n\n{USAGE}");
        return 2;
    }
    // What the run would measure, and nothing measured: the arms and the
    // rungs as this run chose them, which are the tests of the duet
    // (`scripts/duet.py`).
    // The scan floor's file: the top rung's records as this run writes
    // them, the one figure the plan prints and the file is written to.
    let floor_bytes = run::scan_floor_bytes(top, keys.key_len() + value_size);
    if a.has("--print-plan") {
        let rungs: Vec<String> = supdb_bench::ladder_from(bottom.unwrap_or(0), top)
            .iter()
            .map(u64::to_string)
            .collect();
        println!("arms {}", arms.join(","));
        println!("rungs {}", rungs.join(","));
        // The top the scale chose and the bytes of the scan floor's file,
        // each from the records this run writes.
        println!("top {top}");
        println!("floor {floor_bytes}");
        // The passes the run would take, `threads-held` among them where
        // the row's threaded mixes are on.
        println!(
            "passes {}",
            passes
                .unwrap_or_else(|| run::Passes::of(scale))
                .on()
                .join(",")
        );
        return 0;
    }
    let out = PathBuf::from(a.get("--out").unwrap_or("runs"));

    // The root and, under a bound, the scan floor's file first: the file
    // is the top rung's bytes, written and synced outside the group and
    // dropped from the cache, so the group's first charge is the floors'
    // own reads of it and not a gigabyte of dirty pages the bound would
    // have to write back to make room for them.
    let root = match run::prepare_root() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("bench run: {e}");
            return 1;
        }
    };
    if bounded {
        let path = match run::write_scan_floor(&root, floor_bytes) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("bench run: the scan floor's file: {e}");
                return 1;
            }
        };
        // Dropped here and not by the writer: the unbounded floor keeps
        // its pages, and the advice refuses off Linux.
        if let Err(e) = run::drop_cache(&path) {
            eprintln!("bench run: the scan floor's file: {e}");
            return 1;
        }
    }
    // Then the bound: before the machine capture, the plan's threads and
    // every allocation the row will charge to it. Its refusal has the
    // ENOSPC refusal's shape -- before the floors, with no row written --
    // so a bounded row is never written without its bound in it, and the
    // fresh root goes with the refusal, as `run` removes it at its end.
    let bound = match bound_bytes.map(enter_bound).transpose() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("bench run: {e}");
            let _ = std::fs::remove_dir_all(&root);
            return 1;
        }
    };
    let mut machine = env::capture();
    machine.mem_limit_bytes = bound.as_ref().map(Bound::limit);
    let mut plan = run::Plan::new(scale, arms, top, machine.cpus);
    plan.bound = bound;
    plan.ops_div = if bounded { ops_div } else { 1 };
    // Bounded, and no divisor named: each rung's follows its store's ratio
    // to the bound, from the default as the base (`Plan::at_rung`).
    plan.ratio_div = bounded && a.get("--ops-div").is_none();
    if let Some(b) = bottom {
        plan.bottom = b;
    }
    if let Some(r) = reps {
        plan.reps = r as usize;
    }
    plan.keys = keys;
    plan.value_size = value_size;
    plan.compress = compress;
    if let Some(p) = passes {
        plan.passes = p;
    }
    let out = if some_passes {
        out.join(row::PASSES_DIR)
    } else {
        out
    };
    let out = if pass_limit.is_some() {
        out.join(run::LIMITED_DIR)
    } else {
        out
    };
    if let Some(f) = fresh {
        plan.fresh_process = f;
    }
    if let Some(m) = min_pass {
        plan.min_pass_secs = m;
    }
    if let Some(l) = pass_limit {
        if l < plan.min_pass_secs {
            eprintln!(
                "--pass-limit {l} is under the least a pass lasts, {} s\n\n{USAGE}",
                plan.min_pass_secs
            );
            return 2;
        }
        plan.pass_limit_secs = Some(l);
    }

    // The rungs, not just the top: with a bottom set, the top alone does not
    // say what was measured, and this line is the only record of the plan a
    // run that never finishes leaves behind.
    let rungs = supdb_bench::ladder_from(plan.bottom, top);
    eprintln!(
        "bench run: scale {} on {} ({} reps, rungs {}, arms {}{}{}{}{}{})",
        scale.as_str(),
        machine.cpu_model,
        plan.reps,
        rungs
            .iter()
            .map(|r| r.to_string())
            .collect::<Vec<_>>()
            .join(","),
        plan.arms.join(","),
        match machine.mem_limit_bytes {
            Some(b) => format!(", bound {b} bytes, ops divided by {}", plan.ops_div),
            None => String::new(),
        },
        match plan.keys {
            supdb_bench::workload::KeyShape::Numbered => String::new(),
            k => format!(", {} for keys", k.name()),
        },
        if plan.min_pass_secs == run::MIN_PASS_SECS {
            String::new()
        } else {
            format!(
                ", passes of at least {} ms where the series' are {} ms",
                plan.min_pass_secs * 1e3,
                run::MIN_PASS_SECS * 1e3
            )
        },
        match plan.pass_limit_secs {
            Some(l) => format!(", mixes cut at {l} s"),
            None => String::new(),
        },
        run::left_out(&plan)
            .iter()
            .map(|(a, why)| format!("; {a} left out: {why}"))
            .collect::<String>()
    );
    eprintln!("bench run: {}", run::asks(&plan, &root));
    // The first engine's library, which the run opens and does not link:
    // what it was built from and by, before anything is measured.
    if plan
        .arms
        .iter()
        .any(|a| supdb_bench::cells::FIRST.contains(&a.as_str()))
    {
        match supdb_bench::v0::stamp() {
            Ok(s) => eprintln!("bench run: the first engine's library is {s}"),
            Err(e) => {
                eprintln!("run failed: {e}");
                return 1;
            }
        }
    }
    let mut log = |s: &str| eprintln!("{s}");
    match run::run(&plan, machine, &mut log, Some(&out), &root, None) {
        Ok(row) => finish(row, &out),
        Err(e) => {
            eprintln!("run failed: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bound that is not a whole number of mebibytes is refused naming
    /// it, since the class names the bound in exact mebibytes; a whole one
    /// passes, and one below the floors' need is refused as such first.
    #[test]
    fn a_bound_not_in_whole_mebibytes_is_refused() {
        let args = |b: &str| Args(vec!["--bound".to_string(), b.to_string()]);
        assert_eq!(
            bound_arg(&args("1610612737")).unwrap_err(),
            "--bound 1610612737 is not a whole number of mebibytes"
        );
        assert_eq!(bound_arg(&args("1610612736")).unwrap(), Some(1610612736));
        let low = bound_arg(&args("67108864")).unwrap_err();
        assert!(
            low.starts_with("refused: --bound 67108864 is below"),
            "{low}"
        );
        let text = bound_arg(&args("64MiB")).unwrap_err();
        assert!(text.contains("takes a number"), "{text}");
        assert_eq!(bound_arg(&Args(vec![])).unwrap(), None);
    }

    /// An argument a command does not take, a number that is none and a value
    /// left out are refused by name.
    #[test]
    fn an_argument_that_is_not_the_commands_is_refused() {
        let of = |command: &str, line: &str| {
            let args = line.split_whitespace().map(String::from).collect();
            known(&Args(args), command)
        };
        let run = "--scale quick --top 1_000_000 --reps 3 --arms supdb --fresh-process --out d";
        assert_eq!(of("run", run), Ok(()));
        assert_eq!(of("ab", "--arms a,b --size 10 --pairs count"), Ok(()));
        assert_eq!(of("long", "--workloads moves --quarter --secs 1.5"), Ok(()));
        for (command, line, why) in [
            (
                "run",
                "--top 1e6",
                "--top takes a whole number, not \"1e6\"",
            ),
            ("ab", "--reps 3o", "--reps takes a whole number, not \"3o\""),
            ("run", "--size 10", "takes no --size"),
            ("ab", "--top 10", "takes no --top"),
            ("ab", "--rep 3", "takes no --rep"),
            ("run", "quick", "takes no quick"),
            ("run", "--scale quick --top", "--top takes a value"),
            ("ab", "--size 1 --size 2", "--size is given twice"),
            ("long", "--workload moves", "takes no --workload"),
            ("long", "--quarter --quarter", "--quarter is given twice"),
            ("run", "--quarter", "takes no --quarter"),
        ] {
            assert_eq!(of(command, line), Err(why.to_string()), "{line}");
        }
    }

    /// A command that reads rows refuses a path it would not read, a flag it
    /// does not take and a value left out, before it reads any.
    #[test]
    fn a_row_a_command_would_not_read_is_refused() {
        let args = |line: &str| Args(line.split_whitespace().map(String::from).collect());
        let row = "runs/none.json";
        assert_eq!(cmd_cells(args(row)), 2);
        assert_eq!(cmd_figures(args(row)), 2);
        let of = |line: &str, rows| only(&args(line), "gate", &["--runs"], &["--cut"], rows);
        assert_eq!(of("a.json --cut --runs d", 1), Ok(()));
        assert_eq!(of("--runs d", 0), Ok(()));
        for (line, rows, why) in [
            ("a.json", 0, "bench gate takes no a.json here"),
            ("a.json b.json", 1, "bench gate takes no b.json here"),
            ("a.json --cu", 1, "bench gate takes no --cu here"),
            ("a.json --runs", 1, "--runs takes a value"),
        ] {
            assert_eq!(of(line, rows), Err(why.to_string()), "{line}");
        }
    }

    /// The usage names every pass a line may, in the order they are taken.
    #[test]
    fn the_usage_names_every_pass() {
        let list = USAGE.split("--passes a comma-separated subset of ").nth(1);
        let list = list.unwrap().split(" (default").next().unwrap();
        let named: Vec<&str> = list.split(',').map(str::trim).collect();
        assert_eq!(named, run::Passes::NAMES);
    }
}
