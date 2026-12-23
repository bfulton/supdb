//! A load of the RocksDB that does not sync its commits reaches the device
//! once: its `sync` flushes the memtables and syncs no log of the records
//! they hold, and no retired log is kept for the kernel to write. In a
//! binary of its own, with one test, since it reads the process's bytes.
#![cfg(all(target_os = "linux", feature = "rocksdb"))]

use supdb_bench::engines::{open_sized, Sizing};

/// The bytes this process handed the device, less those of pages dropped
/// before they were written.
fn handed() -> i64 {
    let io = std::fs::read_to_string("/proc/self/io").unwrap();
    let of = |name: &str| -> i64 {
        let line = io.lines().find_map(|l| l.strip_prefix(name)).unwrap();
        line.trim().parse().unwrap()
    };
    of("write_bytes:") - of("cancelled_write_bytes:")
}

#[test]
fn a_buffered_rocksdb_load_reaches_the_device_once() {
    const KEYS: u64 = 300_000;
    let root = std::env::temp_dir().join(format!("supdb-next-rocksbytes-{}", std::process::id()));
    let a_byte = |arm: &str| {
        let _ = std::fs::remove_dir_all(&root);
        let sizing = Sizing {
            keys: KEYS,
            value: 100,
            batch: 1_000,
            ..Sizing::map(1)
        };
        let mut e = open_sized(arm, &root, &sizing).unwrap();
        let before = handed();
        for b in 0..KEYS / 1_000 {
            let keys: Vec<String> = (0..1_000)
                .map(|i| format!("{:016}", b * 1_000 + i))
                .collect();
            let items: Vec<(&[u8], &[u8])> = keys
                .iter()
                .map(|k| (k.as_bytes(), &[7u8; 100][..]))
                .collect();
            e.write_batch(&items).unwrap();
        }
        e.sync().unwrap();
        assert_eq!(e.memtable_entries(), Some(0));
        let wrote = handed() - before;
        drop(e);
        // The logs a store's drop deletes, never written, among them.
        let kept = handed() - before;
        println!("{arm}: {wrote} at the sync, {kept} with the store closed");
        kept.min(wrote) as f64 / (KEYS * 116) as f64
    };
    let once = a_byte("rocksdb-tuned-nosync");
    assert!((0.9..1.3).contains(&once), "{once} bytes a byte");
    // The instrument tells a log that is written from one that is not.
    let logged = a_byte("rocksdb-tuned");
    assert!(logged > 1.9, "{logged} bytes a byte with the log synced");
    let _ = std::fs::remove_dir_all(&root);
}
