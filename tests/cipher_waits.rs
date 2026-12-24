//! Every wait of a store under a cipher holds nothing of its cache of
//! plaintext: the evictor gives nothing back past a pin or a hold that
//! stands, so a thread of the store's that waited with one kept the whole
//! cache for as long as it waited.
//!
//! A checked build asks at each wait whether the thread holds anything, and
//! panics where it does (`supdb::db::pager`, `holds_nothing`). What is held
//! here is that the asking is done: a store is taken through every kind of
//! wait it has, with its segment work on a thread and driven by the writer,
//! and the kinds asked of are read back.
//!
//! A binary of its own: the kinds are counted over the process. Linux only,
//! as the store under a cipher is.

#![cfg(feature = "cipher")]
#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};
use supdb::{Db, Encryption, Options, Reader, StoreCipher, SyncPolicy, ZPages};

mod common;
use common::{kv, vf, Gcm};

fn opts(background: bool, one_file: bool) -> Options {
    Options {
        encryption: Encryption::Cipher(
            StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new).cache_bytes(1 << 20),
        ),
        seal_bytes: 256 << 10,
        partition_bytes: Some(256 << 10),
        l0_trigger: 2,
        sync: SyncPolicy::Always,
        publish_in_background: background,
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        one_file: one_file || common::one_file_switch(),
        ..Options::default()
    }
}

fn k(i: u64) -> Vec<u8> {
    format!("k{:012}", i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 24).into_bytes()
}

/// `n` keys put from `from`, shuffled, committed every five hundred, with a
/// scan and a read between two commits.
fn load(db: &mut Db, from: u64, n: u64) {
    for i in from..from + n {
        db.put(&k(i), &[i as u8; 100]);
        if i % 500 == 499 {
            db.commit().unwrap();
            db.scan(&k(i), 50, kv(&mut |_, _| ())).unwrap();
            db.read_all(&k(i / 2), vf(&mut |_| ())).unwrap();
        }
    }
    db.commit().unwrap();
}

/// `f` on this thread, and `lift` on another once `f` has had time to come
/// to the wait a hold keeps it at.
fn beside(from: Reader, lift: impl FnOnce(&Reader) + Send, f: impl FnOnce()) {
    std::thread::scope(|s| {
        s.spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            lift(&from);
        });
        f();
    });
}

#[test]
fn every_wait_of_a_store_under_a_cipher_holds_nothing_of_its_cache() {
    for (background, one_file) in [(true, false), (false, false), (true, true)] {
        let dir = common::scratch_name(&format!("waits-{background}-{one_file}"));
        let mut db = Db::create(&dir, opts(background, one_file)).unwrap();
        load(&mut db, 0, 40_000);
        let reader = db.reader().unwrap();
        // A seal in flight as the writer flushes.
        db.hold_seal_durable(true);
        let lifter = db.reader().unwrap();
        beside(
            lifter,
            |r| r.hold_seal_durable_from_handle(false),
            || {
                load(&mut db, 40_000, 100);
                db.flush().unwrap();
            },
        );
        // More tables than the frozen list holds, behind one landing.
        db.hold_seal_landing_until(Instant::now() + Duration::from_millis(50));
        for i in 0..6 {
            load(&mut db, 40_100 + i * 100, 100);
            db.seal().unwrap();
        }
        // Merges in flight as the store settles.
        db.hold_merge_landing(true);
        let lifter = db.reader().unwrap();
        beside(
            lifter,
            |r| r.hold_merges_from_handle(false, false),
            || {
                load(&mut db, 40_700, 12_300);
                db.settle().unwrap();
            },
        );
        for i in 0..5_000u64 {
            db.append(format!("z{i:08}").as_bytes(), &[1; 100]);
            if i % 500 == 499 {
                db.commit().unwrap();
            }
        }
        db.flush().unwrap();
        db.settle().unwrap();
        let mut n = 0;
        reader
            .scan(b"", usize::MAX, kv(&mut |_, _| n += 1))
            .unwrap();
        assert_eq!(n, 53_000 + 5_000);
        drop(reader);
        db.close().unwrap();
        let mut db = Db::open(&dir, opts(background, one_file)).unwrap();
        load(&mut db, 0, 3_000);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    // Rotations with no spare left to take, whose logs are laid out in zeroes
    // whole: more of them than the logs a landing has retired.
    let dir = common::scratch_name("waits-prefill");
    let laid = Options {
        wal_ahead_bytes: 0,
        recycle_wal: true,
        ..opts(true, false)
    };
    let mut db = Db::create(&dir, laid).unwrap();
    db.hold_seal_landing_until(Instant::now() + Duration::from_millis(200));
    load(&mut db, 0, 10_000);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let asked = Db::waits_asked();
    for what in [
        "frees a file",
        "joins a build of a form",
        "joins a form's build",
        "joins a merge",
        "joins a seal",
        "joins the segment work",
        "joins the upkeep",
        "keeps a spare log",
        "syncs a directory",
        "syncs a file",
        "waits for a landing",
        "waits for a seal's phase",
        "waits for another's envelope",
        "waits for the segment work's answer",
        "waits for the upkeep in flight",
    ] {
        assert!(asked.contains(&what), "no store {what}: {asked:?}");
    }
}
