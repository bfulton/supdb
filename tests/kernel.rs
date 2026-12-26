//! The tests' file layer (`tests/cutfs`) held to a kernel's own answer, on
//! a device that fails and drops writes when told: dm-flakey under an ext4
//! (`scripts/kernel.sh`, run by hand from `.github/workflows/kernel.yml`).
//! Nothing runs unless `SUPDB_KERNEL_PHASE` names a phase; the driver runs
//! the phases in order and swaps the device's table at each mark the test
//! leaves in `SUPDB_KERNEL_CTL`, a directory off the device.
//!
//! Two cases under `SyncPolicy::Always`: the log's fdatasync failed (`wal`),
//! and a seal's fsync failed (`seal`); and a third of the layer's errseq
//! rule alone (`wb`, `cutfs::WbFault`): which descriptions a failed
//! writeback is told to, and when the error goes with the file. The same history runs under the layer,
//! with the call failed by its rule (phase `layer`), and on the device in
//! `SUPDB_KERNEL_DIR`, with every write failed for the call's length (phase
//! `write-CASE`). The device then drops every write, the filesystem is
//! unmounted and mounted again, and phase `read-CASE` prints, beside each
//! other, what each says of the two things the layer models of Linux
//! (`tests/cutfs`, "What a failed sync loses"): which batches committed
//! reach the device, and whether a description opened on the log before
//! the failure is answered the error.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use supdb::{Db, Options, SyncPolicy};

mod common;
mod cutfs;

const CASES: [&str; 2] = ["wal", "seal"];
const BATCHES: usize = 8;

fn env_dir(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} unset")))
}

/// The driver's mark `name`, waited for.
fn wait_for(ctl: &Path, name: &str) {
    common::wait_for_with(
        || ctl.join(name).exists(),
        || format!("the driver never made {name}"),
    );
}

fn mark(ctl: &Path, name: &str) {
    std::fs::write(ctl.join(name), b"").unwrap();
}

fn key(i: usize) -> Vec<u8> {
    format!("k{i:06}").into_bytes()
}

/// The store's options in every phase. Ordered ingest off: the cases are
/// the log's fdatasync and a seal's fsync, and an ordered history under
/// the default (`Options::direct_ingest`) syncs a run's file at each
/// commit and never the log.
fn opts() -> Options {
    Options {
        sync: SyncPolicy::Always,
        publish_in_background: false,
        direct_ingest: false,
        ..common::defaults()
    }
}

/// Batches `from..to` committed, each of a hundred appends: their answers.
fn batches(db: &mut Db, from: usize, to: usize) -> Vec<bool> {
    (from..to)
        .map(|b| {
            for j in 0..100 {
                db.append(&key(b * 100 + j), b"value-of-the-batch");
            }
            db.commit().is_ok()
        })
        .collect()
}

/// The batches a reopened store holds whole.
fn held(d: &Path) -> Vec<usize> {
    let db = Db::open(d, opts()).unwrap();
    let out = (0..BATCHES)
        .filter(|&b| {
            (0..100).all(|j| {
                let mut got = 0;
                db.read_all(&key(b * 100 + j), common::vf(&mut |_| got += 1))
                    .unwrap();
                got == 1
            })
        })
        .collect();
    drop(db);
    out
}

/// The failing step: a commit of batch 5 (`wal`), or a seal after the five
/// (`seal`). A seal's fsyncs are its thread's, after `Db::seal` has
/// answered; the step holds them by `Db::settle`, which waits for the seal
/// in flight and answers a failure the store keeps. Its answer is both
/// calls' being `Ok`.
fn failing(case: &str, db: &mut Db) -> Vec<bool> {
    match case {
        "wal" => batches(db, 5, 6),
        _ => {
            let sealed = db.seal().is_ok();
            let settled = db.settle().is_ok();
            vec![sealed && settled]
        }
    }
}

/// Whether the call is of the kind the case fails.
fn hits(case: &str, w: &str, p: &Path) -> bool {
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match case {
        "wal" => w == "fdatasync" && name.starts_with("wal-"),
        _ => {
            w == "fsync"
                && ["seal-", "pcs-", "seg-", "par-"]
                    .iter()
                    .any(|p| name.starts_with(p))
        }
    }
}

fn the_log(d: &Path) -> PathBuf {
    let mut wals: Vec<PathBuf> = std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("wal-"))
        })
        .collect();
    wals.sort();
    wals.pop().expect("the store has a log")
}

fn layer(ctl: &Path) {
    for case in CASES {
        let d = common::scratch(&format!("kernel-{case}"));
        let s = cutfs::watch(&[&d]);
        let mut db = Db::create(&d, opts()).unwrap();
        let mut answers = batches(&mut db, 0, 5);
        let other = std::fs::OpenOptions::new()
            .write(true)
            .open(the_log(&d))
            .unwrap();
        let mut once = true;
        s.fault(Box::new(move |w, p| {
            if once && hits(case, w, p) {
                once = false;
                return Some(libc::EIO);
            }
            None
        }));
        answers.extend(failing(case, &mut db));
        // The premise: the rule failed one call of the case's step, the
        // store's own, before anything after it ran.
        assert_eq!(
            s.faults(),
            1,
            "case {case}: the rule failed nothing of the case's step"
        );
        answers.extend(batches(&mut db, 6, BATCHES));
        let other_failed = other.sync_data().is_err();
        drop(other);
        s.cut_now();
        drop(db);
        s.restore(cutfs::Mode::Drop);
        let line = format!(
            "answers {answers:?}, other description failed {other_failed}, held {:?}",
            held(&d)
        );
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::write(ctl.join(format!("layer-{case}")), &line).unwrap();
    }
}

fn write(ctl: &Path, dev: &Path, case: &str) {
    let k = dev.join(case);
    let _ = std::fs::remove_dir_all(&k);
    std::fs::create_dir_all(&k).unwrap();
    let mut db = Db::create(&k, opts()).unwrap();
    let mut answers = batches(&mut db, 0, 5);
    let other = std::fs::OpenOptions::new()
        .write(true)
        .open(the_log(&k))
        .unwrap();
    mark(ctl, &format!("{case}-fail"));
    wait_for(ctl, &format!("{case}-failing"));
    answers.extend(failing(case, &mut db));
    mark(ctl, &format!("{case}-heal"));
    wait_for(ctl, &format!("{case}-healed"));
    answers.extend(batches(&mut db, 6, BATCHES));
    let other_failed = other.sync_data().is_err();
    std::fs::write(
        ctl.join(format!("kernel-{case}")),
        format!("{answers:?} {other_failed}"),
    )
    .unwrap();
    // The power goes: the device drops every write from here, the store's
    // closing included, and the driver mounts the filesystem again once
    // this process is gone.
    mark(ctl, &format!("{case}-cut"));
    wait_for(ctl, &format!("{case}-dropping"));
    std::mem::forget(other);
    std::mem::forget(db);
}

/// The writeback case (`wb`), the layer's errseq rule held to the kernel's
/// (`cutfs::WbFault`): a file written and synced through `a`, `b` opened
/// on it, a write through `a` whose writeback fails -- by the layer's rule
/// in phase `layer`, and on the device, written back by a `syncfs` of the
/// filesystem while the device fails every write, so that no description
/// of the file is told by the call that wrote it back. Then, in order: a
/// description opened before anyone was told syncs (told: line 3), a
/// second opened after syncs (not told: line 3), `a` and `b` sync (each
/// told once: line 2) and sync again (`Ok`), every description closes,
/// the caches are dropped where the kernel's are, and a description opened
/// then syncs (`Ok`: line 4). The answers, in that order.
fn layer_wb(ctl: &Path) {
    let d = common::scratch("kernel-wb");
    let s = cutfs::watch(&[&d]);
    let armed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let at = armed.clone();
    s.fail_writeback(Box::new(move |w, _p| {
        w.contains("write") && at.swap(false, std::sync::atomic::Ordering::SeqCst)
    }));
    // The rule armed for the dirty write alone: the layer records the
    // error at that write, as the device does at its writeback.
    let line = wb_sequence_armed(&d, move || {
        armed.store(true, std::sync::atomic::Ordering::SeqCst)
    });
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::write(ctl.join("layer-wb"), &line).unwrap();
}

/// The writeback case under the layer: `arm` called before the write
/// whose writeback fails.
fn wb_sequence_armed(d: &Path, arm: impl FnOnce()) -> String {
    use std::io::Write;
    let f = d.join("wb");
    let mut a = std::fs::File::create(&f).unwrap();
    a.write_all(&[b'k'; 4096]).unwrap();
    a.sync_data().unwrap();
    let b = std::fs::OpenOptions::new().write(true).open(&f).unwrap();
    arm();
    a.write_all(&[b'l'; 4096]).unwrap();
    wb_tail(&f, a, b, || {})
}

/// The sequence after the failed writeback, shared by both phases.
fn wb_tail(f: &Path, a: std::fs::File, b: std::fs::File, dropped: impl FnOnce()) -> String {
    let open = || std::fs::OpenOptions::new().write(true).open(f).unwrap();
    let told = |x: &std::fs::File| x.sync_data().is_err();
    let c = open();
    let c_told = told(&c);
    let e = open();
    let e_told = told(&e);
    let (a1, b1) = (told(&a), told(&b));
    let (a2, b2) = (told(&a), told(&b));
    drop((a, b, c, e));
    dropped();
    let last = open();
    let last_told = told(&last);
    format!(
        "opened before any was told: {c_told}, opened after: {e_told}, open at the error: {a1} {b1}, \
         again: {a2} {b2}, opened after every close: {last_told}"
    )
}

/// The writeback case on the device: the dirty write written back by a
/// `syncfs` of the filesystem while the driver has the device failing
/// every write, then the device healed, then the same sequence, with the
/// driver dropping the kernel's caches once every description is closed.
fn write_wb(ctl: &Path, dev: &Path) {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    let k = dev.join("wbcase");
    let _ = std::fs::remove_dir_all(&k);
    std::fs::create_dir_all(&k).unwrap();
    let f = k.join("wb");
    let mut a = std::fs::File::create(&f).unwrap();
    a.write_all(&[b'k'; 4096]).unwrap();
    a.sync_data().unwrap();
    let b = std::fs::OpenOptions::new().write(true).open(&f).unwrap();
    a.write_all(&[b'l'; 4096]).unwrap();
    mark(ctl, "wb-fail");
    wait_for(ctl, "wb-failing");
    // Written back by the filesystem's sync, through a description of the
    // directory: the file's own descriptions are told nothing by it.
    let dir = std::fs::File::open(&k).unwrap();
    // SAFETY: syncfs of a descriptor this function holds.
    let _ = unsafe { libc::syncfs(dir.as_raw_fd()) };
    drop(dir);
    mark(ctl, "wb-heal");
    wait_for(ctl, "wb-healed");
    let line = wb_tail(&f, a, b, || {
        mark(ctl, "wb-drop");
        wait_for(ctl, "wb-dropped");
    });
    std::fs::write(ctl.join("kernel-wb"), &line).unwrap();
}

fn read_wb(ctl: &Path) {
    let layer = std::fs::read_to_string(ctl.join("layer-wb")).unwrap();
    let kernel = std::fs::read_to_string(ctl.join("kernel-wb")).unwrap();
    println!("case wb: the layer:  {layer}");
    println!("case wb: the kernel: {kernel}");
    assert_eq!(layer, kernel, "case wb: the layer and the kernel differ");
    println!("case wb: the layer agrees");
}

fn read(ctl: &Path, dev: &Path, case: &str) {
    let wrote = std::fs::read_to_string(ctl.join(format!("kernel-{case}"))).unwrap();
    let (answers, other) = wrote.rsplit_once(' ').unwrap();
    let kernel = format!(
        "answers {answers}, other description failed {other}, held {:?}",
        held(&dev.join(case))
    );
    let layer = std::fs::read_to_string(ctl.join(format!("layer-{case}"))).unwrap();
    println!("case {case}: the layer:  {layer}");
    println!("case {case}: the kernel: {kernel}");
    assert_eq!(
        layer, kernel,
        "case {case}: the layer and the kernel differ"
    );
    println!("case {case}: the layer agrees");
}

#[test]
fn the_layer_answers_as_the_kernel_does() {
    let Ok(phase) = std::env::var("SUPDB_KERNEL_PHASE") else {
        eprintln!("SUPDB_KERNEL_PHASE unset: no device to hold the layer to (scripts/kernel.sh)");
        return;
    };
    let ctl = env_dir("SUPDB_KERNEL_CTL");
    match phase.split_once('-') {
        None if phase == "layer" => {
            layer(&ctl);
            layer_wb(&ctl);
        }
        Some(("write", "wb")) => write_wb(&ctl, &env_dir("SUPDB_KERNEL_DIR")),
        Some(("read", "wb")) => read_wb(&ctl),
        Some(("write", case)) => write(&ctl, &env_dir("SUPDB_KERNEL_DIR"), case),
        Some(("read", case)) => read(&ctl, &env_dir("SUPDB_KERNEL_DIR"), case),
        _ => panic!("no phase {phase}"),
    }
    // The driver's evidence that the phase ran to its end: a phase it asked
    // for that prints nothing (filtered, returned early) fails there.
    println!("kernel phase {phase}: ran");
}
