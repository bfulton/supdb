//! FASTER's index and log are advised onto pages of 2 MiB, and the arm that
//! prices that is not. In a binary of its own, with one test, since it reads
//! the process's mappings.
#![cfg(faster)]

use supdb_bench::engines::{open_sized, Sizing};

/// The bytes of this process's mappings advised for huge pages (`hg`),
/// which the advice sets whatever the kernel's policy then does with it.
fn advised() -> i64 {
    let maps = std::fs::read_to_string("/proc/self/smaps").unwrap();
    let (mut size, mut sum) = (0i64, 0i64);
    for line in maps.lines() {
        let mut words = line.split_whitespace();
        match words.next() {
            Some("Size:") => size = words.next().unwrap().parse().unwrap(),
            Some("VmFlags:") if words.any(|w| w == "hg") => sum += size * 1024,
            _ => {}
        }
    }
    sum
}

#[test]
fn fasters_index_and_log_are_advised_onto_huge_pages() {
    const KEYS: u64 = 600_000;
    let root = std::env::temp_dir().join(format!("supdb-next-fasterpages-{}", std::process::id()));
    let took = ["faster", "faster-smallpages"].map(|arm| {
        let _ = std::fs::remove_dir_all(&root);
        let sizing = Sizing {
            keys: KEYS,
            log_whole: true,
            ..Sizing::map(1)
        };
        let before = advised();
        let mut e = open_sized(arm, &root, &sizing).unwrap();
        assert_eq!(e.name(), arm);
        let took = advised() - before;
        e.write_batch(&[(b"0000000000000007", &[7; 100])]).unwrap();
        assert_eq!(e.get(b"0000000000000007").unwrap(), 100);
        // The allocator's one word is of the stores that stand: another is
        // opened beside this one on its pages and refused on the other.
        let beside = root.join("beside");
        for (other, stands) in [
            ("faster", arm == "faster"),
            ("faster-smallpages", arm != "faster"),
        ] {
            let opened = open_sized(other, &beside, &sizing);
            assert_eq!(opened.is_ok(), stands, "{other} beside {arm}");
            if let Err(e) = opened {
                assert!(e.contains("pages of the other size"), "{e}");
            }
        }
        drop(e);
        took
    });
    // The log is four times the records, and the index half a bucket of 64
    // bytes a key.
    let (log, index) = (4 * KEYS as i64 * 116, KEYS as i64 * 64 / 2);
    assert!(took[0] >= log + index, "{took:?}");
    assert_eq!(took[1], 0, "{took:?}");
    let _ = std::fs::remove_dir_all(&root);
}
