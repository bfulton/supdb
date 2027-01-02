//! A store under a cipher the caller supplies (`Encryption::Cipher`,
//! `supdb::db::vault`), under a real one.
//!
//! `src/db/vault.rs` holds the layer's own pieces to its unit tests, under a
//! stand-in cipher: the memory files, the envelopes, the sealed manifest and
//! the sealed log. What is held here is the store: that it reads as a plain
//! store reads, that nothing it was given is in its directory in the clear,
//! names included, that it refuses what is not it, that a byte changed
//! anywhere is refused or is the log's end, and that what a crash leaves
//! opens.
//!
//! Linux only, as the store under a cipher is: elsewhere the binary holds
//! no test.

#![cfg(feature = "cipher")]
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use supdb::{Db, Encryption, Options, StoreCipher, Upkeep};

mod common;
use common::{kv, log_stream, log_unstream, marker_as_v2, store_key_of, vf, Gcm};

fn cipher(n: u8) -> StoreCipher {
    StoreCipher::new(Gcm::new(&[n; 32]), Gcm::new).key_id(u64::from(n))
}

fn under(n: u8) -> Options {
    Options {
        encryption: Encryption::Cipher(cipher(n)),
        ..small()
    }
}

/// The engine's options as the tests' switches have them: the store's
/// envelopes files of its data file under `SUPDB_TEST_ONEFILE=1`
/// (`Options::one_file`), and files of the directory otherwise; and the
/// memory stated, as in `common::options`.
fn base() -> Options {
    Options {
        one_file: common::one_file_switch(),
        memory_budget: Some(common::ROOM),
        ..common::defaults()
    }
}

/// Seals and partitions of a quarter megabyte, so that a test's few
/// megabytes leave a log, pieces, several merged partitions -- whose names
/// carry their fences -- and their indexes behind.
fn small() -> Options {
    Options {
        seal_bytes: 256 << 10,
        partition_bytes: Some(256 << 10),
        l0_trigger: 2,
        ..base()
    }
}

/// One at a time, for the tests that hold a cache to its budget and a
/// slack: what the cache holds past its budget is what its readers read
/// while the thread that gives back was off its core, and four of these
/// at once on four cores are each other's reason for that. Alone the
/// larger store's peak sat under its bound in every run, and with three
/// more of its kind beside it, 3% over in one.
fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static QUIET: std::sync::Mutex<()> = std::sync::Mutex::new(());
    QUIET
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The names in `dir` itself: what a search of the device reads, and what
/// a copy of the directory is made of.
fn dir_names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// The names of the store's files wherever it keeps them: the directory's
/// own and, for a store kept in one file that is open there, the
/// envelopes its data file holds (`common::store_names`). A closed store
/// kept in one file has the directory's alone, its envelopes' names being
/// in its sealed manifest, so a test that reads them reads them while the
/// store is open.
fn names(dir: &Path) -> Vec<String> {
    common::store_names(dir)
}

/// The length of the store's file `name`, wherever it lies.
fn len_of(dir: &Path, name: &str) -> u64 {
    common::store_len(dir.join(name))
}

/// The store's files whose names `pick` takes, each with the file of the
/// directory its bytes lie in and its range there: itself from its start
/// in a store of files, and a range of the data file in a store kept in
/// one, which has to be open for the asking. For a test that changes a
/// byte of one of them.
fn places(dir: &Path, pick: impl Fn(&str) -> bool) -> Vec<(String, String, u64, u64)> {
    let picked: Vec<_> = names(dir)
        .into_iter()
        .filter(|n| pick(n))
        .map(|n| dir.join(n))
        .collect();
    let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
    common::store_places(&picked)
        .into_iter()
        .map(|(p, (file, at, len))| (name(&p), name(&file), at, len))
        .collect()
}

const MARK: &str = "IN-THE-CLEAR";

/// What every key begins with: short, so that the keys differ inside the
/// sixteen bytes a partition's fence is cut to and a plain store's
/// partitions are named by them.
const KEY_MARK: &str = "k-CLR-";

fn k(i: u32) -> Vec<u8> {
    format!("{KEY_MARK}{i:08}").into_bytes()
}

fn v(i: u32, round: u32) -> Vec<u8> {
    format!(
        "value {i} of round {round}, {MARK}, {}",
        "x".repeat((i % 50) as usize)
    )
    .into_bytes()
}

/// A value of one width for every key: what the stride form takes, with
/// the numbered keys `k` renders.
fn w(i: u32) -> Vec<u8> {
    format!("value {i:08}, {MARK}, one width").into_bytes()
}

/// A few megabytes through every way the store writes: keys in order, the
/// same keys again out of order, and enough of both for seals and the
/// merges behind them.
fn fill(db: &mut Db, n: u32) {
    for i in 0..n {
        db.append(&k(i), &v(i, 0));
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    for i in (0..n).rev().step_by(3) {
        db.put(&k(i), &v(i, 1));
        if i % 500 < 3 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
}

/// What `fill` left, read back: every key's value, and a scan of them all.
fn holds(db: &Db, n: u32) {
    for i in (0..n).step_by(7) {
        let mut got: Vec<Vec<u8>> = Vec::new();
        db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        let round = u32::from((n - 1 - i).is_multiple_of(3));
        assert_eq!(got, [v(i, round)], "key {i}");
    }
    let mut seen = 0u32;
    db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
        .unwrap();
    assert_eq!(seen, n);
}

/// Every file in `dir` that holds `needle`, by name.
fn files_holding(dir: &Path, needle: &[u8]) -> Vec<String> {
    dir_names(dir)
        .into_iter()
        .filter(|n| {
            let bytes = std::fs::read(dir.join(n)).unwrap();
            bytes.windows(needle.len()).any(|w| w == needle)
        })
        .collect()
}

/// A scan of no key answers none under a cipher: with nothing sealed, over
/// partitions, and with a piece and unsealed keys over them.
#[test]
fn a_scan_of_no_key_answers_none() {
    let dir = common::scratch_name("cipher-nokey");
    let mut db = Db::create(&dir, under(7)).unwrap();
    let key = |i: u32| format!("key-{i:06}").into_bytes();
    let read = |db: &Db, what: &str| {
        let r = db.reader().unwrap();
        for src in [&**db, &r] {
            common::scans_of_no_key(src, &key(3_000), what);
        }
    };
    let write = |db: &mut Db, step: usize| {
        for i in (0..6_000).step_by(step) {
            db.append(&key(i), &[step as u8; 200]);
        }
        db.commit().unwrap();
    };
    write(&mut db, 100);
    read(&db, "nothing sealed");
    write(&mut db, 1);
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.levels().0 > 1, "premise: {:?}", db.levels());
    read(&db, "partitions");
    db.hold_merge_start(true);
    write(&mut db, 7);
    db.seal().unwrap();
    common::wait_for("the seal's piece", || db.levels().1 > 0);
    write(&mut db, 11);
    assert!(db.levels().1 > 0, "premise: {:?}", db.levels());
    read(&db, "pieces and unsealed keys");
    db.hold_merge_start(false);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Checked as it is read (`KeyCheck::AtFirstRead`), a store under a cipher
/// opens as one checked at its open does: every chunk it decrypts is held
/// to its tag (`Bytes::authenticated`), so the open leaves no section's
/// checks to its reads and decrypts no more than the open at the open,
/// where taking the checks would have read every key section whole.
#[test]
fn a_store_under_a_cipher_checked_at_first_read_decrypts_no_more_at_its_open() {
    let n = 30_000;
    let dir = common::scratch_name("keycheck");
    {
        let mut db = Db::create(&dir, under(1)).unwrap();
        fill(&mut db, n);
        db.close().unwrap();
    }
    let open = |check: supdb::KeyCheck| {
        let db = Db::open(
            &dir,
            Options {
                key_check: check,
                ..under(1)
            },
        )
        .unwrap();
        let fills = db.cipher_counts().unwrap().cache.fills;
        let lazy = db.segments_checked_as_read();
        holds(&db, n);
        db.close().unwrap();
        (fills, lazy)
    };
    let (at_open, _) = open(supdb::KeyCheck::AtOpen);
    let (first, lazy) = open(supdb::KeyCheck::AtFirstRead);
    assert_eq!(lazy, 0, "no section's checks left to the reads");
    assert!(
        first <= at_open,
        "the open checked at first read decrypted {first} chunks, the one at the open {at_open}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store under a cipher reads as itself, before and after it is
/// reopened, and nothing it was given is in its directory: not a key, not a
/// value, and not in a file's name, where a plain store's partitions carry
/// their fences. The search has a control, the same store in the clear,
/// where it has to find all three.
#[test]
fn a_store_under_a_cipher_reads_as_itself_and_is_ciphertext_in_its_directory() {
    let n = 30_000;
    let dir = common::scratch_name("reads");
    {
        let mut db = Db::create(&dir, under(1)).unwrap();
        fill(&mut db, n);
        holds(&db, n);
        let c = db.cipher_counts().unwrap();
        assert!(c.persisted > 2, "segments reached the directory: {c:?}");
        // Kept as the tests' switch says: in the store's data file, with
        // envelopes there to count, or as files of the directory.
        assert_eq!(
            db.stats().one.is_some_and(|c| c.files > 2),
            common::one_file_switch(),
            "{:?}",
            db.stats().one
        );
        assert_eq!(
            c.cache.fills, 0,
            "and none was read back from it: the store fits its cache: {c:?}"
        );
    }
    for needle in [MARK, KEY_MARK] {
        assert!(
            files_holding(&dir, needle.as_bytes()).is_empty(),
            "{needle} in {:?}",
            files_holding(&dir, needle.as_bytes())
        );
    }
    let fence: String = KEY_MARK.bytes().map(|b| format!("{b:02x}")).collect();
    for name in names(&dir) {
        let known = name == "supdb.cipher"
            // The store lock: empty, and named alike in every store.
            || name == "LOCK"
            || name == "manifest"
            || name == "manifest.alt"
            // The data file of a store kept in one (`Options::one_file`),
            // which holds the envelopes there.
            || (name == "store.one" && common::one_file_switch())
            || (name.starts_with("wal-") && name[4..].bytes().all(|b| b.is_ascii_digit()))
            // A retired log kept to be the next one (`Options::recycle_wal`):
            // a sealed log under a number, as a live one is.
            || (name.starts_with("spare-") && name[6..].bytes().all(|b| b.is_ascii_digit()))
            || (name.starts_with("x-")
                && name[2..].trim_end_matches(".o").len() == 32
                && name[2..]
                    .trim_end_matches(".o")
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit()));
        assert!(known, "a file named {name}");
        assert!(!name.contains(&fence), "{name} carries a fence");
    }
    {
        let db = Db::open(&dir, under(1)).unwrap();
        holds(&db, n);
        let c = db.cipher_counts().unwrap();
        assert!(c.cache.fills > 0, "what was read was decrypted: {c:?}");
        assert_eq!(c.swept, 0, "a clean close leaves nothing to sweep");
    }
    // The control: in the clear, the same search finds the keys and the
    // values in the files and a fence in a name.
    let plain = common::scratch_name("reads-plain");
    {
        // A store of files, whose partitions' names are the directory's.
        let mut db = Db::create(&plain, common::files(small())).unwrap();
        fill(&mut db, n);
    }
    for needle in [MARK, KEY_MARK] {
        assert!(!files_holding(&plain, needle.as_bytes()).is_empty());
    }
    assert!(
        names(&plain).iter().any(|name| name.contains(&fence)),
        "no fence {fence} in {:?}",
        names(&plain)
    );
}

/// A value past 16 MiB held inline reads whole under a cipher, appended and
/// put: live, after a flush, and after the open that finds it, with the
/// short values beside it.
#[test]
fn a_long_inline_value_appended_or_put_reads_whole_under_a_cipher() {
    let dir = common::scratch_name("long-inline");
    let o = Options {
        inline_bytes: 32 << 20,
        ..under(1)
    };
    let long: Vec<u8> = (0..(17u32 << 20)).map(|i| (i % 251) as u8).collect();
    let mut db = Db::create(&dir, o.clone()).unwrap();
    db.append(b"a", b"short");
    db.append(b"b", &long);
    db.append(b"b", b"second");
    db.commit().unwrap();
    db.put(b"c", &long);
    db.put(b"d", b"behind");
    db.commit().unwrap();
    let check = |db: &Db, what: &str| {
        for (key, want) in [
            (b"a", &[&b"short"[..]][..]),
            (b"b", &[&long[..], b"second"]),
            (b"c", &[&long[..]]),
            (b"d", &[&b"behind"[..]]),
        ] {
            let mut got = Vec::new();
            let n = db.read_all(key, vf(&mut |v| got.push(v.to_vec()))).unwrap();
            assert_eq!(n, want.len() as u64, "{what}: {key:?}");
            assert!(got == want, "{what}: {key:?} as written");
            assert_eq!(db.count(key).unwrap(), n, "{what}: {key:?}");
        }
    };
    check(&db, "live");
    db.flush().unwrap();
    check(&db, "flushed");
    db.close().unwrap();
    let db = Db::open(&dir, o).unwrap();
    check(&db, "reopened");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A value inline in a record of 40 MiB reads whole under a cipher, where
/// every key section is read by the piece: out of a level-0 piece that lies
/// over a partition holding the key's old value, through a scan, a crash and
/// the open after it, which reads a level-0 piece's records, and a merge of
/// the piece.
#[test]
fn a_record_longer_than_any_window_reads_whole_under_a_cipher() {
    let dir = common::scratch_name("long-record");
    let o = Options {
        inline_bytes: 64 << 20,
        l0_trigger: 8,
        ..under(1)
    };
    let long: Vec<u8> = (0..(40u32 << 20)).map(|i| (i % 251) as u8).collect();
    let check = |db: &Db, what: &str| {
        let mut got = Vec::new();
        let n = db
            .read_all(b"k", vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        assert_eq!(n, 1, "{what}: the long key's values");
        assert!(
            got[0] == long,
            "{what}: a value of {} bytes read",
            got[0].len()
        );
        let mut seen = Vec::new();
        db.scan(
            b"",
            10,
            kv(&mut |k, v| seen.push((k.to_vec(), v.len(), v == &long[..]))),
        )
        .unwrap();
        assert_eq!(
            seen,
            [
                (b"a".to_vec(), 1, false),
                (b"b".to_vec(), 300 << 10, false),
                (b"k".to_vec(), long.len(), true),
                (b"y".to_vec(), 300 << 10, false),
                (b"z".to_vec(), 1, false),
            ],
            "{what}"
        );
    };
    let mut db = Db::create(&dir, o.clone()).unwrap();
    db.put(b"a", b"x");
    db.put(b"k", b"old");
    db.put(b"z", b"y");
    db.commit().unwrap();
    db.flush().unwrap();
    for round in 0..3u8 {
        db.put(b"b", &vec![round; 300 << 10]);
        if round == 0 {
            db.put(b"k", &long);
        }
        db.put(b"y", &vec![round; 300 << 10]);
        db.commit().unwrap();
        db.settle().unwrap();
    }
    let level0 = |db: &Db| db.levels().1;
    assert!(level0(&db) > 1, "the record lies in a level-0 piece");
    check(&db, "sealed");
    // A crash leaves the pieces where a close would merge them.
    db.crash();
    let mut db = Db::open(&dir, o.clone()).unwrap();
    assert!(level0(&db) > 1, "the open took the pieces as they stood");
    check(&db, "recovered");
    db.flush().unwrap();
    assert_eq!(level0(&db), 0, "the piece was merged");
    check(&db, "merged");
    db.close().unwrap();
    let db = Db::open(&dir, o).unwrap();
    check(&db, "reopened");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A directory's files, each by name with its bytes, as one moment had
/// them: taken again where the names moved under the reads, as they do
/// while a seal's thread gives an ordered index's envelope its name.
fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    loop {
        let names = dir_names(dir);
        let mut files = Vec::with_capacity(names.len());
        for n in &names {
            match std::fs::read(dir.join(n)) {
                Ok(bytes) => files.push((n.clone(), bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) => panic!("{n}: {e}"),
            }
        }
        if files.len() == names.len() && dir_names(dir) == names {
            return files;
        }
    }
}

/// `snapshot` of a directory whose store goes on: its files as they stood
/// at one moment, which is what a kill leaves. The threads of the store
/// write, rename and remove files while a copy is made -- the writer's next
/// log takes the spare one by a rename -- so a copy of the names and then of
/// each file may hold a log under neither name, or one file older than a
/// file written after it. Two copies made one after the other that hold the
/// same are the directory as it stood between them, and it is copied again
/// until they do: at a moment the store's threads stand, as the writer does
/// where it waits for a seal or a flush, and none in the middle of a commit.
fn snapshot_beside(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let copy = || {
        let mut files = Vec::new();
        for n in dir_names(dir) {
            match std::fs::read(dir.join(&n)) {
                Ok(bytes) => files.push((n, bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
                Err(e) => panic!("{n}: {e}"),
            }
        }
        Some(files)
    };
    let mut last = None;
    for _ in 0..10_000 {
        match copy() {
            Some(files) if last.as_ref() == Some(&files) => return files,
            next => last = next,
        }
    }
    panic!("{}: no two copies in a row the same", dir.display());
}

/// `snapshot_beside` of a directory that never stands still: a file under
/// one of two names, renamed from each to the other, and two files each
/// step writes in turn. Every copy holds the first under one name, and the
/// second of the pair no further on than the first. The directory stands
/// after every sixteenth step until a copy has been taken, so that a copy
/// however slow finds two alike.
#[test]
fn a_copy_beside_a_store_that_goes_on_is_of_one_moment() {
    use std::os::unix::fs::FileExt;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
    let dir = common::scratch_name("copy-beside");
    std::fs::create_dir_all(&dir).unwrap();
    let [first, second] = ["a-first", "b-second"].map(|n| {
        let f = std::fs::File::create(dir.join(n)).unwrap();
        f.write_all_at(&0u64.to_le_bytes(), 0).unwrap();
        f
    });
    std::fs::write(dir.join("spare"), b"the log").unwrap();
    let done = AtomicBool::new(false);
    let [at, taken] = [AtomicU64::new(0), AtomicU64::new(0)];
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut names = ["spare", "wal"];
            while !done.load(SeqCst) {
                let step = at.fetch_add(1, SeqCst) + 1;
                first.write_all_at(&step.to_le_bytes(), 0).unwrap();
                second.write_all_at(&step.to_le_bytes(), 0).unwrap();
                std::fs::rename(dir.join(names[0]), dir.join(names[1])).unwrap();
                names.reverse();
                std::thread::sleep(std::time::Duration::from_micros(200));
                let stood = taken.load(SeqCst);
                if step % 16 == 0 {
                    common::wait_for("a copy of the standing directory", || {
                        taken.load(SeqCst) != stood || done.load(SeqCst)
                    });
                }
            }
        });
        // Copies until the directory has gone on by so many steps; the
        // writer's end comes with a failed copy too.
        let copies = std::panic::catch_unwind(|| {
            let mut copies = Vec::new();
            while at.load(SeqCst) < 2_000 {
                copies.push(snapshot_beside(&dir));
                taken.fetch_add(1, SeqCst);
            }
            copies
        });
        done.store(true, SeqCst);
        let copies = copies.unwrap_or_else(|e| std::panic::resume_unwind(e));
        let mut steps = std::collections::BTreeSet::new();
        for files in &copies {
            let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
            assert!(
                names == ["a-first", "b-second", "spare"]
                    || names == ["a-first", "b-second", "wal"],
                "{names:?}"
            );
            let step = |i: usize| u64::from_le_bytes(files[i].1[..].try_into().unwrap());
            assert!(
                step(1) == step(0) || step(1) + 1 == step(0),
                "the first at {}, the second at {}",
                step(0),
                step(1)
            );
            steps.insert(step(0));
        }
        assert!(steps.len() > 50, "the premise: the directory went on");
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// `dir` made to hold exactly `files`.
fn restore(dir: &Path, files: &[(String, Vec<u8>)]) {
    for n in dir_names(dir) {
        std::fs::remove_file(dir.join(n)).unwrap();
    }
    for (n, bytes) in files {
        std::fs::write(dir.join(n), bytes).unwrap();
    }
}

/// What an open removes or writes between its walk of the log and its
/// replay, each of which is planted alone before an open that the log or
/// the caller's mark refuses: nothing; the marker's temp name, an envelope
/// no slot names, an envelope's temp name and a stray data file, which the
/// vault sweeps; and a slot's file gone, which the open makes. A seal's
/// or a merge's temp name and a segment no slot names are files of the
/// directory in a store in the clear alone: under a cipher they are
/// memory files, and what a crash leaves of them is the envelope here.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Due {
    Nothing,
    MarkerTemp,
    Envelope,
    EnvelopeTemp,
    DataFile,
    Slot,
}

const DUES: [Due; 6] = [
    Due::Nothing,
    Due::MarkerTemp,
    Due::Envelope,
    Due::EnvelopeTemp,
    Due::DataFile,
    Due::Slot,
];

/// `due` planted in `dir`, by the name the open is to act on: none where
/// nothing is planted, or where a store kept in one file has no such file
/// in its directory.
fn plant(dir: &Path, due: Due) -> Option<&'static str> {
    let files = !common::one_file_switch();
    let put = |name: &'static str, bytes: &[u8]| {
        std::fs::write(dir.join(name), bytes).unwrap();
        Some(name)
    };
    match due {
        Due::Nothing => None,
        Due::MarkerTemp => put(
            "supdb.cipher.tmp",
            &std::fs::read(dir.join("supdb.cipher")).unwrap(),
        ),
        Due::Envelope if files => put("x-000102030405060708090a0b0c0d0e0f", &[7; 300]),
        Due::EnvelopeTemp if files => put("x-000102030405060708090a0b0c0d0e0f.tmp", &[7; 300]),
        Due::DataFile if files => put("store.one", b""),
        Due::Envelope | Due::EnvelopeTemp | Due::DataFile => None,
        Due::Slot => {
            // The slot the open does not take: the older, or the empty one.
            let seq = |n: &str| {
                let b = std::fs::read(dir.join(n)).unwrap();
                (b.len() >= 17).then(|| u64::from_le_bytes(b[9..17].try_into().unwrap()))
            };
            let name = if seq("manifest") < seq("manifest.alt") {
                "manifest"
            } else {
                "manifest.alt"
            };
            std::fs::remove_file(dir.join(name)).unwrap();
            Some(name)
        }
    }
}

/// An open the log or the caller's mark refuses leaves the directory as
/// found -- every name, every length, every byte -- whatever the open had
/// to remove or to write before its replay. `bad` is the store refused,
/// by `refused`, in `words`; `good` is the store it was made from, which
/// `opens`. Each of `DUES` is planted alone in both: in `good`, where the
/// open must act on it, which is the premise; and in `bad`, where the
/// refused open must not.
fn refused_as_found(
    what: &str,
    dir: &Path,
    good: &[(String, Vec<u8>)],
    bad: &[(String, Vec<u8>)],
    opens: &dyn Fn() -> supdb::Result<Db>,
    refused: &dyn Fn() -> supdb::Result<Db>,
    words: &str,
) {
    let list = |s: &[(String, Vec<u8>)]| {
        s.iter()
            .map(|(n, b)| format!("{n} {}", b.len()))
            .collect::<Vec<_>>()
    };
    let mut planted = 0;
    for due in DUES {
        restore(dir, good);
        let name = plant(dir, due);
        if let Some(name) = name {
            planted += 1;
            drop(opens().unwrap_or_else(|e| panic!("{what}, {due:?}: the premise's open: {e}")));
            assert_eq!(
                dir.join(name).exists(),
                due == Due::Slot,
                "{what}, {due:?}: the premise: an open acts on {name}"
            );
        } else if due != Due::Nothing {
            continue;
        }
        restore(dir, bad);
        assert_eq!(plant(dir, due), name);
        let before = snapshot(dir);
        let e = match refused() {
            Ok(_) => panic!("{what}, {due:?}: opened"),
            Err(e) => e.to_string(),
        };
        assert!(e.contains(words), "{what}, {due:?}: refused as {e}");
        let after = snapshot(dir);
        assert!(
            after == before,
            "{what}, {due:?}: the refused open changed the directory\nbefore {:#?}\nafter {:#?}",
            list(&before),
            list(&after)
        );
    }
    // Every one that has a file in this store's directory.
    let all = if common::one_file_switch() { 2 } else { 5 };
    assert_eq!(planted, all, "{what}: the cases planted");
    restore(dir, bad);
}

/// A store under a cipher opens under that cipher and no other way, and a
/// cipher opens no store that is not under it; each refusal leaves the
/// directory as it found it, byte for byte, and the store opens after
/// them all.
#[test]
fn a_store_under_a_cipher_opens_under_no_other() {
    let n = 4_000;
    let dir = common::scratch_name("refusals");
    {
        let mut db = Db::create(&dir, under(1)).unwrap();
        fill(&mut db, n);
    }
    let before = snapshot(&dir);
    let refused = |r: supdb::Result<Db>, what: &str| {
        let e = r.err().unwrap_or_else(|| panic!("{what} was not refused"));
        assert_eq!(snapshot(&dir), before, "{what} changed the directory");
        e.to_string()
    };
    let e = refused(Db::open(&dir, small()), "an open with no cipher");
    assert!(e.contains("cipher"), "{e}");
    let e = refused(Db::open(&dir, under(2)), "an open under another key");
    assert!(e.contains("key is wrong"), "{e}");
    refused(Db::create(&dir, small()), "a plain store made over it");
    refused(Db::create(&dir, under(1)), "a second store made over it");
    assert_eq!(supdb::cipher_key_id(&dir).unwrap(), Some(1));
    holds(&Db::open(&dir, under(1)).unwrap(), n);

    // And the other way: a cipher given to a store in the clear.
    let plain = common::scratch_name("refusals-plain");
    {
        let mut db = Db::create(&plain, small()).unwrap();
        fill(&mut db, n);
    }
    let before = snapshot(&plain);
    let e = Db::open(&plain, under(1))
        .err()
        .expect("a cipher on a plain store")
        .to_string();
    assert!(e.contains("in the clear"), "{e}");
    assert!(Db::create(&plain, under(1)).is_err());
    assert_eq!(snapshot(&plain), before);
    assert_eq!(supdb::cipher_key_id(&plain).unwrap(), None);
    holds(&Db::open(&plain, small()).unwrap(), n);
}

/// A sealed manifest slot of a layout past this release's, its version
/// byte moved (`SUPDBMAE` and the byte), is a newer release's and is
/// refused as one, in words, with the directory as found, in either slot:
/// taken for a torn write, as it was, the slot beside it -- the state
/// before that release's publish -- opened as the store, a misread.
#[test]
fn a_sealed_manifest_of_a_newer_layout_is_refused_and_not_taken_for_torn() {
    let n = 2_000;
    let dir = common::scratch_name("sealed-slot-newer");
    {
        let mut db = Db::create(&dir, under(1)).unwrap();
        fill(&mut db, n);
    }
    let slots: Vec<String> = dir_names(&dir)
        .into_iter()
        .filter(|name| {
            std::fs::read(dir.join(name))
                .unwrap()
                .starts_with(b"SUPDBMAE\x02")
        })
        .collect();
    assert_eq!(slots.len(), 2, "premise: two sealed slots, {slots:?}");
    let found = snapshot(&dir);
    for slot in &slots {
        let mut bytes = std::fs::read(dir.join(slot)).unwrap();
        bytes[8] = 3;
        std::fs::write(dir.join(slot), &bytes).unwrap();
        let newer = snapshot(&dir);
        let e = Db::open(&dir, under(1))
            .err()
            .unwrap_or_else(|| panic!("{slot}: opened"));
        assert_eq!(e.kind(), supdb::ErrorKind::Unsupported, "{slot}: {e}");
        assert!(
            e.to_string().contains(
                "sealed manifest version 3 is a newer release's; this release reads up to 2"
            ),
            "{slot}: in words: {e}"
        );
        assert_eq!(
            snapshot(&dir),
            newer,
            "{slot}: a refused open changed the directory"
        );
        restore(&dir, &found);
    }
    holds(&Db::open(&dir, under(1)).unwrap(), n);
}

/// The evictor of a store's cache ends with the store, at its close and
/// at a test's crash (`Db::crash`), as a dead process's does. Left running
/// at a crash, each crashed store's evictor read the room every twenty
/// milliseconds for the rest of the process, a `mincore` over every mapped
/// block alive in it, and at the end of a test binary under
/// `SUPDB_TEST_ONEFILE` fifty-eight of them held the process's map lock
/// between them while the one store still open crawled through its
/// `mmap`s. Read off the thread's task in `/proc/self/task`, which goes a
/// moment after the join that ends it.
#[test]
fn a_stores_close_and_its_crash_each_end_its_caches_evictor() {
    let evictor = |db: &Db| {
        common::wait_for("the evictor's first look", || {
            db.cipher_counts().unwrap().cache.evictor_tid != 0
        });
        let tid = db.cipher_counts().unwrap().cache.evictor_tid;
        let task = PathBuf::from(format!("/proc/self/task/{tid}"));
        assert!(task.exists(), "the premise: the evictor {tid} runs");
        task
    };
    let gone = |task: &Path, how: &str| {
        common::wait_for(
            &format!(
                "the evictor ({}) to end with the store's {how}",
                task.display()
            ),
            || !task.exists(),
        );
    };
    for how in ["close", "crash"] {
        let dir = common::scratch_name(&format!("evictor-{how}"));
        let mut db = Db::create(&dir, under(1)).unwrap();
        fill(&mut db, 200);
        let task = evictor(&db);
        if how == "close" {
            db.close().unwrap();
        } else {
            db.crash();
        }
        gone(&task, how);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn mix(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn digest_pair(h: u64, key: &[u8], value: &[u8]) -> u64 {
    let h = mix(mix(h, &(key.len() as u32).to_le_bytes()), key);
    mix(mix(h, &(value.len() as u32).to_le_bytes()), value)
}

/// Everything a store holds, as one number.
fn digest_of(db: &Db) -> u64 {
    read_digest(db).unwrap()
}

/// `digest_of` for a store whose files may not read.
fn read_digest(db: &Db) -> supdb::Result<u64> {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |key, value| h = digest_pair(h, key, value)),
    )?;
    Ok(h)
}

fn digest_of_model(model: &BTreeMap<Vec<u8>, Vec<u8>>) -> u64 {
    model
        .iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, (key, value)| {
            digest_pair(h, key, value)
        })
}

/// Seals and partitions of sixteen kilobytes, the segment work on the
/// writer's thread: a store of a hundred kilobytes with several segments
/// and a log, small enough to open hundreds of times.
fn tiny(n: u8) -> Options {
    Options {
        encryption: Encryption::Cipher(cipher(n)),
        seal_bytes: 16 << 10,
        partition_bytes: Some(16 << 10),
        l0_trigger: 2,
        ..base()
    }
}

/// A store with a history, left as a crash leaves it: sixty commits of
/// puts over seven hundred keys, flushed into segments, then forty small
/// commits that stay under a seal and so are the log's alone when the
/// store is dropped. What the store held after each commit, as a digest:
/// every state it ever acknowledged.
fn with_a_history(dir: &Path, n: u8) -> Vec<u64> {
    let mut db = Db::create(dir, tiny(n)).unwrap();
    let mut model = BTreeMap::new();
    let mut history = vec![digest_of_model(&model)];
    let mut commit = |db: &mut Db, c: u32, puts: u32| {
        for j in 0..puts {
            let i = (c * 37 + j * 101) % 700;
            db.put(&k(i), &v(i, c));
            model.insert(k(i), v(i, c));
        }
        db.commit().unwrap();
        history.push(digest_of_model(&model));
    };
    for c in 0..60 {
        commit(&mut db, c, 30);
    }
    db.flush().unwrap();
    db.settle().unwrap();
    for c in 60..100 {
        commit(&mut db, c, 2);
    }
    assert_eq!(digest_of(&db), *history.last().unwrap());
    drop(db);
    history
}

/// The plaintext a directory's files hold under their envelopes: what a
/// store there would have to hold to hold itself whole.
fn stored_bytes(dir: &Path) -> u64 {
    names(dir)
        .iter()
        .filter(|n| n.starts_with("x-"))
        .map(|n| len_of(dir, n))
        .sum()
}

/// A cursor left standing between two of its pages holds its state and
/// none of the cache: what it hands over are its own copies, so it says at
/// each page's end that it holds nothing of a file (`Slot::page`), and the
/// writer's scan of a store several times the cache turns the cache over
/// within its budget meanwhile. Its values, to its end, are the state it
/// was made in, whatever the writer committed and published between them.
#[test]
fn a_cursor_under_a_cipher_holds_its_state_and_none_of_the_cache() {
    let _quiet = one_at_a_time();
    let n = 100_000;
    let cache: u64 = 2 << 20;
    let slack: u64 = 8 << 20;
    let dir = common::scratch_name("cursor-cache");
    let mut db = Db::create(
        &dir,
        Options {
            encryption: Encryption::Cipher(cipher(12).cache_bytes(cache)),
            ..small()
        },
    )
    .unwrap();
    fill(&mut db, n);
    let size = stored_bytes(&dir);
    assert!(
        size > 4 * cache,
        "the store is {size} bytes, not several times its cache of {cache}"
    );
    let h = db.reader().unwrap();
    let mut want = Vec::new();
    h.scan(
        b"",
        3000,
        kv(&mut |k, v| want.push((k.to_vec(), v.to_vec()))),
    )
    .unwrap();
    let mut c = h.cursor(b"", 3000);
    let mut got = Vec::new();
    let (k0, v0) = c.next_value().unwrap().expect("a first value");
    got.push((k0.to_vec(), v0.to_vec()));
    // The cursor stands between its first page and its second while the
    // writer rewrites the keys it has yet to hand over and reads the store.
    for i in 0..3000 {
        db.put(&k(i), b"rewritten");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let before = db.cipher_counts().unwrap().cache.evicted_units;
    let mut seen = 0u32;
    db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
        .unwrap();
    assert_eq!(seen, n);
    common::wait_for_with(
        || {
            let c = db.cipher_counts().unwrap().cache;
            c.held <= c.budget
        },
        || {
            format!(
                "the cache over its budget beside a standing cursor to come under it: {:?}",
                db.cipher_counts().unwrap().cache
            )
        },
    );
    // Taken after the wait: what is read of it below, the units given back
    // and the peak, only grows.
    let c2 = db.cipher_counts().unwrap().cache;
    assert!(c2.evicted_units > before, "nothing was given back: {c2:?}");
    assert!(
        c2.peak < cache + slack,
        "the cache held {} bytes of a budget of {cache}: {c2:?}",
        c2.peak
    );
    while let Some((k, v)) = c.next_value().unwrap() {
        got.push((k.to_vec(), v.to_vec()));
    }
    assert!(got.len() > 2048, "premise: the cursor walked several pages");
    assert!(
        got == want,
        "the cursor handed over the state it was made in"
    );
}

/// No cursor and no scan of a handle's holds more of a store under a
/// cipher than the cache's budget and a slack, whatever else of the handle
/// stands: a cursor through a handle that holds a snapshot, a scan beside a
/// cursor left standing, a cursor left at its last page while another
/// handle scans, and one of two cursors at rest with the other dropped.
#[test]
fn a_handles_cursors_and_scans_keep_the_cache_to_its_budget_together() {
    let _quiet = one_at_a_time();
    let n = 200_000;
    let cache: u64 = 2 << 20;
    let slack: u64 = 8 << 20;
    let mut over = Vec::new();
    for shape in ["snapshot", "beside", "last page", "one of two"] {
        let dir = common::scratch_name("cursor-shapes");
        let mut db = Db::create(
            &dir,
            Options {
                encryption: Encryption::Cipher(cipher(12).cache_bytes(cache)),
                ..small()
            },
        )
        .unwrap();
        fill(&mut db, n);
        let size = stored_bytes(&dir);
        assert!(size > 2 * (cache + slack), "the store is {size} bytes");
        let h = db.reader().unwrap();
        let mut seen = 0u32;
        match shape {
            "snapshot" => {
                h.snapshot();
                let mut c = h.cursor(b"", usize::MAX);
                while c.next_value().unwrap().is_some() {
                    seen += 1;
                }
            }
            "beside" => {
                let mut c = h.cursor(b"", 10);
                c.next_value().unwrap().unwrap();
                h.scan(b"", usize::MAX, kv(&mut |_, _| seen += 1)).unwrap();
            }
            "last page" => {
                let mut c = h.cursor(b"", 10);
                c.next_value().unwrap().unwrap();
                db.scan(b"", usize::MAX, kv(&mut |_, _| seen += 1)).unwrap();
            }
            _ => {
                let (mut a, mut b) = (h.cursor(b"", usize::MAX), h.cursor(b"", usize::MAX));
                a.next_value().unwrap().unwrap();
                b.next_value().unwrap().unwrap();
                drop(a);
                db.scan(b"", usize::MAX, kv(&mut |_, _| seen += 1)).unwrap();
            }
        }
        assert_eq!(seen, n, "{shape}");
        let c = db.cipher_counts().unwrap().cache;
        if c.peak >= cache + slack {
            over.push(format!("{shape}: {} bytes", c.peak));
        }
    }
    assert!(over.is_empty(), "past a budget of {cache}: {over:?}");
}

/// Past the cache's second line every walk of a caller's waits for the
/// thread that gives units back, a scan's and a cursor's page alike: with
/// that thread held, what is read past the line is a walk's bytes a wait. By
/// the writer, by a handle, and by a cursor through a snapshot.
#[test]
fn a_walk_past_the_caches_second_line_waits_whichever_it_is() {
    let _quiet = one_at_a_time();
    let n = 300_000;
    let cache: u64 = 2 << 20;
    // The line, six units over the budget, and a walk: the bytes it rests
    // at and the units they lie in.
    let (line, walk) = (cache + (6 << 20), 6 << 20);
    let dir = common::scratch_name("walks-wait");
    let o = Options {
        encryption: Encryption::Cipher(cipher(12).cache_bytes(cache)),
        ..small()
    };
    let mut db = Db::create(&dir, o.clone()).unwrap();
    fill(&mut db, n);
    drop(db);
    let mut over = Vec::new();
    for by in ["scan", "writer's cursor", "handle's", "snapshot's"] {
        let db = Db::open(&dir, o.clone()).unwrap();
        let h = db.reader().unwrap();
        let mut seen = 0u32;
        let mut walked = |mut c: supdb::db::Cursor| {
            while c.next_value().unwrap().is_some() {
                seen += 1;
            }
        };
        db.hold_cipher_evictor(true);
        let was = db.cipher_counts().unwrap().cache.breaths;
        match by {
            "scan" => {
                h.scan(b"", usize::MAX, kv(&mut |_, _| seen += 1)).unwrap();
            }
            "writer's cursor" => walked(db.cursor(b"", usize::MAX)),
            _ => {
                if by == "snapshot's" {
                    h.snapshot();
                }
                walked(h.cursor(b"", usize::MAX));
            }
        }
        let c = db.cipher_counts().unwrap().cache;
        db.hold_cipher_evictor(false);
        assert_eq!(seen, n, "{by}");
        assert!(c.peak > line + 2 * walk, "the premise: {by}: {c:?}");
        let waits = c.breaths - was;
        if c.peak > line + (waits + 1) * walk {
            over.push(format!("{by}: {} bytes at {waits} waits", c.peak));
        }
    }
    assert!(over.is_empty(), "past the line at {line}: {over:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cursor walked inside a scan's callback waits for nobody, however far
/// past its lines the cache is: the scan lends its callback bytes, which the
/// thread the cursor would wait for could not give back, and which a cursor
/// that said its handle holds nothing would have it give back under the
/// callback. The cursor hands over what it does outside one.
#[test]
fn a_cursor_inside_a_scans_callback_does_not_wait() {
    let _quiet = one_at_a_time();
    let (n, cache) = (200_000, 2 << 20);
    let dir = common::scratch_name("cursor-in-callback");
    let o = Options {
        encryption: Encryption::Cipher(cipher(12).cache_bytes(cache)),
        ..small()
    };
    let mut db = Db::create(&dir, o.clone()).unwrap();
    fill(&mut db, n);
    drop(db);
    let db = Db::open(&dir, o).unwrap();
    db.hold_cipher_evictor(true);
    // Past the second line from here on, since nothing is given back.
    let h = db.reader().unwrap();
    h.scan(b"", n as usize / 2, kv(&mut |_, _| ())).unwrap();
    let cache_of = |db: &Db| db.cipher_counts().unwrap().cache;
    let c = cache_of(&db);
    assert!(c.held > cache + (6 << 20), "the premise: {c:?}");
    assert!(c.breaths > 0, "the premise: outside a callback it waits");
    let (mut scanned, mut walked) = (0u32, 0u32);
    let from = k(n / 2);
    let mut see = |key: &[u8], value: &[u8]| {
        scanned += 1;
        if scanned > 1 {
            return;
        }
        let (was, lent) = (cache_of(&db).breaths, (key.to_vec(), value.to_vec()));
        let mut c = h.cursor(&k(n / 2), 20_000);
        while c.next_value().unwrap().is_some() {
            walked += 1;
        }
        assert_eq!(cache_of(&db).breaths, was, "a wait inside the callback");
        assert!((key, value) == (&lent.0[..], &lent.1[..]), "lent still");
    };
    h.scan(&from, 10, kv(&mut see)).unwrap();
    assert_eq!((scanned, walked), (10, 20_000));
    db.hold_cipher_evictor(false);
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A snapshot taken inside a read of its handle's, in the read's callback,
/// says at the read's end what a snapshot taken outside one says at once:
/// that it holds nothing of the cache until its next read. Until then its
/// pin is the read's, which is lent what the read is; left so, the pin
/// held the cache to the epoch it stood at for the snapshot's life, and the
/// writer's read through a store several times the cache could not turn it
/// over within its budget.
#[test]
fn a_snapshot_taken_inside_a_read_under_a_cipher_holds_none_of_the_cache() {
    let _quiet = one_at_a_time();
    let n = 100_000;
    let cache: u64 = 2 << 20;
    let slack: u64 = 8 << 20;
    let dir = common::scratch_name("snapshot-inside");
    let mut db = Db::create(
        &dir,
        Options {
            encryption: Encryption::Cipher(cipher(11).cache_bytes(cache)),
            ..small()
        },
    )
    .unwrap();
    fill(&mut db, n);
    let size = stored_bytes(&dir);
    assert!(
        size > 4 * cache,
        "the store is {size} bytes, not several times its cache of {cache}"
    );
    let snap = db.reader().unwrap();
    let mut called = 0u32;
    snap.read_all(
        &k(7),
        vf(&mut |_| {
            if called == 0 {
                snap.snapshot();
            }
            called += 1;
        }),
    )
    .unwrap();
    assert!(called > 0, "premise: the snapshot taken inside the read");
    for i in (0..n).step_by(2) {
        db.put(&k(i), &v(i, 5));
        if i % 1000 == 0 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let before = db.cipher_counts().unwrap().cache.evicted_units;
    let mut seen = 0u32;
    db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
        .unwrap();
    assert_eq!(seen, n);
    common::wait_for_with(
        || {
            let c = db.cipher_counts().unwrap().cache;
            c.held <= c.budget
        },
        || {
            format!(
                "the cache back within its budget with nothing reading: {:?}",
                db.cipher_counts().unwrap().cache
            )
        },
    );
    let c = db.cipher_counts().unwrap().cache;
    assert!(c.evicted_units > before, "nothing was given back: {c:?}");
    assert!(
        c.peak < cache + slack,
        "the cache held {} bytes of a budget of {cache}: {c:?}",
        c.peak
    );
    snap.release();
    drop(snap);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A writer parked for the merges under a cipher holds nothing of the
/// cache: it waits unpinned (`Reader::unpinned`), and the cache of
/// plaintext, which gives nothing back that a pinned reader could have
/// been lent, turns over within its budget while a handle reads the
/// store through beside it. The writer waits on a merge held in flight,
/// over the pieces' allowance of a room with nothing to spare; the store
/// is several times its cache.
#[test]
fn a_writer_parked_for_the_merges_holds_none_of_the_cache() {
    let _quiet = one_at_a_time();
    let mb = |x: u64| x << 20;
    let cache: u64 = 2 << 20;
    let slack: u64 = 8 << 20;
    let dir = common::scratch_name("parked-writer");
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_room(mb(32), mb(18), mb(6));
    inject.set_room_piece(mb(4));
    let mut db = Db::create(
        &dir,
        Options {
            encryption: Encryption::Cipher(cipher(17).cache_bytes(cache)),
            publish_in_background: true,
            seal_bytes: 1 << 30,
            seal_max_pct: 0,
            l0_trigger: 4,
            merge_parallel: 1,
            merge_parallel_quiet: 1,
            merge_bytes_cap: 1,
            zpages_inject: Some(inject),
            // The seam is the platform's reading, which a memory stated takes no
            // part of.
            memory_budget: None,
            ..small()
        },
    )
    .unwrap();
    let watch =
        common::Watchdog::arm("a writer parked for the merges under a cipher never returned");
    let val = vec![b'v'; 400];
    let next = std::cell::Cell::new(0u32);
    let piece = |db: &mut Db, n: u32| {
        for _ in 0..n {
            let key = next.get().wrapping_mul(2_654_435_761);
            db.append(format!("key-{key:010}").as_bytes(), &val);
            next.set(next.get() + 1);
        }
        db.commit().unwrap();
        db.seal()
    };
    let until = |what: &str, f: &dyn Fn() -> bool| common::wait_for(what, f);
    // The store, partitioned; three seals' pieces under the trigger and a
    // fourth that makes every range due, the first range's merge held.
    for _ in 0..7 {
        piece(&mut db, 8000).unwrap();
        db.settle().unwrap();
    }
    db.flush().unwrap();
    db.settle().unwrap();
    let size = stored_bytes(&dir);
    assert!(
        size > 2 * (cache + slack),
        "the store is {size} bytes, not several times its cache of {cache} and the slack"
    );
    for _ in 0..3 {
        piece(&mut db, 1000).unwrap();
        db.settle().unwrap();
    }
    db.hold_merge_landing(true);
    piece(&mut db, 1000).unwrap();
    until("the first range's merge", &|| {
        db.stats().merges_in_flight == 1
    });
    until("the fourth seal's landing", &|| !db.in_flight().0);

    let parks = db.wake_counts().room.0;
    let keys = next.get();
    let h = db.reader().unwrap();
    let returned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let back = returned.clone();
    let beside = std::thread::spawn(move || {
        // A wait that runs out reads as no park, and the thread goes on to
        // lift the merges' hold, so that the writer it would park has an
        // end: the premise is asserted after the join.
        let parked_at = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            common::wait_past("the writer parked for room", parks, || {
                h.wake_counts().room.0
            })
        }))
        .is_ok();
        // The store read through twice beside the parked writer: several
        // times the cache, which gives back as the scans go or holds them
        // at its second line.
        let mut seen = 0u32;
        for _ in 0..2 {
            h.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
                .unwrap();
        }
        let parked = parked_at && !back.load(std::sync::atomic::Ordering::SeqCst);
        h.hold_merges_from_handle(false, false);
        (seen, parked)
    });
    // The cache's counts from here: what it gives back and the most it
    // holds are the scans', made while the writer is parked.
    db.restart_cipher_peak();
    let before = db.cipher_counts().unwrap().cache.evicted_units;
    piece(&mut db, 1000).unwrap();
    returned.store(true, std::sync::atomic::Ordering::SeqCst);
    let (seen, parked) = beside.join().unwrap();
    let c = db.cipher_counts().unwrap().cache;
    drop(watch);
    assert!(parked, "the premise: the writer waited through the reads");
    assert!(
        seen >= 2 * (keys - 1000),
        "the scans read the store: {seen} of {keys} keys twice"
    );
    assert!(c.evicted_units > before, "nothing was given back: {c:?}");
    assert!(
        c.peak < cache + slack,
        "the cache held {} bytes of a budget of {cache}: {c:?}",
        c.peak
    );
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A snapshot under a cipher holds a state and nothing of the cache. Its
/// handle is pinned for the snapshot's life, and the cache of plaintext
/// gives nothing back that a pinned reader could have been lent, so the
/// handle says at each read from where it holds anything and at each
/// read's end that it holds nothing: with a snapshot standing, unread and
/// then between its reads, the store read through by its writer turns the
/// cache over within its budget. The snapshot reads the store as it was,
/// by the key and in one scan of the whole of it, several times its
/// cache; released, the handle reads the store as it is.
#[test]
fn a_snapshot_under_a_cipher_holds_its_state_and_none_of_the_cache() {
    let _quiet = one_at_a_time();
    let n = 100_000;
    let cache: u64 = 2 << 20;
    let slack: u64 = 8 << 20;
    let dir = common::scratch_name("snapshot");
    let mut db = Db::create(
        &dir,
        Options {
            encryption: Encryption::Cipher(cipher(11).cache_bytes(cache)),
            ..small()
        },
    )
    .unwrap();
    fill(&mut db, n);
    let size = stored_bytes(&dir);
    assert!(
        size > 4 * cache,
        "the store is {size} bytes, not several times its cache of {cache}"
    );
    // The store read through by the writer, and the cache back within its
    // budget after: it gave back since `before`, and never held more than
    // a read in flight is lent beyond the budget.
    let through = |db: &Db, what: &str| {
        let before = db.cipher_counts().unwrap().cache.evicted_units;
        let mut seen = 0u32;
        db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
            .unwrap();
        assert_eq!(seen, n, "{what}");
        common::wait_for_with(
            || {
                let c = db.cipher_counts().unwrap().cache;
                c.held <= c.budget
            },
            || {
                format!(
                    "{what}: the cache back within its budget with nothing reading: {:?}",
                    db.cipher_counts().unwrap().cache
                )
            },
        );
        let c = db.cipher_counts().unwrap().cache;
        assert!(
            c.evicted_units > before,
            "{what}: nothing was given back: {c:?}"
        );
        assert!(
            c.peak < cache + slack,
            "{what}: the cache held {} bytes of a budget of {cache}: {c:?}",
            c.peak
        );
    };
    let was = |i: u32| v(i, u32::from((n - 1 - i).is_multiple_of(3)));
    let snap = db.reader().unwrap();
    snap.snapshot();
    // Every other key rewritten past the snapshot, and the rewrite merged.
    for i in (0..n).step_by(2) {
        db.put(&k(i), &v(i, 5));
        if i % 1000 == 0 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    through(&db, "with a snapshot standing unread");
    // The snapshot's reads: the store as it was.
    for i in (0..n).step_by(11) {
        let mut got: Vec<Vec<u8>> = Vec::new();
        snap.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        assert_eq!(got, [was(i)], "key {i} through the snapshot");
    }
    let mut seen = 0u32;
    let mut newer = 0u32;
    snap.scan(
        b"",
        usize::MAX,
        kv(&mut |key, val| {
            let i: u32 = std::str::from_utf8(&key[KEY_MARK.len()..])
                .unwrap()
                .parse()
                .unwrap();
            newer += u32::from(val != was(i).as_slice());
            seen += 1;
        }),
    )
    .unwrap();
    assert_eq!(
        (seen, newer),
        (n, 0),
        "the snapshot's scan of the whole store"
    );
    through(&db, "with a snapshot standing between its reads");
    // Released: the store as it is, through the same handle.
    snap.release();
    for i in (0..n).step_by(13) {
        let mut got: Vec<Vec<u8>> = Vec::new();
        snap.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        let want = if i % 2 == 0 { v(i, 5) } else { was(i) };
        assert_eq!(got, [want], "key {i} after the release");
    }
    let mut seen = 0u32;
    snap.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
        .unwrap();
    assert_eq!(seen, n);
    through(&db, "after the release");
}

/// A caller's read waits a little for a cache far past its budget, and
/// then reads. The cache gives nothing back that a reader pinned before
/// could have been lent, so one reader parked inside its scan's callback
/// holds the cache open, and reads from another handle fill it past any
/// line: each of those waits a breath at its start, holding nothing, for
/// the cache to come back, and goes on when it has not -- the wait is a
/// brake and not a bound, since the reader it waits for may be the
/// caller's own. Let go, the parked scan ends and the cache comes back to
/// its budget.
#[test]
fn a_read_waits_a_breath_for_a_cache_far_past_its_budget() {
    let _quiet = one_at_a_time();
    let n = 150_000;
    let cache: u64 = 2 << 20;
    let dir = common::scratch_name("swamped");
    let mut db = Db::create(
        &dir,
        Options {
            encryption: Encryption::Cipher(cipher(13).cache_bytes(cache)),
            ..small()
        },
    )
    .unwrap();
    fill(&mut db, n);
    assert!(stored_bytes(&dir) > 6 * cache);
    let parked = db.reader().unwrap();
    let (inside, entered) = std::sync::mpsc::channel::<()>();
    let (release, go) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let mut first = true;
            parked
                .scan(
                    &k(0),
                    2,
                    kv(&mut |_k, _v| {
                        if std::mem::take(&mut first) {
                            inside.send(()).unwrap();
                            // Until it is let go, or the test has failed
                            // and dropped its end.
                            let _ = go.recv();
                        }
                    }),
                )
                .unwrap();
        });
        // Moved in, so that a failure below lets the parked reader go.
        let release = release;
        entered.recv().unwrap();
        let before = db.cipher_counts().unwrap().cache;
        let mut read = 0u32;
        for i in (0..n).step_by(3) {
            let mut got: Vec<Vec<u8>> = Vec::new();
            db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
                .unwrap();
            let round = u32::from((n - 1 - i).is_multiple_of(3));
            assert_eq!(got, [v(i, round)], "key {i}");
            read += 1;
            if db.cipher_counts().unwrap().cache.breaths >= before.breaths + 3 {
                break;
            }
        }
        let c = db.cipher_counts().unwrap().cache;
        assert!(
            c.breaths > before.breaths,
            "{read} reads beside a parked reader, and none waited: {c:?}"
        );
        assert!(
            c.held > c.budget,
            "the parked reader held nothing open: {c:?}"
        );
        release.send(()).unwrap();
    });
    common::wait_for_with(
        || {
            let c = db.cipher_counts().unwrap().cache;
            c.held <= c.budget
        },
        || {
            format!(
                "the cache back within its budget with nothing reading: {:?}",
                db.cipher_counts().unwrap().cache
            )
        },
    );
}

/// A look at the store's segments from inside a read, while the landing an
/// answered flush left owed is still to come, does not wait for it: the
/// look is of the state the read holds, in a scan's callback and beside a
/// cursor alike. The seal is held before its sync throughout, so a look
/// that waited would never come back. Outside the read the same handle
/// waits, and gets the segment once the hold is lifted.
#[test]
fn a_look_inside_a_read_does_not_wait_for_a_landing() {
    let _quiet = one_at_a_time();
    let n = 2_000u32;
    for encrypted in [false, true] {
        let dir = common::scratch_name("look-inside");
        let mut opts = common::options();
        if encrypted {
            opts.encryption = Encryption::Cipher(cipher(13).cache_bytes(1 << 20));
        }
        let mut db = Db::create(&dir, opts).unwrap();
        for j in 0..n {
            let i = (j * 791) % n;
            db.append(&k(i), &v(i, 0));
        }
        db.commit().unwrap();
        db.hold_seal_sync(true);
        let _release = db.release_seal_after(std::time::Duration::from_secs(30));
        db.flush().unwrap();
        assert_eq!(db.seal_waits().drains_early, 1, "premise: {encrypted}");
        let r = db.reader().unwrap();
        let watch = db.reader().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut looked = None;
            let mut seen = 0u32;
            r.scan(
                &k(0),
                n as usize,
                kv(&mut |key, val| {
                    assert!(key == k(seen) && val == v(seen, 0), "key {seen}");
                    if seen == 100 {
                        looked = Some((r.levels(), r.unsealed_keys()));
                    }
                    seen += 1;
                }),
            )
            .unwrap();
            let mut c = r.cursor(&k(0), 10);
            assert!(c.next_value().unwrap().is_some());
            let beside = r.levels();
            drop(c);
            tx.send((looked, seen, beside)).unwrap();
            tx.send((Some((r.levels(), r.unsealed_keys())), 0, (0, 0)))
                .unwrap();
        });
        let within = std::time::Duration::from_secs(20);
        let got = rx
            .recv_timeout(within)
            .expect("a look inside a read waited for the landing");
        assert_eq!(
            got,
            (Some(((0, 0), n as usize)), n, (0, 0)),
            "encrypted {encrypted}"
        );
        common::wait_for("the look outside waiting", || {
            watch.wake_counts().owed.0 > 0
        });
        db.hold_seal_sync(false);
        let after = rx.recv_timeout(within).expect("the look outside");
        assert_eq!(after.0, Some(((1, 0), 0)), "encrypted {encrypted}");
        db.close().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A look by one handle inside a read of another's, on one thread, waits
/// for the landing under the read's pin, which the cache's evictor waits
/// for. The landing reads the segment through that cache, past its bound,
/// with nothing given back, and comes all the same: its waits for the
/// evictor end by their clock. The segment is the store's first, as every
/// one a flush is answered ahead of, so that its own reads are what fill
/// the cache. The seal is held before its sync until the look waits.
#[test]
fn a_look_inside_another_handles_read_gets_its_landing() {
    let _quiet = one_at_a_time();
    let n = 200_000u32;
    let cache: u64 = 256 << 10;
    let dir = common::scratch_name("look-across");
    let opts = Options {
        seal_bytes: 256 << 20,
        partition_bytes: Some(256 << 20),
        encryption: Encryption::Cipher(cipher(13).cache_bytes(cache)),
        ..common::options()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for j in 0..n {
        let i = (j * 7919) % n;
        db.append(&k(i), &v(i, 0));
    }
    db.commit().unwrap();
    db.hold_seal_sync(true);
    let _release = db.release_seal_after(std::time::Duration::from_secs(30));
    db.flush().unwrap();
    assert_eq!(db.seal_waits().drains_early, 1, "premise");
    let (outer, inner) = (db.reader().unwrap(), db.reader().unwrap());
    let watch = db.reader().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut looked = None;
        outer
            .read_all(
                &k(1),
                vf(&mut |x| looked = Some((inner.levels(), x.to_vec()))),
            )
            .unwrap();
        let _ = tx.send(looked);
    });
    common::wait_for("the look waiting", || watch.wake_counts().owed.0 > 0);
    db.restart_cipher_peak();
    db.hold_seal_sync(false);
    let got = rx.recv_timeout(std::time::Duration::from_secs(40));
    let c = db.cipher_counts().unwrap().cache;
    let got = got.expect("the look never came back: its landing waits on the read");
    assert_eq!(got, Some(((1, 0), v(1, 0))));
    assert!(
        c.peak > c.budget,
        "premise: the cache past its bound: {c:?}"
    );
    db.close().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The block cache's builders build through a cache the store does not
/// fit. A burst over every block of a store several times its cache is
/// filed into the block cache's forms by the store's own thread, block by
/// block, with a rest between two so that the cache may give back what the
/// blocks before were read from. The builders gave their forms up at the
/// first look that found the cache well past its budget, at first, with
/// no rest, and a pass reads every block it builds under the one pin it
/// holds: every block of such a burst was left to the scan that first
/// walked it, built through the cache's misses.
#[test]
fn the_block_caches_builders_build_through_a_cache_the_store_does_not_fit() {
    builders_build_through_a_small_cache(Upkeep::default(), "builders", 120_000, 0, 8 << 20);
}

/// And with values of two kilobytes, where sixty-four keys are an eighth
/// of a megabyte: the fill rests at every block under a cipher, where a
/// plain store's looks are sixty-four blocks apart, since sixty-four of
/// these blocks built between two rests are eight megabytes the cache
/// could not give back, four times this one.
///
/// The cache is held to the line the store's own work waits at (its
/// budget and four units, `crowded_past`) and one unit more. A builder
/// looks at the line at each rest and reads its next block where the
/// cache is under it, so the cache passes the line by the block in
/// flight: the most one rest to the next read was 38 chunks, 155,040
/// bytes. Held to the line and sixteen kilobytes, as it was, the test
/// failed six runs of six with the evictor held from the burst's first
/// excess to the builder's first wait, each past the line by 48 to 100
/// kilobytes.
///
/// A unit, and not the builders' blocks in flight: nothing the test can
/// read says how much one rest to the next reads (the store's bytes over
/// its blocks are a block's mean, short of the most, which takes in the
/// chunks a block straddles and its index's pieces), nor how many
/// threads build, nor how many breaths ran out with the cache still
/// crowded (`Pager::breathe_unless`), each of which lets a builder read a
/// block more. The unit holds about six of these blocks, and a builder
/// that rests only every sixty-four reads eight units past the line, so
/// the slack tells the two shapes apart with room for a run whose
/// evictor missed a few breaths; a bound in blocks would need those three
/// counts of the engine, kept for this test alone.
#[test]
fn the_builders_rest_at_every_block_of_a_store_of_wide_values() {
    let cache: u64 = 2 << 20;
    builders_build_through_a_small_cache(
        Upkeep::default(),
        "builders-wide",
        12_000,
        2_000,
        crowded_past(cache) + cache_unit(),
    );
}

/// The plaintext the cache gives back at a time, bytes: a unit of 256
/// chunks of 4080 bytes on four-kilobyte pages, and as many chunks more
/// as a page holds more (`pager::unit_chunks`).
fn cache_unit() -> u64 {
    // SAFETY: a call with no pointer that only reads.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
    256 * (page / 4096) * 4080
}

/// How far past its budget a cache with a budget of `cache` bytes holds
/// before the store's own work waits (`Pager::crowded`): a sixteenth of
/// the budget, or four units where that is more.
fn crowded_past(cache: u64) -> u64 {
    (cache / 16).max(4 * cache_unit())
}

/// The same burst filed by the writer itself (`Upkeep::Inline`): the
/// commit builds every block of the store inside its one operation, and
/// rests between two as the store's thread does, since a commit that read
/// the store under its one pin is the store held in the cache.
#[test]
fn the_writers_own_fill_builds_through_a_cache_the_store_does_not_fit() {
    builders_build_through_a_small_cache(Upkeep::Inline, "builders-inline", 120_000, 0, 8 << 20);
}

/// `n` keys, each value `pad` bytes longer than `v`'s, and the cache held
/// to its budget and `slack`.
fn builders_build_through_a_small_cache(
    upkeep: Upkeep,
    name: &str,
    n: u32,
    pad: usize,
    slack: u64,
) {
    let _quiet = one_at_a_time();
    let inline = matches!(upkeep, Upkeep::Inline);
    let cache: u64 = 2 << 20;
    let dir = common::scratch_name(name);
    let v = |i: u32, round: u32| {
        let mut x = v(i, round);
        x.resize(x.len() + pad, b'w');
        x
    };
    // `sealing` off is a memtable that takes the whole burst: no seal at a
    // share of the store, and none for a store being read.
    let opts = |sealing: bool| Options {
        encryption: Encryption::Cipher(cipher(12).cache_bytes(cache)),
        seal_bytes: if sealing { 256 << 10 } else { 64 << 20 },
        seal_max_pct: if sealing { small().seal_max_pct } else { 0 },
        seal_idle: sealing && small().seal_idle,
        upkeep,
        // No builder ahead: a burst's commit starts one, and the writer's
        // fill and the store's thread then leave its blocks to it, where
        // these are the rests of the writer and of the store's thread
        // under test. The builder ahead's own look under a cipher stops
        // once the cache is crowded (`Reader::ahead_look`).
        scan_cache_ahead_min_blocks: usize::MAX,
        ..small()
    };
    let size = {
        let mut db = Db::create(&dir, opts(true)).unwrap();
        for i in 0..n {
            db.append(&k(i), &v(i, 0));
            if i % 1000 == 999 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        stored_bytes(&dir)
    };
    assert!(
        size > 4 * cache,
        "the store is {size} bytes, not several times its cache of {cache}"
    );
    // A builder reads a block between two rests, and the cache is held to
    // a line and a slack: a block, as the store's bytes over its blocks
    // say, is under a quarter of the unit the slack is counted in.
    assert!(
        size / u64::from(n / 64) * 4 < cache_unit(),
        "a block of {} bytes against a unit of {}",
        size / u64::from(n / 64),
        cache_unit()
    );
    // Opened again with a memtable the burst stays in: the store's files
    // are a quarter megabyte each, small beside the cache, and none is
    // written from here on, so what the cache holds is what was read.
    let mut db = Db::open(&dir, opts(false)).unwrap();
    // Scans, so that the store is one that is scanned: the forms are kept
    // for readers who are there.
    for from in (0..n).step_by(n as usize / 50) {
        let mut seen = 0u32;
        db.scan(&k(from), 100, kv(&mut |_k, _v| seen += 1)).unwrap();
        assert_eq!(seen, 100.min(n - from));
    }
    // The burst: a value added to every key, in one commit, so that filing
    // it is one pass over every block of the store, each built from its
    // records and the new values. A key rewritten would not do: its old
    // record is masked, and its block is built without being read.
    for i in 0..n {
        db.append(&k(i), &v(i, 2));
    }
    let before = db.blocks_built().1;
    // The peak held below is the burst's. The scans above are a caller's
    // reads, which wait for the evictor only at the cache's second line,
    // half the budget over it, and on a busy machine the evictor's first
    // pass came after they had filled the cache past the first line,
    // which is the line the store's own builders rest at and the one this
    // test holds them to: one run of the whole file in thirteen failed on
    // the scans' peak with the builders under the line.
    db.restart_cipher_peak();
    db.commit().unwrap();
    db.settle().unwrap();
    let ev = db.forms_events();
    let blocks = u64::from(n) / 64;
    let c = db.cipher_counts().unwrap().cache;
    if inline {
        let built = db.blocks_built().1 - before;
        assert!(
            built >= blocks * 9 / 10,
            "the commit built {built} forms for a burst over {blocks} blocks: {c:?}"
        );
    } else {
        assert!(
            ev[0] + ev[10] >= blocks * 9 / 10,
            "the store's own threads built {} forms and {} ahead for a burst over {blocks} blocks: {c:?}",
            ev[0],
            ev[10]
        );
    }
    assert!(c.evicted_units > 0, "nothing was given back: {c:?}");
    assert!(
        c.peak < cache + slack,
        "the cache held {} bytes of a budget of {cache}: {c:?}",
        c.peak
    );
    // And what the forms answer is the store: every key with both its
    // values, by scans of a hundred keys.
    let mut seen = 0u32;
    for from in (0..n).step_by(100) {
        let mut at = from;
        let mut second = false;
        db.scan(
            &k(from),
            100,
            kv(&mut |key, val| {
                assert_eq!(key, k(at).as_slice());
                let round = if second { 2 } else { 0 };
                assert_eq!(val, v(at, round).as_slice(), "key {at}");
                if second {
                    at += 1;
                    seen += 1;
                }
                second = !second;
            }),
        )
        .unwrap();
    }
    assert_eq!(seen, n);
}

/// `n` bytes nothing compresses, of key `i`.
fn noise(i: u32, n: usize) -> Vec<u8> {
    let mut s = u64::from(i).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s as u8
        })
        .collect()
}

/// A scan of wide values rests by their bytes and not at a count of keys,
/// which here are sixty megabytes: the cache is held to its budget and what
/// the scan reads between two rests, whether the scan ends at the store's
/// end, at a count of keys, at a prefix's or a range's, or is a cursor.
#[test]
fn a_scan_of_wide_values_keeps_the_cache_to_its_budget() {
    let _quiet = one_at_a_time();
    let cache: u64 = 4 << 20;
    let dir = common::scratch_name("scan-wide");
    let o = Options {
        encryption: Encryption::Cipher(cipher(12).cache_bytes(cache)),
        ..small()
    };
    let mut db = Db::create(&dir, o.clone()).unwrap();
    for i in 0..1500 {
        db.put(&k(i), &noise(i, 64 << 10));
        if i % 100 == 99 {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    for (what, want) in [
        ("whole", 1500),
        ("counted", 1000),
        ("prefix", 1500),
        ("range", 1200),
        ("cursor", 1500),
    ] {
        // Opened again, so that what the cache holds is what the scan read.
        let db = Db::open(&dir, o.clone()).unwrap();
        let mut n = 0;
        let mut see = |key: &[u8], val: &[u8]| {
            assert_eq!(key, k(n).as_slice());
            assert_eq!(val, noise(n, 64 << 10));
            n += 1;
        };
        match what {
            "whole" => db.scan(b"", usize::MAX, kv(&mut see)).map(drop),
            "counted" => db.scan(b"", 1000, kv(&mut see)).map(drop),
            "prefix" => db
                .scan_prefix(&k(0)[..1], usize::MAX, kv(&mut see))
                .map(drop),
            "range" => db
                .scan_range(b"", &k(1200), usize::MAX, kv(&mut see))
                .map(drop),
            _ => {
                let mut c = db.cursor(b"", usize::MAX);
                while let Some((key, val)) = c.next_value().unwrap() {
                    see(key, val);
                }
                Ok(())
            }
        }
        .unwrap();
        assert_eq!(n, want, "{what}");
        let c = db.cipher_counts().unwrap().cache;
        assert!(c.evicted_units > 0, "{what}: nothing was given back: {c:?}");
        assert!(
            c.peak < 32 << 20,
            "{what}: the scan held what it read past its budget: {c:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Narrow records and then wide ones, deleted ones among them: what a scan
/// under a cipher holds between two rests is bounded by the bytes it passes,
/// wherever the width changes and whatever it passes without handing it
/// over, in each shape a scan has.
#[test]
fn a_scan_into_wider_records_keeps_the_cache_to_its_budget() {
    let _quiet = one_at_a_time();
    let cache: u64 = 4 << 20;
    let o = Options {
        encryption: Encryption::Cipher(cipher(12).cache_bytes(cache)),
        ..small()
    };
    const NARROW: u32 = 400_000;
    const WIDE: u32 = 1_000;
    let wide = |i: u32| noise(i, 64 << 10);
    // Whether most of the narrow ones are deleted, by the unsealed table or
    // by pieces no merge has taken in, and then the keys alone, which is all
    // a walk reads of a record a piece deletes, outrun the bound.
    for dead in ["none", "table", "piece"] {
        let narrow = |i: u32| match dead {
            "none" => u64::from(i).to_le_bytes().to_vec(),
            _ => noise(i, 200),
        };
        let pad = if dead == "none" { 0 } else { 100 };
        let key = |i: u32| format!("{i:07}{:.>pad$}", "").into_bytes();
        let dir = common::scratch_name("scan-into-wide");
        let mut db = Db::create(&dir, o.clone()).unwrap();
        for i in 0..NARROW {
            db.put(&key(i), &narrow(i));
        }
        for i in 0..WIDE {
            db.put(&key(NARROW + i), &wide(i));
            if i % 100 == 99 {
                db.commit().unwrap();
            }
        }
        db.flush().unwrap();
        db.settle().unwrap();
        // One table for all the deletes, or a few pieces that no merge takes
        // in, since an open reads each piece's keys whole and rests after it.
        drop(db);
        let o = Options {
            seal_bytes: 256 << 20,
            compact: false,
            ..o.clone()
        };
        let mut db = Db::open(&dir, o.clone()).unwrap();
        let gone = 1000..if dead == "none" { 1000 } else { NARROW - 1000 };
        for i in gone.clone() {
            db.delete(&key(i));
            if dead == "piece" && (i % 50_000 == 0 || i + 1 == gone.end) {
                db.commit().unwrap();
                db.seal().unwrap();
                db.settle().unwrap();
            }
        }
        db.commit().unwrap();
        drop(db);
        for what in ["scan", "range", "prefix", "cursor"] {
            // Opened again, so that what the cache holds is what the scan read.
            let db = Db::open(&dir, o.clone()).unwrap();
            assert_eq!(
                (db.levels().1 > 0, db.unsealed_keys() > 0),
                (dead == "piece", dead == "table"),
                "the premise: where the deletes are"
            );
            // The open's own is another line's: it reads each piece's keys
            // whole.
            db.restart_cipher_peak();
            let mut at = 0u32;
            let mut see = |k: &[u8], v: &[u8]| {
                if gone.contains(&at) {
                    at = gone.end;
                }
                assert_eq!(k, key(at), "{what} dead {dead}");
                if at < NARROW {
                    assert_eq!(v, narrow(at));
                } else {
                    assert!(v == wide(at - NARROW), "{what} dead {dead}");
                }
                at += 1;
            };
            match what {
                "scan" => db.scan(b"", usize::MAX, kv(&mut see)).map(drop),
                "range" => db.scan_range(b"", b"9", usize::MAX, kv(&mut see)).map(drop),
                "prefix" => db.scan_prefix(b"0", usize::MAX, kv(&mut see)).map(drop),
                _ => {
                    let mut c = db.cursor(b"", usize::MAX);
                    while let Some((k, v)) = c.next_value().unwrap() {
                        see(k, v);
                    }
                    Ok(())
                }
            }
            .unwrap();
            assert_eq!(at, NARROW + WIDE, "{what} dead {dead}");
            let c = db.cipher_counts().unwrap().cache;
            // Its budget, a rest's bytes, and the chunks and the megabyte
            // units they lie in.
            assert!(
                c.peak < 24 << 20,
                "{what} dead {dead}: the scan held {} bytes: {c:?}",
                c.peak
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The first short scan of a partition makes the block cache's table over it,
/// whose bounds are a key of the partition for each of its blocks and the
/// keys of whatever stands above it that tie: the scan holds its budget's
/// bytes through that too, whether pieces or the unsealed keys stand above.
#[test]
fn a_short_scan_that_makes_a_table_keeps_the_cache_to_its_budget() {
    let _quiet = one_at_a_time();
    let cache: u64 = 4 << 20;
    let o = Options {
        encryption: Encryption::Cipher(cipher(12).cache_bytes(cache)),
        seal_bytes: 256 << 20,
        partition_bytes: Some(256 << 20),
        l0_trigger: 100,
        ..small()
    };
    const KEYS: u32 = 400_000;
    // The keys above are their heads and tie the partition's, so that the
    // walk reads a key of the partition a block and none of theirs.
    let key = |i: u32| {
        let pad = (i as usize + 1) % 2 * 100;
        format!("{:08}{:.>pad$}", i.div_ceil(2) * 200, "").into_bytes()
    };
    let mut past = Vec::new();
    for over in ["pieces", "unsealed"] {
        for by in ["scan", "cursor", "handle"] {
            let dir = common::scratch_name("table-in-budget");
            let mut db = Db::create(&dir, o.clone()).unwrap();
            for i in 0..KEYS {
                db.put(&key(2 * i), &noise(i, 200));
            }
            db.flush().unwrap();
            db.settle().unwrap();
            // Opened again, so that no table stands before the scan.
            drop(db);
            let mut db = Db::open(&dir, o.clone()).unwrap();
            for i in 0..KEYS {
                db.put(&key(2 * i + 1), &[1; 8]);
                if i % 100_000 == 99_999 && over == "pieces" {
                    db.commit().unwrap();
                    db.seal().unwrap();
                    db.settle().unwrap();
                }
            }
            db.commit().unwrap();
            assert_eq!(
                (db.levels().1 > 0, db.unsealed_keys() > 0),
                (over == "pieces", over == "unsealed"),
                "the premise: where the second values are"
            );
            let built = db.blocks_built();
            db.restart_cipher_peak();
            let from = key(KEYS);
            let mut got = Vec::new();
            let mut see = |k: &[u8], v: &[u8]| {
                if v.len() == 8 {
                    got.push(k.to_vec());
                }
            };
            match by {
                "scan" => {
                    db.scan(&from, 15, kv(&mut see)).unwrap();
                }
                "cursor" => {
                    let mut c = db.cursor(&from, 15);
                    while let Some((k, v)) = c.next_value().unwrap() {
                        see(k, v);
                    }
                }
                _ => {
                    let r = db.reader().unwrap();
                    r.scan(&from, 15, kv(&mut see)).unwrap();
                }
            }
            assert!(
                db.blocks_built() != built,
                "the premise: {over} {by}: a block was built"
            );
            let want: Vec<_> = (0..7).map(|i| key(KEYS + 2 * i + 1)).collect();
            assert!(got == want, "{over} {by}");
            let peak = db.cipher_counts().unwrap().cache.peak;
            if peak >= 16 << 20 {
                past.push(format!("{over} {by}: {peak} bytes"));
            }
            drop(db);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    assert!(past.is_empty(), "past a budget of {cache}: {past:?}");
}

/// Scans of a store under a cipher that keep tables of blocks, beside scans
/// of the same handle that pass deleted keys and so walk a merge that counts
/// what it passes: what is written between the two is in both's answers.
/// First the one shape by hand, a table made, writes into it, a merge over
/// the deleted keys and the table read again, by the writer, by a handle, by
/// a handle that reads what is staged, and by a handle that reads the
/// writer's commit of what the writer's own merge had passed staged; then
/// writes, deletes and scans of each kind drawn at random and held to a
/// model.
#[test]
fn a_scan_after_one_over_deleted_keys_reads_what_was_written_between() {
    let key = |i: u32| format!("key{i:06}").into_bytes();
    let wide = vec![b'w'; 8_000];
    for by in ["writer", "handle", "dirty", "staged"] {
        let dir = common::scratch_name("table-past-merge");
        let mut db = Db::create(
            &dir,
            Options {
                encryption: Encryption::Cipher(cipher(31)),
                ..base()
            },
        )
        .unwrap();
        for i in 0..4_000 {
            db.put(&key(i), &wide);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let r = db.reader().unwrap();
        if by == "dirty" {
            r.set_isolation(supdb::db::Isolation::Dirty);
        }
        let scan = |db: &Db, from: &[u8], n: usize| {
            let mut got = Vec::new();
            let see = &mut |k: &[u8], v: &[u8]| got.push((k.to_vec(), v.to_vec()));
            match by {
                "writer" => db.scan(from, n, kv(see)),
                _ => r.scan(from, n, kv(see)),
            }
            .unwrap();
            got
        };
        let near = |old: bool| {
            (if old { 3990..3995 } else { 3990..3996 })
                .filter(|i| old || *i != 3992)
                .map(|i| (key(i), wide.clone()))
                .map(|(k, v)| match !old && k == key(3991) {
                    true => (k, b"new".to_vec()),
                    false => (k, v),
                })
                .collect::<Vec<_>>()
        };
        let walked = db.reader_scans();
        assert!(scan(&db, &key(3990), 5) == near(true), "{by}: at first");
        let (all, tables) = db.reader_scans();
        assert!(
            by == "writer" || tables > walked.1,
            "the premise: {by}: the scan walked a table"
        );
        if by == "staged" {
            let n = db.scan(&key(3990), 5, kv(&mut |_, _| ())).unwrap();
            assert_eq!(n, 5, "the writer's own table");
        }
        for i in 0..1_500 {
            db.delete(&key(i));
        }
        db.put(&key(3991), b"new");
        db.delete(&key(3992));
        if by == "staged" {
            // The writer's merge, before the commit that publishes its forms.
            assert_eq!(db.scan(b"", 100, kv(&mut |_, _| ())).unwrap(), 100);
        }
        if by != "dirty" {
            db.commit().unwrap();
        }
        if by != "staged" {
            assert_eq!(scan(&db, b"", 100).len(), 100, "{by}: over the deleted");
        }
        let past = db.reader_scans();
        assert!(
            ["writer", "staged"].contains(&by) || past.0 - all > past.1 - tables,
            "the premise: {by}: a walk over the deleted keys that read no table"
        );
        let got = scan(&db, &key(3990), 5);
        assert!(
            got == near(false),
            "{by}: {:?}",
            got.iter()
                .map(|(k, v)| (String::from_utf8_lossy(k), v.len()))
                .collect::<Vec<_>>()
        );
        // Created keys past what the snapshot may lack, so that the merge
        // builds it again: settled after that, a created key is filed
        // beside the snapshot that has it.
        for round in 0..3 {
            for i in 0..5_000 {
                db.put(format!("key003994-{round}-{i:05}").as_bytes(), b"more");
            }
            if by != "dirty" {
                db.commit().unwrap();
            }
            assert_eq!(scan(&db, b"", 100).len(), 100, "{by}: over the deleted");
            let got = scan(&db, &key(3994), usize::MAX);
            let want = 6 + (round + 1) * 5_000;
            assert_eq!(got.len(), want, "{by}, round {round}: every key once");
            assert!(got.is_sorted_by(|a, b| a.0 < b.0), "{by}, round {round}");
        }
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    // At random, over a store small enough to walk often: a stretch of keys
    // deleted, written over and created, a scan of each kind after each.
    let mut merges = 0;
    for seed in 0..12u64 {
        let dir = common::scratch_name("table-past-merge-walk");
        let mut db = Db::create(
            &dir,
            Options {
                encryption: Encryption::Cipher(cipher(32)),
                ..base()
            },
        )
        .unwrap();
        let mut x = 0x9E37_79B9_7F4A_7C15u64.wrapping_mul(seed + 1);
        let mut draw = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let mut model = BTreeMap::new();
        for i in 0..1_500u32 {
            db.put(&key(2 * i), &wide);
            model.insert(key(2 * i), wide.clone());
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let r = db.reader().unwrap();
        for step in 0..60 {
            let at = draw(3_000) as u32;
            match draw(3) {
                0 => (at..at + 40 + draw(400) as u32).for_each(|i| {
                    db.delete(&key(i));
                    model.remove(&key(i));
                }),
                n => (at..at + 1 + draw(30) as u32).for_each(|i| {
                    let v = vec![step as u8; if n == 1 { 5 } else { 3_000 }];
                    db.put(&key(i), &v);
                    model.insert(key(i), v);
                }),
            }
            db.commit().unwrap();
            for walk in 0..3 {
                let from = if walk == 1 {
                    b"".to_vec()
                } else {
                    key(draw(3_000) as u32)
                };
                let n = [4, 120, 9][walk];
                for by in ["writer", "handle"] {
                    let mut want = model.range(from.clone()..).take(n);
                    let mut n_got = 0;
                    let mut see = |k: &[u8], v: &[u8]| {
                        let w = want.next().expect("a key past the last");
                        assert!(
                            (&w.0[..], &w.1[..]) == (k, v),
                            "seed {seed}, step {step}, walk {walk}, {by}: {} where {} is next",
                            String::from_utf8_lossy(k),
                            String::from_utf8_lossy(w.0)
                        );
                        n_got += 1;
                    };
                    match by {
                        "writer" => db.scan(&from, n, kv(&mut see)),
                        _ => r.scan(&from, n, kv(&mut see)),
                    }
                    .unwrap();
                    assert!(want.next().is_none(), "seed {seed}, step {step}: {n_got}");
                }
            }
        }
        merges += db.unsealed_keys();
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    assert!(merges > 0, "the premise: the writes stood unsealed");
}

/// A read in a child the process forked is refused, and leaves what the
/// parent reads as it was: the two share the memory the plaintext is in.
#[test]
fn a_read_in_a_forked_child_is_refused_and_its_parents_reads_stand() {
    let _quiet = one_at_a_time();
    let dir = common::scratch_name("forked-read");
    let o = Options {
        encryption: Encryption::Cipher(cipher(12).cache_bytes(1 << 30)),
        ..small()
    };
    let mut db = Db::create(&dir, o.clone()).unwrap();
    for i in 0..2000 {
        db.put(&k(i), &noise(i, 4 << 10));
    }
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    let mut db = Db::open(&dir, o.clone()).unwrap();
    let r = db.reader().unwrap();
    let whole = |r: &supdb::Reader| {
        let mut n = 0;
        for i in 0..2000 {
            r.read_all(
                &k(i),
                common::vf(&mut |v| {
                    assert!(v == noise(i, 4 << 10), "key {i}");
                    n += 1;
                }),
            )
            .unwrap();
        }
        assert_eq!(n, 2000);
    };
    // Some of it lent before the fork, so that the child has chunks it holds
    // to be there.
    r.read_all(&k(0), common::vf(&mut |_| {})).unwrap();
    // SAFETY: the child reads through copies of the handles and leaves by
    // `_exit`, or by the alarm's signal.
    let child = unsafe { libc::fork() };
    if child == 0 {
        // SAFETY: as above.
        unsafe { libc::alarm(30) };
        let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let refused = |e: supdb::Error| {
                assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{e}");
                let go_on =
                    "a child that is to open a store is forked once its parent has closed every one";
                assert!(e.to_string().contains(go_on), "{e}");
            };
            let mut n = 0;
            for i in 0..2000 {
                refused(r.read_all(&k(i), common::vf(&mut |_| n += 1)).unwrap_err());
                refused(r.count(&k(i)).unwrap_err());
            }
            refused(r.scan(b"", usize::MAX, kv(&mut |_, _| n += 1)).unwrap_err());
            refused(
                r.scan_prefix(b"", usize::MAX, kv(&mut |_, _| n += 1))
                    .unwrap_err(),
            );
            refused(db.read_all(&k(1), common::vf(&mut |_| n += 1)).unwrap_err());
            let mut c = r.cursor(b"", usize::MAX);
            refused(loop {
                match c.next_value() {
                    Ok(Some(_)) => n += 1,
                    Ok(None) => panic!("a cursor that ended"),
                    Err(e) => break e,
                }
            });
            assert_eq!(n, 0, "a value of the store's files handed over");
        }))
        .is_ok();
        // SAFETY: as above.
        unsafe { common::leave_child(if ok { 0 } else { 1 }) };
    }
    assert!(child > 0, "no child");
    whole(&r);
    let mut status = 0;
    // SAFETY: a wait for the child just made.
    assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
    whole(&r);
    assert_eq!(status, 0, "the child read, or never ended");
    // The parent merges what it holds, and an open after it finds it.
    for i in 0..2000 {
        db.put(&k(i), &noise(i, 4 << 10));
    }
    db.flush().unwrap();
    db.settle().unwrap();
    whole(&r);
    drop(r);
    db.close().unwrap();
    let db = Db::open(&dir, o).unwrap();
    whole(&db);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the callback of a read under `Isolation::Dirty` has the writer put
/// is in no walk of the read after the one it was put in, over keys the live
/// table holds: that walk, of `SCAN_REST` keys at the most, may hand it over.
#[test]
fn a_dirty_reads_later_walks_read_none_of_what_was_put_in_the_first() {
    let _quiet = one_at_a_time();
    const N: u32 = 3000;
    // `SCAN_REST`.
    const WALK: u32 = 1024;
    let sides = [(true, "scan"), (true, "range"), (true, "cursor")];
    for (sealed, what) in sides
        .into_iter()
        .chain([(false, "range"), (false, "cursor")])
    {
        let dir = common::scratch_name("walks-dirty");
        let mut db = Db::create(
            &dir,
            Options {
                encryption: match sealed {
                    true => Encryption::Cipher(cipher(12)),
                    false => Encryption::None,
                },
                seal_bytes: 256 << 20,
                ..small()
            },
        )
        .unwrap();
        // Not in order, which would have the callback's puts begin a table of
        // their own.
        for i in (0..N).rev() {
            db.put(&k(i), b"old");
        }
        db.commit().unwrap();
        assert_eq!(db.unsealed_keys(), N as usize, "the premise: in the table");
        let r = db.reader().unwrap();
        r.set_isolation(supdb::Isolation::Dirty);
        let mut n = 0;
        let mut see = |key: &[u8], v: &[u8]| {
            assert_eq!(key, k(n).as_slice(), "{what} sealed {sealed}");
            assert!(
                v == b"old" || v == b"new" && n < WALK,
                "{what} sealed {sealed}: key {n} reads what was put after"
            );
            if n == 0 {
                for i in 0..N {
                    db.put(&k(i), b"new");
                }
            }
            n += 1;
        };
        match what {
            "scan" => r.scan(b"", usize::MAX, kv(&mut see)).map(drop),
            "range" => r
                .scan_range(b"", b"\xff", usize::MAX, kv(&mut see))
                .map(drop),
            _ => {
                let mut c = r.cursor(b"", usize::MAX);
                while let Some((key, v)) = c.next_value().unwrap() {
                    see(key, v);
                }
                Ok(())
            }
        }
        .unwrap();
        assert_eq!(n, N, "{what} sealed {sealed}");
        assert_eq!(db.unsealed_keys(), N as usize, "the premise: put over them");
        drop(r);
        db.commit().unwrap();
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A scan under `Isolation::Dirty` is made of the keys the store held as it
/// began: what its callback has the writer put, over keys the live table
/// did not hold, is in no walk of it, in the clear and under a cipher, nor
/// in what the callback itself reads, which is of what the scan is of.
#[test]
fn a_scan_that_reads_dirty_reads_the_state_it_began_in() {
    let _quiet = one_at_a_time();
    const N: u32 = 1500;
    let old = |i| noise(i, 6 << 10);
    let sides = [false, true].iter().flat_map(|&s| [(s, false), (s, true)]);
    for (sealed, above) in sides {
        for what in ["scan", "range", "cursor"] {
            let dir = common::scratch_name("scan-dirty");
            let mut db = Db::create(
                &dir,
                Options {
                    encryption: match sealed {
                        true => Encryption::Cipher(cipher(12)),
                        false => Encryption::None,
                    },
                    seal_bytes: 256 << 20,
                    ..small()
                },
            )
            .unwrap();
            for i in 0..N {
                db.put(&k(i), &old(i));
            }
            db.flush().unwrap();
            // Staged before the scan begins, over a key the store has or
            // above them all: a reader under `Dirty` has it.
            let last = if above { b"~".to_vec() } else { k(N - 1) };
            let all = N + u32::from(above);
            db.put(&last, b"staged");
            let r = db.reader().unwrap();
            r.set_isolation(supdb::Isolation::Dirty);
            let tag = format!("{what} sealed {sealed} above {above}");
            let mut n = 0;
            let mut see = |key: &[u8], v: &[u8]| {
                assert!(n < all, "{tag}: a key put after: {key:?}");
                if n + 1 < all {
                    assert_eq!(key, k(n).as_slice(), "{tag}");
                    assert!(v == old(n), "{tag}: key {n} reads what was put after");
                } else {
                    assert_eq!(key, last, "{tag}");
                    assert_eq!(v, b"staged", "{tag}");
                }
                if n == 0 {
                    for i in 0..N {
                        if above {
                            db.put(format!("~{i:05}").as_bytes(), b"later");
                        } else {
                            db.put(&k(i), b"later");
                            db.put(&[&k(i)[..], b"+"].concat(), b"later");
                        }
                    }
                }
                let mut got = Vec::new();
                r.read_all(
                    if above { b"~00007" } else { key },
                    common::vf(&mut |v| got.push(v.to_vec())),
                )
                .unwrap();
                let want: &[&[u8]] = if above { &[] } else { &[v] };
                assert!(got == want, "{tag}: the callback's own read");
                n += 1;
            };
            match what {
                "scan" => r.scan(b"", usize::MAX, kv(&mut see)).map(drop),
                "range" => r
                    .scan_range(b"", b"\xff", usize::MAX, kv(&mut see))
                    .map(drop),
                _ => {
                    let mut c = r.cursor(b"", usize::MAX);
                    while let Some((key, v)) = c.next_value().unwrap() {
                        see(key, v);
                    }
                    Ok(())
                }
            }
            .unwrap();
            assert_eq!(n, all, "{tag}");
            let mut got = Vec::new();
            r.read_all(
                if above { b"~00007" } else { &last },
                common::vf(&mut |v| got.push(v.to_vec())),
            )
            .unwrap();
            assert_eq!(got, [b"later"], "{tag}: the read after it");
            drop(r);
            db.commit().unwrap();
            drop(db);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// The last handle dropped in a child the process forked: the cache's thread
/// is the parent's, so there is none to stop there, and the drop ends.
#[test]
fn the_last_handle_dropped_in_a_forked_child_ends() {
    let _quiet = one_at_a_time();
    let dir = common::scratch_name("forked-handle");
    let mut db = Db::create(
        &dir,
        Options {
            encryption: Encryption::Cipher(cipher(12)),
            ..small()
        },
    )
    .unwrap();
    db.put(&k(0), b"v");
    db.flush().unwrap();
    let r = db.reader().unwrap();
    drop(db);
    // SAFETY: the child drops one value and leaves by `_exit`, or by the
    // alarm's signal where the drop does not end.
    let child = unsafe { libc::fork() };
    if child == 0 {
        // SAFETY: as above.
        unsafe { libc::alarm(20) };
        let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(r))).is_ok();
        // SAFETY: as above.
        unsafe { common::leave_child(if ok { 0 } else { 1 }) };
    }
    assert!(child > 0, "no child");
    let mut status = 0;
    // SAFETY: a wait for the child just made.
    assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
    assert_eq!(status, 0, "the child's drop panicked or never ended");
    let mut got = 0;
    r.read_all(&k(0), common::vf(&mut |_| got += 1)).unwrap();
    assert_eq!(got, 1);
    drop(r);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A build of a form over records no page holds rests at each of them, as
/// it does at each page.
#[test]
fn a_build_over_records_no_page_holds_keeps_the_cache_to_its_budget() {
    let _quiet = one_at_a_time();
    let cache: u64 = 4 << 20;
    let dir = common::scratch_name("nopage-wide");
    let o = |zpages| Options {
        encryption: Encryption::Cipher(cipher(12).cache_bytes(cache)),
        inline_bytes: 8192,
        zpages,
        seal_bytes: 64 << 20,
        partition_bytes: Some(48 << 20),
        ..base()
    };
    let mut db = Db::create(&dir, o(supdb::ZPages::Off)).unwrap();
    for i in 0..5000 {
        db.put(&k(i), &noise(i, 6 << 10));
    }
    for i in 5000..6000 {
        db.put(&k(i), &[b'c'; 100]);
    }
    db.flush().unwrap();
    db.settle().unwrap();
    // Opened again, so that what the cache holds is what the build read.
    drop(db);
    let mut db = Db::open(&dir, o(supdb::ZPages::Always)).unwrap();
    db.zpages_settle().unwrap();
    let c = db.cipher_counts().unwrap().cache;
    assert_eq!(db.zpage_form_files().len(), 1, "the premise: a form built");
    assert!(
        c.fills * 4000 > 28 << 20,
        "the premise: the build read the records: {c:?}"
    );
    assert!(
        c.peak < 16 << 20,
        "the build held what it read past its budget: {c:?}"
    );
}

/// Whether an open's failure is the store's refusal of what its files
/// hold -- a changed byte's -- and not the process's or the device's: the
/// kinds the engine refuses a file's bytes by, and none of the system's
/// own errors under them. A walk of changed bytes that took every failed
/// open for the byte's read a process out of descriptors, whose every open
/// failed, as "no changed byte left the store open and unread".
fn refused_for_its_bytes(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{InvalidData, PermissionDenied};
    matches!(e.kind(), InvalidData | PermissionDenied)
        && e.raw_os_error().is_none()
        && !e.to_string().contains("os error")
}

/// `refused_for_its_bytes` takes the cipher's refusals and none of the
/// system's, bare or carried in a refusal's words.
#[test]
fn a_walk_of_changed_bytes_takes_no_failure_of_the_process_for_a_refusal() {
    use std::io::{Error, ErrorKind};
    for words in [
        "a file of the store under its cipher did not read, and nothing read from the store since",
        "refused: the log's history ends at sequence 5, and a page of wal-00000000 says",
        "not the marker of a store under a cipher",
    ] {
        assert!(refused_for_its_bytes(&Error::new(
            ErrorKind::InvalidData,
            words
        )));
    }
    assert!(refused_for_its_bytes(&Error::new(
        ErrorKind::PermissionDenied,
        "the cipher given does not open the store: the key is wrong, or the marker was changed"
    )));
    // Out of descriptors, and out of room: the system's, as the open
    // answers them and as a step of the engine's carries them.
    for os in [libc::EMFILE, libc::ENOSPC, libc::ENOMEM, libc::EACCES] {
        let e = Error::from_raw_os_error(os);
        assert!(!refused_for_its_bytes(&e), "{e}");
        let carried = Error::new(ErrorKind::InvalidData, format!("seal create: {e}"));
        assert!(!refused_for_its_bytes(&carried), "{carried}");
    }
    assert!(!refused_for_its_bytes(&Error::new(
        ErrorKind::AlreadyExists,
        "the store under a cipher is open in this process already"
    )));
}

/// A byte changed anywhere in the directory is refused, or is where the
/// log ends: what the store answers afterwards is a state it
/// acknowledged, the last or one before it, and never anything else.
/// A store's files are decrypted where they are read, so a changed byte
/// is refused in one of two places: at the open, where it is in what an
/// open reads -- the marker, a manifest, an envelope's header -- and at
/// the read that first wants it, which answers with an error and not with
/// what is left of the store, as every read after it does. Every file is
/// walked, and each of the four outcomes has to occur: a store refused at
/// its open, a store that refuses to be read, a store that lost its log's
/// tail, and a store whole where the byte was in a file nothing durable
/// rests on.
#[test]
fn a_changed_byte_is_refused_or_is_where_the_log_ends() {
    let dir = common::scratch_name("tamper");
    let history = with_a_history(&dir, 3);
    let pristine = snapshot(&dir);
    let (mut refused, mut unread, mut earlier, mut whole) = (0, 0, 0, 0);
    for (name, bytes) in &pristine {
        let stride = (bytes.len() / 24).max(1);
        let mut ats: Vec<usize> = (0..bytes.len()).step_by(stride).collect();
        if name == "store.one" {
            // The data file of a store kept in one: every envelope behind
            // a head of a megabyte, so most of two dozen steps over the
            // whole fall in the head. What lies past it is walked at steps
            // of its own, which fall in the envelopes' headers, their
            // bodies and the room between them as the steps above fall in
            // a file an envelope.
            let head = 1usize << 20;
            let fine = (bytes.len().saturating_sub(head) / 120).max(1);
            ats.extend((head..bytes.len()).step_by(fine));
        }
        for at in ats {
            restore(&dir, &pristine);
            let mut bad = bytes.clone();
            bad[at] ^= 1;
            std::fs::write(dir.join(name), &bad).unwrap();
            let db = match Db::open(&dir, tiny(3)) {
                Err(e) if refused_for_its_bytes(e.as_io()) => {
                    refused += 1;
                    continue;
                }
                Err(e) => panic!("{name}, byte {at}: an open failed, and not for the byte: {e}"),
                Ok(db) => db,
            };
            match read_digest(&db) {
                Err(e) => {
                    unread += 1;
                    assert!(
                        e.to_string().contains("did not read"),
                        "{name}, byte {at}: refused as {e}"
                    );
                    // And from then on: no read of it answers.
                    assert!(
                        db.read_all(&k(1), vf(&mut |_| ())).is_err(),
                        "{name}, byte {at}: a read answered after one had failed"
                    );
                    assert!(read_digest(&db).is_err());
                }
                Ok(d) => {
                    assert!(
                        history.contains(&d),
                        "{name}, byte {at}: read as a state the store never held"
                    );
                    if d == *history.last().unwrap() {
                        whole += 1;
                    } else {
                        earlier += 1;
                    }
                }
            }
        }
    }
    // A changed byte of the log reads as an earlier state only in the last
    // commit synced, which no page header names yet; every other is refused
    // by the header that names it, so `earlier` may be none of the bytes
    // changed here (the damage test in tests/durable.rs takes every byte).
    assert!(
        refused > 0 && unread > 0 && whole > 0,
        "refused {refused}, unread {unread}, earlier {earlier}, whole {whole}"
    );
    // And untouched, it opens whole.
    restore(&dir, &pristine);
    assert_eq!(
        digest_of(&Db::open(&dir, tiny(3)).unwrap()),
        *history.last().unwrap()
    );
}

/// The store a changed byte poisoned answers every operation after the
/// read that met it, writes as well as reads: a commit, a transaction, a
/// `sync`, a `flush`, a `settle` and the close all answer the failure in its
/// words, and nothing they were given is made durable over it -- the byte
/// put back, the store opens without them. Under the default policy, which
/// writes each commit, and under `SyncPolicy::Explicit`, which holds them.
/// The byte is the first of the tamper walk's that leaves the store open
/// and its read refused.
#[test]
fn a_store_whose_read_met_a_changed_byte_answers_every_operation_after_it() {
    for (tag, sync) in [
        ("default", supdb::SyncPolicy::Always),
        ("held", supdb::SyncPolicy::Explicit),
    ] {
        a_poisoned_store_answers_every_operation(tag, sync);
    }
}

fn a_poisoned_store_answers_every_operation(tag: &str, sync: supdb::SyncPolicy) {
    let opts = || Options { sync, ..tiny(3) };
    let dir = common::scratch_name(&format!("poisoned-{tag}"));
    let _ = with_a_history(&dir, 3);
    let pristine = snapshot(&dir);
    let mut walked: Vec<String> = Vec::new();
    let mut found = None;
    'walk: for (name, bytes) in &pristine {
        let stride = (bytes.len() / 24).max(1);
        let mut ats: Vec<usize> = (0..bytes.len()).step_by(stride).collect();
        if name == "store.one" {
            // The data file of a store kept in one: its envelopes behind a
            // head of a megabyte, walked at steps of their own, as the
            // tamper walk above walks them.
            let head = 1usize << 20;
            let fine = (bytes.len().saturating_sub(head) / 120).max(1);
            ats.extend((head..bytes.len()).step_by(fine));
        }
        for at in ats {
            restore(&dir, &pristine);
            let mut bad = bytes.clone();
            bad[at] ^= 1;
            std::fs::write(dir.join(name), &bad).unwrap();
            let db = match Db::open(&dir, opts()) {
                Ok(db) => db,
                Err(e) if refused_for_its_bytes(e.as_io()) => {
                    walked.push(format!(
                        "{name}, byte {at} of {}: refused: {e}",
                        bytes.len()
                    ));
                    continue;
                }
                Err(e) => {
                    panic!("{tag}: {name}, byte {at}: an open failed, and not for the byte: {e}")
                }
            };
            if read_digest(&db).is_err() {
                found = Some((name.clone(), at, db));
                break 'walk;
            }
            walked.push(format!("{name}, byte {at} of {}: read whole", bytes.len()));
        }
    }
    // The walk's own account where it found none.
    let (name, at, mut db) = found.unwrap_or_else(|| {
        panic!(
            "{tag}: no changed byte left the store open and unread:\n{}",
            walked.join("\n")
        )
    });
    // Every answer an error, and the poison's: the segment work's own
    // failure, where a pass of it read the changed byte, is answered once
    // by whichever call comes first.
    let mut other = Vec::new();
    let mut poisoned = |r: supdb::Result<()>, what: &str| match r {
        Ok(()) => panic!("{tag}: {name}, byte {at}: {what} answered Ok after a read failed"),
        Err(e) if e.to_string().contains("did not read") => {}
        Err(e) => other.push(format!("{what}: {e}")),
    };
    db.put(b"after", b"the poison");
    poisoned(db.commit(), "a commit");
    // The commit that failed dropped its batch (`Db::commit`): staged
    // again, it is refused again.
    db.put(b"after", b"the poison");
    poisoned(db.commit(), "a commit again");
    let mut t = db.begin();
    t.append(b"after-txn", b"v");
    poisoned(t.commit(), "a transaction");
    // Each with a write to make durable, which it refuses and drops.
    db.put(b"after", b"the poison");
    poisoned(db.sync(), "a sync");
    db.put(b"after", b"the poison");
    poisoned(db.flush(), "a flush");
    poisoned(db.settle(), "a settle");
    poisoned(db.close(), "the close");
    assert!(
        other.len() <= 1,
        "{tag}: {name}, byte {at}: answered other than the read's failure: {other:?}"
    );
    // The byte put back, and nothing else of the directory: what the store
    // made of the calls after the poison is what a reopen finds.
    let clean = &pristine.iter().find(|(n, _)| *n == name).unwrap().1;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .write(true)
        .open(dir.join(&name))
    {
        use std::io::{Seek, SeekFrom, Write};
        f.seek(SeekFrom::Start(at as u64)).unwrap();
        f.write_all(&clean[at..at + 1]).unwrap();
    }
    let db = Db::open(&dir, opts()).unwrap();
    for k in [&b"after"[..], b"after-txn"] {
        assert!(
            db.read_all(k, vf(&mut |_| ())).unwrap() == 0,
            "{tag}: {} was made durable over the poison",
            String::from_utf8_lossy(k)
        );
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A handle's read-modify-write of a key the shared table does not hold
/// reads it below the table, from the store's files, and a chunk of them
/// that fails its tag reads as bytes that are not there: the call answers
/// the failure, as a read does, and not that it read a key holding
/// nothing. A byte changed at each of many places in each envelope, the
/// store opened where it opens, its live table shared, and every key read
/// and put through a handle: each call hands over the key's value or
/// answers the failure, and one at least of the changed bytes is met by a
/// call.
#[test]
fn a_handles_read_modify_write_answers_the_failure_its_read_met() {
    a_write_on_a_read_answers_the_failure_its_read_met("rmw-poison", &|_, r, i| {
        let mut read = Vec::new();
        r.rmw(&k(i), b"put over it", vf(&mut |x| read.push(x.to_vec())))
            .map(|done| {
                (
                    done && read == [v(i, 0)],
                    format!("{done}, {} values", read.len()),
                )
            })
    });
}

/// And a conditional write, which draws its condition from the same read
/// below the table (`Reader::read_values`): a handle's, and the writer's
/// own into the shared table. Over a chunk that failed its tag the key
/// read as holding nothing, and a write on the value it holds was refused
/// as if another writer had changed it, where one on its absence was made.
#[test]
fn a_conditional_write_answers_the_failure_its_read_met() {
    use supdb::CondWrite;
    a_write_on_a_read_answers_the_failure_its_read_met("putif-poison", &|_, r, i| {
        r.put_if(&k(i), Some(&v(i, 0)), b"put over it")
            .map(|done| (done == CondWrite::Applied, format!("{done:?}")))
    });
    a_write_on_a_read_answers_the_failure_its_read_met("ownputif-poison", &|db, _, i| {
        db.put_if(&k(i), Some(&v(i, 0)), b"put over it")
            .map(|done| (done, format!("{done}")))
    });
}

/// A write of key `i` on what the store reads of it, through the writer or
/// a handle: whether it was made as on the key's value, and what it said.
type WriteOnARead = dyn Fn(&mut Db, &supdb::Reader, u32) -> supdb::Result<(bool, String)>;

/// `write` made of every key of a store under a cipher, its live table
/// shared, a byte changed at each of many places in each envelope: each
/// call answers the failure a file of the store met or `true` with what
/// it has to say, and one at least of the changed bytes is met by a call.
fn a_write_on_a_read_answers_the_failure_its_read_met(tag: &str, write: &WriteOnARead) {
    let n = 700u32;
    let opts = || Options {
        sync: supdb::SyncPolicy::Unlogged,
        atomicity: supdb::Atomicity::Write,
        ..tiny(7)
    };
    let dir = common::scratch_name(tag);
    {
        let mut db = Db::create(&dir, opts()).unwrap();
        for i in 0..n {
            db.put(&k(i), &v(i, 0));
            if i % 50 == 49 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        db.close().unwrap();
    }
    let pristine = snapshot(&dir);
    let (mut met, mut opened) = (0, 0);
    for (name, bytes) in &pristine {
        if !name.starts_with("x-") && name != "store.one" {
            continue;
        }
        let head = if name == "store.one" { 1usize << 20 } else { 0 };
        let stride = (bytes.len().saturating_sub(head) / 40).max(1);
        for at in (head..bytes.len()).step_by(stride) {
            restore(&dir, &pristine);
            let mut bad = bytes.clone();
            bad[at] ^= 1;
            std::fs::write(dir.join(name), &bad).unwrap();
            let Ok(mut db) = Db::open(&dir, opts()) else {
                continue;
            };
            opened += 1;
            let r = db.reader().unwrap();
            // The one writer's table refuses a handle's write and asks,
            // and the commit after it installs a shared one.
            let asked = r.rmw(&k(0), b"asks", vf(&mut |_| ()));
            if asked.is_err() || db.commit().is_err() || !db.live_shared() {
                continue;
            }
            for i in 0..n {
                match write(&mut db, &r, i) {
                    Err(e) => {
                        assert!(e.to_string().contains("did not read"), "{name}, {at}: {e}");
                        met += 1;
                        break;
                    }
                    Ok((as_read, said)) => assert!(
                        as_read,
                        "{name}, byte {at}: a write of key {i} on what it read answered \
                         Ok({said}) over a store with a changed byte"
                    ),
                }
            }
        }
    }
    assert!(
        met > 0,
        "{tag}: no changed byte was met by a write, of {opened} opens"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The log cut at any byte opens as the commits whose records are whole
/// before the cut, each a state the store acknowledged, later for a later
/// cut, and the whole store for the whole log -- or is refused, where the
/// cut keeps a page header that names a commit it took: a sync had covered
/// that commit, so no power cut takes it, and the store is not opened as
/// one that lost it.
#[test]
fn a_log_cut_anywhere_opens_as_the_commits_before_the_cut() {
    let dir = common::scratch_name("cut");
    let history = with_a_history(&dir, 4);
    let pristine = snapshot(&dir);
    let (log, bytes) = pristine
        .iter()
        .rfind(|(n, _)| n.starts_with("wal-"))
        .expect("a log");
    // The state each cut opens as, or none where the open refuses it: the
    // cuts in four parts, each opened on a thread and in a directory of its
    // own.
    let cuts: Vec<usize> = (0..bytes.len()).step_by(7).chain([bytes.len()]).collect();
    let opened: Vec<Option<usize>> = std::thread::scope(|s| {
        let parts: Vec<_> = cuts
            .chunks(cuts.len().div_ceil(4))
            .enumerate()
            .map(|(i, part)| {
                let (pristine, history) = (&pristine, &history);
                s.spawn(move || {
                    let dir = common::scratch_name(&format!("cut-{i}"));
                    std::fs::create_dir_all(&dir).unwrap();
                    let states = part.iter().map(|&cut| {
                        restore(&dir, pristine);
                        std::fs::write(dir.join(log), &bytes[..cut]).unwrap();
                        let db = match Db::open(&dir, tiny(4)) {
                            Ok(db) => db,
                            Err(e) if e.to_string().contains("a durable commit is missing") => {
                                return None;
                            }
                            Err(e) => panic!("cut at {cut}: {e}"),
                        };
                        let d = digest_of(&db);
                        let at = history.iter().position(|&h| h == d);
                        assert!(at.is_some(), "cut at {cut}: a state the store never held");
                        at
                    });
                    let states: Vec<_> = states.collect();
                    std::fs::remove_dir_all(&dir).unwrap();
                    states
                })
            })
            .collect();
        parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
    });
    assert_eq!(opened.len(), cuts.len(), "every cut was opened");
    let mut last = 0;
    let mut states = std::collections::BTreeSet::new();
    for (&cut, &at) in cuts.iter().zip(&opened) {
        let Some(at) = at else { continue };
        assert!(at >= last, "cut at {cut}: state {at} after state {last}");
        last = at;
        states.insert(at);
    }
    let named = opened.iter().filter(|at| at.is_none()).count();
    assert_eq!(last, history.len() - 1, "the whole log is the whole store");
    assert!(states.len() > 3, "the cuts fell in {} states", states.len());
    assert!(
        named > 0,
        "premise: a cut kept a header naming what it took"
    );
}

/// What a crash leaves in the directory beside the store: an envelope no
/// manifest names is removed at the open, and the store is whole without
/// it; a named one missing is refused.
#[test]
fn an_envelope_nobody_names_is_swept_and_one_missing_is_refused() {
    let n = 4_000;
    let dir = common::scratch_name("orphan");
    // A store of files: the envelopes here are copied, torn and removed by
    // their paths. What a store kept in one file does with room no
    // manifest names, and with a place its manifest names that is not
    // there, is `tests/onefile.rs`'s.
    let files = || common::files(under(5));
    {
        let mut db = Db::create(&dir, files()).unwrap();
        fill(&mut db, n);
    }
    let segment = names(&dir)
        .into_iter()
        .find(|name| name.starts_with("x-") && !name.ends_with(".o"))
        .expect("an envelope");
    let orphan = format!("x-{}", "ab".repeat(16));
    std::fs::copy(dir.join(&segment), dir.join(&orphan)).unwrap();
    std::fs::write(dir.join(format!("{orphan}.o")), b"torn").unwrap();
    // Names no envelope has, whatever they begin with: another's.
    let theirs = ["x-notes.tmp", "x-notes", "ord-notes", "seal-x.tmp"];
    for name in theirs {
        std::fs::write(dir.join(name), b"theirs").unwrap();
    }
    {
        let db = Db::open(&dir, files()).unwrap();
        holds(&db, n);
        assert_eq!(db.cipher_counts().unwrap().swept, 2);
    }
    for name in theirs {
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"theirs", "{name}");
        std::fs::remove_file(dir.join(name)).unwrap();
    }
    assert!(!dir.join(&orphan).exists());
    assert!(!dir.join(format!("{orphan}.o")).exists());
    // An ordered index missing is composed again from its segment, as a
    // plain store's is, and written back with the next manifest.
    let index = format!("{segment}.o");
    std::fs::remove_file(dir.join(&index)).unwrap();
    {
        let mut db = Db::open(&dir, files()).unwrap();
        holds(&db, n);
        assert!(db.ord_rebuilt() > 0);
        db.put(&k(0), &v(0, 1));
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    }
    std::fs::remove_file(dir.join(&segment)).ok();
    if !dir.join(&segment).exists() {
        // The flush above may have merged the segment away; whichever
        // envelope the store rests on now, one of them gone is refused.
        let any = names(&dir)
            .into_iter()
            .find(|name| name.starts_with("x-") && !name.ends_with(".o"));
        if let Some(any) = any {
            std::fs::remove_file(dir.join(any)).unwrap();
        }
    }
    assert!(Db::open(&dir, files()).is_err());
}

/// A fall back past a damaged slot under a cipher, where the slot passed
/// over had retired the log file holding writes only it named: the slot
/// before needs that file (`Manifest::needs_log`), and the open refuses it
/// with every file as found, where it swept the envelope the damaged slot
/// named and answered the writes' older values. Put back, the slot opens as
/// the store.
#[test]
fn a_fall_back_under_a_cipher_past_a_slot_whose_log_retired_is_refused() {
    let dir = common::scratch_name("fallback-log");
    let opts = || Options {
        seal_rotates_wal: true,
        recycle_wal: false,
        seal_bytes: 1 << 20,
        l0_trigger: 1000,
        direct_ingest: false,
        ..under(9)
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    // Each slot write, by its sequence and the file it goes to, as the
    // segment work says it (`Db::watch_slot_writes`). The files' stamps do
    // not say which was written last: they tick with the filesystem's
    // clock, four milliseconds here, the two writes fell four and eight
    // apart, and inside one tick the stamps were equal, the older slot was
    // taken for the newest and damaged, and the open stood on the newest
    // and answered Ok, once in a gate under load.
    let written = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(u64, usize)>::new()));
    let heard = written.clone();
    db.watch_slot_writes(Some(std::sync::Arc::new(
        move |w: &supdb::db::SlotWrite| {
            heard
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((w.seq, w.slot));
        },
    )));
    for i in 0..2000u32 {
        db.put(&k((i * 7919) % 2000), &v(0, 0));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    for i in (0..2000u32).step_by(7) {
        db.put(&k(i), &v(i, 1));
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    // Dropped, as a crash is here, the seal's landing the last thing
    // written: a close would flush, and the merge it lands would stand in
    // both slots' place.
    drop(db);
    // The slot written last is the newest: the one the seal of the
    // rewrites landed in. The premise: the other file's last write is an
    // earlier publish, the slot the open falls back to.
    let slot = |n: &str| dir.join(n);
    let written = written.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let &(seq, at) = written.last().expect("a slot written under the watch");
    let earlier = written.iter().rev().find(|w| w.1 != at);
    assert!(
        earlier.is_some_and(|w| w.0 < seq),
        "premise: the other slot holds an earlier publish: {written:?}"
    );
    let newest = ["manifest", "manifest.alt"][at];
    let saved = std::fs::read(slot(newest)).unwrap();
    let mut bad = saved.clone();
    let at = bad.len() / 2;
    bad[at] ^= 0x5a;
    std::fs::write(slot(newest), &bad).unwrap();
    let before = names(&dir);
    let e = match Db::open(&dir, opts()) {
        Ok(db) => {
            let mut got = Vec::new();
            db.read_all(&k(7), vf(&mut |x| got.push(x.to_vec())))
                .unwrap();
            panic!("the open fell back past the slot whose log retired and answered Ok: names {before:?} newest {newest} key7 {got:?}")
        }
        Err(e) => e.to_string(),
    };
    assert!(e.contains("needs the log file"), "the refusal's words: {e}");
    assert_eq!(
        names(&dir),
        before,
        "a refused open leaves the directory as it found it"
    );
    std::fs::write(slot(newest), &saved).unwrap();
    let db = Db::open(&dir, opts()).unwrap();
    for i in (0..2000u32).step_by(7) {
        let mut got = Vec::new();
        db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        assert_eq!(got.last(), Some(&v(i, 1)), "the rewrite of {i}, repaired");
    }
}

/// The same where the slot fallen back to is from before any log file had
/// retired, and needs none by its number: the commits of the first log
/// file, synced and then sealed by a life after, are in the damaged slot's
/// segments and in no log. In the clear and under a cipher the open refuses
/// or reads them all, whichever slot is damaged.
#[test]
fn a_fall_back_to_a_slot_from_before_any_log_retired_loses_no_synced_commit() {
    for clear in [true, false] {
        let dir = common::scratch_name(&format!("fallback-first-{clear}"));
        let opts = || Options {
            encryption: if clear {
                Encryption::None
            } else {
                under(9).encryption
            },
            seal_rotates_wal: true,
            recycle_wal: false,
            direct_ingest: false,
            ..common::files(small())
        };
        let mut db = Db::create(&dir, opts()).unwrap();
        for i in 0..50 {
            db.put(&k(i), &v(i, 0));
            db.commit().unwrap();
        }
        db.sync().unwrap();
        db.crash();
        let mut db = Db::open(&dir, opts()).unwrap();
        db.put(&k(50), &v(50, 0));
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        db.crash();
        assert!(!dir.join("wal-00000000").exists(), "premise: retired");
        let good = snapshot(&dir);
        let mut refused = 0;
        for slot in ["manifest", "manifest.alt"] {
            let mut bad = good.clone();
            let b = &mut bad.iter_mut().find(|(n, _)| n == slot).unwrap().1;
            if b.len() < 30 {
                continue;
            }
            b[27] ^= 0x5a;
            restore(&dir, &bad);
            match Db::open(&dir, opts()) {
                Ok(db) => (0..51).for_each(|i| {
                    assert_eq!(db.count(&k(i)).unwrap(), 1, "clear {clear}, {slot}: {i}")
                }),
                Err(_) => refused += 1,
            }
        }
        assert_eq!(refused, 1, "clear {clear}: the newer slot damaged");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What a kill at each slot write leaves, under a cipher: writes, seals,
/// syncs, merges and reopens beside each other, the directory copied before
/// each slot is written. Each copy opens with every commit that had
/// returned, so the place its newest slot says is behind none it does not
/// cover, with the log's files kept or recycled, rotated at the seal or
/// not, in runs of ordered ingest or in frames, and in files or in one
/// file. With the newer slot damaged it opens with every one of them, or is
/// refused: a place in a file recycled since says so.
#[test]
fn a_kill_at_any_slot_write_leaves_the_place_of_what_the_slot_covers() {
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
    use std::sync::{Arc, Mutex};
    const SLOTS: [&str; 2] = ["manifest", "manifest.alt"];
    type Kill = (u32, u64, Vec<(String, Vec<u8>)>);
    let (mut kills, mut refused, mut fell_back) = (0, 0, 0);
    for set in 0..16 {
        let on = |bit: u32| set >> bit & 1 == 1;
        let dir = common::scratch_name(&format!("slot-kills-{set}"));
        let opts = || Options {
            seal_bytes: 8 << 10,
            recycle_wal: on(0),
            seal_rotates_wal: on(1),
            direct_ingest: on(2),
            direct_puts: on(2),
            one_file: on(3),
            l0_trigger: 2,
            ..under(57)
        };
        let done = Arc::new(AtomicU32::new(0));
        let seen: Arc<Mutex<Vec<Kill>>> = Arc::default();
        let watch = |db: &Db| {
            let (done, seen, dir) = (done.clone(), seen.clone(), dir.clone());
            db.watch_slot_writes(Some(Arc::new(move |w: &supdb::db::SlotWrite| {
                let returned = done.load(SeqCst);
                let kill = (returned, w.seq, snapshot_beside(&dir));
                seen.lock().unwrap().push(kill);
            })));
        };
        let mut db = Db::create(&dir, opts()).unwrap();
        for c in 0..240u32 {
            if c % 80 == 40 {
                db.crash();
                db = Db::open(&dir, opts()).unwrap();
            }
            if c % 80 == 0 || c % 80 == 40 {
                watch(&db);
            }
            for i in 0..4 {
                db.put(&k(c * 4 + i), &[c as u8; 60]);
            }
            db.put(&k(100_000 + c % 7), &v(c, 0));
            db.commit().unwrap();
            done.store(c + 1, SeqCst);
            match c % 23 {
                5 => db.seal().unwrap(),
                11 => db.sync().unwrap(),
                17 => db.flush().unwrap(),
                _ => {}
            }
        }
        db.settle().unwrap();
        db.crash();
        let opened = |what: &str, n: u32| -> Option<String> {
            let db = match Db::open(&dir, opts()) {
                Ok(db) => db,
                Err(e) => return Some(e.to_string()),
            };
            for c in 0..n {
                for i in 0..4 {
                    assert_eq!(db.count(&k(c * 4 + i)).unwrap(), 1, "{what}: {c}");
                }
            }
            db.crash();
            None
        };
        let mut seen = std::mem::take(&mut *seen.lock().unwrap());
        seen.push((240, u64::MAX, snapshot(&dir)));
        for (n, seq, files) in &seen {
            kills += 1;
            let what = format!("set {set}, the slot of {seq}, {n} commits");
            restore(&dir, files);
            let e = opened(&what, *n);
            assert_eq!(e, None, "{what}");
            for slot in SLOTS {
                let mut bad = files.clone();
                let at = bad.iter().position(|(n, _)| n == slot).unwrap();
                let len = bad[at].1.len();
                if len == 0 {
                    continue;
                }
                bad[at].1[len / 2] ^= 0x5a;
                restore(&dir, &bad);
                match opened(&format!("{what}, {slot} damaged"), *n) {
                    None => fell_back += 1,
                    Some(_) => refused += 1,
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    println!("{kills} kills, {fell_back} opened on the other slot, {refused} refused");
    assert!(kills > 200 && refused > 0 && fell_back > kills, "{kills}");
}

/// A store dropped without its close, its memory gone with it, opens from
/// its directory as everything it had committed; and a copy of the
/// directory taken while the store is open opens beside it, under the same
/// cipher, as the store at that moment.
#[test]
fn a_crash_and_a_copy_open_as_what_was_committed() {
    let n = 12_000;
    let dir = common::scratch_name("crash");
    {
        let mut db = Db::create(&dir, under(6)).unwrap();
        for i in 0..n {
            db.append(&k(i), &v(i, 0));
            if i % 250 == 249 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        for i in (0..n).rev().step_by(3) {
            db.put(&k(i), &v(i, 1));
            if i % 250 < 3 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        // No flush, no settle, no close: seals in flight, the tail in the
        // log, and every memory file gone at the drop.
    }
    // And again before anything is written: what the first open replayed
    // out of the log is in memory alone, so the log it replayed has to be
    // there for the second.
    holds(&Db::open(&dir, under(6)).unwrap(), n);
    let mut db = Db::open(&dir, under(6)).unwrap();
    holds(&db, n);
    db.flush().unwrap();
    db.settle().unwrap();
    let copy = common::scratch_name("crash-copy");
    std::fs::create_dir_all(&copy).unwrap();
    restore(&copy, &snapshot(&dir));
    let twin = Db::open(&copy, under(6)).unwrap();
    holds(&twin, n);
    holds(&db, n);
}

/// A sealed log's file cut inside its header or page 0's, as a power cut
/// leaves one a rotation had just begun (the twin in the clear is
/// `tests/db.rs`'s `a_wal_header_torn_by_power_loss_opens_and_is_rewritten`):
/// the store opens on its segments, and the commits after it are logged
/// behind headers written whole.
#[test]
fn a_sealed_log_cut_inside_its_headers_opens_and_is_begun_again() {
    let dir = common::scratch_name("torn-sealed-header");
    let opts = || Options {
        encryption: Encryption::Cipher(cipher(23)),
        seal_rotates_wal: true,
        recycle_wal: false,
        direct_ingest: false,
        ..small()
    };
    let live = || {
        let n = names(&dir)
            .into_iter()
            .filter(|n| n.starts_with("wal-"))
            .max();
        dir.join(n.expect("a log file"))
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    db.flush().unwrap();
    drop(db);
    // The sealed header is 108 bytes, and page 0's 16 stand behind it.
    for cut in [107u64, 108, 109, 123] {
        let log = live();
        let f = std::fs::OpenOptions::new().write(true).open(&log).unwrap();
        assert_eq!(f.metadata().unwrap().len(), 108 + 16, "both headers alone");
        f.set_len(cut).unwrap();
        drop(f);
        let mut db = Db::open(&dir, opts()).unwrap();
        assert_eq!(db.count(b"k").unwrap(), 1, "cut {cut}");
        let key = format!("after{cut}");
        db.append(key.as_bytes(), b"x");
        db.commit().unwrap();
        drop(db);
        let mut db = Db::open(&dir, opts()).unwrap();
        assert_eq!(db.count(key.as_bytes()).unwrap(), 1, "cut {cut}: reopened");
        // Sealed, so that the next cut meets a log of its headers again.
        db.flush().unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same of a log file of v0.1.0's form, whose header holds no link: cut
/// inside page 0's header behind a file with records, it is begun again after
/// the last of those, and the commit made there opens at the next open.
/// Whole, it is not. The store is the one v0.1.0 made (`tests/data/v0.1.0/files-cipher`), with the
/// file its next rotation would begin beside its own.
#[test]
fn a_sealed_log_of_the_old_form_cut_inside_its_headers_is_begun_again() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/v0.1.0/files-cipher/store");
    let dir = common::scratch_name("torn-old-header");
    std::fs::create_dir_all(&dir).unwrap();
    for e in std::fs::read_dir(&fixture).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), dir.join(e.file_name())).unwrap();
    }
    let opts = || Options {
        encryption: Encryption::Cipher(StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new).key_id(7)),
        seal_rotates_wal: true,
        recycle_wal: false,
        direct_ingest: false,
        ..Options::default()
    };
    let found = snapshot(&dir);
    // The store's key, from the marker its first open writes anew.
    drop(Db::open(&dir, opts()).unwrap());
    let store = Gcm::new(&store_key_of(&dir, &Gcm::new(&[7; 32])));
    let before = std::fs::read(fixture.join("wal-00000002")).unwrap();
    let kind = before[7];
    assert!(before.starts_with(b"SUPDBWE"), "premise: v0.1.0's form");
    assert!(before.len() > 92, "premise: records behind both headers");
    // The header v0.1.0 wrote: the name, the kind, the id and the wrapped
    // key; and page 0's 16 bytes behind its 76.
    let id = 3u64.to_le_bytes();
    let bound = [&b"log\0"[..], &id, &[kind]].concat();
    let wrap = supdb::crypt::KeyWrap::wrap(&store, &[9; 32], &bound).unwrap();
    let whole = [&before[..8], &id, &wrap, &before[76..92]].concat();
    assert_eq!(whole.len(), 92);
    for cut in [75, 76, 77, 91] {
        restore(&dir, &found);
        std::fs::write(dir.join("wal-00000003"), &whole[..cut]).unwrap();
        let mut db = Db::open(&dir, opts()).unwrap();
        db.append(b"after", b"x");
        db.commit().unwrap();
        drop(db);
        let db = Db::open(&dir, opts()).unwrap_or_else(|e| panic!("cut {cut}: {e}"));
        assert_eq!(db.count(b"after").unwrap(), 1, "cut {cut}: reopened");
        drop(db);
        let log = std::fs::read(dir.join("wal-00000003")).unwrap();
        assert!(log.starts_with(b"SUPDBWF"), "cut {cut}: begun again there");
    }
    // Whole, it is gone on in as it stands, and says nothing of what came
    // before it: the file a rotation begins after it links to zeroes, which
    // an open that walks all three takes.
    restore(&dir, &found);
    std::fs::write(dir.join("wal-00000003"), &whole).unwrap();
    let mut db = Db::open(&dir, opts()).unwrap();
    let walked = snapshot(&dir);
    db.flush().unwrap();
    db.append(b"after", b"x");
    db.commit().unwrap();
    drop(db);
    let next = std::fs::read(dir.join("wal-00000004")).unwrap();
    assert_eq!(next[16..32], [0; 16], "premise: a link of zeroes");
    restore(&dir, &walked);
    assert_eq!(
        std::fs::read(dir.join("wal-00000003")).unwrap(),
        whole,
        "premise: gone on in as it stood"
    );
    std::fs::write(dir.join("wal-00000004"), &next).unwrap();
    let db = Db::open(&dir, opts()).unwrap();
    assert_eq!(db.count(b"after").unwrap(), 1);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store v0.1.0 left with commits in its live log, opened and gone on
/// in: the file stays of v0.1.0's form, whatever its open appends there,
/// and a cut of it at any byte past what was found opens to the commits
/// before the cut, goes on, and opens again.
#[test]
fn a_live_log_of_the_old_form_is_gone_on_in_and_cut_at_any_byte() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/v0.1.0/files-cipher/store");
    let dir = common::scratch_name("old-live-log");
    std::fs::create_dir_all(&dir).unwrap();
    for e in std::fs::read_dir(&fixture).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), dir.join(e.file_name())).unwrap();
    }
    let opts = || Options {
        encryption: Encryption::Cipher(StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new).key_id(7)),
        direct_ingest: false,
        // Nothing synced past what was found, so that a cut is a power
        // loss's and not damage.
        sync: supdb::SyncPolicy::EveryN(u32::MAX),
        ..Options::default()
    };
    let live = dir.join("wal-00000002");
    let mut db = Db::open(&dir, opts()).unwrap();
    let mut ends = vec![db.wal_durable().2 as usize];
    assert_eq!(db.wal_durable().0, live, "premise: the file found is live");
    for i in 0..4 {
        db.append(format!("on{i}").as_bytes(), b"x");
        db.commit().unwrap();
        ends.push(db.wal_durable().2 as usize);
    }
    db.crash();
    let whole = snapshot(&dir);
    let log = std::fs::read(&live).unwrap();
    assert!(log.starts_with(b"SUPDBWE"), "the file changed its form");
    assert!(log.len() == ends[4] && ends[0] > 92, "premise: {ends:?}");
    for cut in (ends[0]..=ends[4]).step_by(7).chain(ends.iter().copied()) {
        restore(&dir, &whole);
        std::fs::write(&live, &log[..cut]).unwrap();
        let kept = ends[1..].iter().filter(|&&e| e <= cut).count();
        for life in 0..2 {
            let mut db = Db::open(&dir, opts()).unwrap_or_else(|e| panic!("cut {cut}: {e}"));
            for i in 0..4 {
                let n = db.count(format!("on{i}").as_bytes()).unwrap();
                assert_eq!(n, u64::from(i < kept), "cut {cut}, life {life}: {i}");
            }
            let after = db.count(b"after").unwrap();
            assert_eq!(after, life, "cut {cut}, life {life}");
            db.append(b"after", b"x");
            db.commit().unwrap();
            db.crash();
        }
        assert!(std::fs::read(&live).unwrap().starts_with(b"SUPDBWE"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store under a cipher recycles its log's files (`Options::recycle_wal`):
/// a file a durable segment has retired is kept under a spare's name and
/// renamed to be the next log, written in place over its last life's
/// records. Those are sealed under the last life's key and the new file's
/// header holds another, so the first of them fails its tag, and that is
/// where the new log ends: nothing of a file's last life is read back.
/// The spare is in the directory, holds nothing in the clear, and is the
/// file the next rotation's log is, by its inode. Across crashes the store
/// holds what it committed, each value once; an open takes no spare it
/// finds, and closed, a store leaves none.
#[test]
fn a_recycled_log_under_a_cipher_holds_what_was_committed_and_no_more() {
    use std::os::unix::fs::MetadataExt;
    let dir = common::scratch_name("recycle");
    let opts = || Options {
        recycle_wal: true,
        seal_bytes: 64 << 10,
        l0_trigger: 2,
        ..under(14)
    };
    // A log or spare file by its name and its identity, the inode with the
    // time it was made: a rename keeps both, and an inode number the
    // filesystem gives again to a new file has a new birth.
    let files = || -> Vec<(String, (u64, Option<std::time::SystemTime>))> {
        names(&dir)
            .into_iter()
            .filter(|n| n.starts_with("wal-") || n.starts_with("spare-"))
            // A file the segment work retired or renamed since the
            // listing is not there to ask.
            .filter_map(|n| {
                let m = std::fs::metadata(dir.join(&n)).ok()?;
                Some((n, (m.ino(), m.created().ok())))
            })
            .collect()
    };
    let key = |i: u32| format!("{KEY_MARK}{i:05}").into_bytes();
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    let holds_model = |db: &Db, model: &BTreeMap<Vec<u8>, Vec<Vec<u8>>>, when: &str| {
        for (k, want) in model {
            let mut got: Vec<Vec<u8>> = Vec::new();
            db.read_all(k, vf(&mut |x| got.push(x.to_vec()))).unwrap();
            assert_eq!(&got, want, "{when}");
        }
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    // A round's writes and their commit. Out of order, so that every write
    // goes through the log, and enough of them for a few rounds to take the
    // log past its size and rotate it.
    let write_round = |db: &mut Db, model: &mut BTreeMap<Vec<u8>, Vec<Vec<u8>>>, round: u32| {
        for i in 0u32..400 {
            let k = key((i * 7 + round) % 500);
            let v = format!("{MARK} round {round} write {i}").into_bytes();
            db.append(&k, &v);
            model.entry(k).or_default().push(v);
        }
        db.commit().unwrap();
    };
    let mut round = 0u32;
    while round < 16 {
        write_round(&mut db, &mut model, round);
        if round % 4 == 3 {
            drop(db);
            db = Db::open(&dir, opts()).unwrap();
            holds_model(&db, &model, &format!("after the crash in round {round}"));
        }
        round += 1;
    }
    // Rounds until the log has rotated: the live file is another.
    let mut rotate = |db: &mut Db, model: &mut BTreeMap<Vec<u8>, Vec<Vec<u8>>>| {
        let (before, _, _) = db.wal_durable();
        let from = round;
        while db.wal_durable().0 == before {
            write_round(db, model, round);
            round += 1;
            assert!(round < from + 64, "the log never rotated");
        }
    };
    // Whether a rotation of the rounds above found a spare waiting was the
    // segment work's timing: a retired log is offered as the spare on that
    // thread, behind a seal's durable landing, and a rotation that comes
    // first makes its file. So the spare is held here, not waited for. A
    // rotation leaves a closed log; the flush's durable landing retires it,
    // and with no spare waiting it is kept as one, which the settle joins;
    // the rotation after that takes it. A log pre-written ahead of its tail
    // (`Options::wal_ahead_bytes`) is made with no spare, so the first is
    // always a retired file.
    rotate(&mut db, &mut model);
    db.flush().unwrap();
    db.settle().unwrap();
    let (spare_was, spare_id) = files()
        .into_iter()
        .find(|(n, _)| n.starts_with("spare-"))
        .unwrap_or_else(|| panic!("a retired log is kept as the spare: {:?}", names(&dir)));
    rotate(&mut db, &mut model);
    // The file that was the spare is the log now: recycled, not made.
    let (live, _, _) = db.wal_durable();
    let m = std::fs::metadata(&live).unwrap();
    assert_eq!(
        (m.ino(), m.created().ok()),
        spare_id,
        "the rotation made {live:?} where {spare_was} was waiting: {:?}",
        names(&dir)
    );
    db.flush().unwrap();
    db.settle().unwrap();
    // The live log's last life lies behind its header, longer than what
    // this life goes on to write: two commits, a crash, and none of the
    // old records read back as a value twice.
    for (k, v) in [("new-a", "A"), ("new-b", "B")] {
        db.append(k.as_bytes(), v.as_bytes());
        model
            .entry(k.as_bytes().to_vec())
            .or_default()
            .push(v.as_bytes().to_vec());
        db.commit().unwrap();
    }
    for needle in [MARK, KEY_MARK] {
        assert!(
            files_holding(&dir, needle.as_bytes()).is_empty(),
            "{needle} in the clear in {:?}",
            files_holding(&dir, needle.as_bytes())
        );
    }
    drop(db);
    let mut db = Db::open(&dir, opts()).unwrap();
    holds_model(&db, &model, "after the crash behind a recycled log");
    // A spare of this life's: the open takes none it finds, so a rotation
    // and a durable landing retire a log of this life into one.
    rotate(&mut db, &mut model);
    db.flush().unwrap();
    db.settle().unwrap();
    drop(db);
    // A crash at a rotation, as it leaves the directory: the spare under
    // the next log's name, and its new header not on the device, so the
    // header there is its last life's, a key wrapped for another file.
    // That reads as a log with nothing in it, whatever the open's own
    // policy: a store opened with recycling off after one that recycled
    // meets the state the recycling left.
    let live: u64 = names(&dir)
        .iter()
        .filter_map(|n| n.strip_prefix("wal-")?.parse().ok())
        .max()
        .unwrap();
    let spare_name = names(&dir)
        .into_iter()
        .find(|n| n.starts_with("spare-"))
        .expect("a spare while the store was open");
    let next = dir.join(format!("wal-{:08}", live + 1));
    std::fs::rename(dir.join(&spare_name), &next).unwrap();
    let kept = std::fs::read(&next).unwrap();
    // The premise: what stands under the next log's name is a sealed log's
    // header of a kind, a key wrapped for another file.
    assert!(
        kept.starts_with(b"SUPDBWF") && matches!(kept.get(7), Some(0x14..=0x16)),
        "{:?}",
        &kept[..8.min(kept.len())]
    );
    let crashed = snapshot(&dir);
    let unrecycled = || Options {
        recycle_wal: false,
        ..opts()
    };
    {
        let mut db = Db::open(&dir, unrecycled())
            .unwrap_or_else(|e| panic!("a crash at a rotation, opened recycling nothing: {e}"));
        holds_model(
            &db,
            &model,
            "after the crash at a rotation, opened recycling nothing",
        );
        db.append(b"new-u", b"U");
        db.commit().unwrap();
        drop(db);
        let db = Db::open(&dir, unrecycled()).unwrap();
        let mut with_u = model.clone();
        with_u
            .entry(b"new-u".to_vec())
            .or_default()
            .push(b"U".to_vec());
        holds_model(&db, &with_u, "and after a commit there, recycling nothing");
    }
    restore(&dir, &crashed);
    // And a file there that is no sealed log's at all is nobody's last
    // life: refused.
    let mut strange = kept.clone();
    strange[0] ^= 0x55;
    std::fs::write(&next, &strange).unwrap();
    assert!(
        Db::open(&dir, opts()).is_err(),
        "a log file that is not a sealed log's opened"
    );
    std::fs::write(&next, &kept).unwrap();
    let mut db = Db::open(&dir, opts()).unwrap();
    holds_model(&db, &model, "after the crash at a rotation");
    db.append(b"new-c", b"C");
    model
        .entry(b"new-c".to_vec())
        .or_default()
        .push(b"C".to_vec());
    db.commit().unwrap();
    drop(db);
    let db = Db::open(&dir, opts()).unwrap();
    holds_model(&db, &model, "and after a commit into the log begun there");
    db.close().unwrap();
    assert!(
        !files().iter().any(|(n, _)| n.starts_with("spare-")),
        "a closed store left a spare: {:?}",
        names(&dir)
    );
    holds_model(&Db::open(&dir, opts()).unwrap(), &model, "reopened");
}

/// Ordered ingest under a cipher (`Options::direct_ingest`): keys above
/// the store's greatest go to an ordered run, as a plain store's do, and
/// the run's file is a memory file, so each commit of it is sealed into
/// the log as well, which is what a crash leaves. A store dropped in the
/// middle of a run opens with every commit of the run and nothing of the
/// batch that was not committed; a run left for a key out of order, and a
/// run closed by a flush, read as themselves; and nothing of a run is in
/// the directory in the clear, its file's name included.
#[test]
fn an_ordered_run_under_a_cipher_keeps_its_commits_through_the_log() {
    let n = 24_000u32;
    let dir = common::scratch_name("runs");
    let opts = || under(15);
    let check = |db: &Db, upto: u32, what: &str| {
        let mut at = 0u32;
        db.scan(
            b"",
            usize::MAX,
            kv(&mut |key, val| {
                assert_eq!(key, k(at).as_slice(), "{what}");
                assert_eq!(val, v(at, 0).as_slice(), "{what}: key {at}");
                at += 1;
            }),
        )
        .unwrap();
        assert_eq!(at, upto, "{what}");
        for i in (0..upto).step_by(97) {
            let mut got: Vec<Vec<u8>> = Vec::new();
            db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
                .unwrap();
            assert_eq!(got, [v(i, 0)], "{what}: key {i}");
        }
    };
    {
        let mut db = Db::create(&dir, opts()).unwrap();
        for i in 0..n / 2 {
            db.append(&k(i), &v(i, 0));
            if i % 250 == 249 {
                db.commit().unwrap();
            }
            if i == 249 {
                // In the log, and synced there, as the policy says.
                let (_, synced, written) = db.wal_durable();
                assert!(
                    written > 250 * 60,
                    "the run's first commit is not in the log"
                );
                assert_eq!(synced, written, "a run's commit left the log unsynced");
            }
        }
        let (runs, logged) = db.direct_runs();
        assert!(runs > 0, "no ordered run was opened under the cipher");
        assert!(
            logged >= u64::from(n / 2 / 250) - 1,
            "{logged} commits of {runs} runs went to the log"
        );
        check(&db, n / 2, "a run in progress");
        // A batch appended and not committed, and the store gone.
        for i in n / 2..n / 2 + 100 {
            db.append(&k(i), &v(i, 0));
        }
    }
    assert!(
        names(&dir).iter().all(|f| !f.contains("direct")),
        "a run's own file in the directory: {:?}",
        names(&dir)
    );
    {
        let mut db = Db::open(&dir, opts()).unwrap();
        check(&db, n / 2, "after the crash in the middle of a run");
        // The rest in order, a run again, left for a key out of order
        // with a batch in hand, and the store flushed.
        for i in n / 2..n {
            db.append(&k(i), &v(i, 0));
            if i % 250 == 249 {
                db.commit().unwrap();
                // The log rotates under a run as under any commits: a
                // file of it passes the size a seal is cut at by a
                // commit, and no more.
                let (_, _, written) = db.wal_durable();
                assert!(
                    written < 2 * (256 << 10),
                    "a log file of {written} bytes under a run"
                );
            }
            if i == n - 100 {
                assert!(db.direct_runs().0 > 0, "no run after the reopen");
            }
        }
        db.append(b"a key below every other", b"left the run");
        db.commit().unwrap();
        db.delete(b"a key below every other");
        db.commit().unwrap();
        check(&db, n, "a run left for a key out of order");
        db.flush().unwrap();
        db.settle().unwrap();
        check(&db, n, "flushed");
        // The log rotates under a run as under any commits, and what a
        // closed run's segment covers retires: several runs' worth of
        // records went through it, and it holds a file or two.
        let logs: u64 = names(&dir)
            .iter()
            .filter(|f| f.starts_with("wal-"))
            .map(|f| std::fs::metadata(dir.join(f)).unwrap().len())
            .sum();
        assert!(
            logs < 3 * (256 << 10),
            "{logs} bytes of log after an ordered load of {n} keys"
        );
    }
    for name in names(&dir) {
        let known = name == "supdb.cipher"
            // The store lock: empty, and named alike in every store.
            || name == "LOCK"
            || name.starts_with("manifest")
            || name.starts_with("wal-")
            || name.starts_with("spare-")
            || (name == "store.one" && common::one_file_switch())
            || name.starts_with("x-");
        assert!(known, "a file named {name}");
    }
    for needle in [MARK, KEY_MARK] {
        assert!(files_holding(&dir, needle.as_bytes()).is_empty());
    }
    check(&Db::open(&dir, opts()).unwrap(), n, "reopened");
}

/// A run that closes is made durable where it closes, on the thread that
/// finishes its segment, as a plain run's segment is synced there. Left
/// to the manifest, which writes the envelope of whatever it names that
/// has none, the cipher over a run's segment was the segment work's to
/// do, on the thread every landing goes through. A store's first run
/// closes under the name it keeps, so nothing renames it on the way.
#[test]
fn a_closed_runs_segment_is_sealed_where_it_closes() {
    let dir = common::scratch_name("run-close");
    let mut db = Db::create(&dir, under(17)).unwrap();
    for i in 0..2_000u32 {
        db.append(&k(i), &v(i, 0));
        if i % 250 == 249 {
            db.commit().unwrap();
        }
    }
    assert_eq!(db.direct_runs().0, 1, "one run");
    db.flush().unwrap();
    db.settle().unwrap();
    let c = db.cipher_counts().unwrap();
    assert!(c.persisted > 0, "the run's segment has no envelope: {c:?}");
    assert_eq!(
        c.late, 0,
        "the run's envelope was left to the manifest that names it: {c:?}"
    );
    let mut seen = 0u32;
    db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
        .unwrap();
    assert_eq!(seen, 2_000);
}

/// An ordered run's table reads the records it has committed through a
/// mapping of the run's own file, and under a cipher that file is memory
/// the store's cache takes for its view once the run has closed and has
/// its envelope. The cache gives back by taking pages out of that memory,
/// so while a table still maps the run its file is not the cache's to
/// give back: a snapshot taken over a run reads every key of it after the
/// run has closed and the store has been read through a cache a fraction
/// of its size, and once the snapshot has gone the run's file is given
/// back as any is.
#[test]
fn a_runs_table_reads_its_run_while_the_cache_turns_over() {
    let _quiet = one_at_a_time();
    let n = 120_000u32;
    let run = 40_000u32;
    let cache: u64 = 2 << 20;
    let dir = common::scratch_name("run-map");
    let opts = || Options {
        encryption: Encryption::Cipher(cipher(16).cache_bytes(cache)),
        // The run is one table: no seal at a share of the store.
        seal_bytes: 64 << 20,
        seal_max_pct: 0,
        seal_idle: false,
        direct_map_bytes: 64 << 10,
        ..small()
    };
    {
        // A store several times the cache under the run, made with small
        // seals so that it is partitions.
        let mut db = Db::create(
            &dir,
            Options {
                encryption: Encryption::Cipher(cipher(16).cache_bytes(cache)),
                ..small()
            },
        )
        .unwrap();
        fill(&mut db, n);
    }
    let mut db = Db::open(&dir, opts()).unwrap();
    assert!(stored_bytes(&dir) > 4 * cache);
    let top = |i: u32| format!("{KEY_MARK}zz-{i:08}").into_bytes();
    for i in 0..run {
        db.append(&top(i), &v(i, 3));
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    assert!(
        db.direct_runs().0 > 0,
        "the keys above the store's took no run"
    );
    assert!(
        db.stream_recycled() > 0,
        "the run's table gave no block up, and reads nothing through the run's file"
    );
    let snap = db.reader().unwrap();
    snap.snapshot();
    // The run closed and durable, its table held by the snapshot alone.
    db.flush().unwrap();
    db.settle().unwrap();
    // The store under the run, read through: every seventh key of it and
    // a scan of all of it, the run's keys with it.
    let under_it = |db: &Db| {
        for i in (0..n).step_by(7) {
            let mut got: Vec<Vec<u8>> = Vec::new();
            db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
                .unwrap();
            let round = u32::from((n - 1 - i).is_multiple_of(3));
            assert_eq!(got, [v(i, round)], "key {i}");
        }
        let mut seen = 0u32;
        db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
            .unwrap();
        assert_eq!(seen, n + run);
    };
    let through = |h: &supdb::Reader, what: &str| {
        for i in (0..run).step_by(7) {
            let mut got: Vec<Vec<u8>> = Vec::new();
            h.read_all(&top(i), vf(&mut |x| got.push(x.to_vec())))
                .unwrap();
            assert_eq!(got, [v(i, 3)], "{what}: key {i} of the run");
        }
    };
    for round in 0..3 {
        // The store under the run read through, several times the cache.
        let before = db.cipher_counts().unwrap().cache.evicted_units;
        under_it(&db);
        assert!(
            db.cipher_counts().unwrap().cache.evicted_units > before,
            "round {round}: nothing was given back"
        );
        through(
            &snap,
            &format!("round {round}, through the snapshot's table"),
        );
    }
    snap.release();
    drop(snap);
    // The store keeps a table it has replaced until its next publish
    // (`State::replaced`), so the run's table goes with one: a write, a
    // flush. Nothing maps the run then, and its file is given back with
    // the rest.
    db.put(&top(run), b"the next publish");
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    for i in (0..n).step_by(7) {
        let mut got: Vec<Vec<u8>> = Vec::new();
        db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        assert_eq!(got.len(), 1, "key {i}");
    }
    common::wait_for_with(
        || {
            let c = db.cipher_counts().unwrap().cache;
            c.held <= c.budget
        },
        || {
            format!(
                "the cache back within its budget with nothing reading: {:?}",
                db.cipher_counts().unwrap().cache
            )
        },
    );
    for i in (0..run).step_by(11) {
        let mut got: Vec<Vec<u8>> = Vec::new();
        db.read_all(&top(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        assert_eq!(got, [v(i, 3)], "key {i} of the run, from its segment");
    }
}

/// The compact form under a cipher (`ZPages::Always`): every partition is
/// given its form file, built from records read through the store's cache
/// by the piece; reads are answered through it; it is in the directory as
/// an envelope beside its segment's and as nothing else; and the next
/// open finds it there and builds none. Ordered, so that the run is under
/// it too, with a crash before the first settle.
#[test]
fn the_compact_form_under_a_cipher_is_built_read_and_found_again() {
    let n = 12_000;
    let dir = common::scratch_name("forced");
    let asked = || Options {
        direct_ingest: true,
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        ..under(7)
    };
    {
        let mut db = Db::create(&dir, asked()).unwrap();
        // Ordered, committed, and dropped.
        for i in 0..n {
            db.append(&k(i), &v(i, 0));
            if i % 250 == 249 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
    }
    let (partitions, all) = {
        let mut db = Db::open(&dir, asked()).unwrap();
        let mut seen = 0u32;
        db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
            .unwrap();
        assert_eq!(seen, n, "what was committed before the crash");
        for i in (0..n).rev().step_by(3) {
            db.put(&k(i), &v(i, 1));
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        db.zpages_settle().unwrap();
        let forms = db.zpage_form_files();
        assert!(!forms.is_empty(), "no form file under a cipher");
        assert!(
            forms.iter().all(|f| !f.3),
            "a form file out of service: {forms:?}"
        );
        let before = db.zpage_counts();
        assert!(before.build_starts > 0, "no build begun");
        assert_eq!(before.build_failed, 0, "a build failed");
        holds(&db, n);
        let after = db.zpage_counts();
        assert!(
            after.reads > before.reads,
            "no read was answered through the form"
        );
        assert_eq!(after.fallbacks, before.fallbacks, "a read fell back");
        (forms.len(), names(&dir))
    };
    // Among the store's files: an envelope a form file, beside its
    // segment's, and no name or byte of the store's in the clear.
    let forms: Vec<&String> = all.iter().filter(|n| n.ends_with(".z")).collect();
    assert_eq!(forms.len(), partitions, "an envelope a form file: {all:?}");
    for z in &forms {
        let seg = z.strip_suffix(".z").unwrap();
        assert!(
            all.iter().any(|n| n == seg),
            "{z} beside no segment's envelope"
        );
    }
    for name in &all {
        let known = name == "supdb.cipher"
            // The store lock: empty, and named alike in every store.
            || name == "LOCK"
            || name.starts_with("manifest")
            || name.starts_with("wal-")
            || name.starts_with("spare-")
            || (name == "store.one" && common::one_file_switch())
            || name.starts_with("x-");
        assert!(known, "a file named {name}");
    }
    for needle in [MARK, KEY_MARK] {
        assert!(files_holding(&dir, needle.as_bytes()).is_empty());
    }
    // What a crash in the middle of a form file's envelope leaves: the
    // temp name it is written under, which the next open removes.
    let torn = format!("{}.tmp", forms[0]);
    std::fs::write(dir.join(&torn), b"half an envelope").unwrap();
    // The next open attaches what is there.
    let mut db = Db::open(&dir, asked()).unwrap();
    assert!(
        !dir.join(&torn).exists(),
        "a torn envelope outlived the open"
    );
    db.zpages_settle().unwrap();
    let counts = db.zpage_counts();
    assert_eq!(counts.build_starts, 0, "a form file built again");
    assert_eq!(
        db.zpage_form_files().len(),
        partitions,
        "the form files the last open left"
    );
    holds(&db, n);
    assert!(db.zpage_counts().reads > counts.reads);
    assert_eq!(db.zpage_counts().fallbacks, counts.fallbacks);
}

/// The compact form of a store several times its cache: every form file
/// is built through the cache, the builder's reads resting so that the
/// cache gives back what the pages before were read from; the store's
/// reads are answered through the forms; and what the store holds of
/// itself stays at its cache's size and a slack through the builds and the
/// reads, and through a reopen that attaches every form file.
#[test]
fn the_compact_form_is_built_and_read_within_a_cache_the_store_does_not_fit() {
    let _quiet = one_at_a_time();
    // Twice. With the builds left to the form's own settle, every one of
    // them falls between the two readings of the cache, and what they gave
    // back is counted exactly. With the builds begun as the partitions land
    // (the default), they run beside the fill's seals and merges, and how
    // many are left for the settle is the timing's: a third had run by the
    // first reading in every run looked at, and all of them in one run of a
    // gate's stride group, which read "the builds gave nothing back" off a
    // cache that had given back 690 units before that reading.
    for eager in [false, true] {
        a_form_larger_than_its_cache(eager);
    }
}

fn a_form_larger_than_its_cache(eager: bool) {
    let n = 150_000;
    let cache: u64 = 2 << 20;
    let opts = || Options {
        encryption: Encryption::Cipher(cipher(12).cache_bytes(cache)),
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        zpages_eager: eager,
        ..small()
    };
    let dir = common::scratch_name(if eager {
        "formlarger-eager"
    } else {
        "formlarger"
    });
    let slack: u64 = 8 << 20;
    let settled = |db: &Db, what: &str| {
        let mut held = None;
        common::wait_for_with(
            || {
                let c = db.cipher_counts().unwrap().cache;
                let ok = c.held <= c.budget;
                held = Some(c);
                ok
            },
            || {
                format!(
                    "{what}: the cache back within its budget with nothing reading: {:?}",
                    db.cipher_counts().unwrap().cache
                )
            },
        );
        held.expect("read at the wait's end")
    };
    let (forms, form_bytes) = {
        let mut db = Db::create(&dir, opts()).unwrap();
        fill(&mut db, n);
        db.flush().unwrap();
        db.settle().unwrap();
        let before = settled(&db, "after the fill");
        let started = db.zpage_counts().build_starts;
        db.zpages_settle().unwrap();
        let forms = db.zpage_form_files();
        assert!(
            forms.len() >= 8,
            "the store's partitions have {} form files",
            forms.len()
        );
        assert!(forms.iter().all(|f| !f.3), "a form file out of service");
        let z = db.zpage_counts();
        assert_eq!(z.build_failed, 0, "a build failed");
        let c = settled(&db, "after the builds");
        // Every partition was read whole by its build, the store several
        // times over its cache: read under one hold with no rest, the
        // builds hold the store.
        if eager {
            // Begun at the first landing: held to having been made, and the
            // cache to having turned over since the store's birth.
            assert!(
                z.builds >= forms.len() as u64,
                "{} builds for {} form files",
                z.builds,
                forms.len()
            );
            assert!(c.evicted_units > 0, "the cache gave nothing back: {c:?}");
        } else {
            assert_eq!(
                started, 0,
                "a build before the form's settle, with the builds left to it"
            );
            assert!(
                c.evicted_units > before.evicted_units,
                "the builds gave nothing back: {c:?}"
            );
        }
        assert!(
            c.peak < cache + slack,
            "the cache held {} bytes of a budget of {cache} through the builds: {c:?}",
            c.peak
        );
        holds(&db, n);
        let after = db.zpage_counts();
        assert!(after.reads > z.reads, "no read through a form");
        assert!(after.scans > z.scans, "no scan through a form");
        assert_eq!(after.fallbacks, z.fallbacks, "a read fell back");
        let c = settled(&db, "after the reads");
        assert!(
            c.peak < cache + slack,
            "the cache held {} bytes of a budget of {cache} through the reads: {c:?}",
            c.peak
        );
        // No form file is left in its writer's memory: each has its
        // envelope, and is the cache's to give back.
        assert_eq!(
            db.cipher_counts().unwrap().files,
            0,
            "a file with no envelope"
        );
        let bytes: u64 = names(&dir)
            .iter()
            .filter(|n| n.ends_with(".z"))
            .map(|n| len_of(&dir, n))
            .sum();
        (forms.len(), bytes)
    };
    assert!(
        form_bytes > 2 * cache,
        "the form files are {form_bytes} bytes, not more than their cache of {cache}"
    );
    // Reopened, the form files attached by the open: what it decrypts is
    // by the file, a handful of chunks a segment and an index and the
    // attach's reads a form file, and not by the byte.
    let mut db = Db::open(&dir, opts()).unwrap();
    let opened = db.cipher_counts().unwrap().cache;
    assert_eq!(db.zpage_form_files().len(), forms);
    let others = names(&dir)
        .iter()
        .filter(|n| n.starts_with("x-") && !n.ends_with(".z"))
        .count() as u64;
    assert!(
        opened.fills <= 6 * others + 40 * forms as u64,
        "the open decrypted {} chunks of {others} files and {forms} form files: {opened:?}",
        opened.fills
    );
    db.zpages_settle().unwrap();
    assert_eq!(db.zpage_counts().build_starts, 0, "a form file built again");
    holds(&db, n);
    let c = settled(&db, "after the reopen");
    assert!(
        c.peak < cache + slack,
        "the cache held {} bytes of a budget of {cache} after the reopen: {c:?}",
        c.peak
    );
}

/// A form file's build rests as it goes: a partition several times its
/// cache is built within the cache and a slack, where a build that read
/// under one hold with no rest held the partition. The partition is one
/// ordered run's, twice the bound and more, and it is built by a store
/// reopened: a file being written is in memory whole until it has its
/// envelope, so a store's peak through its own load is a segment's size
/// whatever its builds do, and a reopened store's peak is its builds'.
#[test]
fn a_form_build_holds_its_cache_and_not_its_partition() {
    form_build_rests("formrests", false);
}

/// The same of the stride form, whose walk reads a kept segment's records
/// by the piece and reads its own file back through the store's cache: a
/// partition of one width of values, several times the cache, built
/// within it, the file a stride file and read by its arithmetic after.
#[test]
fn a_stride_build_holds_its_cache_and_not_its_partition() {
    form_build_rests("striderests", true);
}

/// Memory the caller states (`Options::memory_budget`) holds all the store
/// counts as its own together (`Db::own_bytes`), in the clear and under a
/// cipher: the memtables, the block caches of the writer and of the callers'
/// handles, the block tables, the kept blocks and the files' plaintext, over
/// a store past the statement whose every scan would fill the cache. Under
/// the cipher the plaintext gives way behind the others, so they are held at
/// every look to what its least leaves them, and the whole is waited for.
#[test]
fn a_stated_memory_holds_every_owner_together() {
    let _quiet = one_at_a_time();
    const STATED: u64 = 80 << 20;
    const KEYS: u32 = 120_000;
    for cipher in [false, true] {
        let what = if cipher { "cipher" } else { "clear" };
        let dir = common::scratch_name(&format!("owners-{what}"));
        let mut o = under(54);
        if !cipher {
            o.encryption = Encryption::None;
        }
        o.memory_budget = Some(STATED);
        o.seal_bytes = 8 << 20;
        let mut db = Db::create(&dir, o).unwrap();
        let mut x = 0x0B17u64;
        let mut value = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
                    (x >> 40) as u8
                })
                .collect()
        };
        let key = |i: u32| format!("key-{i:08}").into_bytes();
        for i in 0..KEYS {
            db.append(&key(i), &value(1024));
            if i % 1_000 == 0 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let sum = |db: &Db| db.own_bytes().iter().map(|(_, n)| n).sum::<u64>();
        let look = |db: &Db, at: &str| {
            let own: BTreeMap<_, _> = db.own_bytes().into_iter().collect();
            let others = sum(db) - own["plaintext"];
            let least = if cipher { STATED / 8 } else { 0 };
            assert!(
                others + least <= STATED && own["plaintext"] <= STATED,
                "{what}, {at}: {:?} under {STATED}",
                db.own_bytes()
            );
        };
        let standing = db.reader().unwrap();
        for round in 0..5 {
            for i in (round % 3..KEYS).step_by(3) {
                db.append(&key(i), &value(200));
                if i % 999 < 3 {
                    db.commit().unwrap();
                    look(&db, "a commit");
                }
            }
            db.commit().unwrap();
            let n = db.scan(b"", usize::MAX, kv(&mut |_, _| ())).unwrap();
            assert_eq!(n, KEYS as usize);
            look(&db, "the writer's scan");
            for r in [&standing, &db.reader().unwrap()] {
                let got = r.scan(b"", usize::MAX, kv(&mut |_, _| ())).unwrap();
                assert_eq!(got, n);
                look(&db, "a handle's scan");
            }
            common::wait_for("the store within what was stated", || sum(&db) <= STATED);
        }
        drop(standing);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A load that reads nothing has the whole room for its tables: the parts of
/// a memory stated that the block caches and the memos may fill cost it no
/// seal while nothing has filled them. Counted against the same load of a
/// store that has neither.
#[test]
fn a_load_seals_no_smaller_for_the_caches_nothing_fills() {
    let _quiet = one_at_a_time();
    let load = |caches: bool| -> u64 {
        let dir = common::scratch_name(&format!("unread-{caches}"));
        let o = Options {
            memory_budget: Some(64 << 20),
            sync: supdb::SyncPolicy::EveryN(u32::MAX),
            scan_block_cache: caches,
            zpages_memo: caches,
            encryption: Encryption::Cipher(cipher(55)),
            ..base()
        };
        let mut db = Db::create(&dir, o).unwrap();
        let mut x = 0x0B17u64;
        let mut value = [0u8; 100];
        for i in 0..900_000u64 {
            for b in value.chunks_mut(4) {
                x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
                b.copy_from_slice(&((x >> 32) as u32).to_le_bytes());
            }
            let k = i * 2_654_435_761 % 900_000;
            db.put(format!("key-{k:012}").as_bytes(), &value);
            if i % 500 == 499 {
                db.commit().unwrap();
            }
        }
        let own: BTreeMap<_, _> = db.own_bytes().into_iter().collect();
        let blocks = own["writer's blocks"] + own["handles' blocks"] + own["handles' memos"];
        assert_eq!(blocks, 0, "nothing read: {own:?}");
        let sealed = db.seal_waits().seal_sorts;
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        sealed
    };
    let (with, without) = (load(true), load(false));
    println!("seals: {with} with the caches, {without} without");
    assert!(
        without >= 10,
        "{without} seals: the memory binds the tables"
    );
    assert!(with <= without + without / 4, "{with} against {without}");
}

/// A settle that waits for the form files a merge's finish builds holds
/// nothing of the files' plaintext meanwhile: the cache gives back what the
/// builds have read, and they do not stop for it at every rest.
#[test]
fn a_settle_leaves_the_cache_to_the_builds_it_waits_for() {
    let _quiet = one_at_a_time();
    let dir = common::scratch_name("settle-builds");
    // Outputs past what the memory holds two of, so that a build has more to
    // read than the cache holds.
    let inject = std::sync::Arc::new(supdb::ZInject::new());
    inject.set_outputs_room(2);
    let o = Options {
        memory_budget: Some(16 << 20),
        zpages_inject: Some(inject),
        encryption: Encryption::Cipher(cipher(56)),
        ..base()
    };
    let mut db = Db::create(&dir, o).unwrap();
    let mut x = 0x0B17u64;
    let mut value = [0u8; 100];
    const KEYS: u64 = 150_000;
    for i in 0..KEYS {
        for b in value.chunks_mut(4) {
            x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            b.copy_from_slice(&((x >> 32) as u32).to_le_bytes());
        }
        let k = i * 2_654_435_761 % KEYS;
        db.put(format!("key-{k:012}").as_bytes(), &value);
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    let was = db.zpage_counts().finish_starts;
    db.flush().unwrap();
    db.settle().unwrap();
    let (z, c) = (db.zpage_counts(), db.cipher_counts().unwrap().cache);
    assert!(z.finish_starts > was, "a build for the settle to wait for");
    assert!(
        c.evicted_bytes > 4 * c.budget && c.fills > 0,
        "a cache that has to give back: {c:?}"
    );
    // A build rests at every page: some two thousand of them waited here.
    assert!(c.breaths < 200, "stopped for the cache: {c:?}");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The memory a caller states (`Options::memory_budget`) is the plaintext
/// cache's too, where the cipher names no size: the cache holds what the
/// statement leaves, and less as the store's tables fill. The same store
/// with nothing stated reads the platform, and holds every value.
#[test]
fn a_stated_memory_budget_holds_the_plaintext_cache() {
    let _quiet = one_at_a_time();
    const STATED: u64 = 24 << 20;
    let opts = |stated: Option<u64>| Options {
        memory_budget: stated,
        seal_bytes: 64 << 20,
        ..under(53)
    };
    let dir = common::scratch_name("stated");
    let key = |i: u32| format!("k{i:06}").into_bytes();
    let value = |i: u32| -> Vec<u8> {
        let mut x = u64::from(i) + 1;
        (0..8 << 10)
            .map(|_| {
                x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
                (x >> 40) as u8
            })
            .collect()
    };
    let n = ((3 * STATED) >> 13) as u32;
    {
        let mut db = Db::create(&dir, opts(None)).unwrap();
        for i in 0..n {
            db.append(&key(i), &value(i));
            if i % 64 == 63 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.close().unwrap();
    }
    let read_all = |db: &Db| {
        for i in 0..n {
            let mut got = Vec::new();
            db.read_all(&key(i), common::vf(&mut |v| got.push(v.to_vec())))
                .unwrap();
            assert_eq!(got, [value(i)], "key {i}");
        }
        db.cipher_counts().unwrap().cache
    };
    let db = Db::open(&dir, opts(None)).unwrap();
    let c = read_all(&db);
    assert!(
        c.budget > STATED && c.held > STATED,
        "the platform's room is past the statement: {c:?}"
    );
    db.close().unwrap();

    let mut db = Db::open(&dir, opts(Some(STATED))).unwrap();
    let mut c = read_all(&db);
    assert!(c.budget <= STATED * 7 / 8, "what {STATED} leaves: {c:?}");
    // Beside other tests the cache runs past its budget for a moment, and
    // what it held past it comes off the budget for a while (`spared`): so
    // the budget is waited for until it is past `LEFT`, and what the table
    // takes of it is read from there, not from a reading of the climb.
    const LEFT: u64 = 14 << 20;
    common::wait_for("the budget past what the reads held over it", || {
        c = db.cipher_counts().unwrap().cache;
        c.budget > LEFT
    });
    assert!(c.budget <= STATED * 7 / 8, "what {STATED} leaves: {c:?}");
    common::wait_for("the cache within what was stated", || {
        db.cipher_counts().unwrap().cache.held <= STATED
    });
    for i in 0..1000 {
        db.append(&key(n + i), &value(i));
    }
    db.commit().unwrap();
    common::wait_for("the cache gave way to the table", || {
        let now = db.cipher_counts().unwrap().cache;
        now.budget + (7 << 20) <= LEFT && now.held <= now.budget + (4 << 20)
    });
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store whose cipher names no size for its cache follows its room as
/// the room moves under it: it holds what the room allows, gives back with
/// nobody reading when the room falls and reads right through what is
/// left, and holds more when the room rises. A cache whose size is named
/// reads no room at all.
#[test]
fn a_store_whose_cache_follows_its_room_holds_what_the_room_allows() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    let _quiet = one_at_a_time();
    let n = 150_000;
    let room = Arc::new(AtomicU64::new(4 << 20));
    let opts = |room: &Arc<AtomicU64>| {
        let room = room.clone();
        Options {
            encryption: Encryption::Cipher(
                cipher(52).cache_room(move |_| Some(room.load(Ordering::SeqCst))),
            ),
            ..small()
        }
    };
    let dir = common::scratch_name("follows");
    let slack: u64 = 8 << 20;
    // What the cache may hold past its budget and the slack: what was read
    // into it while its evictor could not give back -- off its core, by the
    // kernel's count of the thread's time waiting to run, or waiting out
    // the readers' pins, by the pager's own -- at the rate the store read
    // into it over its life. The bound is soft by design: a reader past the
    // swamp line waits a breath and reads on (`Pager::breathe_swamped`), so
    // a fixed slack read a busy machine's scheduling, and failed beside
    // four busy loops with the evictor off its core for most of a scan.
    let overshoot = |c: &supdb::PagerCounts, born: std::time::Instant| -> (u64, u64, u64) {
        let delay_ns =
            std::fs::read_to_string(format!("/proc/self/task/{}/schedstat", c.evictor_tid))
                .ok()
                .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
                .unwrap_or(0);
        let off_ns = delay_ns.saturating_add(c.waited_us.saturating_mul(1000));
        let wall_ns = (born.elapsed().as_nanos() as u64).max(1);
        let read_in = c.evicted_bytes.saturating_add(c.held);
        let allowed =
            (u128::from(read_in) * u128::from(off_ns.min(wall_ns)) / u128::from(wall_ns)) as u64;
        (allowed, off_ns, wall_ns)
    };

    let until = |db: &Db, what: &str, done: &dyn Fn(&supdb::PagerCounts) -> bool| {
        let mut held = None;
        common::wait_for_with(
            || {
                let c = db.cipher_counts().unwrap().cache;
                let ok = done(&c);
                held = Some(c);
                ok
            },
            || format!("{what}: {:?}", db.cipher_counts().unwrap().cache),
        );
        held.expect("read at the wait's end")
    };
    let mut db = Db::create(&dir, opts(&room)).unwrap();
    let born = std::time::Instant::now();
    fill(&mut db, n);
    db.flush().unwrap();
    db.settle().unwrap();
    let size = stored_bytes(&dir);
    assert!(
        size > 4 * (4 << 20),
        "the store is {size} bytes, not several times its room"
    );
    // Held to the same bound before the reads: a cache that never gives
    // back makes every read below breathe its whole breath, and twenty
    // thousand of them ran for minutes before the bound was read.
    let c = db.cipher_counts().unwrap().cache;
    let (allowed, off_ns, wall_ns) = overshoot(&c, born);
    assert!(
        c.peak < (4 << 20) + slack + allowed,
        "held {} through the load, of a room of four mebibytes, a slack of {slack} and {allowed} \
         read while the evictor was off for {off_ns} ns of {wall_ns}: {c:?}",
        c.peak
    );
    holds(&db, n);
    let c = until(&db, "under the first room", &|c| c.held <= c.budget);
    assert!(c.rooms > 0, "the room was never read: {c:?}");
    assert!(c.budget <= 4 << 20, "a budget past the room: {c:?}");
    let (allowed, off_ns, wall_ns) = overshoot(&c, born);
    assert!(
        c.peak < (4 << 20) + slack + allowed,
        "held {} of a room of four mebibytes, a slack of {slack} and {allowed} read while the \
         evictor was off for {off_ns} ns of {wall_ns}: {c:?}",
        c.peak
    );
    // The room falls to a half: given back with nobody reading, and the
    // store reads as itself through what is left.
    room.store(2 << 20, Ordering::SeqCst);
    let c = until(&db, "under the lower room", &|c| {
        c.budget <= 2 << 20 && c.held <= c.budget
    });
    assert!(c.held <= 2 << 20, "{c:?}");
    holds(&db, n);
    // And rises: the store holds more than the lower room let it.
    room.store(10 << 20, Ordering::SeqCst);
    until(&db, "the budget up with the room", &|c| c.budget > 5 << 20);
    holds(&db, n);
    let c = until(&db, "under the higher room", &|c| c.held <= c.budget);
    assert!(
        c.held > 3 << 20,
        "no more held under a room of ten mebibytes: {c:?}"
    );
    db.close().unwrap();
    // A size the cipher names is the budget, whatever a room says.
    let named = {
        let room = room.clone();
        Options {
            encryption: Encryption::Cipher(
                cipher(52)
                    .cache_bytes(3 << 20)
                    .cache_room(move |_| Some(room.load(Ordering::SeqCst))),
            ),
            ..small()
        }
    };
    let db = Db::open(&dir, named).unwrap();
    holds(&db, n);
    let c = db.cipher_counts().unwrap().cache;
    assert_eq!((c.budget, c.rooms), (3 << 20, 0), "{c:?}");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A walk through a form file under a cipher asks for the pages it will
/// cross as it begins, the scans' prefetch off as shipped
/// (`Options::zpages_scan_prefetch`): each is bytes of an envelope mapped
/// for reads far apart, read from the device by itself where its chunk is
/// decrypted, so a walk that asked for nothing waited once a page. In
/// either body; a walk of a few keys, inside its page, asks for nothing;
/// and the same store in the clear leaves its walks to the option.
#[test]
fn a_walk_through_a_form_file_under_a_cipher_asks_for_the_pages_it_will_cross() {
    for (stride, name) in [(true, "walkasks-stride"), (false, "walkasks-block")] {
        for clear in [false, true] {
            let dir = common::scratch_name(&format!("{name}-{clear}"));
            let n = 20_000u32;
            let opts = Options {
                encryption: if clear {
                    Encryption::None
                } else {
                    Encryption::Cipher(cipher(41))
                },
                zpages: supdb::ZPages::Always,
                zpages_min_bytes: 0,
                ..base()
            };
            assert!(!opts.zpages_scan_prefetch, "the option as shipped");
            let mut db = Db::create(&dir, opts).unwrap();
            for i in 0..n {
                db.append(&k(i), &if stride { w(i) } else { v(i, 0) });
                if i % 500 == 499 {
                    db.commit().unwrap();
                }
            }
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            db.zpages_settle().unwrap();
            let z = db.zpage_counts();
            assert_eq!(
                z.stride_files > 0,
                stride,
                "{name}: the body the values call for: {z:?}"
            );
            // Short walks: inside a page, nothing to ask for.
            let before = db.zpage_counts();
            for i in (0..n).step_by(997) {
                let mut seen = 0;
                db.scan(&k(i), 2, kv(&mut |_, _| seen += 1)).unwrap();
                assert!(seen >= 1);
            }
            let short = db.zpage_counts();
            assert!(
                short.scans > before.scans,
                "{name}: no walk through the form"
            );
            // Long ones: several pages each.
            let mut walks = 0u64;
            for i in (0..n - 1000).step_by(997) {
                let mut seen = 0u32;
                db.scan(
                    &k(i),
                    600,
                    kv(&mut |key, _| {
                        assert_eq!(key, &k(i + seen)[..], "{name}: the walk's order");
                        seen += 1;
                    }),
                )
                .unwrap();
                assert_eq!(seen, 600, "{name}");
                walks += 1;
            }
            let long = db.zpage_counts();
            assert_eq!(long.fallbacks, 0, "{name}: {long:?}");
            if clear {
                assert_eq!(
                    long.prefetches, 0,
                    "{name}: a mapped file's walk is the option's: {long:?}"
                );
            } else {
                assert!(
                    short.prefetches - before.prefetches <= 2,
                    "{name}: walks of two keys asked ahead: {short:?}"
                );
                assert!(
                    long.prefetches - short.prefetches >= walks,
                    "{name}: {walks} walks of several pages asked {} times: {long:?}",
                    long.prefetches - short.prefetches
                );
            }
            drop(db);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

fn form_build_rests(name: &str, stride: bool) {
    let _quiet = one_at_a_time();
    let n = 250_000;
    let cache: u64 = 2 << 20;
    let slack: u64 = 8 << 20;
    let val = |i: u32| if stride { w(i) } else { v(i, 0) };
    let opts = || Options {
        encryption: Encryption::Cipher(cipher(18).cache_bytes(cache)),
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        // Built by the form's own settle, after the reopen, and not as
        // the partition lands.
        zpages_eager: false,
        ..base()
    };
    let dir = common::scratch_name(name);
    let largest = {
        let mut db = Db::create(&dir, opts()).unwrap();
        for i in 0..n {
            db.append(&k(i), &val(i));
            if i % 500 == 499 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        assert_eq!(
            db.zpage_counts().build_starts,
            0,
            "a build before the reopen"
        );
        names(&dir)
            .iter()
            .filter(|n| n.starts_with("x-") && !n.ends_with(".z"))
            .map(|n| len_of(&dir, n))
            .max()
            .unwrap()
    };
    assert!(
        largest > 2 * (cache + slack),
        "the largest segment is {largest} bytes: a build that held it whole would pass the bound"
    );
    let mut db = Db::open(&dir, opts()).unwrap();
    db.zpages_settle().unwrap();
    let z = db.zpage_counts();
    assert!(
        z.build_starts >= 1 && z.build_failed == 0,
        "{} builds, {} failed",
        z.build_starts,
        z.build_failed
    );
    let forms = db.zpage_form_files();
    assert!(
        !forms.is_empty() && forms.iter().all(|f| !f.3),
        "the form files: {forms:?}"
    );
    // The body the values' widths call for: the stride form for one width,
    // every partition of it, and the block form for the widths `v` gives.
    assert_eq!(
        (z.stride_files, z.stride_builds > 0),
        if stride {
            (z.partitions, true)
        } else {
            (0, false)
        },
        "the bodies built: {z:?}"
    );
    // A file being written is in memory whole until it has its envelope,
    // the build's own output among them, which the cache counts and cannot
    // give back: a stride file is its partition's values as they are, the
    // better part of the segment, where the block form's is a fraction, so
    // the stride build's line is drawn past its output. A build that held
    // its segment would hold the segment beside it.
    let out: u64 = if stride {
        names(&dir)
            .iter()
            .filter(|n| n.ends_with(".z"))
            .map(|n| len_of(&dir, n))
            .sum()
    } else {
        0
    };
    assert!(
        largest > out + cache + slack,
        "premise: a segment of {largest} bytes held whole is past the line with an output of {out}"
    );
    let c = db.cipher_counts().unwrap().cache;
    assert!(
        c.peak < out + cache + slack,
        "the cache held {} bytes of a budget of {cache} through the build of a segment of {largest}, its output {out}: {c:?}",
        c.peak
    );
    for i in (0..n).step_by(997) {
        let mut got: Vec<Vec<u8>> = Vec::new();
        db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        assert_eq!(got, [val(i)], "key {i}");
    }
    let after = db.zpage_counts();
    assert!(after.reads > z.reads, "no read through the form");
    // A page's check is made the first time the page is read and kept: a
    // stride file under a cipher keeps it apart from the bit that would
    // keep a read from asking for the page.
    assert!(
        after.verified_pages > z.verified_pages && after.verified_pages <= after.pages,
        "the pages the reads checked, kept: {} of {}, {} before",
        after.verified_pages,
        after.pages,
        z.verified_pages
    );
}

/// The attach of a form file under a cipher decrypts what an attach reads
/// of it -- its trailer, its resident part, the sampled pages -- and not
/// the file: one partition of several megabytes, reopened.
#[test]
fn an_attach_decrypts_what_it_reads_of_a_form_file_and_not_the_file() {
    let n = 60_000;
    let dir = common::scratch_name("attach");
    let opts = || Options {
        encryption: Encryption::Cipher(cipher(13)),
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        seal_bytes: 16 << 20,
        partition_bytes: Some(16 << 20),
        ..base()
    };
    let chunks = {
        let mut db = Db::create(&dir, opts()).unwrap();
        fill(&mut db, n);
        db.flush().unwrap();
        db.settle().unwrap();
        db.zpages_settle().unwrap();
        assert_eq!(db.zpage_form_files().len(), 1, "one partition, one form");
        let form = names(&dir)
            .into_iter()
            .find(|n| n.ends_with(".z"))
            .expect("a form file's envelope");
        len_of(&dir, &form) / 4096
    };
    assert!(chunks > 200, "a form file of {chunks} chunks");
    let db = Db::open(&dir, opts()).unwrap();
    assert_eq!(db.zpage_form_files().len(), 1);
    let fills = db.cipher_counts().unwrap().cache.fills;
    assert!(
        fills > 0 && fills < chunks / 3,
        "the open decrypted {fills} chunks beside a form file of {chunks}"
    );
    holds(&db, n);
    assert!(db.zpage_counts().reads > 0, "no read through the form");
}

/// A form file is built through a cache its partition does not fit: one
/// partition several times the cache and its slack, its form built by an
/// open that finds none, the builder resting as it goes so that the cache
/// gives back the records the pages before were built from. Read under
/// one hold with no rest, the build holds the partition.
#[test]
fn a_form_file_is_built_through_a_cache_its_partition_does_not_fit() {
    let _quiet = one_at_a_time();
    let n = 150_000;
    let cache: u64 = 2 << 20;
    let slack: u64 = 8 << 20;
    let dir = common::scratch_name("formbuild");
    let opts = |zpages| Options {
        encryption: Encryption::Cipher(cipher(14).cache_bytes(cache)),
        zpages,
        zpages_min_bytes: 0,
        seal_bytes: 64 << 20,
        partition_bytes: Some(64 << 20),
        ..base()
    };
    let size = {
        let mut db = Db::create(&dir, opts(supdb::ZPages::Off)).unwrap();
        fill(&mut db, n);
        db.flush().unwrap();
        db.settle().unwrap();
        stored_bytes(&dir)
    };
    assert!(
        size > cache + slack + (2 << 20),
        "the partition is {size} bytes, within the cache of {cache} and its slack"
    );
    let mut db = Db::open(&dir, opts(supdb::ZPages::Always)).unwrap();
    assert!(
        db.zpage_form_files().is_empty(),
        "a form file before a build"
    );
    db.zpages_settle().unwrap();
    assert_eq!(db.zpage_form_files().len(), 1, "one partition, one form");
    assert_eq!(db.zpage_counts().build_failed, 0);
    let c = db.cipher_counts().unwrap().cache;
    assert!(c.evicted_units > 0, "the build gave nothing back: {c:?}");
    assert!(
        c.peak < cache + slack,
        "the cache held {} bytes of a budget of {cache} through the build: {c:?}",
        c.peak
    );
    holds(&db, n);
    assert!(db.zpage_counts().reads > 0, "no read through the form");
    assert_eq!(db.zpage_counts().fallbacks, 0);
    // The build asked for its records ahead of its walk, as a plain
    // store's does: an envelope is mapped for reads far apart, and nothing
    // else reads ahead of a walk of it.
    assert!(
        db.zpage_counts().build_ahead_bytes > 0,
        "the build asked for nothing ahead"
    );
}

/// A build that drops the records behind its walk drops them where a
/// store under a cipher has them: the kernel's cache of the segment's
/// envelope, which the build has just read whole. The same partition built
/// with the drop and without it, by the share of the envelope's pages the
/// page cache holds afterwards.
#[test]
fn a_build_drops_the_ciphertext_behind_its_walk_where_it_is_told_to() {
    // A check below is that the page cache kept a page: a failure with the
    // cache dropped from outside says so (`common::witness_here`).
    common::witness_here("cipher-build-drops");
    let _quiet = one_at_a_time();
    let n = 100_000;
    let cached = |drop_behind: bool| {
        let dir = common::scratch_name(if drop_behind {
            "dropbehind"
        } else {
            "keepbehind"
        });
        let opts = |zpages| Options {
            encryption: Encryption::Cipher(cipher(17)),
            zpages,
            zpages_min_bytes: 0,
            zpages_drop_behind: drop_behind,
            zpages_drop_raw: false,
            seal_bytes: 64 << 20,
            partition_bytes: Some(64 << 20),
            ..base()
        };
        {
            let mut db = Db::create(&dir, opts(supdb::ZPages::Off)).unwrap();
            fill(&mut db, n);
            db.flush().unwrap();
            db.settle().unwrap();
        }
        let mut db = Db::open(&dir, opts(supdb::ZPages::Always)).unwrap();
        let segment = names(&dir)
            .into_iter()
            .filter(|name| name.starts_with("x-") && !name.contains('.'))
            .max_by_key(|name| len_of(&dir, name))
            .expect("a segment's envelope");
        let len = len_of(&dir, &segment) as usize;
        db.zpages_settle().unwrap();
        assert_eq!(db.zpage_form_files().len(), 1);
        let pages = common::cached_pages(dir.join(&segment), 0, len);
        pages as f64 / len.div_ceil(4096) as f64
    };
    let (kept, dropped) = (cached(false), cached(true));
    assert!(kept > 0.8, "a build that drops nothing left {kept} cached");
    assert!(
        dropped < 0.4,
        "a build that drops behind its walk left {dropped} cached"
    );
}

/// A form file goes with its segment whether or not this open of the store
/// knew of it: built and sealed by one open, left alone by the next, which
/// runs without the compact form and rewrites every partition, it is not
/// left in the directory beside nothing.
#[test]
fn a_form_file_goes_with_its_segment_whether_or_not_this_open_knew_it() {
    let n = 12_000;
    let dir = common::scratch_name("formgone");
    let opts = |zpages| Options {
        zpages,
        zpages_min_bytes: 0,
        ..under(15)
    };
    let beside = |dir: &Path| {
        let all = names(dir);
        let forms: Vec<String> = all.iter().filter(|n| n.ends_with(".z")).cloned().collect();
        for z in &forms {
            let seg = z.strip_suffix(".z").unwrap();
            assert!(all.iter().any(|n| n == seg), "{z} beside no segment");
        }
        forms
    };
    // Each listing is read with the store open, where a store kept in one
    // file has its envelopes' names to give.
    let before = {
        let mut db = Db::create(&dir, opts(supdb::ZPages::Always)).unwrap();
        fill(&mut db, n);
        db.flush().unwrap();
        db.settle().unwrap();
        db.zpages_settle().unwrap();
        beside(&dir)
    };
    assert!(before.len() > 2, "form files to lose: {before:?}");
    let after = {
        let mut db = Db::open(&dir, opts(supdb::ZPages::Off)).unwrap();
        // Unknown to this open, and still there: a store that ran with the
        // option may run with it again.
        assert_eq!(beside(&dir), before);
        for i in 0..n {
            db.put(&k(i), &v(i, 5));
            if i % 500 == 499 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let mut seen = 0u32;
        db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
            .unwrap();
        assert_eq!(seen, n);
        let after = beside(&dir);
        assert!(
            before.iter().filter(|z| after.contains(z)).count() < before.len(),
            "no partition was rewritten: {after:?}"
        );
        after
    };
    // And closed and opened again, nothing of them came back.
    let db = Db::open(&dir, opts(supdb::ZPages::Off)).unwrap();
    assert_eq!(beside(&dir), after);
    drop(db);
}

/// A byte changed in a form file is never read as data: the store reads
/// as itself, where the byte was in what an attach refuses the file for
/// and the partition is read raw, or refuses to be read, where the byte
/// was in a page a read wanted.
#[test]
fn a_changed_byte_in_a_form_file_takes_the_form_out_of_service_and_not_the_store() {
    form_file_damage("tamperz", false);
}

/// The same of a stride file, whose pages are asked for a page at a time
/// where a read's check of the page is made: a chunk that fails its tag
/// is a page the file does not lend, the page and the file leave service
/// there, and the read is the raw form's.
#[test]
fn a_changed_byte_in_a_stride_file_takes_the_form_out_of_service_and_not_the_store() {
    form_file_damage("tamperstride", true);
}

fn form_file_damage(name: &str, stride: bool) {
    let dir = common::scratch_name(name);
    let opts = || Options {
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        ..tiny(16)
    };
    // The form files with where their bytes lie, read while the store is
    // open: a file each in a store of files, a range of the data file in
    // a store kept in one.
    let built = |db: &mut Db| {
        if stride {
            // Numbered keys once each, in order, a value of one width:
            // every partition a run the stride form holds.
            for i in 0..700u32 {
                db.append(&k(i), &w(i));
                if i % 30 == 29 {
                    db.commit().unwrap();
                }
            }
            db.commit().unwrap();
        } else {
            for c in 0..40u32 {
                for j in 0..30 {
                    let i = (c * 37 + j * 101) % 700;
                    db.put(&k(i), &v(i, c));
                }
                db.commit().unwrap();
            }
        }
        db.flush().unwrap();
        db.settle().unwrap();
        db.zpages_settle().unwrap();
        assert!(!db.zpage_form_files().is_empty(), "no form file to change");
        let z = db.zpage_counts();
        assert_eq!(
            z.stride_files > 0,
            stride,
            "premise: the body under test is the one built: {z:?}"
        );
    };
    let (want, forms) = {
        let mut db = Db::create(&dir, opts()).unwrap();
        built(&mut db);
        (digest_of(&db), places(&dir, |n| n.ends_with(".z")))
    };
    let pristine = snapshot(&dir);
    let bytes_of = |file: &str| -> &Vec<u8> {
        &pristine
            .iter()
            .find(|(n, _)| n == file)
            .unwrap_or_else(|| panic!("{file} is no file of the directory"))
            .1
    };
    // A form file is the store's to make again: a byte changed anywhere in
    // its envelope is the form's failure alone. The store opens, every read
    // answers the store it was -- through the raw form where the file left
    // service -- and nothing poisons the store, as for a plain store's.
    let (mut out_of_service, mut whole) = (0, 0);
    assert!(!forms.is_empty(), "no form file's envelope to change");
    for (name, file, base, len) in &forms {
        let (base, len) = (*base as usize, *len as usize);
        let stride = (len / 24).max(1);
        for at in (0..len).step_by(stride) {
            restore(&dir, &pristine);
            let mut bad = bytes_of(file).clone();
            bad[base + at] ^= 1;
            std::fs::write(dir.join(file), &bad).unwrap();
            let db = Db::open(&dir, opts()).unwrap_or_else(|e| {
                panic!("{name}, byte {at}: a form file's damage refused the store: {e}")
            });
            let d = read_digest(&db).unwrap_or_else(|e| {
                panic!("{name}, byte {at}: a form file's damage poisoned the store: {e}")
            });
            assert_eq!(d, want, "{name}, byte {at}: read as another store");
            // Out of service at its attach, which reads the file's chunks
            // and rejects it, or at a page a read found failing.
            let c = db.zpage_counts();
            if c.rejected_damage > 0 || c.damaged > 0 {
                out_of_service += 1;
            } else {
                whole += 1;
            }
        }
    }
    assert!(
        out_of_service > 0,
        "no flip took a form file out of service: whole {whole}"
    );
    restore(&dir, &pristine);
    let small = || Options {
        encryption: Encryption::Cipher(cipher(16).cache_bytes(16 << 10)),
        ..opts()
    };
    form_damaged_in_service(&Db::open(&dir, small()).unwrap(), &dir, stride, want);
    restore(&dir, &pristine);
    assert_eq!(digest_of(&Db::open(&dir, opts()).unwrap()), want);
    // And in the life that built it, where the cache's view of the file is
    // the one its build read it back through, under the build's own name.
    let dir = common::scratch_name(&format!("{name}-built"));
    let mut db = Db::create(&dir, small()).unwrap();
    built(&mut db);
    form_damaged_in_service(&db, &dir, stride, want);
}

/// The form files of the open store `db` at `dir`, whose digest is `want`,
/// changed in place while it reads them.
fn form_damaged_in_service(db: &Db, dir: &Path, stride: bool, want: u64) {
    // The file attached whole, then changed in place under a cache too
    // small to keep its plaintext, so a chunk given back is decrypted again
    // from the changed envelope and fails there. The read that meets it
    // takes the file out of service (`ZFile::page_bytes`) and answers
    // through the raw form.
    let keys: Vec<u32> = (0..700).collect();
    for &i in &keys {
        let mut got = Vec::new();
        db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
    }
    let z = db.zpage_counts();
    assert!(
        z.reads > 0 && (z.stride_reads > 0) == stride,
        "premise: reads through the form, the body under test's: {z:?}"
    );
    // Every form file changed, a byte a chunk: which of them the store
    // serves is the controller's, and a file it does not is read by nobody.
    for (_, file, base, len) in &places(dir, |n| n.ends_with(".z")) {
        use std::os::unix::fs::FileExt;
        let (base, len) = (*base as usize, *len as usize);
        let mut bad = std::fs::read(dir.join(file)).unwrap()[base..base + len].to_vec();
        for at in (4096..bad.len()).step_by(4096) {
            bad[at] ^= 1;
        }
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join(file))
            .unwrap();
        f.write_all_at(&bad, base as u64).unwrap();
        f.sync_all().unwrap();
    }
    // Rounds of reads until one meets a chunk the evictor gave back, which
    // is its thread's to do in its own time: every round answers whole.
    let mut round = 0;
    common::wait_for_with(
        || {
            if db.zpage_counts().damaged > 0 {
                return true;
            }
            for &i in &keys {
                let mut got = Vec::new();
                db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
                    .unwrap_or_else(|e| panic!("round {round}, key {i}: the store refused: {e}"));
            }
            round += 1;
            false
        },
        || {
            format!(
                "a chunk that failed in service took its form file out: {:?}",
                db.zpage_counts()
            )
        },
    );
    assert_eq!(
        read_digest(db).unwrap(),
        want,
        "read as itself through the damage"
    );
    assert!(
        db.zpage_counts().damaged > 0,
        "a chunk that failed in service took its form file out: {:?}",
        db.zpage_counts()
    );
}

/// The caller's key rotated under a store with data in it
/// (`supdb::cipher_rewrap`): the store opens under the new key and holds
/// what it held, the old key opens nothing, and no file but the marker
/// changed.
#[test]
fn a_store_handed_to_another_key_opens_under_that_one() {
    let n = 4_000;
    let dir = common::scratch_name("rewrap");
    {
        let mut db = Db::create(&dir, under(8)).unwrap();
        fill(&mut db, n);
    }
    let before = snapshot(&dir);
    supdb::cipher_rewrap(&dir, &cipher(8), &cipher(9)).unwrap();
    let after = snapshot(&dir);
    for ((name, was), (_, is)) in before.iter().zip(&after) {
        assert_eq!(was == is, name != "supdb.cipher", "{name}");
    }
    assert_eq!(supdb::cipher_key_id(&dir).unwrap(), Some(9));
    assert!(Db::open(&dir, under(8)).is_err());
    assert_eq!(snapshot(&dir), after, "a refused open changes nothing");
    holds(&Db::open(&dir, under(9)).unwrap(), n);
}

/// The directory's lock, which the marker's writers take turns by and
/// anyone who can read the directory can take, held by someone else for
/// good: an open that has no marker to write is not held up by it and
/// leaves the temporary name a writer may be at, a rewrap and an open that
/// has one to write answer an error that names the directory, and the
/// marker is as it was.
#[test]
fn the_directorys_lock_held_elsewhere_holds_up_no_open_for_good() {
    let dir = common::scratch("dir-locked");
    {
        let mut db = Db::create(&dir, under(8)).unwrap();
        fill(&mut db, 100);
    }
    let marker = std::fs::read(dir.join("supdb.cipher")).unwrap();
    let tmp = dir.join("supdb.cipher.tmp");
    std::fs::write(&tmp, b"another's").unwrap();
    let theirs = std::fs::File::open(&dir).unwrap();
    theirs.lock().unwrap();
    // On threads of their own, so that a wait with no end is this test's
    // failure and not its hang.
    let within = |what: &str, f: Box<dyn FnOnce() -> supdb::Result<()> + Send>| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(f().map_err(|e| e.to_string())));
        rx.recv_timeout(std::time::Duration::from_secs(30))
            .unwrap_or_else(|_| panic!("{what}: waits for good"))
    };
    let d = dir.clone();
    within(
        "the open",
        Box::new(move || {
            holds(&Db::open(&d, under(8))?, 100);
            Ok(())
        }),
    )
    .unwrap();
    assert!(tmp.exists(), "a name a writer may be at");
    let d = dir.clone();
    let e = within(
        "the rewrap",
        Box::new(move || supdb::cipher_rewrap(&d, &cipher(8), &cipher(9))),
    )
    .expect_err("the lock is another's");
    assert!(
        e.contains("is locked") && e.contains(dir.to_str().unwrap()),
        "{e}"
    );
    assert_eq!(std::fs::read(dir.join("supdb.cipher")).unwrap(), marker);

    marker_as_v2(&dir, &Gcm::new(&[8; 32]));
    let marker = std::fs::read(dir.join("supdb.cipher")).unwrap();
    let d = dir.clone();
    let e = within(
        "the open that writes a marker",
        Box::new(move || Db::open(&d, under(8)).map(drop)),
    )
    .expect_err("the lock is another's");
    assert!(e.contains("is locked"), "{e}");
    assert_eq!(std::fs::read(dir.join("supdb.cipher")).unwrap(), marker);

    drop(theirs);
    holds(&Db::open(&dir, under(8)).unwrap(), 100);
    assert!(!tmp.exists(), "swept once nobody holds the lock");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A caller's key that a test parks a call inside: the test cipher, with a
/// call the test gives made once from inside its next wrap or its next
/// unwrap, on the thread the store asked it on -- between the store's read
/// of its marker and what the store does with the answer.
#[derive(Clone)]
struct Parked {
    inner: std::sync::Arc<Gcm>,
    n: u8,
    at_wrap: Seam,
    at_unwrap: Seam,
}

type Seam = std::sync::Arc<std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>>;

impl Parked {
    fn new(n: u8) -> Parked {
        Parked {
            inner: std::sync::Arc::new(Gcm::new(&[n; 32])),
            n,
            at_wrap: Default::default(),
            at_unwrap: Default::default(),
        }
    }

    fn cipher(&self) -> StoreCipher {
        StoreCipher::new(self.clone(), Gcm::new).key_id(u64::from(self.n))
    }

    fn take(seam: &Seam) {
        let call = seam.lock().unwrap().take();
        if let Some(call) = call {
            call();
        }
    }
}

impl supdb::crypt::KeyWrap for Parked {
    fn wrap(&self, key: &[u8], context: &[u8]) -> std::io::Result<Vec<u8>> {
        Parked::take(&self.at_wrap);
        supdb::crypt::KeyWrap::wrap(&*self.inner, key, context)
    }

    fn unwrap(&self, wrapped: &[u8], context: &[u8], out: &mut [u8]) -> std::io::Result<bool> {
        Parked::take(&self.at_unwrap);
        supdb::crypt::KeyWrap::unwrap(&*self.inner, wrapped, context, out)
    }
}

/// The first log file of this layout a store's marker names
/// (`supdb.cipher`), and the marker's version.
fn marker_bound(dir: &Path) -> (u32, u64) {
    let m = std::fs::read(dir.join("supdb.cipher")).unwrap();
    (
        u32::from_le_bytes(m[8..12].try_into().unwrap()),
        u64::from_le_bytes(m[40..48].try_into().unwrap()),
    )
}

/// A rewrap that answered stands. An open of a store whose marker is of
/// v0.1.0's layout wraps the marker it owes when it reads the old one and
/// writes it once the open has decided (`Vault::finish_open`); a store
/// handed to another key between the two (`supdb::cipher_rewrap`, which
/// runs beside an open store) has that key's marker, and the open's,
/// written over it, undid a rewrap that had returned: the directory
/// opened under the old key and not the new, and a caller that retired
/// the old key on that answer held nothing that opened the store. The
/// rewrap is made from inside the open's wrap of the marker it owes: after
/// its read of the old marker and before its write.
#[test]
fn a_rewrap_beside_an_open_that_owes_its_marker_is_not_written_over() {
    let n = 2_000;
    let dir = common::scratch_name("rewrap-beside-open");
    {
        let mut db = Db::create(&dir, under(8)).unwrap();
        fill(&mut db, n);
    }
    marker_as_v2(&dir, &Gcm::new(&[8; 32]));
    assert_eq!(marker_bound(&dir).0, 2, "the premise: v0.1.0's marker");
    let svc = Parked::new(8);
    let landed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (d, l) = (dir.clone(), landed.clone());
    *svc.at_wrap.lock().unwrap() = Some(Box::new(move || {
        supdb::cipher_rewrap(&d, &cipher(8), &cipher(9)).expect("the rewrap beside the open");
        l.store(true, std::sync::atomic::Ordering::SeqCst);
    }));
    let db = Db::open(
        &dir,
        Options {
            encryption: Encryption::Cipher(svc.cipher()),
            ..small()
        },
    )
    .expect("the open the rewrap ran beside");
    assert!(
        landed.load(std::sync::atomic::Ordering::SeqCst),
        "the premise: the rewrap returned inside the open, after its read of the marker"
    );
    // The open goes on as it was: it holds the store's key already.
    holds(&db, n);
    drop(db);
    assert_eq!(
        supdb::cipher_key_id(&dir).unwrap(),
        Some(9),
        "the marker is the rewrap's"
    );
    assert!(
        Db::open(&dir, under(8)).is_err(),
        "the old key opens the store a rewrap handed on"
    );
    holds(
        &Db::open(&dir, under(9)).expect("the key the rewrap handed the store to"),
        n,
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// And the other way about: an open that writes its marker anew between a
/// rewrap's read of the old one and its write. The open's marker names the
/// first log file of this layout, past every log file the directory held,
/// and the store begins files there: one of v0.1.0's form at or past it is
/// refused as another history's (`Vault::log_bound`). A rewrap that wrote
/// the marker it had made from the old one named a file past the ones the
/// open has begun since, and gave that refusal up for them. The rewrap
/// decides on the marker as it stands when it writes: it reads again, and
/// keeps the file the open named. The open, a rotation of the log, a
/// commit and a kill are made from inside the rewrap's unwrap of the old
/// marker.
#[test]
fn a_rewrap_writes_over_the_marker_it_read_and_no_other() {
    let n = 2_000;
    let dir = common::scratch_name("rewrap-over-anew");
    {
        let mut db = Db::create(&dir, under(8)).unwrap();
        fill(&mut db, n);
    }
    marker_as_v2(&dir, &Gcm::new(&[8; 32]));
    let svc = Parked::new(8);
    let named = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
    let (d, b) = (dir.clone(), named.clone());
    *svc.at_unwrap.lock().unwrap() = Some(Box::new(move || {
        let opts = Options {
            seal_rotates_wal: true,
            // A put above every key is the log's, for the seal to rotate it.
            direct_puts: false,
            ..under(8)
        };
        let mut db = Db::open(&d, opts).expect("the open beside the rewrap");
        let rotations = db.seal_waits().wal_rotations;
        db.put(b"sealed", b"before it");
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
        assert!(
            db.seal_waits().wal_rotations > rotations,
            "the premise: the open rotated its log"
        );
        db.put(b"beside", b"the rewrap");
        db.commit().unwrap();
        db.sync().unwrap();
        // A kill: the log file the commit is in stands.
        db.crash();
        let (version, bound) = marker_bound(&d);
        assert_eq!(version, 3, "the premise: the open wrote its marker anew");
        assert!(
            dir_names(&d)
                .iter()
                .filter_map(|n| n.strip_prefix("wal-")?.parse::<u64>().ok())
                .any(|id| id >= bound),
            "the premise: the open began a log file at or past wal-{bound:08}: {:?}",
            dir_names(&d)
        );
        b.store(bound, std::sync::atomic::Ordering::SeqCst);
    }));
    supdb::cipher_rewrap(&dir, &svc.cipher(), &cipher(9)).expect("the rewrap");
    let named = named.load(std::sync::atomic::Ordering::SeqCst);
    assert_ne!(
        named,
        u64::MAX,
        "the premise: the open ran inside the rewrap"
    );
    assert_eq!(supdb::cipher_key_id(&dir).unwrap(), Some(9));
    assert_eq!(
        marker_bound(&dir),
        (3, named),
        "the rewrap's marker names the log file the open's did"
    );
    assert!(Db::open(&dir, under(8)).is_err());
    let db = Db::open(&dir, under(9)).expect("the key the rewrap handed the store to");
    for (key, want) in [
        (&b"sealed"[..], &b"before it"[..]),
        (b"beside", b"the rewrap"),
    ] {
        let mut out: Vec<Vec<u8>> = Vec::new();
        db.read_all(key, vf(&mut |v| out.push(v.to_vec()))).unwrap();
        assert_eq!(out, vec![want.to_vec()], "a commit made beside the rewrap");
    }
    let mut seen = 0u32;
    db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
        .unwrap();
    assert_eq!(seen, n + 2, "what the store held, and the two commits");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A merge under a cipher that reads its inputs beside the store's cache
/// (`StoreCipher::merges_beside_cache`, `pager::Stream`) decrypts them into a
/// buffer of its own and fills nothing of them into the cache, where the
/// same merge through the cache fills every chunk of them; and the store
/// reads as itself after either. Nor does one of a store whose cache is given
/// what others leave of a stated memory, which nothing tells to, where the
/// inputs do not fit it. The settle that folds the fifth round's
/// piece is the merge; what else it reads (the seal's landing, the
/// indexes) is the same in both.
#[test]
fn a_merge_reading_its_inputs_beside_the_cache_fills_nothing_of_them() {
    let _quiet = one_at_a_time();
    let build = |name: &str, stream: bool, stated: bool| -> (u64, u64) {
        let d = common::scratch_name(name);
        let c = cipher(12).merges_beside_cache(stream);
        let mut db = Db::create(
            &d,
            Options {
                encryption: Encryption::Cipher(if stated { c } else { c.cache_bytes(1 << 20) }),
                memory_budget: stated.then_some(16 << 20),
                seal_bytes: 4 << 20,
                partition_bytes: None,
                l0_trigger: 1,
                ..base()
            },
        )
        .unwrap();
        let value = |round: u32, k: u32| format!("value-{round}-{k}-{}", "z".repeat(60));
        for round in 0u32..4 {
            for k in 0u32..24_000 {
                db.append(
                    format!("key-{:06}", k * 4 + round).as_bytes(),
                    value(round, k).as_bytes(),
                );
            }
            db.commit().unwrap();
            db.flush().unwrap();
        }
        db.settle().unwrap();
        let before = db.cipher_counts().unwrap().cache;
        for k in 0u32..96_000 {
            db.append(format!("key-{k:06}").as_bytes(), value(9, k).as_bytes());
        }
        db.commit().unwrap();
        db.settle().unwrap();
        let after = db.cipher_counts().unwrap().cache;
        let (_, pieces) = db.levels();
        assert_eq!(
            pieces, 0,
            "{name}: the fifth round's piece was not folded in"
        );
        for k in 0u32..96_000 {
            let mut got = Vec::new();
            db.read_all(
                format!("key-{k:06}").as_bytes(),
                vf(&mut |x| got.push(x.to_vec())),
            )
            .unwrap();
            let (round, i) = (k % 4, k / 4);
            assert_eq!(
                got,
                vec![value(round, i).into_bytes(), value(9, k).into_bytes()],
                "{name}: key {k}"
            );
        }
        assert!(db.cipher_counts().is_some());
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        (after.fills - before.fills, after.streamed - before.streamed)
    };
    let (fills_on, streamed_on) = build("mergestream-on", true, false);
    let (fills_off, streamed_off) = build("mergestream-off", false, false);
    let (_, streamed_stated) = build("mergestream-stated", false, true);
    eprintln!("on: fills {fills_on} streamed {streamed_on}; off: fills {fills_off} streamed {streamed_off}");
    assert_eq!(streamed_off, 0, "nothing streamed with the option off");
    assert!(streamed_on > 0, "nothing streamed with the option on");
    assert!(
        streamed_stated > 0,
        "nothing streamed past what fits a stated memory"
    );
    assert!(
        fills_on < fills_off,
        "the merge beside the cache filled {fills_on} chunks, through it {fills_off}"
    );
}

/// A merge under a cipher asks ahead for what stands behind its cold
/// inputs (`Options::merge_read_ahead_cipher`, on as shipped), as one over
/// a plain store's files does where it is asked to: the record region's
/// place is read from the section's header however the reader holds the
/// section, where it was a span of the mapping's lent bytes, which a file
/// read through the store's cache has none of, so every window was empty
/// and nothing was asked. The inputs are made cold by a cache a twentieth
/// of them, which gives their chunks back, and by the drop of their
/// ciphertext from the kernel's cache. Zero asks nothing.
#[test]
fn a_merge_under_a_cipher_asks_ahead_for_its_cold_inputs() {
    let _quiet = one_at_a_time();
    let build = |name: &str, window: Option<usize>| -> (u64, u64, u64) {
        let d = common::scratch_name(name);
        let mut db = Db::create(
            &d,
            Options {
                encryption: Encryption::Cipher(cipher(11).cache_bytes(1 << 20)),
                seal_bytes: 4 << 20,
                partition_bytes: None,
                l0_trigger: 1,
                merge_read_ahead_cipher: window
                    .unwrap_or(Options::default().merge_read_ahead_cipher),
                ..base()
            },
        )
        .unwrap();
        let value = |round: u32, k: u32| format!("value-{round}-{k}-{}", "z".repeat(60));
        for round in 0u32..4 {
            for k in 0u32..24_000 {
                db.append(
                    format!("key-{:06}", k * 4 + round).as_bytes(),
                    value(round, k).as_bytes(),
                );
            }
            db.commit().unwrap();
            db.flush().unwrap();
        }
        db.settle().unwrap();
        let before = db.merge_ahead();
        let dropped = db.drop_record_pages();
        for k in 0u32..96_000 {
            db.append(format!("key-{k:06}").as_bytes(), value(9, k).as_bytes());
        }
        db.commit().unwrap();
        db.settle().unwrap();
        let (_, pieces) = db.levels();
        assert_eq!(pieces, 0, "the fifth round's piece was not folded in");
        let after = db.merge_ahead();
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        (dropped, after.0 - before.0, after.1 - before.1)
    };
    for (name, window) in [
        ("mergeahead-cold", Some(1 << 20)),
        ("mergeahead-default", None),
    ] {
        let (dropped, asks, bytes) = build(name, window);
        assert!(
            dropped > 6 << 20,
            "{name}: dropped {dropped} bytes of records"
        );
        assert!(
            asks > 0 && bytes > 0,
            "{name}: cold inputs: {asks} asks of {bytes} bytes"
        );
    }
    let (_, asks, bytes) = build("mergeahead-off", Some(0));
    assert_eq!((asks, bytes), (0, 0), "the option off asked");
}

/// The envelopes of a store's segments advised as a plain store's mappings
/// are, by the kernel's own word (`rr` in `VmFlags`): random after a point
/// read, and read around a fault once a scan long enough to read ahead for
/// (`Options::scan_readahead_bytes`) has walked them, a segment that landed
/// after an earlier such scan among them. A long scan under a cipher is
/// walked a thousand keys at a time (`Reader::scan_rested`), and each walk
/// is advised by the whole scan's span.
#[cfg(target_os = "linux")]
#[test]
fn a_segment_landed_after_a_scan_has_its_envelope_advised_as_a_plain_ones() {
    let dir = common::scratch_name("advice-landed");
    // No limit is read of the platform, under which a stretch of commits
    // would leave its segments the kernel's advice (`Maint::quiet_look`).
    let mut db = Db::create(
        &dir,
        Options {
            zpages_inject: Some(std::sync::Arc::new(supdb::ZInject::new())),
            ..under(14)
        },
    )
    .unwrap();
    fill(&mut db, 20_000);
    // The segments' envelopes mapped now, each with the kernel's advice:
    // `x-` and a token, the ordered indexes' and the form files' carrying
    // a suffix beside it.
    let envelopes = || -> Vec<(String, bool)> {
        if common::one_file_switch() {
            // In a store kept in one file an envelope is a range of the
            // data file, and its mapping one of that range: each mapping
            // of the data file is the segment's whose place it begins in.
            let places: Vec<(u64, u64, String)> = names(&dir)
                .into_iter()
                .filter(|n| n.starts_with("x-") && n.len() == 34)
                .map(|n| {
                    let (_, at, len) = common::store_place(dir.join(&n));
                    (at, len, n)
                })
                .collect();
            return common::mappings_at(&dir.join("store.one").to_string_lossy())
                .into_iter()
                .filter_map(|(_, off, rr)| {
                    places
                        .iter()
                        .find(|(at, len, _)| (*at..*at + *len).contains(&off))
                        .map(|(_, _, n)| (n.clone(), rr))
                })
                .collect();
        }
        common::mappings_advised_random(&dir.to_string_lossy())
            .into_iter()
            .filter(|(p, _)| {
                let n = p.rsplit('/').next().unwrap_or("");
                n.starts_with("x-") && n.len() == 34
            })
            .collect()
    };
    db.read_all(&k(1), vf(&mut |_| {})).unwrap();
    let read = envelopes();
    assert!(
        !read.is_empty() && read.iter().all(|(_, rr)| *rr),
        "after a point read, every envelope random: {read:?}"
    );
    // A scan whose span is past the line at which the store reads ahead
    // (`Options::scan_readahead_bytes`): a short one leaves the advice
    // random, as a point read does.
    db.scan(b"", usize::MAX, kv(&mut |_k, _v| {})).unwrap();
    let scanned = envelopes();
    assert!(
        scanned.iter().all(|(_, rr)| !*rr),
        "after a scan, every envelope read around a fault: {scanned:?}"
    );
    let before: std::collections::BTreeSet<String> =
        scanned.iter().map(|(p, _)| p.clone()).collect();
    // Keys written again, which a seal takes, and its segment lands
    // readable as a memory file before its envelope is written: keys above
    // every key would go to an ordered run, whose envelope is written as
    // the run closes, before it lands.
    for i in (0..20_000).step_by(2) {
        db.put(&k(i), &v(i, 2));
        if i % 1000 == 998 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let landed = envelopes();
    assert!(
        landed.iter().any(|(p, _)| !before.contains(p)),
        "no segment's envelope came after the scan: {landed:?}"
    );
    let came = landed.iter().filter(|(p, _)| !before.contains(p));
    assert!(
        came.clone().all(|(_, rr)| *rr),
        "landed, and walked by no scan yet: {landed:?}"
    );
    db.scan(b"", usize::MAX, kv(&mut |_k, _v| {})).unwrap();
    let walked = envelopes();
    assert!(
        walked.iter().all(|(_, rr)| !*rr),
        "a segment landed after the scan is read as the others are: {walked:?}"
    );
    db.read_all(&k(2), vf(&mut |_| {})).unwrap();
    let again = envelopes();
    assert!(
        again.iter().all(|(_, rr)| *rr),
        "after a point read again, every envelope random: {again:?}"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An open refused beside a live store writes nothing in its directory:
/// the marker's temp name, which a creation's crash or a rewrap leaves, is
/// removed by an open that holds the store, at its sweep, and not by one
/// refused as a second open -- under a cipher the store's registry of its
/// open vaults refuses that one before it reaches the lock, by its words.
#[test]
fn a_refused_second_open_leaves_the_markers_temp_name_and_the_open_after_clears_it() {
    let d = common::scratch_name("second-open-marker-tmp");
    let mut db = Db::create(&d, under(3)).unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    let tmp = d.join("supdb.cipher.tmp");
    std::fs::write(&tmp, b"a rewrap's half-written marker").unwrap();
    let e = Db::open(&d, under(3)).err().expect("a second open refused");
    assert_eq!(e.kind(), supdb::ErrorKind::Locked, "{e}");
    assert!(
        e.to_string().contains("open in this process already"),
        "{e}"
    );
    assert!(
        tmp.exists(),
        "a refused open removed the marker's temp name"
    );
    db.close().unwrap();
    assert!(tmp.exists(), "the close removed the marker's temp name");
    let db = Db::open(&d, under(3)).unwrap();
    assert!(
        !tmp.exists(),
        "the open that holds the store left the temp name"
    );
    assert_eq!(db.count(b"k").unwrap(), 1);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A segment and the two files kept beside it are under one key, and each
/// envelope is bound to its kind and its token: put under another's name,
/// a file fails its first tag, where it would otherwise have been handed to
/// a reader of the other kind to make what it could of. The ordered index,
/// or another segment, in a segment's place: refused. A segment in its
/// index's: the index, a file derived from its segment, fails at its open
/// and is made again from the segment, and the store reads as itself.
#[test]
fn a_file_in_another_kinds_place_fails_its_check() {
    let _one = one_at_a_time();
    let dir = common::scratch_name("kinds");
    let opts = || common::files(under(5));
    {
        let mut db = Db::create(&dir, opts()).unwrap();
        fill(&mut db, 6000);
    }
    let pristine = snapshot(&dir);
    let fence: String = KEY_MARK.bytes().map(|b| format!("{b:02x}")).collect();
    let ord = names(&dir)
        .into_iter()
        .find(|n| n.starts_with("x-") && n.ends_with(".o"))
        .expect("an ordered index beside a segment");
    let seg = ord.trim_end_matches(".o").to_string();
    let other = names(&dir)
        .into_iter()
        .find(|n| n.starts_with("x-") && !n.contains('.') && *n != seg)
        .expect("another segment");
    restore(&dir, &pristine);
    std::fs::copy(dir.join(&seg), dir.join(&ord)).unwrap();
    holds(&Db::open(&dir, opts()).unwrap(), 6000);
    for (from, to) in [(&ord, &seg), (&other, &seg)] {
        restore(&dir, &pristine);
        std::fs::copy(dir.join(from), dir.join(to)).unwrap();
        let e = match Db::open(&dir, opts()) {
            Err(e) => e.to_string(),
            Ok(db) => {
                let r = read_digest(&db).map(|_| ());
                let c = db.cipher_counts().unwrap();
                match r {
                    Err(e) => format!("{e} ({c:?})"),
                    Ok(()) => format!("read whole ({c:?})"),
                }
            }
        };
        assert!(
            e.contains("failed its check"),
            "{from} under {to}'s name: {e}"
        );
        // And the message names the file as the directory does, not by the
        // engine's name for it, which carries its fences.
        assert!(!e.contains(&fence), "a fence in the refusal: {e}");
    }
    restore(&dir, &pristine);
    holds(&Db::open(&dir, opts()).unwrap(), 6000);
}

/// The way back from a damaged ordered index that `docs/encryption.md` gives:
/// a scan that meets the damage is refused and names the index's file, and
/// with the store closed and that file moved aside the next open makes the
/// index again and answers everything. And its warning: the segment, the same
/// name without `.o`, moved aside instead, the open is refused and the
/// directory is left as found, so putting it back is all it takes.
#[test]
fn a_damaged_index_moved_aside_is_made_again_and_a_segment_never() {
    const N: u32 = 30_000;
    let _one = one_at_a_time();
    let dir = common::scratch_name("index-aside");
    let aside = common::scratch_name("index-aside-kept");
    std::fs::create_dir_all(&aside).unwrap();
    // One partition, so that its index is of many chunks and the open, which
    // reads its first, reads none of those in its middle.
    let opts = || Options {
        partition_bytes: Some(64 << 20),
        ..common::files(under(5))
    };
    {
        let mut db = Db::create(&dir, opts()).unwrap();
        fill(&mut db, N);
    }
    let (ord, bytes) = snapshot(&dir)
        .into_iter()
        .filter(|(n, _)| n.starts_with("x-") && n.ends_with(".o"))
        .max_by_key(|(_, b)| b.len())
        .expect("an ordered index beside a segment");
    let seg = ord.trim_end_matches(".o").to_string();
    let mut bad = bytes.clone();
    bad[bytes.len() / 2] ^= 1;
    std::fs::write(dir.join(&ord), &bad).unwrap();

    {
        let mut db = Db::open(&dir, opts()).unwrap();
        assert_eq!(db.ord_rebuilt(), 0, "the open read the damage itself");
        let e = (0..N)
            .step_by(16)
            .find_map(|i| db.scan(&k(i), 1, kv(&mut |_, _| ())).err())
            .expect("no scan met the damage")
            .to_string();
        assert!(
            e.contains(&format!("{ord}: ")) && e.contains("failed its check"),
            "{e}"
        );
        // And nothing after it is taken or answered.
        assert!(db.read_all(&k(1), vf(&mut |_| ())).is_err());
        db.put(&k(1), b"after");
        assert!(db.commit().is_err());
    }

    // The segment moved in the index's place: refused, and nothing taken.
    let found = snapshot(&dir);
    std::fs::rename(dir.join(&seg), aside.join(&seg)).unwrap();
    let left = snapshot(&dir);
    assert!(
        Db::open(&dir, opts()).is_err(),
        "a store opened without a segment of its own"
    );
    assert!(
        snapshot(&dir) == left,
        "a refused open changed the directory"
    );
    std::fs::rename(aside.join(&seg), dir.join(&seg)).unwrap();
    assert!(snapshot(&dir) == found);

    std::fs::rename(dir.join(&ord), aside.join(&ord)).unwrap();
    // Its file is written with the next slot: an open that nothing is sealed
    // after leaves none, and the next makes the index once more.
    for (made, seals) in [(1, false), (1, true), (0, false)] {
        let mut db = Db::open(&dir, opts()).unwrap();
        assert_eq!(db.ord_rebuilt(), made);
        for i in (0..N).step_by(16) {
            let mut at = None;
            db.scan(&k(i), 1, kv(&mut |key, _| at = Some(key.to_vec())))
                .unwrap();
            assert_eq!(at, Some(k(i).to_vec()), "a scan from key {i}");
        }
        holds(&db, N);
        if seals {
            db.put(&k(0), &v(0, 0));
            db.commit().unwrap();
            db.flush().unwrap();
        }
        db.close().unwrap();
        assert_eq!(dir.join(&ord).exists(), seals || made == 0);
    }
    std::fs::remove_dir_all(&aside).unwrap();
}

/// The newest log file's header changed, a byte at a time: its name, its
/// kind, the id it says it was written for, and its wrapped key, which is
/// bound to that id and that kind. Each is refused by name, the directory
/// as found: read as the kind it says, a gap at the file's start would
/// mean what it does not, and read as nobody's, the file's acknowledged
/// commits would be dropped. A header the store wrote for another file
/// reads as a log with nothing in it, the state a crash at a rotation
/// leaves (`a_recycled_log_under_a_cipher_holds_what_was_committed_and_no_more`).
#[test]
fn a_changed_byte_in_a_logs_header_is_refused() {
    let _one = one_at_a_time();
    let dir = common::scratch_name("loghead");
    let history = with_a_history(&dir, 7);
    let pristine = snapshot(&dir);
    let (log, bytes) = pristine
        .iter()
        .rfind(|(n, _)| n.starts_with("wal-"))
        .expect("a log");
    let id: u64 = log[4..].parse().unwrap();
    // The premise: a sealed log of the chained kind, written for this
    // file, holding records behind its header.
    const HEAD: usize = 108;
    assert!(
        bytes.starts_with(b"SUPDBWF")
            && bytes[7] == 0x14
            && bytes[8..16] == id.to_le_bytes()
            && bytes.len() > HEAD,
        "{log}: {:?}",
        &bytes[..16.min(bytes.len())]
    );
    let refused = |bad: &[u8], words: &str, what: &str| {
        restore(&dir, &pristine);
        std::fs::write(dir.join(log), bad).unwrap();
        let before = snapshot(&dir);
        let e = match Db::open(&dir, tiny(7)) {
            Ok(db) => panic!("{what}: opened, as {}", digest_of(&db)),
            Err(e) => e.to_string(),
        };
        assert!(e.contains(words), "{what}: refused as {e}");
        assert!(
            snapshot(&dir) == before,
            "{what}: the directory was changed"
        );
    };
    let changed = "does not open under the store's key as what it says";
    for at in 0..7 {
        let mut bad = bytes.clone();
        bad[at] ^= 0x01;
        refused(
            &bad,
            "not this store's log",
            &format!("byte {at} of the name"),
        );
    }
    // Every other kind a sealed log can be, paged or not: the key was
    // wrapped as of this one.
    for kind in [0x15u8, 0x16, 4, 5, 6] {
        let mut bad = bytes.clone();
        bad[7] = kind;
        refused(&bad, changed, &format!("kind {kind}"));
    }
    for kind in [0u8, 3, 7, 0x44, 0xff] {
        let mut bad = bytes.clone();
        bad[7] = kind;
        refused(&bad, "not this store's log", &format!("byte 7 as {kind}"));
    }
    for at in 8..HEAD {
        for bit in [0x01u8, 0x80] {
            let mut bad = bytes.clone();
            bad[at] ^= bit;
            refused(&bad, changed, &format!("byte {at} bit {bit:#x}"));
        }
    }
    restore(&dir, &pristine);
    assert_eq!(
        digest_of(&Db::open(&dir, tiny(7)).unwrap()),
        *history.last().unwrap()
    );
}

/// A store whose marker names a layout of another version, before this
/// one's or to come, is refused by the open by its version, the directory
/// byte for byte as found; and so is one whose reserved word is not zeroes.
#[test]
fn a_marker_of_another_layout_is_refused_by_the_open() {
    let _one = one_at_a_time();
    let dir = common::scratch_name("marker-version");
    {
        let mut db = Db::create(&dir, under(8)).unwrap();
        fill(&mut db, 2000);
    }
    let marker = dir.join("supdb.cipher");
    let good = std::fs::read(&marker).unwrap();
    assert_eq!(
        u32::from_le_bytes(good[8..12].try_into().unwrap()),
        3,
        "the premise"
    );
    let mut cases: Vec<(Vec<u8>, String, supdb::ErrorKind)> = [1u32, 4]
        .into_iter()
        .map(|version| {
            let mut bad = good.clone();
            bad[8..12].copy_from_slice(&version.to_le_bytes());
            let words = format!("of version {version}");
            (bad, words, supdb::ErrorKind::Unsupported)
        })
        .collect();
    let mut reserved = good.clone();
    reserved[12] = 1;
    cases.push((
        reserved,
        "reserved word".to_string(),
        supdb::ErrorKind::Damaged,
    ));
    for (bad, words, kind) in cases {
        std::fs::write(&marker, &bad).unwrap();
        let before = snapshot(&dir);
        let e = Db::open(&dir, under(8)).err().expect("opened");
        assert_eq!(e.kind(), kind, "{e}");
        assert!(e.to_string().contains(&words), "refused as {e}");
        assert!(
            snapshot(&dir) == before,
            "{words}: the directory was changed"
        );
    }
    std::fs::write(&marker, &good).unwrap();
    holds(&Db::open(&dir, under(8)).unwrap(), 2000);
}

/// A store whose marker is gone is refused by the marker's name, beside a
/// file that is sealed, with the directory as found, and opens once the
/// marker is back. A store in the clear given a cipher is told it is kept
/// under none.
#[test]
fn a_store_whose_marker_is_gone_says_so() {
    let _one = one_at_a_time();
    let dir = common::scratch_name("marker-gone");
    {
        let mut db = Db::create(&dir, under(8)).unwrap();
        fill(&mut db, 2000);
    }
    let marker = dir.join("supdb.cipher");
    let good = std::fs::read(&marker).unwrap();
    std::fs::remove_file(&marker).unwrap();
    let before = snapshot(&dir);
    let e = Db::open(&dir, under(8)).err().expect("opened");
    assert_eq!(e.kind(), supdb::ErrorKind::Damaged, "{e}");
    let e = e.to_string();
    assert!(e.contains("refused: manifest is sealed"), "{e}");
    assert!(e.contains("marker, supdb.cipher,"), "{e}");
    assert!(snapshot(&dir) == before, "the directory was changed");
    std::fs::write(&marker, &good).unwrap();
    holds(&Db::open(&dir, under(8)).unwrap(), 2000);

    let clear = common::scratch_name("marker-never");
    drop(Db::create(&clear, common::options()).unwrap());
    let before = snapshot(&clear);
    let e = Db::open(&clear, under(8)).err().expect("opened");
    assert_eq!(e.kind(), supdb::ErrorKind::WrongKey, "{e}");
    assert!(e.to_string().contains("not kept under one"), "{e}");
    assert!(snapshot(&clear) == before, "the directory was changed");
}

/// A log file begun while the file before it held commits no sync had
/// covered is sealed as loose, its key wrapped as of that kind, and the
/// first sync by policy chains it: the header written again whole from the
/// kind on, one write inside its first sector, the key wrapped as of the
/// chained kind. A power loss before that sync leaves either header over
/// the file's records, and each opens as itself, every commit there. Its
/// kind byte changed by hand from loose to chained, the key still wrapped
/// as of loose, is refused: it would turn a gap at the file's start from
/// where the log ends into a record lost, and the reverse the other way.
#[test]
fn a_loose_log_chained_in_place_opens_either_side_of_the_write() {
    let _one = one_at_a_time();
    let dir = common::scratch_name("loose-chained");
    let opts = || Options {
        sync: supdb::SyncPolicy::EveryN(1_000_000),
        seal_bytes: 16 << 10,
        l0_trigger: 1000,
        ..under(10)
    };
    let mut model = BTreeMap::new();
    let mut db = Db::create(&dir, opts()).unwrap();
    for c in 0..120u32 {
        for j in 0..6 {
            let i = (c * 31 + j * 7) % 400;
            db.put(&k(i), &v(i, c));
            model.insert(k(i), v(i, c));
        }
        db.commit().unwrap();
    }
    let want = digest_of_model(&model);
    // The files the policy left loose, before the sync that chains them:
    // read with the segment work paused, which retires files beside, and as
    // they stood at one moment, since the store's other threads go on.
    let paused = db.pause_segment_work();
    let listed = snapshot_beside(&dir);
    drop(paused);
    let loose: Vec<(String, Vec<u8>)> = listed
        .into_iter()
        .filter(|(n, b)| {
            n.starts_with("wal-") && b.starts_with(b"SUPDBWF") && b.get(7) == Some(&0x15)
        })
        .collect();
    assert!(!loose.is_empty(), "the premise, a loose sealed log");
    db.sync().unwrap();
    drop(db);
    let synced = snapshot(&dir);
    assert_eq!(
        digest_of(&Db::open(&dir, opts()).unwrap()),
        want,
        "the control"
    );
    // The sync chains the live file; a loose file before it that waits to
    // retire is left as it is, and a file that retired is gone.
    let newest = loose.iter().map(|(n, _)| n.clone()).max().unwrap();
    let kept: Vec<_> = loose
        .iter()
        .filter_map(|(n, b)| Some((n, b, &synced.iter().find(|(m, _)| m == n)?.1)))
        .filter(|(_, _, after)| after[7] == 0x14)
        .collect();
    assert!(
        kept.iter().any(|(n, _, _)| **n == newest),
        "the premise, the newest loose file {newest} chained by the sync: {:?}",
        synced
            .iter()
            .filter(|(n, _)| n.starts_with("wal-"))
            .map(|(n, b)| (n, b.get(7)))
            .collect::<Vec<_>>()
    );
    for (name, before, after) in kept {
        assert_eq!(after[8..16], before[8..16], "{name}: the id");
        assert_eq!(after[16..32], before[16..32], "{name}: the link");
        assert_ne!(
            after[32..108],
            before[32..108],
            "{name}: the key wrapped again"
        );
        // The device before the header's write reaches it, and after.
        for (head, what) in [
            (&before[..108], "the loose header"),
            (&after[..108], "the chained"),
        ] {
            restore(&dir, &synced);
            let mut file = after.clone();
            file[..108].copy_from_slice(head);
            std::fs::write(dir.join(name), &file).unwrap();
            let db = Db::open(&dir, opts()).unwrap_or_else(|e| panic!("{name}, {what}: {e}"));
            assert_eq!(digest_of(&db), want, "{name}, {what}");
        }
        // The kind byte alone changed, as a byte written in place would.
        restore(&dir, &synced);
        let mut file = after.clone();
        file[..108].copy_from_slice(&before[..108]);
        file[7] = 4;
        std::fs::write(dir.join(name), &file).unwrap();
        let e = Db::open(&dir, opts())
            .err()
            .expect("a kind byte alone changed")
            .to_string();
        assert!(e.contains("does not open under the store's key"), "{e}");
    }
}

/// A sealed log of one synced commit, which no page's header names, with a
/// byte of its header's id, link or wrapped key changed: the key does not
/// open as what the header says, and the open refuses the file rather than
/// read it as a log with nothing in it, the directory as found.
#[test]
fn a_changed_header_over_a_sealed_logs_only_commit_is_refused() {
    let _one = one_at_a_time();
    let dir = common::scratch_name("one-commit-header");
    let opts = || Options {
        sync: supdb::SyncPolicy::Always,
        direct_ingest: false,
        ..under(16)
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    db.put(&k(0), &v(0, 1));
    db.commit().unwrap();
    drop(db);
    let whole = snapshot(&dir);
    let (name, log) = whole
        .iter()
        .find(|(n, _)| n.starts_with("wal-"))
        .cloned()
        .expect("premise: a log file");
    assert!(log.len() <= 4096, "premise: one page, {}", log.len());
    for at in [8, 15, 16, 31, 32, 60, 107] {
        restore(&dir, &whole);
        let mut bad = log.clone();
        bad[at] ^= 1;
        std::fs::write(dir.join(&name), &bad).unwrap();
        let before = snapshot(&dir);
        let e = match Db::open(&dir, opts()) {
            Ok(_) => panic!("byte {at}: opened"),
            Err(e) => e.to_string(),
        };
        assert!(
            e.contains("does not open under the store's key"),
            "byte {at}: {e}"
        );
        assert!(
            snapshot(&dir) == before,
            "byte {at}: the directory was changed"
        );
    }
    restore(&dir, &whole);
    let db = Db::open(&dir, opts()).unwrap();
    assert_eq!(db.read_all(&k(0), vf(&mut |_| {})).unwrap(), 1);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log file the store retired, put back from a copy taken before the
/// store ran on from a cut of it, holds records past what the slot covers,
/// written in another history: its tail and the live log's, read
/// together, would be a state the store never held. The slot says where in
/// the log what it covers ends, and the file is before that: the open
/// reads nothing of it and holds the history it was written in, as it does
/// over a file the slot retired that a crash left in place.
#[test]
fn a_retired_log_put_back_from_another_history_is_not_read() {
    let _one = one_at_a_time();
    let dir = common::scratch_name("splice");
    let opts = || Options {
        recycle_wal: false,
        seal_rotates_wal: true,
        ..under(12)
    };
    let batch = |db: &mut Db, tag: u32, n: u32| {
        for i in 0..n {
            db.put(&k(i), &v(i, tag));
        }
        db.commit().unwrap();
    };
    let wals = |dir: &Path| -> Vec<String> {
        let mut w: Vec<String> = names(dir)
            .into_iter()
            .filter(|n| n.starts_with("wal-"))
            .collect();
        w.sort();
        w
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    batch(&mut db, 1, 10);
    let first = wals(&dir).last().cloned().expect("a log");
    let cut = std::fs::read(dir.join(&first)).unwrap();
    batch(&mut db, 2, 50);
    // A commit after it, whose sync a header of the file names: past where
    // the history the store goes on in ends.
    batch(&mut db, 5, 50);
    let whole = std::fs::read(dir.join(&first)).unwrap();
    assert!(whole.len() > cut.len(), "the premise: B is in the file");
    drop(db);
    // The file cut at A's end: the store opens as A, runs on, retires it.
    std::fs::write(dir.join(&first), &cut).unwrap();
    let mut db = Db::open(&dir, opts()).unwrap();
    batch(&mut db, 3, 5);
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(
        !wals(&dir).contains(&first),
        "the premise: {first} retired, {:?}",
        wals(&dir)
    );
    batch(&mut db, 4, 5);
    drop(db);
    let ran_on = snapshot(&dir);
    // An honest crash's leftover: the retired file, cut as the store read
    // it, all of it covered by the slot. It opens as the store.
    std::fs::write(dir.join(&first), &cut).unwrap();
    {
        let db = Db::open(&dir, opts()).unwrap();
        let mut got = Vec::new();
        db.read_all(&k(0), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        assert_eq!(got.last(), Some(&v(0, 4)), "a covered file left in place");
    }
    // The copy from before the cut put back, and beside an envelope nobody
    // names, which the open is to remove and so walks the log ahead of
    // (`SealWaits::log_dry_walks`). It reads nothing of the file there, nor in
    // the replay.
    for acts in [false, true] {
        restore(&dir, &ran_on);
        std::fs::write(dir.join(&first), &whole).unwrap();
        let orphan = dir.join("x-000102030405060708090a0b0c0d0e0f");
        if acts {
            std::fs::write(&orphan, b"nobody's").unwrap();
        }
        let db = Db::open(&dir, opts()).unwrap();
        assert_eq!(db.seal_waits().log_dry_walks, u64::from(acts), "premise");
        assert!(!orphan.exists(), "the orphan swept");
        for i in 0..50 {
            let mut got = Vec::new();
            db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
                .unwrap();
            let want = match i {
                0..5 => Some(v(i, 4)),
                5..10 => Some(v(i, 1)),
                _ => None,
            };
            assert_eq!(
                got.last(),
                want.as_ref(),
                "key {i}: the store's own history"
            );
        }
    }
}

/// A changed version word in an envelope of a store's own is damage, as any
/// byte of it changed is, and no later release's file: a segment's and an
/// ordered index's, in an open and in the length asked of a file.
#[test]
fn a_changed_version_word_in_a_stores_envelope_is_damage() {
    let _one = one_at_a_time();
    let dir = common::scratch_name("version-word");
    // Envelopes by their names in the directory.
    let opts = || common::files(under(14));
    let mut db = Db::create(&dir, opts()).unwrap();
    for i in 0..2000 {
        db.put(&k(i), &v(i, 1));
    }
    db.flush().unwrap();
    db.close().unwrap();
    let whole = snapshot(&dir);
    let envelopes: Vec<_> = names(&dir)
        .into_iter()
        .filter(|n| n.starts_with("x-"))
        .collect();
    assert!(envelopes.len() >= 2, "premise: {envelopes:?}");
    let mut refused = 0;
    for name in envelopes {
        restore(&dir, &whole);
        let mut b = std::fs::read(dir.join(&name)).unwrap();
        assert_eq!(&b[8..12], &2u32.to_le_bytes(), "premise: the version word");
        b[8] ^= 1;
        std::fs::write(dir.join(&name), &b).unwrap();
        // An index is made again; what is a segment's refuses.
        if let Err(e) = Db::open(&dir, opts()) {
            assert_eq!(e.kind(), supdb::ErrorKind::Damaged, "{name}: {e}");
            refused += 1;
        }
    }
    assert!(refused > 0, "no envelope refused the open");
}

/// An open under a cipher that refuses a damaged log decides it before
/// the vault's sweep removes anything: with the marker's temp name the
/// only thing due (`Vault::sweep_due`), the refusal leaves the directory
/// as found, and the same store with its log whole opens and sweeps it.
#[test]
fn a_refused_open_leaves_the_markers_temp_name_where_it_lay() {
    let _one = one_at_a_time();
    let dir = common::scratch_name("refused-marker-tmp");
    let opts = || Options {
        sync: supdb::SyncPolicy::Always,
        ..under(13)
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    for b in 0..3u32 {
        for i in 0..200 {
            db.put(&k(i), &v(i, b));
        }
        db.commit().unwrap();
    }
    drop(db);
    std::fs::copy(dir.join("supdb.cipher"), dir.join("supdb.cipher.tmp")).unwrap();
    let wal = dir_names(&dir)
        .into_iter()
        .find(|n| n.starts_with("wal-"))
        .expect("premise: a log file");
    let whole = snapshot(&dir);
    // The premise: whole, the open removes the temp name.
    drop(Db::open(&dir, opts()).unwrap());
    assert!(
        !dir.join("supdb.cipher.tmp").exists(),
        "premise: the open sweeps the marker's temp name"
    );
    restore(&dir, &whole);
    let mut bad = std::fs::read(dir.join(&wal)).unwrap();
    assert!(bad.len() > 4096, "premise: the log past a page");
    let at = bad.len() / 2;
    bad[at] ^= 1;
    std::fs::write(dir.join(&wal), &bad).unwrap();
    let before = snapshot(&dir);
    let e = Db::open(&dir, opts()).err().expect("a damaged log refused");
    assert!(
        e.to_string().contains("a durable commit is missing"),
        "refused in the headers' words: {e}"
    );
    assert!(
        snapshot(&dir) == before,
        "the refused open changed the directory: {e}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A checkpoint of a store under a cipher is refused, by its words and
/// before anything moves: the store is not flushed for it -- what it held
/// unsealed it holds still -- its files are as they were, and the
/// destination is not made.
#[test]
fn a_checkpoint_under_a_cipher_is_refused_and_nothing_changes() {
    let d = common::scratch_name("checkpoint");
    let dest = common::scratch_name("checkpoint-dest");
    let mut db = Db::create(&d, under(31)).unwrap();
    fill(&mut db, 3_000);
    holds(&db, 3_000);
    db.put(b"unsealed", b"held");
    db.commit().unwrap();
    let unsealed = db.unsealed_keys();
    assert!(unsealed > 0, "the premise: a key the log holds unsealed");
    let before = names(&d);
    let e = db.checkpoint(&dest).unwrap_err();
    assert_eq!(e.kind(), supdb::ErrorKind::Unsupported, "{e}");
    assert!(
        e.to_string()
            .contains("a checkpoint is of a store in the clear"),
        "{e}"
    );
    assert!(dest.symlink_metadata().is_err(), "the destination was made");
    assert_eq!(
        db.unsealed_keys(),
        unsealed,
        "the refusal flushed the store"
    );
    assert_eq!(names(&d), before, "the store's files moved");
    let mut got: Vec<Vec<u8>> = Vec::new();
    db.read_all(b"unsealed", vf(&mut |x| got.push(x.to_vec())))
        .unwrap();
    assert_eq!(got, [b"held".to_vec()]);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A sealed log record names its length in 32 bits, and a write past what
/// one holds was refused at its seal, put back, and refused again at every
/// commit after it, each of which closed it: the store took no commit
/// until it was reopened. Such a write is sealed as several records now
/// (`Db::log_records_at_most` stands in for 4 GiB): a batch across them
/// reads whole after a crash, and a cut through one of them loses the
/// batch whole and nothing before it.
#[test]
fn a_write_past_one_sealed_record_is_sealed_as_several() {
    let dir = common::scratch_name("sealed-split");
    let opts = Options {
        direct_ingest: false,
        ..under(1)
    };
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    db.put(b"a", b"before");
    db.commit().unwrap();
    db.log_records_at_most(1000);
    let big: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
    db.put(b"b", &big);
    db.put(b"c", b"beside it");
    db.commit().expect("a write past one record");
    db.put(b"d", b"after");
    db.commit().expect("the commit after it");
    let log = {
        let (p, _, _) = db.wal_durable();
        p.file_name().unwrap().to_string_lossy().into_owned()
    };
    // A kill: the files as they stand, the store closed, and the files
    // put back.
    let was = snapshot(&dir);
    drop(db);
    restore(&dir, &was);
    let raw = std::fs::read(dir.join(&log)).unwrap();
    let (file, _) = log_stream(&raw);
    assert!(file.len() > 20_000, "premise: the batch in the log");
    // The records, by their lengths behind the sealed header, in the log's
    // stream: the batch past what one holds is in twenty or more.
    // The sealed header: the name and kind, the id, the link, and the
    // wrap (salt, nonce, key, tag).
    let (mut at, mut records) = (8 + 8 + 16 + 16 + 12 + 32 + 16, 0);
    while at + 4 <= file.len() {
        let len = u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        if len == 0 || at + 4 + 12 + len + 16 > file.len() {
            break;
        }
        at += 4 + 12 + len + 16;
        records += 1;
    }
    assert!(records >= 22, "sealed as several records: {records}");
    let read = |db: &Db, k: &[u8]| {
        let mut out = Vec::new();
        db.read_all(k, vf(&mut |v| out.push(v.to_vec()))).unwrap();
        out
    };
    let db = Db::open(&dir, opts.clone()).unwrap();
    assert_eq!(
        read(&db, b"b"),
        vec![big.clone()],
        "the batch across records, whole"
    );
    assert_eq!(read(&db, b"c"), vec![b"beside it".to_vec()]);
    assert_eq!(read(&db, b"d"), vec![b"after".to_vec()]);
    drop(db);
    // Cut inside the batch's records: the batch and what follows lost, the
    // commit before kept.
    restore(&dir, &was);
    std::fs::write(dir.join(&log), &raw[..raw.len() / 2]).unwrap();
    let db = Db::open(&dir, opts).unwrap();
    assert_eq!(read(&db, b"a"), vec![b"before".to_vec()]);
    assert!(read(&db, b"b").is_empty() && read(&db, b"c").is_empty() && read(&db, b"d").is_empty());
}

/// A sealed write that fails after a record of it landed is cut back to
/// where it began, and the page of the log's end the writer keeps for the
/// write that next rides from its page's start (`Wal::ride`) is read again
/// from the file (`Wal::load_tail`): the record that landed had crossed into
/// the next page, so the page kept was that one's. The batch is dropped
/// with its commit (`Db::commit`), the commit after it, of the batch staged
/// again, writes riding from the page's start, and every commit
/// acknowledged opens.
#[test]
fn a_sealed_write_refused_after_a_record_landed_keeps_the_page_on_the_file() {
    let dir = common::scratch_name("sealed-refused-part");
    let opts = Options {
        direct_ingest: false,
        ..under(1)
    };
    let read = |db: &Db, k: &[u8]| {
        let mut out: Vec<Vec<u8>> = Vec::new();
        db.read_all(k, vf(&mut |v| out.push(v.to_vec()))).unwrap();
        out
    };
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    let fill: Vec<u8> = (0..3_700u32).map(|i| (i % 241) as u8).collect();
    db.put(b"a", &fill);
    db.commit().unwrap();
    db.sync().unwrap();
    let (_, _, before) = db.wal_durable();
    assert!(
        (3_500..4_096).contains(&before),
        "premise: the log's end late in its first page: {before}"
    );
    db.log_records_at_most(600);
    db.fail_wal_record(1);
    let big: Vec<u8> = (0..3_000u32).map(|i| (i % 251) as u8).collect();
    db.put(b"b", &big);
    let e = db.commit().unwrap_err();
    assert!(
        e.to_string()
            .contains("injected: a log record's write failed"),
        "{e}"
    );
    let (log, _, after) = db.wal_durable();
    assert_eq!(after, before, "the failed write was cut back");
    assert_eq!(
        std::fs::metadata(&log).unwrap().len(),
        before,
        "the file cut back to where the write began"
    );
    assert!(
        read(&db, b"b").is_empty(),
        "the refused write's batch is dropped"
    );
    db.put(b"b", &big);
    db.put(b"c", b"beside it");
    db.commit().expect("the commit after the refused write");
    let (_, _, end) = db.wal_durable();
    assert!(
        end > 4_096 + 3_000,
        "premise: the batch written past the first page: {end}"
    );
    db.sync().unwrap();
    drop(db);
    let db = Db::open(&dir, opts).unwrap();
    assert_eq!(read(&db, b"a"), vec![fill]);
    assert_eq!(
        read(&db, b"b"),
        vec![big],
        "the batch staged again after the refused write"
    );
    assert_eq!(read(&db, b"c"), vec![b"beside it".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The commit `SyncPolicy::EveryN` is due at, of a run whose commits are
/// frames of the log, fails to write its frames: nothing was synced, and
/// the next commit is due.
#[test]
fn a_logged_runs_refused_batch_leaves_its_commits_counted_as_unsynced() {
    let dir = common::scratch_name("logged-run-count");
    let opts = Options {
        sync: supdb::SyncPolicy::EveryN(4),
        ..under(1)
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..3u8 {
        db.append(&[b'k', i], b"v");
        db.commit().unwrap();
    }
    assert!(db.run_attends().is_some(), "premise: a run is open");
    db.append(b"l", b"v");
    db.fail_next_wal_write(0);
    db.commit().expect_err("the fourth, whose write is refused");
    assert!(db.wal_unsynced(), "premise: the three are unsynced");
    db.append(b"m", b"v");
    db.commit().unwrap();
    assert!(!db.wal_unsynced(), "the next commit is due");
    db.append(b"n", b"v");
    db.commit().unwrap();
    assert!(db.wal_unsynced(), "and the count starts again behind it");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sealed write that fails is put back whole: its bytes cut back off the
/// file, and the tag the next file's link is (`LogCipher::next_link`) back
/// at the last record the file holds. The tag moves as a record is sealed,
/// before its write, and left where the failed write's seal put it, a
/// rotation with no write between -- a seal's -- began the next file after
/// a record no file holds: the commits in it were refused at the open
/// after as another history's. Failed at the seal, where nothing was
/// sealed; at the write, whole and part way; and at the second record of
/// a write sealed as several, whose first landed and was cut back. The
/// store is read as a kill leaves it while the seal's landing is held, so
/// that the open walks both log files and no slot hands the log on.
#[test]
fn a_sealed_write_refused_leaves_the_next_files_link_at_the_last_record_on_the_file() {
    let read = |db: &Db, k: &[u8]| {
        let mut out: Vec<Vec<u8>> = Vec::new();
        db.read_all(k, vf(&mut |v| out.push(v.to_vec()))).unwrap();
        out
    };
    for how in ["seal", "write", "part", "record"] {
        let dir = common::scratch_name(&format!("sealed-refused-rotated-{how}"));
        let opts = Options {
            direct_ingest: false,
            seal_rotates_wal: true,
            ..under(1)
        };
        let mut db = Db::create(&dir, opts.clone()).unwrap();
        db.put(b"a", b"before");
        db.commit().unwrap();
        let (log, _, before) = db.wal_durable();
        let big: Vec<u8> = (0..3_000u32).map(|i| (i % 251) as u8).collect();
        let words = match how {
            "seal" => {
                db.fail_next_wal_seal();
                "injected: the log record's seal failed"
            }
            "write" => {
                db.fail_next_wal_write(0);
                "injected: the log's write failed"
            }
            "part" => {
                db.fail_next_wal_write(40);
                "injected: the log's write failed"
            }
            _ => {
                db.log_records_at_most(600);
                db.fail_wal_record(1);
                "injected: a log record's write failed"
            }
        };
        db.put(b"b", &big);
        let e = db.commit().unwrap_err();
        assert!(e.to_string().contains(words), "{how}: {e}");
        assert_eq!(
            std::fs::metadata(&log).unwrap().len(),
            before,
            "{how}: the premise: the failed write was cut back"
        );
        // The rotation, with no write of the log between.
        db.hold_seal_durable(true);
        let rotations = db.seal_waits().wal_rotations;
        db.seal().unwrap();
        assert_eq!(
            db.seal_waits().wal_rotations,
            rotations + 1,
            "{how}: the premise: the seal rotated the log"
        );
        db.put(b"c", b"after");
        db.commit().unwrap();
        db.sync().unwrap();
        let (next, _, _) = db.wal_durable();
        assert_ne!(
            next, log,
            "{how}: the premise: the commit went to the next file"
        );
        let killed = snapshot(&dir);
        db.hold_seal_durable(false);
        drop(db);
        restore(&dir, &killed);
        let db = Db::open(&dir, opts)
            .unwrap_or_else(|e| panic!("{how}: the open after the rotation: {e}"));
        assert_eq!(read(&db, b"a"), vec![b"before".to_vec()], "{how}");
        assert!(read(&db, b"b").is_empty(), "{how}: the refused batch");
        assert_eq!(read(&db, b"c"), vec![b"after".to_vec()], "{how}");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A write sealed as several records one of which was changed, in a log
/// whose records a seal covers (`seal_rotates_wal` off): the records
/// behind it that begin no batch are the rest of that write, their first
/// bytes no frame's, and are passed over; the first behind them that
/// begins a batch begins it below what the seal covers, so what failed was
/// covered, and the open reads on past it to the commit after the seal.
/// Changed at the write's first record, where the walk took the first
/// record behind as a batch's, or stopped at it, the commit after the seal
/// was dropped; changed at its third, the two records before it had left
/// the write's head in the frames the walk reads, the record taken was
/// laid behind that cut batch, and the walk ended at the cut, the commit
/// after the seal dropped again (the coordinator's read of step 0).
#[test]
fn a_changed_record_of_a_covered_write_sealed_as_several_is_read_past() {
    for changed in [1usize, 3] {
        let dir = common::scratch_name(&format!("sealed-split-covered-{changed}"));
        let opts = Options {
            direct_ingest: false,
            seal_rotates_wal: false,
            ..under(1)
        };
        let mut db = Db::create(&dir, opts.clone()).unwrap();
        db.put(b"a", b"before");
        db.commit().unwrap();
        db.log_records_at_most(1000);
        let big: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        db.put(b"b", &big);
        db.commit().unwrap();
        db.put(b"c", b"covered too");
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        db.put(b"d", b"after the seal");
        db.commit().unwrap();
        let log = {
            let (p, _, _) = db.wal_durable();
            p.file_name().unwrap().to_string_lossy().into_owned()
        };
        let was = snapshot(&dir);
        drop(db);
        restore(&dir, &was);
        let file = std::fs::read(dir.join(&log)).unwrap();
        let (mut stream, _) = log_stream(&file);
        let mut starts = Vec::new();
        let mut at = 8 + 8 + 16 + 16 + 12 + 32 + 16;
        while at + 4 <= stream.len() {
            let len = u32::from_le_bytes(stream[at..at + 4].try_into().unwrap()) as usize;
            if len == 0 || at + 4 + 12 + len + 16 > stream.len() {
                break;
            }
            starts.push(at);
            at += 4 + 12 + len + 16;
        }
        assert!(
            starts.len() >= 24,
            "premise: a, b in twenty or more, c, d: {}",
            starts.len()
        );
        // A byte of the ciphertext of one of b's records.
        stream[starts[changed] + 4 + 12 + 5] ^= 1;
        std::fs::write(dir.join(&log), log_unstream(&file, &stream)).unwrap();
        let read = |db: &Db, k: &[u8]| {
            let mut out = Vec::new();
            db.read_all(k, vf(&mut |v| out.push(v.to_vec()))).unwrap();
            out
        };
        let db = Db::open(&dir, opts).expect("a covered record read past");
        assert_eq!(
            read(&db, b"b"),
            vec![big],
            "record {changed}: b, from the seal"
        );
        assert_eq!(
            read(&db, b"c"),
            vec![b"covered too".to_vec()],
            "record {changed}"
        );
        assert_eq!(
            read(&db, b"d"),
            vec![b"after the seal".to_vec()],
            "record {changed}: the commit after the seal"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The second review's item 6: under `SyncPolicy::Explicit` a spill holds
/// several batches, and split at the most a record holds the first record
/// was whole earlier batches and the head of a large one; a later record
/// of it torn, the open applied the earlier batches and cut the file at
/// the end of the record before them, so they stood in the table and not
/// in the file, and the commits after them stood past a gap. A batch that
/// does not fit what the record being filled has room for begins a record
/// of its own. Five small commits, one of 20 KB, a sync, a kill, the log cut
/// inside the large batch's records; opened, committed to, synced, killed
/// and opened again: the five and the commit after them, each read.
#[test]
fn a_sealed_spill_past_one_record_keeps_the_batches_before_the_one_cut() {
    let dir = common::scratch_name("sealed-spill-split");
    let opts = Options {
        direct_ingest: false,
        sync: supdb::SyncPolicy::Explicit,
        ..under(1)
    };
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    db.log_records_at_most(1000);
    for i in 0..5u8 {
        db.put(&[b'a', i], b"small");
        db.commit().unwrap();
    }
    let big: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
    db.put(b"big", &big);
    db.commit().unwrap();
    db.sync().unwrap();
    let log = {
        let (p, _, _) = db.wal_durable();
        p.file_name().unwrap().to_string_lossy().into_owned()
    };
    let was = snapshot(&dir);
    drop(db);
    restore(&dir, &was);
    let file = std::fs::read(dir.join(&log)).unwrap();
    std::fs::write(dir.join(&log), &file[..file.len() - 5000]).unwrap();
    let read = |db: &Db, k: &[u8]| {
        let mut out = Vec::new();
        db.read_all(k, vf(&mut |v| out.push(v.to_vec()))).unwrap();
        out
    };
    let mut db = Db::open(&dir, opts.clone()).expect("a cut inside the large batch opens");
    for i in 0..5u8 {
        assert_eq!(
            read(&db, &[b'a', i]),
            vec![b"small".to_vec()],
            "a{i}, at the open"
        );
    }
    assert!(read(&db, b"big").is_empty(), "the batch cut");
    db.put(b"after", b"it");
    db.commit().unwrap();
    db.sync().unwrap();
    let was = snapshot(&dir);
    drop(db);
    restore(&dir, &was);
    let db = Db::open(&dir, opts).expect("the commit after the cut opens");
    for i in 0..5u8 {
        assert_eq!(
            read(&db, &[b'a', i]),
            vec![b"small".to_vec()],
            "a{i}, reopened"
        );
    }
    assert_eq!(
        read(&db, b"after"),
        vec![b"it".to_vec()],
        "the commit after"
    );
}

/// A key service as a test can have it: the test cipher behind a wrap of
/// the service's own form (`kms:` before the cipher's, so a wrap of
/// another length than an `Aead`'s), which a switch makes fail as a
/// service that cannot be reached fails, at the wrap or the unwrap.
#[derive(Clone)]
struct Service {
    inner: std::sync::Arc<Gcm>,
    own_form: bool,
    fail_wrap: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fail_unwrap: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Service {
    fn new(n: u8, own_form: bool) -> Service {
        Service {
            inner: std::sync::Arc::new(Gcm::new(&[n; 32])),
            own_form,
            fail_wrap: Default::default(),
            fail_unwrap: Default::default(),
        }
    }

    fn cipher(&self) -> StoreCipher {
        StoreCipher::new(self.clone(), Gcm::new).key_id(77)
    }

    fn failing(&self, wrap: bool, unwrap: bool) -> &Service {
        use std::sync::atomic::Ordering::SeqCst;
        self.fail_wrap.store(wrap, SeqCst);
        self.fail_unwrap.store(unwrap, SeqCst);
        self
    }
}

impl supdb::crypt::KeyWrap for Service {
    fn wrap(&self, key: &[u8], context: &[u8]) -> std::io::Result<Vec<u8>> {
        if self.fail_wrap.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "the key service is unreachable",
            ));
        }
        let inner = supdb::crypt::KeyWrap::wrap(&*self.inner, key, context)?;
        Ok(if self.own_form {
            [&b"kms:"[..], &inner].concat()
        } else {
            inner
        })
    }

    fn unwrap(&self, wrapped: &[u8], context: &[u8], out: &mut [u8]) -> std::io::Result<bool> {
        if self.fail_unwrap.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the key service did not answer in time",
            ));
        }
        let inner = if self.own_form {
            match wrapped.strip_prefix(b"kms:") {
                Some(w) => w,
                None => return Ok(false),
            }
        } else {
            wrapped
        };
        supdb::crypt::KeyWrap::unwrap(&*self.inner, inner, context, out)
    }
}

/// The caller's key service may fail, and a store answers it at each step
/// it is asked at -- `create`, `open`, `cipher_rewrap` from the old key
/// and to the new, and the open that writes a marker of v0.1.0's anew --
/// with an error in the service's kind that names the step and says the
/// service's words, and the directory as it found it, byte for byte. A
/// wrap of the service's own form and length holds the store.
#[test]
fn a_key_service_that_fails_is_answered_at_each_step_and_changes_nothing() {
    let n = 2_000;
    let dir = common::scratch_name("service");
    let svc = Service::new(41, true);
    let words = |e: supdb::Error| (e.as_io().kind(), e.to_string());

    // create: the service's wrap fails, and the directory is left empty.
    std::fs::create_dir_all(&dir).unwrap();
    let opts = |s: &Service| Options {
        encryption: Encryption::Cipher(s.cipher()),
        ..small()
    };
    let (kind, e) = words(
        Db::create(&dir, opts(svc.failing(true, false)))
            .err()
            .unwrap(),
    );
    assert_eq!(kind, std::io::ErrorKind::ConnectionRefused, "{e}");
    assert!(
        e.contains("the caller's cipher could not wrap the store's key")
            && e.contains("the key service is unreachable"),
        "{e}"
    );
    assert!(
        dir_names(&dir).is_empty(),
        "a refused create wrote {:?}",
        dir_names(&dir)
    );
    // And into a directory that is not there: the creation made it, and
    // takes it back.
    let absent = dir.join("made");
    let e = Db::create(&absent, opts(svc.failing(true, false)))
        .err()
        .unwrap();
    assert!(
        e.to_string().contains("the key service is unreachable") && !absent.exists(),
        "{e}: a refused create left {}",
        absent.display()
    );

    {
        let mut db = Db::create(&dir, opts(svc.failing(false, false))).unwrap();
        fill(&mut db, n);
    }
    let found = snapshot(&dir);
    let marker = &found.iter().find(|(n, _)| n == "supdb.cipher").unwrap().1;
    assert!(
        marker.windows(4).any(|w| w == b"kms:"),
        "the premise: the service's own form in the marker"
    );

    // open: the service's unwrap fails.
    let (kind, e) = words(
        Db::open(&dir, opts(svc.failing(false, true)))
            .err()
            .unwrap(),
    );
    assert_eq!(kind, std::io::ErrorKind::TimedOut, "{e}");
    assert!(
        e.contains("the caller's cipher could not unwrap the store's key")
            && e.contains("did not answer in time"),
        "{e}"
    );
    assert_eq!(
        snapshot(&dir),
        found,
        "a refused open changed the directory"
    );

    // cipher_rewrap: from a service that cannot unwrap, and to one that
    // cannot wrap.
    let to = Service::new(42, true);
    let e = supdb::cipher_rewrap(&dir, &svc.failing(false, true).cipher(), &to.cipher())
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("could not unwrap the store's key"), "{e}");
    assert_eq!(
        snapshot(&dir),
        found,
        "a refused rewrap changed the directory"
    );
    svc.failing(false, false);
    let e = supdb::cipher_rewrap(&dir, &svc.cipher(), &to.failing(true, false).cipher())
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("could not wrap the store's key"), "{e}");
    assert_eq!(
        snapshot(&dir),
        found,
        "a refused rewrap changed the directory"
    );
    to.failing(false, false);
    supdb::cipher_rewrap(&dir, &svc.cipher(), &to.cipher()).unwrap();
    holds(&Db::open(&dir, opts(&to)).unwrap(), n);

    // A marker of v0.1.0's under an `Aead`, which the first open writes
    // anew: a service that cannot wrap fails that open, and the
    // directory, the old marker in it, is as found.
    let old = common::scratch_name("service-v2");
    let master = Gcm::new(&[43; 32]);
    let plain = Service::new(43, false);
    {
        let mut db = Db::create(&old, opts(&plain)).unwrap();
        fill(&mut db, n);
    }
    marker_as_v2(&old, &master);
    let was = snapshot(&old);
    let (kind, e) = words(
        Db::open(&old, opts(plain.failing(true, false)))
            .err()
            .unwrap(),
    );
    assert_eq!(kind, std::io::ErrorKind::ConnectionRefused, "{e}");
    assert!(
        e.contains("could not wrap the store's key to write its marker anew"),
        "{e}"
    );
    assert_eq!(snapshot(&old), was, "a refused open changed the directory");
    holds(
        &Db::open(&old, opts(plain.failing(false, false))).unwrap(),
        n,
    );
    let m = std::fs::read(old.join("supdb.cipher")).unwrap();
    assert_eq!(
        u32::from_le_bytes(m[8..12].try_into().unwrap()),
        3,
        "the marker written anew as of this layout"
    );
    let _ = std::fs::remove_dir_all(&old);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log file put back from a history the store left at a cut, where no
/// file after it holds the sequences it holds: the roadmap's splice. A
/// copy of the store is taken; from it the store runs on twice, each time
/// committing a batch, flushing -- which seals the batch and begins the
/// next log file at the same sequence in both -- and committing another,
/// and, `behind`, sealing that one with the segment work paused, so that
/// its log file stays, and committing a third into the next. The second
/// history's newest log file put back as the first's holds records under
/// its own key at exactly the sequences the second's log hands on to, so
/// nothing overlaps and nothing is missing: opened, the store would read
/// the second history's batches beside the first's last, a state it never
/// held. The file's link is the tag its history's last record before it
/// had, which is not the one the slot says, nor, `behind`, the one the
/// file before it in the walk ends at, and the open refuses it, with the
/// directory as found. Each history alone opens as itself.
///
/// `Splice::Elsewhere`: the first history runs on one file past the
/// second -- its last batch sealed behind paused work and another
/// committed -- and its newest file, which begins where the second's
/// newest ends, is put beside the second's. `Splice::Covered`: so too, and
/// the second history committed more before its flush, so that every record of
/// the file is of a sequence its slot covers and the walk applies none: gone
/// on in, the store refused at the open after the commits it had taken there.
/// `Splice::Forged`: the file put back carries the link the second history's
/// own file had, written over its own; the link is bound to the file's key, so
/// the header does not open.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Splice {
    Head,
    Behind,
    Elsewhere,
    Covered,
    Forged,
}

fn splice_after_a_cut_is_refused(how: Splice) {
    let _one = one_at_a_time();
    let behind = how == Splice::Behind;
    let past = matches!(how, Splice::Elsewhere | Splice::Covered);
    let dir = common::scratch_name(&format!("splice-{how:?}"));
    let opts = || Options {
        recycle_wal: false,
        seal_rotates_wal: true,
        direct_ingest: false,
        ..under(14)
    };
    let batch = |db: &mut Db, tag: u32| {
        for i in 0..20 {
            db.put(&k(i), &v(i, tag));
        }
        db.commit().unwrap();
    };
    let at = |db: &Db, i: u32| {
        let mut got = Vec::new();
        db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        got.last().cloned()
    };
    {
        let mut db = Db::create(&dir, opts()).unwrap();
        batch(&mut db, 1);
        db.flush().unwrap();
        db.settle().unwrap();
    }
    let copy = snapshot(&dir);
    // A history run on from the copy: batch `a` sealed, committed `times`
    // times, `b` in the log, and `behind`, `b` sealed behind paused work and
    // `c` in the log after it; the directory as a kill leaves it.
    let run = |a: u32, times: u32, b: u32, c: u32, behind: bool| {
        restore(&dir, &copy);
        let mut db = Db::open(&dir, opts()).unwrap();
        for _ in 0..times {
            batch(&mut db, a);
        }
        db.flush().unwrap();
        db.settle().unwrap();
        batch(&mut db, b);
        if !behind {
            drop(db);
            return snapshot(&dir);
        }
        let paused = db.pause_segment_work();
        db.seal().unwrap();
        batch(&mut db, c);
        let s = snapshot_beside(&dir);
        drop(paused);
        drop(db);
        s
    };
    let first = run(2, 1, 3, 6, behind || past);
    let times = if how == Splice::Covered { 4 } else { 1 };
    let second = run(4, times, 5, 7, behind);
    let logs = |s: &[(String, Vec<u8>)]| s.iter().filter(|(n, _)| n.starts_with("wal-")).count();
    if behind {
        assert!(
            logs(&second) >= 2,
            "the premise: the file before the newest stands, {}",
            logs(&second)
        );
    }
    let newest = |s: &[(String, Vec<u8>)]| {
        s.iter()
            .filter(|(n, _)| n.starts_with("wal-"))
            .max_by(|x, y| x.0.cmp(&y.0))
            .cloned()
            .unwrap()
    };
    let (name, mut from_first) = newest(&first);
    if past {
        assert!(
            newest(&second).0 < name,
            "the premise: the first history ends a file past the second"
        );
    } else {
        assert_eq!(
            newest(&second).0,
            name,
            "the premise: the histories' newest log files share a name"
        );
    }
    if how == Splice::Forged {
        // The link the second history's own file holds, over the first's.
        let own = newest(&second).1;
        assert_ne!(from_first[16..32], own[16..32], "the premise: two links");
        from_first[16..32].copy_from_slice(&own[16..32]);
    }
    // Each history opens as itself.
    for (s, a, b, c) in [(&first, 2, 3, 6), (&second, 4, 5, 7)] {
        restore(&dir, s);
        let db = Db::open(&dir, opts()).unwrap();
        let last = if logs(s) >= 2 { c } else { b };
        assert_eq!(at(&db, 0), Some(v(0, last)), "the history of {a}");
        drop(db);
    }
    // The second history, its newest file the first's.
    let mut spliced = second.clone();
    spliced.retain(|(n, _)| *n != name);
    spliced.push((name, from_first));
    spliced.sort();
    let words = if how == Splice::Forged {
        "does not open under the store's key as what it says"
    } else {
        "was not written after the history the log holds before it"
    };
    let open = || Db::open(&dir, opts());
    refused_as_found(
        &format!("{how:?}"),
        &dir,
        &second,
        &spliced,
        &open,
        &open,
        words,
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `splice_after_a_cut_is_refused`, the file put back the one the slot
/// hands on to.
#[test]
fn a_log_file_from_another_history_after_a_cut_is_refused() {
    splice_after_a_cut_is_refused(Splice::Head);
}

/// `splice_after_a_cut_is_refused`, the history the file is put into
/// ending a file before the one it came from.
#[test]
fn a_log_file_of_a_copy_that_ends_at_another_file_is_refused() {
    splice_after_a_cut_is_refused(Splice::Elsewhere);
}

/// `splice_after_a_cut_is_refused`, the history the file is put into past
/// every sequence the file holds.
#[test]
fn a_log_file_of_another_history_whose_records_are_covered_is_refused() {
    splice_after_a_cut_is_refused(Splice::Covered);
}

/// `splice_after_a_cut_is_refused`, the file put back with the link the
/// walk wants written over its own.
#[test]
fn a_log_file_with_a_forged_link_is_refused() {
    splice_after_a_cut_is_refused(Splice::Forged);
}

/// `splice_after_a_cut_is_refused`, the file put back behind one of the
/// history it was put into.
#[test]
fn a_log_file_from_another_history_behind_its_own_is_refused() {
    splice_after_a_cut_is_refused(Splice::Behind);
}

/// A slot of another history of the store beside the newest one, as a copy of
/// the store that went on apart leaves it: a segment's name is counted, so both
/// histories hold one name for two files, and the slot the open takes says
/// which. Where the other slot stood in the file read first, the open read that
/// history's segment among the newest's, a state the store never held, and
/// removed the newest's own.
#[test]
fn a_slot_of_another_history_lends_no_file_to_the_one_taken() {
    let _one = one_at_a_time();
    let dir = common::scratch_name("slots-of-two-histories");
    // A store of files: in one file the slot taken says where each stands.
    let opts = || Options {
        direct_ingest: false,
        compact: false,
        one_file: false,
        ..under(14)
    };
    drop(Db::create(&dir, opts()).unwrap());
    let copy = snapshot(&dir);
    // A history run on from the copy, each key put and flushed in turn.
    let run = |keys: u32, tag: u32| {
        restore(&dir, &copy);
        let mut db = Db::open(&dir, opts()).unwrap();
        for i in 0..keys {
            db.put(&k(i), &v(i, tag));
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
        }
        drop(db);
        snapshot(&dir)
    };
    let (first, second) = (run(1, 1), run(2, 2));
    const SLOTS: [&str; 2] = ["manifest", "manifest.alt"];
    let seq = |b: &[u8]| u64::from_le_bytes(b[9..17].try_into().unwrap());
    let newest = |s: &[(String, Vec<u8>)]| {
        let slots = s.iter().filter(|(n, _)| SLOTS.contains(&n.as_str()));
        slots
            .map(|(_, b)| b.clone())
            .max_by_key(|b| seq(b))
            .unwrap()
    };
    let (other, taken) = (newest(&first), newest(&second));
    assert!(
        seq(&other) < seq(&taken),
        "the premise: the second history's slot is the newest"
    );
    let envelopes = |s: &[(String, Vec<u8>)]| -> Vec<(String, Vec<u8>)> {
        let held = s.iter().filter(|(n, _)| n.starts_with("x-"));
        held.cloned().collect()
    };
    for at in [0, 1] {
        let mut mixed = second.clone();
        mixed.retain(|(n, _)| !SLOTS.contains(&n.as_str()));
        mixed.extend(envelopes(&first));
        mixed.push((SLOTS[at].into(), other.clone()));
        mixed.push((SLOTS[1 - at].into(), taken.clone()));
        restore(&dir, &mixed);
        for open in ["the open", "the open after"] {
            let db = Db::open(&dir, opts()).unwrap();
            for i in 0..2 {
                let mut got = Vec::new();
                db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
                    .unwrap();
                assert_eq!(
                    got,
                    [v(i, 2)],
                    "{open}, the other slot in {}: key {i} of the newest's history",
                    SLOTS[at]
                );
            }
        }
        for (n, _) in envelopes(&second) {
            assert!(dir.join(&n).exists(), "{n}, the newest's own, stands");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where an open's walk of the log is cut, for
/// `a_slot_written_before_the_open_s_table_is_sealed_hands_on_to_what_it_needs`:
/// straight after the open, before any slot; once a merge's slot is
/// written and before the seal of the table the open replayed lands --
/// the window seed 20010071 under a cipher found; and once that seal has
/// landed.
#[derive(Clone, Copy, PartialEq, Debug)]
enum OpenLeft {
    Opened,
    Merged,
    Sealed,
}

/// The log files an open replays and leaves to the next seal's landing,
/// below a slot a merge writes before that seal lands. A store runs a
/// batch into each of five log files, the first two sealed and their files
/// retired, the third and fourth sealed behind paused segment work as the
/// next begins: a kill there leaves a slot that covers the first two, the
/// third and fourth files holding commits it does not cover, and the fifth
/// live. The first file is put back before a gap where the second stood,
/// as a kill between a retirement's removals, which go newest first, or a
/// removal a cut lost leaves it. The life after opens over that, replaying
/// the third file on, and a merge of the two segments lands a slot before
/// the table the open replayed is sealed; a kill there leaves the state
/// the open is held to. That slot covers nothing the third file holds, so
/// it hands the walk on to the third, with the third's link: where it
/// handed on past it, the third file was held to the history the put-back
/// first file ends, which it was not written after, and the store the
/// engine wrote was refused as another history's (seed 20010071 under a
/// cipher). At each of `OpenLeft`'s windows the store opens with every
/// batch, the file below the gap applying nothing; and the open refuses,
/// with the directory as found, the file the slot hands on to and the one
/// after it each taken from another history of the store, and the log with
/// the file after the one the slot hands on to gone.
fn open_left_logs_below_a_merge_s_slot(at: OpenLeft) {
    let _one = one_at_a_time();
    let dir = common::scratch_name(&format!("open-left-{at:?}"));
    // Merges off in the lives that make the state, on after: the open's
    // two segments make one due.
    let opts = |merges: bool| Options {
        recycle_wal: false,
        seal_rotates_wal: true,
        direct_ingest: false,
        compact: merges,
        l0_trigger: 2,
        ..under(15)
    };
    let batch = |db: &mut Db, tag: u32| {
        for i in 0..20 {
            db.put(&k(i), &v(i, tag));
        }
        db.commit().unwrap();
    };
    let at_key = |db: &Db, i: u32| {
        let mut got = Vec::new();
        db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        got.last().cloned()
    };
    let logs = |s: &[(String, Vec<u8>)]| {
        s.iter()
            .filter(|(n, _)| n.starts_with("wal-"))
            .map(|(n, _)| n.clone())
            .collect::<Vec<_>>()
    };
    let first_log;
    let mut stale = None;
    let common_copy;
    {
        let mut db = Db::create(&dir, opts(false)).unwrap();
        batch(&mut db, 1);
        let s0 = snapshot_beside(&dir);
        first_log = logs(&s0);
        assert_eq!(
            first_log.len(),
            1,
            "the premise: one log file, {first_log:?}"
        );
        stale = s0.into_iter().find(|(n, _)| *n == first_log[0]).or(stale);
        db.flush().unwrap();
        db.settle().unwrap();
        common_copy = snapshot_beside(&dir);
    }
    assert!(
        !logs(&common_copy).contains(&first_log[0]),
        "the premise: the first log file retired"
    );
    // A history run on from the copy, as a kill leaves it: batch `a`
    // sealed and its file retired, `b` and `c` sealed behind paused work,
    // `d` in the live file.
    let run = |a: u32, b: u32, c: u32, d: u32| {
        restore(&dir, &common_copy);
        let mut db = Db::open(&dir, opts(false)).unwrap();
        batch(&mut db, a);
        db.flush().unwrap();
        db.settle().unwrap();
        batch(&mut db, b);
        let paused = db.pause_segment_work();
        assert!(paused.is_some(), "the premise: segment work on a thread");
        db.seal().unwrap();
        batch(&mut db, c);
        db.seal().unwrap();
        batch(&mut db, d);
        let s = snapshot_beside(&dir);
        drop(paused);
        db.crash();
        s
    };
    let mut ours = run(2, 3, 4, 8);
    let theirs = run(5, 6, 7, 9);
    let mut ids = logs(&ours);
    assert_eq!(ids.len(), 3, "the premise: three log files stand, {ids:?}");
    assert!(
        first_log[0] < ids[0],
        "the premise: a log file retired between the first and these, {ids:?}"
    );
    // The first log file back, as a kill between removals or a removal a
    // cut lost leaves it.
    ours.push(stale.expect("the first log file"));
    ours.sort();
    ids = logs(&ours);
    restore(&dir, &ours);
    let mut db = Db::open(&dir, opts(at != OpenLeft::Opened)).unwrap();
    assert_eq!(
        at_key(&db, 0),
        Some(v(0, 8)),
        "the open over what a kill left"
    );
    let landed = db.tables_landed();
    let mut paused = None;
    match at {
        OpenLeft::Opened => {}
        OpenLeft::Merged => {
            // The merge the open's two segments make due, started by a
            // scan's look (`Options::merge_plan_idle`) and landed: its
            // segment published, and the landing's slot written once the
            // segment work stands paused past it. The table the open
            // replayed is not sealed.
            assert_eq!(db.segments(), 2, "the premise: two segments at the open");
            let mut seen = 0;
            db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
                .unwrap();
            assert_eq!(seen, 20);
            common::wait_for("the merge of the open's two segments", || {
                db.segments() == 1
            });
            paused = db.pause_segment_work();
            assert!(paused.is_some(), "the premise: segment work on a thread");
        }
        OpenLeft::Sealed => {
            db.flush().unwrap();
            db.settle().unwrap();
            assert!(db.tables_landed() > landed, "the premise: a seal landed");
        }
    }
    if at != OpenLeft::Sealed {
        assert_eq!(db.tables_landed(), landed, "the premise: no seal landed");
        assert!(
            logs(&snapshot_beside(&dir)).iter().all(|n| ids.contains(n)),
            "the premise: the log files the open replayed stand"
        );
    }
    let left = snapshot_beside(&dir);
    drop(paused);
    db.crash();
    restore(&dir, &left);
    let db = Db::open(&dir, opts(true))
        .unwrap_or_else(|e| panic!("{at:?}: the store the engine left refused: {e}"));
    for i in 0..20 {
        assert_eq!(at_key(&db, i), Some(v(i, 8)), "{at:?}: key {i}");
    }
    drop(db);
    if at != OpenLeft::Sealed {
        let open = || Db::open(&dir, opts(true));
        // The file the slot hands on to, and the one after it, each from
        // another history of the store.
        for (what, name) in [("at the slot's file", &ids[1]), ("past it", &ids[2])] {
            let mut spliced = left.clone();
            spliced.retain(|(n, _)| n != name);
            spliced.push(
                theirs
                    .iter()
                    .find(|(n, _)| n == name)
                    .cloned()
                    .expect("the other history's file of that name"),
            );
            spliced.sort();
            refused_as_found(
                &format!("{at:?}, {what}"),
                &dir,
                &left,
                &spliced,
                &open,
                &open,
                "was not written after the history the log holds before it",
            );
        }
        // A gap past the file the slot hands on to: a file of the history
        // gone, named.
        let mut gapped = left.clone();
        gapped.retain(|(n, _)| *n != ids[2]);
        refused_as_found(
            &format!("{at:?}, a gap"),
            &dir,
            &left,
            &gapped,
            &open,
            &open,
            &format!("refused: {} is missing from the log", ids[2]),
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `open_left_logs_below_a_merge_s_slot`, straight after the open.
#[test]
fn an_open_s_log_files_stand_until_a_slot_covers_them() {
    open_left_logs_below_a_merge_s_slot(OpenLeft::Opened);
}

/// `open_left_logs_below_a_merge_s_slot`, after a merge's slot and before
/// the seal of the open's table: the window seed 20010071 found.
#[test]
fn a_slot_written_before_the_open_s_table_is_sealed_hands_on_to_what_it_needs() {
    open_left_logs_below_a_merge_s_slot(OpenLeft::Merged);
}

/// `open_left_logs_below_a_merge_s_slot`, once the open's table is sealed.
#[test]
fn an_open_s_log_files_retire_behind_the_seal_of_its_table() {
    open_left_logs_below_a_merge_s_slot(OpenLeft::Sealed);
}

/// The directory as a power cut leaves the store `db` keeps in it: every
/// file as it stands, the live log cut to what an fdatasync covered.
fn power_cut_copy(db: &Db, dir: &Path) -> Vec<(String, Vec<u8>)> {
    let (log, synced, _) = db.wal_durable();
    let name = log.file_name().unwrap().to_string_lossy().into_owned();
    let mut s = snapshot_beside(dir);
    for (n, b) in &mut s {
        if *n == name {
            b.truncate(synced as usize);
        }
    }
    s
}

/// The mark a caller holds of a store (`Db::cipher_mark`,
/// `StoreCipher::expect`), under each sync policy. A mark names only what a
/// crash cannot take: one taken after a commit the policy did not sync
/// says no more than the last sync did, and a power cut after any mark
/// opens under it with every commit the mark names. A copy of the
/// directory from before a mark -- the store taken back -- is refused
/// under it, and so is another store of the same key put in its place,
/// each with the directory as found; a store of v0.1.0's marker opens
/// under a mark as any does; and a store is not made under one.
#[test]
fn a_store_behind_the_mark_or_another_store_is_refused() {
    use supdb::SyncPolicy;
    for (p, policy) in [
        SyncPolicy::Always,
        SyncPolicy::EveryN(3),
        SyncPolicy::Explicit,
    ]
    .into_iter()
    .enumerate()
    {
        let dir = common::scratch_name(&format!("mark-{p}"));
        let opts = |c: StoreCipher| Options {
            encryption: Encryption::Cipher(c),
            sync: policy,
            direct_ingest: false,
            ..small()
        };
        let round = |db: &mut Db, r: u32| {
            for i in 0..30 {
                db.put(&k(i), &v(i, r));
            }
            db.commit().unwrap();
        };
        let mut db = Db::create(&dir, opts(cipher(51))).unwrap();
        let start = db.cipher_mark().expect("a store under a cipher has a mark");
        assert_eq!(
            Some(start.store()),
            supdb::cipher_store_id(&dir).unwrap(),
            "{policy:?}: the mark's store is the marker's"
        );
        round(&mut db, 0);
        db.sync().unwrap();
        let early = power_cut_copy(&db, &dir);
        let first = db.cipher_mark().unwrap();
        for r in 1..4 {
            round(&mut db, r);
        }
        // A commit the policy may not have synced: the mark says no more
        // than the store put on the device.
        let unsynced = db.cipher_mark().unwrap();
        if matches!(policy, SyncPolicy::Explicit) {
            assert_eq!(unsynced, first, "{policy:?}: a mark past the last sync");
        }
        db.sync().unwrap();
        let mark = db.cipher_mark().unwrap();
        assert!(
            mark.seq() > first.seq(),
            "{policy:?}: the sync moved the mark"
        );
        assert_eq!(
            supdb::CipherMark::from_bytes(mark.to_bytes()),
            mark,
            "the mark's bytes"
        );
        round(&mut db, 4);
        // A flush makes every commit durable, the log synced or not: the
        // mark says so.
        let at_flush = {
            let f = common::scratch_name(&format!("mark-flush-{p}"));
            let mut fdb = Db::create(&f, opts(cipher(53))).unwrap();
            round(&mut fdb, 0);
            let m0 = fdb.cipher_mark().unwrap();
            round(&mut fdb, 1);
            fdb.flush().unwrap();
            let m1 = fdb.cipher_mark().unwrap();
            assert!(m1.seq() > m0.seq(), "{policy:?}: the flush moved the mark");
            round(&mut fdb, 2);
            let cut = power_cut_copy(&fdb, &f);
            drop(fdb);
            restore(&f, &cut);
            holds_at_least(&Db::open(&f, opts(cipher(53).expect(m1))).unwrap(), 1);
            let _ = std::fs::remove_dir_all(&f);
            m1
        };
        assert!(at_flush.seq() > 0);
        let cut = power_cut_copy(&db, &dir);
        drop(db);
        // A power cut after the mark opens under it, every commit it names
        // there.
        for m in [unsynced, mark] {
            restore(&dir, &cut);
            let db = Db::open(&dir, opts(cipher(51).expect(m)))
                .unwrap_or_else(|e| panic!("{policy:?}: a power cut under its mark: {e}"));
            let mut got = Vec::new();
            db.read_all(&k(0), vf(&mut |x| got.push(x.to_vec())))
                .unwrap();
            assert!(
                got.last() == Some(&v(0, 3)) || got.last() == Some(&v(0, 4)),
                "{policy:?}: what the mark names, after the cut"
            );
        }
        // The store taken back, before the mark: refused, as found.
        refused_as_found(
            &format!("{policy:?}, taken back"),
            &dir,
            &early,
            &early,
            &|| Db::open(&dir, opts(cipher(51).expect(first))),
            &|| Db::open(&dir, opts(cipher(51).expect(mark))),
            "the mark the caller holds says every commit below",
        );
        // Under the mark taken then, it opens.
        holds_rounds(&Db::open(&dir, opts(cipher(51).expect(first))).unwrap(), 0);
        // Another store under the same key in its place: refused by its
        // id, as found.
        let other = common::scratch_name(&format!("mark-other-{p}"));
        {
            let mut db = Db::create(&other, opts(cipher(51))).unwrap();
            round(&mut db, 9);
            db.sync().unwrap();
        }
        let another = snapshot(&other);
        refused_as_found(
            &format!("{policy:?}, another store"),
            &other,
            &another,
            &another,
            &|| Db::open(&other, opts(cipher(51))),
            &|| Db::open(&other, opts(cipher(51).expect(mark))),
            "and the mark the caller holds is of the store",
        );
        // A store of v0.1.0's marker: as any.
        restore(&dir, &cut);
        marker_as_v2(&dir, &Gcm::new(&[51; 32]));
        drop(Db::open(&dir, opts(cipher(51).expect(mark))).unwrap());
        restore(&dir, &early);
        marker_as_v2(&dir, &Gcm::new(&[51; 32]));
        let old = snapshot(&dir);
        refused_as_found(
            &format!("{policy:?}, v0.1.0's marker taken back"),
            &dir,
            &old,
            &old,
            &|| Db::open(&dir, opts(cipher(51).expect(first))),
            &|| Db::open(&dir, opts(cipher(51).expect(mark))),
            "the mark the caller holds says every commit below",
        );
        let _ = std::fs::remove_dir_all(&other);
        let _ = std::fs::remove_dir_all(&dir);
    }
    // A store is not made under a mark.
    let dir = common::scratch_name("mark-create");
    let mark = supdb::CipherMark::from_bytes([1; 24]);
    let e = Db::create(&dir, under_cipher(cipher(52).expect(mark)))
        .err()
        .unwrap()
        .to_string();
    assert!(
        e.contains("a new store is no store a mark was taken of"),
        "{e}"
    );
}

/// A mark does not go back over a reopen. Taken straight after an open
/// under a mark it says no less than that mark, which the replay was held
/// to, and after a `sync` it names the commits the open replayed, whose
/// durability that sync promised, the open given a mark or none: a copy of
/// the store from before those commits is refused under it.
#[test]
fn a_mark_stands_over_a_reopen_and_a_sync_after_it() {
    use supdb::SyncPolicy;
    for (p, policy) in [
        SyncPolicy::Always,
        SyncPolicy::EveryN(3),
        SyncPolicy::Explicit,
    ]
    .into_iter()
    .enumerate()
    {
        let dir = common::scratch_name(&format!("mark-reopen-{p}"));
        let opts = |c: StoreCipher| Options {
            encryption: Encryption::Cipher(c),
            sync: policy,
            direct_ingest: false,
            ..small()
        };
        let mut db = Db::create(&dir, opts(cipher(54))).unwrap();
        for i in 0..30 {
            db.put(&k(i), &v(i, 0));
        }
        db.commit().unwrap();
        db.sync().unwrap();
        let early = power_cut_copy(&db, &dir);
        for i in 0..30 {
            db.put(&k(i), &v(i, 1));
        }
        db.commit().unwrap();
        db.sync().unwrap();
        let mark = db.cipher_mark().unwrap();
        db.crash();
        let whole = snapshot(&dir);
        for given in [true, false] {
            restore(&dir, &whole);
            let c = if given {
                cipher(54).expect(mark)
            } else {
                cipher(54)
            };
            let mut db = Db::open(&dir, opts(c)).unwrap();
            if given {
                let opened = db.cipher_mark().unwrap();
                assert!(
                    opened.seq() >= mark.seq(),
                    "{policy:?}: {opened:?} {mark:?}"
                );
            }
            db.sync().unwrap();
            let synced = db.cipher_mark().unwrap();
            assert!(
                synced.seq() >= mark.seq(),
                "{policy:?}: {synced:?} {mark:?}"
            );
            drop(db);
            restore(&dir, &early);
            let e = Db::open(&dir, opts(cipher(54).expect(synced)))
                .err()
                .expect("a copy from before the mark");
            assert!(
                e.to_string()
                    .contains("the mark the caller holds says every commit below"),
                "{policy:?}: {e}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Lives of one commit and of several, each left without a close: damage to
/// any commit but the store's last is refused at the open, whatever the policy,
/// under a cipher as in the clear.
/// The first page header a life writes names every commit its open replayed
/// and synced; it named what the headers before it did, so a store of one
/// commit a life had no commit named, and one bit in the first record
/// opened it empty.
#[test]
fn a_sealed_commit_of_a_life_with_no_close_is_named_by_the_life_after() {
    use common::MidLife::*;
    for sync in [
        supdb::SyncPolicy::Always,
        supdb::SyncPolicy::EveryN(1000),
        supdb::SyncPolicy::Explicit,
    ] {
        let opts = |recycle_wal: bool, one_file: bool| Options {
            sync,
            direct_ingest: false,
            seal_rotates_wal: true,
            recycle_wal,
            one_file,
            ..under(56)
        };
        let files = || opts(false, false);
        let one = || opts(false, true);
        let recycled = || opts(true, false);
        common::lives_in_a_log("sealed-lives-drop", &files, (30, 1), false, Commits);
        common::lives_in_a_log("sealed-lives-kill", &files, (30, 1), true, Commits);
        common::lives_in_a_log("sealed-lives-one", &one, (10, 1), true, Commits);
        common::lives_in_a_log("sealed-lives-rotated", &files, (10, 1), true, Rotates);
        common::lives_in_a_log("sealed-lives-recycled", &recycled, (10, 1), true, Recycles);
        common::lives_in_a_log("sealed-lives-longer", &files, (4, 4), false, Commits);
    }
}

/// What a mark refuses of a copy, and what it does not. The store commits
/// past a mark with no sync, a copy is taken, and a cut of the log takes
/// those commits; the store opens under the mark, goes on, syncs, and a
/// newer mark is taken. Under the newer mark: a copy from before it is
/// refused, whole or with its unsynced tail cut away, by what it lacks; the
/// copy whose unsynced tail reaches past the mark is another history the
/// mark cannot tell from its own, and opens as what it was. Its log put
/// under the store's own files is no copy but a splice, and is refused.
#[test]
fn a_newer_mark_refuses_the_copies_that_end_before_it_and_no_other() {
    let dir = common::scratch_name("mark-copies");
    let opts = |c: StoreCipher| Options {
        encryption: Encryption::Cipher(c),
        sync: supdb::SyncPolicy::EveryN(1000),
        seal_rotates_wal: false,
        direct_ingest: false,
        ..common::files(small())
    };
    let commit = |db: &mut Db, from: u32, to: u32, r: u32| {
        for i in from..to {
            db.put(&k(i), &v(i, r));
            db.commit().unwrap();
        }
    };
    let last = |db: &Db, i: u32| {
        let mut got = Vec::new();
        db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        got.pop()
    };
    let mut db = Db::create(&dir, opts(cipher(55))).unwrap();
    commit(&mut db, 0, 10, 0);
    db.sync().unwrap();
    let first = db.cipher_mark().unwrap();
    commit(&mut db, 10, 50, 1);
    assert_eq!(db.cipher_mark().unwrap(), first, "premise: none synced");
    let cut = power_cut_copy(&db, &dir);
    db.crash();
    let long = snapshot(&dir);
    let log = |s: &[(String, Vec<u8>)]| {
        s.iter()
            .find(|(n, _)| n == "wal-00000000")
            .expect("premise: one log file")
            .1
            .clone()
    };
    assert!(log(&long).len() > log(&cut).len(), "premise: a tail");
    // The cut took the tail; the store goes on under the newest mark.
    restore(&dir, &cut);
    let mut db = Db::open(&dir, opts(cipher(55).expect(first))).unwrap();
    assert_eq!(last(&db, 10), None, "premise: the tail is gone");
    commit(&mut db, 10, 16, 2);
    db.sync().unwrap();
    let mark = db.cipher_mark().unwrap();
    assert!(mark.seq() > first.seq());
    db.crash();
    let own = snapshot(&dir);
    let under = |files: &[(String, Vec<u8>)]| {
        restore(&dir, files);
        Db::open(&dir, opts(cipher(55).expect(mark)))
    };
    // From before the mark: the older copy, which is the other's with its
    // tail cut.
    let e = under(&cut).err().expect("a copy behind the mark");
    let behind = "the mark the caller holds says every commit below";
    assert!(e.to_string().contains(behind), "{e}");
    assert!(
        snapshot(&dir)
            .iter()
            .filter(|(n, _)| n != "LOCK")
            .eq(cut.iter().filter(|(n, _)| n != "LOCK")),
        "the refusal changed the directory"
    );
    // Its tail reaching past the mark: open, as what it was.
    let db = under(&long).unwrap();
    assert_eq!(last(&db, 10), Some(v(10, 1)), "the copy's own value");
    db.crash();
    // Its files after a slot of the store's own that covers the newer
    // commits: the log is not what the slot's place follows.
    restore(&dir, &own);
    let mut db = Db::open(&dir, opts(cipher(55).expect(mark))).unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(
        std::fs::metadata(dir.join("manifest.alt")).unwrap().len() > 0,
        "premise: a slot of the store's own past the creation's"
    );
    db.crash();
    let mut spliced = snapshot(&dir);

    for (n, b) in &mut spliced {
        if n == "wal-00000000" {
            *b = log(&long);
        }
    }
    let e = under(&spliced).err().expect("a splice").to_string();
    assert!(e.contains("was not written after the history"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A data cipher whose `encrypt` panics while its flag stands, as a binding
/// over a library's or a device's error may.
struct Panicky(Gcm, std::sync::Arc<std::sync::atomic::AtomicBool>, Away);

/// How long a `Panicky` is away: for one encryption, whose panic takes its
/// flag down, or until its test takes it down.
#[derive(Clone, Copy, PartialEq)]
enum Away {
    Once,
    UntilTold,
}

impl supdb::crypt::Aead for Panicky {
    fn encrypt(&self, nonce: &[u8; 12], aad: &[u8], buf: &mut [u8]) -> [u8; 16] {
        use std::sync::atomic::Ordering::SeqCst;
        let away = match self.2 {
            Away::Once => self.1.swap(false, SeqCst),
            Away::UntilTold => self.1.load(SeqCst),
        };
        assert!(!away, "a test's panic of a cipher: the device is away");
        self.0.encrypt(nonce, aad, buf)
    }
    fn decrypt(&self, nonce: &[u8; 12], aad: &[u8], buf: &mut [u8], tag: &[u8; 16]) -> bool {
        self.0.decrypt(nonce, aad, buf, tag)
    }
}

/// A caller's cipher that panics as a commit's record is sealed fails that
/// commit, or the sync that writes a log that held it, as a write the
/// device refused does: the call answers the failure and does not unwind,
/// the batch is dropped or, where the log holds it, kept for the next sync,
/// and every commit answered `Ok` around it is there after a crash. In a
/// hashed table and in a run of ordered ingest, whose log is the same.
#[test]
fn a_cipher_that_panics_in_a_commit_fails_it_and_loses_no_other() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use supdb::SyncPolicy;
    for policy in [
        SyncPolicy::Always,
        SyncPolicy::EveryN(2),
        SyncPolicy::Explicit,
    ] {
        for ordered in [false, true] {
            let name = format!("{policy:?}, ordered {ordered}");
            let dir = common::scratch_name(&format!(
                "panicky-{ordered}-{}",
                matches!(policy, SyncPolicy::Always) as u8
                    + 2 * matches!(policy, SyncPolicy::Explicit) as u8
            ));
            let away = std::sync::Arc::new(AtomicBool::new(false));
            let opts = || {
                let flag = away.clone();
                let c = StoreCipher::new(Gcm::new(&[61; 32]), move |key: &[u8; 32]| {
                    Panicky(Gcm::new(key), flag.clone(), Away::Once)
                });
                Options {
                    sync: policy,
                    ..under_cipher(c)
                }
            };
            let mut db = Db::create(&dir, opts()).unwrap();
            if !ordered {
                db.put(b"z", b"above");
                db.put(b"a", b"below");
                db.commit().unwrap();
            }
            db.put(b"b1", b"1");
            db.commit().unwrap();
            db.sync().unwrap();
            assert_eq!(db.live_ordered(), ordered, "{name}: the premise");
            // The next to encrypt is the commit.
            common::wait_for("the segment work with nothing to encrypt", || {
                db.in_flight() == (false, false)
            });
            db.put(b"b2", b"2");
            // For the commit's encryption alone: a run whose batch fails is
            // closed, and its seal, which begins before the call answers,
            // would meet the panic too and have it kept to every later call.
            away.store(true, Ordering::SeqCst);
            let held = matches!(policy, SyncPolicy::Explicit);
            // Caught here, as a server's request handler would: what the
            // store holds is asked before what the call answered.
            let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if held {
                    db.commit().unwrap();
                    db.sync()
                } else {
                    db.commit()
                }
            }));
            away.store(false, Ordering::SeqCst);
            // Asked again with nothing staged: nothing is owed.
            db.commit().unwrap();
            for (k, v) in [(b"b3", b"3"), (b"b4", b"4")] {
                db.put(k, v);
                db.commit().unwrap();
            }
            db.sync().unwrap();
            let want: Vec<(&[u8], &[u8])> = vec![(b"b1", b"1"), (b"b3", b"3"), (b"b4", b"4")];
            let got = |db: &Db, k: &[u8]| {
                let mut all = Vec::new();
                db.read_all(k, vf(&mut |v| all.extend_from_slice(v)))
                    .unwrap();
                all
            };
            let holds = |db: &Db, when: &str| {
                for (k, v) in &want {
                    assert_eq!(got(db, k), *v, "{name}, {when}");
                }
            };
            holds(&db, "as written");
            db.crash();
            let db = Db::open(&dir, opts()).unwrap();
            holds(&db, "after a crash");
            let b2: &[u8] = if held { b"2" } else { b"" };
            assert_eq!(got(&db, b"b2"), b2, "{name}: the batch it failed");
            drop(db);
            let answer = answer.unwrap_or_else(|_| panic!("{name}: the call unwound"));
            let e = answer.expect_err(&name).to_string();
            assert!(e.contains("the device is away"), "{name}: {e}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// The same panic as the next log file's key is wrapped, behind a commit
/// whose log is closed for its size: the commit stands, the next answers the
/// failure, and the one after it goes on.
#[test]
fn a_cipher_that_panics_as_a_log_is_closed_fails_the_next_commit() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = common::scratch_name("panicky-rotation");
    let away = std::sync::Arc::new(AtomicBool::new(false));
    let opts = |seal_bytes| {
        let flag = away.clone();
        let c = StoreCipher::new(Gcm::new(&[62; 32]), move |key: &[u8; 32]| {
            Panicky(Gcm::new(key), flag.clone(), Away::UntilTold)
        });
        Options {
            seal_bytes,
            ..under_cipher(c)
        }
    };
    let mut db = Db::create(&dir, opts(1 << 20)).unwrap();
    db.put(b"a", b"1");
    db.commit().unwrap();
    db.flush().unwrap();
    db.crash();
    // The table is empty and the log past the size, so that a commit of
    // nothing closes the log and seals nothing.
    let mut db = Db::open(&dir, opts(64)).unwrap();
    common::wait_for("the segment work with nothing to encrypt", || {
        db.in_flight() == (false, false)
    });
    let log = db.wal_durable().0;
    away.store(true, Ordering::SeqCst);
    db.commit().unwrap();
    away.store(false, Ordering::SeqCst);
    assert_eq!(
        db.wal_durable().0,
        log,
        "the log goes on in the file it has"
    );
    let e = db.commit().unwrap_err().to_string();
    assert!(e.contains("the device is away"), "{e}");
    db.put(b"b", b"2");
    db.commit().unwrap();
    assert_ne!(db.wal_durable().0, log, "premise: the size closes the log");
    db.crash();
    let db = Db::open(&dir, opts(64)).unwrap();
    for (k, v) in [(b"a", b"1"), (b"b", b"2")] {
        let mut got = Vec::new();
        db.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
        assert_eq!(got, [v.to_vec()]);
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same panic as a segment's envelope is written, by the upkeep thread
/// and by the caller's own: the flush answers it, as every commit after it
/// does until the store is opened again, and what was committed is there.
#[test]
fn a_cipher_that_panics_as_a_segment_is_written_fails_the_flush() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for upkeep in [supdb::Upkeep::Inline, supdb::Upkeep::Background(1)] {
        let dir = common::scratch_name("panicky-segment");
        let away = std::sync::Arc::new(AtomicBool::new(false));
        let opts = || {
            let flag = away.clone();
            let c = StoreCipher::new(Gcm::new(&[63; 32]), move |key: &[u8; 32]| {
                Panicky(Gcm::new(key), flag.clone(), Away::UntilTold)
            });
            Options {
                upkeep,
                ..under_cipher(c)
            }
        };
        let mut db = Db::create(&dir, opts()).unwrap();
        for i in (0..100).rev() {
            db.put(&k(i), &v(i, 0));
        }
        db.commit().unwrap();
        away.store(true, Ordering::SeqCst);
        let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.flush()));
        away.store(false, Ordering::SeqCst);
        let answer = answer.unwrap_or_else(|_| panic!("{upkeep:?}: the call unwound"));
        let e = answer.expect_err("a flush of nothing written").to_string();
        assert!(e.contains("panicked"), "{upkeep:?}: {e}");
        db.put(&k(100), &v(100, 0));
        assert!(db.commit().is_err(), "{upkeep:?}: the failure is kept");
        db.crash();
        let db = Db::open(&dir, opts()).unwrap();
        for i in 0..100 {
            let mut got = Vec::new();
            db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
                .unwrap();
            assert_eq!(got, [v(i, 0)], "{upkeep:?}: key {i}");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Options under `c`, as `under` gives them for a cipher of its own.
fn under_cipher(c: StoreCipher) -> Options {
    Options {
        encryption: Encryption::Cipher(c),
        ..small()
    }
}

/// The store holds the values of round `r` or a later one.
fn holds_at_least(db: &Db, r: u32) {
    for i in 0..30 {
        let mut got = Vec::new();
        db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        let last = got.last().expect("a value");
        assert!((r..r + 8).any(|q| *last == v(i, q)), "key {i}");
    }
}

/// The store holds the values of round `r` and no later one.
fn holds_rounds(db: &Db, r: u32) {
    for i in 0..30 {
        let mut got = Vec::new();
        db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        assert_eq!(got.last(), Some(&v(i, r)), "key {i}");
    }
}

/// The store v0.1.0 made under a cipher (`tests/data/v0.1.0/files-cipher`,
/// under key 7), in a directory of the test's own.
fn v010_store(name: &str) -> PathBuf {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/v0.1.0/files-cipher/store");
    let dir = common::scratch_name(name);
    std::fs::create_dir_all(&dir).unwrap();
    for e in std::fs::read_dir(&fixture).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_file() && e.file_name() != "expected.txt" {
            std::fs::copy(e.path(), dir.join(e.file_name())).unwrap();
        }
    }
    assert_eq!(marker_bound(&dir).0, 2, "the premise: v0.1.0's marker");
    let logs: Vec<String> = dir_names(&dir)
        .into_iter()
        .filter(|n| n.starts_with("wal-"))
        .collect();
    assert_eq!(logs, ["wal-00000002"], "the premise: one log file");
    dir
}

/// Every key and value of the store in `dir`, opened under key `n`.
fn dumped(dir: &Path, n: u8) -> Vec<(Vec<u8>, Vec<u8>)> {
    let db = Db::open(dir, under(n)).unwrap();
    let mut out = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| out.push((k.to_vec(), v.to_vec()))),
    )
    .unwrap();
    out
}

/// A store v0.1.0 made is handed to another key only while it is closed:
/// the marker written names the first log file of this layout, and a
/// running v0.1.0, which holds the store's `LOCK`, would begin that file in
/// its own. Refused with nothing written while the lock is held, here by
/// the test in its place, and made once it is given up. A store of this
/// layout is handed on while it is open.
#[test]
fn a_rewrap_of_an_older_releases_store_waits_for_its_close() {
    let untouched = v010_store("rewrap-v010-whole");
    let want = dumped(&untouched, 7);
    assert!(!want.is_empty());
    let dir = v010_store("rewrap-v010");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("LOCK"))
        .unwrap();
    lock.lock().unwrap();
    let found = snapshot(&dir);
    let e = supdb::cipher_rewrap(&dir, &cipher(7), &cipher(9)).unwrap_err();
    assert_eq!(e.kind(), supdb::ErrorKind::Locked, "{e}");
    assert_eq!(snapshot(&dir), found, "a refused rewrap wrote");
    drop(lock);
    supdb::cipher_rewrap(&dir, &cipher(7), &cipher(9)).unwrap();
    assert_eq!(marker_bound(&dir), (3, 3));
    let db = Db::open(&dir, under(9)).unwrap();
    supdb::cipher_rewrap(&dir, &cipher(9), &cipher(8)).unwrap();
    drop(db);
    assert_eq!(dumped(&dir, 8), want);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&untouched);
}

/// The first log file of this layout is taken past every file v0.1.0 began
/// before it closed the store, one it began while the caller's key was
/// being asked to wrap the new marker included: by a rewrap and by an open.
/// Named as that file, the marker refused the store's own log at every open
/// after. v0.1.0's rotation and exit are made from inside the wrap.
#[test]
fn a_log_file_an_older_release_begins_under_the_wrap_is_below_the_bound() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let untouched = v010_store("bound-raced-whole");
    let want = dumped(&untouched, 7);
    for rewrap in [true, false] {
        let dir = v010_store(&format!("bound-raced-{rewrap}"));
        // The directory as it stood before the rotation.
        let log = std::fs::read(dir.join("wal-00000002")).unwrap();
        std::fs::remove_file(dir.join("wal-00000002")).unwrap();
        std::fs::write(dir.join("wal-00000001"), b"").unwrap();
        let (svc, to) = (Parked::new(7), Parked::new(9));
        let landed = std::sync::Arc::new(AtomicBool::new(false));
        let (d, l) = (dir.clone(), landed.clone());
        let seam = if rewrap { &to.at_wrap } else { &svc.at_wrap };
        *seam.lock().unwrap() = Some(Box::new(move || {
            std::fs::write(d.join("wal-00000002"), &log).unwrap();
            std::fs::remove_file(d.join("wal-00000001")).unwrap();
            l.store(true, Ordering::SeqCst);
        }));
        let key = if rewrap {
            supdb::cipher_rewrap(&dir, &svc.cipher(), &to.cipher()).unwrap();
            9
        } else {
            let opts = Options {
                encryption: Encryption::Cipher(svc.cipher()),
                ..small()
            };
            drop(Db::open(&dir, opts).expect("the open the rotation ran beside"));
            7
        };
        assert!(landed.load(Ordering::SeqCst), "premise: the rotation ran");
        assert_eq!(marker_bound(&dir), (3, 3), "rewrap {rewrap}");
        assert_eq!(dumped(&dir, key), want, "rewrap {rewrap}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    let _ = std::fs::remove_dir_all(&untouched);
}

/// A log file of v0.1.0's form at or past the first file of this layout
/// the marker names is refused: every file a store begins once its marker
/// is this layout's has a link, and an old one there is a file of another
/// history, which holds no link to be held to. The store v0.1.0 made
/// (`tests/data/v0.1.0/files-cipher`) is opened, which writes its marker
/// anew with the bound past its files; its old files still stand, and the
/// marker is then written with the bound at one of them, as a file of that
/// form put back past the bound would stand. Refused, as found; under the
/// bound the store had, it opens.
#[test]
fn a_log_of_the_old_form_past_the_bound_is_refused() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/v0.1.0/files-cipher/store");
    let dir = common::scratch_name("old-form-bound");
    std::fs::create_dir_all(&dir).unwrap();
    for e in std::fs::read_dir(&fixture).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_file() && e.file_name() != "expected.txt" {
            std::fs::copy(e.path(), dir.join(e.file_name())).unwrap();
        }
    }
    let opts = || Options {
        encryption: Encryption::Cipher(StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new).key_id(7)),
        ..common::defaults()
    };
    let m = std::fs::read(dir.join("supdb.cipher")).unwrap();
    assert_eq!(
        u32::from_le_bytes(m[8..12].try_into().unwrap()),
        2,
        "the premise: v0.1.0's marker"
    );
    drop(Db::open(&dir, opts()).unwrap());
    let m = std::fs::read(dir.join("supdb.cipher")).unwrap();
    assert_eq!(
        u32::from_le_bytes(m[8..12].try_into().unwrap()),
        3,
        "the marker written anew"
    );
    let bound = u64::from_le_bytes(m[40..48].try_into().unwrap());
    let old: Vec<u64> = dir_names(&dir)
        .iter()
        .filter(|n| n.starts_with("wal-"))
        .filter(|n| std::fs::read(dir.join(n)).unwrap().starts_with(b"SUPDBWE"))
        .map(|n| n[4..].parse().unwrap())
        .collect();
    let at = *old
        .iter()
        .max()
        .expect("the premise: a log file of v0.1.0's form stands");
    assert!(at < bound, "the premise: the old files are below the bound");
    // The marker with its bound at the old file, wrapped again under the
    // caller's key.
    let master = Gcm::new(&[7; 32]);
    let key = store_key_of(&dir, &master);
    let mut head = m[..48].to_vec();
    head[40..48].copy_from_slice(&at.to_le_bytes());
    let wrap = supdb::crypt::KeyWrap::wrap(&master, &key, &head).unwrap();
    let good = m.clone();
    std::fs::write(
        dir.join("supdb.cipher"),
        [head, (wrap.len() as u32).to_le_bytes().to_vec(), wrap].concat(),
    )
    .unwrap();
    let before = snapshot(&dir);
    std::fs::write(dir.join("supdb.cipher"), good).unwrap();
    let whole = snapshot(&dir);
    let open = || Db::open(&dir, opts());
    refused_as_found(
        "an old file past the bound",
        &dir,
        &whole,
        &before,
        &open,
        &open,
        "is a log file of v0.1.0's form",
    );
    restore(&dir, &whole);
    drop(Db::open(&dir, opts()).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log file with nothing in it but its header, after a power cut took the
/// unsynced frames of the file before it, holds a link to a history the cut
/// shortened. A store under a policy that holds its commits, synced never,
/// rotates its log with its frames written and unsynced; the cut takes every
/// frame of every file, which no sync covered. The newest file applies
/// nothing and is not held to its link, and the store goes on in it: begun
/// again after the history the walk ends at, so that the commit the store
/// makes there opens at the next open.
#[test]
fn a_bare_log_file_after_a_cut_is_begun_again_where_the_store_goes_on() {
    let dir = common::scratch_name("bare-after-cut");
    let opts = || Options {
        sync: supdb::SyncPolicy::Explicit,
        seal_rotates_wal: false,
        seal_bytes: 64 << 10,
        wal_hold_bytes: 4 << 10,
        recycle_wal: false,
        direct_ingest: false,
        ..under(16)
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    let logs = |dir: &Path| -> Vec<String> {
        dir_names(dir)
            .into_iter()
            .filter(|n| n.starts_with("wal-"))
            .collect()
    };
    let mut r = 1;
    while logs(&dir).len() < 2 && r < 1000 {
        for i in 0..20 {
            db.put(&k(i), &v(i, r));
        }
        db.commit().unwrap();
        r += 1;
    }
    let state = snapshot(&dir);
    let wals = logs(&dir);
    drop(db);
    assert!(wals.len() >= 2, "the premise: a rotation, {wals:?}");
    restore(&dir, &state);
    // The power cut: no sync covered a frame of any log file, and each is
    // left its header and its first page's. The newest's link names the
    // last record of the one before it, which the cut took.
    const BARE: u64 = 108 + 16;
    for w in &wals {
        assert!(
            std::fs::metadata(dir.join(w)).unwrap().len() >= BARE,
            "the premise: {w} is a sealed log"
        );
        std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join(w))
            .unwrap()
            .set_len(BARE)
            .unwrap();
    }
    let mut db = Db::open(&dir, opts()).unwrap_or_else(|e| panic!("the cut: {e}"));
    db.put(&k(0), &v(0, 9999));
    db.commit().unwrap();
    db.sync().unwrap();
    drop(db);
    let db = Db::open(&dir, opts()).unwrap_or_else(|e| panic!("after the commit there: {e}"));
    let mut got = Vec::new();
    db.read_all(&k(0), vf(&mut |x| got.push(x.to_vec())))
        .unwrap();
    assert_eq!(got.last(), Some(&v(0, 9999)));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a level-0 piece standing costs by the store's mode, measured
/// beside the figure the room divides a table's share by
/// (`piece_standing_bytes`): the allocator's bytes in use and the group's
/// kernel memory before and after 3,360 pieces are left standing over 56
/// partitions, a piece. Both are the process's and its group's, so it is
/// run alone and by name, and asserts nothing of them:
///
///     cargo test --profile checked --test cipher -- --ignored a_pieces_standing_cost_by_mode --nocapture
#[test]
#[ignore = "a measurement: run it alone, by name, with --ignored --nocapture"]
fn a_pieces_standing_cost_by_mode() {
    let _quiet = one_at_a_time();
    let census = |db: &Db, name: &str| {
        db.memory_census()
            .iter()
            .find(|(k, _)| k == name)
            .map_or(0, |(_, v)| *v)
    };
    let kmem = || -> i64 {
        let g = std::fs::read_to_string("/proc/self/cgroup").unwrap();
        let path = g
            .lines()
            .find_map(|l| {
                l.split(':')
                    .nth(1)
                    .filter(|c| *c == "memory")
                    .and(l.split(':').nth(2))
            })
            .unwrap()
            .to_string();
        std::fs::read_to_string(format!(
            "/sys/fs/cgroup/memory{path}/memory.kmem.usage_in_bytes"
        ))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
    };
    let heap = || -> i64 {
        // SAFETY: reads the allocator's own counts.
        let m = unsafe { libc::mallinfo2() };
        (m.uordblks + m.hblkhd) as i64
    };
    for (name, one, enc) in [
        ("plain", false, false),
        ("onefile", true, false),
        ("cipher", false, true),
        ("cipheronefile", true, true),
    ] {
        let dir = common::scratch_name(&format!("piece-cost-{name}"));
        let mut db = Db::create(
            &dir,
            Options {
                encryption: if enc {
                    Encryption::Cipher(cipher(23))
                } else {
                    Encryption::None
                },
                one_file: one,
                seal_bytes: 1 << 30,
                partition_bytes: Some(256 << 10),
                l0_trigger: 1 << 20,
                ..common::options()
            },
        )
        .unwrap();
        let key = |i: u32| format!("key-{i:08}").into_bytes();
        let val = vec![b'v'; 100];
        for i in 0..100_000u32 {
            db.append(&key(i), &val);
            if i % 1000 == 999 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let (parts, p0) = db.levels();
        let figure = census(&db, "room_piece_const_n");
        // SAFETY: gives back the allocator's free pages.
        unsafe { libc::malloc_trim(0) };
        let (h0, k0) = (heap(), kmem());
        for round in 0..60u32 {
            for i in (round % 97..100_000u32).step_by(97) {
                db.put(&key(i), &val);
            }
            db.commit().unwrap();
            db.seal().unwrap();
            db.settle().unwrap();
        }
        let (_, p1) = db.levels();
        unsafe { libc::malloc_trim(0) };
        let (h1, k1) = (heap(), kmem());
        let n = (p1 - p0) as i64;
        eprintln!(
            "piececost {name}: partitions {parts} pieces {n} heap {} B a piece, kmem {} B a piece, both {}, the room's figure {figure}",
            (h1 - h0) / n,
            (k1 - k0) / n,
            (h1 - h0 + k1 - k0) / n
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The room's figure for a piece standing is its store's mode's
/// (`piece_standing_bytes`): a directory or one file, in the clear or
/// under a cipher, each as it was counted.
#[test]
fn the_rooms_figure_for_a_piece_is_its_stores_modes() {
    for (name, one, enc, figure) in [
        ("plain", false, false, 6u64 << 10),
        ("onefile", true, false, 4 << 10),
        ("cipher", false, true, 12 << 10),
        ("cipheronefile", true, true, 9 << 10),
    ] {
        let dir = common::scratch_name(&format!("piece-figure-{name}"));
        let db = Db::create(
            &dir,
            Options {
                encryption: if enc {
                    Encryption::Cipher(cipher(29))
                } else {
                    Encryption::None
                },
                one_file: one,
                ..common::options()
            },
        )
        .unwrap();
        let got = db
            .memory_census()
            .iter()
            .find(|(k, _)| k == "room_piece_const_n")
            .map(|(_, v)| *v);
        assert_eq!(got, Some(figure), "{name}");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
