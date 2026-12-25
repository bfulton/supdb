//! A crashed store holds no descriptor of the process's, and no thread's
//! stack.
//!
//! `Db::crash` stands for a process's death, and a dead process holds no
//! descriptor: no log file, no lock file left open, no description of the
//! directory for a write-back error to be recorded against. Nor a stack: a
//! test that crashes a store at every step of a history makes thousands, and
//! ran its process out of mappings. The counts are the process's
//! (`/proc/self/fd`, `/proc/self/maps`), so the binary is this test's own.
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

/// The stacks the process holds, by the page nothing may touch that the C
/// library maps below each.
#[cfg(not(supdb_emulated))]
fn stacks() -> usize {
    let guard = |l: &str| {
        let mut words = l.split(' ');
        let (range, may) = (words.next().unwrap(), words.next().unwrap());
        let (from, to) = range.split_once('-').unwrap();
        let at = |s| usize::from_str_radix(s, 16).unwrap();
        may == "---p" && at(to) - at(from) == 4 << 10
    };
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    maps.lines().filter(|l| guard(l)).count()
}

/// The C library keeps up to forty megabytes of ended threads' stacks, twenty
/// of a store's, and each of these stores had two, of which one alone kept is
/// forty too many. One that keeps no such page
/// of its own below a stack leaves nothing to count.
#[cfg(not(supdb_emulated))]
fn crashed_stores_hold_no_stack() {
    let before = stacks();
    let (end, ended) = std::sync::mpsc::channel::<()>();
    let own = std::thread::spawn(move || ended.recv().is_err());
    let counted = stacks() > before;
    drop(end);
    assert!(own.join().unwrap());
    if !counted {
        return;
    }
    let before = stacks();
    let d = common::scratch_name("crashfds-stacks");
    for _ in 0..40 {
        let _ = std::fs::remove_dir_all(&d);
        let mut db = Db::create(&d, common::options()).unwrap();
        db.append(b"key", b"value");
        db.commit().unwrap();
        db.crash();
    }
    let _ = std::fs::remove_dir_all(&d);
    let left = stacks().saturating_sub(before);
    assert!(left <= 20, "forty crashed stores left {left} stacks");
}

#[test]
fn a_crashed_store_holds_no_descriptor() {
    #[cfg(not(supdb_emulated))]
    crashed_stores_hold_no_stack();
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
            // The last commit stands past the last seal: under a cipher it
            // begins a run, whose memory file is there to be held whether or
            // not the seal has landed.
            for c in 0..9u32 {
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
}
