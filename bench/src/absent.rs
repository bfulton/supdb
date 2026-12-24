//! The point reads of keys that are not there (`read-absent`), beside
//! `read`, whose every key is.
//!
//! A store of its own holds every other key of a range, and every draw is of
//! the gap after one of them, each gap as likely. So no engine answers from
//! the ends of its range, which is another read than this one: only from what
//! it keeps to say a key is absent, or by a search.
//!
//! What each engine ships for that is on, as it is in every pass of its
//! arm: RocksDB's Bloom filter of ten bits a key in each table
//! (`Rocks::create_tuned`); supdb's Bloom filter of ten bits a key on each
//! level-0 piece, and below them, where no filter stands, the tag of seven
//! hash bits in each slot of a partition's index; and FASTER's hash index,
//! which holds bits of each key's hash. LMDB ships nothing for it
//! and searches its tree.
//!
//! A read that finds a value fails the pass.

use crate::engines::{Batch, Engine};
use crate::workload::{KeyMap, KeyShape, Payload, Rng};

pub const WORKLOAD: &str = "read-absent";

/// The keys of the range: `size` held, each with a gap after it.
pub fn keymap(shape: KeyShape, size: u64) -> KeyMap {
    KeyMap::new(shape, 2 * size)
}

/// The place in the range of the store's key `n`.
pub fn held(n: u64) -> u64 {
    2 * n
}

/// The gaps between two keys of a store of `size`, which `gone` maps, each
/// as likely.
pub fn draws(size: u64) -> u64 {
    size - 1
}

/// The place of an absent key, for a draw below `draws(size)`.
#[inline]
pub fn gone(draw: u64) -> u64 {
    held(draw) + 1
}

/// The store: its keys in order, a batch a commit, synced and settled.
pub fn load<const N: usize>(
    e: &mut dyn Engine,
    size: u64,
    km: &KeyMap,
    batch: usize,
    payload: &Payload,
) -> Result<(), String> {
    let mut vrng = Rng::new(0xE1);
    let mut b = Batch::with_capacity(batch, payload.value_size());
    let mut kb = [0u8; N];
    e.ordered_load(true)?;
    for n in 0..size {
        km.key_into(held(n), &mut kb);
        b.push_key(&kb, payload.get(&mut vrng));
        if b.len() == batch {
            b.flush(e)?;
        }
    }
    b.flush(e)?;
    e.ordered_load(false)?;
    e.sync()?;
    e.settle()
}

/// Refuses a pass whose reads found anything.
pub fn found_nothing(arm: &str, size: u64, threads: usize, bytes: u64) -> Result<(), String> {
    match bytes {
        0 => Ok(()),
        n => Err(format!(
            "{arm} at {size}: {WORKLOAD} on {threads} threads handed back {n} bytes of keys the \
             store does not hold"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Every draw is a key the store does not hold between two it does, a
    /// gap of its own, for every shape of key.
    #[test]
    fn a_draw_is_never_a_key_the_store_holds() {
        const SIZE: u64 = 500;
        for shape in [KeyShape::Numbered, KeyShape::Ids] {
            let km = keymap(shape, SIZE);
            let key = |n: u64| {
                let mut kb = [0u8; 16];
                km.key_into(n, &mut kb);
                kb
            };
            let store: BTreeSet<[u8; 16]> = (0..SIZE).map(|n| key(held(n))).collect();
            assert_eq!(store.len() as u64, SIZE);
            let (first, last) = (*store.first().unwrap(), *store.last().unwrap());
            let drawn: BTreeSet<[u8; 16]> = (0..draws(SIZE)).map(|d| key(gone(d))).collect();
            assert_eq!(drawn.len() as u64, SIZE - 1, "{shape:?}: a gap each");
            for k in &drawn {
                assert!(!store.contains(k), "{shape:?}");
                assert!(first < *k && *k < last, "{shape:?}: past an end");
            }
        }
    }

    #[test]
    fn a_read_that_finds_a_value_fails_the_pass() {
        assert_eq!(found_nothing("supdb", 10, 1, 0), Ok(()));
        let why = found_nothing("supdb", 10, 3, 100).unwrap_err();
        assert!(
            why.contains("does not hold") && why.contains("3 threads"),
            "{why}"
        );
    }
}
