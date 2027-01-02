//! The store's lock beside a forked child of the process that holds it.
//!
//! Its own test binary because the test forks on purpose and holds the
//! child before its exec: for that long the child has a copy of every
//! descriptor this process has open, which in a binary of other tests is
//! every store of theirs.

#![cfg(unix)]

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use supdb::Db;

mod common;

/// A store closed while a forked child of this process still holds a copy
/// of its `LOCK`'s descriptor opens again at once, and the open that took
/// it excludes a second as any open does.
///
/// A `flock` is the open file description's, and a child has a copy of the
/// descriptor from its fork to its exec, or for its life where it never
/// execs: a close that only closed the descriptor left the lock held
/// through the child's copy, and the reopen was refused as a second open.
/// It was met as a race, the crash oracle's spawns beside other tests'
/// stores in `tests/runlog.rs`, once on a hosted runner and nine runs of
/// that binary in thirty with the child held 30 ms before its exec. Here
/// the window is built: the child stops in `pre_exec`, says so through one
/// pipe and waits on another, and the store is closed and opened while it
/// waits. To the kernel a child held there is a child that never execs.
///
/// Run in the clear and under a cipher (`Encryption::Cipher`): the lock is
/// a file of the store's own directory either way (`vault::open_lock`),
/// and a store under a cipher holds more of its directory open across a
/// close -- its marker, its envelopes and their memory files -- for a
/// child's copy to keep. The cipher's arm is Linux's alone, which has the
/// memory files a store under a cipher keeps its plaintext in.
#[test]
fn a_store_closed_while_a_forked_child_holds_its_lock_opens_again() {
    for cipher in [false, true] {
        if cipher && !(cfg!(target_os = "linux") && cfg!(feature = "cipher")) {
            continue;
        }
        closed_beside_a_forked_child(cipher);
    }
}

fn opts(cipher: bool) -> supdb::Options {
    let o = common::options();
    if !cipher {
        return o;
    }
    #[cfg(feature = "cipher")]
    return supdb::Options {
        encryption: supdb::Encryption::Cipher(supdb::StoreCipher::new(
            common::Gcm::new(&[7; 32]),
            common::Gcm::new,
        )),
        ..o
    };
    #[cfg(not(feature = "cipher"))]
    unreachable!("an arm under a cipher in a build of the library without one")
}

fn closed_beside_a_forked_child(cipher: bool) {
    let d = common::scratch(&format!("fork-window-{cipher}"));
    let mut db = Db::create(&d, opts(cipher)).unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();

    let (mut forked_r, forked_w) = std::io::pipe().unwrap();
    let (go_r, mut go_w) = std::io::pipe().unwrap();
    let (forked_fd, go_fd, go_w_fd) = (forked_w.as_raw_fd(), go_r.as_raw_fd(), go_w.as_raw_fd());
    // This binary run on no test: a process that starts and ends.
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "no test has this name"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: the closure runs in the forked child and makes three system
    // calls on descriptors the fork copied, a close, a write and a read,
    // each async-signal-safe; it allocates nothing and takes no lock.
    unsafe {
        cmd.pre_exec(move || {
            // The child's own copy of the end it is let go through, closed:
            // with it open the read below never sees that end closed, and a
            // test that failed before letting the child go left it waiting
            // for good, a process for every such run.
            libc::close(go_w_fd);
            let mut b = [1u8];
            libc::write(forked_fd, b.as_ptr().cast(), 1);
            while libc::read(go_fd, b.as_mut_ptr().cast(), 1) < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
            }
            Ok(())
        });
    }
    // `spawn` returns once the child has made its exec, so it runs on a
    // thread of its own while the child is held short of that.
    let spawning = std::thread::spawn(move || cmd.spawn());
    // The child's word that it has forked, or the spawn's end without it:
    // a spawn that failed short of the child's write must not hang this.
    let mut said = libc::pollfd {
        fd: forked_r.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: a poll of one descriptor this test holds open.
    while unsafe { libc::poll(&mut said, 1, 10) } < 1 {
        assert!(
            !spawning.is_finished(),
            "the spawn ended before the child reached its pre_exec"
        );
    }
    let mut b = [0u8];
    forked_r.read_exact(&mut b).unwrap();

    // The child is between its fork and its exec, with its copy of the
    // lock's descriptor open.
    db.close().unwrap();
    let reopened = Db::open(&d, opts(cipher));
    let second = reopened
        .as_ref()
        .ok()
        .map(|_| Db::open(&d, opts(cipher)).err().map(|e| e.kind()));

    // The child let go whatever the opens said, so a failure leaves none.
    go_w.write_all(&[1]).unwrap();
    let mut child = spawning.join().unwrap().unwrap();
    child.wait().unwrap();

    let mut db = reopened.expect("the reopen of a store closed beside a forked child");
    assert_eq!(db.count(b"k").unwrap(), 1);
    // A second open in this process is refused: by the lock in the clear,
    // and under a cipher by the store's registry of its open vaults, which
    // the open asks before it reaches the lock.
    let refused = supdb::ErrorKind::Locked;
    assert_eq!(
        second,
        Some(Some(refused)),
        "a second open beside the reopened store, the child's stale copy still open"
    );
    db.append(b"k2", b"v");
    db.commit().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// Whether this process runs the test `me` and nothing beside it: where not,
/// one that does is run here and held to passing. A child forked beside
/// another test has for good every lock that test was inside, and what that
/// test opened has asked to be told of the fork.
#[cfg(target_os = "linux")]
fn alone(me: &str) -> bool {
    const ALONE: &str = "SUPDB_TEST_FORK_ALONE";
    if std::env::var_os(ALONE).is_some() {
        return true;
    }
    let ran = Command::new(std::env::current_exe().unwrap())
        .args([me, "--exact", "--nocapture"])
        .env(ALONE, "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ran.stdout);
    let told = String::from_utf8_lossy(&ran.stderr);
    assert!(said.contains("1 passed"), "{me}: {said}{told}");
    false
}

/// What a forked child leaves with once it has done all it was to do. No
/// other end of it gives this: ThreadSanitizer's runtime ends such a child
/// at a thread it starts or lets go of, with a success of its own
/// (scripts/tsan.sh leaves out the tests whose child does either).
#[cfg(target_os = "linux")]
const SAID: i32 = 42;

/// What a forked child's wait says where it left with `SAID`.
#[cfg(target_os = "linux")]
const DONE: i32 = SAID << 8;

/// A forked child's copy of an open store promises nothing and writes
/// nothing: every call of it that promises durability is refused, a batch
/// past the run writer's buffer stays off the run's file, and its drop
/// returns, whatever the parent has committed meanwhile, of which it takes
/// nothing. The child wrote over its parent's commits in the same log once,
/// and its drop waited for threads it does not have.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_childs_copy_of_a_store_is_refused_and_takes_nothing_of_its_parents() {
    if !alone("a_forked_childs_copy_of_a_store_is_refused_and_takes_nothing_of_its_parents") {
        return;
    }
    for cipher in [false, true] {
        if cipher && !cfg!(feature = "cipher") {
            continue;
        }
        for shape in [
            Shape::Log,
            Shape::Runs,
            Shape::Held,
            Shape::Inline,
            Shape::Lent,
            Shape::Owed,
            Shape::Unsaid,
        ] {
            // Under a cipher each index is written at its landing, and no run
            // is beside the log.
            if cipher && matches!(shape, Shape::Owed | Shape::Unsaid) {
                continue;
            }
            for first in 0..CALLS.len() {
                beside_a_child_that_writes(cipher, shape, first);
            }
        }
    }
}

/// What a refused child is told of how one goes on.
#[cfg(target_os = "linux")]
const GO_ON: &str =
    "a child that is to open a store is forked once its parent has closed every one";

/// The calls of a store's that promise durability; the last is none, a
/// child whose first is the drop.
#[cfg(target_os = "linux")]
const CALLS: [fn(&mut Db) -> supdb::Result<()>; 6] = [
    |db| db.commit(),
    |db| db.settle(),
    |db| db.sync(),
    |db| db.flush(),
    |db| db.seal(),
    |_| Err(supdb::Error::from(std::io::Error::other(GO_ON))),
];

/// What the store has open, and which threads beside it, as it is forked.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    /// Commits in the log's file.
    Log,
    /// Commits in a run's file, whose writer has its helper thread.
    Runs,
    /// Commits in the process, under `SyncPolicy::Explicit`.
    Held,
    /// The segment work on the writer's thread.
    Inline,
    /// The writer's upkeep out with its thread, which holds it.
    Lent,
    /// A segment's ordered index landed and not written, which the segment
    /// work holds before its write (`Options::ords_behind`).
    Owed,
    /// A run closed with a commit no sync reached, which the log could not be
    /// told of: a failure waits for a commit, and the step is owed.
    Unsaid,
}

/// One child, which makes the calls from the `first` on and then those
/// before it: the first is the one that finds the refusal, and the rest
/// find it kept.
#[cfg(target_os = "linux")]
fn beside_a_child_that_writes(cipher: bool, shape: Shape, first: usize) {
    let tag = format!("cipher {cipher}, {shape:?}, first {first}");
    let d = common::scratch(&format!("fork-writes-{cipher}-{shape:?}-{first}"));
    let (runs, held) = (shape == Shape::Runs, shape == Shape::Held);
    let inline = shape == Shape::Inline;
    let owed = shape == Shape::Owed;
    let unsaid = shape == Shape::Unsaid;
    let opts = || supdb::Options {
        direct_ingest: runs || unsaid,
        recycle_wal: !unsaid,
        sync: if held {
            supdb::SyncPolicy::Explicit
        } else if unsaid {
            supdb::SyncPolicy::EveryN(1000)
        } else {
            supdb::SyncPolicy::Always
        },
        publish_in_background: !inline,
        segment: supdb::SegmentOptions {
            write_piece: 64 << 10,
            sync_ahead: 64 << 10,
            ..supdb::SegmentOptions::default()
        },
        ..common::files(opts(cipher))
    };
    let mut db = Db::create(&d, opts()).unwrap();
    // The threads a run's writer and a seal's landing start.
    if runs || inline {
        for i in 0..4u32 {
            db.append(format!("a{i}").as_bytes(), &[b'a'; 60_000]);
            db.commit().unwrap();
        }
    }
    if inline {
        db.flush().unwrap();
    }
    // In key order, for a run, or out of it, for the log.
    let key = |i: u32| {
        if runs {
            format!("k{i:06}")
        } else {
            format!("k{:06}", 999_999 - i)
        }
    };
    let batch = |db: &mut Db, i: u32, v: &[u8]| {
        db.append(key(2 * i).as_bytes(), v);
        db.append(key(2 * i + 1).as_bytes(), v);
        db.commit()
    };
    // The store's threads at rest but for the one a shape holds: a child
    // forked while another thread is inside a call has that call's locks
    // for good, and this one writes to its copy of the table.
    db.settle().unwrap();
    db.hold_upkeep_pass(shape == Shape::Lent);
    batch(&mut db, 0, b"parent").unwrap();
    if owed {
        db.hold_ords_behind(true);
        db.flush().unwrap();
        common::wait_for("the segment work at its hold", || {
            db.seals_at_landing_hold() == 1
        });
        assert_eq!(db.seal_waits().ords_owed, 1, "{tag}: premise");
    } else if shape == Shape::Lent {
        common::wait_for("the upkeep's thread to take it", || db.upkeep_holding());
    } else {
        db.settle().unwrap();
    }
    if unsaid {
        // The log's frames synced and sealed, so that what is loose is the run.
        db.sync().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        db.append(b"m", b"run");
        db.commit().unwrap();
        assert_eq!(db.runs_unsynced(), (Some(true), 0), "{tag}: premise");
        // Another name than its own under the next file's.
        let (log, ..) = db.wal_durable();
        let log = log.to_string_lossy().into_owned();
        let id: u64 = log.rsplit('-').next().unwrap().parse().unwrap();
        let next = d.join(format!("wal-{:08}", id + 1));
        std::fs::create_dir(&next).unwrap();
        db.hold_seal_landing(true);
        db.seal().expect("the run is sealed");
        assert_eq!(db.runs_unsynced(), (None, 1), "{tag}: premise: closed");
        std::fs::remove_dir(&next).unwrap();
    }
    let (mut go_r, mut go_w) = std::io::pipe().unwrap();
    // SAFETY: the child goes on in Rust past the fork, which glibc's
    // allocator allows it; it takes no lock another thread of this process
    // may have held, prints nothing, and ends by `_exit`, or by the alarm.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        // SAFETY: two calls with no memory of this process's in them.
        unsafe {
            libc::alarm(30);
            libc::close(go_w.as_raw_fd());
        }
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = go_r.read(&mut [0u8]);
            let mut step = 1;
            let mut refused = |r: supdb::Result<()>| {
                if !r.is_err_and(|e| e.to_string().contains(GO_ON)) {
                    // SAFETY: ends the child, with what it was at.
                    unsafe { common::leave_child(step) };
                }
                step += 1;
            };
            // Past the writer's buffer, and never committed.
            for i in 0..40u32 {
                db.append(format!("x{i:06}").as_bytes(), &vec![b'x'; 60_000]);
            }
            // Promises nothing, and writes nothing of the parent's.
            if unsaid && first % 2 == 1 {
                let _ = db.rollback();
            }
            if first + 1 < CALLS.len() {
                for call in CALLS[first..].iter().chain(&CALLS[..first]) {
                    refused(call(&mut db));
                }
            }
            if runs || first % 2 == 1 {
                drop(db);
            } else {
                refused(db.close());
            }
        }));
        // SAFETY: ends the child.
        unsafe { common::leave_child(if ran.is_ok() { SAID } else { 99 }) };
    }
    let logs = || -> Vec<(std::path::PathBuf, Vec<u8>)> {
        let mut v: Vec<_> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .as_encoded_bytes()
                    .starts_with(b"wal-")
            })
            .map(|p| (p.clone(), std::fs::read(p).unwrap()))
            .collect();
        v.sort();
        v
    };
    if !unsaid {
        for i in 1..5 {
            batch(&mut db, i, b"parent").unwrap();
        }
    }
    let before = logs();
    go_w.write_all(&[1]).unwrap();
    let mut status = 0;
    // SAFETY: this test's own child, waited for once.
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    assert_eq!(status, DONE, "{tag}: the child's step, or its signal");
    assert!(logs() == before, "{tag}: the child wrote the log");
    if owed {
        let ords = common::ord_names(&d);
        assert!(ords.is_empty(), "{tag}: the child wrote {ords:?}");
        assert_eq!(db.seal_waits().ords_owed, 1, "{tag}: the parent's still");
        db.hold_ords_behind(false);
        db.settle().unwrap();
        assert_eq!(common::ord_names(&d).len(), 1, "{tag}: the parent's own");
    }
    db.hold_upkeep_pass(false);
    if unsaid {
        db.commit().expect_err("the parent's own, still to be told");
        for i in 1..5 {
            batch(&mut db, i, b"parent").unwrap();
        }
        db.hold_seal_landing(false);
    }
    for i in 5..8 {
        batch(&mut db, i, b"parent").unwrap();
    }
    if held {
        db.sync().unwrap();
    }
    if !cipher {
        db.crash();
    } else {
        db.close().unwrap();
    }
    let db = Db::open(&d, opts()).unwrap();
    for i in 0..16 {
        let mut got = Vec::new();
        db.read_all(
            key(i).as_bytes(),
            common::vf(&mut |v: &[u8]| got.push(v.to_vec())),
        )
        .unwrap();
        assert_eq!(got, [b"parent".to_vec()], "{tag}: {}", key(i));
    }
    let n = db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
    let more = if runs || inline { 4 } else { 0 } + usize::from(unsaid);
    assert_eq!(n, 16 + more, "{tag}: nothing of the child's");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A forked child opens the store its parent has closed, in every form a
/// store takes and whether or not the child dropped the copy it inherited:
/// the stores its parent had open are registered in the parent alone. The
/// child's store writes, closes, and holds what both wrote.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_child_opens_a_store_its_parent_has_closed() {
    if !alone("a_forked_child_opens_a_store_its_parent_has_closed") {
        return;
    }
    for form in 0..8u32 {
        let [cipher, one_file, dropped] = [1, 2, 4].map(|b| form & b != 0);
        if cipher && !cfg!(feature = "cipher") {
            continue;
        }
        let tag = format!("cipher {cipher}, one file {one_file}, dropped {dropped}");
        let d = common::scratch(&format!("fork-opens-{form}"));
        let opts = || supdb::Options {
            one_file,
            ..opts(cipher)
        };
        let mut db = Db::create(&d, opts()).unwrap();
        for i in (0..50u32).rev() {
            db.put(format!("k{i:02}").as_bytes(), &[1; 400]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let (mut go_r, mut go_w) = std::io::pipe().unwrap();
        // SAFETY: as `beside_a_child_that_writes`, the store at rest.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            // SAFETY: two calls with no memory of this process's in them.
            unsafe {
                libc::alarm(30);
                libc::close(go_w.as_raw_fd());
            }
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let kept = if dropped {
                    drop(db);
                    None
                } else {
                    Some(db)
                };
                let _ = go_r.read(&mut [0u8]);
                let mut own = Db::open(&d, opts()).unwrap();
                own.put(b"child", b"wrote");
                own.commit().unwrap();
                own.close().unwrap();
                std::mem::forget(kept);
            }));
            // SAFETY: ends the child.
            unsafe { common::leave_child(if ran.is_ok() { SAID } else { 99 }) };
        }
        db.close().unwrap();
        go_w.write_all(&[1]).unwrap();
        let mut status = 0;
        // SAFETY: this test's own child, waited for once.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert_eq!(status, DONE, "{tag}: the child's end");
        let db = Db::open(&d, opts()).unwrap();
        let n = db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
        assert_eq!(n, 51, "{tag}");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A child forked while its parent reads a closed store through a handle, all
/// under a cipher, makes, closes and opens stores of its own, and the
/// parent's handle reads what it read before.
#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_forked_child_keeps_stores_beside_its_parents_handle_on_a_closed_one() {
    if !alone("a_forked_child_keeps_stores_beside_its_parents_handle_on_a_closed_one") {
        return;
    }
    let (d, own) = (
        common::scratch("fork-handle"),
        common::scratch("fork-handle-own"),
    );
    let key = |i: u32| format!("k{i:04}").into_bytes();
    let fill = |d: &std::path::Path, b: u8| {
        let mut db = Db::create(d, opts(true)).unwrap();
        for i in 0..2_000 {
            db.put(&key(i), &[b; 400]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        db
    };
    let whole = |r: &supdb::Reader, b: u8| {
        for i in 0..2_000 {
            let mut got = Vec::new();
            r.read_all(
                &key(i),
                common::vf(&mut |v: &[u8]| got.extend_from_slice(v)),
            )
            .unwrap();
            assert_eq!(got, [b; 400], "key {i}");
        }
    };
    let db = fill(&d, 1);
    let r = db.reader().unwrap();
    db.close().unwrap();
    whole(&r, 1);
    // SAFETY: the child keeps stores of its own and leaves by `_exit`, or by
    // the alarm's signal where one of its calls does not end.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        // SAFETY: as above.
        unsafe { libc::alarm(60) };
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fill(&own, 2).close().unwrap();
            for _ in 0..3 {
                let db = Db::open(&own, opts(true)).unwrap();
                let r = db.reader().unwrap();
                whole(&r, 2);
                drop(r);
                db.close().unwrap();
            }
            let e = r.read_all(&key(0), common::vf(&mut |_: &[u8]| {}));
            assert!(e.is_err(), "the parent's handle read in the child");
        }));
        // SAFETY: as above.
        unsafe { common::leave_child(if ran.is_ok() { SAID } else { 99 }) };
    }
    whole(&r, 1);
    let mut status = 0;
    // SAFETY: this test's own child, waited for once.
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    assert_eq!(status, DONE, "the child's end");
    whole(&r, 1);
    drop(r);
    let db = Db::open(&own, opts(true)).unwrap();
    whole(&db.reader().unwrap(), 2);
    db.close().unwrap();
    for d in [&d, &own] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Nor to the file its parent's held blocks are on, which the copy shares.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_childs_segment_writer_leaves_its_parents_held_blocks() {
    if !alone("a_forked_childs_segment_writer_leaves_its_parents_held_blocks") {
        return;
    }
    let d = common::scratch("fork-held");
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join("x.sup");
    let mut w = supdb::SegmentWriter::create(&p, &supdb::SegmentOptions::default()).unwrap();
    w.set_inline_max(256);
    // Each run of seventeen is past the bound on what is held in memory.
    let put = |w: &mut supdb::SegmentWriter, is: std::ops::Range<u32>, v: u8| {
        is.into_iter()
            .try_for_each(|i| w.put_one(format!("k{i:06}").as_bytes(), &vec![v; 1 << 20]))
    };
    put(&mut w, 0..17, 1).unwrap();
    let (mut go_r, mut go_w) = std::io::pipe().unwrap();
    // SAFETY: as `beside_a_child_that_writes`; this process has no store.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        // SAFETY: two calls with no memory of this process's in them.
        unsafe {
            libc::alarm(30);
            libc::close(go_w.as_raw_fd());
        }
        let _ = go_r.read(&mut [0u8]);
        let refused = |e: supdb::Error| e.to_string().contains("forked from");
        let put = put(&mut w, 17..34, 2).is_err_and(refused);
        // SAFETY: ends the child.
        unsafe { libc::_exit(if put { SAID } else { 1 }) };
    }
    put(&mut w, 17..34, 1).unwrap();
    go_w.write_all(&[1]).unwrap();
    let mut status = 0;
    // SAFETY: this test's own child, waited for once.
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    w.finish(1).unwrap();
    // SAFETY: the file is finished, and nothing writes it from here.
    let blob = supdb::Blob::open(unsafe { supdb::MmapBytes::open(&p) }.unwrap()).unwrap();
    for i in 0..34 {
        let mut whole = false;
        blob.read_all(format!("k{i:06}").as_bytes(), |v| {
            whole = v == vec![1u8; 1 << 20]
        })
        .unwrap();
        assert!(whole, "key {i} reads the child's");
    }
    assert_eq!(status, DONE, "the child's puts");
    let _ = std::fs::remove_dir_all(&d);
}

/// A forked child's copy of a segment's writer writes nothing to its
/// parent's file, in a process that has opened no store: the writer itself
/// asks to be told of a fork.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_childs_segment_writer_is_refused_where_no_store_was_opened() {
    if !alone("a_forked_childs_segment_writer_is_refused_where_no_store_was_opened") {
        return;
    }
    let d = common::scratch("fork-writer");
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join("x.sup");
    let opts = supdb::SegmentOptions {
        write_piece: 64 << 10,
        ..supdb::SegmentOptions::default()
    };
    let mut w = supdb::SegmentWriter::create(&p, &opts).unwrap();
    let put = |w: &mut supdb::SegmentWriter, is: std::ops::Range<u32>, v: u8| {
        is.into_iter()
            .try_for_each(|i| w.put_one(format!("k{i:06}").as_bytes(), &[v; 300]))
    };
    put(&mut w, 0..2000, 1).unwrap();
    let (mut go_r, mut go_w) = std::io::pipe().unwrap();
    // SAFETY: as `beside_a_child_that_writes`; this process has no store.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        // SAFETY: two calls with no memory of this process's in them.
        unsafe {
            libc::alarm(30);
            libc::close(go_w.as_raw_fd());
        }
        let _ = go_r.read(&mut [0u8]);
        let refused = |e: supdb::Error| e.to_string().contains("forked from");
        let put = put(&mut w, 2000..6000, 2).is_err_and(refused);
        // Of the call before it, which failed part way.
        let end = w.finish(1).is_err();
        // SAFETY: ends the child.
        unsafe {
            common::leave_child(if put && end {
                SAID
            } else {
                i32::from(!put) + 2 * i32::from(!end)
            })
        };
    }
    put(&mut w, 2000..6000, 1).unwrap();
    w.finish(1).unwrap();
    let whole = std::fs::read(&p).unwrap();
    go_w.write_all(&[1]).unwrap();
    let mut status = 0;
    // SAFETY: this test's own child, waited for once.
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    assert!(whole == std::fs::read(&p).unwrap(), "the child wrote it");
    assert_eq!(status, DONE, "the child's calls");
    let _ = std::fs::remove_dir_all(&d);
}

/// Another program's `flock` on a closed store's directory: held shared, as
/// a backup's, it keeps no open out; held exclusive, it is not told from a
/// store's whose `LOCK` was removed, and the refusal names the directory's
/// lock and not `LOCK`, which nobody else holds.
#[test]
fn another_programs_lock_on_the_directory_is_not_said_to_be_the_stores() {
    let d = common::scratch("dir-flock");
    let mut db = Db::create(&d, common::options()).unwrap();
    db.put(b"a", b"1");
    db.commit().unwrap();
    db.close().unwrap();
    let dir = std::fs::File::open(&d).unwrap();
    dir.lock_shared().unwrap();
    for _ in 0..2 {
        let db = Db::open(&d, common::options()).expect("beside a shared lock");
        let e = Db::open(&d, common::options()).err().expect("two opens");
        assert!(e.to_string().contains("LOCK is held"), "{e}");
        db.close().unwrap();
    }
    dir.unlock().unwrap();
    dir.lock().unwrap();
    let e = Db::open(&d, common::options()).err().expect("exclusive");
    assert_eq!(e.kind(), supdb::ErrorKind::Locked);
    let said = e.to_string();
    assert!(
        said.contains("directory of the store") && !said.contains("LOCK is held"),
        "{e}"
    );
    dir.unlock().unwrap();
    drop(Db::open(&d, common::options()).expect("the lock given up"));
    let _ = std::fs::remove_dir_all(&d);
}

/// A store opened, or made, beside another program's shared lock on its
/// directory takes the lock for itself once the program has given it up, at
/// the next flush, log file or run closed: with `LOCK` removed by hand, no
/// second open gets in. Before that, while the program still has it, each
/// ask leaves the program's lock and the store as they were.
#[test]
fn a_store_opened_beside_a_shared_lock_lets_no_second_open_in_once_it_is_gone() {
    let batch = |db: &mut Db, ordered: bool| {
        for i in 0..200u32 {
            let i = if ordered { 1_000 + i } else { 999 - i };
            db.put(format!("k{i:06}").as_bytes(), &[7; 100]);
        }
        db.commit().unwrap();
    };
    for (made, by) in [
        (false, "flush"),
        (true, "flush"),
        (false, "log"),
        (false, "run"),
    ] {
        let d = common::scratch(&format!("dir-shared-{made}-{by}"));
        let opts = supdb::Options {
            direct_ingest: by == "run",
            direct_puts: by == "run",
            seal_rotates_wal: by == "log",
            ..common::options()
        };
        std::fs::create_dir_all(&d).unwrap();
        if !made {
            Db::create(&d, opts.clone()).unwrap().close().unwrap();
        }
        let program = std::fs::File::open(&d).unwrap();
        program.lock_shared().unwrap();
        let mut db = match made {
            true => Db::create(&d, opts.clone()).unwrap(),
            false => Db::open(&d, opts.clone()).unwrap(),
        };
        db.put(b"a", b"1");
        db.commit().unwrap();
        db.flush().unwrap();
        let beside = std::fs::File::open(&d).unwrap();
        beside
            .try_lock_shared()
            .expect("the store keeps no lock it was not given");
        drop(beside);
        let closed = |db: &Db| {
            (
                db.seal_waits().wal_rotations,
                db.runs_unsynced().0.is_some(),
            )
        };
        batch(&mut db, by == "run");
        // Given up by an unlock: a child another test forks has a copy of
        // the descriptor, and a close here would leave the lock held.
        program.unlock().unwrap();
        drop(program);
        let before = closed(&db);
        match by {
            "flush" => db.flush().unwrap(),
            _ => db.seal().unwrap(),
        }
        match by {
            "log" => assert!(closed(&db).0 > before.0, "premise: a log file closed"),
            "run" => assert!(before.1, "premise: a run stands"),
            _ => {}
        }
        std::fs::remove_file(d.join("LOCK")).unwrap();
        let e = Db::open(&d, opts)
            .err()
            .expect("a second open beside the first");
        assert!(e.to_string().contains("`LOCK` file was removed"), "{e}");
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// `LOCK` removed by hand under an open store: the next open makes the name
/// again, and is refused by the lock on the directory, with the store left
/// writing alone. Its close gives both up.
#[test]
fn a_lock_file_removed_by_hand_lets_no_second_open_in() {
    let d = common::scratch("lock-removed");
    let mut db = Db::create(&d, common::options()).unwrap();
    db.put(b"a", b"1");
    db.commit().unwrap();
    std::fs::remove_file(d.join("LOCK")).unwrap();
    for _ in 0..2 {
        let e = Db::open(&d, common::options())
            .err()
            .expect("a second open beside the first");
        assert!(e.to_string().contains("`LOCK` file was removed"), "{e}");
        assert_eq!(e.kind(), supdb::ErrorKind::Locked);
    }
    db.put(b"b", b"2");
    db.commit().unwrap();
    db.close().unwrap();
    let db = Db::open(&d, common::options()).expect("once the first has closed");
    for (k, v) in [(b"a", b"1"), (b"b", b"2")] {
        let mut got = Vec::new();
        db.read_all(k, common::vf(&mut |b| got.extend_from_slice(b)))
            .unwrap();
        assert_eq!(got, v);
    }
    db.crash();
    drop(Db::open(&d, common::options()).expect("once the holder crashed"));
    let _ = std::fs::remove_dir_all(&d);
}
