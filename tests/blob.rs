//! `blob::Blob` over a segment, against what was written.
//!
//! `Blob` is one of three read paths -- itself, `SparseBlob`, and the JS
//! reader over the same wasm -- and a read path is a liability unless
//! something forces it to agree, because the failure mode is not a crash but
//! a browser quietly answering a different question from the server. So every
//! test here writes a segment through the writer that ships and requires the
//! reader to return the same keys, the same values in the same order, and the
//! same counts.
//!
//! The cross-path check that matters most is here rather than against a
//! second reader: a source that *cannot* lend its bytes must answer
//! identically to one that can. That is the browser's shape, and it is
//! the seam where a difference would be the reader's rather than the format's.
//! `tests/dict.rs` holds `SparseBlob` to this reader over every range.
//!
//! It also pins the property a correctness test would otherwise let rot: that
//! the native path stays zero-copy.

mod common;
use std::path::Path;
use supdb::bytes::{Bytes, MmapBytes, VecBytes};
use supdb::SegmentWriter;
use supdb::{Blob, BlobOptions, SegmentOptions};

/// A key-multivalue segment shaped like a term index: a few thousand
/// keys, wildly uneven run lengths, values grouped by key.
///
/// The run lengths straddle `inline_max`, so the fixture covers a run that
/// lives in its index record, one that spills to a block, and one large
/// enough to span several -- the three shapes `with_extent` has to plan for.
fn build(path: &Path, keys: usize, compress: bool) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    build_with(path, keys, compress, 256)
}

fn build_with(
    path: &Path,
    keys: usize,
    compress: bool,
    inline_max: usize,
) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    build_opts(path, keys, compress, inline_max, false)
}

fn build_opts(
    path: &Path,
    keys: usize,
    compress: bool,
    inline_max: usize,
    compact: bool,
) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    let opts = SegmentOptions {
        compact_records: compact,
        // Pinned, so that which keys' probes cross which slots is the same
        // at every run: a slot whose record does not read is damage to every
        // key of its tag that comes to it, and a drawn seed made that a
        // second key's now and then.
        seed: Some(supdb::flatindex::Seed::from_words([1, 2])),
        ..SegmentOptions::default()
    };
    let mut w = SegmentWriter::create(path, &opts).expect("create");
    w.set_compress(compress);
    w.set_inline_max(inline_max);
    let mut want = Vec::new();
    // Zero-padded, so ascending index order is the byte order the writer
    // requires.
    for k in 0..keys {
        let key = format!("term={k:08}").into_bytes();
        let n = match k % 7 {
            0 => 1,
            1 => 2,
            2 => 17,
            3 => 200,
            4 => 1500,
            5 => 3,
            _ => 40,
        };
        let mut vals = Vec::with_capacity(n);
        w.begin(&key).expect("begin");
        for i in 0..n {
            let v = format!("{k}:{i}").into_bytes();
            w.value(&v);
            vals.push(v);
        }
        w.end().expect("end");
        want.push((key, vals));
    }
    w.finish(1).expect("finish");
    want
}

/// Every value of every key, read through `Blob`, compared against what was
/// written.
fn reads_what_was_written<B: Bytes>(blob: &Blob<B>, want: &[(Vec<u8>, Vec<Vec<u8>>)]) {
    reads_what_was_written_opts(blob, want, true)
}

/// `check_stored` is for fixtures whose stored bytes follow from the values
/// alone; a key holding a fixed run beside a prefixed one does not.
fn reads_what_was_written_opts<B: Bytes>(
    blob: &Blob<B>,
    want: &[(Vec<u8>, Vec<Vec<u8>>)],
    check_stored: bool,
) {
    assert_eq!(blob.keys(), want.len(), "key count");

    for (key, vals) in want {
        // The values, in order.
        let mut got: Vec<Vec<u8>> = Vec::new();
        let n = blob.read_all(key, |v| got.push(v.to_vec())).expect("blob");
        assert_eq!(&got, vals, "values of {}", String::from_utf8_lossy(key));
        assert_eq!(n, vals.len() as u64, "read_all returns the value count");

        // The count, without materialising anything.
        assert_eq!(
            blob.count(key).expect("count"),
            vals.len() as u64,
            "count of {}",
            String::from_utf8_lossy(key)
        );
        // O(extents), on the quantity the format does record. Since format
        // v6 that depends on the run's encoding: values that all share one
        // width are stored back to back with no prefixes (Ext::FIXED), so
        // the stored bytes are the payload alone; a mixed run pays a
        // one-byte varint prefix per value, every value here being short.
        let uniform = !vals.is_empty()
            && !vals[0].is_empty()
            && vals.iter().all(|v| v.len() == vals[0].len());
        let stored: u64 = vals
            .iter()
            .map(|v| v.len() as u64 + if uniform { 0 } else { 1 })
            .sum();
        if check_stored {
            assert_eq!(
                blob.stored_bytes(key),
                stored,
                "stored bytes of {}",
                String::from_utf8_lossy(key)
            );
        }
    }

    // A key that is not there is zero, not an error and not a panic.
    assert_eq!(blob.count(b"term=nosuch").unwrap(), 0);
    assert_eq!(blob.stored_bytes(b"term=nosuch"), 0);
    assert_eq!(blob.read_all(b"term=nosuch", |_| {}).unwrap(), 0);
}

#[test]
fn blob_reads_back_every_key_of_a_segment() {
    let path = common::scratch("agree").join("segment.supdb");
    let want = build(&path, 500, false);
    let blob = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
    assert!(blob.zero_copy(), "the native path must not copy");
    reads_what_was_written(&blob, &want);
}

/// The same file, read through a source with no memory behind it.
///
/// This is the browser's shape: an OPFS handle answers `read_at` and cannot
/// answer `slice_at`. If the two disagree, the difference is in the seam
/// rather than in the format, which is exactly what this file exists to catch.
struct Copying(Vec<u8>);

impl Bytes for Copying {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        let end = off as usize + dst.len();
        if end > self.0.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "short",
            ));
        }
        dst.copy_from_slice(&self.0[off as usize..end]);
        Ok(())
    }
}

#[test]
fn a_source_that_cannot_lend_answers_the_same() {
    let path = common::scratch("copying").join("segment.supdb");
    let want = build(&path, 300, false);
    let raw = std::fs::read(&path).unwrap();
    let blob = Blob::open(Copying(raw)).expect("blob open over a copying source");
    assert!(
        !blob.zero_copy(),
        "this source has nothing to lend, and the test is worthless if it does"
    );
    reads_what_was_written(&blob, &want);
}

/// The copies a `Piecewise` has lent, by offset and length.
type Lent = std::collections::HashMap<(u64, usize), Box<[u64]>>;

/// A source that lends by the piece (`Bytes::piecewise`), and lends exactly
/// what it is asked for: each `slice_at` answers with a copy of the range in
/// memory of its own, at the range's alignment in the file, with nothing of
/// the file on either side of it. A reader that asked for less than it then
/// read finds zeroes or the end of a slice, never the bytes that would have
/// been there in a mapping, so a reader that agrees with the mapped one
/// through this source has asked for every byte it read. It counts what it
/// was asked for, since a reader that asked for its sections whole would
/// agree as well. It checks nothing of what it lends unless it is made
/// `checked`, where it answers `authenticated` as a paged mapping does.
struct Piecewise {
    bytes: Vec<u8>,
    piece: u64,
    checks: bool,
    /// A byte no range that holds it is lent past (`Piecewise::refusing`),
    /// as a source refuses a range it cannot read.
    refuse: Option<u64>,
    /// What has been lent, by the range asked for: a range asked for again
    /// is lent from the copy made for it the first time, since every copy
    /// stands for as long as the source does and a walk asks for the same
    /// windows many times over.
    lent: std::sync::Mutex<Lent>,
    asked: std::sync::atomic::AtomicU64,
    /// The longest range asked for in one `slice_at`.
    longest: std::sync::atomic::AtomicU64,
}

impl Piecewise {
    fn new(bytes: Vec<u8>, piece: u64) -> Piecewise {
        Piecewise {
            bytes,
            piece,
            checks: false,
            refuse: None,
            lent: std::sync::Mutex::new(std::collections::HashMap::new()),
            asked: std::sync::atomic::AtomicU64::new(0),
            longest: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// One that says it has checked what it lends (`Bytes::authenticated`).
    fn checked(bytes: Vec<u8>, piece: u64) -> Piecewise {
        Piecewise {
            checks: true,
            ..Piecewise::new(bytes, piece)
        }
    }

    /// One that checks nothing and lends no range that holds byte `at`.
    fn refusing(bytes: Vec<u8>, piece: u64, at: u64) -> Piecewise {
        Piecewise {
            refuse: Some(at),
            ..Piecewise::new(bytes, piece)
        }
    }

    fn asked(&self) -> u64 {
        self.asked.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn longest(&self) -> u64 {
        self.longest.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Bytes for Piecewise {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        Copying(self.bytes.clone()).read_at(off, dst)
    }
    fn slice_at(&self, off: u64, len: usize) -> Option<&[u8]> {
        let end = off.checked_add(len as u64)?;
        if end > self.len() || self.refuse.is_some_and(|r| off <= r && r < end) {
            return None;
        }
        self.asked
            .fetch_add(len as u64, std::sync::atomic::Ordering::Relaxed);
        self.longest
            .fetch_max(len as u64, std::sync::atomic::Ordering::Relaxed);
        let phase = (off % 8) as usize;
        let mut lent = self.lent.lock().unwrap();
        let buf = lent.entry((off, len)).or_insert_with(|| {
            let mut buf = vec![0u64; (phase + len).div_ceil(8) + 1].into_boxed_slice();
            // SAFETY: `phase + len` bytes fit the buffer, and the source
            // range is inside `bytes`.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.bytes.as_ptr().add(off as usize),
                    buf.as_mut_ptr().cast::<u8>().add(phase),
                    len,
                );
            }
            buf
        });
        // SAFETY: the buffer is kept in `lent` for this source's life,
        // boxed, so it does not move when the map grows, and it is never
        // written again: the slice lent from it stands as long as `self`.
        Some(unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>().add(phase), len) })
    }
    fn piecewise(&self) -> bool {
        true
    }
    fn authenticated(&self) -> bool {
        self.checks
    }
    fn piece_end(&self, off: u64) -> u64 {
        ((off / self.piece + 1) * self.piece).min(self.len())
    }
}

/// Every answer of one reader held to another's, rank by rank and key by
/// key: the keys, the extents, the seeks, the scans and the counts.
fn agree<A: Bytes, B: Bytes>(a: &Blob<A>, b: &Blob<B>) {
    agree_with(a, b, true)
}

/// `agree`, the scans left out where `scans` is false: for a reader over a
/// mapping lent by the piece, which the engine scans by its own entry
/// (`Blob::scan_either`) and the public scan refuses.
fn agree_with<A: Bytes, B: Bytes>(a: &Blob<A>, b: &Blob<B>, scans: bool) {
    assert_eq!(a.keys(), b.keys());
    assert_eq!(a.blocks(), b.blocks());
    assert_eq!(a.index_bytes(), b.index_bytes());
    assert_eq!(a.version(), b.version());
    assert_eq!(a.payload_bytes(), b.payload_bytes());
    for rank in 0..a.keys() + 2 {
        assert_eq!(a.key_at(rank), b.key_at(rank), "key at {rank}");
        let (x, y) = (a.exts_at_full(rank), b.exts_at_full(rank));
        assert_eq!(x.is_some(), y.is_some(), "record at {rank}");
        if let (Some((ka, ea, ta)), Some((kb, eb, tb))) = (x, y) {
            assert_eq!(ka, kb);
            assert_eq!(ea.iter().collect::<Vec<_>>(), eb.iter().collect::<Vec<_>>());
            assert_eq!(ta, tb, "inline tail at {rank}");
        }
        let (mut va, mut vb) = (Vec::new(), Vec::new());
        let na = a.values_at(rank, |v| va.push(v.to_vec())).unwrap();
        let nb = b.values_at(rank, |v| vb.push(v.to_vec())).unwrap();
        assert_eq!((na, va), (nb, vb), "values at {rank}");
    }
    let mut probes: Vec<Vec<u8>> = (0..a.keys())
        .step_by(7)
        .filter_map(|r| a.key_at(r).map(<[u8]>::to_vec))
        .collect();
    probes.push(Vec::new());
    probes.push(b"term=".to_vec());
    probes.push(b"term=00000003x".to_vec());
    probes.push(b"zzzz".to_vec());
    for key in &probes {
        assert_eq!(a.seek(key), b.seek(key), "seek");
        assert_eq!(
            a.lookup(key).map(|e| e.iter().copied().collect::<Vec<_>>()),
            b.lookup(key).map(|e| e.iter().copied().collect::<Vec<_>>()),
            "lookup"
        );
        if !scans {
            continue;
        }
        for limit in [0, 1, 5, 64, usize::MAX] {
            let (mut sa, mut sb) = (Vec::new(), Vec::new());
            let na = a
                .scan(key, limit, |k, v| sa.push((k.to_vec(), v.to_vec())))
                .unwrap();
            let nb = b
                .scan(key, limit, |k, v| sb.push((k.to_vec(), v.to_vec())))
                .unwrap();
            assert_eq!((na, sa), (nb, sb), "scan of {limit}");
            let (mut ca, mut cb) = (Vec::new(), Vec::new());
            a.scan_counts(key, limit, |k, n| {
                ca.push((k.to_vec(), n));
                true
            })
            .unwrap();
            b.scan_counts(key, limit, |k, n| {
                cb.push((k.to_vec(), n));
                true
            })
            .unwrap();
            assert_eq!(ca, cb, "counts over {limit}");
            let (mut fa, mut fb) = (Vec::new(), Vec::new());
            a.scan_counts_fixed(key, limit, 4, |k, n| {
                fa.push((k.to_vec(), n));
                true
            })
            .unwrap();
            b.scan_counts_fixed(key, limit, 4, |k, n| {
                fb.push((k.to_vec(), n));
                true
            })
            .unwrap();
            assert_eq!(fa, fb, "fixed counts over {limit}");
        }
    }
}

/// A source that lends by the piece answers as the mapping does, having
/// been asked for every byte it was read by -- and for little: a reader
/// that borrowed its key section whole at each lookup would agree on every
/// answer and ask for the section a lookup. The shapes are the ones a
/// record takes (full and compact, values inline, in plain blocks and in
/// compressed ones), and the pieces are small enough that a record crosses
/// one in most of them and large enough in the last that none does.
#[test]
fn a_source_that_lends_by_the_piece_answers_the_same() {
    for (name, compress, compact) in [
        ("plain", false, false),
        ("compact", false, true),
        ("compressed", true, false),
    ] {
        let path = common::scratch(&format!("piecewise-{name}")).join("segment.supdb");
        let want = build_opts(&path, 600, compress, 256, compact);
        let raw = std::fs::read(&path).unwrap();
        let mapped = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
        for piece in [24, 64, 4080, 1 << 16] {
            // A source that has checked what it lends, as a paged mapping
            // has: one that has not has its row verified at the open,
            // which asks for the section a piece at a time
            // (`a_source_by_the_piece_that_checks_nothing_has_its_row_verified_at_open`).
            let blob =
                Blob::open(Piecewise::checked(raw.clone(), piece)).expect("open by the piece");
            assert!(blob.zero_copy(), "{name}: a piece lent is not a copy");
            let at_open = blob_source(&blob).asked();
            assert!(
                at_open < 4096,
                "{name}, pieces of {piece}: an open asked for {at_open} bytes of a section of {}",
                blob.index_bytes()
            );
            reads_what_was_written(&blob, &want);
            agree(&mapped, &blob);
        }
        // What a point read asks for: a slot or two, and the record's
        // window, which is the piece the record lies in.
        let blob = Blob::open(Piecewise::new(raw.clone(), 256)).expect("open by the piece");
        let before = blob_source(&blob).asked();
        let reads = 50;
        for (key, _) in want.iter().step_by(want.len() / reads).take(reads) {
            assert!(blob.lookup(key).is_some());
        }
        let per = (blob_source(&blob).asked() - before) / reads as u64;
        assert!(
            per < 1024,
            "{name}: a lookup asked for {per} bytes of a section of {}",
            blob.index_bytes()
        );
    }
}

/// A record is as long as the values inline in it, and a reader by the
/// piece reads one of any length: a key whose one value is 33 MiB, and one
/// whose thousand values are as many bytes, between short ones, read by
/// key, by rank and by a scan as they were written. What is asked for in
/// one piece is the record, and at most a piece more on either side of it.
#[test]
fn a_record_longer_than_any_window_reads_whole_by_the_piece() {
    const LONG: usize = 33 << 20;
    let path = common::scratch("piecewise-long").join("segment.supdb");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).expect("create");
    w.set_inline_max(64 << 20);
    let long =
        |salt: usize, n: usize| -> Vec<u8> { (0..n).map(|i| ((i + salt) % 251) as u8).collect() };
    let want: Vec<(&[u8], Vec<Vec<u8>>)> = vec![
        (b"a", vec![b"short".to_vec()]),
        (b"b", vec![long(0, LONG)]),
        (b"c", vec![b"after".to_vec()]),
        (b"d", (0..1000).map(|i| long(i, LONG / 1000)).collect()),
        (b"e", vec![b"last".to_vec()]),
    ];
    for (key, vals) in &want {
        w.begin(key).expect("begin");
        for v in vals {
            w.value(v);
        }
        w.end().expect("end");
    }
    w.finish(1).expect("finish");
    fn read<B: Bytes>(blob: &Blob<B>, want: &[(&[u8], Vec<Vec<u8>>)], scans: bool, what: &str) {
        for (rank, (key, vals)) in want.iter().enumerate() {
            let (_, exts) = blob.exts_at(rank).expect("the rank's record");
            assert!(
                exts.iter().all(|e| e.is_inline()),
                "{what}: the run is inline in its record"
            );
            let mut got = Vec::new();
            let n = blob.read_all(key, |v| got.push(v.to_vec())).unwrap();
            assert_eq!(n as usize, vals.len(), "{what}: values of {key:?}");
            assert!(got == *vals, "{what}: {key:?} by key");
            got.clear();
            blob.values_at(rank, |v| got.push(v.to_vec())).unwrap();
            assert!(got == *vals, "{what}: {key:?} by rank");
        }
        if scans {
            let mut got: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
            blob.scan_at(0, want.len(), |k, v| match got.last_mut() {
                Some((last, vals)) if last == k => vals.push(v.to_vec()),
                _ => got.push((k.to_vec(), vec![v.to_vec()])),
            })
            .unwrap();
            assert!(
                got.iter()
                    .map(|(k, v)| (&k[..], v))
                    .eq(want.iter().map(|(k, v)| (*k, v))),
                "{what}: a scan of every key"
            );
        }
    }
    let raw = std::fs::read(&path).unwrap();
    for piece in [4080u64, 1 << 16] {
        let blob = Blob::open(Piecewise::checked(raw.clone(), piece)).expect("open by the piece");
        read(&blob, &want, true, "by the piece");
        let longest = blob_source(&blob).longest() as usize;
        assert!(
            (LONG..LONG + 64 * 1024 + 2 * piece as usize).contains(&longest),
            "pieces of {piece}: one ask was for {longest} bytes"
        );
    }
    let (lazy, checks) = Blob::open_checked_as_read(
        unsafe { MmapBytes::open(&path) }.unwrap(),
        BlobOptions::default(),
    )
    .expect("lazy open");
    assert!(checks.is_some(), "the section is checked as it is read");
    read(&lazy, &want, false, "checked as it is read");
}

/// A reader that verifies its key section a piece at the first read that
/// touches it (`Blob::open_checked_as_read`) answers as one that
/// verified the section at its open, in each shape a record takes, having
/// verified at the open only the pieces its own parse read, and every piece
/// once the reads have touched every record, slot and fence word; with
/// nothing found damaged.
#[test]
fn a_section_verified_at_first_read_answers_the_same() {
    for (name, compress, compact) in [
        ("plain", false, false),
        ("compact", false, true),
        ("compressed", true, false),
    ] {
        let path = common::scratch(&format!("lazy-{name}")).join("segment.supdb");
        let want = build_opts(&path, 1200, compress, 256, compact);
        let mapped = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
        let (lazy, checks) = Blob::open_checked_as_read(
            unsafe { MmapBytes::open(&path) }.unwrap(),
            BlobOptions::default(),
        )
        .expect("lazy open");
        let checks = checks.expect("a section with a row is checked as it is read");
        assert!(
            lazy.zero_copy(),
            "{name}: a section read through its checks is lent"
        );
        let (at_open, all) = (checks.verified() as usize, checks.pieces());
        assert!(
            all > 4,
            "{name}: the fixture's section spans several pieces: {all}"
        );
        assert!(
            at_open <= 2,
            "{name}: the open verified {at_open} pieces of {all}"
        );
        reads_what_was_written(&lazy, &want);
        agree_with(&mapped, &lazy, false);
        assert_eq!(
            (checks.verified() as usize, checks.all()),
            (all, true),
            "{name}: every piece the reads touched is verified"
        );
        assert_eq!(checks.failed(), None, "{name}: nothing damaged");
        // Read again with every piece verified, through the reader's plain
        // paths: the same answers.
        agree_with(&mapped, &lazy, false);
    }
}

/// A section's checks say every piece is verified (`PieceChecks::all`) at
/// the verification of its last piece and not one piece before: what the
/// segment work asks before it returns a segment to the plain mapping
/// (`Maint::key_check_step`), so a piece left over would be read
/// unchecked after it. Each piece verified on its own, in order, the count
/// rising one a piece.
#[test]
fn a_sections_checks_say_all_only_once_its_last_piece_is_verified() {
    let path = common::scratch("lazy-all").join("segment.supdb");
    build_opts(&path, 3000, false, 256, false);
    let bytes = std::fs::read(&path).unwrap();
    let (off, len) = {
        let b = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
        (b.index_offset() as usize, b.index_bytes())
    };
    let sec = &bytes[off..off + len];
    let hdr = supdb::flatindex::Header::parse(sec).expect("the section's header");
    let checks = supdb::flatindex::PieceChecks::new(hdr.crc_off, hdr.piece_shift, off as u64);
    let ranges: Vec<(usize, usize)> =
        supdb::flatindex::pieces(hdr.crc_off, hdr.piece_shift, off as u64).collect();
    assert_eq!(ranges.len(), checks.pieces());
    assert!(ranges.len() > 4, "the fixture spans several pieces");
    for (i, &(a, b)) in ranges.iter().enumerate() {
        assert!(!checks.all(), "every piece said verified before piece {i}");
        assert!(
            checks.ensure(sec, a, b, |_, _| false),
            "piece {i} holds its word"
        );
        assert_eq!(checks.verified(), i as u64 + 1);
    }
    assert!(checks.all(), "every piece verified");
    assert_eq!(checks.failed(), None);
}

/// A byte flipped anywhere in the bytes a section's row covers is found by
/// a reader that verifies at first read (`Blob::open_checked_as_read`):
/// the open refuses it where the flip lies in a piece the open's parse
/// reads, and otherwise opens, and a walk of every rank, every key's lookup
/// and a scan from the start answer without a panic, the reader naming the
/// flipped piece as its damage (`PieceChecks::failed`); no value a read hands
/// over comes from the flipped piece, since every record of it reads as
/// bytes the section does not hold.
#[test]
fn a_flip_is_found_by_the_first_read_that_touches_it() {
    let path = common::scratch("lazy-flip").join("segment.supdb");
    let want = build_opts(&path, 3000, false, 256, false);
    let clean = std::fs::read(&path).unwrap();
    let (key_off, key_len) = {
        let b = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
        (b.index_offset() as usize, b.index_bytes())
    };
    let hdr = supdb::flatindex::Header::parse(&clean[key_off..key_off + key_len])
        .expect("the section's header");
    let (crc_off, shift) = (hdr.crc_off, hdr.piece_shift);
    let lead = key_off % (1usize << shift);
    let flipped = common::scratch("lazy-flipped").join("segment.supdb");
    // A flip in the section's header lies in a piece the open's parse read,
    // which the open verifies before it hands the reader over: refused,
    // by the parse where the word it lies in says what no section does and
    // by the piece's word where the parse takes it.
    let mut by_word = 0;
    for rel in [1usize, 9, 64, 150, 170, 185] {
        let mut bytes = clean.clone();
        bytes[key_off + rel] ^= 0x40;
        std::fs::write(&flipped, &bytes).unwrap();
        let src = unsafe { MmapBytes::open(&flipped) }.unwrap();
        let e = Blob::open_checked_as_read(src, BlobOptions::default())
            .err()
            .unwrap_or_else(|| panic!("a flip in the header at {rel} opened"));
        let e = e.to_string();
        by_word += usize::from(e.contains("checksum mismatch"));
        assert!(
            e.contains("checksum mismatch") || e.contains("not the flat format"),
            "a flip in the header at {rel} refused for another reason: {e}"
        );
    }
    assert!(by_word > 0, "no flip in the header was the parse's to take");
    let (mut opened, mut refused, mut handed_any) = (0, 0, 0u64);
    for i in 0..26 {
        let rel = i * crc_off / 26 + crc_off / 52;
        let at = key_off + rel;
        let piece = (lead + rel) >> shift;
        let mut bytes = clean.clone();
        bytes[at] ^= 0x40;
        std::fs::write(&flipped, &bytes).unwrap();
        let src = unsafe { MmapBytes::open(&flipped) }.unwrap();
        let (blob, checks) = match Blob::open_checked_as_read(src, BlobOptions::default()) {
            Ok((b, c)) => (b, c.expect("a section with a row is checked as it is read")),
            Err(e) => {
                assert!(
                    e.to_string().contains("checksum mismatch"),
                    "a flip at section offset {rel} refused for another reason: {e}"
                );
                refused += 1;
                continue;
            }
        };
        opened += 1;
        let mut handed = 0u64;
        for rank in 0..blob.keys() {
            let _ = blob.key_at(rank);
            let _ = blob.exts_at_full(rank);
            let _ = blob.values_at(rank, |_| handed += 1);
        }
        for (key, vals) in &want {
            let mut got = Vec::new();
            if let Ok(n) = blob.read_all(key, |v| got.push(v.to_vec())) {
                // A value handed over is the one written: the flipped
                // piece's records read as absent, never as other bytes.
                assert!(
                    n == 0 || &got == vals,
                    "a read answered from the flip at {rel}"
                );
            }
            let _ = blob.seek(key);
        }
        let _ = blob.scan(b"", usize::MAX, |_, _| {});
        assert_eq!(
            checks.failed(),
            Some(piece),
            "the flip at section offset {rel}, in piece {piece}, found by the reads"
        );
        handed_any += u64::from(handed > 0);
    }
    assert!(
        opened > 20,
        "most flips lie past the open's pieces: {opened} opened, {refused} refused"
    );
    // A flip in the directory's piece leaves no rank's record reachable by
    // its word; one in the records leaves every other piece's values read.
    assert!(
        handed_any > opened / 2,
        "the sound pieces' values read: {handed_any} of {opened}"
    );
}

/// Every key has a record, so a key's rank whose record does not read is
/// damage: a read by that rank and a scan that comes to it are errors, over
/// a section held whole and one read by the piece, and a rank past the last
/// key is no values. The row that finds such damage first is not verified
/// here.
#[test]
fn a_rank_whose_record_does_not_read_is_damage_and_not_no_values() {
    let path = common::scratch("rank-unread").join("segment.supdb");
    let want = build_opts(&path, 300, false, 256, false);
    let mut bytes = std::fs::read(&path).unwrap();
    let key_off = {
        let b = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
        b.index_offset() as usize
    };
    let hdr = supdb::flatindex::Header::parse(&bytes[key_off..]).expect("the section's header");
    let rank = 200;
    let at = key_off + hdr.dir_off + rank * 4;
    bytes[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let opts = BlobOptions {
        verify_index: false,
        ..BlobOptions::default()
    };
    fn read<B: Bytes>(blob: &Blob<B>, want: &[(Vec<u8>, Vec<Vec<u8>>)], rank: usize) {
        let mut got = Vec::new();
        blob.values_at(rank - 1, |v| got.push(v.to_vec())).unwrap();
        assert_eq!(got, want[rank - 1].1, "the rank before it");
        let e = blob.values_at(rank, |_| panic!("a value")).unwrap_err();
        assert!(e.to_string().contains("does not read"), "{e}");
        assert_eq!(
            blob.values_at(want.len(), |_| panic!("a value")).unwrap(),
            0
        );
        let mut keys = 0;
        let mut last = Vec::new();
        let scanned = blob.scan_at(0, usize::MAX, |k, _| {
            if k != last {
                keys += 1;
                last = k.to_vec();
            }
        });
        let e = scanned.unwrap_err();
        assert!(e.to_string().contains("does not read"), "{e}");
        assert_eq!(keys, rank, "the keys before it");
        // The counts end where the walk does.
        let mut counted = [0; 2];
        for e in [
            blob.scan_counts(b"", usize::MAX, |_, _| {
                counted[0] += 1;
                true
            }),
            blob.scan_counts_fixed(b"", usize::MAX, 4, |_, _| {
                counted[1] += 1;
                true
            }),
        ] {
            let e = e.unwrap_err();
            assert!(e.to_string().contains("does not read"), "{e}");
        }
        assert_eq!(counted, [rank; 2]);
    }
    let whole = Blob::open_with(VecBytes(bytes.clone()), opts).expect("open whole");
    read(&whole, &want, rank);
    let piece = Blob::open_with(Piecewise::new(bytes, 4080), opts).expect("open by the piece");
    read(&piece, &want, rank);
}

/// A key whose record the index names and no read parses is damage to every
/// call that names the key and can say so, and not a key that is not there:
/// over a section whole and by the piece, in both forms of a record. The
/// keys beside it read.
#[test]
fn a_key_whose_record_does_not_read_is_damage_to_a_point_read() {
    for compact in [false, true] {
        let path = common::scratch("key-unread").join("segment.supdb");
        let want = build_opts(&path, 300, false, 256, compact);
        let mut bytes = std::fs::read(&path).unwrap();
        let key_off = {
            let b = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
            b.index_offset() as usize
        };
        let hdr = supdb::flatindex::Header::parse(&bytes[key_off..]).expect("the header");
        let rank = 200;
        let dir = key_off + hdr.dir_off + rank * 4;
        let rec = u32::from_le_bytes(bytes[dir..dir + 4].try_into().unwrap()) as usize;
        let at = key_off + hdr.recs_off + rec;
        let klen = want[rank].0.len();
        assert_eq!(bytes[at..at + 2], (klen as u16).to_le_bytes());
        assert_eq!(bytes[at + 4..at + 4 + klen], want[rank].0);
        // The compact form's bit beside a count of extents: no record's.
        bytes[at + 2..at + 4].copy_from_slice(&0x8001u16.to_le_bytes());
        let opts = BlobOptions {
            verify_index: false,
            ..BlobOptions::default()
        };
        fn read<B: Bytes>(blob: &Blob<B>, want: &[(Vec<u8>, Vec<Vec<u8>>)], rank: usize) {
            let hash = blob.key_hash().expect("a key index");
            for (r, (key, values)) in want.iter().enumerate() {
                let mut got: [Vec<Vec<u8>>; 3] = Default::default();
                let [a, b, c] = &mut got;
                let h = hash.hash(key);
                let answers = [
                    blob.read_all(key, |v| a.push(v.to_vec())),
                    blob.read_all_hashed(key, h, |v| b.push(v.to_vec())),
                    blob.read_all_fixed_hashed(key, h, &mut |v: &[u8]| c.push(v.to_vec())),
                ];
                for (answer, got) in answers.into_iter().zip(&got) {
                    match answer {
                        Ok(_) => assert!(r != rank && got == values, "rank {r}"),
                        Err(e) => {
                            assert_eq!(r, rank, "{e}");
                            assert!(e.to_string().contains("does not read"), "{e}");
                        }
                    }
                }
                let n = values.len() as u64;
                let other: &[u8] = &want[0].0;
                let answers = [
                    ("count", blob.count(key), n),
                    ("count_hashed", blob.count_hashed(key, h), n),
                    ("intersect", blob.intersect_fixed(key, key, 4), n),
                    (
                        "intersect",
                        blob.intersect_fixed(key, other, 4),
                        u64::from(r == 0),
                    ),
                    (
                        "intersect",
                        blob.intersect_fixed(other, key, 4),
                        u64::from(r == 0),
                    ),
                    // Beside a key that is not there, no other is read.
                    ("intersect", blob.intersect_fixed(b"none", key, 4), 0),
                ];
                let last = answers.len() - 1;
                for (i, (call, answer, n)) in answers.into_iter().enumerate() {
                    match answer {
                        Ok(got) => assert!((r != rank || i == last) && got == n, "{call} {r}"),
                        Err(e) => {
                            assert!(r == rank && i != last, "{call} of rank {r}: {e}");
                            assert!(e.to_string().contains("does not read"), "{call}: {e}");
                        }
                    }
                }
                assert_eq!(blob.ranges_for(key).is_err(), r == rank, "a plan of {r}");
                assert_eq!(blob.ranges_for_many(&[other, key]).is_err(), r == rank);
                // No width it could say, and no error it has: no answer.
                let fixed = blob.count_fixed(key, 5);
                assert!(
                    fixed.is_none_or(|got| r != rank && got == n),
                    "{r}: {fixed:?}"
                );
                assert_eq!(blob.stored_bytes(key) == 0, r == rank);
            }
            assert_eq!(blob.count_fixed(b"none", 5), Some(0));
            assert_eq!(blob.count(b"none").expect("no key"), 0);
            assert_eq!(blob.ranges_for(b"none").expect("no key"), []);
        }
        let whole = Blob::open_with(VecBytes(bytes.clone()), opts).expect("open whole");
        read(&whole, &want, rank);
        let piece = Blob::open_with(Piecewise::new(bytes, 4080), opts).expect("by the piece");
        read(&piece, &want, rank);
    }
}

/// A length damaged to more than its section holds ends the read by the
/// piece, which asks for a longer window while a record does not parse: a
/// window cut to the section is no longer than the last, and asked for again
/// it would be asked for ever. Each key of a small section in turn, its
/// key's length and its inline values'.
#[test]
fn a_length_past_its_section_ends_a_read_by_the_piece() {
    let path = common::scratch("window-room").join("segment.supdb");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).expect("create");
    w.set_inline_max(256);
    let want: Vec<Vec<u8>> = (0..20).map(|i| format!("key{i:04}").into_bytes()).collect();
    for key in &want {
        w.begin(key).unwrap();
        w.value(b"one");
        w.end().unwrap();
    }
    w.finish(1).expect("finish");
    let raw = std::fs::read(&path).unwrap();
    let key_off = Blob::open(VecBytes(raw.clone())).unwrap().index_offset() as usize;
    let hdr = supdb::flatindex::Header::parse(&raw[key_off..]).expect("the header");
    // A read that does not end holds a thread of its own.
    let (tx, rx) = std::sync::mpsc::channel();
    let reads = std::thread::spawn(move || {
        for rank in 0..want.len() {
            let dir = key_off + hdr.dir_off + rank * 4;
            let rec = u32::from_le_bytes(raw[dir..dir + 4].try_into().unwrap()) as usize;
            let at = key_off + hdr.recs_off + rec;
            assert_eq!(raw[at..at + 2], 7u16.to_le_bytes());
            let ext = (at + 4 + 7).next_multiple_of(8);
            // The key's length; then each half word where the record says
            // its run, one of which is the run's length.
            for word in std::iter::once(at).chain((ext..ext + 16).step_by(2)) {
                let mut bytes = raw.clone();
                bytes[word..word + 2].copy_from_slice(&0xffffu16.to_le_bytes());
                let opts = BlobOptions {
                    verify_index: false,
                    ..BlobOptions::default()
                };
                let blob = Blob::open_with(Piecewise::new(bytes, 512), opts).expect("open");
                for key in &want {
                    let _ = blob.read_all(key, |_| {});
                }
                let _ = blob.key_at(rank);
                let refused = blob.exts_at_full(rank).is_none();
                tx.send((word == at, refused)).unwrap();
            }
        }
    });
    let (mut keys, mut runs) = (0, 0);
    loop {
        match rx.recv_timeout(std::time::Duration::from_secs(20)) {
            Ok((true, refused)) => keys += u32::from(refused),
            Ok((false, refused)) => runs += u32::from(refused),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(e) => panic!("a read that does not end: {e}"),
        }
    }
    reads.join().unwrap();
    assert_eq!(keys, 20, "a key longer than the section");
    assert!(runs >= 20, "a run longer than the section: {runs}");
}

/// A segment of sixty-four keys in which every third is a delete with no
/// value after it (`SegmentWriter::end_with`) and every fifth that holds one
/// carries the tombstone flag too, and the keys that hold a value, each with
/// its one value of one width.
fn build_bare(path: &Path) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    let mut w = SegmentWriter::create(path, &SegmentOptions::default()).expect("create");
    let mut want = Vec::new();
    for k in 0..64u32 {
        let key = format!("term={k:08}").into_bytes();
        w.begin(&key).expect("begin");
        if k % 3 != 0 {
            let v = format!("{k:04}").into_bytes();
            w.value(&v);
            want.push((key, vec![v]));
        }
        w.end_with(k % 3 == 0 || k % 5 == 0).expect("end");
    }
    w.finish(1).expect("finish");
    want
}

/// A source that answers only the ranges it was told a read would touch
/// (`Planned::allow`), as the browser's host does once a plan is fetched:
/// anything outside them is refused.
struct Planned {
    bytes: Vec<u8>,
    allowed: std::sync::Mutex<Option<Vec<(u64, u64)>>>,
}

impl Planned {
    fn allow(&self, ranges: Option<Vec<(u64, u64)>>) {
        *self.allowed.lock().unwrap() = ranges;
    }
}

impl Bytes for Planned {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        let end = off + dst.len() as u64;
        let planned = match &*self.allowed.lock().unwrap() {
            None => true,
            Some(r) => dst.is_empty() || r.iter().any(|&(a, n)| a <= off && end <= a + n),
        };
        if end > self.len() || !planned {
            return Err(std::io::Error::other(format!(
                "a read of {} bytes at {off} that no plan named",
                dst.len()
            )));
        }
        dst.copy_from_slice(&self.bytes[off as usize..end as usize]);
        Ok(())
    }
}

/// A plan names what the read after it touches, for a key with no value as
/// for any other: with nothing inline, such a key's run of no bytes lies in
/// a block the keys beside it wrote into, and a host that serves what was
/// planned and nothing else answers its read.
#[test]
fn a_read_of_a_key_with_no_value_touches_what_its_plan_names() {
    let path = common::scratch("bare-planned").join("segment.supdb");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).expect("create");
    w.set_inline_max(0);
    for k in 0..64u32 {
        let key = format!("term={k:08}").into_bytes();
        w.begin(&key).expect("begin");
        if k % 3 != 0 {
            w.value(format!("{k:04}").as_bytes());
        }
        w.end_with(k % 3 == 0).expect("end");
    }
    w.finish(1).expect("finish");
    let src = Planned {
        bytes: std::fs::read(&path).unwrap(),
        allowed: std::sync::Mutex::new(None),
    };
    let blob = Blob::open(src).expect("open");
    let mut in_a_block = 0;
    for k in 0..64u32 {
        let key = format!("term={k:08}").into_bytes();
        blob.source().allow(None);
        let plan = blob.ranges_for(&key).unwrap();
        blob.source().allow(Some(plan.clone()));
        let mut got = 0usize;
        let n = blob
            .read_all(&key, |_| got += 1)
            .unwrap_or_else(|e| panic!("key {k}, planned {plan:?}: {e}"));
        let held = usize::from(k % 3 != 0);
        assert_eq!((n, got), (held as u64, held), "key {k}");
        in_a_block += usize::from(k % 3 == 0 && k > 0);
    }
    assert!(
        in_a_block > 0,
        "the premise: keys with no value beside keys that wrote a block"
    );
}

/// What a segment's reader counts, through one source: a scan from a key
/// (`Blob::scan`, `scan_counts`, `scan_counts_fixed`) hands over and counts
/// only the keys that hold a value, from every key and between them at
/// every limit, and a walk from a rank (`Blob::scan_at`) counts every record
/// it walks, so that a walk resumed at the rank plus its answer hands every
/// value once.
fn counts_keys_with_a_value<B: Bytes>(
    blob: &Blob<B>,
    records: usize,
    want: &[(Vec<u8>, Vec<Vec<u8>>)],
    what: &str,
) {
    let mut starts: Vec<Vec<u8>> = vec![Vec::new()];
    for k in 0..64u32 {
        starts.push(format!("term={k:08}").into_bytes());
        starts.push(format!("term={k:08}+").into_bytes());
    }
    for from in &starts {
        let i = want.partition_point(|(k, _)| k.as_slice() < from.as_slice());
        for limit in [1usize, 2, 3, 5, 64] {
            let expect = &want[i..want.len().min(i + limit)];
            let mut got: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
            let n = blob
                .scan(from, limit, |k, v| match got.last_mut() {
                    Some((lk, vs)) if lk.as_slice() == k => vs.push(v.to_vec()),
                    _ => got.push((k.to_vec(), vec![v.to_vec()])),
                })
                .unwrap();
            assert_eq!(
                (n, got.as_slice()),
                (expect.len(), expect),
                "{what}: scan from {from:?} limit {limit}"
            );
            let mut listed: Vec<(Vec<u8>, u64)> = Vec::new();
            let n = blob
                .scan_counts(from, limit, |k, c| {
                    listed.push((k.to_vec(), c));
                    true
                })
                .unwrap();
            let expect_counts: Vec<(Vec<u8>, u64)> = expect
                .iter()
                .map(|(k, vs)| (k.clone(), vs.len() as u64))
                .collect();
            assert_eq!(
                (n, listed),
                (expect.len(), expect_counts.clone()),
                "{what}: counts from {from:?} limit {limit}"
            );
            let mut fixed: Vec<(Vec<u8>, u64)> = Vec::new();
            let n = blob
                .scan_counts_fixed(from, limit, 4, |k, c| {
                    fixed.push((k.to_vec(), c.expect("every value four bytes")));
                    true
                })
                .unwrap();
            assert_eq!(
                (n, fixed),
                (expect.len(), expect_counts),
                "{what}: fixed counts from {from:?} limit {limit}"
            );
        }
    }
    // A point read of a key with no value hands nothing. What it touches
    // is what its plan names, a block the keys beside it wrote among it
    // (`a_read_of_a_key_with_no_value_touches_what_its_plan_names`).
    for k in (0..64u32).step_by(3) {
        let key = format!("term={k:08}").into_bytes();
        let mut got = 0usize;
        assert_eq!(
            blob.read_all(&key, |_| got += 1).unwrap(),
            0,
            "{what}: read of {k}"
        );
        assert_eq!(
            (got, blob.count(&key).unwrap()),
            (0, 0),
            "{what}: count of {k}"
        );
    }
    // By the rank: every record counted, a bare one among them handing
    // nothing, and the walks resumed at the rank plus the answer.
    assert_eq!(
        blob.scan_at(0, usize::MAX, |_, _| {}).unwrap(),
        records,
        "{what}: records by the rank"
    );
    let mut rank = 0usize;
    let mut values: Vec<Vec<u8>> = Vec::new();
    loop {
        let n = blob
            .scan_at(rank, 7, |_, v| values.push(v.to_vec()))
            .unwrap();
        rank += n;
        if n < 7 {
            break;
        }
    }
    assert_eq!(
        rank, records,
        "{what}: the walks by the rank end at the last record"
    );
    let all: Vec<Vec<u8>> = want.iter().flat_map(|(_, vs)| vs.clone()).collect();
    assert_eq!(
        values, all,
        "{what}: the walks by the rank hand every value once"
    );
}

/// A record with no value -- a delete a writer wrote for the segments older
/// than its own -- is no key of a scan from a key's, as it is none of a
/// store's: held through a mapping, a source that cannot lend, and sources
/// that lend by the piece (`counts_keys_with_a_value`), the three against
/// one another by the same expectations, and the sparse reader's dictionary
/// counts (`SparseBlob::dictionary_counts`) listing the keys that hold one.
#[test]
fn a_record_with_no_value_is_no_key_of_a_scan_from_a_key() {
    let path = common::scratch("bare-records").join("segment.supdb");
    let want = build_bare(&path);
    let raw = std::fs::read(&path).unwrap();
    let records = 64;
    assert!(
        want.len() < records,
        "the fixture holds records with no value"
    );
    let mapped = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
    counts_keys_with_a_value(&mapped, records, &want, "a mapping");
    let copying = Blob::open(Copying(raw.clone())).expect("open copying");
    counts_keys_with_a_value(&copying, records, &want, "a copying source");
    for piece in [64, 4096] {
        let by_piece =
            Blob::open(Piecewise::checked(raw.clone(), piece)).expect("open by the piece");
        counts_keys_with_a_value(&by_piece, records, &want, &format!("pieces of {piece}"));
    }
    let sparse = supdb::SparseBlob::open(VecBytes(raw)).expect("sparse open");
    let mut listed: Vec<(Vec<u8>, u64)> = Vec::new();
    let n = sparse
        .dictionary_counts(b"", None, |k, c| {
            listed.push((k.to_vec(), c));
            true
        })
        .unwrap();
    let expect: Vec<(Vec<u8>, u64)> = want
        .iter()
        .map(|(k, vs)| (k.clone(), vs.len() as u64))
        .collect();
    assert_eq!(
        (n, listed),
        (want.len(), expect),
        "the sparse reader's dictionary"
    );
}

/// The source a reader was opened over.
fn blob_source<B: Bytes>(blob: &Blob<B>) -> &B {
    blob.source()
}

/// A key section's checksum row is the one check of its records a reader
/// makes, and the open is where a reader that holds the section whole makes
/// it. A source that lends by the piece is not asked for its section whole
/// at the open, which is what its kind is for; where it has checked what it
/// lends itself (`Bytes::authenticated`, a paged mapping's tag over every
/// chunk) the row is skipped, and where it has not the row is verified
/// there all the same, a piece an ask: a flipped byte of the records with
/// the block checksums whole fails that open, as it fails a mapped file's,
/// and opens over a source that says it checked it.
#[test]
fn a_source_by_the_piece_that_checks_nothing_has_its_row_verified_at_open() {
    let path = common::scratch("piecewise-unchecked-row").join("segment.supdb");
    build_opts(&path, 3000, false, 256, false);
    let clean = std::fs::read(&path).unwrap();
    let mapped = unsafe { MmapBytes::open(&path) }.unwrap();
    assert!(!mapped.authenticated(), "a mapped file checks nothing");
    let empty = path.with_file_name("empty");
    std::fs::write(&empty, b"").unwrap();
    assert!(
        !unsafe { MmapBytes::open(&empty) }.unwrap().authenticated(),
        "an empty mapped file checks nothing either"
    );
    assert!(!VecBytes(Vec::new()).authenticated());
    assert!(!Piecewise::new(Vec::new(), 64).authenticated());
    assert!(Advised::new(Piecewise::checked(Vec::new(), 64)).authenticated());
    let (key_off, key_len) = {
        let b = Blob::open(mapped).expect("blob open");
        assert!(b.index_checksummed(), "a segment's index carries a row");
        (b.index_offset() as usize, b.index_bytes())
    };
    let piece = 1usize << supdb::flatindex::PIECE_SHIFT;
    assert!(
        key_len > 4 * piece,
        "the fixture's key section spans several pieces: {key_len}"
    );
    // The pieces are cut at the file's offsets, not the section's: a
    // section that began on a piece would read the same either way.
    assert_ne!(
        key_off % piece,
        0,
        "the key section starts off a piece boundary"
    );
    let crc_off = supdb::flatindex::Header::parse(&clean[key_off..key_off + key_len])
        .expect("the section's header")
        .crc_off;
    assert!(crc_off > 0 && crc_off < key_len);
    let off_verify = BlobOptions {
        verify_index: false,
        ..BlobOptions::default()
    };
    let mut tried = 0;
    for i in 1..13 {
        let at = key_off + i * key_len / 13;
        let mut bytes = clean.clone();
        bytes[at] ^= 0x40;
        tried += 1;
        let whole = refusal(Blob::open(VecBytes(bytes.clone())));
        assert!(
            whole.is_some(),
            "a flip at section offset {} opened whole",
            at - key_off
        );
        assert_eq!(
            refusal(Blob::open(Piecewise::new(bytes.clone(), 4080))),
            whole,
            "a flip at section offset {} opened over a source by the piece that checks nothing, \
             or was refused for another piece",
            at - key_off
        );
        assert!(
            Blob::open(Piecewise::checked(bytes.clone(), 4080)).is_ok(),
            "a flip at section offset {} was checked over a source that checked it",
            at - key_off
        );
        // A wrapper says what the source it wraps says.
        assert!(
            Blob::open(Advised::new(Piecewise::checked(bytes.clone(), 4080))).is_ok(),
            "a flip at section offset {} was checked through a wrapper of a source that checked it",
            at - key_off
        );
        // With the row's verification off, nothing checks it.
        assert!(
            Blob::open_with(VecBytes(bytes.clone()), off_verify).is_ok()
                && Blob::open_with(Piecewise::new(bytes, 4080), off_verify).is_ok(),
            "a flip at section offset {} was checked with the row's verification off",
            at - key_off
        );
    }
    assert_eq!(tried, 12);
    // Every piece's compare is reached, the first and the last above all:
    // a byte of each, its last, flipped, the whole reader's refusal naming
    // that piece and the reader by the piece's the same. The first piece is
    // short, the section not starting on a piece, and its last byte lies
    // past the header, so the refusal is the row's; the last piece's last
    // byte is the one before the row.
    let shift = supdb::flatindex::Header::parse(&clean[key_off..key_off + key_len])
        .expect("the section's header")
        .piece_shift;
    let cut: Vec<(usize, usize)> =
        supdb::flatindex::pieces(crc_off, shift, key_off as u64).collect();
    assert!(cut.len() > 4, "the fixture spans several pieces");
    assert!(
        cut[0].1 < piece && cut[0].1 > supdb::flatindex::HEADER_BYTES,
        "the first piece is short and holds bytes past the header: {:?}",
        cut[0]
    );
    assert_eq!(
        cut[cut.len() - 1].1,
        crc_off,
        "the last piece ends at the row"
    );
    for (p, &(_, end)) in cut.iter().enumerate() {
        let mut bytes = clean.clone();
        bytes[key_off + end - 1] ^= 0x40;
        let whole = refusal(Blob::open(VecBytes(bytes.clone())));
        assert!(
            whole
                .as_deref()
                .is_some_and(|m| m.ends_with(&format!("mismatch in piece {p}"))),
            "a flip at the end of piece {p} is refused by the whole reader for it: {whole:?}"
        );
        assert_eq!(
            refusal(Blob::open(Piecewise::new(bytes, 4080))),
            whole,
            "a flip at the end of piece {p} of {} opened over a source by the piece \
             that checks nothing, or was refused for another piece",
            cut.len()
        );
    }
    // A piece or the row the source will not lend fails the open, and is
    // not asked for at an open that verifies nothing.
    // The piece a byte of the section lies in, cut at the file's offsets.
    let first = piece - key_off % piece;
    let piece_of = |x: usize| {
        if x < first {
            0
        } else {
            1 + (x - first) / piece
        }
    };
    for (what, at, names) in [
        (
            "a piece of the records",
            key_off + key_len / 2,
            Some(piece_of(key_len / 2)),
        ),
        ("the row", key_off + crc_off + 1, None),
    ] {
        let said = refusal(Blob::open(Piecewise::refusing(
            clean.clone(),
            4080,
            at as u64,
        )));
        assert!(said.is_some(), "{what} not lent opened");
        if let Some(p) = names {
            assert!(
                said.as_deref()
                    .is_some_and(|m| m.ends_with(&format!("piece {p}"))),
                "{what} not lent: {said:?}, not piece {p}"
            );
        }
        assert!(
            Blob::open_with(
                Piecewise::refusing(clean.clone(), 4080, at as u64),
                off_verify
            )
            .is_ok(),
            "{what}: the refusal is the verification's"
        );
    }
    // The clean file opens over both, and the one that checks nothing is
    // asked for every byte of its section, no more than a piece an ask.
    let unchecked = Blob::open(Piecewise::new(clean.clone(), 4080)).expect("clean open");
    let (asked, longest) = (
        blob_source(&unchecked).asked(),
        blob_source(&unchecked).longest(),
    );
    assert!(
        asked as usize >= key_len - 4 * key_len.div_ceil(piece) && longest as usize <= piece,
        "the row's verification asked for {asked} bytes of a section of {key_len}, \
         {longest} at most in one ask"
    );
    let checked = Blob::open(Piecewise::checked(clean.clone(), 4080)).expect("clean open");
    assert!(blob_source(&checked).asked() < 4096);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// What an open's refusal said, or `None` where it opened.
fn refusal<B: Bytes, E: std::fmt::Display>(open: Result<Blob<B>, E>) -> Option<String> {
    open.err().map(|e| e.to_string())
}

/// The row's word is held whole: a change to a piece whose CRC32C differs
/// from the row's word in its top byte alone is refused over a source by
/// the piece that checks nothing, as over a whole one. A flip of one byte
/// changes every byte of the CRC but by a chance of one in sixteen
/// million, so the flips of the test above cannot tell a compare of three
/// bytes from one of four; this change is forged for it, from the CRC's
/// linearity: a set of bits of one piece whose deltas cancel in the low
/// three bytes.
#[test]
fn a_piece_whose_crc_moves_in_its_top_byte_alone_is_refused_by_the_piece() {
    let path = common::scratch("piecewise-top-byte").join("segment.supdb");
    build_opts(&path, 3000, false, 256, false);
    let clean = std::fs::read(&path).unwrap();
    let (key_off, key_len) = {
        let b = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
        (b.index_offset() as usize, b.index_bytes())
    };
    let hdr = supdb::flatindex::Header::parse(&clean[key_off..key_off + key_len])
        .expect("the section's header");
    let pieces: Vec<(usize, usize)> =
        supdb::flatindex::pieces(hdr.crc_off, hdr.piece_shift, key_off as u64).collect();
    assert!(pieces.len() > 4, "the fixture spans several pieces");
    let (a, b) = pieces[pieces.len() / 2];
    // The CRC's change for one bit flipped at byte `p` of the piece, `bit`
    // of it: the register's linear part from that byte to the piece's end.
    let len = b - a;
    let delta = |p: usize, bit: u32| {
        let mut c = 1u32 << bit;
        for _ in 0..8 * (len - p) {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0x82F6_3B78
            } else {
                c >> 1
            };
        }
        c
    };
    // Gaussian elimination over the low 24 bits of the last eight bytes'
    // sixty-four bits: the first combination that cancels there and not
    // in the top byte.
    let mut basis: Vec<(u32, u64)> = Vec::new();
    let mut found = None;
    for j in 0..64u32 {
        let (p, bit) = (len - 8 + (j / 8) as usize, j % 8);
        let d = delta(p, bit);
        let (mut low, mut mask) = (d & 0xFF_FFFF, 1u64 << j);
        for &(bl, bm) in &basis {
            if low ^ bl < low {
                low ^= bl;
                mask ^= bm;
            }
        }
        if low == 0 {
            let full = (0..64)
                .filter(|k| mask >> k & 1 != 0)
                .fold(0, |x, k| x ^ delta(len - 8 + (k / 8) as usize, k % 8));
            if full >> 24 != 0 {
                found = Some(mask);
                break;
            }
            continue;
        }
        basis.push((low, mask));
        basis.sort_by_key(|x| std::cmp::Reverse(x.0));
    }
    let mask = found.expect("a combination of bits that cancels in the low three bytes");
    let mut bytes = clean.clone();
    for k in (0..64).filter(|k| mask >> k & 1 != 0) {
        bytes[key_off + a + len - 8 + (k / 8) as usize] ^= 1 << (k % 8);
    }
    let crc = |s: &[u8]| {
        let mut c = !0u32;
        for &x in s {
            c ^= u32::from(x);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0x82F6_3B78
                } else {
                    c >> 1
                };
            }
        }
        !c
    };
    let moved = crc(&clean[key_off + a..key_off + b]) ^ crc(&bytes[key_off + a..key_off + b]);
    assert!(
        moved & 0xFF_FFFF == 0 && moved != 0,
        "the forged change moves the piece's CRC in its top byte alone: {moved:#010x}"
    );
    let whole = refusal(Blob::open(VecBytes(bytes.clone())));
    assert!(
        whole
            .as_deref()
            .is_some_and(|m| m.ends_with(&format!("piece {}", pieces.len() / 2))),
        "the whole reader refuses the forged piece: {whole:?}"
    );
    assert_eq!(
        refusal(Blob::open(Piecewise::new(bytes, 4080))),
        whole,
        "the forged piece opened over a source by the piece that checks nothing"
    );
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// An advice a reader gave its source, by its kind and its range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Advice {
    Willneed(u64, usize),
    Dontneed(u64, usize),
}

/// A source that answers as the one it wraps and records every advice it
/// is given (`advise_willneed`, `advise_dontneed_range`), so that two
/// readers over the same bytes, one that lends whole and one by the piece,
/// can be held to asking for the same ranges. It says the bytes of one
/// range are resident (`resident_at`, `resident_share`), none by default,
/// so that an ask is held to being skipped over resident pages and only
/// there.
struct Advised<B> {
    inner: B,
    said: std::sync::Mutex<Vec<Advice>>,
    resident: std::sync::Mutex<(u64, u64)>,
}

impl<B> Advised<B> {
    fn new(inner: B) -> Advised<B> {
        Advised {
            inner,
            said: std::sync::Mutex::new(Vec::new()),
            resident: std::sync::Mutex::new((0, 0)),
        }
    }

    /// The bytes `a..b` said to be resident from now on.
    fn resident(&self, a: u64, b: u64) {
        *self.resident.lock().unwrap() = (a, b);
    }

    fn take(&self) -> Vec<Advice> {
        std::mem::take(&mut *self.said.lock().unwrap())
    }
}

impl<B: Bytes> Bytes for Advised<B> {
    fn len(&self) -> u64 {
        self.inner.len()
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        self.inner.read_at(off, dst)
    }
    fn slice_at(&self, off: u64, len: usize) -> Option<&[u8]> {
        self.inner.slice_at(off, len)
    }
    fn piecewise(&self) -> bool {
        self.inner.piecewise()
    }
    fn authenticated(&self) -> bool {
        self.inner.authenticated()
    }
    fn piece_end(&self, off: u64) -> u64 {
        self.inner.piece_end(off)
    }
    fn advise_willneed(&self, off: u64, len: usize) -> usize {
        self.said.lock().unwrap().push(Advice::Willneed(off, len));
        len
    }
    fn advise_dontneed_range(&self, off: u64, len: usize) {
        self.said.lock().unwrap().push(Advice::Dontneed(off, len));
    }
    fn resident_at(&self, off: u64) -> Option<bool> {
        let (a, b) = *self.resident.lock().unwrap();
        (a <= off && off < b).then_some(true)
    }
    fn resident_share(&self, off: u64, len: usize) -> Option<f64> {
        let (a, b) = *self.resident.lock().unwrap();
        (a <= off && off.saturating_add(len as u64) <= b).then_some(1.0)
    }
}

/// What a reader answers and advises for the ranks of a segment: every
/// record's offset, the record region's place, and the asks of
/// a fixed set of calls, each with the advice it gave.
type AdviceTrace = (
    Vec<Option<u64>>,
    Option<(u64, usize)>,
    Vec<(usize, Vec<Advice>)>,
);

fn advice_trace<B: Bytes>(blob: &Blob<Advised<B>>) -> AdviceTrace {
    let keys = blob.keys();
    let offsets: Vec<Option<u64>> = (0..keys + 2).map(|r| blob.record_offset(r)).collect();
    let place = blob.record_region_place();
    let src = blob_source(blob);
    let _ = src.take();
    let mut calls = Vec::new();
    for (rank, n, cap) in [
        (0, keys, usize::MAX),
        (0, 1, usize::MAX),
        (keys / 2, 10, 64),
        (keys / 3, 40, 1 << 20),
        (keys - 1, 5, 1 << 20),
        (keys, 3, 1 << 20),
        (keys / 2, 4, 0),
    ] {
        let got = blob.willneed_ranks(rank, n, cap);
        calls.push((got, src.take()));
    }
    for (rank, n) in [(0, keys), (0, 0), (keys / 3, 20), (keys - 1, 9), (keys, 1)] {
        let got = blob.willneed_dir(rank, n);
        calls.push((got, src.take()));
    }
    (offsets, place, calls)
}

/// The advice a reader asks of its source for a span of ranks or of
/// directory words, and the file offset of a record, answer the same for
/// a source that lends by the piece as for one that lends whole, and the
/// same offsets as the file itself says: the record's key at its offset,
/// and the directory word the ask for a rank's word starts at naming that
/// record. A reader by the piece once answered nothing to all of them, so
/// that every ask ahead and every drop behind of a store under a cipher
/// was a call that did nothing.
#[test]
fn the_advice_by_rank_answers_the_same_for_a_source_by_the_piece() {
    for (name, compact) in [("plain", false), ("compact", true)] {
        let path = common::scratch(&format!("advice-{name}")).join("segment.supdb");
        let want = build_opts(&path, 600, false, 256, compact);
        let raw = std::fs::read(&path).unwrap();
        let keys = want.len();
        let mapped = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
        let whole = Blob::open(Advised::new(VecBytes(raw.clone()))).expect("open whole");
        assert!(!blob_source(&whole).piecewise() && whole.zero_copy());
        let whole_trace = advice_trace(&whole);
        // A reader that copied its section at the open answers as the one
        // that lends it.
        let copied = Blob::open(Advised::new(Copying(raw.clone()))).expect("open copying");
        assert!(!blob_source(&copied).piecewise() && !copied.zero_copy());
        let copied_trace = advice_trace(&copied);
        holds_to_the_file(
            &format!("{name}, copied"),
            &copied,
            &copied_trace,
            &raw,
            &want,
            &mapped,
        );
        assert_eq!(copied_trace, whole_trace, "{name}: the copying reader");
        for piece in [24, 64, 4080] {
            let blob = Blob::open(Advised::new(Piecewise::new(raw.clone(), piece)))
                .expect("open by the piece");
            assert!(blob_source(&blob).piecewise());
            let before = blob_source(&blob).inner.asked();
            let trace = advice_trace(&blob);
            let asked = blob_source(&blob).inner.asked() - before;
            let (offsets, place, calls) = &trace;
            // What the calls read they asked the source for by the piece:
            // a few words of the directory and the header a call, never the
            // key section whole, which a reader that borrowed it whole would
            // ask for at every call.
            let region = place.map_or(0, |(_, l)| l as u64);
            assert!(
                asked < region / 4,
                "{name}, pieces of {piece}: asked for {asked} bytes, the region is {region}"
            );
            for (r, off) in offsets.iter().enumerate() {
                assert_eq!(
                    off.is_some(),
                    r < keys,
                    "{name}, pieces of {piece}: record offset at {r}"
                );
            }
            assert!(place.is_some(), "{name}, pieces of {piece}: region place");
            for (i, (got, said)) in calls.iter().enumerate().take(4) {
                assert!(
                    *got > 0 && !said.is_empty(),
                    "{name}, pieces of {piece}: ask {i} answered {got} with {said:?}"
                );
            }
            holds_to_the_file(
                &format!("{name}, pieces of {piece}"),
                &blob,
                &trace,
                &raw,
                &want,
                &mapped,
            );
            assert_eq!(
                trace, whole_trace,
                "{name}, pieces of {piece}: the piece reader against the whole one"
            );
        }
        holds_to_the_file(name, &whole, &whole_trace, &raw, &want, &mapped);
    }
}

/// An ask ahead over a span (`Blob::willneed_at`) is skipped where the
/// span's first page is resident for a source that lends whole, whose
/// pages the kernel reads ahead in order from there, and is the span
/// whatever its first page for one that lends by the piece, which answers
/// an ask for what of the span it does not hold and holds what its cache
/// has not given back, a unit here and there: a merge under a cipher read
/// half its ciphertext a page a fault with the first page standing for
/// the window.
#[test]
fn an_ask_ahead_over_a_source_by_the_piece_is_the_span_whatever_its_first_page() {
    fn ask<B: Bytes>(
        blob: &Blob<Advised<B>>,
        at: u64,
        len: usize,
        first: bool,
    ) -> (usize, Vec<Advice>) {
        let src = blob_source(blob);
        let _ = src.take();
        src.resident(if first { at } else { 0 }, if first { at + 1 } else { 0 });
        let n = blob.willneed_at(at, len);
        src.resident(0, 0);
        (n, src.take())
    }
    let path = common::scratch("ask-whole").join("segment.supdb");
    build_opts(&path, 600, false, 256, false);
    let raw = std::fs::read(&path).unwrap();
    let whole = Blob::open(Advised::new(VecBytes(raw.clone()))).expect("open whole");
    let pieces =
        Blob::open(Advised::new(Piecewise::new(raw.clone(), 4080))).expect("open by the piece");
    assert!(blob_source(&pieces).piecewise() && !blob_source(&whole).piecewise());
    let (at, len) = whole.record_region_place().expect("a record region");
    let len = len.min(1 << 20);
    assert!(len > 8192, "a span of several pages: {len}");
    assert_eq!(
        ask(&whole, at, len, true),
        (0, vec![]),
        "whole, first page resident"
    );
    assert_eq!(
        ask(&whole, at, len, false),
        (len, vec![Advice::Willneed(at, len)]),
        "whole, nothing resident"
    );
    for first in [true, false] {
        assert_eq!(
            ask(&pieces, at, len, first),
            (len, vec![Advice::Willneed(at, len)]),
            "by the piece, first page resident {first}"
        );
    }
    assert_eq!(ask(&pieces, at, 0, false), (0, vec![]), "an empty span");
    let _ = std::fs::remove_file(&path);
}

/// A reader's answers held to the file they are about: each record's key
/// at its offset, the offsets a mapped reader answers, the region's place
/// its span, every ask over ranks inside the region and each directory ask
/// at the word that names its rank's record.
fn holds_to_the_file<B: Bytes>(
    name: &str,
    blob: &Blob<Advised<B>>,
    trace: &AdviceTrace,
    raw: &[u8],
    want: &[(Vec<u8>, Vec<Vec<u8>>)],
    mapped: &Blob<MmapBytes>,
) {
    let keys = want.len();
    // The offsets are the file's: each record's key lies at its offset,
    // and they are the ones a mapped reader answers.
    let (offsets, place, calls) = trace;
    for (r, (key, _)) in want.iter().enumerate() {
        let off = offsets[r].expect("a record's offset") as usize;
        let near = &raw[off..(off + key.len() + 16).min(raw.len())];
        assert!(
            near.windows(key.len()).any(|w| w == key.as_slice()),
            "{name}: record {r}'s key is not at its offset {off}"
        );
        assert_eq!(offsets[r], mapped.record_offset(r), "{name}: mapped at {r}");
    }
    let span = mapped
        .record_region_place()
        .map(|(o, l)| (o, l as u64))
        .expect("the region's place");
    assert_eq!(
        place.map(|(o, l)| (o, l as u64)),
        Some(span),
        "{name}: the region's place is the mapped reader's"
    );
    assert_eq!(
        Some(span.0),
        offsets[0],
        "{name}: the region starts at rank 0"
    );
    // The span a raw point read touches, from the hash slots through the
    // records, is the header's, whoever holds the section: it holds the
    // record region and lies in the file.
    let read = blob.raw_read_span().expect("a raw read's span");
    assert_eq!(
        Some(read),
        mapped.raw_read_span(),
        "{name}: a raw read's span"
    );
    assert!(
        read.0 <= span.0
            && span.0 + span.1 <= read.0 + read.1
            && read.0 + read.1 <= raw.len() as u64,
        "{name}: the read span {read:?} against the region {span:?}"
    );
    // Every ask over ranks lies in the record region, and asks for
    // something; past the last rank there is nothing to ask for.
    for (got, said) in &calls[..7] {
        for a in said {
            let Advice::Willneed(o, l) = *a else {
                panic!("{name}: an ask over ranks gave {a:?}");
            };
            assert!(
                o >= span.0 && o + l as u64 <= span.0 + span.1 && l == *got && l > 0,
                "{name}: the ask {a:?} against the region {span:?}"
            );
        }
    }
    assert_eq!(
        calls[5],
        (0, Vec::new()),
        "{name}: an ask past the last rank"
    );
    assert_eq!(calls[6], (0, Vec::new()), "{name}: an ask of no bytes");
    for (got, said) in &calls[7..12] {
        for a in said {
            assert!(
                matches!(*a, Advice::Willneed(_, l) if l > 0 && l == *got),
                "{name}: a directory ask {a:?}"
            );
        }
    }
    // The ask for a rank's directory word starts at the word that names
    // the rank's record, read out of the file.
    let word = |o: u64| u32::from_le_bytes(raw[o as usize..o as usize + 4].try_into().unwrap());
    let dir_at = |rank: usize| match blob.willneed_dir(rank, 1) {
        0 => panic!("{name}: no ask for the directory word of rank {rank}"),
        _ => match blob_source(blob).take().as_slice() {
            [Advice::Willneed(o, 8)] => *o,
            other => panic!("{name}: the directory ask at {rank} was {other:?}"),
        },
    };
    let d0 = dir_at(0);
    for r in [1, keys / 3, keys - 2] {
        let d = dir_at(r);
        assert_eq!(d, d0 + 4 * r as u64, "{name}: directory word of {r}");
        assert_eq!(
            (word(d) - word(d0)) as u64,
            offsets[r].unwrap() - offsets[0].unwrap(),
            "{name}: the word at {d} names record {r}"
        );
    }
    // The asks over ranks start at the first rank's record.
    assert_eq!(
        calls[1].1.first(),
        Some(&Advice::Willneed(offsets[0].unwrap(), calls[1].0)),
        "{name}: the ask for rank 0"
    );
    // An ask whose first page is resident is skipped, by the residency of
    // the offset the ask would start at and of no other.
    let src = blob_source(blob);
    let o0 = offsets[0].unwrap();
    src.resident(o0, o0 + 1);
    assert_eq!(
        blob.willneed_ranks(0, 4, usize::MAX),
        0,
        "{name}: rank 0 resident"
    );
    assert!(
        blob.willneed_ranks(keys / 2, 4, usize::MAX) > 0,
        "{name}: rank {}",
        keys / 2
    );
    src.resident(d0, d0 + 1);
    assert_eq!(blob.willneed_dir(0, 1), 0, "{name}: word 0 resident");
    assert!(blob.willneed_dir(1, 1) > 0, "{name}: word 1 not resident");
    assert!(
        blob.willneed_ranks(0, 4, usize::MAX) > 0,
        "{name}: rank 0 again"
    );
    src.resident(0, 0);
    let _ = src.take();
}

/// Compact records, through a source that lends and one that copies: the
/// same answers as each other and as what was written, and the lending one
/// still copies nothing. The fixture's runs straddle the inline bound, so
/// the segment holds compact records, full ones for runs in blocks, and
/// both kinds of fixed and prefixed run.
#[test]
fn compact_records_read_the_same_through_both_sources() {
    let path = common::scratch("compact-agree").join("segment.supdb");
    let want = build_opts(&path, 700, false, 256, true);
    let full = common::scratch("compact-agree-full").join("segment.supdb");
    build_opts(&full, 700, false, 256, false);
    let (a, b) = (
        std::fs::metadata(&path).unwrap().len(),
        std::fs::metadata(&full).unwrap().len(),
    );
    assert!(
        a < b,
        "compact records make the file smaller: {a} against {b}"
    );
    let lending = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
    assert!(lending.zero_copy(), "the native path must not copy");
    reads_what_was_written(&lending, &want);
    let copying = Blob::open(Copying(std::fs::read(&path).unwrap())).expect("copying open");
    assert!(!copying.zero_copy());
    reads_what_was_written(&copying, &want);
}

#[test]
fn compressed_blocks_read_the_same_as_plain_ones() {
    // A compressed segment takes the chunked and solo arms of `with_extent`
    // that a plain one never reaches, and its inline runs stay uncompressed
    // in the key section either way.
    let path = common::scratch("compressed").join("segment.supdb");
    let want = build(&path, 200, true);
    let blob = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
    reads_what_was_written(&blob, &want);
}

#[test]
fn scanning_walks_the_dictionary_in_key_order_with_counts() {
    let path = common::scratch("scan").join("segment.supdb");
    let want = build(&path, 400, false);
    let blob = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");

    // From a prefix, in order, with each key's count.
    let mut seen: Vec<(Vec<u8>, u64)> = Vec::new();
    blob.scan_counts(b"term=", usize::MAX, |k, n| {
        seen.push((k.to_vec(), n));
        true
    })
    .expect("scan");
    assert_eq!(seen.len(), want.len());
    assert!(
        seen.windows(2).all(|w| w[0].0 < w[1].0),
        "a scan must be ordered"
    );
    for (k, n) in &seen {
        let expect = want.iter().find(|(wk, _)| wk == k).expect("known key");
        assert_eq!(*n, expect.1.len() as u64, "scan count matches read_all");
    }

    // Seeking into the middle starts where it says it does.
    let from = want[123].0.clone();
    let mut first = Vec::new();
    blob.scan_counts(&from, 1, |k, _| {
        first = k.to_vec();
        true
    })
    .unwrap();
    assert_eq!(first, from);

    // A limit is a limit.
    let mut n = 0;
    blob.scan_counts(b"term=", 10, |_, _| {
        n += 1;
        true
    })
    .unwrap();
    assert_eq!(n, 10);

    // Returning false stops the walk.
    let mut n = 0;
    blob.scan_counts(b"term=", usize::MAX, |_, _| {
        n += 1;
        n < 5
    })
    .unwrap();
    assert_eq!(n, 5);

    // The O(extents) form must agree key for key. The fixture's values are
    // `k:i` strings of varying length, so most keys are *not* fixed width and
    // must come back as None rather than as a wrong number -- which is the
    // half of this that matters.
    let mut fixed: Vec<(Vec<u8>, Option<u64>)> = Vec::new();
    blob.scan_counts_fixed(b"term=", usize::MAX, 3, |k, n| {
        fixed.push((k.to_vec(), n));
        true
    })
    .expect("scan fixed");
    assert_eq!(fixed.len(), seen.len(), "both scans visit the same keys");
    for ((k, got), (wk, want)) in fixed.iter().zip(seen.iter()) {
        assert_eq!(k, wk, "the two scans must walk in the same order");
        if let Some(got) = got {
            assert_eq!(got, want, "a count it claims must be the right one");
        }
    }
    assert!(
        fixed.iter().any(|(_, n)| n.is_none()),
        "this fixture has variable-width values, so the guard must fire somewhere"
    );

    // The full scan visits the same keys and every value under them.
    let mut pairs = 0usize;
    blob.scan(b"term=", usize::MAX, |_, _| pairs += 1).unwrap();
    let total: usize = want.iter().map(|(_, v)| v.len()).sum();
    assert_eq!(pairs, total);
}

/// Damage anywhere in the object must produce an error or a wrong-but-bounded
/// answer -- never a panic in the calling process, which for a library
/// embedded in a browser means the worker dying mid-query.
#[test]
fn damaged_objects_do_not_panic_the_caller() {
    let path = common::scratch("damage").join("segment.supdb");
    build(&path, 120, false);
    let clean = std::fs::read(&path).unwrap();

    let mut hit = 0;
    for seed in 0..600u64 {
        let mut bytes = clean.clone();
        // xorshift, so the damage is spread over the whole object rather than
        // clustered where a modulo would put it.
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        for _ in 0..3 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let at = (x as usize) % bytes.len();
            bytes[at] ^= 0xff;
        }
        let Ok(blob) = Blob::open(VecBytes(bytes)) else {
            hit += 1;
            continue;
        };
        // Whatever it answers, it must answer rather than abort.
        let _ = blob.count(b"term=00000005");
        let _ = blob.read_all(b"term=00000005", |_| {});
        let _ = blob.scan_counts(b"term=", 32, |_, _| true);
        let _ = blob.stored_bytes(b"term=00000005");
        let _ = blob.count_fixed(b"term=00000005", 4);
        hit += 1;
    }
    assert_eq!(hit, 600, "every trial must complete one way or the other");
}

/// The part of counting that is a real O(extents) count.
///
/// A posting list of fixed-width values -- four bytes of ordinal -- has a
/// count that falls out of the extent list with
/// no block touched. This checks the arithmetic against the walk on a segment
/// whose keys span one extent and many, and checks that a schema which is
/// *not* fixed width is refused rather than answered wrongly.
///
/// It also pins a property of the writer that the reader's shape depends on:
/// one `end()` emits one extent, and a run too large for a block takes a
/// block to itself so its values stay contiguous. Every extent list in a
/// segment therefore has length one, however long the run -- 20,000 four-byte
/// postings here against a 4 KiB block. `count_fixed` still sums per extent,
/// because a key read through `Db` has a run in each segment holding it, and
/// because a writer that started fragmenting runs would change what a point
/// read costs; this is where that change would surface.
#[test]
fn a_fixed_width_schema_counts_without_touching_a_block() {
    let path = common::scratch("fixed").join("segment.supdb");
    // Small blocks, so the largest run is many times a block: it must still
    // arrive as one extent.
    let opts = SegmentOptions {
        block_size: 4096,
        ..SegmentOptions::default()
    };
    let mut w = SegmentWriter::create(&path, &opts).expect("create");
    let mut want: Vec<(Vec<u8>, u64)> = Vec::new();
    for k in 0..400u32 {
        let key = format!("term={k:08}").into_bytes();
        // Deliberately across the extent boundary: 20,000 four-byte postings
        // do not fit one 4 KiB block.
        let n = [1u32, 5, 900, 20_000][(k % 4) as usize];
        w.begin(&key).expect("begin");
        for i in 0..n {
            w.value(&i.to_le_bytes());
        }
        w.end().expect("end");
        want.push((key, n as u64));
    }
    // One key whose values are not all the same width, to prove the guard.
    // It sorts after every `term=` key, so the writer's byte order holds.
    w.begin(b"zmixed").expect("begin");
    w.value(b"aaaa");
    w.value(b"bbbbbbbbbb");
    w.end().expect("end");
    w.finish(1).expect("finish");

    let blob = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
    for (key, n) in &want {
        assert_eq!(blob.count(key).unwrap(), *n, "the walk is the authority");
        assert_eq!(
            blob.count_fixed(key, 4),
            Some(*n),
            "count_fixed on {}",
            String::from_utf8_lossy(key)
        );
        assert_eq!(
            blob.lookup(key).map_or(0, |e| e.len()),
            1,
            "one run, one extent, whatever the block size: {}",
            String::from_utf8_lossy(key)
        );
    }
    // A run of two different widths declines rather than guesses.
    assert_eq!(blob.count(b"zmixed").unwrap(), 2);
    assert_eq!(blob.count_fixed(b"zmixed", 4), None);
    assert_eq!(blob.count_fixed(b"zmixed", 10), None);
}

/// The case that made `count_fixed` check `Ext::last` as well as divisibility.
///
/// Seventeen values of varying length whose bytes happen to divide exactly by
/// a stride of four: divisibility alone answers 23, confidently and wrongly.
/// `Ext::last` is the offset of the final record, which the format already
/// stores so that reading the newest value is O(1), and for 23 records of
/// stride 4 it would have to be 88 where it is actually 87. Two independent
/// quantities have to agree before a count is claimed.
///
/// Run against both encodings of the same run. A run this size lives in its
/// index record by default, and the guard has to hold there as well as in a
/// block -- an inline extent names `Ext::INLINE` rather than a block id, and
/// nothing else about the arithmetic changes, which is exactly the kind of
/// "nothing else changes" worth a test.
#[test]
fn a_count_from_the_extent_list_checks_two_quantities_not_one() {
    // "16:0".."16:16": ten values of four bytes and seven of five, each with
    // a one-byte length prefix, so 10*5 + 7*6 = 92 stored bytes -- exactly
    // 23 strides of 4.
    let key = b"term=00000016";
    for (name, inline_max) in [("guard-inline", 256), ("guard-block", 0)] {
        let path = common::scratch(name).join("segment.supdb");
        let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).expect("create");
        w.set_inline_max(inline_max);
        w.begin(key).expect("begin");
        for i in 0..17 {
            w.value(format!("16:{i}").as_bytes());
        }
        w.end().expect("end");
        w.finish(1).expect("finish");

        let blob = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
        assert_eq!(blob.count(key).unwrap(), 17, "the walk is the authority");
        assert_eq!(blob.stored_bytes(key) % 4, 0, "the trap needs divisibility");
        assert_eq!(
            blob.count_fixed(key, 3),
            None,
            "divisibility alone would have answered {} ({name})",
            blob.stored_bytes(key) / 4
        );
    }

    // The same key really is fixed width at its own width, and is answered.
    let path = common::scratch("guard-ok").join("segment.supdb");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).expect("create");
    w.begin(key).expect("begin");
    for i in 0..17u32 {
        w.value(&i.to_le_bytes());
    }
    w.end().expect("end");
    w.finish(1).expect("finish");
    let blob = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
    assert_eq!(blob.count_fixed(key, 4), Some(17));
}

/// A run whose length and last offset both suit a width its values do not
/// share is still not claimed: the extent says how many values the run
/// holds, and the count the width gives is held to it. Each key here passes
/// the other two checks with a count that is wrong.
#[test]
fn a_fixed_count_is_the_count_the_extent_states_or_none() {
    let keys: [(&[u8], &[usize]); 3] = [
        // 2 + 3 + 5 stored bytes, the last value at 5: two strides of five.
        (b"a", &[1, 2, 4]),
        // 10 + 5, the last at 10: three.
        (b"b", &[9, 4]),
        // 4 + 6 + 5, the last at 10: three, and three it is.
        (b"c", &[3, 5, 4]),
    ];
    for inline_max in [256, 0] {
        let path = common::scratch(&format!("fixed-stated-{inline_max}")).join("segment.supdb");
        let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).expect("create");
        w.set_inline_max(inline_max);
        for (key, widths) in keys {
            w.begin(key).expect("begin");
            for &n in widths {
                w.value(&vec![7u8; n]);
            }
            w.end().expect("end");
        }
        w.finish(1).expect("finish");
        let blob = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("open");
        for ((key, widths), wide) in keys.into_iter().zip([2u64, 3, 3]) {
            let e = blob.lookup(key).expect("the key")[0];
            assert!(!e.is_fixed(), "a run of mixed widths");
            assert_eq!(
                (u64::from(e.len), u64::from(e.last)),
                (wide * 5, (wide - 1) * 5),
                "the run suits {wide} values of four bytes"
            );
            let n = widths.len() as u64;
            assert_eq!(blob.count(key).unwrap(), n);
            let want = (n == wide).then_some(n);
            assert_eq!(blob.count_fixed(key, 4), want, "inline {inline_max}");
        }
        let mut got = Vec::new();
        blob.scan_counts_fixed(b"", 10, 4, |k, n| {
            got.push((k.to_vec(), n));
            true
        })
        .expect("scan");
        assert_eq!(
            got,
            [
                (b"a".to_vec(), None),
                (b"b".to_vec(), None),
                (b"c".to_vec(), Some(3))
            ]
        );
    }
}

/// The under-return the downstream requirements document reported: corrupt a
/// byte *inside* a data block and the store still opens cleanly -- the header,
/// key index and block table are untouched -- so the only place the damage can
/// surface is the read itself. It must surface as an error. An empty or
/// partial answer here is the browser quietly answering a different question,
/// which is the single thing this index may never do.
///
/// The engine side already held: `verify` fails the checksum and `read_all`
/// propagates it. What swallowed it was the JS glue comparing a wasm `u32`
/// failure sentinel (arriving as a signed -1) against 4294967295; this test
/// pins the native half, `web/test/node.mjs` pins the JS half.
#[test]
fn a_corrupted_block_byte_fails_the_read_rather_than_under_returning() {
    let path = common::scratch("corrupt-block").join("segment.supdb");
    let want = build(&path, 120, false);
    // k=4 holds 1,500 values: too many to live in its index record, so the
    // run is in a block and the damage has somewhere to land. A key whose run
    // is inline plans no fetch at all and could not be damaged this
    // way, which is the point of choosing deliberately.
    let key = want[4].0.clone();
    let clean = std::fs::read(&path).unwrap();

    // Find a byte inside the key's own extent -- not merely inside its block,
    // whose other chunks belong to other keys and are not verified by this
    // key's read. `ranges_for` names the extent's block as (off, stored), and
    // the extent's bytes start `e.off` into it.
    let blob = Blob::open(VecBytes(clean.clone())).expect("clean open");
    let exts = blob.lookup(&key).expect("key exists");
    assert_eq!(exts.len(), 1, "the fixture key must hold a single extent");
    let e = exts[0];
    let ranges = blob.ranges_for(&key).expect("plan");
    assert_eq!(ranges.len(), 1);
    // The plan is the 4 KiB chunks the run spans, starting at a chunk
    // boundary at or before the run, so the run begins `e.off % 4096` into
    // it. Flip its second byte: inside the run, inside the first chunk.
    let at = (ranges[0].0 + e.off as u64 % 4096 + 1) as usize;
    // A key that lives in a different block: verification granularity is the
    // chunk, and a neighbour sharing this one's chunk would rightly fail too.
    let overlaps = |p: &[(u64, u64)]| {
        p.iter()
            .any(|&(o, l)| ranges.iter().any(|&(ro, rl)| o < ro + rl && ro < o + l))
    };
    let (other, other_vals) = want
        .iter()
        .find(|(k, _)| {
            let p = blob.ranges_for(k).unwrap();
            !p.is_empty() && !overlaps(&p)
        })
        .expect("the fixture spans more than one chunk")
        .clone();
    drop(blob);

    let mut bytes = clean;
    bytes[at] ^= 0xff;
    let blob = Blob::open(VecBytes(bytes)).expect("damage inside a block does not stop the open");

    let err = blob
        .read_all(&key, |_| {})
        .expect_err("a checksum mismatch must fail the read, not empty it");
    assert!(
        err.to_string().contains("checksum"),
        "unhelpful error: {err}"
    );
    // The count does not touch the block: since format v5 it is read out of
    // the extent record, so damage inside the block cannot reach it and it
    // must still answer rather than fail.
    assert_eq!(
        blob.count(&key).expect("a count comes from the index"),
        want[4].1.len() as u64
    );
    // The *second* read of the same block is its own regression: the first
    // version of `Blob::verify` marked a chunk verified before comparing its
    // checksum, so one failed read poisoned the bitmap and the next read
    // served the corrupt bytes as already-verified.
    let err = blob
        .read_all(&key, |_| {})
        .expect_err("the failure must repeat, not report once and go quiet");
    assert!(
        err.to_string().contains("checksum"),
        "unhelpful error: {err}"
    );

    // A key in another block still answers: the damage is one block's, not
    // the file's.
    let mut got = Vec::new();
    blob.read_all(&other, |v| got.push(v.to_vec()))
        .expect("undamaged key");
    assert_eq!(got, other_vals);
}

#[test]
fn a_truncated_object_is_refused_at_open() {
    let path = common::scratch("truncated").join("segment.supdb");
    build(&path, 50, false);
    let clean = std::fs::read(&path).unwrap();
    let cut = clean[..clean.len() / 2].to_vec();
    let err = match Blob::open(VecBytes(cut)) {
        Ok(_) => panic!("a half file is not a checkpoint"),
        Err(e) => e,
    };
    assert!(
        err.to_string().contains("truncated") || err.kind() == supdb::ErrorKind::Damaged,
        "unhelpful error: {err}"
    );
}

#[test]
fn the_writer_stores_uniform_runs_without_prefixes() {
    // Format v6: a run whose values all share a width is stored back to back
    // with no varint prefixes and flagged `Ext::FIXED`; a mixed run is not.
    // The reader has to branch on the flag, and a run large enough to spill
    // to a block has to keep the flag across every extent it spans.
    let path = common::scratch("fixed-runs").join("segment.supdb");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).expect("create");
    let mut want: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
    let mut a = Vec::new();
    w.begin(b"fixed").expect("begin");
    for i in 0u32..2000 {
        let v = i.to_be_bytes().to_vec();
        w.value(&v);
        a.push(v);
    }
    w.end().expect("end");
    want.push((b"fixed".to_vec(), a));
    let mut b = Vec::new();
    w.begin(b"mixed").expect("begin");
    for i in 0u32..300 {
        let v = format!("{i}").into_bytes();
        w.value(&v);
        b.push(v);
    }
    w.end().expect("end");
    want.push((b"mixed".to_vec(), b));
    w.finish(1).expect("finish");

    let blob = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).unwrap();
    let ef = blob.lookup(b"fixed").unwrap();
    assert!(
        ef.iter().all(|e| e.is_fixed()),
        "a uniform run is stored fixed: {ef:?}"
    );
    assert_eq!(
        ef.iter().map(|e| e.len as u64).sum::<u64>(),
        8000,
        "no prefixes"
    );
    assert_eq!(blob.count_fixed(b"fixed", 4), Some(2000));
    assert_eq!(blob.stored_bytes(b"fixed"), 8000);
    let em = blob.lookup(b"mixed").unwrap();
    assert!(em.iter().all(|e| !e.is_fixed()));
    assert_eq!(
        blob.count_fixed(b"mixed", 4),
        None,
        "a mixed run declines rather than guessing"
    );
    reads_what_was_written(&blob, &want);
}

#[test]
fn a_walk_over_a_compressed_block_decompresses_each_chunk_once() {
    // `dec_buf` is a reused buffer, and for a long time that was all it was:
    // `with_run` decompressed the chunks covering one extent, handed them
    // out, and kept no record of what the buffer held. Extents are laid down
    // in key order and many share a chunk, so a walk decoded the same chunk
    // once per key -- about forty times over where a key holds one hundred
    // byte value and chunks are four kibibytes.
    //
    // Nothing is wrong with the bytes either way, which is why no correctness
    // check ever saw this and why the assertion below counts work instead.
    let path = common::scratch("dec-reuse").join("segment.supdb");
    // inline_max 0 keeps every run in a block. An inline run lives in the key
    // section and is never compressed, so a fixture that inlines measures
    // nothing at all.
    let want = build_with(&path, 400, true, 0);
    let blob = Blob::open(unsafe { MmapBytes::open(&path) }.expect("map")).expect("open");

    for (key, runs) in &want {
        let mut got: Vec<Vec<u8>> = Vec::new();
        blob.read_all(key, |v| got.push(v.to_vec())).expect("read");
        assert_eq!(&got, runs, "value bytes differ for {key:?}");
    }

    // One `with_run` per key, so without reuse this is exactly the key count
    // -- measured at 400 of 400. With it, 71. Half the keys is the line: it
    // cannot be reached by decoding per key, and it is not so tight that a
    // change in the fixture's run lengths trips it.
    let keys = want.len() as u64;
    let decodes = blob.decodes();
    assert!(keys >= 400, "{keys} keys: this proves nothing");
    assert!(
        decodes * 2 < keys,
        "{decodes} decompressions for {keys} keys: the walk is decoding the \
         same chunk once per key again"
    );
}

/// A source that copies, that counts the bytes asked of it below `below`
/// and spoils what the next of those asks answers, failing it, when told to.
struct Counted {
    bytes: Vec<u8>,
    below: u64,
    asked: std::sync::atomic::AtomicU64,
    fail: std::sync::atomic::AtomicBool,
}

impl Counted {
    fn over(path: &std::path::Path, below: u64) -> std::sync::Arc<Counted> {
        std::sync::Arc::new(Counted {
            bytes: std::fs::read(path).unwrap(),
            below,
            asked: Default::default(),
            fail: Default::default(),
        })
    }
}

struct CountedRef(std::sync::Arc<Counted>);

impl Bytes for CountedRef {
    fn len(&self) -> u64 {
        self.0.bytes.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        use std::sync::atomic::Ordering::Relaxed;
        if off >= 4096 && off < self.0.below {
            self.0.asked.fetch_add(dst.len() as u64, Relaxed);
            if self.0.fail.swap(false, Relaxed) {
                dst.fill(0xee);
                return Err(std::io::Error::other("told to fail"));
            }
        }
        dst.copy_from_slice(&self.0.bytes[off as usize..off as usize + dst.len()]);
        Ok(())
    }
}

/// Over a source that copies, a walk over the keys of a block asks for the
/// block's bytes once and not once a key, compressed and plain. What it
/// holds is said of the reader whose bytes they are, and a read that failed
/// leaves nothing held.
#[test]
fn a_walk_over_a_source_that_copies_fetches_a_block_once() {
    use std::sync::atomic::Ordering::Relaxed;
    for compress in [true, false] {
        let dir = common::scratch(&format!("fetch-once-{compress}"));
        // Two files alike in every place and different in every value.
        let build = |name: &str, salt: usize| {
            let path = dir.join(name);
            let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).expect("create");
            w.set_compress(compress);
            w.set_inline_max(0);
            let mut want = Vec::new();
            for i in 0..600usize {
                let key = format!("key{i:04}").into_bytes();
                let mut value = vec![(i + salt) as u8; 300];
                value[..150].fill_with({
                    let mut x = (i * 7919 + salt) as u32 | 1;
                    move || {
                        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        (x >> 24) as u8
                    }
                });
                w.begin(&key).unwrap();
                w.value(&value);
                w.end().unwrap();
                want.push((key, value));
            }
            w.finish(1).expect("finish");
            let blocks = stored_blocks(&path, &want);
            let end = blocks.iter().map(|&(at, n)| at + n).max().unwrap() as u64;
            let stored = end - blocks[0].0 as u64;
            let src = Counted::over(&path, end);
            let blob = Blob::open(CountedRef(src.clone())).expect("open");
            (blob, src, want, stored)
        };
        let (blob, src, want, stored) = build("a.supdb", 0);
        let (other, _, theirs, _) = build("b.supdb", 101);
        assert!(!blob.zero_copy() && blob.blocks() >= 2);
        let plain = want.iter().map(|(_, v)| v.len() as u64).sum::<u64>();
        assert_eq!(stored < plain * 3 / 4, compress, "{stored} of {plain}");

        let before = src.asked.load(Relaxed);
        let mut got = Vec::new();
        blob.scan(b"", 1000, |k, v| got.push((k.to_vec(), v.to_vec())))
            .expect("scan");
        assert!(got == want, "compress {compress}: the walk's answer");
        let asked = src.asked.load(Relaxed) - before;
        assert!(
            asked >= stored / 2 && asked <= 2 * stored,
            "compress {compress}: {asked} bytes asked for {stored} stored"
        );

        let get = |b: &Blob<CountedRef>, k: &[u8]| {
            let mut out = Vec::new();
            b.read_all(k, common::vf(&mut |v| out.push(v.to_vec())))
                .map(|_| out)
        };
        // One reader and then the other, at one place of the two files.
        for i in [0usize, 1, 2] {
            assert_eq!(get(&blob, &want[i].0).unwrap(), [want[i].1.clone()]);
            assert_eq!(get(&other, &theirs[i].0).unwrap(), [theirs[i].1.clone()]);
        }
        // A read that spoils the buffer and fails, and the same again.
        // Keys enough that some lie in one chunk and some across two.
        for i in 580..600usize {
            get(&blob, &want[i].0).expect("a key of the last block");
            src.fail.store(true, Relaxed);
            assert!(get(&blob, &want[i - 580].0).is_err());
            assert!(!src.fail.load(Relaxed), "the read asked, and failed");
            for i in [i, i - 580] {
                assert_eq!(get(&blob, &want[i].0).unwrap(), [want[i].1.clone()]);
            }
        }
    }
}

/// The walk by the piece over the common record -- values of one width,
/// inline -- answers as the mapping's for scans that cross several of its
/// windows of ranks: each window moves the rank by what it walked, and a
/// rank moved by the count walked since the scan began, or since anything
/// but the window's start, hands out the records of the wrong ranks from
/// the second window on. The shapes of `a_source_that_lends_by_the_piece_
/// answers_the_same` are records of mixed lengths, which that walk hands to
/// the general one at the first record, so they never reach a second window.
#[test]
fn a_walk_by_the_piece_across_its_windows_answers_as_the_mapped_one() {
    for compact in [false, true] {
        let path = common::scratch(&format!("piecewise-windows-{compact}")).join("segment.supdb");
        let opts = SegmentOptions {
            compact_records: compact,
            ..SegmentOptions::default()
        };
        let mut w = SegmentWriter::create(&path, &opts).expect("create");
        w.set_inline_max(256);
        let mut want = Vec::new();
        for k in 0..300usize {
            let key = format!("term={k:08}").into_bytes();
            let n = if k % 5 == 0 { 3 } else { 1 };
            w.begin(&key).expect("begin");
            let vals: Vec<Vec<u8>> = (0..n).map(|i| format!("{k:06}.{i}").into_bytes()).collect();
            for v in &vals {
                w.value(v);
            }
            w.end().expect("end");
            want.push((key, vals));
        }
        w.finish(1).expect("finish");
        let raw = std::fs::read(&path).unwrap();
        let mapped = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("blob open");
        for piece in [64, 4080, 1 << 16] {
            let blob = Blob::open(Piecewise::new(raw.clone(), piece)).expect("open by the piece");
            reads_what_was_written(&blob, &want);
            agree(&mapped, &blob);
            for from in [0usize, 1, 63, 64, 65, 130] {
                for limit in [65usize, 128, 200, usize::MAX] {
                    let (mut sa, mut sb) = (Vec::new(), Vec::new());
                    let na = mapped
                        .scan_at(from, limit, |k, v| sa.push((k.to_vec(), v.to_vec())))
                        .unwrap();
                    let nb = blob
                        .scan_at(from, limit, |k, v| sb.push((k.to_vec(), v.to_vec())))
                        .unwrap();
                    assert_eq!(
                        (na, sa),
                        (nb, sb),
                        "compact {compact}, pieces of {piece}: a scan of {limit} from rank {from}"
                    );
                }
            }
        }
    }
}

/// A source that lends whole until it is told to stop, and then lends
/// nothing and is not one that lends by the piece: a reader over it has
/// its key section neither whole nor by the piece.
struct StopsLending {
    bytes: Vec<u8>,
    lends: std::sync::atomic::AtomicBool,
}

impl Bytes for StopsLending {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        Copying(self.bytes.clone()).read_at(off, dst)
    }
    fn slice_at(&self, off: u64, len: usize) -> Option<&[u8]> {
        if !self.lends.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        let end = off.checked_add(len as u64)?;
        self.bytes.get(off as usize..usize::try_from(end).ok()?)
    }
}

/// A seek over a reader whose key section cannot be read, whole or by the
/// piece, answers the end: no key is at or after the query, and a scan
/// from there walks nothing.
#[test]
fn a_seek_over_a_section_that_does_not_read_answers_the_end() {
    let path = common::scratch("seek-unread").join("segment.supdb");
    let want = build_opts(&path, 300, false, 256, false);
    let src = StopsLending {
        bytes: std::fs::read(&path).unwrap(),
        lends: std::sync::atomic::AtomicBool::new(true),
    };
    let blob = Blob::open(src).expect("open while it lends");
    let keys = blob.keys();
    assert_eq!(blob.seek(&want[0].0), 0, "the first key, while it lends");
    blob.source()
        .lends
        .store(false, std::sync::atomic::Ordering::Relaxed);
    for (key, _) in want.iter().step_by(37) {
        assert_eq!(blob.seek(key), keys, "a seek with nothing to read");
    }
    assert_eq!(blob.seek(b""), keys);
}

#[test]
fn a_scan_hands_out_the_bytes_read_all_does() {
    // Every scan test before this one counted: pairs, or values a key. A
    // fast path that walks the record region and returns the right NUMBER
    // of entries with the wrong bytes passes all of them. This holds the
    // scan's (key, value) stream to `read_all` key by key, over the mixed
    // fixture -- runs that live in the record, runs that spill to a block,
    // runs of one value and of fifteen hundred -- so a walk that takes a
    // short cut for the common shape has to come back correctly for the
    // rest, mid-scan, in both directions.
    for compress in [false, true] {
        let path = common::scratch(if compress {
            "scan-bytes-lz4"
        } else {
            "scan-bytes"
        })
        .join("segment.supdb");
        let want = build(&path, 400, compress);
        let blob = Blob::open(unsafe { MmapBytes::open(&path) }.expect("map")).expect("open");

        let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        blob.scan(b"", usize::MAX, |k, v| got.push((k.to_vec(), v.to_vec())))
            .expect("scan");

        // Group the stream by key, keeping order.
        let mut keys: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
        for (k, v) in got {
            match keys.last_mut() {
                Some((last, vals)) if *last == k => vals.push(v),
                _ => keys.push((k, vec![v])),
            }
        }
        assert_eq!(
            keys.len(),
            want.len(),
            "compress={compress}: the scan visited {} keys of {}",
            keys.len(),
            want.len()
        );
        for ((k, vals), (wk, wvals)) in keys.iter().zip(&want) {
            assert_eq!(k, wk, "compress={compress}: keys out of order or missing");
            assert_eq!(vals, wvals, "compress={compress}: values differ for {k:?}");
            let mut via_read = Vec::new();
            blob.read_all(k, |v| via_read.push(v.to_vec()))
                .expect("read_all");
            assert_eq!(
                vals, &via_read,
                "compress={compress}: scan and read_all disagree for {k:?}"
            );
        }

        // And a bounded scan from the middle: the limit counts keys, the
        // start is exact, and the bytes are still the right ones.
        let from = &want[150].0;
        let mut seen: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let n = blob
            .scan(from, 20, |k, v| seen.push((k.to_vec(), v.to_vec())))
            .expect("scan");
        assert_eq!(n, 20, "compress={compress}: a limit of 20 keys");
        let mut at = 150usize;
        let mut i = 0usize;
        while i < seen.len() {
            let (wk, wvals) = &want[at];
            let run: Vec<Vec<u8>> = seen[i..i + wvals.len()]
                .iter()
                .map(|(_, v)| v.clone())
                .collect();
            assert!(seen[i..i + wvals.len()].iter().all(|(k, _)| k == wk));
            assert_eq!(&run, wvals, "compress={compress}: bytes differ at key {at}");
            i += wvals.len();
            at += 1;
        }
        assert_eq!(
            at, 170,
            "compress={compress}: the bounded scan covered keys 150..170"
        );
    }
}

/// A reader opened to verify its key section as its reads touch it lends
/// by the piece, and answers that its bytes are not all authenticated: its
/// checks are of the key section alone (`Bytes::authenticated`,
/// `Bytes::piecewise`, two questions).
#[test]
fn a_reader_checked_as_read_lends_by_the_piece_and_is_not_authenticated() {
    let path = common::scratch("checked-not-authenticated").join("segment.supdb");
    build_opts(&path, 3000, false, 256, false);
    let plain = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).unwrap();
    assert!(!plain.source().piecewise() && !plain.source().authenticated());
    let (blob, checks) = Blob::open_checked_as_read(
        unsafe { MmapBytes::open(&path) }.unwrap(),
        BlobOptions::default(),
    )
    .unwrap();
    assert!(
        checks.is_some(),
        "premise: the section checked as it is read"
    );
    assert!(blob.source().piecewise(), "lent by the piece");
    assert!(!blob.source().authenticated(), "checks of one section");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// One key's values through a reader, whichever of the three it is: what
/// the tests of a read inside a read and of a damaged chunk directory ask
/// of each, so that each is held to the others' answers.
trait KeyRead: Sync {
    fn name(&self) -> &'static str;
    /// `key`'s values, each handed to `f`.
    fn values(&self, key: &[u8], f: &mut dyn FnMut(&[u8])) -> supdb::Result<u64>;
    /// Every key from `from` on in key order, each value handed to `f`
    /// with its key from inside the reader's walk.
    fn walk(&self, from: &[u8], f: &mut dyn FnMut(&[u8], &[u8])) -> supdb::Result<()>;
    /// `key`'s values, copied out.
    fn get(&self, key: &[u8]) -> supdb::Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        self.values(key, &mut |v| out.push(v.to_vec()))?;
        Ok(out)
    }
}

impl KeyRead for Blob<MmapBytes> {
    fn name(&self) -> &'static str {
        "mapped"
    }
    fn values(&self, key: &[u8], f: &mut dyn FnMut(&[u8])) -> supdb::Result<u64> {
        self.read_all(key, common::vf(f))
    }
    fn walk(&self, from: &[u8], f: &mut dyn FnMut(&[u8], &[u8])) -> supdb::Result<()> {
        self.scan(from, usize::MAX, common::kv(f)).map(|_| ())
    }
}

impl KeyRead for Blob<Copying> {
    fn name(&self) -> &'static str {
        "copying"
    }
    fn values(&self, key: &[u8], f: &mut dyn FnMut(&[u8])) -> supdb::Result<u64> {
        self.read_all(key, common::vf(f))
    }
    fn walk(&self, from: &[u8], f: &mut dyn FnMut(&[u8], &[u8])) -> supdb::Result<()> {
        self.scan(from, usize::MAX, common::kv(f)).map(|_| ())
    }
}

impl<B: Bytes + Send + Sync> KeyRead for supdb::SparseBlob<B> {
    fn name(&self) -> &'static str {
        "sparse"
    }
    fn values(&self, key: &[u8], f: &mut dyn FnMut(&[u8])) -> supdb::Result<u64> {
        let mut found: Option<(Vec<supdb::index::Ext>, Vec<u8>)> = None;
        let mut next = key.to_vec();
        next.push(0);
        self.dictionary_walk(key, Some(&next), |_, e, t| {
            found = Some((e.to_vec(), t.to_vec()));
            false
        })?;
        match found {
            Some((exts, tail)) => self.read_exts(&exts, &tail, common::vf(f)),
            None => Ok(0),
        }
    }
    fn walk(&self, from: &[u8], f: &mut dyn FnMut(&[u8], &[u8])) -> supdb::Result<()> {
        let mut failed = None;
        self.dictionary_walk(from, None, |k, e, t| {
            failed = self.read_exts(e, t, common::vf(&mut |v| f(k, v))).err();
            failed.is_none()
        })?;
        failed.map_or(Ok(()), Err)
    }
}

impl KeyRead for Blob<Told> {
    fn name(&self) -> &'static str {
        "told"
    }
    fn values(&self, key: &[u8], f: &mut dyn FnMut(&[u8])) -> supdb::Result<u64> {
        self.read_all(key, common::vf(f))
    }
    fn walk(&self, from: &[u8], f: &mut dyn FnMut(&[u8], &[u8])) -> supdb::Result<()> {
        self.scan(from, usize::MAX, common::kv(f)).map(|_| ())
    }
}

impl KeyRead for Blob<Piecewise> {
    fn name(&self) -> &'static str {
        "by the piece"
    }
    fn values(&self, key: &[u8], f: &mut dyn FnMut(&[u8])) -> supdb::Result<u64> {
        self.read_all(key, common::vf(f))
    }
    fn walk(&self, from: &[u8], f: &mut dyn FnMut(&[u8], &[u8])) -> supdb::Result<()> {
        self.scan(from, usize::MAX, common::kv(f)).map(|_| ())
    }
}

/// The three readers over one file, and the first again over a source that
/// lends its sections by the piece, as a store's under a cipher does.
fn three_readers(path: &Path) -> Option<[Box<dyn KeyRead>; 4]> {
    let raw = std::fs::read(path).unwrap();
    Some([
        Box::new(Blob::open(unsafe { MmapBytes::open(path) }.expect("map")).ok()?),
        Box::new(Blob::open(Copying(raw.clone())).ok()?),
        Box::new(Blob::open(Piecewise::new(raw.clone(), 4096)).ok()?),
        Box::new(supdb::SparseBlob::open(VecBytes(raw)).ok()?),
    ])
}

/// A segment of compressed blocks whose every run lies in a block: `keys`
/// keys of one value each, five thousand bytes that say which key and which
/// offset they are, so that a chunk of another key, or of another place in
/// this one, reads as wrong. A value spans two chunks and a block holds
/// thirteen of them, so the keys lie in several blocks.
fn build_chunked(path: &Path, keys: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
    build_blocks(path, keys, true)
}

/// `build_chunked`, the blocks compressed or stored as they are.
fn build_blocks(path: &Path, keys: usize, compress: bool) -> Vec<(Vec<u8>, Vec<u8>)> {
    build_chunks_of(path, keys, compress, None)
}

/// `build_blocks`, its compressed blocks cut at `chunk` bytes where one is
/// given, and at the writer's own size otherwise.
fn build_chunks_of(
    path: &Path,
    keys: usize,
    compress: bool,
    chunk: Option<usize>,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut w = SegmentWriter::create(path, &SegmentOptions::default()).expect("create");
    if let Some(chunk) = chunk {
        w.set_chunk_bytes(chunk).expect("a chunk size");
    }
    w.set_compress(compress);
    w.set_inline_max(0);
    let mut want = Vec::new();
    for i in 0..keys {
        let key = format!("key{i:04}").into_bytes();
        let value: Vec<u8> = (0..5000usize).map(|at| (i * 37 + at / 96) as u8).collect();
        w.begin(&key).unwrap();
        w.value(&value);
        w.end().unwrap();
        want.push((key, value));
    }
    w.finish(1).expect("finish");
    want
}

/// A read made from inside a read's callback leaves every later read right.
///
/// The thread's decompression buffer is taken for the length of a read and
/// put back after its callback, and it says which block's chunks it holds.
/// A read from inside the callback found the buffer gone, decoded into one
/// of its own and said so, and the outer read then put its buffer back
/// under what the inner one had said of the other: the next read of the
/// inner read's key was served the outer buffer's bytes at that place, which
/// nothing had decoded, with `Ok`.
///
/// Every nesting of two and of three reads over keys of one chunk, of one
/// block and of two blocks, on each reader and across two readers, and
/// after each one every key read again: against what was written, and
/// against a reader of another kind that a thread of its own has read
/// nothing but that key through.
#[test]
fn a_read_inside_a_read_leaves_every_later_read_right() {
    let path = common::scratch("reenter").join("segment.supdb");
    let want = build_chunked(&path, 40);
    let readers = three_readers(&path).expect("open");
    {
        let blob = Blob::open(unsafe { MmapBytes::open(&path) }.expect("map")).expect("open");
        assert!(
            blob.blocks() >= 3,
            "{} blocks: no two keys lie apart",
            blob.blocks()
        );
        let before = blob.decodes();
        blob.read_all(&want[0].0, common::vf(&mut |_| {})).unwrap();
        assert!(
            blob.decodes() > before,
            "the fixture's blocks are not compressed"
        );
    }
    // Keys of one block's first chunks, of its later ones, and of others.
    let picks = [0usize, 1, 2, 5, 11, 13, 14, 27, 39];
    let all_right = |r: &dyn KeyRead, after: &str| {
        for (i, (key, value)) in want.iter().enumerate() {
            let got = r.get(key).expect("read");
            assert!(
                got.len() == 1 && &got[0] == value,
                "{}: key {i} reads wrongly with Ok after {after}",
                r.name()
            );
            let other = &readers[(picks.len() + i) % 3];
            let theirs = std::thread::scope(|s| s.spawn(|| other.get(key)).join().unwrap());
            assert_eq!(
                got,
                theirs.expect("read"),
                "{} against {}",
                r.name(),
                other.name()
            );
        }
    };
    for (ri, r) in readers.iter().enumerate() {
        let r: &dyn KeyRead = &**r;
        let other: &dyn KeyRead = &*readers[(ri + 1) % 3];
        for &a in &picks {
            for &b in &picks {
                // b inside a.
                let mut inner = Vec::new();
                r.values(&want[a].0, &mut |_| {
                    inner = r.get(&want[b].0).expect("inner")
                })
                .expect("outer");
                assert_eq!(inner, [want[b].1.clone()], "{}: {b} inside {a}", r.name());
                all_right(r, &format!("{b} inside {a}"));
                // b through another reader inside a.
                r.values(&want[a].0, &mut |_| {
                    inner = other.get(&want[b].0).expect("inner")
                })
                .expect("outer");
                assert_eq!(inner, [want[b].1.clone()]);
                all_right(r, &format!("{b} of {} inside {a}", other.name()));
                all_right(other, &format!("{b} inside {a} of {}", r.name()));
            }
        }
        // Three deep, and the outer read's own bytes after the inner ones.
        for w in picks.windows(3) {
            let (a, b, c) = (w[0], w[2], w[1]);
            let mut outer = Vec::new();
            r.values(&want[a].0, &mut |v| {
                r.values(&want[b].0, &mut |_| {
                    assert_eq!(r.get(&want[c].0).expect("innermost"), [want[c].1.clone()]);
                    assert_eq!(r.get(&want[b].0).expect("innermost"), [want[b].1.clone()]);
                })
                .expect("inner");
                outer = v.to_vec();
            })
            .expect("outer");
            assert_eq!(outer, want[a].1, "{}: the outer read's bytes", r.name());
            all_right(r, &format!("{c} inside {b} inside {a}"));
        }
        // A read of another key, and a walk, inside each step of a walk.
        let mut walked = Vec::new();
        r.walk(b"", &mut |k, v| {
            let b = (walked.len() * 7 + 3) % want.len();
            assert_eq!(r.get(&want[b].0).expect("inner"), [want[b].1.clone()]);
            if walked.len() % 9 == 4 {
                let mut inner = Vec::new();
                r.walk(&want[b].0, &mut |k, v| inner.push((k.to_vec(), v.to_vec())))
                    .expect("a walk inside a walk");
                assert_eq!(inner, want[b..], "{}: a walk inside a walk", r.name());
            }
            walked.push((k.to_vec(), v.to_vec()));
        })
        .expect("walk");
        assert_eq!(walked, want, "{}: a walk with reads inside it", r.name());
        all_right(r, "reads inside a walk");
    }
}

/// A read made as its thread ends, by a local that outlived the reader's
/// buffers, decodes into buffers of its own and answers.
#[test]
fn a_read_at_its_threads_end_answers() {
    common::a_read_at_the_threads_end("a_read_at_its_threads_end_answers", || {
        let path = common::scratch("at-exit").join("segment.supdb");
        let want = build_chunked(&path, 40);
        let bytes = std::fs::read(&path).unwrap();
        let mapped = Blob::open(unsafe { MmapBytes::open(&path) }.expect("map")).expect("open");
        let copying = Blob::open(common::Copying(bytes)).expect("open");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        // Of its chunks alone, so that a read past the first begins its
        // buffer there.
        let past = want.iter().any(|(k, _)| {
            let (exts, _) = mapped.lookup_full(k).expect("the key");
            exts.iter().any(|e| !e.is_inline() && e.off >= 4096)
        });
        assert!(past, "premise: a value past its block's first chunk");
        Box::new(move || {
            want.iter().all(|(k, v)| {
                let (mut a, mut b) = (Vec::new(), Vec::new());
                mapped
                    .read_all(k, common::vf(&mut |x| a.push(x.to_vec())))
                    .unwrap();
                copying
                    .read_all(k, common::vf(&mut |x| b.push(x.to_vec())))
                    .unwrap();
                a == [v.clone()] && a == b
            })
        })
    });
}

/// Where each compressed block of the file lies and how long it is stored,
/// which for a block compressed in chunks is where its chunk directory
/// begins: the stored bytes a read of each key's run fetches.
fn stored_blocks(path: &Path, keys: &[(Vec<u8>, Vec<u8>)]) -> Vec<(usize, usize)> {
    let blob = Blob::open(unsafe { MmapBytes::open(path) }.expect("map")).expect("open");
    let mut blocks = std::collections::BTreeSet::new();
    for (key, _) in keys {
        let (exts, _) = blob.lookup_full(key).expect("the key");
        for e in exts.iter().filter(|e| !e.is_inline()) {
            for (off, len) in blob.ranges_for_exts(&[*e]).expect("plan") {
                blocks.insert((off as usize, len as usize));
            }
        }
    }
    blocks.into_iter().collect()
}

/// A source whose bytes are another's from one read to the next, as a
/// cache's are that let a range go and fetched it again.
struct Told(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl Bytes for Told {
    fn len(&self) -> u64 {
        self.0.lock().unwrap().len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        let end = off as usize + dst.len();
        dst.copy_from_slice(&self.0.lock().unwrap()[off as usize..end]);
        Ok(())
    }
}

/// What a source that copies answers is checked each time it answers, and
/// a wrong answer is not kept: a block read right once is refused where its
/// bytes come back wrong, and read right once they come back right. Over
/// blocks stored as they are and compressed, in chunks and as one stream,
/// and over a walk of the sparse reader, whose records are read by range.
#[test]
fn an_answer_of_a_copying_source_is_checked_each_time_and_kept_only_right() {
    for (shape, compress, chunk) in [
        ("plain", false, None),
        ("chunks", true, None),
        ("stream", true, Some(64 << 10)),
    ] {
        let path = common::scratch(&format!("told-{shape}")).join("segment.supdb");
        let want = build_chunks_of(&path, 60, compress, chunk);
        let raw = std::fs::read(&path).unwrap();
        let bytes = std::sync::Arc::new(std::sync::Mutex::new(raw.clone()));
        let blob = Blob::open(Told(bytes.clone())).expect("open");
        let sparse = supdb::SparseBlob::open(Told(bytes.clone())).expect("open sparse");
        let (key, value) = &want[2];
        let far = &want[50].0;
        let plan = |k: &[u8]| blob.ranges_for(k).expect("plan");
        assert!(plan(key)[0] != plan(far)[0], "{shape}: two blocks");
        let (at, n) = plan(key)[0];
        let mut wrongs = vec![raw.clone()];
        for b in &mut wrongs[0][at as usize..(at + n) as usize] {
            *b ^= 0x5a;
        }
        // One bit of the block's first bytes, among which a stream holds
        // literals: it decodes, to other values.
        if shape != "chunks" {
            wrongs.extend((0..24).map(|i| {
                let mut wrong = raw.clone();
                wrong[at as usize + i] ^= 1;
                wrong
            }));
        }
        for (reader, r) in [("whole", &blob as &dyn KeyRead), ("sparse", &sparse)] {
            let who = format!("{shape}, {reader}");
            for (turn, wrong) in wrongs.iter().chain([&wrongs[0]]).enumerate() {
                assert_eq!(
                    r.get(key).expect(&who),
                    std::slice::from_ref(value),
                    "{who} {turn}"
                );
                // Another block in the thread's buffers.
                r.get(far).expect(&who);
                *bytes.lock().unwrap() = wrong.clone();
                for _ in 0..2 {
                    let e = r.get(key).expect_err(&who);
                    assert_eq!(e.kind(), supdb::ErrorKind::Damaged, "{who}: {e}");
                }
                *bytes.lock().unwrap() = raw.clone();
            }
        }
        // The records of the sparse reader: a digit of a key.
        let keys = |sparse: &supdb::SparseBlob<Told>| {
            let mut keys = Vec::new();
            sparse
                .dictionary_counts(b"", None, |k, _| {
                    keys.push(k.to_vec());
                    true
                })
                .map(|_| keys)
        };
        let whole: Vec<_> = want.iter().map(|(k, _)| k.clone()).collect();
        assert_eq!(keys(&sparse).unwrap(), whole);
        let from = blob.index_offset() as usize;
        let last = &want[59].0;
        let at = from
            + raw[from..]
                .windows(last.len())
                .position(|w| w == last.as_slice())
                .expect("the last key's record");
        bytes.lock().unwrap()[at + last.len() - 1] = b'z';
        let e = keys(&sparse).expect_err("another key under the row of the first");
        assert!(e.to_string().contains("checksum mismatch in piece"), "{e}");
        *bytes.lock().unwrap() = raw;
        assert_eq!(keys(&sparse).unwrap(), whole);
    }
}

/// Each field of a block's chunk directory, damaged one at a time, fails
/// the reads that reach it or leaves them right: never `Ok` with other
/// bytes.
///
/// The directory is the chunk size, the count of chunks, where each chunk's
/// stored bytes begin and end, and each chunk's checksum, which covers the
/// chunk's stored bytes and nothing of the directory. A count made smaller
/// than the chunks a read asked for was clamped to: the read decoded the
/// chunks the count allowed, none where its own lay past them, and handed
/// out whatever the buffer held there, with `Ok`.
///
/// Every field of every block's directory, each to a handful of other
/// values, through the three readers: each read is refused or is the bytes
/// written, and each field's damage is seen to reach a read, by a refusal.
#[test]
fn a_damaged_chunk_directory_fails_the_read_or_answers_right() {
    let dir = common::scratch("chunk-directory");
    let path = dir.join("segment.supdb");
    let want = build_chunked(&path, 15);
    let raw = std::fs::read(&path).unwrap();
    let blocks = stored_blocks(&path, &want);
    assert!(blocks.len() >= 2, "{} blocks", blocks.len());
    let word = |bytes: &[u8], at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let damaged = dir.join("damaged.supdb");
    let (mut files, mut most) = (0usize, 0usize);
    for &(at, stored) in &blocks {
        let (size, n) = (word(&raw, at), word(&raw, at + 4) as usize);
        assert_eq!(
            size, 4096,
            "the block at {at} is not one compressed in chunks"
        );
        assert!(
            n >= 2 && 8 + 4 * (2 * n + 1) < stored,
            "a directory of {n} chunks"
        );
        most = most.max(n);
        // The size, the count, n + 1 starts, n checksums.
        for field in 0..2 + (n + 1) + n {
            let at = at + 4 * field;
            let was = word(&raw, at);
            let mut to = vec![
                was ^ 1,
                was ^ 0x100,
                was ^ 0x8000_0000,
                was.wrapping_add(1),
                was.wrapping_sub(1),
                was.wrapping_mul(2),
                was / 2,
                0,
                1,
                u32::MAX,
            ];
            to.sort_unstable();
            to.dedup();
            to.retain(|&v| v != was);
            let mut refused = 0usize;
            for v in to {
                let mut bytes = raw.clone();
                bytes[at..at + 4].copy_from_slice(&v.to_le_bytes());
                std::fs::write(&damaged, &bytes).unwrap();
                files += 1;
                let Some(readers) = three_readers(&damaged) else {
                    refused += 1;
                    continue;
                };
                for r in readers.iter() {
                    for (i, (key, value)) in want.iter().enumerate() {
                        match r.get(key) {
                            Err(_) => refused += 1,
                            Ok(got) => assert!(
                                got.len() == 1 && &got[0] == value,
                                "{}: key {i} reads wrongly with Ok, word {field} of the \
                                 directory of {n} chunks at {at} moved from {was} to {v}",
                                r.name()
                            ),
                        }
                    }
                }
            }
            assert!(
                refused > 0,
                "word {field} of the directory of {n} chunks: no damage to it reached a read"
            );
        }
    }
    assert!(
        most >= 14 && files > 300,
        "{files} files, {most} chunks at most"
    );
}

/// A block table that names a block at the end of 64 bits fails the reads
/// of the block, for a block stored as it is and one compressed. The
/// table's words are covered by no checksum, and the place of a run in a
/// block stored as it is, is the block's offset and the run's chunk
/// summed: the sum passed the end of its word, which a build with overflow
/// checks stopped the process at. It wraps, and what is read there fails
/// the block's checksums.
#[test]
fn a_block_offset_at_the_end_of_its_word_is_refused() {
    for compress in [false, true] {
        let dir = common::scratch(&format!("block-offset-{compress}"));
        let path = dir.join("segment.supdb");
        let want = build_blocks(&path, 15, compress);
        let raw = std::fs::read(&path).unwrap();
        let blocks = stored_blocks(&path, &want);
        // The last block's offset. A read of a block stored as it is
        // fetches the chunks its run spans, so what is planned for the last
        // key begins some chunks into its block: the block's offset is the
        // one such number that is no multiple of a chunk, since the blocks
        // before it are not, and that the file holds, in its block table
        // and in each copy of it.
        let (start, _) = *blocks.last().unwrap();
        let (last, places) = (0..=16)
            .filter_map(|chunks| start.checked_sub(chunks * 4096))
            .filter(|at| at % 4096 != 0)
            .find_map(|at| {
                let word = (at as u64).to_le_bytes();
                let places: Vec<usize> = (0..raw.len() - 8)
                    .filter(|&i| raw[i..i + 8] == word)
                    .collect();
                (!places.is_empty()).then_some((at, places))
            })
            .expect("the table's word for the last block");
        assert!(
            compress || start > last,
            "the last key's run begins in its block's first chunk, and its place is no sum"
        );
        let damaged = dir.join("damaged.supdb");
        let (mut refused, mut unplanned) = (0, 0);
        let ends = [u64::MAX - 100, raw.len() as u64 - 1];
        for (at, end) in places
            .iter()
            .map(|&p| vec![p])
            .chain([places.clone()])
            .flat_map(|at| ends.map(|end| (at.clone(), end)))
        {
            let mut bytes = raw.clone();
            for p in at {
                bytes[p..p + 8].copy_from_slice(&end.to_le_bytes());
            }
            std::fs::write(&damaged, &bytes).unwrap();
            let Some(readers) = three_readers(&damaged) else {
                refused += 1;
                continue;
            };
            // A plan names bytes of the file or says why it cannot.
            let blob = Blob::open(VecBytes(bytes)).expect("as the readers opened");
            let keys: Vec<&[u8]> = want.iter().map(|(k, _)| k.as_slice()).collect();
            for plan in keys
                .iter()
                .map(|k| blob.ranges_for(k))
                .chain([blob.ranges_for_many(&keys)])
            {
                match plan {
                    Ok(ranges) => assert!(ranges
                        .iter()
                        .all(|&(off, n)| off.checked_add(n).unwrap() <= raw.len() as u64)),
                    Err(e) => {
                        assert_eq!(e.kind(), supdb::ErrorKind::Damaged, "{e}");
                        unplanned += 1;
                    }
                }
            }
            for r in readers.iter() {
                for (i, (key, value)) in want.iter().enumerate() {
                    match r.get(key) {
                        Err(_) => refused += 1,
                        Ok(got) => assert!(
                            got.len() == 1 && &got[0] == value,
                            "{}: key {i} reads wrongly with Ok",
                            r.name()
                        ),
                    }
                }
            }
        }
        assert!(
            refused > 0,
            "compress {compress}: the damage reached no read"
        );
        assert!(
            unplanned > 0,
            "compress {compress}: the damage reached no plan"
        );
    }
}

/// A file whose compressed blocks are cut at another chunk size than the
/// writer's own reads right through every reader: the size is the file's,
/// said once in its superblock, and each reader takes it from there.
#[test]
fn a_file_at_another_chunk_size_reads_right_on_every_reader() {
    // Sizes under a block's, so that a block is cut at them.
    for chunk in [512usize, 1024, 2048, 8192, 16_384] {
        let path = common::scratch(&format!("chunks-of-{chunk}")).join("segment.supdb");
        let want = build_chunks_of(&path, 30, true, Some(chunk));
        let raw = std::fs::read(&path).unwrap();
        // Premise: the blocks are cut at the size asked, by their own word.
        let blocks = stored_blocks(&path, &want);
        let cut = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap()) as usize;
        assert!(
            blocks.len() >= 2 && blocks.iter().all(|&(at, _)| cut(at) == chunk),
            "chunks of {chunk}: the blocks' own words"
        );
        let readers = three_readers(&path).expect("open");
        for (i, (key, value)) in want.iter().enumerate() {
            for r in readers.iter() {
                let got = r.get(key).expect("read");
                assert!(
                    got.len() == 1 && &got[0] == value,
                    "{}: key {i} of a file in chunks of {chunk}",
                    r.name()
                );
            }
        }
        // A read inside a read, at this size as at the writer's own.
        for r in readers.iter() {
            let mut inner = Vec::new();
            r.values(&want[1].0, &mut |_| {
                inner = r.get(&want[20].0).expect("inner")
            })
            .expect("outer");
            assert_eq!(inner, [want[20].1.clone()]);
            assert_eq!(r.get(&want[20].0).expect("after"), [want[20].1.clone()]);
            assert_eq!(r.get(&want[2].0).expect("after"), [want[2].1.clone()]);
        }
    }
    // A size no file names is refused by the writer.
    let path = common::scratch("chunks-of-none").join("segment.supdb");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).expect("create");
    for bytes in [0usize, 1, 256, 1000, 4097, 131_072] {
        let e = w.set_chunk_bytes(bytes).expect_err("a size no file names");
        assert!(
            e.to_string().contains("a chunk size is a power of two"),
            "{e}"
        );
    }
}

/// A block whose chunk size word is not its file's is refused, by its
/// words, whatever the word was moved to.
///
/// A chunk is stored as it is where its stored length is its place's
/// length and compressed otherwise, and its place's length follows the
/// chunk size, which the block says in a word no checksum covers. Moved to
/// a size that keeps the count of chunks and makes the compressed last
/// chunk's place exactly as long as its stored bytes, the word had those
/// bytes handed out as the chunk, their checksum matching: `Ok`, with
/// other bytes. The file says its chunk size in its superblock, under the
/// superblock's checksum, and the block's word is held to it.
#[test]
fn a_block_whose_chunk_size_is_not_its_files_is_refused() {
    let dir = common::scratch("chunk-size-word");
    let path = dir.join("segment.supdb");
    // Thirteen keys fill a block. The block after it is two chunks, and
    // its last chunk ends in four hundred bytes that do not compress and
    // then the last key, three hundred bytes that do: the key's run lies
    // inside the last chunk's stored bytes, wherever a chunk size that
    // keeps two chunks puts that chunk's place, and those stored bytes
    // are not the key's.
    let mut want = build_chunked(&dir.join("first.supdb"), 13);
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut before = vec![7u8; 4200];
    before.extend((0..400).map(|_| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as u8
    }));
    want.push((b"key0013".to_vec(), before));
    want.push((b"key0014".to_vec(), vec![9u8; 300]));
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).expect("create");
    w.set_compress(true);
    w.set_inline_max(0);
    for (key, value) in &want {
        w.begin(key).unwrap();
        w.value(value);
        w.end().unwrap();
    }
    w.finish(1).expect("finish");
    let raw = std::fs::read(&path).unwrap();
    let blocks = stored_blocks(&path, &want);
    let &(at, _) = blocks.last().unwrap();
    let word = |i: usize| u32::from_le_bytes(raw[at + 4 * i..at + 4 * i + 4].try_into().unwrap());
    let payload = 4900usize;
    assert_eq!((word(0), word(1)), (4096, 2), "a block of two chunks");
    // The last chunk's stored length, and the size under which its place
    // is that long.
    let last = (word(4) - word(3)) as usize;
    let fits = payload - last;
    assert!(
        (300..payload - 4096).contains(&last) && payload.div_ceil(fits) == 2,
        "the last chunk is compressed, {last} bytes, and a size of {fits} keeps two chunks"
    );
    let damaged = dir.join("damaged.supdb");
    for size in [fits, 4097, 4999, 2501, 8192, 1024, 1, 0, u32::MAX as usize] {
        let mut bytes = raw.clone();
        bytes[at..at + 4].copy_from_slice(&(size as u32).to_le_bytes());
        std::fs::write(&damaged, &bytes).unwrap();
        let readers = three_readers(&damaged).expect("the block is read at a read, not the open");
        for r in readers.iter() {
            for key in [&want[14].0, &want[13].0] {
                let e = match r.get(key) {
                    Err(e) => e,
                    Ok(got) => panic!(
                        "{}: a size word of {size}: Ok, and the bytes written: {}",
                        r.name(),
                        got == [want[14].1.clone()] || got == [want[13].1.clone()]
                    ),
                };
                assert!(
                    e.to_string()
                        .contains("the block's chunk size is not its file's")
                        || (size == 0 && e.to_string().contains("implausible chunk directory")),
                    "{}: a size word of {size}: {e}",
                    r.name()
                );
            }
            // The blocks it did not reach read as they did.
            assert_eq!(
                r.get(&want[3].0).expect("another block"),
                [want[3].1.clone()]
            );
        }
    }
}

/// A block's entry in the block table is held to what was written before
/// the entry says how the block's bytes are read. The block's checksum
/// covers its stored bytes and nothing covered the entry's decoded length,
/// so a length that made a compressed chunk's place as long as its stored
/// bytes, or the block's as long as the block's, had those handed out as
/// values.
///
/// Both of those, and every bit of the entry of a block of each kind: a
/// read is refused or is right.
#[test]
fn a_block_whose_table_entry_is_damaged_is_refused_or_read_right() {
    let dir = common::scratch("block-entry");
    let path = dir.join("segment.supdb");
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut noise = |n: usize| -> Vec<u8> {
        (0..n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect()
    };
    // A block of two chunks, the first key inside its stored length and the
    // next two inside its length were the last chunk's place as long as its
    // stored bytes; a run longer than a block's row of checksums, that does
    // not compress; a block too short to chunk, that does; and one stored
    // as it is that is itself a stream LZ4 decodes.
    let text: Vec<u8> = noise(600).repeat(2);
    let want = [
        (b"a0".to_vec(), vec![3u8; 100]),
        (b"a1".to_vec(), vec![7u8; 4200]),
        (b"a2".to_vec(), vec![9u8; 200]),
        (b"a3".to_vec(), noise(600)),
        (b"b0".to_vec(), noise(70_000)),
        (b"c0".to_vec(), vec![5u8; 2000]),
        (b"d0".to_vec(), noise(70_000)),
        (b"e0".to_vec(), lz4_flex::block::compress(&text)),
    ];
    let written = |want: &[(Vec<u8>, Vec<u8>)]| {
        let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).expect("create");
        w.set_compress(true);
        w.set_inline_max(0);
        for (key, value) in want {
            w.begin(key).unwrap();
            w.value(value);
            w.end().unwrap();
        }
        w.finish(1).expect("finish");
        std::fs::read(&path).unwrap()
    };
    let raw = written(&want);
    let u32_at = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let u64_at = |at: usize| u64::from_le_bytes(raw[at..at + 8].try_into().unwrap()) as usize;
    let slot = if u64_at(48) != 0 { 0 } else { 512 };
    let table = u64_at(slot + 48);
    assert_eq!(
        (&raw[table..table + 4], u64_at(table + 8)),
        (&b"SBLK"[..], 5)
    );
    let entry = |i: usize| table + 16 + 32 * i;
    let kind = |i: usize| {
        let at = entry(i);
        (
            u32_at(&raw, at + 8) == u32_at(&raw, at + 12),
            raw[at + 24] & 2 != 0,
            raw[at + 24] & 4 != 0,
        )
    };
    assert_eq!(kind(0), (false, true, false), "chunked");
    assert_eq!(
        kind(1),
        (true, false, false),
        "plain, and too long for a row"
    );
    assert_eq!(kind(2), (false, false, false), "one stream");
    assert_eq!(kind(4), (true, false, true), "plain, with its row");

    let check_of = |want: &[(Vec<u8>, Vec<u8>)], bytes: &[u8], what: &str| -> usize {
        let damaged = dir.join("damaged.supdb");
        std::fs::write(&damaged, bytes).unwrap();
        let readers = three_readers(&damaged).expect("a block is read at a read, not the open");
        let mut refused = 0;
        for r in readers.iter() {
            for (key, value) in want {
                match r.get(key) {
                    Err(_) => refused += 1,
                    Ok(got) => assert!(
                        got.len() == 1 && &got[0] == value,
                        "{what}: {} hands out what was not written, with Ok",
                        r.name()
                    ),
                }
            }
        }
        refused
    };
    let check = |bytes: &[u8], what: &str| check_of(&want, bytes, what);
    assert_eq!(check(&raw, "as written"), 0);
    // How many readers each key is read through.
    const KINDS: usize = 4;

    // The two lengths that made stored bytes a value.
    let block = u64_at(entry(0));
    let last = u32_at(&raw, block + 16) - u32_at(&raw, block + 12);
    let stored = u32_at(&raw, entry(0) + 8);
    assert!(
        4096 + last >= 4500 && (100..4096).contains(&stored),
        "{last} {stored}"
    );
    for len in [4096 + last, stored] {
        let mut bytes = raw.clone();
        bytes[entry(0) + 12..entry(0) + 16].copy_from_slice(&len.to_le_bytes());
        assert_eq!(
            check(&bytes, &format!("a length of {len}")),
            4 * KINDS,
            "the block's four keys, through each reader"
        );
    }
    // An entry an earlier build wrote says nothing of itself (`ENTRY_SUM`).
    // Its chunked block with the length it is stored in is no plain one.
    let mut bytes = raw.clone();
    bytes[entry(0) + 24] &= !8;
    assert_ne!(bytes, raw, "premise: the entry has its checksum's flag");
    assert_eq!(check(&bytes, "an earlier build's entry"), 0);
    bytes[entry(0) + 12..entry(0) + 16].copy_from_slice(&stored.to_le_bytes());
    assert_eq!(check(&bytes, "an earlier build's, damaged"), 4 * KINDS);
    // A length that made a plain block the stream it holds.
    let mut bytes = raw.clone();
    bytes[entry(4) + 12..entry(4) + 16].copy_from_slice(&(text.len() as u32).to_le_bytes());
    assert_eq!(check(&bytes, "a plain block's length"), KINDS);
    for i in 0..5 {
        // The reserve word (bytes 16 to 20) says nothing to a reader.
        for bit in (0..32 * 8).filter(|b| !(128..160).contains(b)) {
            let mut bytes = raw.clone();
            bytes[entry(i) + bit / 8] ^= 1 << (bit % 8);
            check(&bytes, &format!("block {i}, bit {bit} of its entry"));
        }
    }

    // A byte of a block stored as one stream, changed for another the stream
    // decodes with as well: the 5 its run repeats.
    let mut bytes = raw.clone();
    let stream = u64_at(entry(2));
    let stored = u32_at(&raw, entry(2) + 8) as usize;
    let five = bytes[stream..stream + stored].iter().position(|&b| b == 5);
    bytes[stream + five.expect("the value's byte")] ^= 1;
    let stored = &bytes[stream..stream + stored];
    let len = u32_at(&raw, entry(2) + 12) as usize;
    let decoded = lz4_flex::block::decompress(stored, len).expect("it decodes");
    assert_eq!(decoded.len(), len);
    assert_eq!(check(&bytes, "a byte of a stream"), KINDS);

    // A stream whose block's length is one bit from its stored length: with
    // that bit changed the entry is a plain block's, and the block's own
    // checksum is of the stream.
    let want = [
        (b"a".to_vec(), vec![1u8; 10]),
        (b"b".to_vec(), vec![5u8; 70]),
    ];
    let raw = written(&want);
    let slot = if u64::from_le_bytes(raw[48..56].try_into().unwrap()) != 0 {
        0
    } else {
        512
    };
    let table = u64::from_le_bytes(raw[slot + 48..slot + 56].try_into().unwrap()) as usize;
    let at = table + 16;
    let (stored, len) = (u32_at(&raw, at + 8), u32_at(&raw, at + 12));
    assert_eq!((stored ^ len).count_ones(), 1, "{stored} {len}");
    assert_eq!(check_of(&want, &raw, "as written"), 0);
    for bit in (0..32 * 8).filter(|b| !(128..160).contains(b)) {
        let mut bytes = raw.clone();
        bytes[at + bit / 8] ^= 1 << (bit % 8);
        check_of(
            &want,
            &bytes,
            &format!("a short stream, bit {bit} of its entry"),
        );
    }
}

/// A superblock's fields with field 9, the flags, set to `flags`, and its
/// checksum made again: the file as a writer that set those flags left it.
fn with_flags(raw: &[u8], flags: u64) -> Vec<u8> {
    let mut out = raw.to_vec();
    let mut slots = 0;
    for slot in [0usize, 512] {
        let fnv = |b: &[u8]| {
            b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &x| {
                (h ^ u64::from(x)).wrapping_mul(0x1000_0000_01b3)
            })
        };
        let sum = |b: &[u8]| u64::from_le_bytes(b[slot + 136..slot + 144].try_into().unwrap());
        // A slot the writer wrote, by its checksum; the other is zeroes.
        if fnv(&raw[slot..slot + 136]) != sum(raw) {
            continue;
        }
        slots += 1;
        out[slot + 72..slot + 80].copy_from_slice(&flags.to_le_bytes());
        let h = fnv(&out[slot..slot + 136]);
        out[slot + 136..slot + 144].copy_from_slice(&h.to_le_bytes());
    }
    assert!(slots > 0, "no superblock slot carries its checksum");
    out
}

/// What a superblock says of the chunk size is believed, and refused where
/// it names a size no reader knows: a file at the writer's own size sets
/// nothing, a power this build has no size for is refused at the open, and
/// so is the writer's own size said by its power, which no writer writes;
/// and a file whose superblock is made to name another size than its
/// blocks are cut at opens and has those blocks refused.
#[test]
fn a_superblock_naming_a_chunk_size_is_believed_or_refused() {
    let dir = common::scratch("chunk-size-header");
    let path = dir.join("segment.supdb");
    let want = build_chunked(&path, 14);
    let raw = std::fs::read(&path).unwrap();
    let flags = u64::from_le_bytes(raw[72..80].try_into().unwrap());
    assert_eq!(
        flags, 0,
        "a file at the writer's own chunk size sets no flag"
    );
    assert_eq!(
        with_flags(&raw, 0),
        raw,
        "the superblock's checksum, made again"
    );
    let forged = dir.join("forged.supdb");
    let refusal = |flags: u64| -> Vec<String> {
        std::fs::write(&forged, with_flags(&raw, flags)).unwrap();
        let mapped = Blob::open(unsafe { MmapBytes::open(&forged) }.expect("map")).err();
        let bytes = std::fs::read(&forged).unwrap();
        let copying = Blob::open(Copying(bytes.clone())).err();
        let sparse = supdb::SparseBlob::open(VecBytes(bytes)).err();
        [
            mapped.map(|e| e.to_string()),
            copying.map(|e| e.to_string()),
            sparse.map(|e| e.to_string()),
        ]
        .into_iter()
        .map(|e| e.expect("every reader refuses the open"))
        .collect()
    };
    // Powers no size is known for, the writer's own by its power, and a
    // bit past the size's.
    for power in [1u64, 8, 12, 17, 20, 255] {
        for e in refusal(power << 8) {
            assert!(
                e.contains("a chunk size this reader does not know"),
                "power {power}: {e}"
            );
        }
    }
    for e in refusal(1 << 16) {
        assert!(e.contains("flags") && e.contains("does not know"), "{e}");
    }
    // Another size than the blocks are cut at, one a reader knows: the
    // superblock is the file's word, and the blocks are not of it.
    std::fs::write(&forged, with_flags(&raw, 10 << 8)).unwrap();
    let readers = three_readers(&forged).expect("a size a reader knows opens");
    for r in readers.iter() {
        for (key, _) in &want {
            let e = r
                .get(key)
                .expect_err("blocks cut at 4,096 in a file that says 1,024");
            assert!(
                e.to_string()
                    .contains("the block's chunk size is not its file's"),
                "{}: {e}",
                r.name()
            );
        }
    }
}

/// A key whose slot of the hash table a source by the piece declines is
/// damage to a read of it, and not a key that is not there.
#[test]
fn a_slot_that_is_not_lent_is_damage_and_not_no_key() {
    let path = common::scratch("slot-unlent").join("segment.supdb");
    let want = build_opts(&path, 300, false, 256, false);
    let bytes = std::fs::read(&path).unwrap();
    let whole = Blob::open(VecBytes(bytes.clone())).expect("open whole");
    let key_off = whole.index_offset() as usize;
    let hdr = supdb::flatindex::Header::parse(&bytes[key_off..]).expect("the header");
    let (key, _) = &want[200];
    let h = whole.key_hash().expect("a key index").hash(key);
    // The slot that names the key's record.
    let dir = key_off + hdr.dir_off + 200 * 4;
    let rec = u64::from(u32::from_le_bytes(bytes[dir..dir + 4].try_into().unwrap()));
    let slots = bytes[key_off + hdr.hash_off..][..hdr.hash_cap * 8]
        .as_chunks::<8>()
        .0;
    let slot = slots
        .iter()
        .position(|s| {
            let s = u64::from_le_bytes(*s);
            s != 0 && s >> 56 == ((h.bits() >> 56) | 1) && (s & ((1 << 56) - 1)) == rec
        })
        .expect("the key's slot");
    let opts = BlobOptions {
        verify_index: false,
        ..BlobOptions::default()
    };
    let at = (key_off + hdr.hash_off + slot * 8) as u64;
    let blob = Blob::open_with(Piecewise::refusing(bytes, 64, at), opts).expect("open");
    for e in [
        blob.read_all(key, |_| panic!("a value")),
        blob.count(key),
        blob.count_hashed(key, h),
    ] {
        let e = e.expect_err("a slot not lent answers no key");
        assert!(e.to_string().contains("does not read"), "{e}");
    }
}

/// A scan from any rank past the last key hands out nothing, over a source
/// that lends whole, one that copies and one by the piece.
#[test]
fn a_scan_from_the_most_a_rank_can_be_is_empty() {
    let path = common::scratch("rank-most").join("segment.supdb");
    build(&path, 300, false);
    let bytes = std::fs::read(&path).unwrap();
    fn none<B: Bytes>(blob: &Blob<B>) {
        for rank in [300, usize::MAX / 4 + 1, usize::MAX] {
            for limit in [1, usize::MAX] {
                assert_eq!(
                    blob.scan_at(rank, limit, |_, _| panic!("a key")).unwrap(),
                    0
                );
            }
        }
    }
    none(&Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).unwrap());
    none(&Blob::open(Copying(bytes.clone())).unwrap());
    none(&Blob::open(Piecewise::new(bytes, 4080)).unwrap());
}

/// A key section whose header places its checksum row past its end is refused
/// in those words by every reader, and names no piece.
#[test]
fn a_row_outside_its_section_is_named_and_not_a_piece() {
    let path = common::scratch("row-outside").join("segment.supdb");
    build(&path, 300, false);
    let mut bytes = std::fs::read(&path).unwrap();
    let key_off = Blob::open(VecBytes(bytes.clone())).unwrap().index_offset() as usize;
    bytes[key_off + 160] ^= 1;
    for said in [
        refusal(Blob::open(VecBytes(bytes.clone()))),
        refusal(Blob::open(Copying(bytes.clone()))),
        refusal(Blob::open(Piecewise::new(bytes.clone(), 4080))),
    ] {
        let said = said.expect("opened");
        assert!(
            said.contains("a checksum row outside its section"),
            "{said}"
        );
    }
}

/// A file from before seeds and one written now, each read through the word
/// its own `Blob::key_hash` gives: every key answers what the read that hashes
/// for itself does. The other file's hash is another word and finds none.
#[test]
fn the_word_of_a_files_own_hash_finds_its_keys() {
    use supdb::flatindex::KeyHash;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    for (store, seeded) in [("v0.1.0/files-clear", false), ("v4/files-clean", true)] {
        let mut keys = 0;
        for f in std::fs::read_dir(root.join(store).join("store")).unwrap() {
            let path = f.unwrap().path();
            if path.extension().is_none_or(|e| e != "sup") {
                continue;
            }
            let blob = Blob::open(VecBytes(std::fs::read(&path).unwrap())).unwrap();
            let own = blob.key_hash().expect("a key index");
            assert_eq!(own.seed().is_some(), seeded, "{}", path.display());
            let other = match own {
                KeyHash::Fnv => KeyHash::Seeded(supdb::flatindex::Seed::from_words([1, 2])),
                KeyHash::Seeded(_) => KeyHash::Fnv,
            };
            let mut all = Vec::new();
            blob.scan_counts(b"", usize::MAX, |k, _| {
                all.push(k.to_vec());
                true
            })
            .unwrap();
            for k in &all {
                let (mut want, mut got) = (Vec::new(), Vec::new());
                let n = blob
                    .read_all(k, common::vf(&mut |v| want.push(v.to_vec())))
                    .unwrap();
                let h = own.hash(k);
                assert_eq!(
                    blob.read_all_hashed(k, h, common::vf(&mut |v| got.push(v.to_vec())))
                        .unwrap(),
                    n
                );
                assert_eq!(got, want);
                assert_eq!(
                    blob.read_all_fixed_hashed(k, h, &mut |_: &[u8]| {})
                        .unwrap(),
                    n
                );
                assert_eq!(blob.count_hashed(k, h).unwrap(), n);
                assert_eq!(blob.count_hashed(k, other.hash(k)).unwrap(), 0);
                keys += usize::from(n > 0);
            }
        }
        assert!(keys > 100, "the premise, {store}'s keys: {keys}");
    }
}
