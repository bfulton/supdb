//! The memory a store under a cipher holds of its files' plaintext, read
//! from the kernel beside what its cache says it holds
//! (`StoreCipher::cache_bytes`), in a binary of its own: the kernel counts
//! the whole process (`RssShmem`), another test's store with it.
//!
//! Linux only, as the store under a cipher is: elsewhere the binary holds
//! no test.

#![cfg(feature = "cipher")]
#![cfg(target_os = "linux")]

use supdb::{Db, Encryption, Options, StoreCipher, ZPages};

mod common;
use common::{vf, Gcm};

/// The process's memory in memory files, bytes: the kernel's count.
fn shmem() -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let l = s.lines().find(|l| l.starts_with("RssShmem:")).unwrap();
    l.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap() << 10
}

fn k(i: u64) -> Vec<u8> {
    format!("k-{i:010}").into_bytes()
}

/// Reads far apart leave the cache with single chunks of its files, each on
/// two pages, and the cache holds in memory what it says it holds: the pages,
/// not the bytes read.
#[test]
fn a_cache_of_chunks_far_apart_holds_the_memory_it_says() {
    const CACHE: u64 = 16 << 20;
    const N: u64 = 800_000;
    let dir = common::scratch("cipher-pages");
    let cipher = StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new)
        .key_id(7)
        .cache_bytes(CACHE);
    let opts = Options {
        encryption: Encryption::Cipher(cipher),
        one_file: common::one_file_switch(),
        // The forms the reads would ask for are files too, held whole until
        // they are written: without them a settled store writes none.
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let v = [b'v'; 200];
    for i in 0..N {
        db.put(&k(i), &v);
        if i % 1_000 == 999 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    db.settle().unwrap();
    let mut at = 1u64;
    let mut read = |db: &mut Db| {
        for _ in 0..1_000 {
            at = at.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let mut seen = 0;
            db.read_all(&k((at >> 33) % N), vf(&mut |got| seen += got.len()))
                .unwrap();
            assert_eq!(seen, 200);
        }
    };
    let counts = |db: &Db| db.cipher_counts().unwrap().cache;
    // Reads until twice what the cache may hold was decrypted for them, bounded
    // in reads and not by the clock.
    let was = counts(&db);
    let mut thousands = 0;
    while (counts(&db).fills - was.fills) * 4_096 < 2 * CACHE {
        assert!(thousands < 100, "{was:?}, and then {:?}", counts(&db));
        read(&mut db);
        thousands += 1;
    }
    // Nothing reads from here, and the evictor comes to rest under its budget.
    // The counts are read on both sides of the kernel's, so that nothing moved
    // between.
    let mut seen = None;
    let quiet = || {
        let before = counts(&db);
        let held = shmem();
        if before == counts(&db) && before.held <= before.budget {
            seen = Some((before, held));
        }
        seen.is_some()
    };
    common::wait_for_with(quiet, || {
        format!(
            "the cache under its budget, {:?} after {was:?}",
            counts(&db)
        )
    });
    let (cache, held) = seen.unwrap();
    assert_eq!(cache.adopted_bytes, was.adopted_bytes, "premise: {cache:?}");
    assert!(cache.held > CACHE / 2, "premise: in use: {cache:?}");
    let off = held.abs_diff(cache.held);
    assert!(
        off <= CACHE / 16,
        "the kernel counts {held} bytes in memory files, the cache {}: {cache:?}",
        cache.held
    );
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}
