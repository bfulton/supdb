//! The read-only readers held to a file written by someone who can
//! compute a checksum. A segment's key section carries a row of CRC32C
//! words over its pieces, which stops an accident and not an author: the
//! damage tests flip a byte and the row refuses the file before any deeper
//! check runs, so what the parsers do with bytes that are wrong and
//! checksummed right is something no test had asked.
//!
//! Here a segment's key section is changed and its row computed again, so
//! the open's verification passes, and every reader is run over the result:
//! each must answer with an error or with some answer, and never panic,
//! and never run without end. What it answers is not held to anything: a
//! forged index is an index of something else.
//!
//! And a store's log, by the open that finds it, which reads one record by
//! record into the live table and a long one where it lies, on threads that
//! each look for a batch to begin at: records no writer writes, in batches
//! that check, and values made of a log's own frames.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use supdb::bytes::{Bytes, SliceBytes};
use supdb::flatindex;
use supdb::{Blob, Db, Options, SegmentOptions, SegmentWriter, SparseBlob, SyncPolicy};

mod common;
use common::{crc32c_from, kv, vf};

fn splitmix(s: &mut u64) -> u64 {
    *s = s.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *s;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// A source that copies, so the readers that own their sections are run as
/// well as the ones that borrow them.
struct Copying(Vec<u8>);

impl Bytes for Copying {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        SliceBytes(&self.0).read_at(off, dst)
    }
}

/// A segment of a few hundred keys in every shape a record takes: values
/// inline and in blocks, runs of one and of many, fixed width and not, an
/// empty value, a key of every length up to a few dozen bytes.
fn segment(seed: u64) -> (Vec<u8>, Vec<Vec<u8>>) {
    let dir = common::scratch(&format!("forged-{seed}"));
    let path = dir.join("seg.sup");
    let mut r = seed;
    let mut keys: Vec<Vec<u8>> = (0..400)
        .map(|i| {
            let pad = (splitmix(&mut r) % 24) as usize;
            format!("k{i:05}{}", "x".repeat(pad)).into_bytes()
        })
        .collect();
    keys.sort();
    keys.dedup();
    let opts = SegmentOptions {
        block_size: 4096,
        checksums: true,
        ..SegmentOptions::default()
    };
    let mut w = SegmentWriter::create(&path, &opts).unwrap();
    w.set_inline_max(64);
    for k in &keys {
        w.begin(k).unwrap();
        let n = match splitmix(&mut r) % 10 {
            0 => 0,
            1 => 40,
            _ => 1 + (splitmix(&mut r) % 3) as usize,
        };
        for _ in 0..n {
            let len = match splitmix(&mut r) % 20 {
                0 => 3000,
                1 => 0,
                _ => 8 + (splitmix(&mut r) % 120) as usize,
            };
            let v: Vec<u8> = (0..len).map(|_| splitmix(&mut r) as u8).collect();
            w.value(&v);
        }
        w.end().unwrap();
    }
    w.finish(1).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    (bytes, keys)
}

/// Every reader over `bytes`, to its end: the open, every key it was
/// written with and some it was not, the walks by rank, the scans and the
/// counts, through a source that lends and one that copies, and the sparse
/// reader's plans. Nothing is asked of the answers.
fn read_everything(bytes: &[u8], keys: &[Vec<u8>], seed: u64) {
    let mut r = seed;
    let probes: Vec<Vec<u8>> = keys
        .iter()
        .cloned()
        .chain((0..40).map(|_| {
            let n = (splitmix(&mut r) % 20) as usize;
            (0..n).map(|_| splitmix(&mut r) as u8).collect()
        }))
        .chain([Vec::new(), vec![0xff; 40]])
        .collect();
    fn run<B: Bytes>(blob: &Blob<B>, probes: &[Vec<u8>]) {
        let mut sink = 0u64;
        let n = blob.keys().min(100_000);
        for k in probes {
            let _ = blob.read_all(k, vf(&mut |v| sink += v.len() as u64));
            let _ = blob.count(k);
            let rank = blob.seek(k);
            let _ = blob.key_at(rank);
            let _ = blob.scan_at(rank, 8, kv(&mut |k, v| sink += (k.len() + v.len()) as u64));
        }
        for rank in (0..n).step_by(7) {
            let _ = blob.key_at(rank);
            if let Some((_, exts)) = blob.exts_at(rank) {
                sink += exts.len() as u64;
            }
            let _ = blob.values_at(rank, vf(&mut |v| sink += v.len() as u64));
        }
        let _ = blob.scan_at(0, n, kv(&mut |k, v| sink += (k.len() + v.len()) as u64));
        let mut seen = 0usize;
        let _ = blob.scan_counts(b"", 100_000, |_k: &[u8], c: u64| {
            sink += c;
            seen += 1;
            seen < 100_000
        });
        std::hint::black_box(sink);
    }
    if let Ok(blob) = Blob::open(SliceBytes(bytes)) {
        run(&blob, &probes);
    }
    if let Ok(blob) = Blob::open(Copying(bytes.to_vec())) {
        run(&blob, &probes);
    }
    if let Ok(sparse) = SparseBlob::open(SliceBytes(bytes)) {
        let mut sink = 0u64;
        let _ = sparse.keys();
        for k in probes.iter().take(60) {
            sink += sparse.dictionary_plan(k, None).len() as u64;
            sink += sparse
                .dictionary_plan_records(k, None)
                .map_or(0, |p| p.len() as u64);
        }
        let mut seen = 0usize;
        let _ = sparse.dictionary_counts(b"", None, |_k: &[u8], c: u64| {
            sink += c;
            seen += 1;
            seen < 100_000
        });
        std::hint::black_box(sink);
    }
}

/// `seed`'s forgery of `pristine`: a few bytes of the key section changed,
/// a byte or a whole word, and the section's row computed again over what
/// it holds now.
fn forge(pristine: &[u8], seed: u64) -> Option<Vec<u8>> {
    let blob = Blob::open(SliceBytes(pristine)).ok()?;
    let facts = blob.z_source_facts()?;
    let (base, len) = (facts.key_off as usize, facts.crc_off as usize);
    let mut bytes = pristine.to_vec();
    let mut r = seed ^ 0x5eed;
    for _ in 0..1 + splitmix(&mut r) % 3 {
        // Half the changes in the header's words, where a field read
        // wrong sends every reader somewhere else; half anywhere.
        let at = if splitmix(&mut r).is_multiple_of(2) {
            (splitmix(&mut r) % 192) as usize
        } else {
            (splitmix(&mut r) % len as u64) as usize
        };
        match splitmix(&mut r) % 4 {
            0 => bytes[base + at] ^= 1 << (splitmix(&mut r) % 8),
            1 => bytes[base + at] = splitmix(&mut r) as u8,
            2 => bytes[base + at] = 0xff,
            _ => {
                let word = splitmix(&mut r).to_le_bytes();
                let end = (at + 8).min(len);
                bytes[base + at..base + end].copy_from_slice(&word[..end - at]);
            }
        }
    }
    let row = flatindex::checksum_row(
        &bytes[base..base + len],
        flatindex::PIECE_SHIFT,
        base as u64,
    );
    bytes[base + len..base + len + row.len()].copy_from_slice(&row);
    Some(bytes)
}

/// Every forgery of a range of seeds read to its end by every reader, each
/// on a thread of its own with a clock on it: a panic and a read that does
/// not return are the two failures, named by the seed.
#[test]
fn a_key_section_forged_under_a_valid_row_panics_and_stalls_no_reader() {
    let from: u64 = std::env::var("FORGED_FROM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let to: u64 = std::env::var("FORGED_TO")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(from + 400);
    let (pristine, keys) = segment(7);
    read_everything(&pristine, &keys, 0);
    let (mut opened, mut bad) = (0u64, Vec::new());
    for seed in from..to {
        let Some(bytes) = forge(&pristine, seed) else {
            panic!("the pristine segment has no row to forge");
        };
        if Blob::open(SliceBytes(&bytes)).is_ok() {
            opened += 1;
        }
        let keys = keys.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::Builder::new()
            .name(format!("forged-{seed}"))
            .spawn(move || {
                let r = std::panic::catch_unwind(|| read_everything(&bytes, &keys, seed));
                let _ = tx.send(r.is_ok());
            })
            .unwrap();
        match rx.recv_timeout(std::time::Duration::from_secs(60)) {
            Ok(true) => {
                let _ = t.join();
            }
            Ok(false) => bad.push(format!("seed {seed}: a reader panicked")),
            Err(_) => {
                bad.push(format!("seed {seed}: a reader did not return"));
                break;
            }
        }
    }
    eprintln!(
        "forged {from}..{to}: {opened} opened under their rows, {} failures",
        bad.len()
    );
    for b in &bad {
        eprintln!("FAIL: {b}");
    }
    // A forgery that never opens is a test of the open alone.
    assert!(opened > (to - from) / 4, "{opened} forgeries opened");
    assert!(bad.is_empty(), "{} forgeries broke a reader", bad.len());
}

/// What every key of a store holds.
type Held = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

fn held(db: &Db) -> Held {
    let mut all = Held::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| all.entry(k.to_vec()).or_default().push(v.to_vec())),
    )
    .unwrap();
    all
}

/// A store of files whose every batch goes through its log, and which seals
/// no table by itself.
fn logged() -> Options {
    Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        seal_bytes: 1 << 30,
        direct_ingest: false,
        one_file: false,
        ..common::options()
    }
}

/// The two ways an open takes a log: served where it lies, whatever its
/// size, and laid in the live table.
fn both_ways() -> [(&'static str, Options); 2] {
    let served = Options {
        found_log_bytes: 0,
        ..logged()
    };
    [("served", served), ("laid", common::laid(logged()))]
}

/// The killed store's one log that holds a record, and its id.
fn log_of(d: &Path) -> (PathBuf, u64) {
    let logs = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path());
    let named = |p: &PathBuf| -> Option<u64> {
        let name = p.file_name()?.to_str()?;
        name.strip_prefix("wal-")?.parse().ok()
    };
    logs.filter_map(|p| named(&p).map(|id| (p, id)))
        .max_by_key(|(_, id)| *id)
        .expect("a log")
}

/// The seed of the log file `id` (`docs/layout.md`, 5.3).
fn log_seed(id: u64) -> u32 {
    splitmix(&mut { id }) as u32
}

fn frame(crc: u32, body: &[u8]) -> Vec<u8> {
    [&(body.len() as u32).to_le_bytes(), &crc.to_le_bytes(), body].concat()
}

/// A put's frame.
fn log_put(seq: u64, key: &[u8], value: &[u8]) -> Vec<u8> {
    let mut body = seq.to_le_bytes().to_vec();
    body.push(0);
    let mut n = key.len();
    while n >= 0x80 {
        body.push(n as u8 | 0x80);
        n >>= 7;
    }
    body.push(n as u8);
    frame(0, &[&body[..], key, value].concat())
}

/// The commit frame of the log file `id` over the frames `batch`.
fn log_commit(id: u64, seq: u64, batch: &[u8]) -> Vec<u8> {
    let sum = crc32c_from(0, batch) ^ log_seed(id);
    let body = [&seq.to_le_bytes()[..], &[2], &sum.to_le_bytes()].concat();
    frame(crc32c_from(0, &body) ^ log_seed(id), &body)
}

/// The paged file of the log `id` that holds `frames` behind `head`, what
/// its writer wrote before the first frame.
fn paged(id: u64, head: &[u8], mut frames: &[u8]) -> Vec<u8> {
    let mut f = head.to_vec();
    while !frames.is_empty() {
        if f.len().is_multiple_of(4096) {
            let page = f.len() as u64 / 4096;
            let durable = 0u64.to_le_bytes();
            let over = [
                &b"SUPG"[..],
                &durable,
                &id.to_le_bytes(),
                &page.to_le_bytes(),
            ]
            .concat();
            f.extend_from_slice(&over[..12]);
            f.extend_from_slice(&(crc32c_from(0, &over) ^ log_seed(id)).to_le_bytes());
        }
        let n = frames.len().min(4096 - f.len() % 4096);
        f.extend_from_slice(&frames[..n]);
        frames = &frames[n..];
    }
    f
}

/// A log with a key in it past the longest a store holds, in a batch that
/// checks: no writer writes one, and a table names a key's length in sixteen
/// bits. Either open refuses the store, says which batch, and leaves the
/// files as they were; and a key of the longest there is reads whole.
#[test]
fn a_logs_key_past_the_longest_is_refused_with_the_log_left() {
    let d = common::scratch("forged-key");
    let mut db = Db::create(&d, logged()).unwrap();
    db.append(b"first", b"value");
    db.commit().unwrap();
    db.sync().unwrap();
    db.crash();
    let (log, id) = log_of(&d);
    let was = std::fs::read(&log).unwrap();
    let begin = u64::from_le_bytes(was[32..40].try_into().unwrap());
    for len in [supdb::MAX_KEY_LEN, supdb::MAX_KEY_LEN + 1, 70_536] {
        let long = vec![b'q'; len];
        let (mut seq, mut frames, mut want) = (begin, Vec::new(), Held::new());
        for i in 0..200u32 {
            let mut batch = Vec::new();
            for j in 0..5 {
                let k = format!("k{i:03}{j}").into_bytes();
                batch.extend(log_put(seq, &k, b"value"));
                want.insert(k, vec![b"value".to_vec()]);
                seq += 1;
            }
            if i == 100 {
                batch.extend(log_put(seq, &long, b"the long key's"));
                want.insert(long.clone(), vec![b"the long key's".to_vec()]);
                seq += 1;
            }
            frames.extend_from_slice(&batch);
            frames.extend(log_commit(id, seq, &batch));
            seq += 1;
        }
        let forged = paged(id, &was[..24], &frames);
        for (how, o) in both_ways() {
            std::fs::write(&log, &forged).unwrap();
            // As it stands, so that nothing an open that answers a store
            // writes reaches the next one.
            if len <= supdb::MAX_KEY_LEN {
                let c = common::scratch("forged-key-copy");
                for e in std::fs::read_dir(&d).unwrap() {
                    let e = e.unwrap();
                    std::fs::copy(e.path(), c.join(e.file_name())).unwrap();
                }
                let db = Db::open(&c, o).unwrap();
                assert_eq!(db.seal_waits().found_logs, u64::from(how == "served"));
                assert!(held(&db) == want, "{how}: a key of {len} bytes");
                drop(db);
                let _ = std::fs::remove_dir_all(&c);
                continue;
            }
            for _ in 0..2 {
                let e = match Db::open(&d, o.clone()) {
                    Err(e) => e,
                    Ok(_) => panic!("{how}: a key of {len} bytes opened"),
                };
                assert_eq!(e.kind(), supdb::ErrorKind::Unsupported, "{how}: {e}");
                assert!(e.to_string().contains("does not read"), "{how}: {e}");
            }
            assert!(
                std::fs::read(&log).unwrap() == forged,
                "{how}: the log as it was"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A value is read as it was written whatever it is made of, here of frames
/// that check under the seed of the very log it lies in: the log of another
/// store under the same id, as its file stands and as its frames follow one
/// another; commits of the last two numbers there are; and commits that are
/// each followed by the header of a frame as long as the rest of the value.
/// A thread of the open that looks for a batch to begin at finds one in any
/// of them.
#[test]
fn a_value_of_a_logs_own_frames_is_read_as_written() {
    let other = common::scratch("forged-other");
    let mut db = Db::create(&other, logged()).unwrap();
    for i in 0..3_000u32 {
        db.append(format!("other{i:06}").as_bytes(), &[7; 90]);
        if i % 3 == 0 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.crash();
    let (log, of) = log_of(&other);
    let file = std::fs::read(&log).unwrap();
    let frames: Vec<u8> = file
        .chunks(4096)
        .enumerate()
        .flat_map(|(n, page)| &page[if n == 0 { 24 } else { 16 }.min(page.len())..])
        .copied()
        .collect();

    let d = common::scratch("forged-value");
    let mut db = Db::create(&d, logged()).unwrap();
    let id: u64 = db.wal_durable().0.to_str().unwrap()[..]
        .rsplit("wal-")
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap();
    assert_eq!(id, of, "premise: one id, so one seed");
    let last = [
        log_commit(id, u64::MAX - 1, &[]),
        log_commit(id, u64::MAX, &[]),
    ]
    .concat()
    .repeat(3_000);
    let (mut rests, commit) = (Vec::new(), log_commit(id, 1 << 40, &[]));
    const LEN: usize = 400_000;
    while rests.len() + commit.len() + 8 < LEN {
        rests.extend_from_slice(&commit);
        let rest = (LEN - rests.len() - 8) as u32;
        rests.extend_from_slice(&rest.to_le_bytes());
        rests.extend_from_slice(&[0; 4]);
    }
    let mut want = Held::new();
    for i in 0..60u32 {
        let v = match i % 15 {
            3 => file.clone(),
            6 => frames.clone(),
            9 => last.clone(),
            12 => rests.clone(),
            _ => vec![i as u8; 700],
        };
        let k = format!("mine{i:03}").into_bytes();
        db.append(&k, &v);
        want.insert(k, vec![v]);
        db.commit().unwrap();
    }
    db.sync().unwrap();
    db.crash();
    for (how, o) in both_ways() {
        let c = common::scratch(&format!("forged-value-{how}"));
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), c.join(e.file_name())).unwrap();
        }
        let mut db = Db::open(&c, o).unwrap();
        assert_eq!(db.seal_waits().found_logs, u64::from(how == "served"));
        assert!(held(&db) == want, "{how}");
        for (k, v) in &want {
            let mut got = Vec::new();
            db.read_all(k, vf(&mut |x| got.push(x.to_vec()))).unwrap();
            assert!(&got == v, "{how}: a read of {}", String::from_utf8_lossy(k));
        }
        db.flush().unwrap();
        assert!(held(&db) == want, "{how}, flushed");
        drop(db);
        let _ = std::fs::remove_dir_all(&c);
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&other);
}
