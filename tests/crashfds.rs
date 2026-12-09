//! A crashed store holds no descriptor of the process's.
//!
//! `Db::crash` stands for a process's death, and a dead process holds no
//! descriptor: no log file, no lock file left open, no description of the
//! directory for a write-back error to be recorded against. The count is
//! the process's (`/proc/self/fd`), so the binary is this test's own.
#![cfg(target_os = "linux")]

use supdb::{Db, Options, SyncPolicy};

mod common;

/// The descriptors the process holds.
fn held() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .flatten()
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .map(|p| p.to_string_lossy().into_owned())
        // The listing's own.
        .filter(|p| !p.contains("/proc/"))
        .collect();
    v.sort();
    v
}

#[test]
fn a_crashed_store_holds_no_descriptor() {
    let base = || Options {
        seal_bytes: 4 << 10,
        partition_bytes: Some(8 << 10),
        ..common::options()
    };
    let cipher = |o: Options| Options {
        encryption: supdb::Encryption::Cipher(supdb::StoreCipher::new(
            common::Gcm::new(&[0x5a; 32]),
            common::Gcm::new,
        )),
        ..o
    };
    for (name, opts) in [
        ("clear", common::files(base())),
        (
            "held",
            common::files(Options {
                sync: SyncPolicy::Explicit,
                ..base()
            }),
        ),
        (
            "one",
            Options {
                one_file: true,
                ..base()
            },
        ),
        ("cipher", cipher(common::files(base()))),
        (
            "cipher-one",
            cipher(Options {
                one_file: true,
                ..base()
            }),
        ),
    ] {
        let d =
            std::env::temp_dir().join(format!("supdb-next-crashfds-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        // Once, for what a first store leaves the process for good: a
        // thread pool's or the cache's.
        for round in 0..3 {
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            let before = held();
            let mut db = Db::create(&d, opts.clone()).unwrap();
            for c in 0..8u32 {
                for j in 0..3 {
                    db.append(
                        format!("k{:05}", c * 3 + j).as_bytes(),
                        b"a value of the store",
                    );
                }
                db.commit().unwrap();
                if c % 4 == 3 {
                    db.seal().unwrap();
                }
            }
            let open = held();
            assert!(
                open.len() > before.len(),
                "{name}: premise: an open store holds descriptors"
            );
            db.crash();
            let after = held();
            if round > 0 {
                // What is held now and was not, one for one.
                let mut left = after.clone();
                for p in &before {
                    if let Some(i) = left.iter().position(|x| x == p) {
                        left.swap_remove(i);
                    }
                }
                // Under a cipher, the memory file of an ordered run a live
                // table still maps is held by that mapping
                // (`vault::Mapped`), for the cache to hear of its drop:
                // the one descriptor a crashed store keeps.
                let under_cipher = name.starts_with("cipher");
                left.retain(|p| !(under_cipher && p.starts_with("/memfd:supdb")));
                assert!(
                    left.is_empty(),
                    "{name}: a crashed store left {} descriptors open: {left:?}",
                    left.len()
                );
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
