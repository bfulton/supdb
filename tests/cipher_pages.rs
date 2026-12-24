//! The memory a store under a cipher holds of its files' plaintext, read
//! from the kernel beside what its cache says it holds
//! (`StoreCipher::cache_bytes`), in a binary of its own: the kernel counts
//! the whole process (`RssShmem`), another test's store with it.
//!
//! Linux only, as the store under a cipher is: elsewhere the binary holds
//! no test.

#![cfg(feature = "cipher")]
#![cfg(target_os = "linux")]

use supdb::{Db, Encryption, Options, StoreCipher};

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
    // The store's own work left over is made here: the forms a read asks for
    // are files too, held whole until they are written.
    let mut at = 1u64;
    let mut read = |db: &mut Db| {
        for _ in 0..1_000 {
            at = at.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let mut seen = 0;
            db.read_all(&k((at >> 33) % N), vf(&mut |got| seen += got.len()))
                .unwrap();
            assert_eq!(seen, 200);
        }
        db.cipher_counts().unwrap().cache
    };
    // Reads until what the cache holds was brought in by them: twice what it
    // may hold decrypted with no file written meanwhile, the evictor at rest
    // under its budget and the cache in use. The counts are read on both
    // sides of the kernel's, so that nothing moved between.
    let mut was = read(&mut db);
    let mut seen = None;
    common::wait_for("a cache filled by reads alone", || {
        let now = read(&mut db);
        if now.adopted_bytes != was.adopted_bytes {
            was = now;
        }
        if (now.fills - was.fills) * 4_096 < 2 * CACHE {
            return false;
        }
        let before = db.cipher_counts().unwrap().cache;
        let held = shmem();
        let quiet = before == db.cipher_counts().unwrap().cache;
        if quiet && before.held <= before.budget && before.held > CACHE / 2 {
            seen = Some((before, held));
        }
        seen.is_some()
    });
    let (cache, held) = seen.unwrap();
    let off = held.abs_diff(cache.held);
    assert!(
        off <= CACHE / 16,
        "the kernel counts {held} bytes in memory files, the cache {}: {cache:?}",
        cache.held
    );
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}
