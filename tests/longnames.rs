//! A name past what a directory takes, met by a process for the first
//! time.
//!
//! The door asks one question of a path, a load of one word, where no
//! store under a cipher or in one file is open and no name past what a
//! directory holds has been met; a process that makes such a name, or
//! reads one off a slot, sets a bit of that word first, and from then on
//! the door gives such a file its short form (`vault::LONG_NAMES`,
//! `vault::Behind::Fitted`). The bit is the process's, set once and never
//! cleared, so a test of where it is set is a process that has not set it
//! yet: this binary holds one test, and its store is written by a second
//! process, this binary again, so that each of the two sets the bit at
//! one place alone -- the writer where it makes a fence for a name
//! (`vault::fence_named`), the opener where its open reads the slot's
//! names (`vault::fitted`). Either setting taken out, the door's
//! assertion fails that process at the first long name it is handed,
//! under the checked profile the tests run in.

use std::path::PathBuf;
use supdb::{Db, Options};

mod common;
use common::vf;

const CHILD: &str = "SUPDB_LONGNAMES_CHILD";

fn options() -> Options {
    Options {
        seal_bytes: 64 << 10,
        partition_bytes: Some(1024),
        l0_trigger: 2,
        ..common::files(common::options())
    }
}

fn key(i: u32) -> Vec<u8> {
    [
        &b"tenant-00000042/".repeat(19)[..300],
        format!("{i:05}").as_bytes(),
    ]
    .concat()
}

const KEYS: u32 = 3000;

/// The writer's half, run by the test below in a process of its own, and
/// nothing where the test's variable is not set.
#[test]
fn the_child_writes_a_store_of_long_names() {
    let Some(dir) = std::env::var_os(CHILD) else {
        return;
    };
    let mut db = Db::create(&PathBuf::from(dir), options()).unwrap();
    for j in 0..KEYS {
        db.put(&key(j * 7 % KEYS), b"v");
        if j % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.close().unwrap();
}

/// A store whose partitions stand under short names, written by another
/// process, opens in this one, which has made no name: every key reads,
/// more are written and merged, and the store opens again.
#[test]
fn a_store_of_long_names_opens_in_a_process_that_made_none() {
    if std::env::var_os(CHILD).is_some() {
        return;
    }
    let d = std::env::temp_dir().join(format!("supdb-next-longnames-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "the_child_writes_a_store_of_long_names",
            "--exact",
            "--nocapture",
        ])
        .env(CHILD, &d)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "the writer's process failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let short = std::fs::read_dir(&d)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains("-="))
        .count();
    assert!(short >= 2, "premise: partitions under short names: {short}");
    let mut db = Db::open(&d, options()).expect("the store opens where no long name was made");
    let read = |db: &Db, i: u32| {
        let mut n = 0;
        db.read_all(&key(i), vf(&mut |_| n += 1)).unwrap();
        n
    };
    assert!(
        (0..KEYS).all(|i| read(&db, i) == 1),
        "a key lost at the open"
    );
    for i in KEYS..KEYS + 1000 {
        db.put(&key(i), b"w");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    let db = Db::open(&d, options()).unwrap();
    assert!(
        (0..KEYS + 1000).all(|i| read(&db, i) == 1),
        "a key lost after the merge"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
