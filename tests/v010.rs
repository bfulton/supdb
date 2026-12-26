//! Stores the released v0.1.0 wrote, opened by today's engine.
//!
//! `tests/data/v0.1.0/` holds four stores the tag made (`make.sh` rebuilds
//! them, `gen.rs` is the program it runs): of files and in one file, each
//! in the clear and under the tests' cipher. Each holds partitions, a
//! level-0 piece over them, log frames past the last seal under a seal
//! that never landed, and a run of ordered ingest its writer was killed
//! in with SIGKILL. `expected.txt` beside each says every key's values and
//! which batches of the run returned from their commit.
//!
//! Each test opens a copy of a store, reads every key against what is
//! expected, holds the killed run to every commit that returned and the
//! one in flight to whole or absent, then writes, reopens and reads again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use supdb::{Db, Encryption, Options};

mod common;
use common::{kv, vf};

type Values = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

/// A batch of the run: whether its commit returned, and its keys and values.
type Batch = (bool, Vec<(Vec<u8>, Vec<u8>)>);

/// What `expected.txt` says of a store.
struct Expected {
    /// The key byte of the test cipher, 0 for a store in the clear.
    cipher: u8,
    /// Every key and its values, from commits that returned before the
    /// run began.
    keys: Values,
    /// The run's batches in order. The last one began and may not have
    /// returned.
    batches: Vec<Batch>,
}

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/v0.1.0")
        .join(name)
}

fn expected(name: &str) -> Expected {
    let text = std::fs::read_to_string(fixture(name).join("expected.txt")).unwrap();
    let mut e = Expected {
        cipher: u8::MAX,
        keys: Values::new(),
        batches: Vec::new(),
    };
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut w = line.split(' ');
        match w.next().unwrap() {
            "cipher" => e.cipher = w.next().unwrap().parse().unwrap(),
            "key" => {
                let k = unhex(w.next().unwrap());
                let vs = w.map(unhex).collect();
                assert!(e.keys.insert(k, vs).is_none(), "a key listed twice");
            }
            "batch" => {
                let n: usize = w.next().unwrap().parse().unwrap();
                assert_eq!(n, e.batches.len(), "batches in order");
                let acked = match w.next().unwrap() {
                    "acked" => true,
                    "maybe" => false,
                    s => panic!("a batch {s}"),
                };
                let kvs = w
                    .map(|p| {
                        let (k, v) = p.split_once('=').unwrap();
                        (unhex(k), unhex(v))
                    })
                    .collect();
                e.batches.push((acked, kvs));
            }
            s => panic!("a line of {s}"),
        }
    }
    // The premise: the fixture says what the test holds it to.
    assert_ne!(e.cipher, u8::MAX, "no cipher line");
    assert!(e.keys.len() > 500, "{} keys", e.keys.len());
    let acked = e.batches.iter().filter(|b| b.0).count();
    assert!(acked >= 1, "no batch of the run returned");
    assert!(
        e.batches[..acked].iter().all(|b| b.0) && !e.batches[acked].0,
        "the returned batches, then the one in flight, last"
    );
    e
}

/// A copy of the fixture's store, since an open writes to it.
fn copy(name: &str) -> PathBuf {
    copy_as(name, name)
}

/// `copy` to a directory named for `test`, for a second test of one store.
fn copy_as(name: &str, test: &str) -> PathBuf {
    let d = common::scratch(&format!("v010-{test}"));
    for f in std::fs::read_dir(fixture(name).join("store")).unwrap() {
        let f = f.unwrap();
        std::fs::copy(f.path(), d.join(f.file_name())).unwrap();
    }
    d
}

/// The test cipher, as `tests/cipher.rs` makes it today and v0.1.0's
/// `tests/cipher.rs` made it.
#[cfg(all(target_os = "linux", feature = "cipher"))]
fn cipher(n: u8) -> supdb::StoreCipher {
    supdb::StoreCipher::new(common::Gcm::new(&[n; 32]), common::Gcm::new).key_id(u64::from(n))
}

fn options(one_file: bool, n: u8) -> Options {
    let encryption = if n == 0 {
        Encryption::None
    } else {
        #[cfg(all(target_os = "linux", feature = "cipher"))]
        {
            Encryption::Cipher(cipher(n))
        }
        #[cfg(not(all(target_os = "linux", feature = "cipher")))]
        unreachable!("a store under a cipher is opened on Linux alone, by a build with the cipher")
    };
    Options {
        one_file,
        encryption,
        ..common::machine_options()
    }
}

/// Every key of `want` reads its values, and a scan of the whole store
/// lists exactly `want`'s keys and values in order.
fn hold_to(db: &Db, want: &Values, what: &str) {
    for (k, vs) in want {
        let mut got = Vec::new();
        db.read_all(k, vf(&mut |v| got.push(v.to_vec())))
            .unwrap_or_else(|e| panic!("{what}: read of {k:02x?}: {e}"));
        assert_eq!(&got, vs, "{what}: the values of {k:02x?}");
    }
    let mut seen = Values::new();
    let mut order = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| {
            if order.last().map(Vec::as_slice) != Some(k) {
                order.push(k.to_vec());
            }
            seen.entry(k.to_vec()).or_default().push(v.to_vec());
        }),
    )
    .unwrap();
    assert!(
        order.windows(2).all(|w| w[0] < w[1]),
        "{what}: the scan's keys in order, once each"
    );
    assert_eq!(seen.len(), want.len(), "{what}: the scan's count of keys");
    for ((sk, sv), (wk, wv)) in seen.iter().zip(want) {
        assert_eq!((sk, sv), (wk, wv), "{what}: the scan");
    }
}

/// The store's premise as the names of its directory show it.
fn premise(dir: &Path, one_file: bool, n: u8) {
    let names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let has = |p: &str| names.iter().any(|f| f.starts_with(p));
    assert!(has("wal-"), "no log: {names:?}");
    assert!(has("manifest"), "no manifest: {names:?}");
    assert_eq!(has("supdb.cipher"), n != 0, "{names:?}");
    if one_file {
        assert!(has("store.one"), "{names:?}");
    } else if n == 0 {
        // Partitions, a level-0 piece over them, and the run's file.
        assert!(
            names.iter().filter(|f| f.starts_with("par-")).count() >= 2,
            "{names:?}"
        );
        assert!(has("pcs-"), "no level-0 piece: {names:?}");
        assert!(
            names
                .iter()
                .any(|f| f.starts_with("direct-") && f.ends_with(".tmp")),
            "{names:?}"
        );
    }
}

/// What the store `e` describes holds once opened as `db`: its keys, its
/// acknowledged batches of ordered ingest, and the batch in flight at the
/// kill whole or absent, as `db` reads it.
fn opened_holds(db: &Db, e: &Expected, name: &str) -> Values {
    let mut want = e.keys.clone();
    let (flight, acked) = e.batches.split_last().unwrap();
    for (_, kvs) in acked {
        for (k, v) in kvs {
            assert!(want.insert(k.clone(), vec![v.clone()]).is_none());
        }
    }
    // The batch in flight at the kill: whole or absent.
    let present = flight
        .1
        .iter()
        .filter(|(k, _)| db.read_all(k, vf(&mut |_| {})).unwrap() > 0)
        .count();
    assert!(
        present == 0 || present == flight.1.len(),
        "{name}: the batch in flight is {present} of {} keys",
        flight.1.len()
    );
    if present > 0 {
        for (k, v) in &flight.1 {
            want.insert(k.clone(), vec![v.clone()]);
        }
    }
    want
}

/// A hole at the first record of a v0.1.0 store's log under a cipher,
/// whose header holds no link, under a slot that says no place: the walk
/// looks past it and takes the record behind it, whose batch begins at the
/// sequence the manifest covers up to. The store holds what it held.
#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_look_past_a_hole_at_a_v010_logs_first_record_takes_the_record_behind_it() {
    let name = "files-cipher";
    let e = expected(name);
    let d = copy_as(name, "hole-first");
    premise(&d, false, e.cipher);
    let log = d.join("wal-00000002");
    let mut bytes = std::fs::read(&log).unwrap();
    // The first record past the header, and the one behind it, in the
    // file's first page: v0.1.0's sealed header, then the page's own.
    let (first, second) = (92, 2704);
    let len = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    assert_eq!(
        first + 4 + 12 + len(first) + 16,
        second,
        "the premise: the first record's length lands on the second"
    );
    let count = u32::from_le_bytes(bytes[second + 12..second + 16].try_into().unwrap());
    bytes[first..first + 4].copy_from_slice(&0x7fff_ffffu32.to_le_bytes());
    bytes[first + 4..first + 12].copy_from_slice(&[0xa5; 8]);
    bytes[first + 12..first + 16].copy_from_slice(&count.wrapping_sub(1).to_le_bytes());
    std::fs::write(&log, &bytes).unwrap();
    let db = Db::open(&d, options(false, e.cipher)).unwrap_or_else(|err| panic!("open: {err}"));
    // Each walk of the log the open makes looks past the hole once.
    let looked = db.cipher_counts().unwrap().looked_past;
    assert!(
        looked > 0,
        "the look took the record behind the hole: {looked}"
    );
    let want = opened_holds(&db, &e, name);
    hold_to(&db, &want, "the hole at the first record");
    db.close().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

/// A v0.1.0 store whose log's header is not a log's is refused with every
/// file as found, its manifest slots still v0.1.0's to read: an open of
/// that release's store writes both slots anew, and it does so only once
/// it has read the logs. With the header put back the store opens.
#[test]
fn a_v010_store_with_a_damaged_log_header_is_refused_with_its_slots_as_found() {
    let ciphers: &[&str] = if cfg!(all(target_os = "linux", feature = "cipher")) {
        &["files-clear", "files-cipher"]
    } else {
        &["files-clear"]
    };
    let policies = [
        supdb::SyncPolicy::Always,
        supdb::SyncPolicy::EveryN(1000),
        supdb::SyncPolicy::Explicit,
    ];
    for (&name, sync) in ciphers.iter().flat_map(|n| policies.map(|p| (n, p))) {
        let e = expected(name);
        let d = copy_as(name, &format!("bad-header-{name}"));
        premise(&d, false, e.cipher);
        let opts = || Options {
            sync,
            ..options(false, e.cipher)
        };
        let files = || {
            let mut v: Vec<_> = std::fs::read_dir(&d)
                .unwrap()
                .map(|f| f.unwrap())
                .map(|f| (f.file_name(), std::fs::read(f.path()).unwrap()))
                .filter(|(n, _)| n != "LOCK")
                .collect();
            v.sort();
            v
        };
        let log = d.join("wal-00000002");
        let whole = std::fs::read(&log).unwrap();
        // Its first page alone, so that no page header behind it names a
        // commit past the slot.
        let mut bad = whole[..whole.len().min(4096)].to_vec();
        bad[..8].copy_from_slice(b"not log!");
        std::fs::write(&log, &bad).unwrap();
        let found = files();
        Db::open(&d, opts())
            .err()
            .expect("a log whose header is not a log's");
        let changed: Vec<_> = files()
            .into_iter()
            .zip(&found)
            .filter(|(a, b)| a != *b)
            .map(|(a, _)| a.0)
            .collect();
        assert!(
            files() == found,
            "{name}: the refused open changed {changed:?}"
        );
        std::fs::write(&log, &whole).unwrap();
        let db = Db::open(&d, opts()).unwrap();
        let want = opened_holds(&db, &e, name);
        hold_to(&db, &want, "the header put back");
        db.close().unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
}

/// The store read under each check of its key sections (`KeyCheck`): its
/// segments' ordered indexes carry no facts, and under `AtFirstRead` its
/// level-0 pieces are opened verified and their facts written back.
fn reads_the_v010_store(name: &str, one_file: bool) {
    for check in [
        supdb::KeyCheck::AtOpen,
        supdb::KeyCheck::AtFirstRead,
        supdb::KeyCheck::Never,
    ] {
        reads_the_v010_store_under(name, one_file, check);
    }
}

fn reads_the_v010_store_under(fixture: &str, one_file: bool, check: supdb::KeyCheck) {
    let e = expected(fixture);
    let d = copy(fixture);
    let name = &format!("{fixture} under {check:?}");
    premise(&d, one_file, e.cipher);
    let opts = || Options {
        key_check: check,
        ..options(one_file, e.cipher)
    };

    let mut db = Db::open(&d, opts()).unwrap_or_else(|err| panic!("{name}: open: {err}"));
    let mut want = opened_holds(&db, &e, name);
    hold_to(&db, &want, &format!("{name}: opened"));

    // Writes over every part: a partition's key, the level-0 piece's, the
    // log's, the run's, the empty key, and a key above all of them.
    let mut writes: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    for (i, k) in want.keys().step_by(29).enumerate() {
        let v = if i % 3 == 2 {
            None
        } else {
            Some(format!("today-{i}").into_bytes())
        };
        writes.push((k.clone(), v));
    }
    writes.push((Vec::new(), Some(b"today-empty".to_vec())));
    writes.push((e.batches[0].1[0].0.clone(), Some(b"today-run".to_vec())));
    let mut above = want.keys().next_back().unwrap().clone();
    above.extend_from_slice(b"-today");
    writes.push((above, Some(b"today-above".to_vec())));
    for (k, v) in writes {
        match v {
            Some(v) => {
                db.append(&k, &v);
                want.entry(k).or_default().push(v);
            }
            None => {
                db.delete(&k);
                want.remove(&k);
            }
        }
    }
    db.commit().unwrap();
    hold_to(&db, &want, &format!("{name}: written"));
    db.close().unwrap();

    let db = Db::open(&d, opts()).unwrap_or_else(|err| panic!("{name}: reopen: {err}"));
    hold_to(&db, &want, &format!("{name}: reopened"));
    db.close().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

/// A store of v0.1.0's `manifest_pending`, whose newest slot marks a name
/// pending, is refused in words with every file as it was found.
fn refuses_a_slot_that_marks_a_name_pending(form: &str, n: u8) {
    let from = fixture("pending").join(form);
    let d = common::scratch(&format!("v010-pending-{form}"));
    let files = |d: &Path| -> BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(d)
            .unwrap()
            .map(|f| f.unwrap())
            .map(|f| {
                let name = f.file_name().into_string().unwrap();
                (name, std::fs::read(f.path()).unwrap())
            })
            .collect()
    };
    let found = files(&from);
    let has = |n: &str| found.contains_key(n);
    assert!(
        has("manifest") && has("manifest.alt") && has("wal-00000001") && !has("wal-00000000"),
        "premise: two slots and the later log: {:?}",
        found.keys()
    );
    for (name, bytes) in &found {
        std::fs::write(d.join(name), bytes).unwrap();
    }
    let e = Db::open(&d, options(false, n))
        .map(drop)
        .expect_err("a slot that marks a name pending is refused");
    assert_eq!(e.kind(), supdb::ErrorKind::Unsupported, "{e}");
    let e = e.to_string();
    assert!(
        e.contains("names a segment not yet durable") && e.contains("with 0.1.0 first"),
        "{e}"
    );
    assert!(files(&d) == found, "the refused open changed the directory");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_v010_slot_that_marks_a_name_pending_is_refused() {
    refuses_a_slot_that_marks_a_name_pending("clear", 0);
}

#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_v010_slot_that_marks_a_name_pending_is_refused_under_a_cipher() {
    refuses_a_slot_that_marks_a_name_pending("cipher", 7);
}

/// The forms built over v0.1.0's partitions, whose key indexes hash by
/// FNV-1a: each form's filter is asked by the word the source segment's
/// index takes (`ZFilter::Fnv`), so every key reads through the forms and
/// a key the store does not hold is answered absent by them.
#[test]
fn forms_over_a_v010_stores_partitions_read_as_its_records() {
    let name = "files-clear";
    let e = expected(name);
    let d = copy_as(name, "forms");
    premise(&d, false, 0);
    let mut db = Db::open(
        &d,
        Options {
            zpages: supdb::ZPages::Always,
            zpages_min_bytes: 0,
            ..options(false, 0)
        },
    )
    .unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    // Forms of the block body, which carry the filter, over partitions of
    // the old hash (a partition backed by blocks declines a form).
    assert!(
        c.form_files > c.stride_files && c.form_files + c.declined_block_backed == c.partitions,
        "forms over the partitions of the old hash: {c:?}"
    );
    let before = db.zpage_counts();
    let mut absent = 0;
    for (k, vs) in &e.keys {
        let mut got = Vec::new();
        db.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
        assert_eq!(&got, vs, "the values of {k:02x?}");
        let mut beside = k.clone();
        beside.push(0);
        if !e.keys.contains_key(&beside) {
            assert_eq!(db.read_all(&beside, vf(&mut |_| {})).unwrap(), 0);
            absent += 1;
        }
    }
    let after = db.zpage_counts();
    assert!(absent > 0);
    assert!(
        after.reads > before.reads,
        "reads through the forms: {before:?} {after:?}"
    );
    db.close().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_v010_store_of_files_reads_and_writes() {
    reads_the_v010_store("files-clear", false);
}

#[test]
fn a_v010_store_in_one_file_reads_and_writes() {
    reads_the_v010_store("onefile-clear", true);
}

#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_v010_store_of_files_under_a_cipher_reads_and_writes() {
    reads_the_v010_store("files-cipher", false);
}

#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_v010_store_in_one_file_under_a_cipher_reads_and_writes() {
    reads_the_v010_store("onefile-cipher", true);
}
