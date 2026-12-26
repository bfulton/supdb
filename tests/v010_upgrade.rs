//! The open that takes a store release 0.1.0 wrote and writes its manifest
//! slots anew: it decides first. Refused, it leaves every file as it found
//! it, the older slot among them; cut or failed at any step, it leaves a
//! store that opens to what was acknowledged.
//!
//! `tests/data/v0.1.0/merging` holds a store as a kill of 0.1.0 left it
//! between a merge's manifest and the unlink of the merge's inputs
//! (`gen.rs`): the slot `manifest` names the output, `manifest.alt` the
//! inputs, which stand, and each reads whole. The other stores there are
//! `tests/v010.rs`'s.
#![cfg(all(target_os = "linux", feature = "testing"))]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use supdb::{Db, Encryption, KeyCheck, Options};

mod common;
mod cutfs;

use common::{scratch, vf};

/// Whether a store is under the tests' cipher, by the forms this build opens.
fn forms() -> &'static [(&'static str, bool)] {
    match cfg!(feature = "cipher") {
        true => &[("clear", false), ("cipher", true)],
        false => &[("clear", false)],
    }
}

fn opts(cipher: bool, key_check: KeyCheck) -> Options {
    let encryption = match cipher {
        false => Encryption::None,
        #[cfg(feature = "cipher")]
        true => Encryption::Cipher(
            supdb::StoreCipher::new(common::Gcm::new(&[7; 32]), common::Gcm::new).key_id(7),
        ),
        #[cfg(not(feature = "cipher"))]
        true => unreachable!("no build without the cipher has the form"),
    };
    Options {
        encryption,
        key_check,
        ..common::machine_options()
    }
}

const CHECKS: [KeyCheck; 3] = [KeyCheck::AtOpen, KeyCheck::AtFirstRead, KeyCheck::Never];

type Files = BTreeMap<String, Vec<u8>>;

/// Every file of a directory but its lock, which any open makes.
fn files(d: &Path) -> Files {
    std::fs::read_dir(d)
        .unwrap()
        .map(|f| f.unwrap())
        .map(|f| (f.file_name().into_string().unwrap(), f.path()))
        .filter(|(n, _)| n != "LOCK")
        .map(|(n, p)| (n, std::fs::read(p).unwrap()))
        .collect()
}

fn fixture(name: &str) -> Files {
    let at = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/v0.1.0");
    files(&at.join(name))
}

/// The files of `store`, and no other, in `d`.
fn lay(d: &Path, store: &Files) {
    for e in std::fs::read_dir(d).unwrap() {
        std::fs::remove_file(e.unwrap().path()).unwrap();
    }
    for (n, b) in store {
        std::fs::write(d.join(n), b).unwrap();
    }
}

fn is_segment(n: &str) -> bool {
    (n.starts_with("x-") && !n.ends_with(".o")) || n.ends_with(".sup")
}

/// The store in `d` opened and held to the forty records `merging` wrote.
fn reads_whole(d: &Path, opts: Options, what: &str) {
    let db = Db::open(d, opts).unwrap_or_else(|e| panic!("{what}: {e}"));
    let mut keys = 0;
    db.scan(b"", usize::MAX, common::kv(&mut |_, _| keys += 1))
        .unwrap_or_else(|e| panic!("{what}: {e}"));
    assert_eq!(keys, 40, "{what}: the scan's records");
    for i in 0..40u8 {
        let mut read = Vec::new();
        let key = format!("key{i:05}");
        db.read_all(key.as_bytes(), vf(&mut |v| read.push(v.to_vec())))
            .unwrap_or_else(|e| panic!("{what}: {key}: {e}"));
        let len = if i % 4 == 0 { 1000 } else { 100 };
        assert_eq!(read, [vec![i; len]], "{what}: {key}");
    }
    db.close().unwrap();
}

/// The segments `manifest.alt` alone names, and those `manifest` does: what
/// an open of the store whole removes, and what it keeps.
fn inputs_and_outputs(store: &Files, cipher: bool) -> [BTreeSet<String>; 2] {
    let d = scratch("v010-up-sides");
    lay(&d, store);
    reads_whole(&d, opts(cipher, KeyCheck::AtOpen), "the store whole");
    let after = files(&d);
    let segs = store.keys().filter(|n| is_segment(n)).cloned();
    let (kept, gone): (BTreeSet<_>, BTreeSet<_>) = segs.partition(|n| after.contains_key(n));
    assert_eq!(
        (gone.len(), kept.len()),
        (4, 2),
        "premise: {gone:?} {kept:?}"
    );
    for slot in ["manifest", "manifest.alt"] {
        assert_ne!(after[slot], store[slot], "{slot} is written anew");
    }
    std::fs::remove_dir_all(&d).unwrap();
    [gone, kept]
}

/// `store` opened in `d` and refused, every file as it was.
fn refused_as_found(d: &Path, store: &Files, opts: Options, what: &str) {
    lay(d, store);
    let e = Db::open(d, opts).map(drop).expect_err(what);
    let after = files(d);
    let changed: Vec<_> = store
        .iter()
        .filter(|(n, b)| after.get(*n) != Some(b))
        .map(|(n, _)| n)
        .collect();
    assert!(changed.is_empty(), "{what}: changed {changed:?} ({e})");
    assert_eq!(after.len(), store.len(), "{what}: a file more ({e})");
}

/// A merge's output damaged at a place its reads could need: the open is
/// refused with every file as found, so the older slot still names the
/// inputs, and by it the store reads whole.
#[test]
fn a_damaged_output_is_refused_with_the_way_back_as_it_was() {
    for &(form, cipher) in forms() {
        let mut store = fixture(&format!("merging/{form}"));
        // A retired log file and a temp name, which go only behind the check.
        if !cipher {
            store.insert("spare-00000007".into(), vec![0; 4096]);
            store.insert("compact-00000014.tmp".into(), vec![1; 9]);
        }
        let [_, outputs] = inputs_and_outputs(&store, cipher);
        let d = scratch(&format!("v010-up-output-{form}"));
        for (out, check) in outputs.iter().flat_map(|o| CHECKS.map(|c| (o, c))) {
            let mut bad = store.clone();
            let b = bad.get_mut(out).unwrap();
            // A key's bytes and a value block's; under a cipher any byte is
            // a tag's to answer for.
            let key = b.windows(4).rposition(|w| w == b"key0");
            let value = b
                .windows(200)
                .position(|w| w[0] != 0 && w.iter().all(|x| *x == w[0]));
            assert!(cipher || key.is_some() && value.is_some(), "premise: {out}");
            // Under `Never` the value blocks are not asked for.
            let mut places = vec![key.unwrap_or(300), value.unwrap_or(b.len() / 2)];
            places.truncate(if check == KeyCheck::Never { 1 } else { 2 });
            for at in places {
                let mut bad = bad.clone();
                bad.get_mut(out).unwrap()[at] ^= 1;
                let what = format!("{form}, {check:?}: a byte of {out} at {at}");
                refused_as_found(&d, &bad, opts(cipher, check), &what);
                std::fs::remove_file(d.join("manifest")).unwrap();
                reads_whole(
                    &d,
                    opts(cipher, check),
                    &format!("{what}, by the older slot"),
                );
            }
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}

/// A damaged segment with nothing beside it to remove: refused as found, the
/// store put right by the segment put back.
#[test]
fn a_damaged_segment_is_refused_with_nothing_to_remove() {
    for &(form, cipher) in forms() {
        let mut store = fixture(&format!("merging/{form}"));
        let [inputs, outputs] = inputs_and_outputs(&store, cipher);
        store.retain(|n, _| !inputs.contains(n));
        let d = scratch(&format!("v010-up-alone-{form}"));
        for (out, check) in outputs.iter().flat_map(|o| CHECKS.map(|c| (o, c))) {
            let mut bad = store.clone();
            let b = bad.get_mut(out).unwrap();
            // Under a cipher the first chunk, which the open reads.
            let at = b.windows(4).rposition(|w| w == b"key0").unwrap_or(300);
            b[at] ^= 1;
            let what = format!("{form}, {check:?}: a byte of {out} at {at}");
            refused_as_found(&d, &bad, opts(cipher, check), &what);
            std::fs::write(d.join(out), &store[out]).unwrap();
            reads_whole(&d, opts(cipher, check), &format!("{what}, put back"));
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}

/// The same of the stores a run of ordered ingest and a retired log file
/// stand in, one of files and one in one file: every key's bytes in the
/// segments damaged.
#[test]
fn a_damaged_store_with_a_run_is_refused_as_found() {
    for (name, held) in [("files-clear", ""), ("onefile-clear", "store.one")] {
        let mut store = fixture(&format!("{name}/store"));
        assert!(store.contains_key("spare-00000000"), "premise: {name}");
        for (n, b) in store.iter_mut() {
            if n == held || is_segment(n) {
                for i in 0..b.len().saturating_sub(4) {
                    if &b[i..i + 4] == b"k16:" {
                        b[i + 3] ^= 1;
                    }
                }
            }
        }
        let d = scratch(&format!("v010-up-{name}"));
        for check in CHECKS {
            let opts = Options {
                one_file: !held.is_empty(),
                ..opts(false, check)
            };
            refused_as_found(&d, &store, opts, &format!("{name}, {check:?}"));
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}

/// A power cut at each step of the open, the store after it whole.
#[test]
fn an_upgrade_cut_at_any_step_opens_whole() {
    for &(form, cipher) in forms() {
        let store = fixture(&format!("merging/{form}"));
        let d = std::fs::canonicalize(scratch(&format!("v010-up-cut-{form}"))).unwrap();
        // The steps of an open with no cut, which removes the inputs.
        let mut steps = u64::MAX;
        let mut at = 0;
        while at <= steps {
            for mode in [cutfs::Mode::Drop, cutfs::Mode::Tear(at * 31 + 7)] {
                lay(&d, &store);
                let s = cutfs::watch(&[&d]);
                if at > 0 {
                    s.cut_at(at);
                }
                let db = Db::open(&d, opts(cipher, KeyCheck::AtOpen)).unwrap();
                if at == 0 {
                    steps = s.steps();
                    let trail = s.trail().join("\n");
                    assert!(
                        trail.contains("manifest.alt") && trail.contains("unlink"),
                        "premise: the slots and the removal are steps:\n{trail}"
                    );
                }
                db.crash();
                s.restore(mode);
                drop(s);
                let what = format!("{form}: cut at step {at} of {steps}, {mode:?}");
                reads_whole(&d, opts(cipher, KeyCheck::AtOpen), &what);
            }
            at += 1;
        }
        assert!(steps > 8, "premise: {form}: {steps} steps");
        std::fs::remove_dir_all(&d).unwrap();
    }
}

/// What the layer calls the calls that open, write and sync a slot.
const CALLS: [&str; 4] = ["create", "pwrite", "fdatasync", "fsync"];

/// Each opening, write and sync of a slot refused in turn, by an error of the device
/// and by a full disk: an open that fails has removed no segment, and the
/// next one takes the store whole.
#[test]
fn an_upgrade_whose_slot_is_refused_has_removed_nothing() {
    for &(form, cipher) in forms() {
        let store = fixture(&format!("merging/{form}"));
        let d = std::fs::canonicalize(scratch(&format!("v010-up-fault-{form}"))).unwrap();
        let slot = |p: &Path| {
            let n = p.file_name().unwrap_or_default();
            n == "manifest" || n == "manifest.alt"
        };
        let mut calls = 0;
        let mut writes = BTreeSet::<PathBuf>::new();
        for errno in [0, libc::EIO, libc::ENOSPC] {
            for n in 1..=calls.max(1) {
                lay(&d, &store);
                let s = cutfs::watch(&[&d]);
                let seen = Arc::new(AtomicU64::new(0));
                let asked = seen.clone();
                s.fault(Box::new(move |what, p| {
                    let of_slot = slot(p) && CALLS.contains(&what);
                    let hit = of_slot && asked.fetch_add(1, SeqCst) + 1 == n;
                    (hit && errno != 0).then_some(errno)
                }));
                let opened = Db::open(&d, opts(cipher, KeyCheck::AtOpen));
                if errno == 0 {
                    calls = seen.load(SeqCst);
                    writes.extend(
                        s.trail()
                            .iter()
                            .filter(|l| l.contains("write"))
                            .filter_map(|l| l.split_whitespace().last())
                            .map(PathBuf::from)
                            .filter(|p| slot(p)),
                    );
                    assert_eq!(writes.len(), 2, "premise: both slots written: {writes:?}");
                    opened.unwrap().crash();
                    continue;
                }
                let what = format!("{form}: call {n} of {calls} on a slot fails with {errno}");
                let e = opened.map(drop).expect_err(&what);
                assert_eq!(s.faults(), 1, "premise: {what}");
                drop(s);
                let after = files(&d);
                for (n, b) in store.iter().filter(|(n, _)| !n.starts_with("manifest")) {
                    assert!(after.get(n) == Some(b), "{what}: {n} is not as found ({e})");
                }
                reads_whole(&d, opts(cipher, KeyCheck::AtOpen), &what);
            }
        }
        assert!(calls >= 8, "premise: {form}: {calls} calls");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
