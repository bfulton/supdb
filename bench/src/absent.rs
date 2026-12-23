//! The point reads of keys that are not there (`read-absent`), beside
//! `read`, whose every key is.
//!
//! A store of its own holds every other key of the middle of a range. Half
//! the draws fall between two keys that are there, a quarter below the
//! first and a quarter above the last, each uniform. An engine may answer
//! the second half from its bounds alone, and the first half only from what
//! it keeps to say a key is absent, or by a search.
//!
//! What each engine ships for that is on, as it is in every pass of its
//! arm: RocksDB's Bloom filter of ten bits a key in each table
//! (`Rocks::create_tuned`); supdb's Bloom filter of ten bits a key on each
//! level-0 piece, and below them, where no filter stands, the tag of eight
//! hash bits in each slot of a partition's index; and FASTER's hash index,
//! which holds bits of each key's hash. LMDB ships nothing for it
//! and searches its tree.
//!
//! A read that finds a value fails the pass.

use crate::engines::{Batch, Engine};
use crate::workload::{KeyMap, KeyShape, Payload, Rng};

pub const WORKLOAD: &str = "read-absent";

/// The keys of the range, those the store holds among them: `size` below
/// the first, `size` held with a gap after each, `size` above.
pub fn keymap(shape: KeyShape, size: u64) -> KeyMap {
    KeyMap::new(shape, 4 * size)
}

/// The place in the range of the store's key `n`, of `size`.
pub fn held(size: u64, n: u64) -> u64 {
    size + 2 * n
}

/// The draws `gone` maps, each as likely.
pub fn draws(size: u64) -> u64 {
    4 * size
}

/// The place of an absent key, for a draw below `draws(size)`: between two
/// keys for the lower half of the draws, then below the first, then above
/// the last.
#[inline]
pub fn gone(size: u64, draw: u64) -> u64 {
    if draw < 2 * size {
        held(size, draw % (size - 1)) + 1
    } else if draw < 3 * size {
        draw - 2 * size
    } else {
        draw
    }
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
        km.key_into(held(size, n), &mut kb);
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

    /// Every draw is a key the store does not hold, half of them between
    /// two it does and a quarter past each end, for every shape of key.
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
            let store: BTreeSet<[u8; 16]> = (0..SIZE).map(|n| key(held(SIZE, n))).collect();
            assert_eq!(store.len() as u64, SIZE);
            let (first, last) = (*store.first().unwrap(), *store.last().unwrap());
            let (mut below, mut between, mut above) = (0, 0, 0);
            for d in 0..draws(SIZE) {
                let k = key(gone(SIZE, d));
                assert!(!store.contains(&k), "{shape:?} draw {d}");
                match (k < first, k > last) {
                    (true, _) => below += 1,
                    (_, true) => above += 1,
                    _ => between += 1,
                }
            }
            assert_eq!((below, between, above), (SIZE, 2 * SIZE, SIZE), "{shape:?}");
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
