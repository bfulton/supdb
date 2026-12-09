//! What a manifest slot holds and what a publish takes for a store of many
//! partitions, by the length of the prefix its keys share.
//!
//! ```sh
//! SUPDB_DRAIN_STEPS=1 cargo run --release --example fence_slot -- [KEYS] [PREFIX] [PARTITION_BYTES]
//! ```
//!
//! `KEYS` keys (400,000 by default) of `PREFIX` bytes all keys share (0 by
//! default, the suite's sixteen digits alone) and then the key's index in
//! sixteen decimal digits, each with a hundred-byte value, are loaded in
//! a shuffled order (index times a prime, modulo `KEYS`) into a store cut into partitions of `PARTITION_BYTES` (16 KiB by
//! default, so that a few thousand partitions hold a store this size), and
//! the store settled. Then ten batches of a hundred updates spread over the
//! keys are each committed and flushed, and each flush's publish is timed
//! by the drain's own steps on stderr (`SUPDB_DRAIN_STEPS`). Printed: the
//! partitions, the longest fence, the two slot files' lengths, and the
//! bytes of the slot the last publish wrote (its header's length).

use std::time::Instant;
use supdb::{Db, Options};

fn main() {
    let mut args = std::env::args().skip(1);
    let keys: u64 = args.next().map_or(400_000, |a| a.parse().expect("KEYS"));
    let prefix: usize = args.next().map_or(0, |a| a.parse().expect("PREFIX"));
    let part: usize = args
        .next()
        .map_or(16 << 10, |a| a.parse().expect("PARTITION_BYTES"));
    let dir = std::env::temp_dir().join(format!("supdb-fence-slot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opts = Options {
        partition_bytes: Some(part),
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let head: Vec<u8> = (0..prefix).map(|i| b'a' + (i % 26) as u8).collect();
    let key = |n: u64| {
        let mut k = head.clone();
        k.extend_from_slice(format!("{n:016}").as_bytes());
        k
    };
    let value = [b'v'; 100];
    let t = Instant::now();
    for chunk in (0..keys).collect::<Vec<_>>().chunks(1000) {
        for &n in chunk {
            db.append(&key(n * 1_000_003 % keys), &value);
        }
        db.commit().unwrap();
    }
    db.flush().unwrap();
    db.settle().unwrap();
    eprintln!("load+settle {:.2} s", t.elapsed().as_secs_f64());
    let parts = db.partition_ranges();
    let longest = parts
        .iter()
        .map(|p| p.hi.as_ref().map_or(0, Vec::len).max(p.lo.len()))
        .max()
        .unwrap_or(0);
    let mut step = 0u64;
    for round in 0..10u64 {
        for j in 0..100u64 {
            step = step.wrapping_add(0x9E37_79B9_7F4A_7C15);
            db.put(&key((step ^ round ^ j) % keys), &value);
        }
        db.commit().unwrap();
        let t = Instant::now();
        db.flush().unwrap();
        eprintln!("flush {round} {:.0} us", t.elapsed().as_secs_f64() * 1e6);
    }
    db.settle().unwrap();
    let slot = |n: &str| std::fs::read(dir.join(n)).unwrap_or_default();
    let (a, b) = (slot("manifest"), slot("manifest.alt"));
    // The header: magic (9), sequence (8), body length (4), CRC (4).
    let body = |s: &[u8]| -> (u64, usize) {
        if s.len() < 25 {
            return (0, 0);
        }
        let seq = u64::from_le_bytes(s[9..17].try_into().unwrap());
        (
            seq,
            25 + u32::from_le_bytes(s[17..21].try_into().unwrap()) as usize,
        )
    };
    let (sa, la) = body(&a);
    let (sb, lb) = body(&b);
    let last = if sa >= sb { la } else { lb };
    println!(
        "keys {keys} prefix {prefix} partitions {} longest_fence {longest} slot_files {} {} last_image {last} per_partition {:.0}",
        parts.len(),
        a.len(),
        b.len(),
        last as f64 / parts.len().max(1) as f64
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
