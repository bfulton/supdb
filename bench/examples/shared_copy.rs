//! A shared table's copies, timed apart: the in-place update of a handle
//! that writes (`MemTable::lean_overwrite`, its copy `racy_copy_in`), the
//! read of the keys it updated, which the live shared table answers with a
//! copy under the record's lock (`MemTable::lean_read`, `racy_copy_out`),
//! and the handle's read-modify-write, which does both; then the
//! read-modify-writes that cannot overwrite where the value lies and lay
//! their value down instead (`MemTable::rmw_shared`): of a value of another
//! length than the key holds, which reads the one value, and of a key
//! appended to, which reads two.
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
//! `rmws`, `rmws_resized`, `rmws_appended`, `reads_scanned`), run once for the first
//! operation and once for the rest, so that callgrind's toggle on its exact
//! name counts the phase's operations and nothing else: `scripts/cost.sh`'s
//! `shared_update`, `shared_read` and their `_mixed` twins, and its
//! `shared_rmw`, `shared_rmw_resized`, `shared_rmw_appended` and
//! `shared_read_scanned`
//! (`--toggle-collect=shared_copy::reads`, a phase's instructions over
//! KEYS, up to 200,000, operations).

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

/// A length other than `len` that a value may have, for a
/// read-modify-write that is not to find its value's length where it
/// writes: one byte shorter, or two bytes for a value of one.
fn other_len(len: usize) -> usize {
    if len > 1 {
        len - 1
    } else {
        2
    }
}

/// The store's options: every table shared and no log, as the suite's shared
/// arm, by names the engine before the modes takes too: the counts of this
/// probe are of both (`scripts/cost.sh`).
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
        ..pinned()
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
            let (words, rest) = v.as_chunks::<8>();
            for w in words {
                a = a.wrapping_add(u64::from_le_bytes(*w));
            }
            for &b in rest {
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

/// `reads`, by a handle that has scanned: a function of its own for its
/// name, which the opaque zero keeps the compiler from folding into the other.
#[inline(never)]
fn reads_scanned(
    r: &supdb::Reader,
    keys: &[Vec<u8>],
    sink: &mut Sink,
    at: std::ops::Range<usize>,
) -> u64 {
    let mut n = std::hint::black_box(0);
    for j in at {
        n += r.read_all(&keys[j], |v: &[u8]| sink.take(v)).unwrap();
    }
    n
}

/// The read-modify-writes of operations `at`, each old value handed to
/// `sink`: each of a value of the length its key holds, which the shared
/// table overwrites where it lies.
#[inline(never)]
fn rmws(
    r: &supdb::Reader,
    keys: &[Vec<u8>],
    vals: &[Vec<u8>],
    sink: &mut Sink,
    at: std::ops::Range<usize>,
) {
    rmws_of(r, keys, vals, sink, at, "rmws")
}

/// `rmws` with each value of another length than its key holds when its
/// turn comes (`resized`): none is overwritten where it lies, and each
/// reads the key's one value and lays its own down.
#[inline(never)]
fn rmws_resized(
    r: &supdb::Reader,
    keys: &[Vec<u8>],
    vals: &[Vec<u8>],
    sink: &mut Sink,
    at: std::ops::Range<usize>,
) {
    rmws_of(r, keys, vals, sink, at, "rmws_resized")
}

/// `rmws` over keys each appended to once since its last put: a key's
/// first read-modify-write here reads two values, and one more of the key
/// finds the one it left, of its own length.
#[inline(never)]
fn rmws_appended(
    r: &supdb::Reader,
    keys: &[Vec<u8>],
    vals: &[Vec<u8>],
    sink: &mut Sink,
    at: std::ops::Range<usize>,
) {
    rmws_of(r, keys, vals, sink, at, "rmws_appended")
}

/// The three phases' one body, under the phase's name `phase`: three
/// functions of one body are one function to the compiler, under one of
/// their names, and a toggle on either of the others collects nothing.
///
/// The closure is never inlined, so every build calls it at each of the
/// engine's calls and a function's count is its own. Left to the
/// compiler, it is copied into `Reader::rmw` at some of those calls and
/// called at the others, and which moves with the engine's source: a count
/// by function then reads the closure's instructions under two names, a
/// gain under one and a loss under the other for no instruction run.
#[inline(always)]
fn rmws_of(
    r: &supdb::Reader,
    keys: &[Vec<u8>],
    vals: &[Vec<u8>],
    sink: &mut Sink,
    at: std::ops::Range<usize>,
    phase: &str,
) {
    for j in at {
        let done = r.rmw(
            &keys[j],
            &vals[j],
            #[inline(never)]
            |v: &[u8]| sink.take(v),
        );
        assert!(done.unwrap(), "{phase}: an rmw refused");
    }
}

/// The engine's defaults with the count's pins (scripts/cost.sh) as
/// options: every seed the store draws (`SUPDB_HASH_SEED`), its threads
/// kept from sleeping (`SUPDB_IDLE_SLEEP=off`) and the memory it is sized by
/// (`SUPDB_MEMORY_BUDGET`), read by the suite.
fn pinned() -> Options {
    Options {
        hash_seed: supdb_bench::engines::hash_seed_env(),
        idle_sleep: supdb_bench::engines::idle_sleep_env(),
        memory_budget: supdb_bench::engines::memory_budget_env(),
        ..Options::default()
    }
}

/// The process's sleeps said at its end: its stores' threads kept from
/// sleeping by the suite (`engines::idle_sleep_env`, scripts/cost.sh), and
/// the count held to none.
fn idle_said() {
    if !supdb_bench::engines::idle_sleep_env() {
        eprintln!(
            "supdb-idle off=1 sleeps={}",
            supdb::db::idle_process_sleeps()
        );
    }
}

/// The read-modify-writes the table overwrote where the value lay, read
/// through the store's one reader of its counts (`Reader::stats`).
fn lean_ops(r: &supdb::Reader) -> u64 {
    r.stats().shared_lean_ops
}

/// Holds a phase to its path: `want` overwrites in place since `before`,
/// where the count is read.
fn held(r: &supdb::Reader, before: u64, want: u64, what: &str) {
    assert_eq!(lean_ops(r) - before, want, "{what}");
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
        // Each phase of read-modify-writes is held to the path it is for
        // by the count of those the table overwrote where the value lay.
        let lean = lean_ops(&r);
        timed("rmw", &mut |at| rmws(&r, &keys, &vals, &mut sink, at));
        held(&r, lean, ops as u64, "each in place");
        // The operations again with each value of another length than its
        // key holds when its turn comes: a key's lengths alternate over
        // its turns, the first of them off the length every phase so far
        // has left it.
        let mut off = vec![false; size as usize];
        let resized: Vec<Vec<u8>> = picks
            .iter()
            .enumerate()
            .map(|(n, &i)| {
                let o = &mut off[i as usize];
                *o = !*o;
                let len = vlen(i, mixed);
                vec![(n % 251) as u8 + 1; if *o { other_len(len) } else { len }]
            })
            .collect();
        let lean = lean_ops(&r);
        timed("rmw-resized", &mut |at| {
            rmws_resized(&r, &keys, &resized, &mut sink, at)
        });
        held(&r, lean, 0, "none in place");
        // And again over keys each appended to once, outside the phase:
        // a value put back at the key's own length, then one behind it.
        for (i, o) in off.iter().enumerate() {
            let (i, k) = (i as u64, key(i as u64, mixed));
            if *o {
                put(&mut db, &r, &k, &fill[..vlen(i, mixed)]);
            }
            assert!(r.append(&k, &fill[..8]).unwrap(), "an append refused");
        }
        let lean = lean_ops(&r);
        timed("rmw-appended", &mut |at| {
            rmws_appended(&r, &keys, &vals, &mut sink, at)
        });
        let firsts = {
            let mut p = picks.clone();
            p.sort_unstable();
            p.dedup();
            p.len()
        };
        held(
            &r,
            lean,
            (ops - firsts) as u64,
            "in place but a key's first, which read two values",
        );
        // The reads again, by a handle that has scanned and keeps its list
        // of the unsealed keys.
        assert_eq!(r.scan(b"", 10, |_, _| {}).unwrap(), 10);
        n = 0;
        timed("read-scanned", &mut |at| {
            n += reads_scanned(&r, &keys, &mut sink, at)
        });
        assert_eq!(n, ops as u64, "every read found its key");
        std::hint::black_box(sink.sum);
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    let _ = std::fs::remove_dir_all(&root);
    idle_said();
}
