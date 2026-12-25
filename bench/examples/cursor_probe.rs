//! A scan held as a cursor beside the same scan given a callback: a
//! settled store of `KEYS` keys of the suite's shape, and `SCANS` scans of
//! `LEN` entries from uniform keys, each made once through `Reader::scan`
//! and once through `Reader::cursor`, each way inside a function of its own
//! (`callback`, `cursor`) for a callgrind toggle to collect. Each value is
//! read at both ends, so its bytes are touched and the taker's own work
//! stays a few instructions. The two ways are timed apart, and which goes
//! first alternates over `ROUNDS`, which is one unless it is given.
//!
//!     cursor_probe [KEYS] [SCANS] [LEN] [ROUNDS]
use supdb::{Db, Options, Reader};
use supdb_bench::workload::{db_key_into, KeyDist, KeyGen, Payload, Rng};

fn take(sum: &mut u64, k: &[u8], v: &[u8]) {
    let ends = v.first().map_or(0, |b| *b as u64) + v.last().map_or(0, |b| *b as u64);
    *sum = sum.wrapping_add(k.len() as u64 + v.len() as u64 + ends);
}

/// The scans given a callback: the values seen and their sum.
#[inline(never)]
fn callback(r: &Reader, starts: &[[u8; 16]], len: usize) -> (usize, u64) {
    let (mut seen, mut sum) = (0usize, 0u64);
    for k in starts {
        r.scan(k, len, |k, v| {
            seen += 1;
            take(&mut sum, k, v);
        })
        .expect("the scan reads");
    }
    (seen, std::hint::black_box(sum))
}

/// The scans held as cursors: the values seen and their sum.
#[inline(never)]
fn cursor(r: &Reader, starts: &[[u8; 16]], len: usize) -> (usize, u64) {
    let (mut seen, mut sum) = (0usize, 0u64);
    for k in starts {
        let mut c = r.cursor(k, len);
        while let Some((k, v)) = c.next_value().expect("the cursor reads") {
            seen += 1;
            take(&mut sum, k, v);
        }
    }
    (seen, std::hint::black_box(sum))
}

/// One way of making the scans: `callback` or `cursor`.
type Way = fn(&Reader, &[[u8; 16]], usize) -> (usize, u64);

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let n: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(100_000);
    let count: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
    let len: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(100);
    let rounds: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(1);
    let dir = std::env::temp_dir().join(format!("supdb-cursorprobe-{:010}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut db = Db::create(&dir, Options::default()).expect("the store opens");
    let payload = Payload::new(100, 0.5, 0xE1);
    let mut vrng = Rng::new(0xE1);
    let mut kb = [0u8; 16];
    for i in 0..n {
        db_key_into(i, &mut kb);
        db.append(&kb, payload.get(&mut vrng));
        if i % 1000 == 999 {
            db.commit().expect("a batch commits");
        }
    }
    db.commit().expect("the load commits");
    db.flush().expect("the store flushes");
    db.settle().expect("the store settles");
    let r = db.reader().expect("a handle");
    let mut g = KeyGen::new(KeyDist::Uniform, n, 0x1A7);
    let starts: Vec<[u8; 16]> = (0..count)
        .map(|_| {
            let mut k = [0u8; 16];
            db_key_into(g.next(), &mut k);
            k
        })
        .collect();
    let (mut t_cb, mut t_cur) = (Vec::new(), Vec::new());
    for round in 0..rounds {
        let once = |f: Way| {
            let t = std::time::Instant::now();
            let got = f(&r, &starts, len);
            (got, t.elapsed().as_nanos() as f64 / count as f64)
        };
        let (a, b) = if round % 2 == 0 {
            let a = once(callback);
            (a, once(cursor))
        } else {
            let b = once(cursor);
            (once(callback), b)
        };
        assert_eq!(a.0, b.0, "the two ways hand over the same values");
        t_cb.push(a.1);
        t_cur.push(b.1);
    }
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    println!(
        "keys {n} scans {count} of {len} rounds {rounds} ns_a_scan callback {:.0} cursor {:.0}",
        median(&mut t_cb),
        median(&mut t_cur)
    );
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
