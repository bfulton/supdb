//! The kinds a caller is answered with where a step of the store fails:
//! each way the library words an error from a caught one keeps the caught
//! one's kind and carries it as the source, and only bytes the store
//! refuses read as `InvalidData`. One test a class of the sites that word
//! an error (`vault::context`, `vault::damaged`, `vault::reworded`,
//! `vault::copied`), each with the failure made; the class whose failure
//! is the system's own, a step that cannot open a file, has a binary of
//! its own (`tests/nofile.rs`), since what it changes is the process's.

use std::error::Error as _;
use std::path::PathBuf;
use supdb::{Db, Options};

mod common;
use common::{kv, vf};

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("supdb-next-errors-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn k(i: u32) -> Vec<u8> {
    format!("key {i:08}").into_bytes()
}

/// The errors under `e`, by `source()`, outermost first.
fn chain(e: &supdb::Error) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = e.source();
    while let Some(s) = at {
        out.push(s.to_string());
        at = s.source();
    }
    out
}

/// The store's segment files in `dir`, largest first.
fn segments(dir: &std::path::Path) -> Vec<(u64, String)> {
    let mut v: Vec<(u64, String)> = common::store_names(dir)
        .into_iter()
        .filter(|n| n.ends_with(".sup"))
        .map(|n| (common::store_len(dir.join(&n)), n))
        .collect();
    v.sort();
    v.reverse();
    v
}

/// A read of a segment whose bytes the reader refuses: the answer is the
/// refusal's kind, `InvalidData`, in the step's words, with the segment's
/// own refusal as its source. Made by a changed byte in a segment's value
/// blocks, values long enough to lie outside the key section the open
/// checks, so that the read that reaches the block refuses it.
#[test]
fn a_read_of_a_changed_byte_is_damage_with_the_refusal_under_it() {
    let dir = scratch("read");
    let opts = || Options {
        one_file: false,
        ..common::options()
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    for i in 0..2_000u32 {
        db.append(&k(i), &vec![(i % 251) as u8; 5_000]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    let (len, name) = segments(&dir).into_iter().next().expect("a segment");
    let path = dir.join(&name);
    let pristine = std::fs::read(&path).unwrap();
    // A byte the open does not check and a read does: the first, of a
    // walk through the file, whose store opens and refuses a read.
    let mut found = None;
    for at in (64..len as usize).step_by(len as usize / 64) {
        let mut bytes = pristine.clone();
        bytes[at] ^= 0x5a;
        std::fs::write(&path, &bytes).unwrap();
        let Ok(db) = Db::open(&dir, opts()) else {
            continue;
        };
        let mut failed = None;
        for i in 0..2_000u32 {
            if let Err(e) = db.read_all(&k(i), vf(&mut |_| {})) {
                failed = Some(e);
                break;
            }
        }
        if failed.is_none() {
            failed = db.scan(b"", usize::MAX, kv(&mut |_, _| {})).err();
        }
        drop(db);
        if let Some(e) = failed {
            found = Some(e);
            break;
        }
    }
    let e = found.expect("the premise: a changed byte a read refuses and the open does not");
    assert_eq!(e.kind(), supdb::ErrorKind::Damaged, "{e}");
    let words = e.to_string();
    assert!(
        words.starts_with("segment ") || words.starts_with("block cache read"),
        "the step's words: {words}"
    );
    let under = chain(&e);
    assert!(
        under.first().is_some_and(|s| words.ends_with(s.as_str())),
        "the segment's refusal is the source, as the words show it: {words} / {under:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A settled store of one partition, closed: its directory and the
/// partition's file name.
fn settled(name: &str) -> (PathBuf, String) {
    let dir = scratch(name);
    let mut db = Db::create(&dir, plain()).unwrap();
    for i in 0..2_000u32 {
        db.append(&k(i), &[(i % 251) as u8; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    let (_, seg) = segments(&dir).into_iter().next().expect("a segment");
    (dir, seg)
}

/// A store of files, whatever the tests' switch, since these tests change
/// a file of the directory by its name.
fn plain() -> Options {
    Options {
        one_file: false,
        ..common::options()
    }
}

/// A segment the open cannot map for any reason but its absence -- a
/// directory where the file was, which the system refuses to map -- is
/// that failure, of its own kind and with the system's code under it, in
/// the segment's words, and is not called missing from the store. (A
/// segment the directory does not hold is refused by the open's look at
/// its manifest slot before any segment is mapped.)
#[test]
fn a_segment_the_open_cannot_map_is_that_failure_and_not_a_missing_one() {
    let (dir, seg) = settled("notafile");
    std::fs::remove_file(dir.join(&seg)).unwrap();
    std::fs::create_dir(dir.join(&seg)).unwrap();
    let e = Db::open(&dir, plain())
        .err()
        .expect("an open of a directory for a segment");
    assert_eq!(
        e.kind(),
        supdb::ErrorKind::Io,
        "the system's refusal to map: {e}"
    );
    assert!(!e.to_string().contains("not in the store"), "{e}");
    assert!(e.to_string().contains(&seg), "the segment named: {e}");
    let under = e.source().and_then(|s| s.downcast_ref::<std::io::Error>());
    assert_eq!(
        under.map(std::io::Error::kind),
        Some(e.as_io().kind()),
        "{e}"
    );
    assert_eq!(
        under.and_then(std::io::Error::raw_os_error),
        Some(libc::ENODEV),
        "{e}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// An open that refuses a segment's bytes answers the refusal's kind in
/// the segment's words, with the refusal under them.
#[test]
fn an_open_refusing_a_segment_carries_the_refusal() {
    let (dir, seg) = settled("refused");
    let path = dir.join(&seg);
    let mut bytes = std::fs::read(&path).unwrap();
    let at = bytes.len() / 2;
    bytes[at] ^= 0x5a;
    std::fs::write(&path, &bytes).unwrap();
    let e = Db::open(&dir, plain())
        .err()
        .expect("the premise: the open refuses the byte");
    assert_eq!(e.kind(), supdb::ErrorKind::Damaged, "{e}");
    let words = e.to_string();
    assert!(words.starts_with(&format!("segment {seg}: ")), "{words}");
    let under = chain(&e);
    assert!(
        under.first().is_some_and(|s| words.ends_with(s.as_str())),
        "the refusal under the words: {words} / {under:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
