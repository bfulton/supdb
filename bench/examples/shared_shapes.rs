//! A shared table's copies under two shapes of key and value, timed: the
//! in-place update of a handle that writes (`MemTable::lean_overwrite`,
//! its copy `racy_copy_in`), the read of the keys it updated, which the
//! live shared table answers with a copy under the record's lock
//! (`MemTable::lean_read`, `racy_copy_out`), and the handle's
//! read-modify-write, which does both.
//!
//!   shared_shapes ARM KEYS fixed|mixed REPS
//!
//! `fixed` is the suite's shape: sixteen-byte keys and hundred-byte
//! values, where every record's value lies at one alignment and has one
//! length, so the copies' cut (`racy_cut`) takes one path every time.
//! `mixed` gives key `i` a length of 16 to 24 bytes and a value of 1 to 256
//! bytes, both by a hash of `i`: every alignment of a value's start and
//! every tail. A key keeps its value's length across its writes, so an
//! update overwrites where it lies, as the suite's do.
//!
//! One thread, through the arm's own handle (`Engine::thread_writers`),
//! each phase timed apart and its first operation on its own, one line a
//! rep and phase: `phase SHAPE REP NS_A_OP FIRST_NS`.

use std::time::Instant;
use supdb_bench::engines::{self, Engine};
use supdb_bench::workload::{db_key_into, Rng};

/// A word of `i`, mixed.
fn mix(i: u64) -> u64 {
    let mut x = i.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Key `i` of the shape, into `out`.
fn key(i: u64, mixed: bool, out: &mut Vec<u8>) {
    let mut kb = [0u8; 16];
    db_key_into(i, &mut kb);
    out.clear();
    out.extend_from_slice(&kb);
    if mixed {
        let extra = (mix(i) % 9) as usize;
        out.extend((0..extra).map(|j| b'a' + j as u8));
    }
}

/// The length of key `i`'s value.
fn vlen(i: u64, mixed: bool) -> usize {
    if mixed {
        1 + (mix(i ^ 0x5555) % 256) as usize
    } else {
        100
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arm = args.get(1).cloned().unwrap_or("supdb-heldnoframes".into());
    let size: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(100_000);
    let mixed = match args.get(3).map(String::as_str) {
        Some("mixed") => true,
        Some("fixed") | None => false,
        Some(o) => panic!("the shape is fixed or mixed, not {o}"),
    };
    let reps: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(3);
    let shape = if mixed { "mixed" } else { "fixed" };
    let ops = (size as usize).min(200_000);
    let root = std::env::temp_dir().join(format!("supdb-shapes-{}", std::process::id()));
    for rep in 0..reps {
        let dir = root.join(format!("r{rep}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        engines::set_store_keys(size);
        let mut e: Box<dyn Engine> = engines::open(&arm, &dir, 1).unwrap();
        let mut k = Vec::new();
        let fill = vec![0x5au8; 256];
        let mut batch: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(1000);
        for i in 0..size {
            key(i, mixed, &mut k);
            batch.push((k.clone(), fill[..vlen(i, mixed)].to_vec()));
            if batch.len() == 1000 || i + 1 == size {
                let items: Vec<(&[u8], &[u8])> = batch
                    .iter()
                    .map(|(a, b)| (a.as_slice(), b.as_slice()))
                    .collect();
                e.write_batch(&items).unwrap();
                batch.clear();
            }
        }
        e.sync().unwrap();
        e.settle().unwrap();
        let mut rng = Rng::new(0x11 + rep as u64);
        let picks: Vec<u64> = (0..ops).map(|_| rng.below(size)).collect();
        let keys: Vec<Vec<u8>> = picks
            .iter()
            .map(|&i| {
                let mut b = Vec::new();
                key(i, mixed, &mut b);
                b
            })
            .collect();
        let vals: Vec<Vec<u8>> = picks
            .iter()
            .enumerate()
            .map(|(n, &i)| vec![(n % 251) as u8 + 1; vlen(i, mixed)])
            .collect();
        let mut openers = e.thread_writers(1).unwrap();
        let opener = openers.pop().unwrap();
        let lines = std::thread::scope(|s| {
            s.spawn(|| {
                let mut w = opener().unwrap();
                let mut out = Vec::new();
                let time =
                    |w: &mut Box<dyn engines::ThreadWriter + '_>,
                     f: &dyn Fn(&mut Box<dyn engines::ThreadWriter + '_>, usize) -> usize|
                     -> (f64, f64, usize) {
                        let t = Instant::now();
                        let mut n = f(w, 0);
                        let first = t.elapsed().as_nanos() as f64;
                        let t = Instant::now();
                        for j in 1..ops {
                            n += f(w, j);
                        }
                        (t.elapsed().as_nanos() as f64 / (ops - 1) as f64, first, n)
                    };
                let (u, uf, _) = time(&mut w, &|w, j| {
                    w.update_batch(&[(keys[j].as_slice(), vals[j].as_slice())])
                        .unwrap();
                    0
                });
                out.push(format!("update {shape} {rep} {u:.1} {uf:.0}"));
                let (r, rf, n) = time(&mut w, &|w, j| w.get(&keys[j]).unwrap());
                assert!(n > 0, "the reads read nothing");
                out.push(format!("read {shape} {rep} {r:.1} {rf:.0}"));
                let (m, mf, _) = time(&mut w, &|w, j| match w.rmw(&keys[j], &vals[j]) {
                    Some(r) => r.unwrap(),
                    None => panic!("{arm} has no read-modify-write of its own"),
                });
                out.push(format!("rmw {shape} {rep} {m:.1} {mf:.0}"));
                let lean = w
                    .counters()
                    .into_iter()
                    .find(|(c, _)| *c == "lean")
                    .map_or(0, |c| c.1);
                out.push(format!("lean {shape} {rep} {lean}"));
                out
            })
            .join()
            .unwrap()
        });
        for l in lines {
            println!("{l}");
        }
        drop(openers);
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
    }
    let _ = std::fs::remove_dir_all(&root);
}
