//! What the tests of the capped merges share (`tests/fences.rs`,
//! `tests/replan.rs`): the store of several partitions they build, its
//! pieces, the merge a test watches, and the holds a test sets let go on
//! whatever way out of it.
//!
//! Every binary that names this module compiles the whole of it and uses
//! a part, so an item is dead in one of them; the allowance is for that
//! and nothing else.
#![allow(dead_code)]

use std::path::PathBuf;
use supdb::{Db, Options};

use crate::common::{kv, partition_fences, seg_names, vf};

pub fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("supdb-next-fences-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Every key reads back its one value through the writer, and a scan of
/// the whole store lists the keys in order, once each.
pub fn hold_to(db: &Db, keys: &[Vec<u8>]) {
    for k in keys {
        let mut n = 0;
        db.read_all(k, vf(&mut |_| n += 1))
            .unwrap_or_else(|e| panic!("read of {:?}: {e}", String::from_utf8_lossy(k)));
        assert_eq!(n, 1, "key {:?}", String::from_utf8_lossy(k));
    }
    let mut seen: Vec<Vec<u8>> = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, _| {
            if seen.last().map(|l| l.as_slice()) != Some(k) {
                seen.push(k.to_vec());
            }
        }),
    )
    .unwrap();
    let mut want = keys.to_vec();
    want.sort();
    assert_eq!(seen, want, "the scan's keys");
}

/// A store whose test sets the segment work's holds: every hold let go
/// when it drops, on whatever way out of the test, before the store itself
/// drops. A test that failed an assertion with a hold set unwound into the
/// store's drop, which joins the segment work, parked at the hold nobody
/// would now let go: the run hung for its job's whole limit, where a
/// failing test ends.
pub struct Held(Option<Db>);

impl Held {
    pub fn new(db: Db) -> Held {
        Held(Some(db))
    }
}

impl std::ops::Deref for Held {
    type Target = Db;
    fn deref(&self) -> &Db {
        self.0.as_ref().expect("a held store")
    }
}

impl std::ops::DerefMut for Held {
    fn deref_mut(&mut self) -> &mut Db {
        self.0.as_mut().expect("a held store")
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(db) = &self.0 {
            db.hold_merge_start(false);
            db.hold_merge_sync(false);
            db.plan_joins_merge(false);
            db.hold_merge_plan(false);
            db.hold_merge_landing(false);
        }
    }
}

/// A store of several partitions for the capped run's tests, one merge at
/// a time and a range a merge (`Options::merge_bytes_cap` of a byte), with
/// its partitions' fences.
pub type Fences = Vec<(Vec<u8>, Option<Vec<u8>>)>;

pub fn capped_store(name: &str) -> (std::path::PathBuf, Db, Vec<Vec<u8>>, Fences) {
    let d = scratch(name);
    let mut db = Db::create(
        &d,
        Options {
            seal_bytes: 32 << 10,
            partition_bytes: Some(32 << 10),
            l0_trigger: 2,
            merge_bytes_cap: 1,
            merge_parallel: 1,
            merge_parallel_quiet: 0,
            ..crate::common::options()
        },
    )
    .unwrap();
    let keys: Vec<Vec<u8>> = (0..3000u32)
        .map(|k| format!("key-{k:05}").into_bytes())
        .collect();
    for k in &keys {
        db.append(k, b"0");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let fences = partition_fences(&d);
    assert!(fences.len() >= 4, "partitions: {fences:?}");
    (d, db, keys, fences)
}

/// A seal that leaves one piece in each of `ranges`: the range's first
/// hundred keys written over, so that a merge leaves its partition the
/// size it was and cuts no range in two.
pub fn piece_in(db: &mut Db, fences: &Fences, ranges: &[usize], keys: &[Vec<u8>]) {
    for &r in ranges {
        let (lo, hi) = &fences[r];
        let mut n = 0;
        for k in keys
            .iter()
            .filter(|k| *k >= lo && hi.as_ref().is_none_or(|h| *k < h))
            .take(100)
        {
            db.put(k, b"n");
            n += 1;
        }
        assert_eq!(n, 100, "range {r} holds a hundred keys");
    }
    db.commit().unwrap();
    db.seal().unwrap();
}

pub fn until(what: &str, f: &dyn Fn() -> bool) {
    let t = std::time::Instant::now();
    while !f() {
        assert!(t.elapsed().as_secs() < 30, "never: {what}");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The range, of `ranges`, a merge in flight has written anew: the
/// partition files not in `seen`, by the fences in their names; waited
/// for, and added to `seen`.
pub fn merging(
    d: &std::path::Path,
    fences: &Fences,
    ranges: &[usize],
    seen: &mut std::collections::HashSet<String>,
) -> usize {
    let fresh = |seen: &std::collections::HashSet<String>| -> Vec<String> {
        seg_names(d)
            .into_iter()
            .filter(|n| n.starts_with("par-") && !seen.contains(n))
            .collect()
    };
    let t = std::time::Instant::now();
    while fresh(seen).is_empty() {
        assert!(t.elapsed().as_secs() < 30, "no merge wrote a partition");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // A merge may cut its range in two: every partition it wrote lies in
    // one of the ranges as they stood, found by its lower fence.
    let new = fresh(seen);
    let unhex = |h: &str| -> Vec<u8> {
        (0..h.len() / 2)
            .map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap())
            .collect()
    };
    let of = |name: &String| -> usize {
        let lo = unhex(name.trim_end_matches(".sup").split('-').nth(3).unwrap());
        *ranges
            .iter()
            .find(|&&r| {
                let (rlo, rhi) = &fences[r];
                lo >= *rlo && rhi.as_ref().is_none_or(|h| lo < *h)
            })
            .unwrap_or_else(|| panic!("{name} is in none of {ranges:?}"))
    };
    let r = of(&new[0]);
    assert!(new.iter().all(|n| of(n) == r), "one range a merge: {new:?}");
    seen.extend(new);
    r
}
