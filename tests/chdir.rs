//! A store opened by a relative path, in a process that changes its working
//! directory after. The working directory is the process's, so the binary
//! holds one test.

use std::path::Path;
use supdb::{Db, ErrorKind, Options};

mod common;

const OURS: u32 = 6000;
const THEIRS: u32 = 1000;

fn key(of: &str, i: u32) -> Vec<u8> {
    format!("{of}-{:06}", i * 7919 % 1_000_003).into_bytes()
}

fn fill(db: &mut Db, of: &str, from: u32, to: u32) {
    for i in from..to {
        db.put(&key(of, i), &[b'v'; 100]);
        if i % 200 == 199 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
}

/// How many keys of `of` the store at `dir` holds, and how many in all.
fn holds(dir: &Path, opts: Options, of: &str, n: u32) -> (usize, usize) {
    let db = Db::open(dir, opts).unwrap();
    let ours = (0..n).filter(|i| db.count(&key(of, *i)).unwrap() == 1);
    (
        ours.count(),
        db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap(),
    )
}

/// Every commit of a store made or opened by a relative path is in the
/// directory the path named at the call, past seals, merges, a rotation and
/// a close under another working directory; and a store of the same
/// relative name there is as it was.
#[test]
fn a_store_opened_by_a_relative_path_stays_in_its_directory() {
    let small = || Options {
        seal_bytes: 64 << 10,
        partition_bytes: Some(64 << 10),
        l0_trigger: 2,
        ..common::options()
    };
    #[allow(unused_mut)]
    let mut shapes = vec![
        ("files", common::files(small())),
        (
            "one",
            Options {
                one_file: true,
                ..small()
            },
        ),
    ];
    #[cfg(all(feature = "cipher", target_os = "linux"))]
    shapes.push((
        "cipher",
        Options {
            encryption: supdb::Encryption::Cipher(supdb::StoreCipher::new(
                common::Gcm::new(&[0x5a; 32]),
                common::Gcm::new,
            )),
            ..common::files(small())
        },
    ));
    let home = std::env::current_dir().unwrap();
    for (shape, opts) in shapes {
        for reopened in [false, true] {
            let root = common::scratch(&format!("chdir-{shape}-{reopened}"));
            let (here, there) = (root.join("here"), root.join("there"));
            std::fs::create_dir_all(&here).unwrap();
            std::fs::create_dir_all(&there).unwrap();
            let mut db = Db::create(&there.join("store"), opts.clone()).unwrap();
            fill(&mut db, "theirs", 0, THEIRS);
            db.close().unwrap();
            std::env::set_current_dir(&here).unwrap();
            let mut db = Db::create(Path::new("store"), opts.clone()).unwrap();
            if reopened {
                db.close().unwrap();
                db = Db::open(Path::new("store"), opts.clone()).unwrap();
            }
            fill(&mut db, "ours", 0, 500);
            std::env::set_current_dir(&there).unwrap();
            fill(&mut db, "ours", 500, OURS);
            if shape == "files" {
                // And in the middle of a checkpoint, at the slot of the
                // flush it begins with, by another thread's change.
                // Nothing is in flight to write one before the call.
                db.settle().unwrap();
                let to = here.clone();
                db.watch_slot_writes(Some(std::sync::Arc::new(move |_| {
                    std::env::set_current_dir(&to).unwrap();
                })));
                db.put(&key("ours", OURS), b"v");
                db.commit().unwrap();
                db.checkpoint(Path::new("copy")).unwrap();
                db.watch_slot_writes(None);
                let now = std::env::current_dir().unwrap();
                assert_eq!(now, here.canonicalize().unwrap(), "premise: it moved");
            }
            db.close().unwrap();
            let ours = OURS + u32::from(shape == "files");
            let what = format!("{shape}, reopened {reopened}");
            assert_eq!(
                holds(&here.join("store"), opts.clone(), "ours", ours),
                (ours as usize, ours as usize),
                "{what}: ours"
            );
            assert_eq!(
                holds(&there.join("store"), opts.clone(), "theirs", THEIRS),
                (THEIRS as usize, THEIRS as usize),
                "{what}: theirs"
            );
            if shape == "files" {
                assert_eq!(
                    holds(&there.join("copy"), opts.clone(), "ours", ours).1,
                    ours as usize,
                    "{what}: the checkpoint"
                );
            }
            std::env::set_current_dir(&home).unwrap();
            let _ = std::fs::remove_dir_all(&root);
        }
    }
    for r in [
        Db::create(Path::new(""), Options::default()),
        Db::open(Path::new(""), Options::default()),
    ] {
        assert_eq!(r.err().unwrap().kind(), ErrorKind::Refused);
    }
}
