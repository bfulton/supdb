//! The tests' file layer (`tests/cutfs`) held to a kernel's own answer, on
//! a device that fails and drops writes when told: dm-flakey under an ext4
//! (`scripts/kernel.sh`, run by hand from `.github/workflows/kernel.yml`).
//! Nothing runs unless `SUPDB_KERNEL_PHASE` names a phase; the driver runs
//! the phases in order and swaps the device's table at each mark the test
//! leaves in `SUPDB_KERNEL_CTL`, a directory off the device.
//!
//! Two cases under `SyncPolicy::Always`: the log's fdatasync failed (`wal`),
//! and a seal's fsync failed (`seal`). The same history runs under the layer,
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
use std::time::{Duration, Instant};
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
    let t = Instant::now();
    while !ctl.join(name).exists() {
        assert!(
            t.elapsed() < Duration::from_secs(300),
            "the driver never made {name}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn mark(ctl: &Path, name: &str) {
    std::fs::write(ctl.join(name), b"").unwrap();
}

fn key(i: usize) -> Vec<u8> {
    format!("k{i:06}").into_bytes()
}

fn opts() -> Options {
    Options {
        sync: SyncPolicy::Always,
        publish_in_background: false,
        ..Options::default()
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
/// (`seal`).
fn failing(case: &str, db: &mut Db) -> Vec<bool> {
    match case {
        "wal" => batches(db, 5, 6),
        _ => vec![db.seal().is_ok()],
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
        let d = std::env::temp_dir().join(format!("supdb-kernel-{case}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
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
        None if phase == "layer" => layer(&ctl),
        Some(("write", case)) => write(&ctl, &env_dir("SUPDB_KERNEL_DIR"), case),
        Some(("read", case)) => read(&ctl, &env_dir("SUPDB_KERNEL_DIR"), case),
        _ => panic!("no phase {phase}"),
    }
}
