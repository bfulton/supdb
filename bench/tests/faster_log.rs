//! A FASTER store told to stand whole holds its log from its open, and one
//! not told takes the log's pages as its tail moves. In a binary of its own,
//! with one test, since it reads the process's anonymous memory.
#![cfg(faster)]

use supdb_bench::engines::{open_sized, Sizing};

/// This process's anonymous resident bytes.
fn anon() -> i64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("RssAnon:")).unwrap();
    let kb: i64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kb * 1024
}

/// Over the same writes the second grows by more than a page of 32 MiB
/// beyond what the first does, whatever the machine's pages are.
#[test]
fn a_faster_log_told_to_stand_whole_takes_no_page_after_its_open() {
    const KEYS: u64 = 600_000;
    // The records alone are past the two pages of an open.
    const { assert!(KEYS * 116 > 2 * (32 << 20)) };
    let root = std::env::temp_dir().join(format!("supdb-next-fasterlog-{}", std::process::id()));
    let grew = [true, false].map(|log_whole| {
        let _ = std::fs::remove_dir_all(&root);
        let sizing = Sizing {
            keys: KEYS,
            log_whole,
            ..Sizing::map(1)
        };
        let mut e = open_sized("faster", &root, &sizing).unwrap();
        let before = anon();
        for i in 0..KEYS {
            let key = format!("{i:016}");
            e.write_batch(&[(key.as_bytes(), &[1; 100])]).unwrap();
        }
        let took = anon() - before;
        drop(e);
        took
    });
    assert!(grew[1] > grew[0] + (32 << 20), "{grew:?}");
    println!("grew {grew:?}");
    let _ = std::fs::remove_dir_all(&root);
}
