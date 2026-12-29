//! One merge of a partition and the pieces over it, priced by its own
//! account (`SUPDB_MERGE_TRACE`'s `mergejob` line: the job's wall, its
//! thread's CPU and its major faults by pass), in core, twice a round: the
//! count `scripts/cost.sh` divides by, and every bound `scripts/cost-hot.txt`
//! holds the probe's functions to, are of two merges a round.
//!
//! The store is built once: `KEYS` keys of the suite's shape into one
//! partition, then `PIECES` seals, each rewriting a shuffled `1/PIECES` of
//! the keys -- the full rewrite's shape, every key in the partition and in
//! one piece. Each trial copies it, opens the copy with the merge trigger
//! at the pieces' count, seals one more piece so its landing plans the
//! merge, and settles.
//!
//! usage: merge_walk [KEYS] [PIECES] [ROUNDS]
use std::path::{Path, PathBuf};
use std::time::Instant;
use supdb::{Db, Options};

fn key(i: u64) -> Vec<u8> {
    format!("{i:016}").into_bytes()
}

fn opts(pieces: usize) -> Options {
    Options {
        // One partition of the whole store: a merge of it and its pieces.
        partition_bytes: Some(1 << 30),
        seal_bytes: 1 << 30,
        l0_trigger: pieces,
        // In core, as a store of this size is here: no form file.
        zpages: supdb::ZPages::Off,
        ..pinned()
    }
}

/// The store at `from` copied to `to`, each file on the device before the
/// open that follows: an open gives back each file's cached pages and looks
/// again at those still dirty (`vault::drop_pages_but`), so its count would
/// follow whether the kernel had written the copies back by then.
fn copy_dir(from: &Path, to: &Path) {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        if e.file_type().unwrap().is_file() {
            let copy = to.join(e.file_name());
            std::fs::copy(e.path(), &copy).unwrap();
            std::fs::File::open(&copy).unwrap().sync_all().unwrap();
        }
    }
}

/// A permutation of `order`, by a fixed sequence. Out of line: inlined
/// into `main`, the loop's registers followed whatever of the engine's
/// `main` had inlined beside it, and `main` is held to a bound of its own
/// (`scripts/cost-hot.txt`).
#[inline(never)]
fn shuffle(order: &mut [u64]) {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for i in (1..order.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        order.swap(i, (x % (i as u64 + 1)) as usize);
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

/// Waits until every state a landing replaced is freed. One that another
/// thread's pin still holds is swept for by each write that ends under the pin,
/// as many as the clock has them: 3,447 of one count's writes. The looks are
/// seldom, since they are counted, and each ends in a commit of nothing, whose
/// end sweeps.
#[inline(never)]
fn swept(db: &mut Db) {
    for _ in 0..3_000 {
        if db.retired_states() == 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        db.commit().unwrap();
    }
    panic!("a state a landing replaced was held for a minute");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let keys: u64 = args
        .get(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(1_000_000);
    let pieces: usize = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(14);
    let rounds: usize = args.get(3).and_then(|a| a.parse().ok()).unwrap_or(3);
    let tmp = std::env::var_os("TMPDIR").map_or_else(std::env::temp_dir, PathBuf::from);
    // The process id at a fixed width: the store's path is in strings the
    // engine allocates and copies, and an id one digit longer moved the
    // allocator's count by a sixth under the cost job's count of one source
    // (scripts/cost.sh, the probes' toggles).
    let base = tmp.join(format!("merge-walk-base-{:010}", std::process::id()));
    let trial = tmp.join(format!("merge-walk-trial-{:010}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    {
        // No merge while the pieces are made.
        let mut o = opts(1000);
        o.l0_trigger = 1000;
        let mut db = Db::create(&base, o).unwrap();
        let val = vec![b'v'; 100];
        for i in 0..keys {
            db.append(&key(i), &val);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        // As after each piece below: a flush returns with segment work still
        // to come, whose publish replaced a state in the first piece's writes,
        // and a thousand of them swept for it.
        db.settle().unwrap();
        swept(&mut db);
        // A permutation of the keys, cut into one slice a piece.
        let mut order: Vec<u64> = (0..keys).collect();
        shuffle(&mut order);
        let per = (keys as usize).div_ceil(pieces);
        let val = vec![b'w'; 100];
        for chunk in order.chunks(per) {
            let mut c = chunk.to_vec();
            c.sort_unstable();
            for &i in &c {
                db.append(&key(i), &val);
            }
            db.commit().unwrap();
            db.seal().unwrap();
            // The seal landed, and what the landing retired freed, before
            // the next piece is written.
            db.settle().unwrap();
            swept(&mut db);
        }
        eprintln!("base levels {:?}", db.levels());
        // Dropped, not closed: a close's flush would merge the pieces.
        drop(db);
    }
    for (round, trial_n) in (0..rounds).flat_map(|r| [(r, 0), (r, 1)]) {
        copy_dir(&base, &trial);
        let mut db = Db::open(&trial, opts(pieces)).unwrap();
        let before = db.levels();
        let t = Instant::now();
        // One more piece: its landing finds the trigger's count and plans
        // the merge, which the settle joins.
        db.append(&key(keys), b"x");
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        println!(
            "round {round} trial {trial_n} levels {before:?} -> {:?} seal+settle_ms {:.1}",
            db.levels(),
            t.elapsed().as_secs_f64() * 1e3
        );
        drop(db);
    }
    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&trial);
    idle_said();
}
