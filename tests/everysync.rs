//! Every sync a store issues, failed in turn: the failure is kept and the
//! store reopens to what its calls returned.
//!
//! "A failed sync or barrier of the store's files is kept" is a claim
//! about every sync, and a test of the syncs somebody listed holds the
//! list. This one holds the claim by enumeration: the tests' file layer
//! (`tests/cutfs`) is bound under every call of the binary that syncs, so
//! one workload wide enough to take every kind of sync is counted with
//! nothing failed, and then run again once for each sync it issued, with
//! that sync failed as a device fails one.
//!
//! The layer binds this binary's calls, and the count is the process's:
//! the binary is its own.
#![cfg(target_os = "linux")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use supdb::{Db, Options, Reader, SyncPolicy};

mod common;
mod cutfs;

use common::{scratch, wait_for, wait_for_with};

const KEPT: &str = "the store refuses every commit, sync, flush and settle until it is reopened";

/// The calls of the layer's that are a sync or start one: `fsync`,
/// `fdatasync`, a `sync_file_range` that waits, and `writeback`, one that
/// starts a writeback and waits for nothing.
fn is_sync(what: &str) -> bool {
    matches!(
        what,
        "fsync" | "fdatasync" | "sync_file_range" | "writeback"
    )
}

/// A sync's kind: its call, the file by the letters its name begins with
/// (`dir` for the store's directory), and the thread that issued it --
/// the writer (the test's own thread), a thread of the store's by its
/// name (`supdb-seal` and `supdb-merge` for a seal's and a merge's), or
/// `worker`, a thread the store names nothing.
fn kind(root: &Path, writer: std::thread::ThreadId, what: &str, p: &Path) -> Option<String> {
    if !is_sync(what) {
        return None;
    }
    let file = if p == root {
        "dir".to_string()
    } else {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
            .chars()
            .take_while(|c| c.is_ascii_alphabetic() || *c == '.')
            .collect()
    };
    let name = common::panics::on();
    let who = match name.as_deref() {
        _ if std::thread::current().id() == writer => "writer",
        Some(n) if n.starts_with("supdb-") => n,
        _ => "worker",
    };
    Some(format!("{what} {file} by {who}"))
}

/// The writes of a commit.
const PER: usize = 4;

/// A workload's shape: how many commits, and whether every record is of
/// one length, which the stride form asks of a partition.
#[derive(Clone, Copy)]
struct Shape {
    commits: usize,
    fixed: bool,
    /// Whether a flush comes behind the first commit, ahead of any other
    /// seal: the one that makes the store's first partition, answered ahead
    /// of its syncs.
    early: bool,
}

impl Shape {
    /// Thirds: keys rising, which an ordered run takes; keys below them in
    /// no order, which the log takes; and the two by turns, which leaves a
    /// run at every other commit. A key is written once.
    fn key(&self, c: usize, j: usize) -> Vec<u8> {
        match (c * 3) / self.commits {
            0 => format!("m{c:05}-{j}"),
            1 => format!("b{:05}-{c:05}-{j}", (c * 7919) % 10007),
            _ if c.is_multiple_of(2) => format!("z{c:05}-{j}"),
            _ => format!("c{:05}-{c:05}-{j}", (c * 7919) % 10007),
        }
        .into_bytes()
    }

    fn val(&self, c: usize, j: usize) -> Vec<u8> {
        let reps = if self.fixed { 8 } else { 8 + (c * 7 + j) % 23 };
        format!("v{c:05}-{j}-").repeat(reps).into_bytes()
    }
}

/// What a workload's calls answered.
#[derive(Default)]
struct Told {
    /// Each call by name, its answer, and whether the failure had been
    /// made when the call began.
    answers: Vec<(String, supdb::Result<()>, bool)>,
    /// The commits a call that returned `Ok` promised a crash keeps.
    acked: usize,
    /// The commits that may stand: each that answered `Ok` before any call
    /// failed, and the first commit that failed, whose batch may be on
    /// the log behind the sync that failed.
    done: usize,
    /// Whether a call has answered an error.
    failed: bool,
    /// Whether the store was made: a sync of the creation's own that fails
    /// fails the creation.
    created: bool,
    /// The form builds the store counted failed, and those it tried again.
    builds: [u64; 2],
    /// The builds at a merge's output finish (`ZFinish::build`) that
    /// built, and those that failed.
    finish: [u64; 2],
    /// Where the last calls begin in `answers`, behind a wait for every
    /// build of a form file to be collected, and whether the failure had
    /// been made when that wait began.
    last: (usize, bool),
}

impl Told {
    /// A call's answer taken in: `promises` where its `Ok` says a crash
    /// keeps every commit made so far.
    fn call(&mut self, what: String, promises: bool, before: bool, r: supdb::Result<()>) {
        match &r {
            Ok(()) if promises && !self.failed => self.acked = self.done,
            Ok(()) => {}
            Err(_) => self.failed = true,
        }
        self.answers.push((what, r, before));
    }
}

/// The workload: `shape.commits` commits of `PER` writes, a seal, a flush,
/// a sync or a settle behind every few, a conversion of a form file asked
/// for where the stride form is forced, and a flush, a settle, a sync and
/// a commit at the end. `fired` says whether the failure has been made.
fn workload(
    d: &Path,
    opts: &Options,
    s: &cutfs::Session,
    shape: Shape,
    fired: &AtomicBool,
) -> Told {
    let mut told = Told::default();
    let mut db = match Db::create(d, opts.clone()) {
        Ok(db) => db,
        Err(e) => {
            told.answers.push(("create".into(), Err(e), false));
            s.cut_now();
            return told;
        }
    };
    told.created = true;
    let always = matches!(opts.sync, SyncPolicy::Always);
    let n = shape.commits;
    let made = || fired.load(Ordering::SeqCst);
    for c in 0..n {
        for j in 0..PER {
            let (k, v) = (shape.key(c, j), shape.val(c, j));
            // A put leaves a run, so the first third makes none, but for
            // the commit whose flush is to seal a table.
            if (c + j) % 5 == 0 && (c * 3) / n > 0 || shape.early && c == 0 {
                db.put(&k, &v);
            } else {
                db.append(&k, &v);
            }
        }
        let before = made();
        let r = db.commit();
        if !told.failed {
            // The first that fails may stand.
            told.done = c + 1;
        }
        told.call(format!("commit {c}"), always, before, r);
        if c == 0 && shape.early {
            let before = made();
            told.call("the first flush".into(), true, before, db.flush());
        }
        // The controller's clock, where the arm holds it: a tick a commit,
        // which is what reads the store past its budget.
        if let Some(inject) = &opts.zpages_inject {
            inject.advance(std::time::Duration::from_millis(100));
        }
        let before = made();
        match c % 11 {
            3 => told.call(
                format!("the seal after commit {c}"),
                false,
                before,
                db.seal(),
            ),
            5 => told.call(
                format!("the flush after commit {c}"),
                true,
                before,
                db.flush(),
            ),
            7 => told.call(
                format!("the sync after commit {c}"),
                true,
                before,
                db.sync(),
            ),
            9 => told.call(
                format!("the settle after commit {c}"),
                false,
                before,
                db.settle(),
            ),
            // Where the form is forced: under the controller the call
            // waits for nothing and answers nothing.
            10 if opts.zpages == supdb::ZPages::Always => told.call(
                format!("the wait for builds after commit {c}"),
                false,
                before,
                db.zpages_settle(),
            ),
            _ => {}
        }
        if c % 6 == 4 && opts.zpages_stride == supdb::ZStride::Forced {
            // A partition asked to change form, which is a build whose
            // file is written back, waited for and dropped; the settle
            // waits for it.
            db.zpages_convert_ask(c / 6);
            let before = made();
            told.call(
                format!("the settle behind a conversion after commit {c}"),
                false,
                before,
                db.settle(),
            );
        }
    }
    // The builds of form files collected before the last calls: a settle
    // waits for the seals and the merges in flight and for no build, whose
    // outcome the segment work takes in at its next turn, so the last
    // calls are the ones a build's failure is held to.
    let before = made();
    wait_for_with(
        || {
            let z = db.zpage_counts();
            z.build_starts == z.build_collected
        },
        || {
            let z = db.zpage_counts();
            format!(
                "a build of a form file collected: {} started, {} collected",
                z.build_starts, z.build_collected
            )
        },
    );
    told.last = (told.answers.len(), before);
    let before = made();
    told.call("the last flush".into(), true, before, db.flush());
    let before = made();
    told.call("the last settle".into(), false, before, db.settle());
    let before = made();
    told.call("the last sync".into(), true, before, db.sync());
    let before = made();
    told.call("the last commit".into(), false, before, db.commit());
    let z = db.zpage_counts();
    told.builds = [z.build_failed, z.build_retries];
    told.finish = [z.finish_builds, z.finish_failed];
    s.cut_now();
    drop(db);
    told
}

fn read_vec(db: &Reader, key: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    db.read_all(key, common::vf(&mut |v| out.push(v.to_vec())))
        .unwrap();
    out
}

/// The store at `d` holds the first `p` commits whole and nothing of any
/// commit after, for some `p` from `at_least` to `at_most`.
fn holds_a_prefix(
    d: &Path,
    opts: &Options,
    shape: Shape,
    at_least: usize,
    at_most: usize,
) -> Result<usize, String> {
    let db = Db::open(d, opts.clone()).map_err(|e| format!("the open: {e}"))?;
    let mut p = None;
    for c in 0..shape.commits {
        let mut got = [false; PER];
        for (j, g) in got.iter_mut().enumerate() {
            let v = read_vec(&db, &shape.key(c, j));
            *g = !v.is_empty();
            if *g && v != vec![shape.val(c, j)] {
                return Err(format!("commit {c}, write {j}: reads {} values", v.len()));
            }
        }
        let whole = got.iter().all(|g| *g);
        if !whole && got.iter().any(|g| *g) {
            return Err(format!("commit {c} is held in part: {got:?}"));
        }
        match (whole, p) {
            (false, None) => p = Some(c),
            (true, Some(p)) => {
                return Err(format!("commit {c} is held past commit {p}, which is not"))
            }
            _ => {}
        }
    }
    let p = p.unwrap_or(shape.commits);
    if p < at_least || p > at_most {
        return Err(format!(
            "holds {p} commits, where {at_least} were promised and {at_most} may stand"
        ));
    }
    Ok(p)
}

/// One store's options, its workload's shape, and the kinds of sync the
/// workload is held to issuing (`kind`): the premise, so that a workload
/// that stops reaching a kind is red and not narrow.
struct Arm {
    name: &'static str,
    opts: Options,
    shape: Shape,
    kinds: Vec<&'static str>,
    /// Whether the arm is held to building form files at its merges'
    /// output finish (`Options::zpages_build_at_finish`), and to one such
    /// build's sync failed.
    finish: bool,
}

/// The kinds every store issues: the log's, both slots', and the
/// directory's by the writer, by the segment work and by a seal's or a
/// merge's thread.
const KINDS_ALL: &[&str] = &[
    "fdatasync wal by writer",
    "fdatasync manifest by supdb-maint",
    "fdatasync manifest.alt by supdb-maint",
    "fsync dir by writer",
    "fsync dir by supdb-maint",
    "fsync dir by supdb-merge",
];

/// A store of files in the clear: a run's file by the writer and, closed,
/// by its seal; a seal's piece; a merge's output; a form file's build; and
/// the writebacks each of those starts behind its writes.
const KINDS_FILES: &[&str] = &[
    "fdatasync direct by writer",
    "fsync direct by supdb-seal",
    "fsync pcs by supdb-seal",
    "fsync compact by supdb-merge",
    "fdatasync zpg by supdb-zbuild",
    "writeback seal by supdb-seal",
    "writeback compact by supdb-merge",
    "writeback direct by supdb-seal",
    "writeback zpg by supdb-zbuild",
];

/// A store kept in one file: the data file's, by a seal's or a merge's
/// thread and by a form file's build.
const KINDS_ONE: &[&str] = &[
    "fdatasync direct by writer",
    "fdatasync store.one by supdb-seal",
    "fdatasync store.one by supdb-merge",
    "fdatasync store.one by supdb-zbuild",
    "writeback store.one by supdb-seal",
    "writeback store.one by supdb-merge",
    "writeback store.one by supdb-zbuild",
];

/// Under a cipher a file is written in memory and reaches the directory
/// as an envelope, synced by whoever wrote it.
#[cfg(feature = "cipher")]
const KINDS_CIPHER: &[&str] = &[
    "fsync x by supdb-seal",
    "fsync x by supdb-merge",
    "fsync x by supdb-zbuild",
];

/// The wide arm's own: the run's file by the thread behind its writer,
/// and a conversion's file written back and waited for.
const KINDS_WIDE: &[&str] = &[
    "fdatasync direct by supdb-helper",
    "sync_file_range zpg by supdb-zbuild",
];

fn arms() -> Vec<Arm> {
    let base = |sync: SyncPolicy| Options {
        sync,
        seal_bytes: 4 << 10,
        partition_bytes: Some(8 << 10),
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        ..common::options()
    };
    #[cfg(feature = "cipher")]
    let cipher = |o: Options| Options {
        encryption: supdb::Encryption::Cipher(supdb::StoreCipher::new(
            common::Gcm::new(&[0x5a; 32]),
            common::Gcm::new,
        )),
        ..o
    };
    let shape = Shape {
        commits: 120,
        fixed: false,
        early: false,
    };
    let of = |o: &Options| -> Vec<&'static str> {
        let own = if o.one_file { KINDS_ONE } else { KINDS_FILES };
        KINDS_ALL.iter().chain(own).copied().collect()
    };
    let arm = |name, opts: Options| Arm {
        name,
        kinds: of(&opts),
        opts,
        shape,
        finish: false,
    };
    let mut v = vec![
        arm("always", base(SyncPolicy::Always)),
        arm("every", base(SyncPolicy::EveryN(3))),
        arm("held", base(SyncPolicy::Explicit)),
    ];
    // Under a switch of the tests' (`common::options`) the three above are
    // the switch's stores; the rest name their own and run once, in the
    // group with no switch.
    if common::one_file_switch() || common::stride_switch() {
        return v;
    }
    // No log: a commit syncs nothing and its answer promises nothing, and a
    // `sync` is a flush.
    let mut unlogged = arm("unlogged", base(SyncPolicy::Unlogged));
    unlogged.kinds.retain(|k| !k.ends_with("by writer"));
    v.push(unlogged);
    v.push(arm(
        "one",
        Options {
            one_file: true,
            ..base(SyncPolicy::Always)
        },
    ));
    let mut wide = arm(
        "wide",
        Options {
            zpages_stride: supdb::ZStride::Forced,
            segment: supdb::SegmentOptions {
                sync_ahead: 4096,
                ..base(SyncPolicy::Always).segment
            },
            ..base(SyncPolicy::Always)
        },
    );
    wide.shape.fixed = true;
    wide.kinds.extend(KINDS_WIDE);
    v.push(wide);
    // The names of the first flush's segments, synced on a thread of their
    // own (`Maint::names_begin`), where a read may ask for a copy of them.
    #[cfg(target_os = "linux")]
    v.push(Arm {
        name: "early",
        opts: common::files(base(SyncPolicy::Always)),
        shape: Shape {
            commits: 30,
            fixed: false,
            early: true,
        },
        kinds: vec!["fsync dir by supdb-names"],
        finish: false,
    });
    // The form under the controller, as shipped, past a budget nothing
    // fits: a merge builds each output's form file as the output is
    // finished, on a thread of the merge's making that no collector of
    // the controller's builds takes in (`ZFinish::build`). The arms that
    // force the form never take that path.
    // In files, and in the store's one file, where the build's sync is
    // the data file's.
    for (name, one_file) in [("finish", false), ("finish-one", true)] {
        let inject = Arc::new(supdb::ZInject::new());
        inject.set_budget(1);
        let mut finish = arm(
            name,
            Options {
                zpages: supdb::ZPages::Auto,
                zpages_inject: Some(inject),
                one_file,
                ..common::files(base(SyncPolicy::Always))
            },
        );
        finish.finish = true;
        // Records of one length, none in a block, which a build declines.
        finish.shape.fixed = true;
        v.push(finish);
    }
    // The arms under a cipher, where the library has one.
    #[cfg(feature = "cipher")]
    for (name, o) in [
        ("cipher", cipher(base(SyncPolicy::Always))),
        (
            "cipher-one",
            cipher(Options {
                one_file: true,
                ..base(SyncPolicy::EveryN(3))
            }),
        ),
    ] {
        let kinds = if o.one_file {
            KINDS_ALL.iter().chain(&KINDS_ONE[1..]).copied().collect()
        } else {
            KINDS_ALL.iter().chain(KINDS_CIPHER).copied().collect()
        };
        v.push(Arm {
            name,
            opts: o,
            shape,
            kinds,
            finish: false,
        });
    }
    v
}

fn clear(d: &Path) {
    for e in std::fs::read_dir(d).unwrap().flatten() {
        let _ = std::fs::remove_file(e.path());
    }
    std::fs::File::open(d).unwrap().sync_all().unwrap();
}

/// The kind whose failure the writer makes good itself: its fsync of the
/// directory behind a name of the log's or a run's, which a guard makes
/// again through a description of its own (`Db::dir_barrier`), so the
/// store keeps nothing unless the guard fails too. Every other
/// description open on the directory is owed the error, and whichever
/// meets it keeps it.
const GUARDED: &str = "fsync dir by writer";

/// The thread a settle does not join: a form file's build, whose outcome
/// the segment work takes in at its next turn.
const BUILDER: &str = "by supdb-zbuild";

/// Another: the thread that syncs an open run's file behind its writer
/// (`Options`' `sync_ahead`). A settle syncs nothing of the run and reads
/// the word that thread has stored (`Db::settle`), and the layer calls a
/// failure made before the failed call has returned to its thread: a
/// settle that began between the two answered `Ok`, rightly, and the
/// commit after it the failure. Held 20 ms there, three runs of the wide
/// arm failed so; the gate's load made the window once. What a settle
/// answers once the thread has stored its word is
/// `tests/durable.rs`'s, which waits for the store
/// (`a_settle_after_a_run_helpers_failed_sync_answers_it_and_keeps_it`).
const HELPER: &str = "by supdb-helper";

/// What the answers of a workload whose sync of `kind` was failed must be,
/// or what is wrong with them.
///
/// The failure is made on whichever thread issued the sync, and a call of
/// the writer's that had looked before it stays acknowledged, so an `Ok`
/// after the failure is no fault by itself; what a crash then keeps of it
/// is the reopen's to hold. The rules the answers are held to:
///
/// - from the first call that answers an error, every call answers the
///   kept failure;
/// - a settle that began after the failure was made answers it, since a
///   settle joins the work that met it -- but for a build's and the run
///   writer's helper's, which it does not join (`BUILDER`, `HELPER`), and
///   the guarded one (`GUARDED`);
/// - a wait for the form files (`Db::zpages_settle`) that began after
///   the failure answers it, a build's too, which it joins, but for the
///   guarded one;
/// - the last calls, made once every build is collected, answer a failure
///   made before that wait began, but for the guarded one.
///
/// A failure made after the last calls began has no call left to answer
/// it: `Ok(false)`, a run that held no answer to anything, which the
/// caller does not count as one that failed a sync of its kind.
fn kept_from_its_answer(told: &Told, kind: &str) -> Result<bool, String> {
    let mut from = told.answers.iter().position(|(_, r, _)| r.is_err());
    let mut sooner = |i: Option<usize>| from = [from, i].into_iter().flatten().min();
    if kind != GUARDED && !kind.ends_with(BUILDER) && !kind.ends_with(HELPER) {
        sooner(
            told.answers
                .iter()
                .position(|(what, _, fired)| *fired && what.contains("settle")),
        );
    }
    if kind != GUARDED {
        // The wait for every partition's form file joins the segment
        // work and the builds both (`Db::zpages_settle`).
        sooner(
            told.answers
                .iter()
                .position(|(what, _, fired)| *fired && what.contains("wait for builds")),
        );
        if told.last.1 {
            sooner(Some(told.last.0));
        }
    }
    let Some(from) = from else { return Ok(false) };
    for (what, r, _) in &told.answers[from..] {
        match r {
            Ok(()) => {
                return Err(format!(
                    "{what} answered Ok after the failure was to be kept"
                ))
            }
            Err(e) if !e.to_string().contains(KEPT) => {
                return Err(format!(
                    "{what} answered an error that is not the kept one: {e}"
                ))
            }
            Err(_) => {}
        }
    }
    Ok(true)
}

/// Has the first segment's sync of the run about to begin wait for the sync
/// of its names, where the arm is held to the thread that makes that one
/// (`Shape::early`): a table's names go to it where the segment work comes to
/// the seal before the segments' own syncs have returned, and to that work's
/// own thread otherwise, which a loaded machine makes of the seal it finds
/// (one run of the arm beside two other test programs). A run whose names are
/// never synced waits a while and goes on, for the premise to answer.
fn names_ahead(s: &cutfs::Session, shape: Shape) {
    if !shape.early {
        return;
    }
    let begun = AtomicBool::new(false);
    s.before_sync(Arc::new(move |what: &str, _: &Path| {
        let on = common::panics::on();
        if on.as_deref() == Some("supdb-names") {
            begun.store(true, Ordering::SeqCst);
        } else if what == "fsync" && on.as_deref() == Some("supdb-seal") {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !begun.load(Ordering::SeqCst) && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_micros(50));
            }
            begun.store(true, Ordering::SeqCst);
        }
    }));
}

/// The enumeration over one arm.
fn every_sync_of(arm: &Arm) {
    let Arm {
        name,
        opts,
        shape,
        kinds,
        finish,
    } = arm;
    let d = std::fs::canonicalize(scratch(&format!("everysync-{name}"))).unwrap();
    let s = cutfs::watch(&[&d]);
    let writer = std::thread::current().id();
    // The count, with nothing failed.
    let census: Arc<Mutex<BTreeMap<String, u64>>> = Default::default();
    let (c2, root) = (census.clone(), d.clone());
    s.fault(Box::new(move |w, p| {
        if let Some(k) = kind(&root, writer, w, p) {
            *c2.lock().unwrap().entry(k).or_default() += 1;
        }
        None
    }));
    let never = AtomicBool::new(false);
    names_ahead(&s, *shape);
    let told = workload(&d, opts, &s, *shape, &never);
    let bad: Vec<_> = told.answers.iter().filter(|(_, r, _)| r.is_err()).collect();
    assert!(bad.is_empty(), "{name}: with nothing failed: {bad:?}");
    assert_eq!(told.builds, [0, 0], "{name}: premise, no build failed");
    assert_eq!(told.finish[1], 0, "{name}: premise, no build failed");
    assert!(
        !*finish || told.finish[0] > 0,
        "{name}: premise, the merges built form files at their outputs' finish"
    );
    let census = census.lock().unwrap().clone();
    let total: u64 = census.values().sum();
    println!("{name}: {total} syncs of {} kinds", census.len());
    for (k, n) in &census {
        println!("  {n:5}  {k}");
    }
    // The premise at the fixture: every kind the arm names was issued.
    let missing: Vec<_> = kinds.iter().filter(|k| !census.contains_key(**k)).collect();
    assert!(
        missing.is_empty(),
        "{name}: the workload issued no sync of the kinds {missing:?}: {census:?}"
    );
    s.restore(cutfs::Mode::Drop);
    let mut failed_kinds: BTreeSet<String> = BTreeSet::new();
    let mut fails: Vec<String> = Vec::new();
    let mut runs = 0u64;
    // The syncs of the count that no run failed: each kind's `i`th, where
    // the run issued fewer than the count did.
    let mut skipped = 0u64;
    // The commits that answered `Ok` after the writer's guarded fsync of
    // the directory had failed (`GUARDED`), over every such run: the
    // window between the guard and whoever is owed the error and keeps
    // it, which the reopen holds each commit of to the device.
    let mut guarded_ok = 0usize;
    // The runs in which a build at a merge's output finish failed.
    let mut finish_failed = 0u64;
    // The runs whose failure was first made inside the drop.
    let mut unanswered = 0u64;
    // The runs in which a settle that began after the failure was held to
    // answering it: the failure's a thread's that a settle joins.
    let mut settles_held = 0u64;
    // Each kind's first, second, ... sync failed, to one past the count
    // made with nothing failed: the threads' order moves a count by a few
    // between runs, and a run that issues fewer of a kind fails none.
    for (kind_failed, &count) in &census {
        for i in 1..=count + 1 {
            // A power cut that drops what no sync covered, and one that
            // tears it, by turns.
            let mode = if runs.is_multiple_of(2) {
                cutfs::Mode::Drop
            } else {
                cutfs::Mode::Tear(runs * 977 + 1)
            };
            runs += 1;
            clear(&d);
            s.restore(cutfs::Mode::Drop);
            let fired = Arc::new(AtomicBool::new(false));
            let (f2, root, want) = (fired.clone(), d.clone(), kind_failed.clone());
            let mut left = i;
            s.fault(Box::new(move |w, p| {
                // Inside the layer's hook, which must not unwind.
                if left == 0 || kind(&root, writer, w, p).as_deref() != Some(want.as_str()) {
                    return None;
                }
                left -= 1;
                if left > 0 {
                    return None;
                }
                f2.store(true, Ordering::SeqCst);
                Some(libc::EIO)
            }));
            names_ahead(&s, *shape);
            let told = workload(&d, opts, &s, *shape, &fired);
            s.fault(Box::new(|_, _| None));
            let trail = s.cut_trail().unwrap_or_else(|| s.trail());
            s.restore(mode);
            if !fired.load(Ordering::SeqCst) {
                skipped += u64::from(i <= count);
                continue;
            }
            finish_failed += u64::from(told.finish[1] > 0);
            settles_held += u64::from(
                told.created
                    && kind_failed != GUARDED
                    && !kind_failed.ends_with(BUILDER)
                    && !kind_failed.ends_with(HELPER)
                    && told
                        .answers
                        .iter()
                        .any(|(what, _, fired)| *fired && what.contains("settle")),
            );
            if kind_failed == GUARDED {
                guarded_ok += told
                    .answers
                    .iter()
                    .filter(|(what, r, fired)| *fired && r.is_ok() && what.starts_with("commit "))
                    .count();
            }
            let mut wrong = Vec::new();
            // Whether the run held an answer to the failure: the create's
            // own, a call's after it, or, of the guarded kind, the
            // commits the reopen is held to. A failure first made inside
            // the drop was answered to nobody, and its run fails no sync
            // of its kind as far as the count below goes.
            let mut answered = !told.created || kind_failed == GUARDED;
            if !told.created {
                // The creation's own sync: its error is the create's
                // answer, and the directory takes a store after.
                if let Err(e) = Db::open(&d, opts.clone()).or_else(|_| Db::create(&d, opts.clone()))
                {
                    wrong.push(format!("the directory takes no store after: {e}"));
                }
            } else {
                match kept_from_its_answer(&told, kind_failed) {
                    Ok(held) => answered |= held,
                    Err(e) => wrong.push(e),
                }
                // A build whose sync failed is not tried again.
                if told.builds[1] != 0 {
                    wrong.push(format!(
                        "{} builds were tried again after the failure",
                        told.builds[1]
                    ));
                }
                if let Err(e) = holds_a_prefix(&d, opts, *shape, told.acked, told.done) {
                    wrong.push(format!("reopened: {e}; {} commits promised", told.acked));
                }
            }
            if answered {
                failed_kinds.insert(kind_failed.clone());
            } else {
                unanswered += 1;
            }
            if !wrong.is_empty() && fails.len() < 6 {
                fails.push(format!(
                    "{name}: sync {i} of `{kind_failed}` failed, {mode:?}:\n  {}\n  the first errors: {}\n  the trail's end:\n    {}",
                    wrong.join("\n  "),
                    told.answers
                        .iter()
                        .filter(|(_, r, _)| r.is_err())
                        .take(3)
                        .map(|(w, r, _)| format!("{w}: {r:?}"))
                        .collect::<Vec<_>>()
                        .join("; "),
                    trail
                        .iter()
                        .rev()
                        .take(12)
                        .rev()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("\n    "),
                ));
            }
        }
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    assert!(fails.is_empty(), "{}", fails.join("\n\n"));
    println!("{name}: {skipped} of the count's {total} syncs were issued by no run of theirs");
    assert!(
        skipped * 4 <= total,
        "{name}: {skipped} of the {total} syncs counted were failed by no run"
    );
    let unfailed: Vec<_> = kinds
        .iter()
        .filter(|k| !failed_kinds.contains(**k))
        .collect();
    assert!(
        unfailed.is_empty(),
        "{name}: no sync of the kinds {unfailed:?} was failed and answered in {runs} runs \
         ({unanswered} failed first inside the drop)"
    );
    assert!(
        settles_held > 0,
        "{name}: no settle that began after a failure was held to answering it in {runs} runs"
    );
    assert!(
        !*finish || finish_failed > 0,
        "{name}: no build at a merge's output finish failed in {runs} runs"
    );
    // Under a policy that syncs every commit each of those is one the
    // reopen was held to (`Told::acked`). A store that logs nothing makes no
    // name on the writer's thread but at its creation.
    assert!(
        guarded_ok > 0 || opts.sync == SyncPolicy::Unlogged,
        "{name}: no commit answered Ok behind a guarded directory fsync that failed"
    );
    println!(
        "{name}: {runs} runs, a sync of each of {} kinds failed and answered; {unanswered} runs \
         failed one first inside the drop; in {settles_held} a settle begun after the failure \
         was held to it; {guarded_ok} commits answered Ok behind the writer's guarded fsync",
        failed_kinds.len()
    );
}

/// Every `fsync`, `fdatasync`, waited `sync_file_range` and started
/// writeback a store issues over a workload that takes every kind of them
/// -- commits under each policy, an ordered run and its close, hashed
/// seals, merges, promotions, form builds and a conversion, both slots, a
/// rotation; in files and in one file, in the clear and under a cipher --
/// failed in turn as a device fails one (`cutfs::Fault`): the store keeps
/// the failure (`kept_from_its_answer`), tries no build again, and after a
/// power cut reopens to a prefix of its commits that holds every commit a
/// call promised and none past the first that failed.
#[test]
fn every_sync_failed_in_turn_is_kept_and_the_store_reopens_to_what_returned() {
    let only = std::env::var("EVERYSYNC_ARM").ok();
    let arms: Vec<Arm> = arms()
        .into_iter()
        .filter(|a| only.as_deref().is_none_or(|o| o == a.name))
        .collect();
    assert!(!arms.is_empty(), "no arm is named {only:?}");
    for a in &arms {
        every_sync_of(a);
    }
}

/// The keep is the sync's and nothing wider: a build of a form file whose
/// write the device refuses for want of room fails, its file is removed,
/// and it is tried again after its backoff as a new file, which is no
/// sync made again. The store keeps nothing: the build lands on its
/// retry, and every call answers `Ok` throughout. The partition may not
/// live to be tried again: the load's merges go on beside the builds, and
/// one that retires it first leaves a build failed, none tried again and
/// no partition to build for (two runs of 167 beside six busy loops, the
/// refused file's partition gone from the directory in both).
#[test]
fn a_form_builds_refused_write_is_tried_again_and_kept_by_nothing() {
    let d = std::fs::canonicalize(scratch("everysync-build-write")).unwrap();
    let s = cutfs::watch(&[&d]);
    let opts = Options {
        sync: SyncPolicy::Always,
        seal_bytes: 4 << 10,
        partition_bytes: Some(8 << 10),
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        zpages_retry_ms: 0,
        ..common::files(common::options())
    };
    // Records of one length: a partition with a record in a block is given
    // no form file (`Decline::BlockBacked`), and a run in which every
    // partition a build reached was one wrote no form file at all, so no
    // write was there to refuse (one run of a thousand beside busy loops).
    let shape = Shape {
        commits: 40,
        fixed: true,
        early: false,
    };
    let mut armed = true;
    // The partition whose form file's write is refused, by the id and the
    // end its form file's name and its own share.
    let refused: Arc<Mutex<Option<String>>> = Default::default();
    let r2 = refused.clone();
    s.fault(Box::new(move |w, p| {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
        let zpg = name.as_ref().is_some_and(|n| n.starts_with("zpg-"));
        if armed && zpg && w.contains("write") && w != "writeback" {
            armed = false;
            // `zpg-<id>-<end>`: eight digits, a dash, sixteen.
            *r2.lock().unwrap() = name.map(|n| n.chars().skip(4).take(25).collect());
            return Some(libc::ENOSPC);
        }
        None
    }));
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for c in 0..shape.commits {
        for j in 0..PER {
            db.append(&shape.key(c, j), &shape.val(c, j));
        }
        db.commit()
            .unwrap_or_else(|e| panic!("commit {c} beside a build's refused write: {e}"));
    }
    for (what, r) in [
        ("a flush", db.flush()),
        ("the wait for builds", db.zpages_settle()),
        ("a settle", db.settle()),
        ("a sync", db.sync()),
        ("a commit", db.commit()),
    ] {
        r.unwrap_or_else(|e| panic!("{what} after a build's refused write: {e}"));
    }
    assert_eq!(s.faults(), 1, "premise: a write of a form file was refused");
    let z = db.zpage_counts();
    let fields = refused.lock().unwrap().clone().expect("the refused file");
    let stands = std::fs::read_dir(&d).unwrap().flatten().any(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with(&format!("par-{fields}-"))
    });
    assert!(
        z.build_failed >= 1 && (z.build_retries >= 1 || !stands),
        "the build failed and was tried again while its partition stood: {} failed, {} tried \
         again, par-{fields} in the directory: {stands}",
        z.build_failed,
        z.build_retries
    );
    assert!(z.builds >= 1, "a build landed after: {}", z.builds);
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A form file's bytes are synced through the handle that wrote them. A
/// writeback that fails behind the build's writes is an error Linux
/// reports once to each description open on the file then, and to one
/// opened later only while no sync has yet answered it: so a build that
/// syncs its file through a description opened after the writes answers
/// `Ok` over the pages the device lost, as soon as any other party's sync
/// of the file has read the error first. Here the test is that party: it
/// syncs the file, through a description of its own, just ahead of the
/// build's sync. The build's sync still answers the failure, which the
/// store keeps.
#[test]
fn a_form_file_is_synced_through_the_handle_that_wrote_it() {
    let d = std::fs::canonicalize(scratch("everysync-build-handle")).unwrap();
    let s = cutfs::watch(&[&d]);
    let opts = Options {
        sync: SyncPolicy::Always,
        seal_bytes: 4 << 10,
        partition_bytes: Some(8 << 10),
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        ..common::files(common::options())
    };
    let shape = Shape {
        commits: 40,
        fixed: false,
        early: false,
    };
    let zpg = |p: &Path| {
        p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("zpg-"))
    };
    // The first writeback a build starts fails behind its call.
    let lost: Arc<Mutex<Option<PathBuf>>> = Default::default();
    let l2 = lost.clone();
    s.fault(Box::new(move |w, p| {
        let mut lost = l2.lock().unwrap();
        if lost.is_none() && w == "writeback" && zpg(p) {
            *lost = Some(p.to_path_buf());
            return Some(libc::EIO);
        }
        None
    }));
    // And another party reads the error ahead of the build's own sync of
    // that file.
    let read_first = Arc::new(Mutex::new(Vec::<std::io::ErrorKind>::new()));
    let (l3, r2) = (lost.clone(), read_first.clone());
    let once = AtomicBool::new(false);
    s.before_ticket(Arc::new(move |_w: &str, p: &Path| {
        if l3.lock().unwrap().as_deref() != Some(p) {
            return;
        }
        // Once: the hook's own sync passes the hook too.
        if once.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Err(e) = std::fs::File::open(p).and_then(|f| f.sync_all()) {
            r2.lock().unwrap().push(e.kind());
        }
    }));
    let never = AtomicBool::new(true);
    let told = workload(&d, &opts, &s, shape, &never);
    assert!(
        lost.lock().unwrap().is_some(),
        "premise: a build's writeback was failed"
    );
    assert_eq!(
        read_first.lock().unwrap().len(),
        1,
        "premise: another description's sync read the error ahead of the build's"
    );
    // The last calls, made once every build is collected.
    for (what, r, _) in &told.answers[told.last.0..] {
        match r {
            Ok(()) => panic!(
                "{what} answered Ok: the build's sync answered Ok over the pages its writeback lost"
            ),
            Err(e) => assert!(e.to_string().contains(KEPT), "{what}: {e}"),
        }
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

// -- the layer binds every call ---------------------------------------------

/// The dynamic symbols of this binary that `nm` lists under `flag`.
fn dynamic_symbols(flag: &str) -> BTreeSet<String> {
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new("nm")
        .args(["-D", flag])
        .arg(&exe)
        .output()
        .expect("nm runs (binutils)");
    assert!(
        out.status.success(),
        "nm -D {flag} {}: {}",
        exe.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let v: BTreeSet<String> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter_map(|l| l.split_whitespace().last())
        .map(|s| s.split('@').next().unwrap().to_string())
        .collect();
    assert!(v.len() > 10, "nm -D {flag} listed {} symbols", v.len());
    v
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The libc functions the door bars (`scripts/door/clippy.toml`): every
/// one that acts on a file, by a path or by a descriptor, which
/// tests/source.rs holds to the libc crate's declarations
/// (`every_libc_call_that_takes_a_string_is_barred_or_said_to_touch_no_file`).
/// The layer's catalogue is that list and no second one.
fn door_libc() -> BTreeSet<String> {
    let conf = std::fs::read_to_string(root().join("scripts/door/clippy.toml"))
        .expect("scripts/door/clippy.toml reads");
    conf.lines()
        .map(|l| l.split('#').next().unwrap_or(""))
        .flat_map(|l| l.split('"'))
        .filter_map(|s| s.strip_prefix("libc::"))
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .map(str::to_string)
        .collect()
}

/// A symbol as the door's list names its call: itself, or without the
/// `64` the large-file variant carries (`open64`, `pwrite64`).
fn door_names(sym: &str, door: &BTreeSet<String>) -> bool {
    door.contains(sym) || sym.strip_suffix("64").is_some_and(|s| door.contains(s))
}

/// The barred calls this binary makes through libc's own symbol, each with
/// why it writes no file, syncs none, changes no length and no name: what
/// the layer has no call to bind for. A reason that is a claim about the
/// library's code names the check that holds it.
const CHANGES_NOTHING: &[(&str, &str)] = &[
    ("read", "reads"),
    ("readv", "reads"),
    ("pread64", "reads"),
    ("lseek64", "moves a descriptor's position"),
    ("readlink", "reads a link"),
    ("realpath", "reads names"),
    ("getcwd", "reads the working directory's name"),
    ("opendir", "reads a directory"),
    ("stat64", "reads a file's attributes"),
    ("lstat64", "reads a file's attributes"),
    ("fstatat64", "reads a file's attributes"),
    ("statx", "reads a file's attributes"),
    ("getrusage", "reads the process's counts"),
    (
        "getpwuid_r",
        "reads the user database, std's home directory",
    ),
    ("dlsym", "resolves a symbol, std's weak symbols"),
    ("pthread_setname_np", "names a thread"),
    ("pthread_getname_np", "reads a thread's name"),
    ("madvise", "advises a mapping"),
    ("mincore", "reads a mapping's residency"),
    ("munmap", "unmaps"),
    (
        "msync",
        "asks whether a range is mapped; under `MS_ASYNC` it writes nothing",
    ),
    (
        "mprotect",
        "protects a mapping; the_library_maps_no_file_to_write_through",
    ),
    ("mmap", "maps; the_library_maps_no_file_to_write_through"),
    ("mmap64", "maps; the_library_maps_no_file_to_write_through"),
    (
        "mremap",
        "remaps; the_library_maps_no_file_to_write_through",
    ),
    ("memfd_create", "makes a file of memory, in no directory"),
    (
        "ioctl",
        "a request of a device or a directory; the_library_makes_no_raw_call_that_changes_a_file",
    ),
    (
        "syscall",
        "a raw call; the_library_makes_no_raw_call_that_changes_a_file",
    ),
    ("chdir", "std's spawn of a child"),
    ("chroot", "std's spawn of a child"),
    ("execvp", "std's spawn of a child"),
    ("posix_spawnp", "std's spawn of a child"),
    (
        "posix_spawn_file_actions_addchdir_np",
        "std's spawn of a child",
    ),
];

/// The calls the profiler runtime of the cover group's build makes through
/// libc (`supdb_cover`, scripts/cover.sh): its own writes of the profile it
/// leaves at the process's exit, which no file of the store is.
const PROFILE_RUNTIME: &[(&str, &str)] = &[
    (
        "fopen",
        "the profiler runtime's own write of its profile (supdb_cover)",
    ),
    (
        "fdopen",
        "the profiler runtime's own write of its profile (supdb_cover)",
    ),
    (
        "fprintf",
        "the profiler runtime's own write of its profile (supdb_cover)",
    ),
    (
        "ftruncate",
        "the profiler runtime's own write of its profile (supdb_cover)",
    ),
];

/// The excuses of this build: `CHANGES_NOTHING`, and the profiler
/// runtime's calls under the cover group's.
fn excused() -> Vec<(&'static str, &'static str)> {
    let mut out = CHANGES_NOTHING.to_vec();
    if cfg!(supdb_cover) {
        out.extend_from_slice(PROFILE_RUNTIME);
    }
    out
}

/// What of `imported` the layer leaves to libc and nothing excuses, and
/// what of the excuses names no such call.
fn unbound(
    imported: &BTreeSet<String>,
    door: &BTreeSet<String>,
    excused: &[(&str, &str)],
) -> Result<(), String> {
    let mut errs = Vec::new();
    for s in imported.iter().filter(|s| door_names(s, door)) {
        if !excused.iter().any(|(n, _)| n == s) {
            errs.push(format!(
                "the binary calls libc's own `{s}`, a call on a file (scripts/door/clippy.toml) \
                 that tests/cutfs does not bind: bind it there, or say in CHANGES_NOTHING why it \
                 changes no file"
            ));
        }
    }
    for (n, why) in excused {
        if !imported.contains(*n) {
            errs.push(format!("CHANGES_NOTHING: `{n}` is no call of the binary's"));
        } else if !door_names(n, door) {
            errs.push(format!("CHANGES_NOTHING: `{n}` is no call the door bars"));
        }
        if why.trim().is_empty() {
            errs.push(format!("CHANGES_NOTHING: `{n}`: a reason"));
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

/// The layer is under every call of this binary that writes a file, syncs
/// one, changes its length or changes a name: each libc function the door
/// bars that the binary calls is the layer's own definition, or one
/// `CHANGES_NOTHING` excuses with its reason. A call left to libc is made
/// behind the layer's back, and a cut or a failed call then tells nothing
/// of it. Read off the binary's own symbols, so a call std or a
/// dependency makes is held as the library's is.
#[test]
fn the_layer_binds_every_call_of_the_binary_that_changes_a_file() {
    let imported = dynamic_symbols("--undefined-only");
    let defined = dynamic_symbols("--defined-only");
    let door = door_libc();
    // The premises: the door's list is read, nm reads the binary's
    // imports, and the layer's definitions are the binary's own.
    for n in [
        "write",
        "fsync",
        "rename",
        "open",
        "mmap",
        "copy_file_range",
    ] {
        assert!(door.contains(n), "premise: the door bars libc::{n}");
    }
    assert!(door.len() > 150, "premise: the door's list: {}", door.len());
    assert!(
        imported.contains("read") && imported.contains("mmap"),
        "premise: the binary's imports are read: {imported:?}"
    );
    let bound = [
        "fsync",
        "fdatasync",
        "sync_file_range",
        "write",
        "writev",
        "pwrite64",
        "pwritev",
        "ftruncate64",
        "fallocate",
        "copy_file_range",
        "sendfile64",
        "splice",
        "rename",
        "unlink",
        "unlinkat",
        "linkat",
        "mkdir",
        "rmdir",
        "open",
        "open64",
        "openat64",
    ];
    for n in bound {
        assert!(
            defined.contains(n) && !imported.contains(n),
            "the layer's `{n}` is the binary's"
        );
        assert!(
            door_names(n, &door),
            "the layer binds `{n}`, a call on no file"
        );
    }
    unbound(&imported, &door, &excused()).unwrap_or_else(|e| panic!("{e}"));
    // The profiler runtime's calls are excused under the cover group's
    // build alone: the same names, made by a binary without the cfg, fail.
    let mut runtime = imported.clone();
    runtime.extend(PROFILE_RUNTIME.iter().map(|(n, _)| n.to_string()));
    let e = unbound(&runtime, &door, CHANGES_NOTHING).expect_err("the runtime's calls");
    for (n, _) in PROFILE_RUNTIME {
        assert!(e.contains(&format!("libc's own `{n}`")), "{n}: {e}");
    }
    // The check, held to firing: a call the layer binds left to libc, an
    // excuse taken away, an excuse of nothing.
    let mut loose = imported.clone();
    loose.insert("fdatasync".into());
    let e = unbound(&loose, &door, &excused()).expect_err("fdatasync left to libc");
    assert!(e.contains("libc's own `fdatasync`"), "{e}");
    let less: Vec<_> = excused()
        .iter()
        .filter(|(n, _)| *n != "mmap")
        .copied()
        .collect();
    let e = unbound(&imported, &door, &less).expect_err("mmap unexcused");
    assert!(e.contains("libc's own `mmap`"), "{e}");
    let mut more = excused();
    more.push(("no_such_call", "r"));
    more.push(("malloc", "r"));
    let e = unbound(&imported, &door, &more).expect_err("excuses of nothing");
    assert!(
        e.contains("`no_such_call` is no call of the binary's")
            && e.contains("`malloc` is no call the door bars"),
        "{e}"
    );
}

/// The library's sources, each file under `src/`, its tests with it.
fn library_sources() -> Vec<(String, String)> {
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let mut files = Vec::new();
    walk(&root().join("src"), &mut files);
    assert!(files.len() > 10, "the library's sources: {}", files.len());
    files
        .into_iter()
        .map(|p| {
            let code = std::fs::read_to_string(&p).unwrap();
            (p.display().to_string(), code)
        })
        .collect()
}

/// Each line of the library's code, comments aside, that holds `needle`.
fn library_lines(needle: &str) -> Vec<String> {
    library_sources()
        .iter()
        .flat_map(|(f, code)| {
            code.lines()
                .enumerate()
                .filter(|(_, l)| !l.trim_start().starts_with("//") && l.contains(needle))
                .map(|(i, l)| format!("{f}:{}: {}", i + 1, l.trim()))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// `syscall` and `ioctl` are libc's own under the layer
/// (`CHANGES_NOTHING`), so a write, a sync or a change of names made
/// through either would pass it by. The library names eight system calls
/// by number, none of which changes a file -- the fifth a test's, the
/// vault's copy of its process for a snapshot's resume, the sixth the
/// page cache's count of a file's pages (`cachestat`, `File::cache_held`),
/// which reads, as the seventh does (`statx`, a directory's attributes),
/// and the eighth a thread's own number -- and makes one `ioctl`.
#[test]
fn the_library_makes_no_raw_call_that_changes_a_file() {
    const RAW: &[&str] = &[
        "SYS_ioprio_set",
        "SYS_ioprio_get",
        "SYS_membarrier",
        "SYS_kcmp",
        "SYS_clone",
        "SYS_CACHESTAT",
        "SYS_statx",
        "SYS_gettid",
        // A unit test's, of its own thread.
        "SYS_setresuid",
    ];
    let named = library_lines("SYS_");
    assert!(
        named.len() >= RAW.len(),
        "premise: the scan finds the library's raw calls: {named:?}"
    );
    let other: Vec<_> = named
        .iter()
        .filter(|l| !RAW.iter().any(|r| l.contains(r)))
        .collect();
    assert!(
        other.is_empty(),
        "a system call by number that the layer cannot see: {other:?}"
    );
    // The one `ioctl`: fscrypt's requests of a directory (`dirkey`), its
    // policy and its key, which write no file's bytes and no name.
    let ioctl = library_lines("libc::ioctl");
    assert!(
        ioctl.len() == 1 && ioctl[0].contains("src/db/dirkey.rs"),
        "an ioctl the layer cannot see: {ioctl:?}"
    );
    // The scan, held to reading a call the library does make.
    assert!(
        !library_lines("libc::sync_file_range(").is_empty(),
        "premise: the scan reads a call the library makes"
    );
}

/// A store through a mapping it could write is a write no call makes. The
/// library maps its files to read; what it maps to write is memory in no
/// directory: the engine's own blocks, anonymous (`blocks`), and the
/// memory files a store under a cipher keeps its plaintext in (`pager`,
/// `memfd_create`).
#[test]
fn the_library_maps_no_file_to_write_through() {
    const MEMORY: &[&str] = &["src/db/blocks.rs", "src/db/pager.rs"];
    for needle in [
        "MmapMut",
        "map_mut(",
        "map_copy(",
        "RemapOptions",
        "PROT_WRITE",
    ] {
        let found = library_lines(needle);
        let elsewhere: Vec<_> = found
            .iter()
            .filter(|l| !MEMORY.iter().any(|m| l.contains(m)))
            .collect();
        assert!(
            elsewhere.is_empty(),
            "`{needle}`, a mapping to write through, outside {MEMORY:?}: {elsewhere:?}"
        );
    }
    assert!(
        library_lines("PROT_WRITE").len() >= 2 && !library_lines("Mmap::map(").is_empty(),
        "premise: the scan reads the mappings the library makes"
    );
}

/// A store opened makes its first spare run file at the segment work's
/// first turn, behind a sync of the directory for it alone
/// (`Maint::run_spare_look`), which no store this binary creates takes:
/// the enumeration's are all made, and a made store's spare rides a
/// landing's sync. That sync failed as a device fails one, with no seal
/// in flight: the file is no spare, and the store keeps the failure,
/// which the description that met it will not report again.
#[test]
fn a_reopened_stores_failed_sync_for_its_spare_run_is_kept() {
    let d = std::fs::canonicalize(scratch("everysync-spare-look")).unwrap();
    let s = cutfs::watch(&[&d]);
    let opts = Options {
        sync: SyncPolicy::Always,
        ..common::files(common::options())
    };
    assert!(
        opts.run_spare,
        "premise: the store makes a run's file ahead"
    );
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for c in 0..4u32 {
        db.append(format!("m{c:05}").as_bytes(), b"v");
        db.commit().unwrap();
    }
    db.close().unwrap();
    let writer = std::thread::current().id();
    let fired = Arc::new(AtomicBool::new(false));
    let (f2, root) = (fired.clone(), d.clone());
    s.fault(Box::new(move |w, p| {
        if f2.load(Ordering::SeqCst)
            || kind(&root, writer, w, p).as_deref() != Some("fsync dir by supdb-maint")
        {
            return None;
        }
        f2.store(true, Ordering::SeqCst);
        Some(libc::EIO)
    }));
    let mut db = Db::open(&d, opts).unwrap();
    // 3: the file tried and not made (`Db::run_spare_state`).
    wait_for_with(
        || db.run_spare_state() == 3,
        || {
            format!(
                "the spare run file's sync failed: state {}, fired {}",
                db.run_spare_state(),
                fired.load(Ordering::SeqCst)
            )
        },
    );
    assert!(fired.load(Ordering::SeqCst), "premise: the sync failed");
    db.append(b"z00000", b"after");
    let answers = [
        ("a commit", db.commit()),
        ("a flush", db.flush()),
        ("a settle", db.settle()),
        ("a sync", db.sync()),
        ("a commit after", db.commit()),
    ];
    let ok: Vec<&str> = answers
        .iter()
        .filter(|(_, r)| !matches!(r, Err(e) if e.to_string().contains(KEPT)))
        .map(|(w, _)| *w)
        .collect();
    assert!(
        ok.is_empty(),
        "after the segment work's failed sync of the directory for a spare run file, {ok:?} \
         answered other than the kept failure: {answers:?}"
    );
    s.fault(Box::new(|_, _| None));
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// The layer's error owed to a description goes with it: a descriptor closed
/// before it was told leaves its number to the next description of the same
/// file, whose sync answers for itself.
#[test]
fn a_descriptors_owed_error_is_not_its_numbers_next_owners() {
    use std::os::fd::{AsRawFd, FromRawFd};
    let d = std::fs::canonicalize(scratch("everysync-number")).unwrap();
    // A number no other test's open is given, since each takes the least.
    let high = |least: i32| {
        let f = std::fs::File::open(&d).unwrap();
        // SAFETY: a duplicate of a descriptor `f` keeps open, owned here.
        unsafe {
            let n = libc::fcntl(f.as_raw_fd(), libc::F_DUPFD_CLOEXEC, least);
            assert!(n >= least, "no number from {least} on");
            std::fs::File::from_raw_fd(n)
        }
    };
    for told in [true, false] {
        let s = cutfs::watch(&[&d]);
        let (one, other) = (high(700), high(800));
        s.fault(Box::new(|w, _| (w == "fsync").then_some(libc::EIO)));
        one.sync_all().unwrap_err();
        s.fault(Box::new(|_, _| None));
        if told {
            let e = other.sync_all().unwrap_err();
            assert_eq!(e.raw_os_error(), Some(libc::EIO), "the premise: owed");
        }
        let number = other.as_raw_fd();
        drop(other);
        let next = high(number);
        assert_eq!(next.as_raw_fd(), number, "the premise: the same number");
        next.sync_all().unwrap();
        drop((one, next, s));
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A failure that comes while another descriptor of the file is closing owes
/// that descriptor and not its number: closed between the failure's listing
/// of what is open and what it writes of each, or between the close's own
/// drop of what is owed and the kernel's close. The next description opened
/// under the number answers `Ok`, and is told a writeback's error only where
/// one opened after it is, while no description has been.
#[test]
fn an_error_of_a_file_whose_descriptor_is_closing_is_not_its_numbers_next_owners() {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::sync::Mutex;
    let d = std::fs::canonicalize(scratch("everysync-closing")).unwrap();
    let path = d.join("f");
    std::fs::write(&path, b"bytes").unwrap();
    // Numbers no other test's open is given.
    let at = |path: &Path, least: i32| {
        let f = std::fs::File::open(path).unwrap();
        // SAFETY: a duplicate of a descriptor `f` keeps open, owned here.
        unsafe {
            let n = libc::fcntl(f.as_raw_fd(), libc::F_DUPFD_CLOEXEC, least);
            assert_eq!(n, least, "premise: the number is free");
            std::fs::File::from_raw_fd(n)
        }
    };
    let errno = |r: std::io::Result<()>| r.err().and_then(|e| e.raw_os_error());
    const EIO: Option<i32> = Some(libc::EIO);
    for case in ["listed", "closing", "writeback told", "writeback untold"] {
        let s = cutfs::watch(&[&d]);
        let (one, other, third) = (at(&path, 710), at(&path, 720), at(&path, 730));
        let fails = if case.starts_with("writeback") {
            "writeback"
        } else {
            "fsync"
        };
        s.fault(Box::new(move |w, _| (w == fails).then_some(libc::EIO)));
        let ran = Arc::new(AtomicBool::new(false));
        let r = ran.clone();
        let next = if case == "listed" {
            let next = Arc::new(Mutex::new(None));
            let (n, p, was) = (next.clone(), path.clone(), Mutex::new(Some(other)));
            s.listed(Arc::new(move |_, _| {
                if let Some(other) = was.lock().unwrap().take() {
                    drop(other);
                    *n.lock().unwrap() = Some(at(&p, 720));
                    r.store(true, Ordering::SeqCst);
                }
            }));
            assert_eq!(errno(one.sync_all()), EIO, "{case}: premise");
            let next = next.lock().unwrap().take();
            next.expect("premise: opened as the other closed")
        } else {
            let fd = one.as_raw_fd();
            s.closing(Arc::new(move |_, _| {
                if r.swap(true, Ordering::SeqCst) {
                    return;
                }
                // SAFETY: calls on a descriptor `one` keeps open.
                let got = unsafe {
                    match fails {
                        "fsync" => libc::fsync(fd),
                        _ => libc::sync_file_range(fd, 0, 0, libc::SYNC_FILE_RANGE_WRITE),
                    }
                };
                assert_eq!(got, if fails == "fsync" { -1 } else { 0 });
            }));
            drop(other);
            at(&path, 720)
        };
        assert!(ran.load(Ordering::SeqCst), "{case}: premise: it closed");
        assert_eq!(s.faults(), 1, "{case}: premise: one failure");
        s.fault(Box::new(|_, _| None));
        if case == "writeback told" {
            assert_eq!(errno(one.sync_all()), EIO, "{case}: premise: told");
        }
        let due = if case == "writeback untold" {
            EIO
        } else {
            None
        };
        assert_eq!(errno(next.sync_all()), due, "{case}: the number's next");
        assert_eq!(errno(next.sync_all()), None, "{case}: and once");
        assert_eq!(errno(third.sync_all()), EIO, "{case}: one open all along");
        drop((one, next, third, s));
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A rewrap whose last step fails, the sync of the directory that names the
/// new marker, says that the marker was written: the store is under the new
/// key, as the marker's own word says, and asked again from the new key to
/// itself the rewrap ends well. One that fails before the marker has its
/// name says no such thing, and leaves the store under the old key.
#[cfg(feature = "cipher")]
#[test]
fn a_rewrap_that_failed_says_which_marker_stands() {
    let key = |n: u8| {
        supdb::StoreCipher::new(common::Gcm::new(&[n; 32]), common::Gcm::new).key_id(u64::from(n))
    };
    let opts = |n: u8| Options {
        encryption: supdb::Encryption::Cipher(key(n)),
        ..common::options()
    };
    const WRITTEN: &str = "new marker was written and stands";
    // A creation's marker replaces none, and its failure says nothing of one.
    let d = std::fs::canonicalize(scratch("everysync-marker")).unwrap();
    let s = cutfs::watch(&[&d]);
    let root = d.clone();
    s.fault(Box::new(move |w, p| {
        (w == "fsync" && p == root && root.join("supdb.cipher").exists()).then_some(libc::EIO)
    }));
    let e = Db::create(&d, opts(1)).map(drop).unwrap_err();
    assert!(s.faults() > 0, "premise: the marker's directory: {e}");
    assert!(!e.to_string().contains("new marker"), "{e}");
    assert_eq!(e.kind(), supdb::ErrorKind::Io, "{e}");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    for (of_dir, stands) in [(false, 1u8), (true, 2)] {
        let d = std::fs::canonicalize(scratch("everysync-rewrap")).unwrap();
        let mut db = Db::create(&d, opts(1)).unwrap();
        db.put(b"k", b"v");
        db.close().unwrap();
        let s = cutfs::watch(&[&d]);
        let root = d.clone();
        s.fault(Box::new(move |w, p| {
            (w == "fsync" && (p == root) == of_dir).then_some(libc::EIO)
        }));
        let e = supdb::cipher_rewrap(&d, &key(1), &key(2)).unwrap_err();
        assert_eq!(s.faults(), 1, "premise: a sync failed: {e}");
        s.fault(Box::new(|_, _| None));
        assert_eq!(e.to_string().contains(WRITTEN), of_dir, "{e}");
        assert_eq!(e.kind(), supdb::ErrorKind::Io, "{e}");
        assert_eq!(supdb::cipher_key_id(&d).unwrap(), Some(u64::from(stands)));
        let other = 3 - stands;
        Db::open(&d, opts(other)).map(drop).unwrap_err();
        supdb::cipher_rewrap(&d, &key(stands), &key(2)).unwrap();
        let db = Db::open(&d, opts(2)).unwrap();
        let mut got = Vec::new();
        db.read_all(b"k", common::vf(&mut |v| got.push(v.to_vec())))
            .unwrap();
        assert_eq!(got, [b"v"]);
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// In a store kept in one file every seal writes the data file through a
/// description of its own, so one seal's fdatasync can be in flight while
/// another's no-wait writeback of the same file fails. The sync began
/// before the failure: it is owed nothing of it, answers `Ok`, and what it
/// had read is on the device, so the segment its landing's slot names is
/// there at the reopen. The first seal is held in its fdatasync (the
/// layer's seam, `Session::in_flight`); a second seal's writeback is
/// failed while it is, and that seal's own fdatasync hears the failure;
/// then the test syncs the data file through a description it opens after
/// the failure, which is the sync laid past the loss. The first seal let
/// go, it lands and a slot names its segment, the second's failure is
/// kept, and the store reopens with the first seal's segment and every
/// commit.
///
/// The layer laid a failed writeback's loss from the last sync that had
/// returned, so the pages the held sync had read were lost behind its
/// `Ok`: the reopen refused a slot naming a segment "missing from the
/// directory", in the enumeration under `SUPDB_TEST_ONEFILE=1` wherever
/// the machine's load put one seal's sync across another's failed
/// writeback.
#[test]
fn a_sync_in_flight_across_another_descriptions_failed_writeback_covers_what_it_read() {
    let d = std::fs::canonicalize(scratch("everysync-inflight")).unwrap();
    let s = cutfs::watch(&[&d]);
    let opts = Options {
        sync: SyncPolicy::Always,
        one_file: true,
        seal_bytes: 64 << 20,
        l0_trigger: 1000,
        ..common::options()
    };
    let one = |p: &Path| p.file_name().is_some_and(|n| n == "store.one");
    let on_seal = || common::panics::on().as_deref() == Some("supdb-seal");
    // The first fdatasync of the data file by a seal's thread is held in
    // flight until the test lets it go, and its thread is the first
    // seal's: every other seal's thread is told from it.
    let first: Arc<Mutex<Option<std::thread::ThreadId>>> = Default::default();
    let go = Arc::new(AtomicBool::new(false));
    let (f2, g2) = (first.clone(), go.clone());
    s.in_flight(Arc::new(move |what, p| {
        if what != "fdatasync" || !one(p) || !on_seal() {
            return;
        }
        let mine = {
            let mut f = f2.lock().unwrap();
            if f.is_none() {
                *f = Some(std::thread::current().id());
                true
            } else {
                false
            }
        };
        if mine {
            // Bounded and silent (tests/data/sleeps.txt): the hold runs
            // inside the layer's `extern "C"` call, where a panic aborts
            // the binary, and it ends by the bound if the test dies first.
            let t = std::time::Instant::now();
            while !g2.load(Ordering::SeqCst) && t.elapsed() < std::time::Duration::from_secs(60) {
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        }
    }));
    let is_first = {
        let f = first.clone();
        move || *f.lock().unwrap() == Some(std::thread::current().id())
    };
    // The answers a seal's thread other than the first's gets to an
    // fdatasync of the data file, by errno.
    let others: Arc<Mutex<Vec<Option<i32>>>> = Default::default();
    let (o2, first2) = (others.clone(), is_first.clone());
    s.after_sync(Arc::new(move |what, p, e, _| {
        if what == "fdatasync" && one(p) && on_seal() && !first2() {
            o2.lock().unwrap().push(e);
        }
    }));
    let wait = |what: &str, f: &dyn Fn() -> bool| {
        wait_for_with(f, || {
            format!(
                "{what}; the trail's end:\n  {}",
                s.trail()
                    .iter()
                    .rev()
                    .take(40)
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n  ")
            )
        });
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    let batch = |db: &mut Db, b: u32| {
        for j in 0..40u32 {
            db.put(format!("k{b}-{j:03}").as_bytes(), &[b as u8 + 1; 300]);
        }
        db.commit().unwrap();
    };
    // The first seal, held in its fdatasync of the data file.
    batch(&mut db, 0);
    db.seal().unwrap();
    wait("the first seal's fdatasync in flight", &|| {
        first.lock().unwrap().is_some()
    });
    // The second, whose first writeback of the data file fails beside it,
    // and whose own fdatasync hears the failure.
    let failed = Arc::new(AtomicBool::new(false));
    let (fl, first3) = (failed.clone(), is_first.clone());
    s.fault(Box::new(move |w, p| {
        if w != "writeback" || !one(p) || !on_seal() || first3() || fl.swap(true, Ordering::SeqCst)
        {
            return None;
        }
        Some(libc::EIO)
    }));
    batch(&mut db, 1);
    db.seal().unwrap();
    wait("the second seal's failed writeback", &|| {
        failed.load(Ordering::SeqCst)
    });
    wait("the second seal's fdatasync answered", &|| {
        !others.lock().unwrap().is_empty()
    });
    assert_eq!(
        *others.lock().unwrap(),
        vec![Some(libc::EIO)],
        "premise: the second seal's own fdatasync heard its failed writeback"
    );
    assert_eq!(s.faults(), 1, "premise: one writeback failed");
    assert!(
        !go.load(Ordering::SeqCst),
        "premise: the first seal's sync is in flight still"
    );
    // A sync of the data file through a description opened after the
    // failure: owed nothing, and laid past the loss.
    // The layer owes the failure by descriptor number: where this open is
    // given a number that was open at the failure and closed since, its
    // first sync is told the error, once, and its second is owed nothing
    // (one run of 600 beside six busy loops).
    let late = std::fs::File::open(d.join("store.one")).unwrap();
    if late.sync_data().is_err() {
        late.sync_data()
            .expect("premise: a description opened after the failure is owed nothing");
    }
    drop(late);
    // The first let go: it answers `Ok`, its seal lands and a slot names
    // its segment; the second's failure is kept behind it.
    go.store(true, Ordering::SeqCst);
    wait("the second seal's failure kept", &|| db.seals_wedged());
    assert_ne!(db.levels(), (0, 0), "premise: the first seal landed");
    let e = db.flush().expect_err("the flush answers the kept failure");
    assert!(e.to_string().contains(KEPT), "kept: {e}");
    s.fault(Box::new(|_, _| None));
    s.cut_now();
    drop(db);
    s.restore(cutfs::Mode::Drop);
    let db = Db::open(&d, opts).unwrap_or_else(|e| {
        panic!("the store does not reopen after a failed writeback beside a sync in flight: {e}")
    });
    for b in 0..2u32 {
        for j in (0..40u32).step_by(7) {
            assert_eq!(
                read_vec(&db, format!("k{b}-{j:03}").as_bytes()),
                vec![vec![b as u8 + 1; 300]],
                "batch {b}, key {j}, reopened"
            );
        }
    }
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// The layer's own rule, on a plain file: what a failed sync loses is what
/// no sync that answers `Ok` had read. A sync still in flight that began
/// before the failure is one, and so is a sync that began after it did
/// and has returned. Four descriptions of one file: the first's
/// fdatasync is held in flight (`Session::in_flight`); a page is written
/// and synced through the second, which returns; the third's fdatasync is
/// failed; the fourth, opened after, syncs, and is laid past the loss.
/// After the cut the page the second synced is on the device.
///
/// The layer took what was synced from the newest sync in flight wherever
/// one was, older or not than the newest that had returned: the page was
/// laid as it stood before its sync. Under load a store in one file had
/// fdatasyncs of its data file in flight across a hundred steps, and a
/// merge's failed fdatasync then laid segments as lost that syncs begun
/// later, and returned, had covered: the reopen refused a slot naming a
/// segment "missing from the directory" (the enumeration's `finish-one`
/// arm, every run beside four busy loops).
#[test]
fn a_failed_sync_loses_nothing_a_returned_sync_had_read_whatever_is_in_flight() {
    use std::os::unix::fs::FileExt;
    const PAGE: usize = 4096;
    let d = std::fs::canonicalize(scratch("everysync-layer-returned")).unwrap();
    let s = cutfs::watch(&[&d]);
    let path = d.join("file");
    let open = || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .unwrap()
    };
    let first = open();
    first.write_all_at(&[1u8; PAGE * 4], 0).unwrap();
    first.sync_data().unwrap();
    std::fs::File::open(&d).unwrap().sync_all().unwrap();
    // The first description's next fdatasync, held in flight.
    let held = Arc::new(AtomicBool::new(false));
    let go = Arc::new(AtomicBool::new(false));
    let armed = Arc::new(AtomicBool::new(true));
    let (h2, g2, a2) = (held.clone(), go.clone(), armed.clone());
    s.in_flight(Arc::new(move |what, _| {
        if what == "fdatasync" && a2.swap(false, Ordering::SeqCst) {
            h2.store(true, Ordering::SeqCst);
            // Bounded and silent (tests/data/sleeps.txt): the hold runs
            // inside the layer's `extern "C"` call, where a panic aborts
            // the binary, and it ends by the bound if the test dies first.
            let t = std::time::Instant::now();
            while !g2.load(Ordering::SeqCst) && t.elapsed() < std::time::Duration::from_secs(60) {
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        }
    }));
    first.write_all_at(&[2u8; PAGE], 0).unwrap();
    let in_flight = std::thread::spawn(move || first.sync_data());
    wait_for("the first sync at the seam", || held.load(Ordering::SeqCst));
    // A page written and synced through the second, which returns.
    let second = open();
    second.write_all_at(&[3u8; PAGE], PAGE as u64).unwrap();
    second.sync_data().expect("the second sync returns");
    // The third's fdatasync fails.
    let third = open();
    third.write_all_at(&[4u8; PAGE], 2 * PAGE as u64).unwrap();
    let failed = Arc::new(AtomicBool::new(false));
    let fl = failed.clone();
    s.fault(Box::new(move |w, _| {
        (w == "fdatasync" && !fl.swap(true, Ordering::SeqCst)).then_some(libc::EIO)
    }));
    assert!(third.sync_data().is_err(), "premise: the third sync fails");
    s.fault(Box::new(|_, _| None));
    assert!(
        !go.load(Ordering::SeqCst),
        "premise: the first sync is in flight across the failure"
    );
    // The fourth, opened after the failure: owed nothing but by its
    // number (the layer owes by descriptor number), and laid past the
    // loss.
    let fourth = open();
    fourth.write_all_at(&[5u8; PAGE], 3 * PAGE as u64).unwrap();
    if fourth.sync_data().is_err() {
        fourth
            .sync_data()
            .expect("premise: the fourth is owed once at most");
    }
    go.store(true, Ordering::SeqCst);
    in_flight
        .join()
        .unwrap()
        .expect("the sync in flight began before the failure and is owed nothing");
    assert_eq!(s.faults(), 1, "premise: one sync failed");
    drop((second, third, fourth));
    s.restore(cutfs::Mode::Drop);
    let laid = std::fs::read(&path).unwrap();
    let page = |i: usize| laid[i * PAGE];
    let whole = |i: usize| laid[i * PAGE..(i + 1) * PAGE].iter().all(|b| *b == page(i));
    assert!((0..4).all(whole), "each page is whole");
    assert_eq!(page(0), 2, "the page the sync in flight had read");
    assert_eq!(
        page(1),
        3,
        "the page a sync that returned had covered, lost behind a sync still in flight"
    );
    assert_eq!(page(2), 1, "the page the failed sync was to cover is lost");
    assert_eq!(page(3), 5, "the page written and synced after the failure");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// A sync that has answered and whose record the layer has not yet made
/// is still a sync that covered what it read. The second description's
/// fdatasync of its page returns and is held before the layer records it;
/// the third's fdatasync fails; the fourth, opened after, syncs. After the
/// cut the second's page is on the device.
///
/// The layer took a sync off those in flight at its call's return and
/// recorded what it covered under a later hold of its lock. A failure
/// between the two found the sync in neither place and took what it had
/// read as lost, and the next sync to return was laid over that loss: a
/// page whose own fdatasync had answered `Ok` was laid as it stood before
/// it, which a reopen refuses as a slot naming a segment "missing from the
/// directory": the words the enumeration's `finish-one` arm met in one run
/// of forty, eight at once, whose trail was not kept.
#[test]
fn a_failed_sync_loses_nothing_a_sync_that_answered_had_read_before_its_record() {
    use std::os::unix::fs::FileExt;
    const PAGE: usize = 4096;
    let d = std::fs::canonicalize(scratch("everysync-layer-answered")).unwrap();
    let s = cutfs::watch(&[&d]);
    let path = d.join("file");
    let open = || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .unwrap()
    };
    let first = open();
    first.write_all_at(&[1u8; PAGE * 4], 0).unwrap();
    first.sync_data().unwrap();
    std::fs::File::open(&d).unwrap().sync_all().unwrap();
    // The second description's fdatasync, held once it has answered.
    let held = Arc::new(AtomicBool::new(false));
    let go = Arc::new(AtomicBool::new(false));
    let armed = Arc::new(AtomicBool::new(true));
    let (h2, g2, a2) = (held.clone(), go.clone(), armed.clone());
    s.returned(Arc::new(move |what, _| {
        if what == "fdatasync" && a2.swap(false, Ordering::SeqCst) {
            h2.store(true, Ordering::SeqCst);
            // Bounded and silent (tests/data/sleeps.txt): the hold runs
            // inside the layer's `extern "C"` call, where a panic aborts
            // the binary, and it ends by the bound if the test dies first.
            let t = std::time::Instant::now();
            while !g2.load(Ordering::SeqCst) && t.elapsed() < std::time::Duration::from_secs(60) {
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        }
    }));
    let second = open();
    second.write_all_at(&[3u8; PAGE], PAGE as u64).unwrap();
    let answered = std::thread::spawn(move || second.sync_data());
    wait_for("the second sync at the seam", || {
        held.load(Ordering::SeqCst)
    });
    // The third's fdatasync fails.
    let third = open();
    third.write_all_at(&[4u8; PAGE], 2 * PAGE as u64).unwrap();
    let failed = Arc::new(AtomicBool::new(false));
    let fl = failed.clone();
    s.fault(Box::new(move |w, _| {
        (w == "fdatasync" && !fl.swap(true, Ordering::SeqCst)).then_some(libc::EIO)
    }));
    assert!(third.sync_data().is_err(), "premise: the third sync fails");
    s.fault(Box::new(|_, _| None));
    // The fourth, opened after the failure and laid past the loss: owed
    // nothing but by its number (the layer owes by descriptor number).
    let fourth = open();
    fourth.write_all_at(&[5u8; PAGE], 3 * PAGE as u64).unwrap();
    if fourth.sync_data().is_err() {
        fourth
            .sync_data()
            .expect("premise: the fourth is owed once at most");
    }
    assert!(
        !go.load(Ordering::SeqCst),
        "premise: the second sync's record is not made across the failure and the fourth's sync"
    );
    go.store(true, Ordering::SeqCst);
    answered
        .join()
        .unwrap()
        .expect("the second sync answered before the failure");
    assert_eq!(s.faults(), 1, "premise: one sync failed");
    drop((first, third, fourth));
    s.restore(cutfs::Mode::Drop);
    let laid = std::fs::read(&path).unwrap();
    let page = |i: usize| laid[i * PAGE];
    let whole = |i: usize| laid[i * PAGE..(i + 1) * PAGE].iter().all(|b| *b == page(i));
    assert!((0..4).all(whole), "each page is whole");
    assert_eq!(
        page(1),
        3,
        "the page a sync that had answered covered, lost for want of its record"
    );
    assert_eq!(page(2), 1, "the page the failed sync was to cover is lost");
    assert_eq!(page(3), 5, "the page written and synced after the failure");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

/// `SegmentWrite::sync_every` spreads a file's syncs through both calls that
/// take the settings: a file of a megabyte of blocks, handed over in pieces
/// shorter than a stretch (`SegmentOptions::write_piece`: a sync is made
/// where a piece ends), is synced at least once for each stretch it names,
/// and with zero only by the finish. The bytes are the same either way
/// (`tests/segwriter.rs`).
#[test]
fn a_segments_spread_syncs_are_issued() {
    let d = std::fs::canonicalize(scratch("everysync-spread")).unwrap();
    let o = supdb::SegmentOptions {
        write_piece: 16 << 10,
        ..Default::default()
    };
    let keys: Vec<Vec<u8>> = (0..1024u32).map(|i| i.to_be_bytes().to_vec()).collect();
    let value = [0x5au8; 1024];
    let values: [&[u8]; 1] = [&value];
    let items: Vec<(&[u8], &[&[u8]])> = keys.iter().map(|k| (&k[..], &values[..])).collect();
    let syncs = |sync_every: usize, streamed: bool| {
        let w = supdb::SegmentWrite {
            sync_every,
            ..Default::default()
        };
        let s = cutfs::watch(&[&d]);
        let path = d.join(format!("{sync_every}-{streamed}.sup"));
        if streamed {
            let mut w = supdb::SegmentWriter::create_with(&path, &o, &w, 0).unwrap();
            for k in &keys {
                w.begin(k).unwrap();
                w.value(&value);
                w.end().unwrap();
            }
            w.finish(1).unwrap();
        } else {
            supdb::SegmentWriter::write_sorted(&path, &o, &w, 1, &items).unwrap();
        }
        s.syncs()
    };
    for streamed in [false, true] {
        let (once, spread) = (syncs(0, streamed), syncs(128 << 10, streamed));
        // Seven of the eight stretches at least: a stretch ends at a block.
        assert!(
            once >= 1 && spread >= once + 7 && spread <= once + 8,
            "streamed {streamed}: {once} syncs with none spread, {spread} with one every 128 KiB"
        );
    }
    let _ = std::fs::remove_dir_all(&d);
}
