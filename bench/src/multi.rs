//! Keys of several values: what the store is named for, and what no other
//! workload of the suite writes or reads.
//!
//! A store of `size` values over `size / 8` keys, each key given its
//! values one round at a time, a round a pass over the keys in an order of
//! its own, committed in the plan's batches, so a key's values land in
//! different commits as a log's entries for one subject do; then point
//! reads of a key's every value. supdb appends a value to its key
//! (`Engine::appends`) and reads a key's values with one read; an engine
//! of one value a key is given each value under a key of its own, the key
//! and the value's round as four bytes, big-endian, after it, so a key's
//! values are adjacent, and reads a key's values by a scan of as many
//! entries from its first; or, where the engine has a form of its own for
//! such keys and it read faster in this shape (`engines::multimap_form`),
//! in that form: LMDB's `MDB_DUPSORT` duplicates.
//!
//! The held-out workload (`HELDOUT`) is the same machinery over a shape
//! nothing else in the suite has: random ids for keys, one to sixteen
//! values a key, and values of 8 bytes to 4 KiB drawn log-uniformly, so
//! some lie inline and some in value blocks. It is kept out of every
//! pairing and every row but a release's (`Passes::heldout`), so a default
//! chosen on the rest is read once on a shape it was not chosen on.

use crate::engines::{Batch, Engine};
use crate::hist::Hist;
use crate::run::now;
use crate::workload::{
    mix64, KeyDist, KeyGen, KeyMap, KeyShape, Payload, Permutation, Rng, KEY_MAX,
};

/// The workload of keys of several values, in every row.
pub const MULTI_WORKLOAD: &str = "multi";
/// The held-out workload, in a release's row alone.
pub const HELDOUT_WORKLOAD: &str = "heldout";

/// How many values each key holds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Values {
    /// Every key the same count.
    Each(u32),
    /// Each key a count drawn from one to this, as a function of the key.
    UpTo(u32),
}

/// How long each value is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sizes {
    /// Every value the same length.
    Each(usize),
    /// Each value a length drawn log-uniformly between the two, as a
    /// function of its key and round.
    LogUniform(usize, usize),
}

/// A workload of keys of several values: its counts, lengths and keys.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub values: Values,
    pub sizes: Sizes,
    /// The keys' shape; `None` for the plan's.
    pub keys: Option<KeyShape>,
    pub salt: u64,
}

/// The roster's workload: eight values a key of the plan's length.
pub fn multi(value_size: usize) -> Shape {
    Shape {
        values: Values::Each(8),
        sizes: Sizes::Each(value_size),
        keys: None,
        salt: 0x3E17,
    }
}

/// The held-out workload's shape.
pub const HELDOUT: Shape = Shape {
    values: Values::UpTo(16),
    sizes: Sizes::LogUniform(8, 4096),
    keys: Some(KeyShape::Ids),
    salt: 0x4E1D,
};

impl Shape {
    /// The most values a key holds.
    fn most(&self) -> u32 {
        match self.values {
            Values::Each(n) | Values::UpTo(n) => n,
        }
    }

    /// The longest value.
    fn longest(&self) -> usize {
        match self.sizes {
            Sizes::Each(n) => n,
            Sizes::LogUniform(_, hi) => hi,
        }
    }

    /// The keys a store of `size` values has: as many as gives it `size`
    /// values at the mean count, at least one.
    pub fn keys_for(&self, size: u64) -> u64 {
        let mean2 = match self.values {
            Values::Each(n) => 2 * n as u64,
            Values::UpTo(n) => n as u64 + 1,
        };
        (size * 2 / mean2).max(1)
    }

    /// Key `k`'s count of values.
    pub fn count(&self, k: u64) -> u32 {
        match self.values {
            Values::Each(n) => n,
            Values::UpTo(n) => 1 + (mix64(k ^ self.salt) % n as u64) as u32,
        }
    }

    /// The length of key `k`'s value of round `r`.
    pub fn size(&self, k: u64, r: u32) -> usize {
        match self.sizes {
            Sizes::Each(n) => n,
            Sizes::LogUniform(lo, hi) => {
                let u = (mix64(k.wrapping_mul(0x9E37_79B9) ^ ((r as u64) << 48) ^ !self.salt) >> 11)
                    as f64
                    / (1u64 << 53) as f64;
                let len = (lo as f64) * (hi as f64 / lo as f64).powf(u);
                (len as usize).clamp(lo, hi)
            }
        }
    }

    /// The mean length of a value, for an engine that sizes itself to the
    /// store it is about to hold (`engines::Sizing`).
    pub fn mean_size(&self) -> u64 {
        match self.sizes {
            Sizes::Each(n) => n as u64,
            Sizes::LogUniform(lo, hi) => ((hi - lo) as f64 / (hi as f64 / lo as f64).ln()) as u64,
        }
    }

    /// The bytes key `k`'s values hold together.
    pub fn bytes_of(&self, k: u64) -> u64 {
        (0..self.count(k)).map(|r| self.size(k, r) as u64).sum()
    }
}

/// What a workload of keys of several values measured.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Multi {
    /// Values appended a second, the closing sync inside the window.
    pub appends_s: f64,
    /// Keys read whole a second.
    pub reads_s: f64,
    /// The p99 of a key's read, microseconds.
    pub read_p99_us: f64,
}

/// A key's bytes at its shape's width, and for an engine of one value a key
/// the round's four bytes after them: the length written into `buf`.
fn key_of(km: &KeyMap, k: u64, r: Option<u32>, buf: &mut [u8; COMPOSITE_MAX]) -> usize {
    let w = km.width();
    match w {
        16 => km.key_into::<16>(k, buf.first_chunk_mut().expect("sixteen bytes")),
        KEY_MAX => km.key_into::<KEY_MAX>(k, buf.first_chunk_mut().expect("the long keys")),
        w => unreachable!("no key shape is {w} bytes"),
    }
    match r {
        Some(r) => {
            buf[w..w + 4].copy_from_slice(&r.to_be_bytes());
            w + 4
        }
        None => w,
    }
}

/// The longest key `key_of` writes: the long keys and a round.
const COMPOSITE_MAX: usize = KEY_MAX + 4;

/// How a store holds the keys of several values its appends gave it
/// (`append`), which its reads follow (`read`): appended to a key the
/// engine keeps whole, in a comparator's own form for them, or else each
/// value under the key and its round.
#[derive(Clone, Copy, Debug)]
pub struct Form {
    native: bool,
    own: bool,
}

/// The appends of `shape` over a fresh store `e` of `size` values, in
/// rounds, the closing sync inside the window: the store's form, the
/// values appended and their seconds.
/// The plan gives the batch, the keys' shape where the shape names none,
/// and the values' compressibility.
pub fn append(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    plan: &crate::run::Plan,
    shape: &Shape,
    own_form: bool,
) -> Result<(Form, u64, f64), String> {
    let (batch, plan_keys, compress) = (plan.batch, plan.keys, plan.compress);
    let native = e.appends();
    let can_scan = e.features().ordered_scan;
    // A comparator's own form for keys of several values, where the
    // suite chose it for the arm (`own_form`, `engines::multimap_form`):
    // LMDB's duplicates, RocksDB's prefix seek.
    let own = !native && own_form && e.multimap(shape.longest())?;
    let rounds = !native && (!own || e.multimap_rounds());
    if !native && !own && !can_scan {
        return Err(format!(
            "{arm}: an engine of one value a key with no ordered scan and no form of its own \
             cannot read a key's several values"
        ));
    }
    let keys = shape.keys_for(size);
    let km = KeyMap::new(shape.keys.unwrap_or(plan_keys), keys);
    let payload = Payload::new(shape.longest(), compress, shape.salt);
    let mut vrng = Rng::new(shape.salt ^ 0xA11);
    let mut buf = Batch::with_capacity(batch, shape.longest());
    let mut kb = [0u8; COMPOSITE_MAX];
    let mut values = 0u64;
    debug_assert!(shape.most() <= 256, "a round is marked in one byte");
    crate::duet::meet();
    let t = now();
    for r in 0..shape.most() {
        let perm = Permutation::new(keys, shape.salt ^ ((r as u64 + 1) << 20));
        for i in 0..keys {
            let k = perm.at(i);
            if shape.count(k) <= r {
                continue;
            }
            let n = key_of(&km, k, rounds.then_some(r), &mut kb);
            // Its last byte the round's: two draws of the pool can be the
            // same bytes, and an engine that keeps a key's values as a set
            // (LMDB's duplicates) keeps one of two equal values, so a key
            // is never given two. The last and not the first, since LMDB
            // keeps a key's values sorted: a round in the first byte would
            // give it every key's values in order, an append at the end,
            // where the draws give them in an order of their own.
            buf.push_marked(
                &kb[..n],
                &payload.get(&mut vrng)[..shape.size(k, r)],
                r as u8,
            );
            values += 1;
            if buf.len() == batch {
                buf.flush(e)?;
            }
        }
    }
    buf.flush(e)?;
    e.sync()?;
    let append_s = t.elapsed().as_secs_f64();
    Ok((Form { native, own }, values, append_s))
}

/// `reads` point reads of a key's every value over the store `append`
/// left in `form`, and on to `min` seconds (`run::stretch`), the bytes read
/// held to what the keys were given: the reads made, their seconds and,
/// where `clocked`, the p99 of a read in microseconds. A pass for the rate
/// is not clocked, since a clock on either side of a read is in the rate.
#[allow(clippy::too_many_arguments)]
pub fn read(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    reads: u64,
    plan: &crate::run::Plan,
    shape: &Shape,
    form: Form,
    clocked: bool,
    min: f64,
) -> Result<(u64, f64, f64), String> {
    let Form { native, own } = form;
    let keys = shape.keys_for(size);
    let km = KeyMap::new(shape.keys.unwrap_or(plan.keys), keys);
    let mut kb = [0u8; COMPOSITE_MAX];
    let seed = shape.salt ^ if clocked { 0x7A11 } else { 0x2EAD };
    let mut g = KeyGen::new(KeyDist::Uniform, keys, seed);
    let mut h = Hist::new();
    let mut got = 0u64;
    let mut one = |k: u64| -> Result<u64, String> {
        let bytes = if native {
            let n = key_of(&km, k, None, &mut kb);
            e.get(&kb[..n])?
        } else if own {
            let n = key_of(&km, k, None, &mut kb);
            e.read_all(&kb[..n])?
        } else {
            let n = key_of(&km, k, Some(0), &mut kb);
            e.range(&kb[..n], shape.count(k) as usize)?
        };
        Ok(bytes as u64)
    };
    // The appends of a duet's two sides end apart.
    crate::duet::meet();
    let t = now();
    let mono = || { let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 }; unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) }; t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64 };
    let want_ticks = !clocked && std::env::var_os("MARKS").is_some();
    let mut ticks: Vec<u64> = Vec::with_capacity(1 << 20);
    let usage = |who: i32| { let mut u: libc::rusage = unsafe { std::mem::zeroed() }; unsafe { libc::getrusage(who, &mut u) }; [u.ru_minflt as u64, (u.ru_utime.tv_sec + u.ru_stime.tv_sec) as u64 * 1_000_000 + (u.ru_utime.tv_usec + u.ru_stime.tv_usec) as u64, u.ru_stime.tv_sec as u64 * 1_000_000 + u.ru_stime.tv_usec as u64] };
    let (th0, pr0) = (usage(libc::RUSAGE_THREAD), usage(libc::RUSAGE_SELF));
    if want_ticks { ticks.push(mono()); }
    let mut nth = 0u64;
    let reads = crate::run::stretch(t, reads, min, |_, more| {
        if clocked {
            for _ in 0..more {
                let k = g.next();
                let t0 = now();
                let bytes = one(k)?;
                h.record(t0.elapsed().as_nanos() as u64);
                got += bytes;
            }
        } else {
            for _ in 0..more {
                got += one(g.next())?;
                nth += 1;
                if want_ticks && nth % 128 == 0 { ticks.push(mono()); }
            }
        }
        Ok(())
    })?;
    let read_s = t.elapsed().as_secs_f64();
    if want_ticks {
        let (th, pr) = (usage(libc::RUSAGE_THREAD), usage(libc::RUSAGE_SELF));
        eprintln!("usage {} {} {} {} {}", th[0] - th0[0], th[1] - th0[1], th[2] - th0[2], pr[0] - pr0[0], pr[1] - pr0[1]);
    }
    if want_ticks { eprintln!("ticks {arm} {size} {}", ticks.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(" ")); }
    // What the reads should have handed back, from the same draws again,
    // outside the clock.
    let mut g = KeyGen::new(KeyDist::Uniform, keys, seed);
    let want: u64 = (0..reads).map(|_| shape.bytes_of(g.next())).sum();
    if got != want {
        return Err(format!(
            "{arm} at {size}: reads of keys of several values handed back {got} bytes \
             where the keys were given {want}; a read of another store is not a measurement"
        ));
    }
    Ok((reads, read_s, h.percentile(99.0) as f64 / 1e3))
}

/// Run `shape` over a fresh store `e` of `size` values: the appends in
/// rounds (`append`), then `reads` point reads of a key's every value and
/// on to the plan's minimum (`read`).
pub fn run(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    reads: u64,
    plan: &crate::run::Plan,
    shape: &Shape,
    own_form: bool,
) -> Result<Multi, String> {
    let (form, values, append_s) = append(e, arm, size, plan, shape, own_form)?;
    let min = plan.min_pass_secs;
    let (made, read_s, _) = read(e, arm, size, reads, plan, shape, form, false, min)?;
    let (_, _, p99) = read(e, arm, size, reads, plan, shape, form, true, min)?;
    Ok(Multi {
        appends_s: values as f64 / append_s,
        reads_s: made as f64 / read_s,
        read_p99_us: p99,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plan of the suite's keys and values, in batches of a hundred.
    /// LMDB's map for a workload's store holds the workload's records:
    /// the held-out store of hundreds of bytes a value fits the map its
    /// records size, at a scale where no gigabyte's floor hides it, and
    /// does not fit one sized for the plan's hundred-byte values.
    #[cfg(feature = "lmdb")]
    #[test]
    fn lmdbs_map_holds_the_workloads_records() {
        use crate::run::{lmdb_map_bytes, shape_record};
        let root =
            std::env::temp_dir().join(format!("supdb-bench-multimap-{}", std::process::id()));
        let p = plan();
        let size = 4_000;
        let record = shape_record(&p, &HELDOUT);
        assert!(record > 600, "{record}");
        for (map, fits) in [
            (lmdb_map_bytes(size, record), true),
            (lmdb_map_bytes(size, p.keys.key_len() + p.value_size), false),
        ] {
            let _ = std::fs::remove_dir_all(&root);
            let mut e =
                // A multiple of every page size LMDB is built for here: 4 KiB
                // on x86 Linux, 16 KiB on Apple's ARM.
                crate::engines::Lmdb::create_bytes(&root, map.next_multiple_of(64 << 10) as usize)
                    .unwrap();
            let got = run(&mut e, "lmdb", size, 300, &p, &HELDOUT, false);
            assert_eq!(got.is_ok(), fits, "a map of {map} bytes: {got:?}");
        }
        // At the scale a row runs, the held-out map's bytes a value are
        // more than the 1,078 its store was measured at, where the plan's
        // records gave 859.
        let at = 10_000_000;
        let pass = crate::run::lmdb_map_gb(at, p.keys.key_len() + p.value_size);
        let gb = crate::run::workload_map_gb(pass, at, &p, &HELDOUT);
        assert!((gb << 30) as u64 / at > 1_078, "{gb} GiB");
        assert_eq!(crate::run::workload_map_gb(pass, at, &p, &multi(100)), pass);
        assert!((crate::run::lmdb_map_gb(at, 116) << 30) as u64 / at < 1_078);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Its reads are their count alone, no minimum stretching them
    /// (`run::stretch`), so that a read's bytes are held to the count's.
    fn plan() -> crate::run::Plan {
        let mut p = crate::run::Plan::new(crate::Scale::Quick, vec![], 4_000, 4);
        p.batch = 100;
        p.min_pass_secs = 0.0;
        p
    }

    /// Both shapes over an engine that appends (supdb) and two of one
    /// value a key, one with an ordered scan (LMDB, RocksDB): every read
    /// hands back every byte its key was given, which `run` holds, and
    /// the counts are of the store's values and keys.
    #[test]
    fn keys_of_several_values_read_back_whole_on_every_engine() {
        let root = std::env::temp_dir().join(format!("supdb-bench-multi-{}", std::process::id()));
        let arms: &[&str] = if cfg!(feature = "lmdb") {
            &["supdb", "lmdb", "rocksdb-tuned"]
        } else {
            &["supdb", "rocksdb-tuned"]
        };
        for &arm in arms {
            for shape in [multi(100), HELDOUT] {
                // Each comparator in its own form for these keys and in the
                // composite one.
                for own in [false, arm != "supdb"] {
                    let dir = root.join(arm);
                    let _ = std::fs::remove_dir_all(&dir);
                    std::fs::create_dir_all(&dir).unwrap();
                    let sizing = crate::engines::Sizing {
                        prefix: if own { 16 } else { 0 },
                        ..crate::engines::Sizing::map(1)
                    };
                    let mut e = crate::engines::open_sized(arm, &dir, &sizing).unwrap();
                    assert_eq!(e.appends(), arm == "supdb", "{arm}");
                    let c0 = crate::run::CLOCK_READS.with(|c| c.get());
                    let got = run(e.as_mut(), arm, 4_000, 300, &plan(), &shape, own)
                        .unwrap_or_else(|e| panic!("{arm} own {own}: {e}"));
                    // The starts of the appends, of the rate's pass and of
                    // the pass that times each of its three hundred reads:
                    // no read of the rate's has a clock beside it.
                    let clocks = crate::run::CLOCK_READS.with(|c| c.get()) - c0;
                    assert_eq!(clocks, 3 + 300, "{arm}");
                    assert!(got.appends_s > 0.0 && got.reads_s > 0.0 && got.read_p99_us > 0.0);
                    // The form taken: LMDB's duplicates hold the hundred
                    // bytes and not the held-out values' 4 KiB.
                    if own {
                        let took = e.multimap(shape.longest()).unwrap();
                        assert_eq!(took, arm != "lmdb" || shape == multi(100), "{arm}");
                    }
                    drop(e);
                }
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An engine of one value a key whose reads hand back less than its keys
    /// were given, or more, is held to what they were given, and refused
    /// with the bytes named.
    #[cfg(feature = "lmdb")]
    #[test]
    fn a_read_of_several_values_that_comes_back_short_is_refused() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-multi-short-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // Values appended to an engine of one value a key under the key
        // alone: each round replaces the last, and a key reads back one
        // value where it was given eight.
        // Its reads handed back `.1` times over: a read too long is as
        // much another store's as one too short.
        struct OneValue(Box<dyn Engine>, usize);
        impl Engine for OneValue {
            fn name(&self) -> &'static str {
                "one-value"
            }
            fn features(&self) -> crate::engines::Features {
                self.0.features()
            }
            fn appends(&self) -> bool {
                true
            }
            fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> crate::engines::Res<()> {
                self.0.write_batch(items)
            }
            fn get(&mut self, key: &[u8]) -> crate::engines::Res<usize> {
                Ok(self.0.get(key)? * self.1)
            }
            fn range(&mut self, from: &[u8], n: usize) -> crate::engines::Res<usize> {
                self.0.range(from, n)
            }
            fn sync(&mut self) -> crate::engines::Res<()> {
                self.0.sync()
            }
            fn size_bytes(&self) -> u64 {
                0
            }
            fn thread_reader(&self) -> crate::engines::Res<crate::engines::ReaderOpener> {
                self.0.thread_reader()
            }
        }
        for (times, got) in [(1, 5_000), (16, 80_000)] {
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let mut e = OneValue(crate::engines::open("lmdb", &root, 1).unwrap(), times);
            let why = run(&mut e, "one-value", 800, 50, &plan(), &multi(100), false).unwrap_err();
            assert!(
                why.contains(&format!(
                    "handed back {got} bytes where the keys were given 40000"
                )),
                "{why}"
            );
            drop(e);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// No key is given two equal values, in either shape, at a size where
    /// two of a key's draws of the pool were once the same bytes (key
    /// 39669 of a million values): LMDB's duplicates keep one copy of an
    /// equal pair, and its reads came back a value short. And the mark
    /// leaves the values' order the draws': LMDB keeps a key's values
    /// sorted, and a round marked in the first byte gave it every key's
    /// values in order.
    #[test]
    fn no_key_is_given_two_equal_values() {
        use std::collections::HashMap;
        use std::hash::{Hash, Hasher};
        // Each value's hash and its first eight bytes, in the order given.
        #[derive(Default)]
        struct Given(HashMap<Vec<u8>, Vec<(u64, u64)>>);
        impl Engine for Given {
            fn name(&self) -> &'static str {
                "given"
            }
            fn features(&self) -> crate::engines::Features {
                crate::engines::Features {
                    durable_commit: false,
                    transactions: false,
                    checksums: false,
                    reopen_for_write: false,
                    read_your_writes: true,
                    ordered_scan: true,
                    write_calls: true,
                }
            }
            fn appends(&self) -> bool {
                true
            }
            fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> crate::engines::Res<()> {
                for (k, v) in items {
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    v.hash(&mut h);
                    let mut head = [0u8; 8];
                    head.copy_from_slice(&v[..8]);
                    let head = u64::from_be_bytes(head);
                    self.0
                        .entry(k.to_vec())
                        .or_default()
                        .push((h.finish(), head));
                }
                Ok(())
            }
            fn get(&mut self, _: &[u8]) -> crate::engines::Res<usize> {
                Ok(0)
            }
            fn range(&mut self, _: &[u8], _: usize) -> crate::engines::Res<usize> {
                Ok(0)
            }
            fn sync(&mut self) -> crate::engines::Res<()> {
                Ok(())
            }
            fn size_bytes(&self) -> u64 {
                0
            }
            fn thread_reader(&self) -> crate::engines::Res<crate::engines::ReaderOpener> {
                Err("no readers".into())
            }
        }
        for (shape, size) in [(multi(100), 1_000_000), (HELDOUT, 1_000_000)] {
            let mut e = Given::default();
            let (_, values, _) = append(&mut e, "given", size, &plan(), &shape, false).unwrap();
            let (mut seen, mut several, mut in_order) = (0u64, 0u64, 0u64);
            for (k, vs) in &e.0 {
                let mut hashes: Vec<u64> = vs.iter().map(|v| v.0).collect();
                hashes.sort_unstable();
                hashes.dedup();
                assert_eq!(
                    hashes.len(),
                    vs.len(),
                    "{shape:?}: key {k:?} given equal values"
                );
                seen += vs.len() as u64;
                if vs.len() > 1 {
                    several += 1;
                    in_order += vs.windows(2).all(|w| w[0].1 <= w[1].1) as u64;
                }
            }
            assert_eq!(seen, values, "{shape:?}");
            // In the draws' order, a key of eight values is given them
            // sorted once in 8! and the held-out keys of several values one
            // in about twenty.
            assert!(
                in_order * 10 < several,
                "{shape:?}: {in_order} of {several} keys given their values sorted"
            );
        }
    }

    /// The roster's shape gives every key eight values of the plan's
    /// length and a store of `size` values; the held-out one counts from
    /// one to sixteen and lengths from 8 bytes to 4 KiB, both reached and
    /// neither passed, over a store of about `size` values.
    #[test]
    fn the_shapes_hold_their_counts_and_lengths() {
        let m = multi(100);
        assert_eq!(m.keys_for(80_000), 10_000);
        assert!((0..1000).all(|k| m.count(k) == 8 && m.size(k, 3) == 100));
        assert_eq!(m.bytes_of(7), 800);
        let h = HELDOUT;
        let keys = h.keys_for(85_000);
        assert_eq!(keys, 10_000);
        let counts: Vec<u32> = (0..keys).map(|k| h.count(k)).collect();
        assert_eq!(*counts.iter().min().unwrap(), 1);
        assert_eq!(*counts.iter().max().unwrap(), 16);
        let total: u64 = counts.iter().map(|&c| c as u64).sum();
        assert!((80_000..90_000).contains(&total), "{total}");
        let sizes: Vec<usize> = (0..keys)
            .flat_map(|k| (0..h.count(k)).map(move |r| h.size(k, r)))
            .collect();
        assert!(sizes.iter().all(|&s| (8..=4096).contains(&s)));
        assert!(sizes.iter().any(|&s| s < 16) && sizes.iter().any(|&s| s > 3000));
        // Past the engine's inline bound and under it, both.
        assert!(sizes.iter().any(|&s| s > 256) && sizes.iter().any(|&s| s <= 256));
    }
}
