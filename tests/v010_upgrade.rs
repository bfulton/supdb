//! The open that takes a store release 0.1.0 wrote and writes its manifest
//! slots anew: it decides first. Refused, it leaves every file as it found
//! it, the older slot among them; cut or failed at any step, it leaves a
//! store that opens to what was acknowledged.
//!
//! `tests/data/v0.1.0/merging` holds a store as a kill of 0.1.0 left it
//! between a merge's manifest and the unlink of the merge's inputs
//! (`gen.rs`): the slot `manifest` names the output, `manifest.alt` the
//! inputs, which stand, and each reads whole. `sealed` holds one killed
//! between a seal and the retirement of its log file: `manifest.alt` names the
//! sealed pieces, `manifest` the partitions before them, and the log that
//! stands the rest. `merged` holds one in one file closed behind a merge:
//! `manifest` names the output, and `manifest.alt` the inputs, whose bytes are
//! still at the places it lists. The other stores there are `tests/v010.rs`'s.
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

/// Each kind of kill (`merging`, `sealed`) in each form.
fn both_kinds() -> impl Iterator<Item = (&'static str, &'static (&'static str, bool))> {
    ["merging", "sealed"]
        .into_iter()
        .flat_map(|k| forms().iter().map(move |f| (k, f)))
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

/// Where in the data file of a store in one file a page begins that holds
/// anything, behind the file's head.
fn pages(store: &Files) -> Vec<usize> {
    let data = &store["store.one"];
    let held = |at: &usize| data[*at..].iter().take(4096).any(|b| *b != 0);
    (4096..data.len()).step_by(4096).filter(held).collect()
}

/// The pages the inputs of the merge of `merged` begin at: those whose loss
/// an open by the older slot alone names a segment for.
fn inputs_begin(store: &Files, cipher: bool) -> Vec<usize> {
    let d = scratch("v010-up-begin");
    let mut by_older = store.clone();
    by_older
        .remove("manifest")
        .expect("premise: the newer slot");
    let begins = |at: &usize| {
        let mut bad = by_older.clone();
        bad.get_mut("store.one").unwrap()[at + 64] ^= 1;
        lay(&d, &bad);
        let open = Db::open(&d, opts(cipher, KeyCheck::AtOpen)).map(Db::crash);
        open.is_err_and(|e| e.to_string().contains("which"))
    };
    let at: Vec<usize> = pages(store).into_iter().filter(begins).collect();
    std::fs::remove_dir_all(&d).unwrap();
    assert_eq!(at.len(), 4, "premise: two partitions and two pieces");
    at
}

fn is_segment(n: &str) -> bool {
    (n.starts_with("x-") && !n.ends_with(".o")) || n.ends_with(".sup")
}

/// Whether the store in `d` opens and serves the forty records, by a scan and
/// by each key's read.
fn serves(d: &Path, opts: Options) -> bool {
    let Ok(db) = Db::open(d, opts) else {
        return false;
    };
    let mut keys = 0;
    let scanned = db.scan(b"", usize::MAX, common::kv(&mut |_, _| keys += 1));
    let whole = scanned.is_ok()
        && keys == 40
        && (0..40u8).all(|i| {
            let mut read = Vec::new();
            let key = format!("key{i:05}");
            let ok = db.read_all(key.as_bytes(), vf(&mut |v| read.push(v.to_vec())));
            let len = if i % 4 == 0 { 1000 } else { 100 };
            ok.is_ok() && read == [vec![i; len]]
        });
    db.crash();
    whole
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

/// A byte damaged anywhere in any segment, of a store whose records the older
/// slot reaches by the inputs of a merge or by the log: where that slot reads
/// the store whole, the open serves it whole or leaves every file as found.
#[test]
fn an_upgrade_leaves_no_store_worse_than_it_found_it() {
    let kinds = [
        ("merging", "manifest"),
        ("sealed", "manifest.alt"),
        ("merged", "manifest"),
    ];
    for &(form, cipher) in forms() {
        for (kind, newest) in kinds {
            let store = fixture(&format!("{kind}/{form}"));
            let d = scratch(&format!("v010-up-any-{kind}-{form}"));
            let mut refused = 0;
            let segs = match kind {
                "merged" => pages(&store)
                    .into_iter()
                    .map(|at| ("store.one".to_string(), at..at + 4096))
                    .collect(),
                _ => store
                    .iter()
                    .filter(|(n, _)| is_segment(n))
                    .map(|(n, b)| (n.clone(), 0..b.len()))
                    .collect::<Vec<_>>(),
            };
            for (seg, bytes) in &segs {
                for at in bytes.clone().step_by(331) {
                    let mut bad = store.clone();
                    bad.get_mut(seg).unwrap()[at] ^= 1;
                    let mut by_older = bad.clone();
                    by_older.remove(newest);
                    lay(&d, &by_older);
                    if !serves(&d, opts(cipher, KeyCheck::AtOpen)) {
                        continue;
                    }
                    for check in [KeyCheck::AtOpen, KeyCheck::AtFirstRead] {
                        lay(&d, &bad);
                        if serves(&d, opts(cipher, check)) {
                            continue;
                        }
                        refused += 1;
                        let after = files(&d);
                        assert!(
                            after == bad,
                            "{kind}, {form}, {check:?}: a byte of {seg} at {at}: the older slot \
                             read the store whole, and the open left another"
                        );
                    }
                }
            }
            println!("{kind}, {form}: {refused} refused");
            assert!(refused > 20, "premise: {kind}, {form}: {refused} refused");
            std::fs::remove_dir_all(&d).unwrap();
        }
    }
}

/// An upgrade reads whole the segments the older slot does not name and no
/// other, and an open of a store of this version's none for that slot.
#[test]
fn an_upgrade_reads_whole_what_the_older_slot_does_not_name() {
    let clear = fixture("sealed/clear");
    let piece = clear.iter().find(|(n, _)| n.starts_with("seg-"));
    let piece = piece.expect("premise: a sealed piece").1.len() as u64;
    for &(form, cipher) in forms() {
        let d = scratch("v010-up-whole");
        lay(&d, &fixture(&format!("sealed/{form}")));
        let db = Db::open(&d, opts(cipher, KeyCheck::AtOpen)).unwrap();
        // The piece's ten values of 1,000 bytes, and under a cipher all of it.
        let want = if cipher { piece } else { 10_000 };
        assert_eq!(db.seal_waits().open_read_whole, want, "{form}: read whole");
        db.close().unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
    // In one file by the inputs' bytes, still at their places.
    for &(form, cipher) in forms() {
        let d = scratch("v010-up-room");
        let store = fixture(&format!("merged/{form}"));
        lay(&d, &store);
        let db = Db::open(&d, opts(cipher, KeyCheck::AtOpen)).unwrap();
        let read = db.seal_waits().open_read_whole;
        assert!(read == 10_000 || cipher && read > 10_000, "{form}: {read}");
        db.close().unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
    let d = scratch("v010-up-count");
    lay(&d, &clear);
    let opts = opts(false, KeyCheck::AtOpen);
    let mut db = Db::open(&d, opts.clone()).unwrap();
    // The same shape in this version: a sealed piece the older slot does not
    // name, and a run, for which the open checks the segments.
    db.put(b"key00000", &[9; 1000]);
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    for i in 0..200 {
        db.append(format!("run{i:05}").as_bytes(), b"value");
        db.commit().unwrap();
    }
    db.crash();
    let left = files(&d);
    let names = |slot: &str| common::plain_slot(&left[slot]).unwrap().names;
    assert_ne!(
        names("manifest"),
        names("manifest.alt"),
        "premise: a seal between"
    );
    let run = |n: &&String| n.starts_with("direct-") && !left[*n].is_empty();
    assert_eq!(left.keys().filter(run).count(), 1, "premise: a run stands");
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(
        db.seal_waits().open_read_whole,
        0,
        "no slot is written over"
    );
    db.close().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

/// `store` with its older slot leading nowhere: of `merging` the inputs gone,
/// as the merge's last step leaves it, and of `sealed` the log file, retired
/// behind the next.
fn with_no_older_way(kind: &str, form: &str, cipher: bool) -> Files {
    let mut store = fixture(&format!("{kind}/{form}"));
    if kind == "merging" {
        let [inputs, _] = inputs_and_outputs(&store, cipher);
        store.retain(|n, _| !inputs.contains(n));
    } else {
        store.remove("wal-00000000").expect("premise: the log");
        store.insert("wal-00000001".into(), Vec::new());
    }
    store
}

/// Where the older slot leads nowhere, an upgrade reads no segment whole: the
/// inputs of a merge gone, or in one file their room given away, the log
/// retired or begun past where that slot covers, the slot missing, or torn.
#[test]
fn an_upgrade_reads_none_whole_where_the_older_slot_leads_nowhere() {
    let d = scratch("v010-up-nowhere");
    let read = |store: &Files, cipher: bool, what: &str| {
        for check in [KeyCheck::AtOpen, KeyCheck::AtFirstRead] {
            lay(&d, store);
            let db = Db::open(&d, opts(cipher, check)).unwrap_or_else(|e| panic!("{what}: {e}"));
            let read = db.seal_waits().open_read_whole;
            assert_eq!(read, 0, "{what}, {check:?}: read whole");
            db.close().unwrap();
        }
    };
    for (kind, &(form, cipher)) in both_kinds() {
        let store = with_no_older_way(kind, form, cipher);
        read(&store, cipher, &format!("{kind}, {form}"));
    }
    for &(form, cipher) in forms() {
        let mut store = fixture(&format!("sealed/{form}"));
        let torn = store.get_mut("manifest").unwrap();
        let mid = torn.len() / 2;
        torn[mid] ^= 1;
        read(&store, cipher, &format!("{form}, the older slot torn"));
        store.remove("manifest");
        read(&store, cipher, &format!("{form}, one slot"));
    }
    // One file, and another's bytes at the place of any one input.
    for &(form, cipher) in forms() {
        let store = fixture(&format!("merged/{form}"));
        for at in inputs_begin(&store, cipher) {
            let mut gone = store.clone();
            gone.get_mut("store.one").unwrap()[at + 64] ^= 1;
            read(&gone, cipher, &format!("{form}, the room at {at} given"));
        }
    }
    // A log that begins past where the older slot covers: that slot's covered
    // sequence, first of its body, taken below the log's first frame.
    let mut store = fixture("files-clear/store");
    let slot = store.get_mut("manifest.alt").unwrap();
    assert_eq!(
        slot[25..33],
        829u64.to_le_bytes(),
        "premise: what it covers"
    );
    slot[25..33].copy_from_slice(&800u64.to_le_bytes());
    let end = 25 + u32::from_le_bytes(slot[17..21].try_into().unwrap()) as usize;
    let crc = common::crc32c_from(common::crc32c_from(0, &slot[9..17]), &slot[25..end]);
    slot[21..25].copy_from_slice(&crc.to_le_bytes());
    let taken = common::plain_slot(slot).expect("premise: the slot reads");
    assert_eq!(taken.covered, 800, "premise: and covers less");
    read(&store, false, "the log begins past the older slot");
    std::fs::remove_dir_all(&d).unwrap();
}

/// And a value block damaged there is answered at the reads of that block:
/// the store opens and serves every other record.
#[test]
fn a_damaged_value_refuses_no_store_the_older_slot_cannot_read() {
    for kind in ["merging", "sealed"] {
        let store = with_no_older_way(kind, "clear", false);
        let d = scratch(&format!("v010-up-value-{kind}"));
        let mut blocks = 0;
        for seg in store.keys().filter(|n| is_segment(n)) {
            let of_one = |w: &[u8]| w[0] != 0 && w.iter().all(|x| *x == w[0]);
            let Some(at) = store[seg].windows(200).position(of_one) else {
                continue;
            };
            blocks += 1;
            let mut bad = store.clone();
            bad.get_mut(seg).unwrap()[at] ^= 1;
            for check in [KeyCheck::AtOpen, KeyCheck::AtFirstRead] {
                let what = format!("{kind}, {check:?}: a value of {seg}");
                lay(&d, &bad);
                let db = Db::open(&d, opts(false, check)).unwrap_or_else(|e| panic!("{what}: {e}"));
                let mut refused = 0;
                for i in 0..40u8 {
                    let mut read = Vec::new();
                    let key = format!("key{i:05}");
                    match db.read_all(key.as_bytes(), vf(&mut |v| read.push(v.to_vec()))) {
                        Err(_) => refused += 1,
                        Ok(_) => {
                            let len = if i % 4 == 0 { 1000 } else { 100 };
                            assert_eq!(read, [vec![i; len]], "{what}: {key}");
                        }
                    }
                }
                assert!((1..=5).contains(&refused), "{what}: {refused} refused");
                // A close would merge the block, and be refused by it.
                db.crash();
            }
        }
        assert!(blocks > 0, "premise: {kind}: a segment with value blocks");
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
    for (kind, &(form, cipher)) in both_kinds() {
        let store = fixture(&format!("{kind}/{form}"));
        let form = format!("{kind}, {form}");
        let d = std::fs::canonicalize(scratch("v010-up-cut")).unwrap();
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
                        trail.contains("manifest.alt")
                            && (kind == "sealed" || trail.contains("unlink")),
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
    for (kind, &(form, cipher)) in both_kinds() {
        let store = fixture(&format!("{kind}/{form}"));
        let form = format!("{kind}, {form}");
        let d = std::fs::canonicalize(scratch("v010-up-fault")).unwrap();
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
