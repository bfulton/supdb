//! Stores of this release's formats, written by the engine at
//! `tests/data/v4/COMMIT` and opened by today's engine.
//!
//! `tests/data/v4/` holds seven stores (`make.sh` rebuilds them, `gen.rs` is
//! the program it runs). Four are of files (format 4) and in one file
//! (format 5), each closed clean and killed. Each holds partitions with their ordered
//! indexes and form files, both the compact and the stride form. A killed
//! one also holds a level-0 piece over them, log frames past the last seal
//! under a seal that never landed, and a run of ordered ingest its writer
//! was killed in with SIGKILL. `expected.txt` beside each says every key's
//! values and which batches of the run returned from their commit;
//! `segments.txt`, beside a store of files, says what each segment file
//! holds as the engine's reader read it when the store was made. The other
//! three, `runs-*`, hold a few keys and one history: a run of ordered ingest
//! with log frames after it, in each state an open meets such a run in.
//!
//! Each test opens a copy of a store, reads every key against what is
//! expected, holds the killed run to every commit that returned and the
//! one in flight to whole or absent, then writes, reopens and reads again.
//! `docs/layout.md` gives these files to the byte, and
//! `scripts/layout.py` reads them from that document alone.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use supdb::{Blob, Db, Options, VecBytes};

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

fn fixture_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/v4")
        .join(name)
}

fn expected(name: &str) -> Expected {
    let e = parse_expected(name);
    // The premise: the fixture says what the test holds it to.
    assert!(e.keys.len() > 500, "{} keys", e.keys.len());
    let acked = e.batches.iter().filter(|b| b.0).count();
    assert!(acked >= 1, "no batch of the run returned");
    assert!(
        e.batches[..acked].iter().all(|b| b.0) && e.batches[acked..].iter().all(|b| !b.0),
        "the returned batches, then the one in flight, last"
    );
    assert_eq!(
        e.batches.len() - acked,
        usize::from(name.ends_with("crashed")),
        "a batch in flight in a killed store alone"
    );
    e
}

fn parse_expected(name: &str) -> Expected {
    let text = std::fs::read_to_string(fixture_dir(name).join("expected.txt")).unwrap();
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
    assert_eq!(e.cipher, 0, "a store in the clear");
    e
}

/// A copy of the fixture's store, since an open writes to it.
fn copy(name: &str) -> PathBuf {
    copy_as(name, name)
}

/// `copy` to a directory named for `test`, for a second test of one store.
fn copy_as(name: &str, test: &str) -> PathBuf {
    let d = common::scratch(&format!("v4-{test}"));
    for f in std::fs::read_dir(fixture_dir(name).join("store")).unwrap() {
        let f = f.unwrap();
        std::fs::copy(f.path(), d.join(f.file_name())).unwrap();
    }
    d
}

fn options(one_file: bool) -> Options {
    Options {
        one_file,
        ..common::options()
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

/// The store's premise as the names of its directory show it, and the
/// version its manifest slots record in their magic.
fn premise(dir: &Path, one_file: bool, crashed: bool) {
    let names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let has = |p: &str| names.iter().any(|f| f.starts_with(p));
    let count = |p: &str| names.iter().filter(|f| f.starts_with(p)).count();
    assert!(has("wal-"), "no log: {names:?}");
    for slot in ["manifest", "manifest.alt"] {
        let b = std::fs::read(dir.join(slot)).unwrap();
        assert_eq!(&b[..9], b"SUPDBMAN\x04", "{slot}: a version-4 slot");
    }
    assert_eq!(
        names
            .iter()
            .any(|f| f.starts_with("direct-") && f.ends_with(".tmp")),
        crashed,
        "the run's file in a killed store alone: {names:?}"
    );
    if one_file {
        assert!(has("store.one"), "{names:?}");
        assert!(!has("par-") && !has("ord-") && !has("zpg-"), "{names:?}");
    } else {
        // Partitions with their ordered indexes and form files, and a
        // level-0 piece over them where the store was killed.
        assert!(count("par-") >= 2, "{names:?}");
        assert!(count("ord-") >= count("par-"), "{names:?}");
        assert!(has("zpg-"), "{names:?}");
        assert_eq!(has("pcs-"), crashed, "{names:?}");
        let zpg: Vec<Vec<u8>> = names
            .iter()
            .filter(|f| f.starts_with("zpg-"))
            .map(|f| std::fs::read(dir.join(f)).unwrap())
            .collect();
        let holds = |b: &[u8], m: &[u8]| b.windows(m.len()).any(|w| w == m);
        assert!(zpg.iter().any(|b| holds(b, b"SUPDZPG2")), "a compact form");
        if crashed {
            assert!(zpg.iter().any(|b| holds(b, b"SUPDZST1")), "a stride form");
        }
    }
}

/// A segment as `segments.txt` lists it: its file, its count of keys and
/// the pairs a scan hands over.
type Listed = (String, usize, Vec<(Vec<u8>, Vec<u8>)>);

/// Each segment file of a store of files read whole by the engine's
/// reader, against what `segments.txt` says it held when it was written:
/// its count of keys and every pair a scan hands over.
fn segments_read_as_written(fixture: &str) {
    let text = std::fs::read_to_string(fixture_dir(fixture).join("segments.txt")).unwrap();
    let mut want: Vec<Listed> = Vec::new();
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let w: Vec<&str> = line.split(' ').collect();
        match w[0] {
            "seg" => want.push((w[1].to_string(), w[2].parse().unwrap(), Vec::new())),
            "kv" => want.last_mut().unwrap().2.push((unhex(w[1]), unhex(w[2]))),
            "unread" => assert!(w[1].starts_with("direct-"), "{line}"),
            s => panic!("a line of {s}"),
        }
    }
    assert!(want.len() >= 2, "premise: segments listed");
    for (name, keys, pairs) in want {
        let bytes = std::fs::read(fixture_dir(fixture).join("store").join(&name)).unwrap();
        let b = Blob::open(VecBytes(bytes)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(b.keys(), keys, "{name}: its keys");
        let mut got = Vec::new();
        b.scan(b"", usize::MAX, |k, v| got.push((k.to_vec(), v.to_vec())))
            .unwrap();
        assert_eq!(got, pairs, "{name}: its pairs");
    }
}

/// The store read under each check of its key sections (`KeyCheck`): its
/// segments' ordered indexes carry no facts, and under `AtFirstRead` its
/// level-0 pieces are opened verified and their facts written back.
fn reads_the_v4_store(name: &str, one_file: bool) {
    for check in [
        supdb::KeyCheck::AtOpen,
        supdb::KeyCheck::AtFirstRead,
        supdb::KeyCheck::Never,
    ] {
        reads_the_v4_store_under(name, one_file, check);
    }
}

fn reads_the_v4_store_under(fixture: &str, one_file: bool, check: supdb::KeyCheck) {
    let e = expected(fixture);
    let d = copy(fixture);
    let name = &format!("{fixture} under {check:?}");
    premise(&d, one_file, fixture.ends_with("crashed"));
    let opts = || Options {
        key_check: check,
        ..options(one_file)
    };

    let mut db = Db::open(&d, opts()).unwrap_or_else(|err| panic!("{name}: open: {err}"));
    let mut want = e.keys.clone();
    // A clean store has no batch in flight, and its last batch returned.
    let none: Batch = (false, Vec::new());
    let (flight, acked) = match e.batches.split_last().unwrap() {
        (last, _) if last.0 => (&none, e.batches.as_slice()),
        split => split,
    };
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
    writes.push((acked[0].1[0].0.clone(), Some(b"today-run".to_vec())));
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

#[test]
fn a_clean_store_of_files_reads_and_writes() {
    reads_the_v4_store("files-clean", false);
}

#[test]
fn a_killed_store_of_files_reads_and_writes() {
    reads_the_v4_store("files-crashed", false);
}

#[test]
fn a_clean_store_in_one_file_reads_and_writes() {
    reads_the_v4_store("onefile-clean", true);
}

#[test]
fn a_killed_store_in_one_file_reads_and_writes() {
    reads_the_v4_store("onefile-crashed", true);
}

/// One history, of a run of ordered ingest and log frames after it that
/// delete a key of the run and add to another, in the three states an open
/// meets it in: the run under its temporary name, its segment named by the
/// slot with no range noted, and the range noted. Each is read once and in
/// order.
#[test]
fn a_run_with_log_frames_after_it_reads_the_same_in_each_state() {
    for (name, tmp, named, noted) in [
        ("runs-unread", true, false, false),
        ("runs-named", true, true, false),
        ("runs-noted", false, true, true),
    ] {
        let want = parse_expected(name).keys;
        assert_eq!(want.len(), 9, "{name}: the keys of the history");
        let d = copy(name);
        let names = |p: &str| {
            std::fs::read_dir(&d)
                .unwrap()
                .map(|e| e.unwrap())
                .filter(|e| e.file_name().to_string_lossy().starts_with(p))
                .filter(|e| e.metadata().unwrap().len() > 0)
                .count()
        };
        // The premise: the state the fixture is named for.
        assert_eq!(names("direct-"), usize::from(tmp), "{name}: the run's file");
        assert_eq!(names("seg-"), usize::from(named), "{name}: its segment");
        assert_eq!(names("cov-"), usize::from(noted), "{name}: its range");
        let db = Db::open(&d, options(false)).unwrap_or_else(|e| panic!("{name}: open: {e}"));
        hold_to(&db, &want, &format!("{name}: opened"));
        db.close().unwrap();
        let db = Db::open(&d, options(false)).unwrap_or_else(|e| panic!("{name}: reopen: {e}"));
        hold_to(&db, &want, &format!("{name}: reopened"));
        db.close().unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
}

#[test]
fn a_clean_store_of_files_segments_read_as_written() {
    segments_read_as_written("files-clean");
}

#[test]
fn a_killed_store_of_files_segments_read_as_written() {
    segments_read_as_written("files-crashed");
}

/// The superblock's checksum (`docs/layout.md`, 1.1): FNV-1a over the
/// slot's first 136 bytes, under the multiplier the format gives.
fn superblock_sum(slot: &[u8]) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in &slot[..136] {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_1000_0000_01B3);
    }
    h
}

/// The timestamp of each superblock slot (field 2) set to `ts`, and each
/// slot's checksum made again over it.
fn with_timestamp(mut seg: Vec<u8>, ts: u64) -> Vec<u8> {
    for slot in [0usize, 512] {
        seg[slot + 16..slot + 24].copy_from_slice(&ts.to_le_bytes());
        let sum = superblock_sum(&seg[slot..slot + 144]);
        seg[slot + 136..slot + 144].copy_from_slice(&sum.to_le_bytes());
    }
    seg
}

/// The bytes the document gives for a creation's slot (section 3.3) are the
/// ones a creation writes.
#[test]
fn a_creations_slot_is_the_one_the_document_prints() {
    let doc = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/layout.md");
    let doc = std::fs::read_to_string(doc).unwrap();
    let from = doc.find("A creation's slot in a store of files").unwrap();
    let block = doc[from..].split("```").nth(1).unwrap();
    let mut want = Vec::new();
    for w in block.split_whitespace().filter(|&w| w != "|") {
        let (b, n) = w.split_once('×').unwrap_or((w, "1"));
        let b = u8::from_str_radix(b, 16).unwrap();
        want.extend(std::iter::repeat_n(b, n.parse().unwrap()));
    }
    assert_eq!(want.len(), 53, "the premise, the slot whole");
    let d = common::scratch_name("v4-creation");
    let db = Db::create(&d, options(false)).unwrap();
    let got = std::fs::read(d.join("manifest")).unwrap();
    assert_eq!(got, want);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store this tree writes, as it stands after a commit with the store
/// still open, read by `scripts/layout.py`, which is written from the
/// document alone. The slot says a log stands, a block too long for
/// checksums a chunk has an entry under its own, and the run of ordered
/// ingest has the word that a sync of it returned.
#[cfg(all(target_os = "linux", feature = "testing", not(supdb_emulated)))]
fn reads_by_the_document(one_file: bool) {
    use std::fmt::Write;
    let top = common::scratch(if one_file { "doc-onefile" } else { "doc-files" });
    let d = top.join("live");
    let mut db = Db::create(
        &d,
        Options {
            one_file,
            direct_ingest: true,
            direct_puts: true,
            zpages: supdb::ZPages::Always,
            zpages_min_bytes: 0,
            ..Options::default()
        },
    )
    .unwrap();
    let mut want = Values::new();
    let mut r = 7u64;
    for i in 0..600u32 {
        // One value past what a row of checksums a chunk covers.
        let len = if i == 300 { 200_000 } else { 700 };
        let v: Vec<u8> = (0..len)
            .map(|_| {
                r = r.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
                (r >> 33) as u8
            })
            .collect();
        // Out of order, so that no run takes them.
        let k = format!("key-{:05}", i * 7919 % 600).into_bytes();
        db.append(&k, &v);
        want.entry(k).or_default().push(v);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.append(b"key-00001", b"log");
    db.delete(b"key-00002");
    db.commit().unwrap();
    // In a seal that has not landed: the log's records are the log's still,
    // and the live table is empty for a run to begin.
    db.hold_seal_landing(true);
    db.seal().unwrap();
    want.get_mut(&b"key-00001"[..])
        .unwrap()
        .push(b"log".to_vec());
    want.remove(&b"key-00002"[..]);
    let mut text = String::from("cipher 0\n");
    let hex = |b: &[u8]| b.iter().fold(String::new(), |s, b| format!("{s}{b:02x}"));
    for (k, vs) in &want {
        let vs: Vec<String> = vs.iter().map(|v| hex(v)).collect();
        writeln!(text, "key {} {}", hex(k), vs.join(" ")).unwrap();
    }
    for b in 0..4 {
        write!(text, "batch {b} acked").unwrap();
        for j in 0..6 {
            let (k, v) = (format!("run-{b}-{j}"), format!("v{b}.{j}"));
            db.append(k.as_bytes(), v.as_bytes());
            write!(text, " {}={}", hex(k.as_bytes()), hex(v.as_bytes())).unwrap();
        }
        text.push('\n');
        db.commit().unwrap();
    }
    let at = top.join("store");
    std::fs::create_dir(&at).unwrap();
    let mut said = 0;
    for f in std::fs::read_dir(&d).unwrap() {
        let f = f.unwrap();
        std::fs::copy(f.path(), at.join(f.file_name())).unwrap();
        if f.file_name().to_string_lossy().starts_with("direct-") {
            let run = std::fs::read(f.path()).unwrap();
            said += usize::from(run.len() > 2584 && run[2560..2584] != [0; 24]);
        }
    }
    db.hold_seal_landing(false);
    drop(db);
    assert_eq!(said, 1, "the premise, a run that says a sync returned");
    std::fs::write(top.join("expected.txt"), text).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/layout.py");
    let out = std::process::Command::new("python3")
        .args([&script, &top])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let sums = said
        .lines()
        .find_map(|l| l.strip_suffix(" block entries under their own checksums"))
        .unwrap();
    assert_ne!(sums, "layout: 0", "the premise, an entry with a checksum");
    assert!(said.contains(", 4 batches, commit at"), "{said}");
    assert!(said.contains("log: 1 batches at or past covered"), "{said}");
    let _ = std::fs::remove_dir_all(&top);
}

#[test]
#[cfg(all(target_os = "linux", feature = "testing", not(supdb_emulated)))]
fn a_store_of_files_written_today_reads_by_the_document() {
    reads_by_the_document(false);
}

#[test]
#[cfg(all(target_os = "linux", feature = "testing", not(supdb_emulated)))]
fn a_store_in_one_file_written_today_reads_by_the_document() {
    reads_by_the_document(true);
}

/// A run of ordered ingest that landed in a store in one file is a segment
/// that stays a file of the directory and has no row in the table of places
/// (section 3.4), read by the document's reader.
#[test]
#[cfg(all(target_os = "linux", feature = "testing", not(supdb_emulated)))]
fn a_run_that_landed_in_a_store_in_one_file_reads_by_the_document() {
    use std::fmt::Write;
    let top = common::scratch("doc-landed");
    let d = top.join("store");
    let mut db = Db::create(
        &d,
        Options {
            one_file: true,
            direct_ingest: true,
            ..Options::default()
        },
    )
    .unwrap();
    let hex = |b: &[u8]| b.iter().fold(String::new(), |s, b| format!("{s}{b:02x}"));
    let mut text = String::from("cipher 0\n");
    for i in 0..600u32 {
        let (k, v) = (format!("key-{i:05}"), format!("value-{i}").repeat(20));
        db.append(k.as_bytes(), v.as_bytes());
        if i % 100 == 99 {
            db.commit().unwrap();
        }
        writeln!(text, "key {} {}", hex(k.as_bytes()), hex(v.as_bytes())).unwrap();
    }
    db.flush().unwrap();
    db.close().unwrap();
    let segments = std::fs::read_dir(&d)
        .unwrap()
        .filter(|f| f.as_ref().unwrap().path().extension() == Some("sup".as_ref()))
        .count();
    assert!(segments > 0, "the premise, a segment in the directory");
    std::fs::write(top.join("expected.txt"), text).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/layout.py");
    let out = std::process::Command::new("python3")
        .args([&script, &top])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&top);
}

/// Today's seal held to the segment it wrote when `tests/data/v4/seal.sup`
/// was checked in, byte for byte but for the superblock's clock, which is
/// read against the seal's own time and then carried over. The store's
/// own writer, under a seed the options fix (`Options::hash_seed`): the
/// keys and values of `files-clean`, and deletes of keys it does not hold,
/// sealed into one segment of a new store. `SUPDB_V4_SEAL_WRITE=1` writes
/// the file again where a change of the format is meant.
#[test]
fn todays_seal_writes_the_checked_in_segment_byte_for_byte() {
    let e = expected("files-clean");
    let d = common::scratch_name("v4-seal");
    let opts = Options {
        hash_seed: Some([0x5eed_0004, 0x5eed_0005]),
        direct_ingest: false,
        l0_trigger: 1000,
        seal_bytes: 64 << 20,
        zpages: supdb::ZPages::Off,
        ..common::defaults()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for (k, vs) in &e.keys {
        for v in vs {
            db.append(k, v);
        }
    }
    for i in 0..40u32 {
        db.delete(format!("gone:{i:03}").as_bytes());
    }
    db.commit().unwrap();
    let from = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    db.seal().unwrap();
    db.settle().unwrap();
    let to = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let segs: Vec<PathBuf> = std::fs::read_dir(&d)
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "sup"))
        .collect();
    assert_eq!(segs.len(), 1, "premise: one segment: {segs:?}");
    let got = std::fs::read(&segs[0]).unwrap();
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
    let ts = u64::from_le_bytes(got[16..24].try_into().unwrap());
    assert!(
        (from..=to).contains(&ts),
        "the clock: {ts} outside {from}..={to}"
    );
    let path = fixture_dir("seal.sup");
    if std::env::var_os("SUPDB_V4_SEAL_WRITE").is_some() {
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read(&path).unwrap();
    let kept = u64::from_le_bytes(want[16..24].try_into().unwrap());
    let got = with_timestamp(got, kept);
    assert_eq!(got.len(), want.len(), "the segment's length");
    if let Some(at) = (0..got.len()).find(|&i| got[i] != want[i]) {
        panic!("the segment differs from the checked-in one first at byte {at}");
    }
    // The premise: what is held holds every key and every tombstone.
    let b = Blob::open(VecBytes(want)).unwrap();
    assert_eq!(b.keys(), e.keys.len() + 40);
}

/// The rows of a plain slot's table of places (docs/layout.md 3.4), each as
/// its name, base, length and the offset of its `head_crc`, and the offset of
/// the table, which a slot of a store of files has not.
fn places(slot: &[u8]) -> (usize, Vec<(String, u64, u64, usize)>) {
    let four = |at: usize| u32::from_le_bytes(slot[at..at + 4].try_into().unwrap()) as usize;
    let eight = |at: usize| u64::from_le_bytes(slot[at..at + 8].try_into().unwrap());
    let table = 25 + four(17);
    if slot.get(table..table + 8) != Some(b"SUPDBEX4") {
        return (table, Vec::new());
    }
    let mut at = table + 28;
    let rows = (0..four(table + 24)).map(|_| {
        let n = four(at);
        let name = String::from_utf8(slot[at + 4..at + 4 + n].to_vec()).unwrap();
        at += 4 + n + 20;
        (name, eight(at - 20), eight(at - 12), at - 4)
    });
    (table, rows.collect())
}

/// `field` of `d`'s files, which section 10 of docs/layout.md calls ignored,
/// set to what no writer writes, under checksums made again; the bytes set.
fn set_ignored(d: &Path, file: &str, field: &str) -> usize {
    let mut set = 0;
    let slots = ["manifest", "manifest.alt"].map(|n| d.join(n));
    let slots = slots.iter().filter(|p| p.exists());
    let rows = || {
        slots
            .clone()
            .flat_map(|p| places(&std::fs::read(p).unwrap()).1)
    };
    if file == "manifest" {
        for path in slots {
            let mut b = std::fs::read(path).unwrap();
            let (mut table, rows) = places(&b);
            let has_table = !rows.is_empty();
            let four = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
            match field {
                "Body bytes past `checks`, inside `body_len`" => {
                    b.splice(table..table, *b"later");
                    table += 5;
                    b[17..21].copy_from_slice(&(table as u32 - 25).to_le_bytes());
                    set += 5;
                }
                "`checks` bits 2-31" => {
                    let checks = four(&b, table - 4) | !3;
                    b[table - 4..table].copy_from_slice(&checks.to_le_bytes());
                    set += 4;
                }
                "Bytes past the image (or past the table)" => {
                    let end = if has_table {
                        table + 16 + four(&b, table + 8) as usize
                    } else {
                        table
                    };
                    b.truncate(end);
                    b.extend_from_slice(&[0xa5; 100]);
                    set += 100;
                }
                "Table `end`" if has_table => {
                    b[table + 16..table + 24].copy_from_slice(&u64::MAX.to_le_bytes());
                    set += 8;
                }
                "Table bytes past the last row, inside `tbody_len`" if has_table => {
                    let n = four(&b, table + 8) as usize;
                    b.splice(table + 16 + n..table + 16 + n, *b"later");
                    b[table + 8..table + 12].copy_from_slice(&(n as u32 + 5).to_le_bytes());
                    set += 5;
                }
                "`head_crc` of an `ord-` or `zpg-` row" => {
                    for (name, _, _, at) in rows {
                        if name.starts_with("ord-") || name.starts_with("zpg-") {
                            b[at] ^= 0xa5;
                            set += 1;
                        }
                    }
                }
                _ => assert!(!has_table, "section 10 has a row no test sets: {field}"),
            }
            let seq = common::crc32c_from(0, &b[9..17]);
            let body = common::crc32c_from(seq, &b[25..table]);
            b[21..25].copy_from_slice(&body.to_le_bytes());
            if has_table {
                let n = four(&b, table + 8) as usize;
                let sum = common::crc32c_from(seq, &b[table + 16..table + 16 + n]);
                b[table + 12..table + 16].copy_from_slice(&sum.to_le_bytes());
            }
            std::fs::write(path, &b).unwrap();
        }
        return set;
    }
    let path = d.join(file);
    let Ok(mut b) = std::fs::read(&path) else {
        return 0;
    };
    match (file, field) {
        ("LOCK", "Whole file") => {
            b = vec![0xa5; 10];
            set = 10;
        }
        ("store.one", "`version` (offset 8)") => {
            b[8] = 9;
            let sum = common::crc32c_from(0, &b[..12]);
            b[12..16].copy_from_slice(&sum.to_le_bytes());
            set = 4;
        }
        ("store.one", "Bytes 16..1 MiB") => {
            b[16..1 << 20].fill(0xa5);
            set = (1 << 20) - 16;
        }
        ("store.one", "Room past an extent's `len`; free space") => {
            let mut held: Vec<(u64, u64)> = rows().map(|(_, at, n, _)| (at, at + n)).collect();
            held.sort_unstable();
            held.push((b.len() as u64, u64::MAX));
            let mut at = 1 << 20;
            for (from, to) in held {
                if at < from {
                    b[at as usize..from as usize].fill(0xa5);
                    set += (from - at) as usize;
                }
                at = at.max(to);
            }
        }
        _ => panic!("section 10 has a row no test sets: {file}, {field}"),
    }
    std::fs::write(&path, &b).unwrap();
    set
}

/// Every field of a slot, of the data file and of `LOCK` that section 10 of
/// docs/layout.md calls ignored, set in a written store of files and in one of
/// one file: the store opens and holds every key.
#[test]
fn a_stores_ignored_fields_are_read_by_nobody() {
    let doc = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/layout.md");
    let doc = std::fs::read_to_string(doc).unwrap();
    let from = doc.find("## 10. Spare fields").unwrap();
    let rows = doc[from..].lines().take_while(|l| !l.starts_with("## 11"));
    let mut seen = 0;
    for row in rows {
        let c: Vec<&str> = row.split('|').map(str::trim).collect();
        let [_, file, field, _, rule, _] = c[..] else {
            continue;
        };
        let file = file.trim_matches('`');
        if !rule.starts_with("ignored") || !["manifest", "store.one", "LOCK"].contains(&file) {
            continue;
        }
        let mut set = 0;
        for (name, one_file) in [("files-clean", false), ("onefile-clean", true)] {
            let e = expected(name);
            let d = copy_as(name, "spare");
            set += set_ignored(&d, file, field);
            let what = format!("{file}, {field}, {name}");
            let db = Db::open(&d, options(one_file)).unwrap_or_else(|e| panic!("{what}: {e}"));
            let mut want = e.keys.clone();
            for (_, kvs) in e.batches {
                want.extend(kvs.into_iter().map(|(k, v)| (k, vec![v])));
            }
            hold_to(&db, &want, &what);
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
        assert!(set > 0, "{file}, {field}: neither store has it");
        seen += 1;
    }
    assert!(seen >= 10, "the premise, section 10's rows: {seen}");
}
