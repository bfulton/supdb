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
//!
//! Each phase is a function of its own, out of line (`updates`, `reads`,
//! `rmws`), run once for the first operation and once for the rest, so
//! that callgrind's toggle on its exact name counts the phase's operations
//! and nothing else: `scripts/cost.sh`'s `shared_update`, `shared_read` and
//! their `_mixed` twins (`--toggle-collect=shared_copy::reads`, a phase's
//! instructions over KEYS, up to 200,000, operations).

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

/// What a read does with the value it is handed: `wide` copies it into a
/// buffer as the suite's harness does, `words` sums it by eight-byte loads.
struct Sink {
    buf: [u8; 256],
    sum: u64,
    words: bool,
}

impl Sink {
    #[inline(always)]
    fn take(&mut self, v: &[u8]) {
        if self.words {
            let mut a = 0u64;
            let mut c = v.chunks_exact(8);
            for w in &mut c {
                a = a.wrapping_add(u64::from_le_bytes(w.try_into().unwrap()));
            }
            for &b in c.remainder() {
                a = a.wrapping_add(u64::from(b));
            }
            self.sum = self.sum.wrapping_add(a);
        } else {
            self.buf[..v.len()].copy_from_slice(v);
            self.sum = self.sum.wrapping_add(u64::from(self.buf[0]));
        }
    }
}

/// The updates of operations `at`: each a put of a key's value over the
/// value it has, of its length, which the shared table makes in place.
#[inline(never)]
fn updates(
    db: &mut Db,
    r: &supdb::Reader,
    keys: &[Vec<u8>],
    vals: &[Vec<u8>],
    at: std::ops::Range<usize>,
) {
    for j in at {
        put(db, r, &keys[j], &vals[j]);
    }
}

/// The reads of operations `at`, each value handed to `sink`; the values
/// read.
#[inline(never)]
fn reads(r: &supdb::Reader, keys: &[Vec<u8>], sink: &mut Sink, at: std::ops::Range<usize>) -> u64 {
    let mut n = 0;
    for j in at {
        n += r.read_all(&keys[j], |v: &[u8]| sink.take(v)).unwrap();
    }
    n
}

/// The read-modify-writes of operations `at`, each old value handed to
/// `sink`.
#[inline(never)]
fn rmws(
    r: &supdb::Reader,
    keys: &[Vec<u8>],
    vals: &[Vec<u8>],
    sink: &mut Sink,
    at: std::ops::Range<usize>,
) {
    for j in at {
        assert!(
            r.rmw(&keys[j], &vals[j], |v: &[u8]| sink.take(v)).unwrap(),
            "an rmw refused"
        );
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
        let mut sink = Sink {
            buf: [0; 256],
            sum: 0,
            words,
        };
        let timed = |name: &str, f: &mut dyn FnMut(std::ops::Range<usize>)| {
            f(0..1);
            let t = Instant::now();
            f(1..ops);
            let ns = t.elapsed().as_nanos() as f64 / (ops - 1) as f64;
            println!("{name} {tag} {rep} {ns:.1}");
        };
        timed("update", &mut |at| updates(&mut db, &r, &keys, &vals, at));
        let mut n = 0u64;
        timed("read", &mut |at| n += reads(&r, &keys, &mut sink, at));
        assert_eq!(n, ops as u64, "every read found its key");
        timed("rmw", &mut |at| rmws(&r, &keys, &vals, &mut sink, at));
        std::hint::black_box(sink.sum);
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    let _ = std::fs::remove_dir_all(&root);
}
