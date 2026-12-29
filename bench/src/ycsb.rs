//! YCSB's six core workloads as YCSB runs them (`ycsb1-A..F`): its keys,
//! its request distributions, its scan lengths, and one operation a call,
//! every write a commit of its own under the arm's guarantee. The other
//! mixes of the suite (`run::MIX100`, `run::MIX100S`) have YCSB's
//! proportions and commit a hundred writes at a time.
//!
//! From YCSB's `CoreWorkload` and its `workloads/workloada..f`:
//!
//! - A key is a hash of its number (`insertorder=hashed`, YCSB's
//!   `fnvhash64`), here as sixteen hex digits, so the keys are loaded, and
//!   inserted, in no order.
//! - A, B, C, E and F draw their keys from YCSB's scrambled Zipfian over
//!   the keys there are and those it expects to insert, a draw above the
//!   last inserted drawn again; D draws the latest inserted the most often.
//! - E scans from a key it draws, over a length uniform from one to a
//!   hundred.
//! - F's read-modify-write is a read and then an update of the same key.
//! - The store is loaded, A, B, C, F and D run on it in that order, and it
//!   is loaded again for E (YCSB's *Core Workloads*, the sequence it asks
//!   for).
//!
//! A record is one value of the row's size, where YCSB's default is ten
//! fields of a hundred bytes. Each workload makes as many operations as the
//! store was loaded with records, or as many as `BOUND_SECS` holds: a
//! durable commit is a sync of the device, and a count of them is the
//! device's time and not the engine's. The row records the operations made
//! and their seconds.

use crate::engines::{Batch, Engine};
use crate::run::now;
use crate::workload::{fnv64, id_key_into, KeyDist, KeyGen, Payload, Rng};
use crate::wrote::Wrote;

/// The workloads' prefix in a row, `ycsb1-A` and its kin: one operation a
/// commit.
pub const FAMILY: &str = "ycsb1";

/// One workload: its operations in a hundred, those these leave being
/// updates, and what it draws keys from.
#[derive(Clone, Copy)]
pub struct Mix {
    pub letter: char,
    read: u32,
    insert: u32,
    scan: u32,
    /// Read-modify-writes.
    rmw: u32,
    dist: KeyDist,
}

const fn mix(letter: char, ops: [u32; 5], dist: KeyDist) -> Mix {
    let [read, update, insert, scan, rmw] = ops;
    assert!(read + update + insert + scan + rmw == 100);
    Mix {
        letter,
        read,
        insert,
        scan,
        rmw,
        dist,
    }
}

/// The workloads by the store each runs on, in order.
pub const STORES: [&[Mix]; 2] = [
    &[
        mix('A', [50, 50, 0, 0, 0], KeyDist::Scrambled),
        mix('B', [95, 5, 0, 0, 0], KeyDist::Scrambled),
        mix('C', [100, 0, 0, 0, 0], KeyDist::Scrambled),
        mix('F', [50, 0, 0, 0, 50], KeyDist::Scrambled),
        mix('D', [95, 0, 5, 0, 0], KeyDist::Latest),
    ],
    &[mix('E', [0, 0, 5, 95, 0], KeyDist::Scrambled)],
];

impl Mix {
    /// Whether it needs an engine with an ordered scan.
    pub fn scans(&self) -> bool {
        self.scan > 0
    }
}

/// The longest scan (`maxscanlength`); the shortest is one entry.
pub const MAX_SCAN: u64 = 100;

/// The seconds a workload runs at most: some hundreds of commits where each
/// is a sync, and past the minimum a pass lasts (`run::MIN_PASS_SECS`).
pub const BOUND_SECS: f64 = 0.25;

/// The operations between two reads of the clock: a few syncs, where each
/// is a commit, and a share of a get too small to read where none is.
const CHECK_EVERY: u64 = 32;

/// The key of record `n`, YCSB's `buildKeyName` at the suite's width.
#[inline]
pub fn key_into(n: u64, buf: &mut [u8; 16]) {
    id_key_into(fnv64(n), buf);
}

/// The least hash of the last `MAX_SCAN` records of a store of `size`, in
/// key order: a scan from a record below it meets its whole length.
fn tail_of(size: u64) -> u64 {
    let mut hashes: Vec<u64> = (0..size).map(fnv64).collect();
    match (size as usize).checked_sub(MAX_SCAN as usize) {
        None => 0,
        Some(at) => *hashes.select_nth_unstable(at).1,
    }
}

/// A store loaded for the family.
pub struct Store<'a> {
    e: &'a mut dyn Engine,
    arm: &'a str,
    loaded: u64,
    payload: &'a Payload,
    /// The records inserted since the load, all committed.
    inserted: u64,
    /// `tail_of` the records loaded.
    tail: u64,
    /// What the workloads wrote.
    wrote: Wrote<'a>,
}

/// A workload's operations, and their seconds.
#[derive(Clone, Copy, Debug)]
pub struct Ran {
    pub ops: u64,
    pub secs: f64,
}

/// What a workload was handed back, against what the store holds.
#[derive(Default)]
struct Answers {
    gets: u64,
    get_bytes: u64,
    /// The entries asked for by scans from below the store's tail, each of
    /// which the store holds, and the bytes every scan handed back.
    entries: u64,
    scan_bytes: u64,
    /// The scans from the tail, whose entries are counted when the clock
    /// has stopped: the start's hash, the length, and the records there
    /// were.
    tail: Vec<(u64, u64, u64)>,
}

impl<'a> Store<'a> {
    /// Loads records `0..size`, `batch` to a commit, as every load of the
    /// suite does: YCSB times its load apart from its workloads, and this
    /// one is not timed.
    pub fn load(
        e: &'a mut dyn Engine,
        arm: &'a str,
        size: u64,
        batch: usize,
        payload: &'a Payload,
    ) -> Result<Store<'a>, String> {
        let mut vrng = Rng::new(0xE1);
        let mut b = Batch::with_capacity(batch, payload.value_size());
        let mut kb = [0u8; 16];
        for n in 0..size {
            key_into(n, &mut kb);
            b.push_key(&kb, payload.get(&mut vrng));
            if b.len() == batch {
                b.flush(e)?;
            }
        }
        b.flush(e)?;
        e.sync()?;
        e.settle()?;
        Ok(Store::over(e, arm, size, payload))
    }

    /// A store `load` made and nothing inserted into since.
    pub fn over(e: &'a mut dyn Engine, arm: &'a str, size: u64, payload: &'a Payload) -> Store<'a> {
        Store {
            e,
            arm,
            loaded: size,
            payload,
            inserted: 0,
            tail: tail_of(size),
            wrote: Wrote::new(size, payload),
        }
    }

    /// Runs `m`: `count` operations and on until `min` seconds, or the
    /// operations `bound` seconds hold. Every answer is held to what the
    /// store holds once the clock has stopped.
    pub fn run(&mut self, m: &Mix, count: u64, min: f64, bound: f64) -> Result<Ran, String> {
        let there = self.loaded + self.inserted;
        // YCSB's own allowance for the keys a run will insert, so that which
        // keys are popular does not move as they are.
        let space = match m.dist {
            KeyDist::Scrambled => there + 2 * (count * u64::from(m.insert) / 100),
            _ => there,
        };
        let mut keys = KeyGen::new(m.dist, space, 0x1C5B ^ m.letter as u64);
        let mut pick = Rng::new(0x15EED ^ m.letter as u64);
        let mut lens = Rng::new(0x5CA4 ^ m.letter as u64);
        let mut vrng = Rng::new(0xE3);
        let mut one = Batch::with_capacity(1, self.payload.value_size());
        let mut got = Answers::default();
        let mut kb = [0u8; 16];
        let mut ops = 0u64;
        let t = now();
        let secs = loop {
            let step = match count.saturating_sub(ops) {
                0 => CHECK_EVERY,
                left => left.min(CHECK_EVERY),
            };
            for _ in 0..step {
                let there = self.loaded + self.inserted;
                let roll = pick.below(100) as u32;
                if roll < m.insert {
                    key_into(there, &mut kb);
                    one.push_key(&kb, self.payload.get(&mut vrng));
                    one.flush(self.e)?;
                    self.inserted += 1;
                    if m.dist == KeyDist::Latest {
                        keys.set_keys(there + 1);
                    }
                    continue;
                }
                let n = loop {
                    let n = keys.next();
                    if n < there {
                        break n;
                    }
                };
                let hash = fnv64(n);
                id_key_into(hash, &mut kb);
                let roll = roll - m.insert;
                if roll < m.scan {
                    let len = 1 + lens.below(MAX_SCAN);
                    got.scan_bytes += self.e.range(&kb, len as usize)? as u64;
                    if hash < self.tail {
                        got.entries += len;
                    } else {
                        got.tail.push((hash, len, there));
                    }
                    continue;
                }
                let roll = roll - m.scan;
                if roll < m.read + m.rmw {
                    got.get_bytes += self.e.get(&kb)? as u64;
                    got.gets += 1;
                }
                if roll >= m.read {
                    one.push_key(&kb, self.payload.get(&mut vrng));
                    one.flush_updates(self.e)?;
                }
            }
            ops += step;
            let secs = t.elapsed().as_secs_f64();
            if secs >= min && (ops >= count || secs >= bound) {
                break secs;
            }
        };
        self.hold(m, &got)?;
        let m = *m;
        self.wrote
            .owe(move |wrote| writes(&m, there, count, ops, wrote));
        Ok(Ran { ops, secs })
    }

    /// Holds some hundreds of the records the workloads wrote to the values
    /// last written, once no workload is left to run on the store.
    pub fn hold_values(&mut self) -> Result<usize, String> {
        self.wrote.hold(self.e, self.arm, self.loaded, FAMILY, |n| {
            let mut kb = [0u8; 16];
            key_into(n, &mut kb);
            kb.to_vec()
        })
    }

    /// Holds a workload's answers to what the store holds: a value for
    /// every read, and for every scan the entries it asked for, or as many
    /// as there were from its start on.
    fn hold(&self, m: &Mix, got: &Answers) -> Result<(), String> {
        let value = self.payload.value_size() as u64;
        let wrong = |what: &str, got: u64, want: u64| {
            Err(format!(
                "{} at {}: {FAMILY}-{}'s {what} handed back {got} bytes and the store \
                 holds {want}; a wrong answer is not a measurement",
                self.arm, self.loaded, m.letter
            ))
        };
        let want = got.gets * value;
        if got.get_bytes != want {
            return wrong("reads", got.get_bytes, want);
        }
        let mut last: Vec<(u64, u64)> = Vec::new();
        if !got.tail.is_empty() {
            last.extend(
                (0..self.loaded + self.inserted)
                    .map(|n| (fnv64(n), n))
                    .filter(|(h, _)| *h >= self.tail),
            );
        }
        let ended: u64 = got
            .tail
            .iter()
            .map(|&(from, len, there)| {
                let held = last.iter().filter(|&&(h, n)| h >= from && n < there);
                len.min(held.count() as u64)
            })
            .sum();
        let want = (got.entries + ended) * value;
        if got.scan_bytes != want {
            return wrong("scans", got.scan_bytes, want);
        }
        Ok(())
    }
}

/// What `ops` operations of `m` wrote over a store of `before` records,
/// drawn again as `Store::run` draws them.
fn writes(m: &Mix, before: u64, count: u64, ops: u64, wrote: &mut Wrote) {
    let space = match m.dist {
        KeyDist::Scrambled => before + 2 * (count * u64::from(m.insert) / 100),
        _ => before,
    };
    let mut keys = KeyGen::new(m.dist, space, 0x1C5B ^ m.letter as u64);
    let mut pick = Rng::new(0x15EED ^ m.letter as u64);
    let mut vrng = Rng::new(0xE3);
    let draws = wrote.draws();
    let mut there = before;
    for _ in 0..ops {
        let roll = pick.below(100) as u32;
        if roll < m.insert {
            wrote.put((there, draws.next(&mut vrng)));
            there += 1;
            if m.dist == KeyDist::Latest {
                keys.set_keys(there);
            }
            continue;
        }
        let n = loop {
            let n = keys.next();
            if n < there {
                break n;
            }
        };
        let roll = roll - m.insert;
        // Neither a scan nor a read that no write follows.
        if roll >= m.scan && roll - m.scan >= m.read {
            wrote.put((n, draws.next(&mut vrng)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engines::{Features, ReaderOpener, Res};
    use std::collections::BTreeMap;

    /// What a workload asked of the engine, in order.
    #[derive(Debug, PartialEq)]
    enum Asked {
        Get(Vec<u8>),
        Scan(Vec<u8>, usize),
        Insert(Vec<Vec<u8>>),
        Update(Vec<Vec<u8>>),
    }

    /// A store in memory that records what it is asked, and answers one
    /// kind of question wrong where told to: a get by a byte too many, a
    /// scan by an entry too few.
    #[derive(Default)]
    struct Model {
        held: BTreeMap<Vec<u8>, usize>,
        asked: Vec<Asked>,
        lies_get: bool,
        lies_scan: bool,
    }

    impl Model {
        fn put(&mut self, items: &[(&[u8], &[u8])]) -> Vec<Vec<u8>> {
            for (k, v) in items {
                self.held.insert(k.to_vec(), v.len());
            }
            items.iter().map(|(k, _)| k.to_vec()).collect()
        }
    }

    impl Engine for Model {
        fn name(&self) -> &'static str {
            "model"
        }
        fn features(&self) -> Features {
            Features {
                durable_commit: true,
                transactions: false,
                checksums: false,
                reopen_for_write: false,
                read_your_writes: true,
                ordered_scan: true,
                write_calls: true,
            }
        }
        fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
            let keys = self.put(items);
            self.asked.push(Asked::Insert(keys));
            Ok(())
        }
        fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
            let keys = self.put(items);
            self.asked.push(Asked::Update(keys));
            Ok(())
        }
        fn get(&mut self, key: &[u8]) -> Res<usize> {
            self.asked.push(Asked::Get(key.to_vec()));
            let held = self.held.get(key).copied().unwrap_or(0);
            Ok(held + usize::from(self.lies_get))
        }
        fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
            self.asked.push(Asked::Scan(from.to_vec(), n));
            let n = n - usize::from(self.lies_scan);
            Ok(self.held.range(from.to_vec()..).take(n).map(|e| *e.1).sum())
        }
        fn sync(&mut self) -> Res<()> {
            Ok(())
        }
        fn size_bytes(&self) -> u64 {
            0
        }
        fn thread_reader(&self) -> Res<ReaderOpener> {
            Err("no reader".into())
        }
    }

    const SIZE: u64 = 2_000;

    fn payload() -> Payload {
        Payload::new(100, 0.5, 0xE1)
    }

    fn of(letter: char) -> &'static Mix {
        let all = STORES.iter().flat_map(|s| s.iter());
        all.into_iter().find(|m| m.letter == letter).unwrap()
    }

    /// One workload of `count` operations over a store of its own: what it
    /// asked past the load, and the records it inserted.
    fn asked(letter: char, count: u64) -> (Vec<Asked>, u64) {
        let (mut e, p) = (Model::default(), payload());
        let mut s = Store::load(&mut e, "model", SIZE, 100, &p).unwrap();
        let ran = s.run(of(letter), count, 0.0, f64::INFINITY).unwrap();
        assert_eq!(ran.ops, count);
        let inserted = s.inserted;
        let loads = SIZE as usize / 100;
        (e.asked.split_off(loads), inserted)
    }

    fn key(n: u64) -> Vec<u8> {
        let mut kb = [0u8; 16];
        key_into(n, &mut kb);
        kb.to_vec()
    }

    /// Every write is a commit of one record, each workload is made of the
    /// operations its file gives it in the proportions it gives, and a
    /// read-modify-write updates the key it has just read.
    #[test]
    fn every_write_is_a_commit_of_its_own_in_ycsbs_proportions() {
        const N: u64 = 20_000;
        for (letter, gets, updates, inserts, scans) in [
            ('A', 50, 50, 0, 0),
            ('B', 95, 5, 0, 0),
            ('C', 100, 0, 0, 0),
            ('D', 95, 0, 5, 0),
            ('E', 0, 0, 5, 95),
            ('F', 100, 50, 0, 0),
        ] {
            let (asked, inserted) = asked(letter, N);
            let mut n = [0u64; 4];
            for (i, a) in asked.iter().enumerate() {
                match a {
                    Asked::Get(_) => n[0] += 1,
                    Asked::Update(keys) => {
                        n[1] += 1;
                        assert_eq!(keys.len(), 1, "{letter}: a commit an update");
                        if letter == 'F' {
                            assert_eq!(asked[i - 1], Asked::Get(keys[0].clone()));
                        }
                    }
                    Asked::Insert(keys) => {
                        // The next record, never one written before.
                        assert_eq!(keys, &[key(SIZE + n[2])], "{letter}");
                        n[2] += 1;
                    }
                    Asked::Scan(..) => n[3] += 1,
                }
            }
            assert_eq!(inserted, n[2], "{letter}");
            for (got, pct) in n.iter().zip([gets, updates, inserts, scans]) {
                let (got, want) = (*got as f64, (N * pct / 100) as f64);
                // Five standard deviations of a count of a share.
                let near = 5.0 * (want * (1.0 - pct as f64 / 101.0)).sqrt();
                assert!((got - want).abs() <= near, "{letter}: {n:?}");
            }
        }
    }

    /// E's scans are of one to a hundred entries, every length as likely as
    /// another, where the mixes that commit a hundred writes scan fifty.
    #[test]
    fn the_scans_are_of_one_to_a_hundred_entries() {
        let (asked, _) = asked('E', 20_000);
        let mut lens = [0u32; 1 + MAX_SCAN as usize];
        for a in &asked {
            if let Asked::Scan(_, n) = a {
                lens[*n] += 1;
            }
        }
        assert_eq!(lens[0], 0);
        for (n, c) in lens.iter().enumerate().skip(1) {
            assert!((100..=290).contains(c), "{c} scans of {n}");
        }
    }

    /// D reads what was inserted last the most, its own inserts among it,
    /// and the others read the keys YCSB's scrambled Zipfian makes popular;
    /// and no workload asks for a record not yet there.
    #[test]
    fn the_keys_are_drawn_as_ycsb_draws_them() {
        // Hashed, so that records come in no order of their keys.
        assert_eq!(key(7), format!("{:016x}", fnv64(7)).into_bytes());
        assert!((1..SIZE).filter(|&n| key(n) < key(n - 1)).count() as u64 > SIZE / 3);
        let number: BTreeMap<Vec<u8>, u64> = (0..2 * SIZE).map(|n| (key(n), n)).collect();
        for letter in ['A', 'C', 'D', 'E', 'F'] {
            let (asked, _) = asked(letter, 10_000);
            let (mut there, mut drawn) = (SIZE, Vec::new());
            for a in &asked {
                match a {
                    Asked::Insert(_) => there += 1,
                    Asked::Get(k) | Asked::Scan(k, _) => {
                        assert!(number[k] < there, "{letter}: record {}", number[k]);
                        drawn.push((number[k], there));
                    }
                    Asked::Update(_) => {}
                }
            }
            let share = |f: &dyn Fn(u64, u64) -> bool| {
                drawn.iter().filter(|(n, t)| f(*n, *t)).count() as f64 / drawn.len() as f64
            };
            let newest = share(&|n, there| n + 20 >= there);
            if letter == 'D' {
                assert!(newest > 0.3, "{letter}: {newest}");
            } else {
                assert!(newest < 0.1, "{letter}: {newest}");
                let hot = fnv64(0) % if letter == 'E' { SIZE + 1_000 } else { SIZE };
                assert!(share(&|n, _| n == hot) > 0.02, "{letter}");
            }
        }
    }

    /// A store that answers a read or a scan wrong has no rate: each kind
    /// is held to what the store holds, a scan that runs off the end of the
    /// store with it.
    #[test]
    fn a_wrong_answer_is_refused() {
        let p = payload();
        let ran = |letter, get, scan| {
            let mut e = Model::default();
            Store::load(&mut e, "model", SIZE, 100, &p).unwrap();
            (e.lies_get, e.lies_scan) = (get, scan);
            // The same store, with the lie told from here on.
            let mut s = Store {
                e: &mut e,
                arm: "model",
                loaded: SIZE,
                payload: &p,
                inserted: 0,
                tail: tail_of(SIZE),
                wrote: Wrote::new(SIZE, &p),
            };
            s.run(of(letter), 4_000, 0.0, f64::INFINITY).map(|r| r.ops)
        };
        for letter in ['A', 'B', 'C', 'D', 'F'] {
            assert_eq!(ran(letter, false, true), Ok(4_000), "{letter}");
            let why = ran(letter, true, false).unwrap_err();
            assert!(why.contains(&format!("ycsb1-{letter}'s reads")), "{why}");
        }
        assert_eq!(ran('E', true, false), Ok(4_000));
        let why = ran('E', false, true).unwrap_err();
        assert!(why.contains("ycsb1-E's scans"), "{why}");
        // A store of fewer records than a scan may ask for.
        let mut e = Model::default();
        let mut s = Store::load(&mut e, "model", 40, 100, &p).unwrap();
        s.run(of('E'), 1_000, 0.0, f64::INFINITY).unwrap();
        assert!(e.asked.len() > 1_000);
    }

    /// A workload ends at its bound however few of its operations are made,
    /// never before its minimum, and says how many it made.
    #[test]
    fn a_workload_ends_at_its_bound_and_not_before_its_minimum() {
        let (mut e, p) = (Model::default(), payload());
        let mut s = Store::load(&mut e, "model", SIZE, 100, &p).unwrap();
        let ran = s.run(of('A'), 10 * CHECK_EVERY, 0.0, 0.0).unwrap();
        assert_eq!(ran.ops, CHECK_EVERY, "one look at the clock");
        let ran = s.run(of('A'), 1, 0.02, 0.0).unwrap();
        assert!(ran.secs >= 0.02, "{ran:?}");
    }

    /// The order the workloads run in is the one YCSB asks for, E on a store
    /// loaded for it.
    #[test]
    fn e_runs_on_a_store_of_its_own_and_last() {
        let order: Vec<String> = STORES
            .iter()
            .map(|s| s.iter().map(|m| m.letter).collect())
            .collect();
        assert_eq!(order, ["ABCFD", "E"]);
        assert!(STORES[1][0].scans() && !STORES[0].iter().any(|m| m.scans()));
    }
}
