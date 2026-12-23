//! What stands under a name of a store's is a file of the store, or the
//! store says so.
//!
//! Its own binary because a store that waits at a pipe leaves its thread
//! there for the process's life.

#![cfg(target_os = "linux")]

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use supdb::{Db, Options, SyncPolicy};

mod common;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kept {
    Clear,
    OneFile,
    Cipher,
}

fn opts(kept: Kept) -> Options {
    let o = Options {
        sync: SyncPolicy::Always,
        one_file: kept == Kept::OneFile,
        ..common::options()
    };
    match kept {
        Kept::Clear | Kept::OneFile => o,
        #[cfg(feature = "cipher")]
        Kept::Cipher => Options {
            encryption: supdb::Encryption::Cipher(supdb::StoreCipher::new(
                common::Gcm::new(&[7; 32]),
                common::Gcm::new,
            )),
            ..o
        },
        #[cfg(not(feature = "cipher"))]
        Kept::Cipher => unreachable!("an arm under a cipher in a build without one"),
    }
}

fn arms() -> Vec<Kept> {
    let mut a = vec![Kept::Clear, Kept::OneFile];
    if cfg!(feature = "cipher") {
        a.push(Kept::Cipher);
    }
    a
}

/// A store with a sealed segment, its index, both manifest slots, and a
/// commit no segment holds: in a run's file, or in the log.
fn store(d: &Path, kept: Kept, runs: bool) {
    let mut db = Db::create(
        d,
        Options {
            direct_ingest: runs,
            ..opts(kept)
        },
    )
    .unwrap();
    for round in 0..2u8 {
        for i in 0..50u32 {
            db.append(format!("{round}-{i:04}").as_bytes(), b"kept");
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    db.settle().unwrap();
    db.append(b"tail", b"kept");
    db.commit().unwrap();
    db.crash();
}

fn files(d: &Path) -> Vec<String> {
    let mut n: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    n.sort();
    n
}

fn copied(from: &Path, to: &Path) {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    for n in files(from) {
        std::fs::copy(from.join(&n), to.join(&n)).unwrap();
    }
}

fn pipe(p: &Path) {
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
    // SAFETY: a path of this test's own, ended by a zero.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
}

/// The store in `d` opened, written, flushed and closed on a thread, and
/// what came of it: the first error, or nothing where all of it stood. A
/// thread still at it past the bound is stopped at a pipe.
fn used(d: &Path, kept: Kept, what: &str) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let at = d.to_path_buf();
    std::thread::spawn(move || {
        let run = || -> supdb::Result<()> {
            let mut db = Db::open(&at, opts(kept))?;
            let mut n = 0;
            db.scan(
                b"",
                usize::MAX,
                common::kv(&mut |_: &[u8], v: &[u8]| {
                    assert_eq!(v, b"kept");
                    n += 1;
                }),
            )?;
            assert_eq!(n, 101, "the store whole");
            for i in 0..3u8 {
                db.append(&[b'z', i], b"more");
                db.commit()?;
                db.flush()?;
            }
            db.close()
        };
        let _ = tx.send(run().map_err(|e| e.to_string()));
    });
    rx.recv_timeout(Duration::from_secs(20))
        .unwrap_or_else(|_| panic!("{what}: no answer"))
}

/// Every file of a store in turn a link to a file outside it, and in turn a
/// pipe. The store never writes a byte outside its directory and never waits
/// at a pipe: it answers an error that names the file, or works without it.
#[test]
fn a_link_or_a_pipe_under_a_stores_name_is_refused_and_never_followed() {
    for (kept, runs) in arms().into_iter().flat_map(|k| [(k, false), (k, true)]) {
        let base = common::scratch(&format!("links-{kept:?}-{runs}"));
        store(&base, kept, runs);
        let names = files(&base);
        let run = names.iter().any(|n| n.starts_with("direct-"));
        // Under a cipher a run's file is in memory, its records in the log.
        assert!(
            run || !runs || kept == Kept::Cipher,
            "{kept:?}: the premise, a run's file"
        );
        for want in ["LOCK", "manifest", "manifest.alt", "wal-0"] {
            assert!(
                names.iter().any(|n| n.starts_with(want)),
                "{kept:?}: the premise, a file {want} among {names:?}"
            );
        }
        // The names a store makes next, a rotation's log file among them.
        let next = names
            .iter()
            .filter_map(|n| n.strip_prefix("wal-")?.parse::<u64>().ok())
            .max()
            .unwrap()
            + 1;
        let mut planted = names.clone();
        planted.push(format!("wal-{next:08}"));
        let mut refused = Vec::new();
        for name in &planted {
            for piped in [false, true] {
                let what = format!("{kept:?} {name} {}", if piped { "pipe" } else { "link" });
                let d = base.with_extension("cut");
                copied(&base, &d);
                let outside: PathBuf = base.with_extension("outside");
                match std::fs::copy(base.join(name), &outside) {
                    Ok(_) => std::fs::remove_file(d.join(name)).unwrap(),
                    Err(_) => std::fs::write(&outside, b"someone else's").unwrap(),
                }
                let before = std::fs::read(&outside).unwrap();
                if piped {
                    pipe(&d.join(name));
                } else {
                    std::os::unix::fs::symlink(&outside, d.join(name)).unwrap();
                }
                let got = used(&d, kept, &what);
                assert!(
                    std::fs::read(&outside).unwrap() == before,
                    "{what}: the file outside was written"
                );
                if let Err(e) = &got {
                    assert!(
                        e.contains("not a file of a store"),
                        "{what}: refused for something else: {e}"
                    );
                    refused.push(what);
                }
                let _ = std::fs::remove_dir_all(&d);
                let _ = std::fs::remove_file(&outside);
            }
        }
        for want in ["LOCK", "manifest", "wal-0"] {
            assert!(
                refused.iter().any(|r| r.contains(want)),
                "{kept:?}: {want} among the refused: {refused:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// A log whose first sector was lost over a commit is copied aside before it
/// is cut (`wal_set_aside`): not through a link that stands at the copy's
/// name, which wrote the log over a file outside the store.
#[test]
fn a_logs_copy_set_aside_is_not_written_through_a_link() {
    let d = common::scratch("links-aside");
    let mut db = Db::create(
        &d,
        Options {
            // The commit in the log, not in a run's file.
            direct_ingest: false,
            ..opts(Kept::Clear)
        },
    )
    .unwrap();
    for k in [b"a", b"b"] {
        db.append(k, &[b'v'; 600]);
        db.commit().unwrap();
    }
    db.crash();
    let log = d.join("wal-00000000");
    let mut bytes = std::fs::read(&log).unwrap();
    bytes[..512].fill(0);
    std::fs::write(&log, &bytes).unwrap();
    let whole = d.with_extension("whole");
    copied(&d, &whole);
    let outside = d.with_extension("outside");
    std::fs::write(&outside, b"someone else's").unwrap();
    std::os::unix::fs::symlink(&outside, d.join("wal-00000000.aside")).unwrap();
    let e = Db::open(&d, opts(Kept::Clear)).err().expect("refused");
    assert!(e.to_string().contains("not a file of a store"), "{e}");
    assert_eq!(std::fs::read(&outside).unwrap(), b"someone else's");
    assert_eq!(std::fs::read(&log).unwrap(), bytes, "and the log as found");
    // The premise: with nothing at the name the copy is made there.
    let _ = Db::open(&whole, opts(Kept::Clear));
    assert_eq!(
        std::fs::read(whole.join("wal-00000000.aside")).unwrap(),
        bytes
    );
    for p in [&d, &whole] {
        let _ = std::fs::remove_dir_all(p);
    }
    let _ = std::fs::remove_file(&outside);
}
