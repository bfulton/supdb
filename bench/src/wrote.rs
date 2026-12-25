//! What the passes over a store wrote last, held to what the store answers.
//!
//! Every value the suite writes is a slice of its `Payload` at an offset
//! drawn for that write alone, so two writes of one key differ in their
//! bytes and not in their length. A pass counts the bytes it was handed
//! (`run::answered`), which a store that answers a key's value of before
//! passes. Here the pass's draws are made again once its clock has stopped,
//! for the keys it wrote and the offsets of their values, and some hundreds
//! of those keys are read and compared, byte for byte (`Engine::holds`).
//!
//! Each pass's draws are written twice, in the pass and in the function that
//! makes them again: `run::mix_writes`, `run::beside_writes`,
//! `run::threads_writes`, the closure in `run::lag_sweep_w` and
//! `ycsb::writes`. A pass changed without its other refuses a true store, on
//! every engine.
//!
//! Nothing of it is in a pass: a pass leaves the function that draws its
//! writes again (`owe`), and `hold` runs it. The reads stand where no phase
//! can be warmer for them: before a read-through (`run::rewarm`), which
//! reads the store for every arm alike, or after the last count taken of a
//! store.

use crate::engines::Engine;
use crate::workload::{mix64, Draws, Payload};
use std::collections::{BTreeMap, VecDeque};

/// The keys a store's passes wrote last that are read back, at most, and
/// about as many of the rest, drawn over the whole store.
pub const KEPT: usize = 256;

/// A key's index and the offset of the value written under it.
pub type Write = (u64, usize);

type Owed = Box<dyn FnOnce(&mut Wrote)>;

/// The writes of a store's passes, in their order.
pub struct Wrote<'a> {
    payload: &'a Payload,
    /// One key in so many is kept whichever pass wrote it.
    one_in: u64,
    owed: Vec<Owed>,
    last: VecDeque<Write>,
    /// The offsets a kept key's value may be at: one, but for a key several
    /// threads wrote at once, where any thread's last write may be the
    /// store's.
    kept: BTreeMap<u64, Vec<usize>>,
}

impl<'a> Wrote<'a> {
    /// Of a store of `size` keys, before a pass has written to it.
    pub fn new(size: u64, payload: &'a Payload) -> Wrote<'a> {
        Wrote {
            payload,
            one_in: (size / KEPT as u64).max(1),
            owed: Vec::new(),
            last: VecDeque::with_capacity(KEPT),
            kept: BTreeMap::new(),
        }
    }

    /// The draws of a value's offset, as `Payload::get` makes them.
    pub fn draws(&self) -> Draws {
        self.payload.draws()
    }

    /// Leaves a pass's writes to be drawn again by `hold`.
    pub fn owe(&mut self, again: impl FnOnce(&mut Wrote) + 'static) {
        self.owed.push(Box::new(again));
    }

    fn keeps(&self, k: u64) -> bool {
        mix64(k).is_multiple_of(self.one_in)
    }

    /// One write of a pass on one thread, after every write put before it.
    pub fn put(&mut self, (k, at): Write) {
        if self.last.len() == KEPT {
            self.last.pop_front();
        }
        self.last.push_back((k, at));
        if self.keeps(k) {
            self.kept.insert(k, vec![at]);
        }
    }

    /// The writes of threads that wrote at once, each thread's in its order.
    pub fn at_once<I: Iterator<Item = Write>>(&mut self, threads: impl IntoIterator<Item = I>) {
        let mut wrote: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
        for writes in threads {
            let own: BTreeMap<u64, usize> = writes.filter(|(k, _)| self.keeps(*k)).collect();
            for (k, at) in own {
                wrote.entry(k).or_default().push(at);
            }
        }
        self.kept.append(&mut wrote);
        // Which thread's write of any other key stands is not known.
        self.last.clear();
    }

    /// Refuses the store where a key kept answers another value than the
    /// last one written under it. The keys read.
    pub fn hold(
        &mut self,
        e: &mut dyn Engine,
        arm: &str,
        size: u64,
        after: &str,
        key: impl Fn(u64) -> Vec<u8>,
    ) -> Result<usize, String> {
        let owed = std::mem::take(&mut self.owed);
        #[cfg(test)]
        let passes = owed.len();
        for again in owed {
            again(self);
        }
        let mut read: BTreeMap<u64, &[usize]> = BTreeMap::new();
        read.extend(self.kept.iter().map(|(k, at)| (*k, at.as_slice())));
        // A key written twice among the last is held to the later write.
        read.extend(
            self.last
                .iter()
                .map(|(k, at)| (*k, std::slice::from_ref(at))),
        );
        for (&k, ats) in &read {
            let key = key(k);
            let mut found = false;
            for &at in *ats {
                found = found || e.holds(&key, self.payload.at(at))?;
            }
            if !found {
                return Err(format!(
                    "{arm} at {size}: after {after} key {k} does not hold the value last \
                     written under it; a store that answers another is not a measurement \
                     (nor is a pass whose draws changed in one of their two places, \
                     bench/src/wrote.rs)"
                ));
            }
        }
        #[cfg(test)]
        HELD.with_borrow_mut(|h| h.push((after.into(), passes, read.len())));
        Ok(read.len())
    }
}

#[cfg(test)]
thread_local! {
    /// What `hold` read on this thread: what it was after, how many passes'
    /// writes were drawn for it, and the keys.
    pub(crate) static HELD: std::cell::RefCell<Vec<(String, usize, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::engines::{consumed, Features, ReaderOpener, Res, ThreadWriter, WriterOpener};
    use std::sync::{Arc, Mutex};

    type Held = Arc<Mutex<BTreeMap<Vec<u8>, Vec<u8>>>>;

    /// A store in memory that takes every write but one in `stale`, which
    /// it says it took: the key answers its value of before, of the right
    /// length.
    pub struct Keeps {
        pub held: Held,
        pub stale: Option<u64>,
        updates: Arc<Mutex<u64>>,
    }

    impl Keeps {
        pub fn new(stale: Option<u64>) -> Keeps {
            Keeps {
                held: Held::default(),
                stale,
                updates: Arc::default(),
            }
        }

        fn put(&self, items: &[(&[u8], &[u8])]) {
            let mut held = self.held.lock().unwrap();
            for (k, v) in items {
                let mut n = self.updates.lock().unwrap();
                *n += 1;
                let old = held.contains_key(*k);
                if !old || !self.stale.is_some_and(|one_in| n.is_multiple_of(one_in)) {
                    held.insert(k.to_vec(), v.to_vec());
                }
            }
        }

        fn read(&self, key: &[u8]) -> usize {
            self.held
                .lock()
                .unwrap()
                .get(key)
                .map_or(0, |v| consumed(v))
        }
    }

    struct Thread(Keeps);

    impl ThreadWriter for Thread {
        fn get(&mut self, key: &[u8]) -> Res<usize> {
            Ok(self.0.read(key))
        }
        fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
            self.0.put(items);
            Ok(())
        }
    }

    impl Engine for Keeps {
        fn name(&self) -> &'static str {
            "keeps"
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
            self.put(items);
            Ok(())
        }
        fn get(&mut self, key: &[u8]) -> Res<usize> {
            Ok(self.read(key))
        }
        fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
            let held = self.held.lock().unwrap();
            Ok(held.range(from.to_vec()..).take(n).map(|e| e.1.len()).sum())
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
        fn thread_writers(&mut self, n: usize) -> Res<Vec<WriterOpener<'_>>> {
            Ok((0..n)
                .map(|_| {
                    let own = Keeps {
                        held: self.held.clone(),
                        stale: self.stale,
                        updates: self.updates.clone(),
                    };
                    Box::new(move || Ok(Box::new(Thread(own)) as Box<dyn ThreadWriter>))
                        as WriterOpener<'_>
                })
                .collect())
        }
    }

    fn key(n: u64) -> Vec<u8> {
        n.to_be_bytes().to_vec()
    }

    /// The keys read are the last written and a sample of the rest, each
    /// held to the last value written under it; of two threads' writes at
    /// once either's last may stand, and neither's before it.
    #[test]
    fn a_key_is_held_to_the_last_value_written_under_it() {
        let p = Payload::new(100, 0.5, 0xE1);
        let size = 100_000u64;
        let store = |of: &[Write]| {
            let mut e = Keeps::new(None);
            for (k, at) in of {
                e.write_batch(&[(&key(*k), p.at(*at))]).unwrap();
            }
            e
        };
        let held = |mut w: Wrote, e: &mut Keeps| w.hold(e, "keeps", size, "a pass", key);
        // Every key written once, and one of the last again.
        let mut of: Vec<Write> = (0..size).map(|k| (k, k as usize)).collect();
        of.push((size - 9, 7));
        let wrote = |of: &[Write]| {
            let mut w = Wrote::new(size, &p);
            of.iter().for_each(|x| w.put(*x));
            w
        };
        let n = held(wrote(&of), &mut store(&of)).unwrap();
        assert!((KEPT + KEPT / 2..=3 * KEPT).contains(&n), "{n} keys read");
        let why = held(wrote(&of), &mut store(&of[..of.len() - 1])).unwrap_err();
        assert!(
            why.contains(&format!("key {} does not hold", size - 9)),
            "{why}"
        );
        // A key among neither the last nor the first written.
        let k = (0..size / 2).find(|k| wrote(&[]).keeps(*k)).unwrap();
        let mut e = store(&of);
        e.write_batch(&[(&key(k), p.at(1))]).unwrap();
        let why = held(wrote(&of), &mut e).unwrap_err();
        assert!(why.contains(&format!("key {k} does not hold")), "{why}");

        let two = || {
            let mut w = Wrote::new(size, &p);
            w.put((k, 5));
            w.at_once([vec![(k, 10), (k, 11)], vec![(k, 20)]].map(Vec::into_iter));
            w
        };
        for (at, stands) in [(5, false), (10, false), (11, true), (20, true)] {
            let got = held(two(), &mut store(&[(k, at)]));
            assert_eq!(got.is_ok(), stands, "{at}: {got:?}");
        }
    }
}
