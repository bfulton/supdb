//! A seal of a table whose keys fall in every one of many partitions, by a
//! process allowed fewer descriptors than it has partitions: the seal holds
//! a bounded number of its pieces' files open. A binary of its own: the
//! limit it lowers is the process's, and every other test would meet it.

#![cfg(target_os = "linux")]

use supdb::{Db, Options};

mod common;

/// The descriptors the process may hold, under the partitions the stores
/// here have.
const LIMIT: u64 = 400;

fn limit(to: Option<u64>) -> u64 {
    let mut l = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: a limit read into a value of its type.
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) }, 0);
    let was = l.rlim_cur;
    if let Some(to) = to {
        l.rlim_cur = to;
        // SAFETY: a limit of its type, below the hard one it was read with.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &l) }, 0);
    }
    was
}

/// A store of more partitions than `LIMIT`, one key in seven written over,
/// and the seal of those, a flush that merges them, and an open of the store
/// after it, under the limit.
fn sealed_across_every_partition(tag: &str, opts: impl Fn() -> Options) {
    const N: u32 = 120_000;
    let dir = common::scratch(&format!("seal-files-{tag}"));
    let opts = |l0_trigger| Options {
        partition_bytes: Some(16 << 10),
        l0_trigger,
        direct_ingest: false,
        ..opts()
    };
    let key = |i: u32| format!("key {i:08}").into_bytes();
    // Two loads over all the keys, merged into partitions, and the store
    // opened again to merge no more.
    let mut db = Db::create(&dir, opts(2)).unwrap();
    for from in [0, 1] {
        for i in (from..N).step_by(2) {
            db.append(&key(i), &[7; 100]);
        }
        db.flush().unwrap();
        db.settle().unwrap();
    }
    drop(db);
    let mut db = Db::open(&dir, opts(1000)).unwrap();
    let parts = db.levels().0 as u64;
    assert!(parts > LIMIT, "{tag}: premise: {parts} partitions");
    for i in (0..N).step_by(7) {
        db.put(&key(i), b"over");
    }
    db.commit().unwrap();
    let was = limit(Some(LIMIT));
    let sealed = db.seal().and_then(|()| db.settle());
    let pieces = db.levels().1 as u64;
    let flushed = db.flush();
    drop(db);
    let opened = Db::open(&dir, opts(1000));
    limit(Some(was));
    sealed.unwrap_or_else(|e| panic!("{tag}: the seal under the limit: {e}"));
    assert!(pieces > LIMIT, "{tag}: premise: {pieces} pieces");
    flushed.unwrap_or_else(|e| panic!("{tag}: the flush under the limit: {e}"));
    let db = opened.unwrap_or_else(|e| panic!("{tag}: the open under the limit: {e}"));
    for i in (0..N).step_by(997) {
        let mut got = Vec::new();
        db.read_all(&key(i), common::vf(&mut |v| got.push(v.to_vec())))
            .unwrap();
        let want: &[u8] = if i % 7 == 0 { b"over" } else { &[7; 100] };
        assert_eq!(got, [want], "{tag}: key {i}");
    }
    drop(db);
    // Where no bound helps, the refusal names the limit.
    limit(Some(3));
    let refused = Db::open(&dir, opts(1000));
    limit(Some(was));
    let e = refused.err().expect("an open with no descriptor");
    assert!(e.to_string().contains("ulimit -n"), "{tag}: {e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// In one test, since the limit is the process's.
#[test]
fn a_seal_across_more_partitions_than_descriptors_holds_few_files() {
    for one_file in [false, true] {
        sealed_across_every_partition(&format!("clear-{one_file}"), || Options {
            one_file,
            ..Options::default()
        });
        #[cfg(feature = "cipher")]
        sealed_across_every_partition(&format!("cipher-{one_file}"), || Options {
            one_file,
            encryption: supdb::Encryption::Cipher(
                supdb::StoreCipher::new(common::Gcm::new(&[7; 32]), common::Gcm::new).key_id(7),
            ),
            ..Options::default()
        });
    }
}
