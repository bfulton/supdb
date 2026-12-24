//! A crashed store holds no descriptor of the process's, and no stack of a
//! thread that has ended.
//!
//! `Db::crash` stands for a process's death, and a dead process holds no
//! descriptor: no log file, no lock file left open, no description of the
//! directory for a write-back error to be recorded against. The count is
//! the process's (`/proc/self/fd`), so the binary is this test's own. The
//! stacks are for the tests' sake: a binary that crashes a store at every cut
//! of a history has a bound on its mappings.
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

/// The guard pages the process has mapped, one below each thread's stack.
fn guards() -> usize {
    std::fs::read_to_string("/proc/self/maps")
        .unwrap()
        .lines()
        .filter(|l| l.contains(" ---p "))
        .count()
}

#[test]
fn a_crashed_store_holds_no_descriptor_and_no_ended_threads_stack() {
    let base = || Options {
        seal_bytes: 4 << 10,
        partition_bytes: Some(8 << 10),
        ..common::options()
    };
    #[cfg(feature = "cipher")]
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
    ]
    .into_iter()
    .chain({
        // The forms under a cipher, where the library has one.
        #[cfg(feature = "cipher")]
        let under = vec![
            ("cipher", cipher(common::files(base()))),
            (
                "cipher-one",
                cipher(Options {
                    one_file: true,
                    ..base()
                }),
            ),
        ];
        #[cfg(not(feature = "cipher"))]
        let under: Vec<(&str, Options)> = Vec::new();
        under
    }) {
        let d = common::scratch_name(&format!("crashfds-{name}"));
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
            // Under a cipher the store's files are memory files, a live
            // run's among them, which a writer's mapping holds as well as
            // its name (`vault::Mapped`).
            assert!(
                !name.starts_with("cipher") || open.iter().any(|p| p.starts_with("/memfd:supdb")),
                "{name}: premise: a store under a cipher holds memory files: {open:?}"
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
                assert!(
                    left.is_empty(),
                    "{name}: a crashed store left {} descriptors open: {left:?}",
                    left.len()
                );
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }
    const KILLS: usize = 40;
    let d = common::scratch_name("crashfds-stacks");
    let _ = std::fs::remove_dir_all(&d);
    let mut db = Db::create(&d, base()).unwrap();
    // The C library keeps some for the threads to come, and comes to a number
    // of them over the first crashes: a stack a crash left behind is one more
    // for each crash after those too.
    let mut before = 0;
    for i in 0..2 * KILLS {
        if i == KILLS {
            before = guards();
        }
        db.append(format!("k{i:05}").as_bytes(), b"a value");
        db.commit().unwrap();
        db.crash();
        db = Db::open(&d, base()).unwrap();
    }
    let more = guards().saturating_sub(before);
    assert!(more < KILLS / 2, "{more} stacks more past {KILLS} crashes");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
