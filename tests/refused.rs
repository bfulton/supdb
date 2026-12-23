//! What a store asks of its filesystem and of the kernel, and what it does
//! where a call is refused for good.
#![cfg(all(target_os = "linux", feature = "cipher", feature = "testing"))]

use std::collections::BTreeMap;
use supdb::{Db, Encryption, Options, StoreCipher, ZPages};

mod common;
mod cutfs;

use common::{scratch, Gcm};

/// Seals of a few hundred keys, so that a short load closes runs, seals,
/// merges and builds forms.
fn opts(one_file: bool, cipher: bool) -> Options {
    Options {
        one_file,
        encryption: if cipher {
            Encryption::Cipher(StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new))
        } else {
            Encryption::None
        },
        seal_bytes: 32 << 10,
        partition_bytes: Some(64 << 10),
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        ..Options::default()
    }
}

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

/// Batch `n` of a hundred keys put and committed: five in ascending order
/// past every key before them, which ordered ingest takes, then five
/// scattered over the keys there are.
fn batch(db: &mut Db, model: &mut Model, n: u32) -> Result<(), supdb::Error> {
    for i in n * 100..n * 100 + 100 {
        let k = if (n / 5).is_multiple_of(2) {
            100_000 + i
        } else {
            (i * 7919) % 90_001
        };
        let (k, v) = (
            format!("k{k:07}").into_bytes(),
            vec![b'a' + (i % 26) as u8; 100],
        );
        db.put(&k, &v);
        model.insert(k, v);
    }
    db.commit()
}

fn holds(db: &Db, model: &Model, what: &str) {
    let mut got = Model::new();
    db.scan(
        b"",
        usize::MAX,
        common::kv(&mut |k: &[u8], v: &[u8]| {
            got.insert(k.to_vec(), v.to_vec());
        }),
    )
    .unwrap_or_else(|e| panic!("{what}: a scan: {e}"));
    assert_eq!(got.len(), model.len(), "{what}: the keys a scan gives");
    assert!(got == *model, "{what}: the values a scan gives");
}

/// A store in directories its creation made: their names are durable with
/// the store, so a power cut that keeps only what syncs covered keeps it.
#[test]
fn a_directory_a_creation_makes_is_as_durable_as_its_store() {
    let root = scratch("refused-parents");
    let s = cutfs::watch(&[&root]);
    let d = root.join("above").join("store");
    let mut db = Db::create(&d, opts(false, false)).unwrap();
    let mut model = Model::new();
    batch(&mut db, &mut model, 0).unwrap();
    s.cut_now();
    db.crash();
    s.restore(cutfs::Mode::Drop);
    let db = Db::open(&d, opts(false, false)).unwrap();
    holds(&db, &model, "after the cut");
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}
