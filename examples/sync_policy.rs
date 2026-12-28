//! What a small commit and its sync cost by who asks for the sync: the
//! store at every commit (`SyncPolicy::Always`), the store at every fourth
//! (`SyncPolicy::EveryN`), or the caller after each, of a store that holds
//! its log (`SyncPolicy::Explicit`) and of one that writes it and is never
//! at its own count (`EveryN(u32::MAX)`).
//!
//! ```sh
//! cargo run --release --example sync_policy -- [COMMITS] [ROUNDS] [VALUE_BYTES] [DIR]
//! ```
//!
//! Each round makes a store of 200,000 keys for each arm, then puts one
//! value a commit at keys drawn uniformly from them. The arms take turns to
//! be first, and the median round of each is printed in microseconds a
//! commit, its sync included.

use std::path::{Path, PathBuf};
use std::time::Instant;
use supdb::{Db, Options, SyncPolicy};

const KEYS: u64 = 200_000;
/// A name, the store's policy, and whether the caller syncs after each commit.
const ARMS: [(&str, SyncPolicy, bool); 4] = [
    ("always", SyncPolicy::Always, false),
    ("every fourth", SyncPolicy::EveryN(4), false),
    ("explicit, synced", SyncPolicy::Explicit, true),
    ("never, synced", SyncPolicy::EveryN(u32::MAX), true),
];

fn round(dir: &Path, sync: SyncPolicy, by_caller: bool, commits: u64, value: &[u8]) -> f64 {
    let _ = std::fs::remove_dir_all(dir);
    let options = Options {
        sync,
        ..Options::default()
    };
    let mut db = Db::create(dir, options).unwrap();
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut key = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % KEYS).to_be_bytes()
    };
    for i in 1..=KEYS {
        db.put(&key(), value);
        if i % 1000 == 0 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    let t = Instant::now();
    for _ in 0..commits {
        db.put(&key(), value);
        db.commit().unwrap();
        if by_caller {
            db.sync().unwrap();
        }
    }
    let took = t.elapsed().as_secs_f64() * 1e6 / commits as f64;
    db.close().unwrap();
    took
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |i: usize, or: u64| args.get(i).map_or(or, |a| a.parse().expect("a number"));
    let (commits, rounds) = (number(0, 10_000), number(1, 5) as usize);
    let value = vec![0x5au8; number(2, 256) as usize];
    let root = args
        .get(3)
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(format!("supdb-sync-policy-{}", std::process::id()));
    let mut took = vec![Vec::new(); ARMS.len()];
    for r in 0..rounds {
        for i in 0..ARMS.len() {
            let arm = (i + r) % ARMS.len();
            let (_, sync, by_caller) = ARMS[arm];
            took[arm].push(round(&root, sync, by_caller, commits, &value));
        }
    }
    let _ = std::fs::remove_dir_all(&root);
    for ((name, ..), mut took) in ARMS.into_iter().zip(took) {
        took.sort_by(f64::total_cmp);
        println!(
            "{name:18} {:6.1} us a commit ({:.1} to {:.1})",
            took[rounds / 2],
            took[0],
            took[rounds - 1]
        );
    }
}
