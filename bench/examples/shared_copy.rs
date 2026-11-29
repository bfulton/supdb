//! A shared table's copies, timed apart: the in-place update of a handle
//! that writes (`MemTable::lean_overwrite`, its copy `racy_copy_in`), the
//! read of the keys it updated, which the live shared table answers with a
//! copy under the record's lock (`MemTable::lean_read`, `racy_copy_out`),
//! and the handle's read-modify-write, which does both.
//!
//!   shared_copy KEYS fixed|mixed random|sorted wide|words REPS
//!
//! `fixed` is the suite's shape: sixteen-byte keys and hundred-byte values,
//! every value at one alignment and of one length, so the copies' cut
//! (`racy_cut`) takes one path every time. `mixed` gives key `i` a length of
//! 16 to 24 bytes and a value of 1 to 256 bytes, both by a hash of `i`: a
//! value's start at every alignment and every tail. A key keeps its value's
//! length across its writes, so an update overwrites where it lies.
//!
//! The order is what the operations' keys are taken in: `random`, or the
//! same keys `sorted` by the two lengths that decide the cut's branches, so
//! that a branch on them is taken the same way many times running. The
//! same reads either way, in an order the predictor can or cannot learn.
//!
//! The consumer is what a read does with the value it is handed: `wide`
//! copies it out as the suite's harness does (the C library's copy, wide
//! loads), `words` sums it by eight-byte loads. A copy the reader stored in
//! pieces narrower than the consumer's loads cannot be forwarded to them.
//!
//! The store is opened with every table shared (`Options::shared_writers`)
//! and written through a handle; one thread. One line a rep and phase:
//! `phase SHAPE ORDER CONSUMER REP NS_AN_OP`, the first operation of a
//! phase timed apart and left out.

use std::time::Instant;
use supdb::{Db, Options, SyncPolicy, Upkeep};

/// A word of `i`, mixed.
fn mix(i: u64) -> u64 {
    let mut x = i.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// The length of key `i`.
fn klen(i: u64, mixed: bool) -> usize {
    if mixed {
        16 + (mix(i) % 9) as usize
    } else {
        16
    }
}

/// Key `i` of the shape.
fn key(i: u64, mixed: bool) -> Vec<u8> {
    let mut k = format!("{i:016}").into_bytes();
    let extra = klen(i, mixed) - 16;
    k.extend((0..extra).map(|j| b'a' + j as u8));
    k
}

/// The length of key `i`'s value.
fn vlen(i: u64, mixed: bool) -> usize {
    if mixed {
        1 + (mix(i ^ 0x5555) % 256) as usize
    } else {
        100
    }
}

/// The store's options: every table shared, under the held log with no
/// frames, as the suite's shared arm.
fn options() -> Options {
    Options {
        sync: SyncPolicy::Explicit,
        held_frames: false,
        scan_block_cache: false,
        upkeep: Upkeep::Inline,
        direct_ingest: false,
        shared_writers: true,
        seal_bytes: 1 << 30,
        seal_max_pct: 0,
        ..Options::default()
    }
}

/// A put through the handle, the store sealed where the shared table is
/// full.
fn put(db: &mut Db, r: &supdb::Reader, k: &[u8], v: &[u8]) {
    while !r.put(k, v).unwrap() {
        db.seal().unwrap();
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let size: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(100_000);
    let mixed = match args.get(2).map(String::as_str) {
        Some("mixed") => true,
        Some("fixed") | None => false,
        Some(o) => panic!("the shape is fixed or mixed, not {o}"),
    };
    let sorted = match args.get(3).map(String::as_str) {
        Some("sorted") => true,
        Some("random") | None => false,
        Some(o) => panic!("the order is random or sorted, not {o}"),
    };
    let words = match args.get(4).map(String::as_str) {
        Some("words") => true,
        Some("wide") | None => false,
        Some(o) => panic!("the consumer is wide or words, not {o}"),
    };
    let reps: usize = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(3);
    let tag = format!(
        "{} {} {}",
        if mixed { "mixed" } else { "fixed" },
        if sorted { "sorted" } else { "random" },
        if words { "words" } else { "wide" }
    );
    let ops = (size as usize).min(200_000);
    let root = std::env::temp_dir().join(format!("supdb-sharedcopy-{}", std::process::id()));
    for rep in 0..reps {
        let dir = root.join(format!("r{rep}"));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = Db::create(&dir, options()).unwrap();
        let r = db.reader().unwrap();
        let fill = [0x5au8; 256];
        for i in 0..size {
            put(&mut db, &r, &key(i, mixed), &fill[..vlen(i, mixed)]);
        }
        // The operations' keys: drawn at random, then in the order asked.
        let mut s = mix(0x11 + rep as u64);
        let mut picks: Vec<u64> = (0..ops)
            .map(|_| {
                s = mix(s);
                s % size
            })
            .collect();
        if sorted {
            picks.sort_by_key(|&i| (klen(i, mixed), vlen(i, mixed)));
        }
        let keys: Vec<Vec<u8>> = picks.iter().map(|&i| key(i, mixed)).collect();
        let vals: Vec<Vec<u8>> = picks
            .iter()
            .enumerate()
            .map(|(n, &i)| vec![(n % 251) as u8 + 1; vlen(i, mixed)])
            .collect();
        let mut buf = [0u8; 256];
        let mut sink = 0u64;
        let mut consume = |v: &[u8]| {
            if words {
                let mut a = 0u64;
                let mut c = v.chunks_exact(8);
                for w in &mut c {
                    a = a.wrapping_add(u64::from_le_bytes(w.try_into().unwrap()));
                }
                for &b in c.remainder() {
                    a = a.wrapping_add(u64::from(b));
                }
                sink = sink.wrapping_add(a);
            } else {
                buf[..v.len()].copy_from_slice(v);
                sink = sink.wrapping_add(u64::from(buf[0]));
            }
        };
        let mut timed = |name: &str, f: &mut dyn FnMut(usize)| {
            f(0);
            let t = Instant::now();
            for j in 1..ops {
                f(j);
            }
            let ns = t.elapsed().as_nanos() as f64 / (ops - 1) as f64;
            println!("{name} {tag} {rep} {ns:.1}");
        };
        timed("update", &mut |j| put(&mut db, &r, &keys[j], &vals[j]));
        let mut n = 0u64;
        timed("read", &mut |j| {
            n += r.read_all(&keys[j], &mut consume).unwrap();
        });
        assert_eq!(n, ops as u64, "every read found its key");
        timed("rmw", &mut |j| {
            assert!(
                r.rmw(&keys[j], &vals[j], &mut consume).unwrap(),
                "an rmw refused"
            );
        });
        std::hint::black_box(sink);
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    let _ = std::fs::remove_dir_all(&root);
}
