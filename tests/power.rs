//! Power cuts through the tests' file layer (`tests/cutfs`): what no sync
//! covered is lost or torn, at every step a store's history takes.
//!
//! The layer binds this binary's writes, syncs and changes of names, so
//! the binary is its own: a test elsewhere that counts a process-wide
//! effect sees none of it.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use supdb::{Db, Options, Reader, SyncPolicy};

mod common;
mod cutfs;

use common::vf;
use cutfs::Mode;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::canonicalize(&d).unwrap()
}

fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn sync_dir(d: &Path) {
    std::fs::File::open(d).unwrap().sync_all().unwrap();
}

// -- the layer itself ------------------------------------------------------

#[test]
fn a_file_no_sync_covered_is_lost_and_one_synced_with_its_name_is_kept() {
    use std::io::Write;
    let d = dir("cut-layer-basic");
    let s = cutfs::watch(&[&d]);
    // Written, never synced.
    std::fs::write(d.join("a"), b"lost").unwrap();
    // Synced, its name not.
    let mut f = std::fs::File::create(d.join("b")).unwrap();
    f.write_all(b"data only").unwrap();
    f.sync_data().unwrap();
    // Synced, and its name.
    let mut f = std::fs::File::create(d.join("c")).unwrap();
    f.write_all(b"kept").unwrap();
    f.sync_all().unwrap();
    sync_dir(&d);
    // Written past its sync.
    f.write_all(b" and more").unwrap();
    assert!(s.steps() >= 6, "the layer counted the steps: {}", s.steps());
    s.restore(Mode::Drop);
    assert_eq!(
        names(&d),
        vec!["a", "b", "c"],
        "every name is synced by the barrier"
    );
    assert_eq!(
        std::fs::read(d.join("a")).unwrap(),
        b"",
        "unsynced bytes are gone"
    );
    assert_eq!(std::fs::read(d.join("b")).unwrap(), b"data only");
    assert_eq!(std::fs::read(d.join("c")).unwrap(), b"kept");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_name_no_barrier_covered_is_lost() {
    use std::io::Write;
    let d = dir("cut-layer-names");
    std::fs::write(d.join("old"), b"old bytes").unwrap();
    let s = cutfs::watch(&[&d]);
    let mut f = std::fs::File::create(d.join("tmp")).unwrap();
    f.write_all(b"new bytes").unwrap();
    f.sync_all().unwrap();
    std::fs::rename(d.join("tmp"), d.join("old")).unwrap();
    std::fs::write(d.join("x"), b"").unwrap();
    std::fs::remove_file(d.join("x")).unwrap();
    s.restore(Mode::Drop);
    assert_eq!(names(&d), vec!["old"], "the rename and the create are lost");
    assert_eq!(std::fs::read(d.join("old")).unwrap(), b"old bytes");
    // And with the barrier, kept.
    let mut f = std::fs::File::create(d.join("tmp")).unwrap();
    f.write_all(b"new bytes").unwrap();
    f.sync_all().unwrap();
    std::fs::rename(d.join("tmp"), d.join("old")).unwrap();
    sync_dir(&d);
    s.restore(Mode::Drop);
    assert_eq!(names(&d), vec!["old"]);
    assert_eq!(std::fs::read(d.join("old")).unwrap(), b"new bytes");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_cut_at_a_step_is_taken_before_its_call() {
    use std::io::Write;
    let d = dir("cut-layer-step");
    let s = cutfs::watch(&[&d]);
    let mut f = std::fs::File::create(d.join("f")).unwrap();
    sync_dir(&d);
    let base = s.steps();
    // Steps: write, fsync, write, fsync.
    s.cut_at(base + 4);
    f.write_all(b"one").unwrap();
    f.sync_data().unwrap();
    assert!(!s.taken());
    f.write_all(b"two").unwrap();
    f.sync_data().unwrap();
    assert!(s.taken(), "the cut came at the second sync");
    s.restore(Mode::Drop);
    assert_eq!(std::fs::read(d.join("f")).unwrap(), b"one");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_tear_keeps_sectors_of_each_side_and_nothing_else() {
    use std::io::Write;
    let d = dir("cut-layer-tear");
    let s = cutfs::watch(&[&d]);
    let mut f = std::fs::File::create(d.join("f")).unwrap();
    f.write_all(&[1u8; 4096]).unwrap();
    f.sync_all().unwrap();
    sync_dir(&d);
    drop(f);
    let mut seen_new = false;
    let mut seen_old = false;
    for seed in 0..64 {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(d.join("f"))
            .unwrap();
        f.write_all(&[2u8; 8192]).unwrap();
        drop(f);
        s.restore(Mode::Tear(seed));
        let b = std::fs::read(d.join("f")).unwrap();
        assert!(
            b.len() == 4096 || b.len() == 8192,
            "a length of one side: {}",
            b.len()
        );
        for (i, sec) in b.chunks(512).enumerate() {
            let v = sec[0];
            assert!(sec.iter().all(|&x| x == v), "a sector whole: {i}");
            assert!(
                v == 2 || (v == 1 && i < 8) || (v == 0 && i >= 8),
                "sector {i} holds {v}"
            );
            seen_new |= v == 2;
            seen_old |= v == 1;
        }
        // Back to the synced state for the next seed.
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(d.join("f"))
            .unwrap();
        f.write_all(&[1u8; 4096]).unwrap();
        f.sync_all().unwrap();
    }
    assert!(seen_new && seen_old, "the tears kept both sides");
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
}

// -- the store -------------------------------------------------------------

fn read_vec(db: &Reader, key: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    db.read_all(key, vf(&mut |v| out.push(v.to_vec()))).unwrap();
    out
}

fn key(i: usize) -> Vec<u8> {
    format!("k{:04}", i % 37).into_bytes()
}

fn val(i: usize) -> Vec<u8> {
    format!("v{i:06}-").repeat(1 + i % 5).into_bytes()
}

/// A history of `n` commits of three appends each under `opts`, with a
/// seal, a flush or a sync every few: the count of commits that a call
/// which returned before the cut promised, and the count that returned at
/// all.
fn history(d: &Path, opts: &Options, s: &cutfs::Session, n: usize) -> (usize, usize) {
    let mut db = Db::create(d, opts.clone()).unwrap();
    let every = matches!(opts.sync, SyncPolicy::Always);
    let mut acked = 0;
    let mut done = 0;
    for c in 0..n {
        for j in 0..3 {
            let i = c * 3 + j;
            db.append(&key(i), &val(i));
        }
        if db.commit().is_err() {
            break;
        }
        done += 1;
        if every && !s.taken() {
            acked = done;
        }
        let r = match c % 7 {
            3 => db.seal().map(|()| false),
            5 => db.flush().map(|()| true),
            6 => db.sync().map(|()| true),
            _ => Ok(false),
        };
        match r {
            Ok(promised) => {
                if promised && !s.taken() {
                    acked = done;
                }
            }
            Err(_) => break,
        }
    }
    // The cut where none came during the history, with the store alive.
    s.cut_now();
    gone(db, opts);
    (acked, done)
}

/// The store ended once the cut is taken: by a drop, since whatever it
/// writes after the cut is no part of what the restore lays. A crash
/// (`Db::crash`) forgets the store's descriptors, and the hundreds of cuts
/// a test takes would hold the process's every one.
fn gone(db: Db, _opts: &Options) {
    drop(db);
}

/// The store at `d` holds the first `k` commits of the history for some
/// `k` between `at_least` and `at_most`: each key's values are a prefix of
/// its own, of one length across keys.
fn holds_a_prefix(
    d: &Path,
    opts: &Options,
    at_least: usize,
    at_most: usize,
) -> Result<usize, String> {
    let db = match Db::open(d, opts.clone()) {
        Ok(db) => db,
        // A cut inside the creation, which never returned: no store, said
        // so, and the creation takes the directory again.
        Err(e) if at_least == 0 && e.kind() == std::io::ErrorKind::NotFound => {
            if !e.to_string().contains("no store at") {
                return Err(format!("open: {e}"));
            }
            let db = Db::create(d, opts.clone()).map_err(|e| format!("create again: {e}"))?;
            let held: usize = (0..37).map(|k| read_vec(&db, &key(k)).len()).sum();
            gone(db, opts);
            if held != 0 {
                return Err(format!("a store made again holds {held} values"));
            }
            return Ok(0);
        }
        Err(e) => return Err(format!("open: {e}")),
    };
    let got: Vec<Vec<Vec<u8>>> = (0..37).map(|k| read_vec(&db, &key(k))).collect();
    for k in at_least..=at_most {
        let mut want: Vec<Vec<Vec<u8>>> = vec![Vec::new(); 37];
        for i in 0..k * 3 {
            want[i % 37].push(val(i));
        }
        if want == got {
            gone(db, opts);
            return Ok(k);
        }
    }
    let total: usize = got.iter().map(|v| v.len()).sum();
    gone(db, opts);
    // The values held by the write that made each, in each key's order.
    let held: Vec<String> = got
        .iter()
        .enumerate()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| {
            let at: Vec<String> = v
                .iter()
                .map(|x| {
                    String::from_utf8_lossy(&x[1..7])
                        .trim_start_matches('0')
                        .to_string()
                })
                .collect();
            format!("k{k}=[{}]", at.join(","))
        })
        .collect();
    Err(format!(
        "the store holds {total} values, no prefix of {at_least} to {at_most} commits: {}",
        held.join(" ")
    ))
}

/// Every step of a history cut, each state dropped and torn, and every
/// reopen a prefix of what was committed that holds every commit that
/// returned before the cut.
fn every_step(name: &str, opts: Options, n: usize, tears: u64) {
    every_step_but(name, opts, n, tears, None);
}

/// `every_step`, with the syncs `skip` names taken as not made: the
/// failures, where `skip` is given, for the control to read.
fn every_step_but(
    name: &str,
    opts: Options,
    n: usize,
    tears: u64,
    skip: Option<fn(&str, &Path) -> bool>,
) -> Vec<String> {
    let d = dir(name);
    let s = cutfs::watch(&[&d]);
    // A first pass for the count of steps.
    history(&d, &opts, &s, n);
    let total = s.steps();
    // From the creation's first step: a cut inside it is no store, made
    // again (`holds_a_prefix`).
    let from = 1;
    assert!(total > 20, "the history took {total} steps");
    s.restore(Mode::Drop);
    let mut fails = Vec::new();
    let most = std::env::var("CUT_FAILS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    for at in from..=total + 1 {
        for mode in std::iter::once(Mode::Drop).chain((0..tears).map(|t| Mode::Tear(at * 131 + t)))
        {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let _ = std::fs::remove_file(e.path());
            }
            sync_dir(&d);
            s.restore(Mode::Drop);
            if let Some(f) = skip {
                s.skip(Box::new(move |w: &str, p: &Path| f(w, p)));
            }
            s.cut_at(at);
            let (acked, done) = history(&d, &opts, &s, n);
            let cut = s.cut_step();
            let trail = s.trail();
            s.restore(mode);
            let laid: Vec<String> = names(&d)
                .into_iter()
                .map(|n| {
                    let m = std::fs::metadata(d.join(&n)).unwrap();
                    use std::os::unix::fs::MetadataExt;
                    format!("{n} {} bytes, inode {}", m.len(), m.ino())
                })
                .collect();
            let kept = dir(&format!("{name}-laid"));
            for n in names(&d) {
                std::fs::copy(d.join(&n), kept.join(&n)).unwrap();
            }
            if let Err(e) = holds_a_prefix(&d, &opts, acked, done) {
                let to = d.with_file_name(format!(
                    "{}-fail{}",
                    d.file_name().unwrap().to_string_lossy(),
                    fails.len()
                ));
                let _ = std::fs::remove_dir_all(&to);
                std::fs::rename(&kept, &to).unwrap();
                fails.push(format!(
                    "cut before step {at} ({cut:?}), {mode:?}: {e}; {acked} commits returned before it\n  laid: {}\n  {}",
                    laid.join("; "),
                    trail.join("\n  ")
                ));
                if fails.len() >= most {
                    break;
                }
            }
        }
        if fails.len() >= most {
            break;
        }
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&d);
    if skip.is_none() {
        assert!(fails.is_empty(), "{}", fails.join("\n\n"));
    }
    fails
}

fn base() -> Options {
    Options {
        seal_bytes: 4 << 10,
        partition_bytes: Some(8 << 10),
        sync: SyncPolicy::Always,
        ..common::options()
    }
}

fn cipher(o: Options) -> Options {
    Options {
        encryption: supdb::Encryption::Cipher(supdb::StoreCipher::new(
            common::Gcm::new(&[0x5a; 32]),
            common::Gcm::new,
        )),
        ..o
    }
}

fn one(o: Options) -> Options {
    Options {
        one_file: true,
        ..o
    }
}

fn every(n: u32) -> Options {
    Options {
        sync: SyncPolicy::EveryN(n),
        ..base()
    }
}

fn held() -> Options {
    Options {
        sync: SyncPolicy::Explicit,
        ..base()
    }
}

#[test]
fn every_step_under_always_reopens_to_what_returned() {
    every_step("cut-always", base(), 24, 2);
}

#[test]
fn every_step_under_every_n_reopens_to_what_a_sync_promised() {
    every_step("cut-every", every(3), 24, 2);
}

#[test]
fn every_step_of_a_held_log_reopens_to_what_a_sync_promised() {
    every_step("cut-held", held(), 24, 2);
}

#[test]
fn every_step_under_a_cipher_reopens_to_what_returned() {
    every_step("cut-cipher", cipher(base()), 24, 2);
    every_step("cut-cipher-held", cipher(held()), 24, 1);
}

#[test]
fn every_step_in_one_file_reopens_to_what_returned() {
    every_step("cut-one", one(base()), 24, 2);
    every_step("cut-one-held", one(held()), 24, 1);
}

#[test]
fn every_step_in_one_file_under_a_cipher_reopens_to_what_returned() {
    every_step("cut-one-cipher", one(cipher(base())), 24, 2);
}

/// The control: the log's syncs taken as not made, and the same history
/// reopens without what its commits were promised.
#[test]
fn the_log_without_its_sync_fails_the_cut() {
    let fails = every_step_but(
        "cut-no-wal-sync",
        base(),
        24,
        0,
        Some(|w, p| {
            w == "fdatasync"
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("wal-"))
        }),
    );
    assert!(
        !fails.is_empty(),
        "a log never synced lost nothing a cut can see"
    );
}

/// The control: the directory's syncs taken as not made, and the names a
/// seal and a run's close made are lost.
#[test]
fn the_directory_without_its_sync_fails_the_cut() {
    let fails = every_step_but(
        "cut-no-dir-sync",
        base(),
        24,
        0,
        Some(|w, p| w == "fsync" && std::fs::metadata(p).is_ok_and(|m| m.is_dir())),
    );
    assert!(
        !fails.is_empty(),
        "a directory never synced lost nothing a cut can see"
    );
}

/// What a creation a crash ended before its first slot landed leaves --
/// the lock, the temp name, the first log file, the data file of a store
/// in one file -- is no store: the open says so and changes nothing, and
/// the creation takes the directory again, in the clear and under a
/// cipher with its marker.
#[test]
fn a_creation_cut_before_its_slot_is_no_store_and_is_made_again() {
    for (name, opts, left) in [
        (
            "cut-create-files",
            base(),
            vec!["LOCK", "manifest.tmp", "wal-00000000"],
        ),
        (
            "cut-create-one",
            one(base()),
            vec!["LOCK", "manifest.tmp", "store.one"],
        ),
        (
            "cut-create-cipher",
            cipher(base()),
            vec!["LOCK", "supdb.cipher", "manifest.tmp"],
        ),
    ] {
        let d = dir(name);
        for n in &left {
            std::fs::write(d.join(n), b"").unwrap();
        }
        let before = names(&d);
        let e = Db::open(&d, opts.clone()).err().expect("no store");
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{name}: {e}");
        assert!(e.to_string().contains("no store at"), "{name}: {e}");
        assert_eq!(names(&d), before, "{name}: the open changed the directory");
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.append(b"k", b"v");
        db.commit().unwrap();
        db.close().unwrap();
        let db = Db::open(&d, opts.clone()).unwrap();
        assert_eq!(read_vec(&db, b"k"), vec![b"v".to_vec()], "{name}");
        drop(db);
        assert!(
            !names(&d).iter().any(|n| n == "manifest.tmp"),
            "{name}: {:?}",
            names(&d)
        );
        let _ = std::fs::remove_dir_all(&d);
    }
    // Beside anything a creation does not write, the leavings are not
    // swept: a store under a cipher is still made in an empty directory
    // alone.
    let d = dir("cut-create-foreign");
    for n in ["LOCK", "manifest.tmp", "notes.txt"] {
        std::fs::write(d.join(n), b"").unwrap();
    }
    let e = Db::create(&d, cipher(base())).err().expect("refused");
    assert!(e.to_string().contains("empty directory"), "{e}");
    assert!(names(&d).iter().any(|n| n == "notes.txt"));
    let _ = std::fs::remove_dir_all(&d);
}
