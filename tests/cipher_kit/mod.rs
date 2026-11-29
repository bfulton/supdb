//! What the store-under-a-cipher tests share (`tests/cipher.rs`,
//! `tests/cipher_alone.rs`): the cipher, the options, the scratch
//! directories, the store's files by name, and the fill and its reading
//! back. Every item is used by both binaries, so that neither leaves one
//! dead.

use std::path::{Path, PathBuf};
use supdb::{Db, Options, StoreCipher};

pub fn cipher(n: u8) -> StoreCipher {
    StoreCipher::new(crate::common::Gcm::new(&[n; 32]), crate::common::Gcm::new)
        .key_id(u64::from(n))
}

/// The engine's options as the tests' switches have them: the store's
/// envelopes files of its data file under `SUPDB_TEST_ONEFILE=1`
/// (`Options::one_file`), and files of the directory otherwise.
pub fn base() -> Options {
    Options {
        one_file: crate::common::one_file_switch(),
        ..Options::default()
    }
}

/// Seals and partitions of a quarter megabyte, so that a test's few
/// megabytes leave a log, pieces, several merged partitions -- whose names
/// carry their fences -- and their indexes behind.
pub fn small() -> Options {
    Options {
        seal_bytes: 256 << 10,
        partition_bytes: Some(256 << 10),
        l0_trigger: 2,
        ..base()
    }
}

pub fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("supdb-next-cipher-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// The names of the store's files wherever it keeps them: the directory's
/// own and, for a store kept in one file that is open there, the
/// envelopes its data file holds (`crate::common::store_names`). A closed store
/// kept in one file has the directory's alone, its envelopes' names being
/// in its sealed manifest, so a test that reads them reads them while the
/// store is open.
pub fn names(dir: &Path) -> Vec<String> {
    crate::common::store_names(dir)
}

/// The length of the store's file `name`, wherever it lies.
pub fn len_of(dir: &Path, name: &str) -> u64 {
    crate::common::store_len(dir.join(name))
}

pub const MARK: &str = "IN-THE-CLEAR";

/// What every key begins with: short, so that the keys differ inside the
/// sixteen bytes a partition's fence is cut to and a plain store's
/// partitions are named by them.
pub const KEY_MARK: &str = "k-CLR-";

pub fn k(i: u32) -> Vec<u8> {
    format!("{KEY_MARK}{i:08}").into_bytes()
}

pub fn v(i: u32, round: u32) -> Vec<u8> {
    format!(
        "value {i} of round {round}, {MARK}, {}",
        "x".repeat((i % 50) as usize)
    )
    .into_bytes()
}

/// A few megabytes through every way the store writes: keys in order, the
/// same keys again out of order, and enough of both for seals and the
/// merges behind them.
pub fn fill(db: &mut Db, n: u32) {
    for i in 0..n {
        db.append(&k(i), &v(i, 0));
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    for i in (0..n).rev().step_by(3) {
        db.put(&k(i), &v(i, 1));
        if i % 500 < 3 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
}

/// What `fill` left, read back: every key's value, and a scan of them all.
pub fn holds(db: &Db, n: u32) {
    for i in (0..n).step_by(7) {
        let mut got: Vec<Vec<u8>> = Vec::new();
        db.read_all(&k(i), crate::common::vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        let round = u32::from((n - 1 - i).is_multiple_of(3));
        assert_eq!(got, [v(i, round)], "key {i}");
    }
    let mut seen = 0u32;
    db.scan(b"", usize::MAX, crate::common::kv(&mut |_k, _v| seen += 1))
        .unwrap();
    assert_eq!(seen, n);
}

/// The plaintext a directory's files hold under their envelopes: what a
/// store there would have to hold to hold itself whole.
pub fn stored_bytes(dir: &Path) -> u64 {
    names(dir)
        .iter()
        .filter(|n| n.starts_with("x-"))
        .map(|n| len_of(dir, n))
        .sum()
}
