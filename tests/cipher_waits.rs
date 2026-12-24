//! Every wait of a store under a cipher holds nothing of its cache of
//! plaintext: the evictor gives nothing back past a pin or a hold that
//! stands, so a thread of the store's that waited with one kept the whole
//! cache for as long as it waited.
//!
//! A checked build asks at each wait whether the thread holds anything, and
//! panics where it does (`supdb::db::pager`, `holds_nothing`). What is held
//! here is that the asking is done: a store is taken through the kinds of
//! wait it has, with its segment work on a thread and driven by the writer,
//! and the kinds asked of are held to the ones the source asks of. A kind
//! another test comes to is listed with that test, and one none comes to is
//! listed as such.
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
    // A slot that names a seal's segments before their sync, whose envelopes
    // and whose own syncs the landing waits for.
    let dir = common::scratch_name("waits-pending");
    let pending = Options {
        manifest_pending: true,
        // A store of files: the pending shape, which one_file refuses.
        ..common::files(opts(true, false))
    };
    let mut db = Db::create(&dir, pending).unwrap();
    load(&mut db, 0, 10_000);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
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
    let kinds = kinds();
    assert!(kinds.len() > 30, "premise: the source read: {kinds:?}");
    let named =
        |k: &&String| ELSEWHERE.iter().any(|e| e.0 == *k) || UNREACHED.contains(&k.as_str());
    let (left, held): (Vec<_>, Vec<_>) = kinds.iter().partition(named);
    let lists = ELSEWHERE.len() + UNREACHED.len();
    assert_eq!(
        left.len(),
        lists,
        "a kind the source has not, or one listed twice: {left:?}"
    );
    let tests = [
        include_str!("cipher.rs"),
        include_str!("zpages.rs"),
        include_str!("durable.rs"),
        include_str!("power.rs"),
        include_str!("../src/db/tests/cipher_looks.rs"),
        include_str!("../src/db/tests/race_held.rs"),
    ];
    for (kind, test) in ELSEWHERE {
        let made = format!("fn {test}(");
        assert!(
            tests.iter().any(|t| t.contains(&made)),
            "{kind}: no test {test}"
        );
    }
    let missing: Vec<_> = held
        .iter()
        .filter(|k| !asked.contains(&k.as_str()))
        .collect();
    assert!(missing.is_empty(), "no store {missing:?}: {asked:?}");
}

/// The kinds the stores here do not come to, or not at every run, each with a
/// test that does in a store under a cipher.
const ELSEWHERE: &[(&str, &str)] = &[
    (
        "holds a commit for the upkeep's pass",
        "commits_beside_a_crowded_cache_rest_a_share_of_their_time",
    ),
    (
        "joins a builder",
        "a_join_of_the_builder_holds_nothing_of_the_cache",
    ),
    (
        "joins a merge at the close",
        "a_slot_torn_inside_a_drain_beside_a_merge_reopens_to_every_acknowledged_write",
    ),
    (
        "joins a merge's build",
        "a_settle_leaves_the_cache_to_the_builds_it_waits_for",
    ),
    (
        "joins a sample",
        "a_merge_reading_its_inputs_beside_the_cache_fills_nothing_of_them",
    ),
    (
        "joins a seal at the close",
        "an_open_after_a_failed_sync_takes_only_what_the_device_holds",
    ),
    (
        "joins the trimmer",
        "a_stated_memory_budget_sizes_the_plaintext_cache",
    ),
    (
        "sleeps until it is woken",
        "commits_beside_a_crowded_cache_rest_a_share_of_their_time",
    ),
    (
        "waits for a raw form's pages",
        "a_settles_raw_rewarm_under_a_cipher_asks_for_the_envelopes_and_decrypts_nothing",
    ),
    (
        "waits for the pages it asked for",
        "a_settles_wait_for_the_form_files_holds_nothing_of_the_cache",
    ),
    (
        "waits for the work a settle asks for",
        "the_compact_form_is_built_and_read_within_a_cache_the_store_does_not_fit",
    ),
];

/// The kinds no test comes to in a store under a cipher. A failure's or a
/// refusal's, each asked where a store meets it.
const UNREACHED: &[&str] = &[
    "frees the files it owes",
    "joins a failed seal",
    "joins a rewarm",
    "syncs a filesystem",
    "syncs the data file",
    "waits for room for a table",
];

/// Every kind of wait the engine asks of, by its words where it asks.
fn kinds() -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    for f in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/db")).unwrap() {
        let f = f.unwrap().path();
        if f.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let s = std::fs::read_to_string(&f).unwrap();
        for ask in [
            "holds_nothing",
            "parked",
            "slept",
            "thread_joined",
            "door_waits",
        ] {
            for (at, _) in s.match_indices(&format!("{ask}(")) {
                let rest = s[at + ask.len() + 1..].trim_start();
                if let Some(words) = rest.strip_prefix('"') {
                    out.insert(words[..words.find('"').unwrap()].to_string());
                }
            }
        }
    }
    out
}
