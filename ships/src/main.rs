//! What ships is tested: the library as a dependant links it -- its default
//! features, or with `cipher` the store under a cipher, and none of the
//! tests' seams -- driven through its public API alone and held to a model.
//!
//! Each seed is a store and a run of steps drawn from it: batches of
//! appends, puts and deletes, each committed or rolled back, and between
//! them the store's reads against the model -- every value of a key in
//! append order, a key's count, and a scan from a key with a limit -- read
//! through the writer, through a handle at the last commit while a batch is
//! staged, and through a handle's snapshot while later batches commit; a
//! flush, a checkpoint opened beside it (refused under a cipher), and a
//! close and an open. The keys
//! are drawn from the whole of the type (the empty key, `0xff` keys, keys
//! that are prefixes of others) and the values from empty to past a block.
//! Half the seeds run the options as they ship, half with a seal at a few
//! kilobytes, so that seals, partitions and merges come inside the run.
//!
//! `supdb-ships [FROM [TO [STEPS]]]`: the seeds `FROM..TO`, each `STEPS`
//! steps. The exit is the verdict: 0 when every read agreed with the model,
//! 1 with the seed, the step and the read that did not.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use supdb::{Db, Options};

type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

/// A small generator of its own, so a seed is the same run on every build.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A key from the whole of the type: mostly a few hundred printable keys
/// that share prefixes, and the empty key, keys of `0xff`, and a key that
/// is another's prefix among them.
fn key(r: &mut Rng) -> Vec<u8> {
    match r.below(20) {
        0 => Vec::new(),
        1 => vec![0xff; 1 + r.below(3) as usize],
        2 => vec![0x00; 1 + r.below(2) as usize],
        3 => format!("k{}", r.below(30)).into_bytes(),
        _ => format!("k{:04}", r.below(300)).into_bytes(),
    }
}

/// A value from empty to past a block, mostly under the inline line.
fn value(r: &mut Rng, n: u64) -> Vec<u8> {
    let len = match r.below(10) {
        0 => 0,
        1..=6 => r.below(64),
        7 | 8 => r.below(512),
        _ => 4096 + r.below(8192),
    } as usize;
    let mut v = Vec::with_capacity(len + 8);
    v.extend_from_slice(&n.to_le_bytes());
    v.truncate(len.min(8));
    while v.len() < len {
        v.push((n as u8).wrapping_add(v.len() as u8));
    }
    v
}

#[cfg(feature = "cipher")]
mod cipher {
    //! A cipher of the workload's own behind `supdb::crypt::Aead`: a
    //! keystream and a tag from a mixing function, which holds the store
    //! to its envelope and is no cipher anyone should keep data under.
    use supdb::crypt::{Aead, NONCE, TAG};

    pub struct Toy([u8; 32]);

    fn mix(mut h: u64, b: &[u8]) -> u64 {
        for &x in b {
            h = (h ^ u64::from(x)).wrapping_mul(0x0000_0100_0000_01b3);
            h ^= h >> 29;
        }
        h
    }

    impl Toy {
        pub fn new(key: &[u8; 32]) -> Toy {
            Toy(*key)
        }
        fn stream(&self, nonce: &[u8; NONCE], buf: &mut [u8]) {
            let seed = mix(mix(0xcbf2_9ce4_8422_2325, &self.0), nonce);
            for (i, chunk) in buf.chunks_mut(8).enumerate() {
                let k = mix(seed, &(i as u64).to_le_bytes()).to_le_bytes();
                for (b, k) in chunk.iter_mut().zip(k) {
                    *b ^= k;
                }
            }
        }
        fn tag(&self, nonce: &[u8; NONCE], aad: &[u8], ct: &[u8]) -> [u8; TAG] {
            let h = mix(mix(mix(mix(7, &self.0), nonce), aad), ct);
            let g = mix(h, &(ct.len() as u64).to_le_bytes());
            let mut t = [0u8; TAG];
            t[..8].copy_from_slice(&h.to_le_bytes());
            t[8..].copy_from_slice(&g.to_le_bytes());
            t
        }
    }

    impl Aead for Toy {
        fn encrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8]) -> [u8; TAG] {
            self.stream(nonce, buf);
            self.tag(nonce, aad, buf)
        }
        fn decrypt(
            &self,
            nonce: &[u8; NONCE],
            aad: &[u8],
            buf: &mut [u8],
            tag: &[u8; TAG],
        ) -> bool {
            if self.tag(nonce, aad, buf) != *tag {
                return false;
            }
            self.stream(nonce, buf);
            true
        }
    }
}

fn options(seed: u64) -> Options {
    let small = seed % 2 == 1;
    let base = if small {
        Options {
            seal_bytes: 16 << 10,
            l0_trigger: 2,
            partition_bytes: Some(64 << 10),
            ..Options::default()
        }
    } else {
        Options::default()
    };
    #[cfg(feature = "cipher")]
    let base = Options {
        encryption: supdb::Encryption::Cipher(
            supdb::StoreCipher::new(cipher::Toy::new(&[7; 32]), cipher::Toy::new).key_id(1),
        ),
        ..base
    };
    base
}

/// Where a read disagreed with the model.
struct Wrong(String);

type Step<T> = Result<T, Wrong>;

fn io<T>(what: &str, r: supdb::Result<T>) -> Step<T> {
    r.map_err(|e| Wrong(format!("{what}: {e}")))
}

/// Every read of `reader` against `model`: each key's values and count,
/// and a scan from a drawn key.
fn check(name: &str, reader: &supdb::Reader, model: &Model, r: &mut Rng) -> Step<()> {
    for _ in 0..8 {
        let k = key(r);
        let mut got = Vec::new();
        let n = io("read_all", reader.read_all(&k, |v| got.push(v.to_vec())))?;
        let want = model.get(&k).cloned().unwrap_or_default();
        if got != want || n != want.len() as u64 {
            return Err(Wrong(format!(
                "{name}: read_all({k:?}) gave {} values ({n} said), the model {}",
                got.len(),
                want.len()
            )));
        }
        let c = io("count", reader.count(&k))?;
        if c != want.len() as u64 {
            return Err(Wrong(format!(
                "{name}: count({k:?}) {c}, the model {}",
                want.len()
            )));
        }
    }
    let from = key(r);
    let limit = 1 + r.below(40) as usize;
    let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let keys = io(
        "scan",
        reader.scan(&from, limit, |k, v| got.push((k.to_vec(), v.to_vec()))),
    )?;
    let mut want = Vec::new();
    let mut want_keys = 0;
    for (k, vs) in model.range(from.clone()..) {
        if vs.is_empty() {
            continue;
        }
        if want_keys == limit {
            break;
        }
        want_keys += 1;
        for v in vs {
            want.push((k.clone(), v.clone()));
        }
    }
    if got != want || keys != want_keys {
        let first = got.iter().zip(&want).position(|(a, b)| a != b);
        return Err(Wrong(format!(
            "{name}: scan({from:?}, {limit}) gave {} pairs over {keys} keys, the model {} over \
             {want_keys}; first difference at {first:?}",
            got.len(),
            want.len()
        )));
    }
    Ok(())
}

/// Whether the model loses this append: never, but in the group's red
/// input (`red-model`), where one in fifty goes.
fn lost() -> bool {
    #[cfg(feature = "red-model")]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        N.fetch_add(1, Ordering::Relaxed) % 50 == 49
    }
    #[cfg(not(feature = "red-model"))]
    false
}

fn apply(model: &mut Model, batch: &[(u8, Vec<u8>, Vec<u8>)]) {
    for (op, k, v) in batch {
        match op {
            0 if lost() => {}
            0 => model.entry(k.clone()).or_default().push(v.clone()),
            1 => {
                model.insert(k.clone(), vec![v.clone()]);
            }
            _ => {
                model.remove(k);
            }
        }
    }
}

/// The most partitions and the most level-0 pieces the store held at any
/// step: the run's premise, that the seals and merges came inside it.
#[derive(Default)]
struct Seen {
    partitions: usize,
    level0: usize,
}

fn run(seed: u64, steps: u64, dir: &Path, seen: &mut Seen) -> Step<()> {
    let mut r = Rng::new(seed);
    let mut model = Model::new();
    let mut n = 0u64;
    let _ = std::fs::remove_dir_all(dir);
    let mut db = io("create", Db::create(dir, options(seed)))?;
    for step in 0..steps {
        let at = |w: Wrong| Wrong(format!("step {step}: {}", w.0));
        // A batch, staged, with a handle at the last commit reading beside it.
        let mut batch = Vec::new();
        for _ in 0..1 + r.below(24) {
            let k = key(&mut r);
            n += 1;
            let v = value(&mut r, n);
            let op = match r.below(10) {
                0..=5 => 0u8,
                6 | 7 => 1,
                _ => 2,
            };
            match op {
                0 => db.append(&k, &v),
                1 => db.put(&k, &v),
                _ => db.delete(&k),
            }
            batch.push((op, k, v));
        }
        if r.below(4) == 0 {
            let h = io("reader", db.reader()).map_err(at)?;
            check("a handle beside a staged batch", &h, &model, &mut r).map_err(at)?;
        }
        if r.below(8) == 0 {
            io("rollback", db.rollback()).map_err(at)?;
        } else {
            io("commit", db.commit()).map_err(at)?;
            apply(&mut model, &batch);
        }
        check("the writer", &db, &model, &mut r).map_err(at)?;
        let (partitions, level0) = db.levels();
        seen.partitions = seen.partitions.max(partitions);
        seen.level0 = seen.level0.max(level0);
        match r.below(40) {
            // A snapshot held while later batches commit.
            0..=2 => {
                let h = io("reader", db.reader()).map_err(at)?;
                h.snapshot();
                let held = model.clone();
                for _ in 0..1 + r.below(3) {
                    let k = key(&mut r);
                    n += 1;
                    let v = value(&mut r, n);
                    db.append(&k, &v);
                    io("commit", db.commit()).map_err(at)?;
                    apply(&mut model, &[(0, k, v)]);
                }
                check("a snapshot", &h, &held, &mut r).map_err(at)?;
                h.release();
                check("a released snapshot", &h, &model, &mut r).map_err(at)?;
            }
            3 => io("flush", db.flush()).map_err(at)?,
            // A checkpoint, opened beside the store and read.
            // Under a cipher a checkpoint is refused: it would write the
            // store out as it is read.
            4 if cfg!(feature = "cipher") => {
                let cp = dir.with_extension("cp");
                if db.checkpoint(&cp).is_ok() {
                    return Err(at(Wrong("a checkpoint of a store under a cipher".into())));
                }
                let _ = std::fs::remove_dir_all(&cp);
            }
            4 => {
                let cp = dir.with_extension("cp");
                let _ = std::fs::remove_dir_all(&cp);
                io("checkpoint", db.checkpoint(&cp)).map_err(at)?;
                let other = io("open the checkpoint", Db::open(&cp, options(seed))).map_err(at)?;
                check("the checkpoint", &other, &model, &mut r).map_err(at)?;
                io("close the checkpoint", other.close()).map_err(at)?;
                let _ = std::fs::remove_dir_all(&cp);
            }
            // A close and an open.
            5 | 6 => {
                io("close", db.close()).map_err(at)?;
                db = io("open", Db::open(dir, options(seed))).map_err(at)?;
                check("the store reopened", &db, &model, &mut r).map_err(at)?;
            }
            _ => {}
        }
    }
    io("close", db.close())?;
    let _ = std::fs::remove_dir_all(dir);
    Ok(())
}

fn main() {
    // The profile is a dependant's release build: this package's holds for
    // the engine it links.
    let wraps = std::panic::catch_unwind(|| {
        std::hint::black_box(u8::MAX) + std::hint::black_box(1)
    });
    if cfg!(debug_assertions) || wraps.is_err() {
        eprintln!(
            "ships: built with debug assertions or overflow checks, which a dependant's \
             release build has not"
        );
        std::process::exit(2);
    }
    let args: Vec<u64> = std::env::args()
        .skip(1)
        .filter_map(|a| a.parse().ok())
        .collect();
    let from = args.first().copied().unwrap_or(0);
    let to = args.get(1).copied().unwrap_or(from + 16);
    let steps = args.get(2).copied().unwrap_or(400);
    let tmp = std::env::var_os("TMPDIR").map_or_else(std::env::temp_dir, PathBuf::from);
    let dir = tmp.join(format!("supdb-ships-{}", std::process::id()));
    let mut seen = Seen::default();
    for seed in from..to {
        if let Err(Wrong(w)) = run(seed, steps, &dir, &mut seen) {
            eprintln!("ships: seed {seed}: {w}");
            let _ = std::fs::remove_dir_all(&dir);
            std::process::exit(1);
        }
    }
    // The premise, asserted: a run of the small seal's seeds that never
    // partitioned or never left a piece at level 0 read none of the paths
    // the seeds are drawn to read.
    if to > from + 1 && (seen.partitions == 0 || seen.level0 == 0) {
        eprintln!(
            "ships: premise: the runs held at most {} partitions and {} level-0 pieces; no \
             seal or merge came inside them",
            seen.partitions, seen.level0
        );
        std::process::exit(1);
    }
    println!(
        "ships: seeds {from}..{to}, {steps} steps each, every read as the model has it ({}; \
         at most {} partitions and {} level-0 pieces)",
        if cfg!(feature = "cipher") {
            "under a cipher"
        } else {
            "in the clear"
        },
        seen.partitions,
        seen.level0
    );
}
