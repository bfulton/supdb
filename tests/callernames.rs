//! A file or a directory the caller names keeps that name, however long.
//!
//! The door gives a name of the engine's past what a directory takes a
//! short form (`vault::Behind::Fitted`), from the first such name a
//! process meets, or beside a store in one file or under a cipher. A
//! path a caller gives is none of the engine's: a checkpoint's directory
//! and a segment writer's file go by the names they are given, in every
//! one of those states and in a process that is in none. The states are
//! the process's, so each is a process of its own, this binary again.

use std::path::{Path, PathBuf};
use supdb::{Blob, Db, Options, SegmentOptions, SegmentWriter};

mod common;
use common::vf;

const CHILD: &str = "SUPDB_CALLERNAMES_CHILD";
const STATE: &str = "SUPDB_CALLERNAMES_STATE";

/// The lengths of the last component: under the door's bound, past it with
/// a checkpoint's temp suffix alone, past it whole, and the longest a
/// checkpoint's temp name leaves room for.
const LENGTHS: [usize; 4] = [150, 186, 210, 240];

#[cfg(all(feature = "cipher", target_os = "linux"))]
fn cipher() -> supdb::StoreCipher {
    use common::Gcm;
    supdb::StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new).key_id(7)
}

fn plain() -> Options {
    common::files(common::options())
}

/// What the process holds while the caller's names are given: nothing the
/// door stands before, a store whose partitions have long names, a store
/// in one file, or one under a cipher.
fn held(state: &str, dir: &Path) -> Option<Db> {
    let one = |i: u32, wide: usize| [&vec![b'k'; wide][..], &i.to_be_bytes()].concat();
    let (opts, wide) = match state {
        "none" => return None,
        "long" => (
            Options {
                partition_bytes: Some(1024),
                l0_trigger: 2,
                seal_bytes: 64 << 10,
                ..plain()
            },
            300,
        ),
        "one" => (
            Options {
                one_file: true,
                ..common::options()
            },
            8,
        ),
        #[cfg(all(feature = "cipher", target_os = "linux"))]
        "cipher" => (
            Options {
                encryption: supdb::Encryption::Cipher(cipher()),
                ..plain()
            },
            8,
        ),
        s => panic!("no such state: {s}"),
    };
    let mut db = Db::create(dir, opts).unwrap();
    for i in 0..2000 {
        db.put(&one(i, wide), b"v");
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    db.settle().unwrap();
    if state == "long" {
        let short = names(dir).iter().filter(|n| n.contains("-=")).count();
        assert!(short >= 1, "premise: a partition under a short name");
    }
    Some(db)
}

fn names(dir: &Path) -> Vec<String> {
    let mut n: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    n.sort();
    n
}

/// One state's half, run by the test below in a process of its own, and
/// nothing where the test's variable is not set.
#[test]
fn the_child_gives_long_names_of_its_own() {
    let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) else {
        return;
    };
    let state = std::env::var(STATE).unwrap();
    let held = held(&state, &root.join("held"));
    let mut db = Db::create(&root.join("db"), plain()).unwrap();
    db.put(b"a key", b"a value");
    db.commit().unwrap();
    let (cks, segs) = (root.join("cks"), root.join("segs"));
    std::fs::create_dir(&cks).unwrap();
    std::fs::create_dir(&segs).unwrap();
    let mut given = Vec::new();
    for len in LENGTHS {
        let name = "n".repeat(len);
        given.push(name.clone());

        let to = cks.join(&name);
        db.checkpoint(&to)
            .unwrap_or_else(|e| panic!("{state}: a checkpoint of {len} bytes: {e}"));
        assert_eq!(names(&cks), given, "{state}: the checkpoints' names");
        let ck = Db::open(&to, plain()).unwrap();
        let mut n = 0;
        ck.read_all(
            b"a key",
            vf(&mut |v| {
                assert_eq!(v, b"a value");
                n += 1;
            }),
        )
        .unwrap();
        assert_eq!(n, 1, "{state}: the checkpoint of {len} bytes reads");
        ck.close().unwrap();

        let path = segs.join(&name);
        let mut w = SegmentWriter::create(&path, &SegmentOptions::default())
            .unwrap_or_else(|e| panic!("{state}: a segment of {len} bytes: {e}"));
        w.begin(b"k").unwrap();
        w.value(b"v");
        w.end().unwrap();
        w.finish(1).unwrap();
        assert_eq!(names(&segs), given, "{state}: the segments' names");
        let blob = Blob::open(supdb::VecBytes(std::fs::read(&path).unwrap())).unwrap();
        assert_eq!(blob.keys(), 1, "{state}: the segment of {len} bytes reads");
        SegmentWriter::recover_direct(&path)
            .unwrap_or_else(|e| panic!("{state}: a walk of {len} bytes: {e}"));
    }
    db.close().unwrap();
    if let Some(db) = held {
        db.close().unwrap();
    }
    println!("{state} done");
}

#[test]
fn a_name_the_caller_gives_is_the_name_it_finds() {
    if std::env::var_os(CHILD).is_some() {
        return;
    }
    let mut states = vec!["none", "long", "one"];
    if cfg!(all(feature = "cipher", target_os = "linux")) {
        states.push("cipher");
    }
    let mut failed = Vec::new();
    for state in states {
        let d = common::scratch_name(&format!("callernames-{state}"));
        std::fs::create_dir_all(&d).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "the_child_gives_long_names_of_its_own",
                "--exact",
                "--nocapture",
            ])
            .env(CHILD, &d)
            .env(STATE, state)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() || !said.contains(&format!("{state} done")) {
            let err = String::from_utf8_lossy(&out.stderr);
            failed.push(format!("{state}: {said}{err}"));
        }
        let _ = std::fs::remove_dir_all(&d);
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
