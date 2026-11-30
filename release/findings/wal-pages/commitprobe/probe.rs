//! Durable commits through the engine, by value size and records a commit:
//! each commit timed from its first put to the return of its `commit`, the
//! device's bytes read across the shape (/sys/block/DEV/stat), into a fresh
//! store in DIR. Prints median and mean microseconds a commit, bytes to
//! the device a commit, and (built with `pages`) the page headers laid.
//!     probe DIR DEV VALUE RECORDS COMMITS
use std::time::Instant;
use supdb::{Db, Options};

fn sectors(dev: &str) -> u64 {
    std::fs::read_to_string(format!("/sys/block/{dev}/stat"))
        .unwrap()
        .split_whitespace()
        .nth(6)
        .unwrap()
        .parse()
        .unwrap()
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(&a[1]);
    let dev = &a[2];
    let value: usize = a[3].parse().unwrap();
    let records: usize = a[4].parse().unwrap();
    let commits: usize = a[5].parse().unwrap();
    // "open": only open the store at DIR and say what the open answers.
    if a.get(6).is_some_and(|m| m == "open") {
        match Db::open(&dir, Options::default()) {
            Ok(db) => {
                println!("opened");
                db.close().unwrap();
            }
            Err(e) => println!("refused: {e} ({:?})", e.kind()),
        }
        return;
    }
    let leave = a.get(6).is_some_and(|m| m == "leave");
    let reopen = a.get(6).is_some_and(|m| m == "reopen");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // For the reopen, a log that never seals or rotates, synced once at
    // its end and left as a crash leaves it.
    let opts = || {
        if reopen {
            Options {
                seal_bytes: 1 << 31,
                sync: supdb::SyncPolicy::Explicit,
                ..Options::default()
            }
        } else {
            Options::default()
        }
    };
    let mut db = Db::open(&dir, opts()).unwrap();
    let mut s = 0x9e37u64;
    let v: Vec<u8> = (0..value)
        .map(|_| {
            s = s
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (s >> 56) as u8
        })
        .collect();
    let mut lat = Vec::with_capacity(commits);
    let s0 = sectors(dev);
    let mut k = 0u64;
    for _ in 0..commits {
        let t = Instant::now();
        for _ in 0..records {
            db.put(
                format!("{:016}", k.wrapping_mul(0x9E3779B97F4A7C15) >> 1).as_bytes(),
                &v,
            );
            k += 1;
        }
        db.commit().unwrap();
        lat.push(t.elapsed().as_nanos() as u64);
    }
    let bytes = (sectors(dev) - s0) * 512;
    #[cfg(feature = "pages")]
    let pages = db.wal_held().pages;
    #[cfg(not(feature = "pages"))]
    let pages = 0u64;
    if leave {
        db.crash();
        return;
    }
    if reopen {
        db.sync().unwrap();
        db.crash();
        let t = Instant::now();
        let db = Db::open(&dir, opts()).unwrap();
        println!(
            "reopen of {} records: {:.1} ms",
            records * commits,
            t.elapsed().as_secs_f64() * 1e3
        );
        db.close().unwrap();
    } else {
        db.close().unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
    let mut sorted = lat.clone();
    sorted.sort_unstable();
    let mean = lat.iter().sum::<u64>() as f64 / lat.len() as f64;
    println!("value {value} records {records} commits {commits}: median {:.1} us mean {:.1} us, {:.0} bytes to the device a commit, pages laid {pages}",
        sorted[sorted.len() / 2] as f64 / 1e3, mean / 1e3, bytes as f64 / commits as f64);
}
