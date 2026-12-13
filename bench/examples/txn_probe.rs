//! A transaction's reads of its own writes: `ROUNDS` transactions of
//! `BATCH` puts of distinct keys of the suite's shape, half of them keys
//! the store holds, each put read back once through the transaction
//! (`Txn::read_all`) after all are staged, and the transaction aborted, so
//! the store is the same for every round. The staging and the reads are
//! timed apart, and each sits in a function of its own (`stage`, `reads`)
//! for a callgrind toggle to collect. A second pass stages the same
//! batches and never reads, which is what a transaction that does not read
//! its writes pays.
//!
//! Every function it calls is public and was there before the index, so
//! the one source builds at any commit that prices it.
//!
//!     txn_probe [BATCH] [ROUNDS] [KEYS]
use supdb::{Db, Options, Txn};
use supdb_bench::workload::{db_key_into, Payload, Rng};

/// Stage `keys` as puts of `val`.
#[inline(never)]
fn stage(tx: &mut Txn<'_>, keys: &[[u8; 16]], val: &[u8]) {
    for k in keys {
        tx.append(k, val);
    }
}

/// Read each of `keys` once through `tx`: the values seen.
#[inline(never)]
fn reads(tx: &Txn<'_>, keys: &[[u8; 16]]) -> u64 {
    let mut seen = 0u64;
    for k in keys {
        seen += tx
            .read_all(k, |v| {
                std::hint::black_box(v);
            })
            .expect("the transaction reads");
    }
    seen
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let batch: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10);
    let rounds: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
    let n: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(100_000);
    let dir = std::env::temp_dir().join(format!("supdb-txnprobe-{:010}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut db = Db::create(&dir, Options::default()).expect("the store opens");
    let payload = Payload::new(100, 0.5, 0xE1);
    let mut vrng = Rng::new(0xE1);
    let mut kb = [0u8; 16];
    for i in 0..n {
        db_key_into(i, &mut kb);
        db.append(&kb, payload.get(&mut vrng));
    }
    db.commit().expect("the load commits");
    db.settle().expect("the store settles");
    // Each round's keys: every other one past the store's, so half are
    // keys the store holds, at a stride that spreads them over it.
    let mut rng = Rng::new(0x7A);
    let batches: Vec<Vec<[u8; 16]>> = (0..rounds)
        .map(|_| {
            let base = rng.below(n);
            (0..batch as u64)
                .map(|j| {
                    let i = (base + j * 7919) % (2 * n);
                    let mut k = [0u8; 16];
                    db_key_into(i, &mut k);
                    k
                })
                .collect()
        })
        .collect();
    let val = payload.get(&mut vrng).to_vec();
    let (mut t_stage, mut t_read, mut seen) = (0u128, 0u128, 0u64);
    for keys in &batches {
        let mut tx = db.begin();
        let t = std::time::Instant::now();
        stage(&mut tx, keys, &val);
        t_stage += t.elapsed().as_nanos();
        let t = std::time::Instant::now();
        seen += reads(&tx, keys);
        t_read += t.elapsed().as_nanos();
        tx.abort();
    }
    let t = std::time::Instant::now();
    for keys in &batches {
        let mut tx = db.begin();
        stage(&mut tx, keys, &val);
        tx.abort();
    }
    let t_unread = t.elapsed().as_nanos();
    let ops = (batch * rounds) as f64;
    println!(
        "batch {batch} rounds {rounds} seen {seen} stage_ns {:.1} read_ns {:.1} unread_stage_ns {:.1}",
        t_stage as f64 / ops,
        t_read as f64 / ops,
        t_unread as f64 / ops,
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
