//! Every documented option at the ends of what it may be: a store lives a
//! whole life under it -- made, loaded, frozen, sealed, merged, reopened,
//! checkpointed, read in the raw form and in the compact one, in the clear
//! and under a cipher -- and answers as a model of it does at every step.
//!
//! The options are read from the structs' own source, so one added is
//! lived under the day it is documented: a number at the least and the
//! most the store says it may be (`Options::numbers`), a switch both ways,
//! and any other by the values `values` gives it, where one with none
//! fails.
//!
//! `SUPDB_OPTIONS=FROM..TO` runs those seeds in place of the few the gate
//! runs, each a life under several options drawn at once, and opened again
//! under others:
//!
//! ```text
//! SUPDB_OPTIONS=100..400 cargo test --profile checked --features cipher --test options
//! ```

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;
use supdb::{
    Atomicity, BackgroundIo, Db, KeyCheck, Options, ReadAdvice, Reader, SyncPolicy, Upkeep, ZPages,
};

mod common;
use common::{kv, scratch, vf};

type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;
/// An option at a value: what it is, for a failure's words, and the set.
type Value = (String, Box<dyn Fn(&mut Options) + Sync>);

/// The documented fields of `name` in `source`, each with its type.
fn documented(source: &str, name: &str) -> Vec<(String, String)> {
    let head = format!("\npub struct {name} {{\n");
    let body = source.split_once(&head).expect("the struct").1;
    let body = body.split_once("\n}\n").expect("its end").0;
    let (mut out, mut hidden) = (Vec::new(), false);
    for l in body.lines().map(str::trim) {
        if l == "#[doc(hidden)]" {
            hidden = true;
        } else if let Some((field, of)) = l.strip_prefix("pub ").and_then(|l| l.split_once(": ")) {
            if !std::mem::take(&mut hidden) {
                out.push((field.to_string(), of.trim_end_matches(',').to_string()));
            }
        }
    }
    out
}

/// `name` at each of `to`, by `set`.
fn each<T: std::fmt::Debug + Copy + Sync + 'static>(
    name: &str,
    to: &[T],
    set: fn(&mut Options, T),
) -> Vec<Value> {
    let of = |&to: &T| -> Value { (format!("{name} = {to:?}"), Box::new(move |o| set(o, to))) };
    to.iter().map(of).collect()
}

/// The options that are the life's to say: how the store is kept, and the
/// seed its segments are keyed by, which the store draws.
const LIFES: [&str; 3] = ["encryption", "segment", "segment.seed"];

/// The policy `sync`, and commits kept whole under one that logs: of two draws
/// that no store takes together the later holds.
fn synced(o: &mut Options, sync: SyncPolicy) {
    o.sync = sync;
    if sync != SyncPolicy::Unlogged {
        o.atomicity = Atomicity::Batch;
    }
}

/// The values an option is lived under besides its bounds as a number.
#[rustfmt::skip]
fn values(name: &str) -> Vec<Value> {
    use {BackgroundIo as Io, ReadAdvice as Advice, SyncPolicy as Sync};
    match name {
        "sync" => each(name, &[Sync::EveryN(1), Sync::EveryN(u32::MAX), Sync::Explicit, Sync::Unlogged], synced),
        // Writes seen one by one are of a store that logs none.
        "atomicity" => each(name, &[Atomicity::Batch, Atomicity::Write], |o, v| {
            (o.sync, o.atomicity) = (Sync::Unlogged, v)
        }),
        "key_check" => each(name, &[KeyCheck::AtOpen, KeyCheck::AtFirstRead, KeyCheck::Never], |o, v| o.key_check = v),
        "memory_budget" => each(name, &[None], |o, v| o.memory_budget = v),
        "partition_on_flush" => each(name, &[true, false], |o, v| o.partition_on_flush = v),
        "background_io" => each(name, &[Io::Normal, Io::Low], |o, v| o.background_io = v),
        "zpages" => each(name, &[ZPages::Off, ZPages::Always, ZPages::Auto], |o, v| o.zpages = v),
        "partition_bytes" => each(name, &[None], |o, v| o.partition_bytes = v),
        "read_advice" => each(name, &[Advice::Normal, Advice::Random, Advice::Adaptive], |o, v| o.read_advice = v),
        "scan_block_cache" => each(name, &[true, false], |o, v| o.scan_block_cache = v),
        "upkeep" => {
            let levels = [0, 1, 2, u8::MAX].map(Upkeep::Background);
            each(name, &[&[Upkeep::Inline], &levels[..]].concat(), |o, v| o.upkeep = v)
        }
        // A hold is of a log a commit does not sync.
        "wal_hold_bytes" => each(name, &[0, 4 << 10, usize::MAX], |o, v| {
            synced(o, Sync::Explicit);
            o.wal_hold_bytes = v
        }),
        // The table of the writes that are seen one by one.
        "shared_table_bytes" => each(name, &[1, 64 << 10, 4 << 20], |o, v| {
            (o.sync, o.atomicity, o.shared_table_bytes) = (Sync::Unlogged, Atomicity::Write, v)
        }),
        "shared_index_slots" => each(name, &[1, 1 << 10, 1 << 16], |o, v| {
            (o.sync, o.atomicity, o.shared_index_slots) = (Sync::Unlogged, Atomicity::Write, v)
        }),
        // Between the ends of these, a size the life passes many times.
        "scan_cache_bytes" => each(name, &[16 << 10], |o, v| o.scan_cache_bytes = v),
        "seal_sync_every" => each(name, &[8 << 10], |o, v| o.seal_sync_every = v),
        "segment.sync_ahead" => each(name, &[8 << 10], |o, v| o.segment.sync_ahead = v),
        "segment.checksums" => each(name, &[true, false], |o, v| o.segment.checksums = v),
        "segment.parallel_index" => each(name, &[true, false], |o, v| o.segment.parallel_index = v),
        "segment.compact_records" => each(name, &[true, false], |o, v| o.segment.compact_records = v),
        _ => Vec::new(),
    }
}

/// Every documented option at every value it is lived under.
fn all() -> Vec<Value> {
    let mut fields = documented(include_str!("../src/db/options.rs"), "Options");
    let seg = documented(
        include_str!("../src/db/segment_writer.rs"),
        "SegmentOptions",
    );
    fields.extend(seg.into_iter().map(|(f, of)| (format!("segment.{f}"), of)));
    assert!(fields.len() > 20, "the premise: {fields:?}");
    let mut out = Vec::new();
    for (name, of) in fields {
        let had = out.len();
        out.extend(values(&name));
        for (number, least, most) in Options::numbers().filter(|n| n.0 == name) {
            for to in [least, most] {
                let set = move |o: &mut Options| o.set_number(number, to);
                out.push((format!("{number} = {to}"), Box::new(set)));
            }
        }
        assert!(
            LIFES.contains(&&*name) || out.len() > had,
            "{name}: {of} is lived under no value"
        );
    }
    out
}

/// A generator of the seed's own.
struct Draw(u64);

impl Draw {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}

/// How a life's store is kept.
#[derive(Clone, Copy)]
struct Kept {
    cipher: bool,
    one_file: bool,
}

/// The shape every life starts from, whose tables, partitions and merges
/// are small enough that a few hundred keys go through all of them, then
/// the options lived under.
fn shaped(kept: Kept, under: &[&Value]) -> Options {
    let mut o = Options {
        seal_bytes: 24 << 10,
        partition_bytes: Some(24 << 10),
        l0_trigger: 2,
        zpages_min_bytes: 0,
        ..common::options()
    };
    o.one_file |= kept.one_file;
    #[cfg(all(feature = "cipher", target_os = "linux"))]
    if kept.cipher {
        let master = common::Gcm::new(&[7; 32]);
        o.encryption = supdb::Encryption::Cipher(supdb::StoreCipher::new(master, common::Gcm::new));
    }
    for (_, set) in under {
        set(&mut o);
    }
    o
}

struct Life {
    draw: Draw,
    model: Model,
    /// What the life is lived under, for a failure's words.
    name: String,
    /// The most bytes a value has: a partition with one past what a record
    /// holds inline takes no compact form.
    longest: usize,
}

const KEYS: usize = 700;

impl Life {
    fn key(&mut self) -> Vec<u8> {
        match self.draw.below(KEYS) {
            0 => Vec::new(),
            1 => vec![0xff; 40],
            // One key in seven a prefix of others.
            i if i % 7 == 0 => format!("k{:02}", i / 7).into_bytes(),
            i => format!("k{:02}-{i:05}", i % 100).into_bytes(),
        }
    }

    fn said<T>(&self, step: &str, r: supdb::Result<T>) -> T {
        r.unwrap_or_else(|e| panic!("{}: {step}: {e}", self.name))
    }

    /// `n` writes in commits of up to twenty: puts for the most part, with
    /// appends, deletes, empty values and long ones among them.
    fn write(&mut self, db: &mut Db, n: usize) {
        for i in 0..n {
            let k = self.key();
            let len = match self.draw.below(30) {
                0 => 0,
                1 => self.longest,
                n => 4 * n,
            };
            let mut v = vec![self.draw.below(256) as u8; len];
            v.iter_mut().zip(&k).for_each(|(v, k)| *v ^= k);
            match self.draw.below(10) {
                0 => {
                    db.delete(&k);
                    self.model.remove(&k);
                }
                1 | 2 => {
                    db.append(&k, &v);
                    self.model.entry(k).or_default().push(v);
                }
                _ => {
                    db.put(&k, &v);
                    self.model.insert(k, vec![v]);
                }
            }
            if self.draw.below(20) == 0 || i + 1 == n {
                self.said("a commit", db.commit());
            }
        }
    }

    /// The store read whole by a scan, and by key and by range at a few
    /// dozen places, against the model.
    fn check(&mut self, step: &str, r: &Reader) {
        let mut got = Model::new();
        let mut each = |k: &[u8], v: &[u8]| got.entry(k.to_vec()).or_default().push(v.to_vec());
        self.said(step, r.scan(b"", usize::MAX, kv(&mut each)));
        if got != self.model {
            let keys = got.keys().chain(self.model.keys());
            let k = keys.filter(|k| got.get(*k) != self.model.get(*k)).min();
            let name = &self.name;
            panic!("{name}: {step}: the scan is wrong first at {k:02x?}");
        }
        for _ in 0..60 {
            let (a, b) = (self.key(), self.key());
            let mut got = Vec::new();
            let n = self.said(step, r.read_all(&a, vf(&mut |v| got.push(v.to_vec()))));
            let want = self.model.get(&a).cloned().unwrap_or_default();
            assert_eq!(
                (n as usize, &got),
                (want.len(), &want),
                "{}: {step}: {a:02x?}",
                self.name
            );
            let most = [1, 5, usize::MAX][self.draw.below(3)];
            let mut got = 0;
            self.said(step, r.scan_range(&a, &b, most, kv(&mut |_, _| got += 1)));
            let over = self.model.range(a.clone()..).take_while(|(k, _)| **k < b);
            let want: usize = over.take(most).map(|(_, vs)| vs.len()).sum();
            assert_eq!(
                got, want,
                "{}: {step}: {a:02x?} to {b:02x?}, {most}",
                self.name
            );
        }
    }

    /// The life whole: made and loaded, `under` one set of options, and
    /// opened again `then` under another.
    fn live(&mut self, kept: Kept, under: &[&Value], then: &[&Value], dir: &std::path::Path) {
        let mut db = self.said("the create", Db::create(dir, shaped(kept, under)));
        self.write(&mut db, 900);
        self.check("loaded", &db);
        self.said("the flush", db.flush());
        for _ in 0..3 {
            self.write(&mut db, 250);
            self.said("a seal", db.seal());
            self.write(&mut db, 30);
            self.check("over a seal", &db);
        }
        let held = self.said("a handle", db.reader());
        self.said("the settle", db.settle());
        self.check("settled", &held);
        self.said("the compact form", db.zpages_settle());
        // Built where the option alone says so, and the reads below are of
        // it.
        if let [(said, _)] = under {
            let c = db.zpage_counts();
            let built = c.builds;
            match said.as_str() {
                // A partition with a run past what a record holds inline, as
                // the appends to one key may come to, takes none.
                "zpages = Always" => assert!(
                    built > 0 || c.declined_block_backed >= c.partitions,
                    "{}: no compact form",
                    self.name
                ),
                "zpages = Off" => assert_eq!(built, 0, "{}", self.name),
                _ => {}
            }
        }
        self.check("in the compact form", &held);
        drop(held);
        self.write(&mut db, 120);
        self.said("the sync", db.sync());
        // Dropped, and not closed: the open replays the log.
        drop(db);
        let mut db = self.said("the open", Db::open(dir, shaped(kept, then)));
        self.check("opened", &db);
        self.write(&mut db, 300);
        self.said("the second flush", db.flush());
        // A checkpoint is of a store in the clear alone.
        if !kept.cipher {
            let copy = dir.with_extension("copy");
            self.said("the checkpoint", db.checkpoint(&copy));
            let of = self.said("the copy's open", Db::open(&copy, shaped(kept, then)));
            self.check("the checkpoint", &of);
            drop(of);
            let _ = std::fs::remove_dir_all(&copy);
        }
        self.write(&mut db, 40);
        self.check("beside its checkpoint", &db);
        self.said("the close", db.close());
        let db = self.said("the last open", Db::open(dir, shaped(kept, &[])));
        self.check("opened plain", &db);
    }
}

/// Each of `lives` lived, on as many threads as there are processors.
fn live_all(tag: &str, lives: &[(u64, Kept, Vec<&Value>, Vec<&Value>)]) {
    let (next, failed) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get());
    let work = || {
        while let Some((seed, kept, under, then)) = lives.get(next.fetch_add(1, Relaxed)) {
            let dir = scratch(&format!("options-{tag}-{seed}-{}", kept.cipher));
            let names = |of: &[&Value]| {
                of.iter()
                    .map(|v| v.0.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let (cipher, one) = (kept.cipher, kept.one_file);
            let name = format!(
                "seed {seed}, cipher {cipher}, one file {one}, {{{}}} then {{{}}}",
                names(under),
                names(then)
            );
            let mut life = Life {
                draw: Draw(*seed),
                model: Model::new(),
                name: name.clone(),
                longest: if name.contains("zpages = ") {
                    200
                } else {
                    3000
                },
            };
            let live = std::panic::AssertUnwindSafe(|| life.live(*kept, under, then, &dir));
            if std::panic::catch_unwind(live).is_err() {
                failed.lock().unwrap().push(name);
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    };
    std::thread::scope(|s| {
        for _ in 0..threads.min(lives.len()) {
            s.spawn(work);
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(
        failed.is_empty(),
        "{} of {}: {failed:#?}",
        failed.len(),
        lives.len()
    );
}

const CIPHERS: &[bool] = if cfg!(all(feature = "cipher", target_os = "linux")) {
    &[false, true]
} else {
    &[false]
};

/// Every documented option lives at every value `all` gives it, and the
/// store it leaves opens under the option again, each in the clear and
/// under a cipher, and in files or in one.
#[test]
fn a_store_lives_under_every_option_at_its_ends() {
    let all = all();
    let mut lives = Vec::new();
    for (i, v) in all.iter().enumerate() {
        for &cipher in CIPHERS {
            let one_file = (i % 2 == 0) == cipher;
            lives.push((i as u64, Kept { cipher, one_file }, vec![v], vec![v]));
        }
    }
    live_all("ends", &lives);
}

/// A store of `n` keys of a hundred bytes of value, out of order, flushed
/// under `opts`: its partitions.
fn partitions(name: &str, n: u64, opts: Options) -> usize {
    let dir = scratch(name);
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..n {
        let key = i.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        db.put(format!("{key:016x}").as_bytes(), &[i as u8; 100]);
        if i % 1000 == 0 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let mut keys = 0;
    let r = db.reader().unwrap();
    r.scan(b"", usize::MAX, kv(&mut |_, _| keys += 1)).unwrap();
    assert_eq!(keys, n);
    let (parts, pieces) = db.levels();
    assert_eq!(pieces, 0, "the premise: flushed into partitions");
    drop((r, db));
    let _ = std::fs::remove_dir_all(&dir);
    parts
}

/// The most a number may be, or the least.
fn end(of: &str, most: bool) -> u64 {
    let (_, least, greatest) = Options::numbers().find(|n| n.0 == of).expect(of);
    if most {
        greatest
    } else {
        least
    }
}

/// The largest run inline a store may ask for leaves its partitions the
/// size they are asked to be.
#[test]
fn the_largest_run_inline_leaves_the_partitions_their_size() {
    let mut o = Options {
        seal_bytes: 1 << 20,
        partition_bytes: Some(1 << 20),
        ..common::options()
    };
    o.set_number("inline_bytes", end("inline_bytes", true));
    let parts = partitions("options-inline", 40_000, o);
    assert!((2..20).contains(&parts), "{parts}");
}

/// The first partitioning of a store asked for partitions of the least size
/// is cut into no more of them than a process has mappings for.
#[test]
fn the_smallest_partitions_are_no_more_than_a_process_can_map() {
    let mut o = Options {
        partition_on_flush: true,
        ..common::options()
    };
    o.set_number("partition_bytes", end("partition_bytes", false));
    let parts = partitions("options-least", 60_000, o);
    assert!((1000..=4096).contains(&parts), "{parts}");
}

/// Lives under several options at once, and others at the open after:
/// a set a seed.
#[test]
fn a_store_lives_under_options_drawn_together() {
    let seeds = match std::env::var("SUPDB_OPTIONS") {
        Ok(s) => {
            let (from, to) = s.split_once("..").expect("SUPDB_OPTIONS=FROM..TO");
            from.parse().expect("a seed")..to.parse().expect("a seed")
        }
        Err(_) => 0..12,
    };
    let all = all();
    let lives: Vec<_> = seeds
        .map(|seed: u64| {
            let mut d = Draw(!seed);
            let kept = Kept {
                cipher: CIPHERS[d.below(CIPHERS.len())],
                one_file: d.below(2) == 0,
            };
            let mut set = || {
                // No option twice, whose second value alone would be lived.
                let option = |v: &Value| v.0.split(" = ").next().unwrap().to_string();
                let mut set: Vec<&Value> = Vec::new();
                for _ in 0..1 + d.below(4) {
                    let v = &all[d.below(all.len())];
                    if set.iter().all(|had| option(had) != option(v)) {
                        set.push(v);
                    }
                }
                set
            };
            (seed, kept, set(), set())
        })
        .collect();
    live_all("drawn", &lives);
}
