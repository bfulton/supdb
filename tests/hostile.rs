//! The readers held to bytes made to break them: the five ways the
//! pre-tag hostile-input audit found to make a reader answer wrong, panic
//! or allocate what the object cannot back, each built as the audit's
//! harness built it and each refused now.
//!
//! Every case runs every segment reader against the others -- `Blob` over
//! a lent slice, over a copying source and over a file mapping, and
//! `SparseBlob` -- and each is held to what the writer was given: a reader
//! that opens answers every key as written, or errors. The browser reader
//! is held to the same cases through `web/hostile.test.mjs`, which reads
//! what `SUPDB_HOSTILE_DUMP` asks the dump test here to write.
//!
//! The binary is its own, because it counts a process-wide effect: the
//! largest single allocation any reader asks for.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use supdb::bytes::{Bytes, MmapBytes, SliceBytes};
use supdb::flatindex;
use supdb::{Blob, ErrorKind, SegmentOptions, SegmentWriter, SparseBlob};

mod common;
use common::{kv, vf};

/// The largest single allocation this thread made since it last set the
/// cell to zero: every reader measured runs on the thread that measures it,
/// and the tests beside it on threads of their own.
struct Peak;
thread_local! {
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

fn peak_of(n: usize) {
    let _ = PEAK.try_with(|p| p.set(p.get().max(n)));
}

unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        peak_of(l.size());
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        peak_of(l.size());
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        peak_of(n);
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static ALLOC: Peak = Peak;

/// What one reader may ask for in one allocation over these segments,
/// which are a few hundred kilobytes: anything near it is a length taken
/// from the file and believed.
const ALLOC_BOUND: usize = 64 << 20;

fn splitmix(s: &mut u64) -> u64 {
    *s = s.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *s;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// A source that copies, so the readers that own their sections run as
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

type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

/// A segment in each of seven shapes: the default; every value in blocks;
/// compressed, as one stream and as chunks; 512-byte blocks; checksums off; compact records off; and
/// 512-byte blocks as a seal's writer lays them, most ahead of the
/// key section.
/// Each holds the empty key and a run of `0xff`, runs of none, a few and
/// thirty values, fixed-width runs, and empty and 3,000-byte values.
fn shapes() -> Vec<(Vec<u8>, Model)> {
    let dir = common::scratch("shapes");
    let mut out = Vec::new();
    for shape in 0..7u64 {
        let path = dir.join(format!("seg-{shape}.sup"));
        let opts = SegmentOptions {
            block_size: if matches!(shape, 3 | 6) { 512 } else { 4096 },
            checksums: shape != 4,
            compact_records: shape != 5,
            ..SegmentOptions::default()
        };
        let mut w = SegmentWriter::create(&path, &opts).unwrap();
        w.set_inline_max(if shape == 1 { 0 } else { 64 });
        w.set_compress(shape == 2);
        if shape == 6 {
            w.hold_the_smaller();
        }
        let mut r = 0x5eed ^ shape;
        let mut keys: Vec<Vec<u8>> = (0..300)
            .map(|i| {
                let pad = (splitmix(&mut r) % 24) as usize;
                format!("k{i:05}{}", "x".repeat(pad)).into_bytes()
            })
            .chain([Vec::new(), vec![0xff; 33]])
            .collect();
        keys.sort();
        keys.dedup();
        let mut m = Model::new();
        for k in keys {
            w.begin(&k).unwrap();
            let n = match splitmix(&mut r) % 10 {
                0 => 0,
                1 => 30,
                _ => 1 + (splitmix(&mut r) % 3) as usize,
            };
            let fixed = splitmix(&mut r).is_multiple_of(4);
            let mut vs = Vec::new();
            for _ in 0..n {
                let len = match (fixed, splitmix(&mut r) % 20) {
                    (true, _) => 8,
                    (false, 0) if shape == 2 => 9000,
                    (false, 0) => 3000,
                    (false, 1) => 0,
                    _ => 8 + (splitmix(&mut r) % 120) as usize,
                };
                let some = if shape == 2 { 3 } else { 255 };
                let v: Vec<u8> = (0..len).map(|_| splitmix(&mut r) as u8 & some).collect();
                w.value(&v);
                vs.push(v);
            }
            w.end().unwrap();
            m.insert(k, vs);
        }
        w.finish(1).unwrap();
        let b = std::fs::read(&path).unwrap();
        let (mut stream, mut chunked) = (0, 0);
        for i in 0..blocks_of(&b) {
            let row = &b[block_row(&b, i)..][..32];
            match (row[24] & 2 != 0, row[8..12] != row[12..16]) {
                (true, _) => chunked += 1,
                (false, true) => stream += 1,
                (false, false) => (),
            }
        }
        assert_eq!(
            (stream > 0, chunked > 0),
            (shape == 2, shape == 2),
            "premise: shape {shape} has {stream} blocks of one stream and {chunked} of chunks"
        );
        assert_eq!(
            key_section(&b).0 > 4096,
            matches!(shape, 1 | 6),
            "premise: whether shape {shape} has blocks ahead of its key section"
        );
        out.push((b, m));
    }
    let _ = std::fs::remove_dir_all(&dir);
    out
}

/// The segment's key section: its offset (superblock field 3) and the
/// offset of its checksum row within it.
fn key_section(b: &[u8]) -> (usize, usize) {
    let ko = u64::from_le_bytes(b[24..32].try_into().unwrap()) as usize;
    let co = u64::from_le_bytes(b[ko + 160..ko + 168].try_into().unwrap()) as usize;
    (ko, co)
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &x in bytes {
        h ^= x as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

/// Both superblock slots' FNV computed again over their fields and magic,
/// as a forger does.
fn forge_super(b: &mut [u8]) {
    for slot in [0usize, 512] {
        let h = fnv(&b[slot..slot + 136]);
        b[slot + 136..slot + 144].copy_from_slice(&h.to_le_bytes());
    }
}

/// The superblock extension's copy of the key header (at 1024, after its
/// twenty words) with `f` applied, and its FNV computed again.
fn forge_ext_header(b: &mut [u8], f: impl FnOnce(&mut [u8])) {
    let (at, n) = (1024, supdb::blob::SX_BYTES);
    f(&mut b[at + 160..at + 160 + flatindex::HEADER_BYTES]);
    let h = fnv(&b[at..at + n - 8]);
    b[at + n - 8..at + n].copy_from_slice(&h.to_le_bytes());
}

/// A segment of `m`'s keys whose longest run kept in its record is of
/// `inline` bytes, in blocks of 64 KiB, or as `set` has it.
fn written(name: &str, m: &Model, inline: usize, set: impl FnOnce(&mut SegmentWriter)) -> Vec<u8> {
    let dir = common::scratch(name);
    let path = dir.join("segment.supdb");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
    w.set_inline_max(inline);
    set(&mut w);
    for (k, vs) in m {
        w.begin(k).unwrap();
        for v in vs {
            w.value(v);
        }
        w.end().unwrap();
    }
    w.finish(1).unwrap();
    let b = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    b
}

/// Where the record at `rank` begins in `b`, and where its extents do.
fn record_at(b: &[u8], rank: usize) -> (usize, usize) {
    let (ko, _) = key_section(b);
    let h = flatindex::Header::parse(&b[ko..]).unwrap();
    let dir = ko + h.dir_off + rank * 4;
    let at = ko + h.recs_off + u32::from_le_bytes(b[dir..dir + 4].try_into().unwrap()) as usize;
    let klen = u16::from_le_bytes(b[at..at + 2].try_into().unwrap()) as usize;
    (at, (at + 4 + klen).next_multiple_of(4))
}

/// The record at `rank` given the extents `exts`, five words each, in the
/// place of what it had.
fn set_exts(b: &mut [u8], rank: usize, exts: &[[u32; 5]]) {
    let (at, e_at) = record_at(b, rank);
    b[at + 2..at + 4].copy_from_slice(&(exts.len() as u16).to_le_bytes());
    for (i, w) in exts.iter().flatten().enumerate() {
        b[e_at + i * 4..][..4].copy_from_slice(&w.to_le_bytes());
    }
}

/// What every reader of `b` makes of `k`: each way there is to read it named
/// where it is not refused, with the bytes handed out. A reader that refuses
/// the open refuses them all.
fn taken(b: &[u8], k: &[u8]) -> Vec<(String, u64)> {
    fn of<B: Bytes>(name: &str, blob: &Blob<B>, k: &[u8], out: &mut Vec<(String, u64)>) {
        let mut n = 0u64;
        let mut say = |what: &str, ok: bool, n: &mut u64| {
            if ok {
                out.push((format!("{name}: {what}"), *n));
            }
            *n = 0;
        };
        let r = blob.read_all(k, vf(&mut |v| n += v.len() as u64)).is_ok();
        say("read_all", r, &mut n);
        let r = blob.values_at(blob.seek(k), vf(&mut |v| n += v.len() as u64));
        say("values_at", r.is_ok(), &mut n);
        let r = blob.scan_at(0, usize::MAX, kv(&mut |_, v| n += v.len() as u64));
        say("scan_at", r.is_ok(), &mut n);
        let r = blob.scan(b"", usize::MAX, kv(&mut |_, v| n += v.len() as u64));
        say("scan", r.is_ok(), &mut n);
    }
    let mut out = Vec::new();
    for verify_index in [true, false] {
        let opts = supdb::blob::BlobOptions {
            verify_index,
            ..Default::default()
        };
        if let Ok(blob) = Blob::open_with(SliceBytes(b), opts) {
            of(&format!("lent, {verify_index}"), &blob, k, &mut out);
        }
        if let Ok(blob) = Blob::open_with(Copying(b.to_vec()), opts) {
            of(&format!("copied, {verify_index}"), &blob, k, &mut out);
        }
    }
    out
}

/// A record whose extents name its bytes again and again is refused by every
/// read of it, in its tail and in a block: thirty thousand bytes handed out
/// ten million for one key, and a merge kept them.
#[test]
fn a_record_hands_out_none_of_its_bytes_twice() {
    let m: Model = [
        (b"a".to_vec(), vec![vec![1u8; 50_000]]),
        (b"k".to_vec(), vec![vec![2u8; 30_000]]),
    ]
    .into();
    let good = written("hostile-twice", &m, 40_000, |_| ());
    assert_eq!(taken(&good, b"k").len(), 16, "premise: read by every way");
    let long = 80_000;
    assert!(taken(&good, b"k")
        .iter()
        .all(|t| [30_000, long].contains(&t.1)));
    let inline = supdb::index::Ext::INLINE;
    let one = 1 | supdb::index::Ext::FIXED;
    let (_, e_at) = record_at(&good, 0);
    let a: Vec<u32> = (good[e_at..e_at + 20].chunks(4))
        .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
        .collect();
    assert_eq!((a[0], a[2]), (0, 50_000), "premise: a's run is in a block");
    let of_a = [a[0], a[1], a[2], a[3], a[4]];
    let part = |off: u32| [a[0], off, 100, 0, one];
    for (what, exts) in [
        ("its tail", vec![[inline, 0, 10_000, 0, one]; 1_001]),
        ("a block", vec![of_a; 2]),
        ("a block out of order", vec![part(100), part(0)]),
        ("a block's part", vec![part(0), part(99)]),
    ] {
        let mut b = good.clone();
        set_exts(&mut b, 1, &exts);
        forge_row(&mut b);
        assert_eq!(taken(&b, b"k"), [], "{what}");
        let sparse = SparseBlob::open(SliceBytes(&b)).unwrap();
        let walked = sparse.dictionary_walk(b"k", None, |_: &[u8], _: &_, _: &[u8]| true);
        assert!(walked.is_err(), "{what}: the sparse reader");
    }
    // Side by side they are as a cut run's are.
    let mut b = good.clone();
    set_exts(&mut b, 1, &[part(0), part(100)]);
    forge_row(&mut b);
    let sizes: Vec<u64> = taken(&b, b"k").iter().map(|t| t.1).collect();
    assert!(sizes[0] == 200 && sizes[1] == 200, "{sizes:?}");
}

/// Two keys that name one run of a block, read a rank at a time and by walks
/// of one record, in any mix of the two and with another file read at every
/// key between: the second is refused. A rank read again, one below the last
/// and one after a file's whole walk are not.
#[test]
fn reads_by_rank_hand_out_no_run_of_a_block_for_two_keys() {
    let m: Model = (0..6u8)
        .map(|k| (vec![b'a' + k], vec![vec![k; 2_000]]))
        .collect();
    let good = written("hostile-ranks", &m, 256, |_| ());
    let mut forged = good.clone();
    let (from, to) = (record_at(&good, 2).1, record_at(&good, 3).1);
    forged.copy_within(from..from + 20, to);
    forge_row(&mut forged);
    let by = |b: &Blob<SliceBytes>, rank: usize, walk: bool| match walk {
        true => b.scan_at(rank, 1, kv(&mut |_, _| ())).map(|n| n as u64),
        false => b.values_at(rank, vf(&mut |_| ())),
    };
    for mix in 0..4usize {
        let walk = |rank: usize| (mix >> (rank % 2)) & 1 != 0;
        let blob = Blob::open(SliceBytes(&forged)).unwrap();
        let other = Blob::open(SliceBytes(&good)).unwrap();
        for rank in 0..6 {
            let read = by(&blob, rank, walk(rank));
            assert_eq!(read.is_err(), rank == 3, "mix {mix} rank {rank}");
            assert_eq!(by(&other, rank, walk(rank)).unwrap(), 1);
        }
        for rank in [5, 5, 3, 3, 2, 0] {
            assert_eq!(by(&blob, rank, walk(rank)).unwrap(), 1, "rank {rank}");
        }
        // Read from the callback of another file's walk, which ends after it.
        for rank in 0..6 {
            let mut read = Ok(0);
            let walked = other.scan_at(rank, 1, kv(&mut |_, _| read = by(&blob, rank, false)));
            assert_eq!(walked.unwrap(), 1);
            assert_eq!(read.is_err(), rank == 3, "mix {mix} nested rank {rank}");
        }
        for walks in 0..2 {
            let all = other.scan_at(0, usize::MAX, kv(&mut |_, _| ()));
            assert_eq!(all.unwrap(), 6, "walk {walks}");
        }
    }
}

/// What a thread remembers of one reader's runs is not taken for another's:
/// sound files read in turn, by as many readers as there are places to
/// remember them in and more, are read.
#[test]
fn readers_that_share_a_place_are_told_apart() {
    let of = |len: usize| -> Vec<u8> {
        let m: Model = [
            (b"a".to_vec(), vec![vec![1u8; len]]),
            (b"b".to_vec(), vec![vec![2u8; 10]]),
        ]
        .into();
        written("hostile-places", &m, 0, |_| ())
    };
    let (long, short) = (of(2_000), of(10));
    let first = Blob::open(SliceBytes(&long)).unwrap();
    let e = |b: &Blob<SliceBytes<'_>>, rank: usize| b.exts_at(rank).unwrap().1[0];
    let others: Vec<_> = (0..2_000)
        .map(|_| Blob::open(SliceBytes(&short)).unwrap())
        .collect();
    let (past, next) = (e(&first, 0), e(&others[0], 1));
    assert!(
        !next.is_inline() && past.block == next.block && past.len > next.off,
        "premise: the other's run lies below the end of the first's"
    );
    for b in &others {
        assert_eq!(first.values_at(0, vf(&mut |_| ())).unwrap(), 1);
        assert_eq!(b.values_at(1, vf(&mut |_| ())).unwrap(), 1);
    }
}

/// Two keys that name the same bytes: a walk over both is refused, whether
/// the bytes are a block's, the record's own or its neighbour's, so that no
/// scan hands out more than its file holds.
#[test]
fn a_scan_hands_out_no_bytes_for_two_keys() {
    let run = |b: u8, n: usize| (0..n).map(|_| vec![b; 1_000]).collect::<Vec<_>>();
    let m: Model = [
        (b"a".to_vec(), vec![vec![1u8; 50_000]]),
        (b"b".to_vec(), vec![vec![2u8; 50_000]]),
        (b"c".to_vec(), run(3, 20)),
        (b"d".to_vec(), run(4, 20)),
        (b"e".to_vec(), run(5, 4)),
    ]
    .into();
    let good = written("hostile-shared", &m, 40_000, |_| ());
    let total = 50_000 * 2 + 20_000 * 2 + 4_000;
    let scans = |b: &[u8]| -> Vec<(String, u64)> {
        let mut t = taken(b, b"e");
        t.retain(|t| t.0.contains("scan"));
        t
    };
    assert_eq!(scans(&good).len(), 8);
    assert!(scans(&good).iter().all(|t| t.1 == total), "premise");

    // One run of a block named by two keys.
    let mut b = good.clone();
    let (_, from) = record_at(&b, 0);
    let (_, to) = record_at(&b, 1);
    b.copy_within(from..from + 20, to);
    forge_row(&mut b);
    assert_eq!(scans(&b), [], "a block's");

    // A record that ends past where the next begins: the directory names
    // `d` inside `c`'s run, at bytes that are a record of their own.
    let mut b = good.clone();
    let (at_d, _) = record_at(&b, 3);
    let inside = at_d - 8;
    let e_at = record_at(&b, 4).0;
    b.copy_within(e_at..e_at + 12, inside - 4_000);
    let (ko, _) = key_section(&b);
    let h = flatindex::Header::parse(&b[ko..]).unwrap();
    let word = ko + h.dir_off + 3 * 4;
    let off = (inside - 4_000 - ko - h.recs_off) as u32;
    b[word..word + 4].copy_from_slice(&off.to_le_bytes());
    forge_row(&mut b);
    assert_eq!(scans(&b), [], "the next record's");
    let walks = |b: &[u8]| {
        let sparse = SparseBlob::open(SliceBytes(b)).unwrap();
        let walk = sparse.dictionary_walk(b"", None, |_: &[u8], _: &_, _: &[u8]| true);
        walk.map_err(|e| e.to_string())
    };
    assert_eq!(walks(&good), Ok(5));
    let says = walks(&b).expect_err("the reader by ranges");
    assert!(says.contains("runs on into the next"), "{says}");
    for rank in [2, 3] {
        let blob = Blob::open(SliceBytes(&b)).unwrap();
        let read = blob.values_at(rank, vf(&mut |_| ()));
        assert_eq!(read.is_err(), rank == 2, "rank {rank}");
        assert_eq!(blob.exts_at_full(rank).is_none(), rank == 2, "rank {rank}");
    }

    // One record named by two ranks, which the open of a reader that holds
    // the section whole refuses.
    let mut b = good.clone();
    let word = ko + h.dir_off + 4 * 4;
    b.copy_within(word - 4..word, word);
    forge_row(&mut b);
    let says = Blob::open(SliceBytes(&b))
        .err()
        .expect("refused")
        .to_string();
    assert!(says.contains("before or over the last"), "{says}");
    let says = walks(&b).expect_err("the reader by ranges");
    assert!(says.contains("before or over the last"), "{says}");

    // A long record named by two ranks: refused by the walk of a reader whose
    // open verified nothing, from the first of the segment's records.
    let m: Model = [(b"c".to_vec(), run(3, 20)), (b"d".to_vec(), run(4, 20))].into();
    let mut b = written("hostile-long", &m, 40_000, |_| ());
    let (ko, _) = key_section(&b);
    let word = ko + flatindex::Header::parse(&b[ko..]).unwrap().dir_off;
    b.copy_within(word..word + 4, word + 4);
    forge_row(&mut b);
    let opts = supdb::blob::BlobOptions {
        verify_index: false,
        ..Default::default()
    };
    let blob = Blob::open_with(SliceBytes(&b), opts).unwrap();
    assert!(blob.scan_at(0, 2, kv(&mut |_, _| ())).is_err());
}

/// Records that each say their run goes on over the ones after, in the three
/// shapes a scan's own loop reads: one value under the compact form's bound,
/// several under it, and one past it in a full record. A walk is refused at
/// the second of them and has handed out no more than the file holds, where
/// it handed out the rest of the file again for each key; and a walk that
/// ends at the last of a run's keys is refused as one that goes on is.
#[test]
fn a_scan_is_refused_at_a_record_that_runs_on_into_the_next() {
    let one = |len: usize, n: usize| (0..n).map(|_| vec![7u8; len]).collect::<Vec<_>>();
    for (what, keys, vs) in [
        ("one value", 200usize, one(60, 1)),
        ("several values", 200, one(60, 4)),
        ("a full record", 6, one(20_000, 1)),
    ] {
        let m: Model = (0..keys)
            .map(|i| (format!("k{i:04}").into_bytes(), vs.clone()))
            .collect();
        let good = written("hostile-runs-on", &m, 40_000, |_| ());
        assert_eq!(taken(&good, b"k0000").len(), 16, "premise: {what}");
        let (ko, _) = key_section(&good);
        let h = flatindex::Header::parse(&good[ko..]).unwrap();
        let end = ko + h.recs_off + h.recs_len;
        let mut b = good.clone();
        let mut says = 0;
        for rank in 0..keys {
            let (at, e_at) = record_at(&b, rank);
            let compact = b[at + 2..at + 4] == 0x8000u16.to_le_bytes();
            assert_eq!(compact, vs[0].len() == 60, "premise: {what}");
            let n = vs.len();
            if compact {
                let left = (end - e_at - 4).min(flatindex::COMPACT_RUN - 1);
                let len = left / n * n;
                b[e_at..e_at + 2].copy_from_slice(&(len as u16).to_le_bytes());
                says += len;
            } else {
                let left = end - e_at - 20;
                b[e_at + 8..e_at + 12].copy_from_slice(&(left as u32).to_le_bytes());
                says += left;
            }
        }
        forge_row(&mut b);
        assert!(says > 2 * b.len(), "premise: {what}: {says}");
        // By its key a record is read for itself, once, whatever follows it.
        let mut t = taken(&b, b"k0000");
        t.retain(|t| !t.0.contains("read_all"));
        assert_eq!(t, [], "{what}");
        fn walks<B: Bytes>(what: &str, blob: &Blob<B>, size: usize) {
            let keys = blob.keys();
            for from in [0, keys / 2, keys - 2] {
                for limit in [1, 2, keys] {
                    let mut out = 0;
                    let r = blob.scan_at(from, limit, kv(&mut |k, v| out += k.len() + v.len()));
                    assert!(r.is_err(), "{what}: {limit} keys from {from}: {r:?}");
                    assert!(out <= size, "{what}: {out} bytes of {size}");
                }
            }
        }
        for verify_index in [true, false] {
            let opts = supdb::blob::BlobOptions {
                verify_index,
                ..Default::default()
            };
            walks(
                what,
                &Blob::open_with(SliceBytes(&b), opts).unwrap(),
                b.len(),
            );
            let copied = Blob::open_with(Copying(b.clone()), opts).unwrap();
            walks(what, &copied, b.len());
        }
        // By rank too, for a caller of the extents alone.
        let blob = Blob::open(SliceBytes(&b)).unwrap();
        assert!(blob.exts_at(0).is_none(), "{what}");
        assert!(blob.exts_at(keys - 1).is_some(), "{what}: the last");
    }
}

/// A run of values of one width that says it has bytes and no value, values
/// and no byte, or neither, in both shapes of a record: a scan is refused
/// there and hands out nothing of it.
#[test]
fn a_scan_is_refused_at_a_run_with_no_byte_or_no_value() {
    for len in [60usize, 20_000] {
        let m: Model = (0..3)
            .map(|i| (vec![b'a' + i], vec![vec![7u8; len]]))
            .collect();
        let good = written("hostile-run-of-none", &m, 40_000, |_| ());
        let (at, e_at) = record_at(&good, 1);
        let compact = good[at + 2..at + 4] == 0x8000u16.to_le_bytes();
        assert_eq!(compact, len == 60, "premise: the record's shape");
        for (bytes, count) in [(0, 1), (0, 0), (len, 0)] {
            let mut b = good.clone();
            if compact {
                b[e_at..e_at + 2].copy_from_slice(&(bytes as u16).to_le_bytes());
                b[e_at + 2..e_at + 4].copy_from_slice(&(0x4000u16 | count).to_le_bytes());
            } else {
                let count = supdb::index::Ext::FIXED | u32::from(count);
                b[e_at + 8..e_at + 12].copy_from_slice(&(bytes as u32).to_le_bytes());
                b[e_at + 16..e_at + 20].copy_from_slice(&count.to_le_bytes());
            }
            forge_row(&mut b);
            let blob = Blob::open(SliceBytes(&b)).unwrap();
            for (from, before) in [(0, 1), (1, 0)] {
                let mut n = 0;
                let r = blob.scan_at(from, 3, kv(&mut |_, _| n += 1));
                let what = format!("{len} as {count} values of {bytes} bytes, from {from}");
                assert!(r.is_err(), "{what}: {r:?}");
                assert_eq!(n, before, "{what}");
            }
        }
    }
}

/// Two rows of the block table that name the same bytes are two blocks to a
/// walk that holds what it hands out apart by block and offset: every read
/// that touches either is refused, by whichever reader, and the other blocks
/// are read. Without block checksums the open refuses the file.
#[test]
fn two_blocks_of_the_same_bytes_are_refused_and_the_others_read() {
    let of = |k: &[u8], b: u8| (k.to_vec(), vec![vec![b; 50_000]]);
    let m: Model = [
        of(b"a", 1),
        of(b"b", 1),
        of(b"c", 3),
        of(b"d", 4),
        of(b"e", 5),
    ]
    .into();
    for sums in [true, false] {
        let good = {
            let dir = common::scratch("hostile-two-rows");
            let path = dir.join("segment.supdb");
            let opts = SegmentOptions {
                checksums: sums,
                ..SegmentOptions::default()
            };
            let mut w = SegmentWriter::create(&path, &opts).unwrap();
            w.set_inline_max(64);
            w.set_compress(true);
            for (k, vs) in &m {
                w.begin(k).unwrap();
                w.value(&vs[0]);
                w.end().unwrap();
            }
            w.finish(1).unwrap();
            std::fs::read(&path).unwrap()
        };
        assert_eq!(blocks_of(&good), 5, "premise: a block a key");
        // The second row of the first's bytes, whole; and of the first byte of
        // the third's.
        let same = |b: &mut Vec<u8>| {
            let (from, to) = (block_row(b, 0), block_row(b, 1));
            b.copy_within(from..from + 32, to);
            let row = block_row(b, 0) + blocks_of(b) * 32;
            b.copy_within(row..row + 64, row + 64);
        };
        let part = |b: &mut Vec<u8>| {
            let off = u64::from_le_bytes(b[block_row(b, 2)..][..8].try_into().unwrap());
            let at = block_row(b, 1);
            b[at..at + 8].copy_from_slice(&(off - 1).to_le_bytes());
        };
        // One that lies over two others, of which the later is told by how
        // far it reaches.
        let over = |b: &mut Vec<u8>| {
            let place = |i: usize| {
                let at = block_row(b, i);
                let off = u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
                (off, off + u64::from(b[at + 8]) + u64::from(b[at + 9]) * 256)
            };
            let (from, to) = (place(2).0 - 1, place(3).1);
            let at = block_row(b, 1);
            b[at..at + 8].copy_from_slice(&from.to_le_bytes());
            b[at + 8..at + 12].copy_from_slice(&((to - from) as u32).to_le_bytes());
        };
        type Forge<'a> = &'a dyn Fn(&mut Vec<u8>);
        let cases: [(&str, Forge, &[usize]); 3] = [
            ("the same", &same, &[0, 1]),
            ("a part", &part, &[1, 2]),
            ("two", &over, &[1, 2, 3]),
        ];
        for (what, forge, shared) in cases {
            let mut b = good.clone();
            forge(&mut b);
            let words = "two blocks name the same bytes";
            if !sums {
                let e = [
                    Blob::open(SliceBytes(&b)).map(|_| ()),
                    Blob::open(Copying(b.clone())).map(|_| ()),
                    SparseBlob::open(SliceBytes(&b)).map(|_| ()),
                ];
                for e in e.map(|e| e.expect_err(what).to_string()) {
                    assert!(e.contains(words), "{what}: {e}");
                }
                continue;
            }
            fn hold<B: Bytes>(what: &str, blob: &Blob<B>, m: &Model, shared: &[usize]) {
                let mut out = 0;
                let r = blob.scan(b"", usize::MAX, kv(&mut |_, v| out += v.len()));
                assert!(r.is_err(), "{what}: a scan");
                assert!(out <= 50_000, "{what}: {out} bytes handed out");
                for (rank, (k, vs)) in m.iter().enumerate() {
                    let mut got = Vec::new();
                    let r = blob.read_all(k, vf(&mut |v| got.push(v.to_vec())));
                    let at = blob.values_at(rank, vf(&mut |_| ()));
                    let plan = blob.ranges_for(k);
                    if shared.contains(&rank) {
                        let e = r.expect_err(what).to_string();
                        assert!(
                            e.contains("two blocks name the same bytes"),
                            "{what}: {rank}: {e}"
                        );
                        assert!(at.is_err() && plan.is_err(), "{what}: {rank}");
                    } else {
                        r.unwrap();
                        assert_eq!(got, *vs, "{what}: {rank}");
                        assert!(at.is_ok() && plan.is_ok(), "{what}: {rank}");
                    }
                }
            }
            for verify_checksums in [true, false] {
                let opts = supdb::blob::BlobOptions {
                    verify_checksums,
                    ..Default::default()
                };
                if !verify_checksums {
                    let e = [
                        Blob::open_with(SliceBytes(&b), opts).map(|_| ()),
                        Blob::open_with(Copying(b.clone()), opts).map(|_| ()),
                    ];
                    for e in e.map(|e| e.expect_err(what).to_string()) {
                        assert!(e.contains(words), "{what}: {e}");
                    }
                    Blob::open_with(SliceBytes(&good), opts).unwrap();
                    continue;
                }
                let lent = Blob::open_with(SliceBytes(&b), opts).unwrap();
                hold(&format!("{what}, lent"), &lent, &m, shared);
                let copied = Blob::open_with(Copying(b.clone()), opts).unwrap();
                hold(&format!("{what}, copied"), &copied, &m, shared);
                let path = common::scratch_name("hostile-two-rows-lazy");
                std::fs::write(&path, &b).unwrap();
                let src = unsafe { MmapBytes::open(&path) }.unwrap();
                let _ = std::fs::remove_file(&path);
                let (lazy, checks) = Blob::open_checked_as_read(src, opts).unwrap();
                assert!(checks.is_some(), "premise: checked as it is read");
                hold(&format!("{what}, checked as read"), &lazy, &m, shared);
            }
            let sparse = SparseBlob::open(SliceBytes(&b)).unwrap();
            let mut plans = Vec::new();
            sparse
                .dictionary_walk(b"", None, |_: &[u8], e: &[supdb::index::Ext], _: &[u8]| {
                    plans.push(sparse.ranges_for_exts(e).is_err());
                    true
                })
                .unwrap();
            for (rank, refused) in plans.iter().enumerate() {
                assert_eq!(*refused, shared.contains(&rank), "{what}: plan {rank}");
            }
        }
    }
}

/// A key of no values placed in a plain block reads as none though the
/// block is damaged, by a source that lends and by one that copies alike, and
/// the copy the second read for it serves no other key of the block.
#[test]
fn a_run_of_no_bytes_asks_nothing_of_a_damaged_block() {
    let m: Model = [
        (b"a".to_vec(), vec![vec![1u8; 600]]),
        (b"b".to_vec(), Vec::new()),
        (b"c".to_vec(), vec![vec![3u8; 600]]),
    ]
    .into();
    let mut b = written("hostile-no-bytes", &m, 0, |_| ());
    let at = u64::from_le_bytes(b[block_row(&b, 0)..][..8].try_into().unwrap()) as usize;
    assert_eq!(b[at + 700], 3, "premise: a plain block");
    b[at + 700] ^= 1;
    fn hold<B: Bytes>(what: &str, blob: &Blob<B>) {
        let (_, e, _) = blob.exts_at_full(1).unwrap();
        assert!(!e[0].is_inline() && e[0].len == 0, "premise: {what}");
        for _ in 0..2 {
            assert_eq!(blob.read_all(b"b", vf(&mut |_| ())).unwrap(), 0, "{what}");
            for k in [b"a", b"c"] {
                let r = blob.read_all(k, vf(&mut |_| ()));
                assert!(r.is_err(), "{what}: {k:?}");
            }
        }
    }
    hold("lent", &Blob::open(SliceBytes(&b)).unwrap());
    hold("copied", &Blob::open(Copying(b.clone())).unwrap());

    /// A source whose bytes turn out damaged at a later read.
    struct Turns(Vec<u8>, usize, std::sync::atomic::AtomicBool);
    impl Bytes for Turns {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
            SliceBytes(&self.0).read_at(off, dst)?;
            let at = (self.1 as u64).checked_sub(off).map(|at| at as usize);
            if self.2.load(Ordering::Relaxed) && at.is_some_and(|at| at < dst.len()) {
                dst[at.unwrap()] ^= 1;
            }
            Ok(())
        }
    }
    let mut m = m;
    m.insert(b"d".to_vec(), vec![vec![4u8; 100_000]]);
    let b = written("hostile-turns", &m, 0, |_| ());
    let at = u64::from_le_bytes(b[block_row(&b, 0)..][..8].try_into().unwrap()) as usize;
    let blob = Blob::open(Turns(b, at + 700, Default::default())).unwrap();
    assert!(blob.blocks() > 1, "premise: `d` in a block of its own");
    let read = |k: &[u8]| blob.read_all(k, vf(&mut |_| ()));
    assert_eq!((read(b"c").unwrap(), read(b"d").unwrap()), (1, 1));
    blob.source().2.store(true, Ordering::Relaxed);
    assert_eq!(read(b"b").unwrap(), 0);
    assert!(read(b"c").is_err(), "served from what was read for `b`");
}

/// A damaged chunk of a plain block that no run of a scan touches refuses the
/// scan of a reader that is lent the block, which holds it whole at the first
/// key that names it, though that key have no bytes there, and not the scan
/// of one that copies the chunks a run spans. The key in the chunk is refused
/// by both.
#[test]
fn a_chunk_no_run_touches_refuses_the_scan_that_is_lent_its_block_alone() {
    let m: Model = [
        (b"a".to_vec(), Vec::new()),
        (b"b".to_vec(), vec![vec![2u8; 600], vec![3u8; 700]]),
        (b"c".to_vec(), vec![vec![4u8; 5000]]),
    ]
    .into();
    let mut b = written("hostile-chunk-apart", &m, 0, |_| ());
    let row = block_row(&b, 0);
    assert_eq!((blocks_of(&b), b[row + 24]), (1, 4), "premise: chunk sums");
    let word = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let (stored, chunk) = (word(&b, row + 8) as usize, 4096);
    assert!((chunk + 1..=2 * chunk).contains(&stored), "premise: two");
    let sums = row + 32;
    // The second chunk's own word, `c`'s alone to read.
    b[sums + 4] ^= 1;
    type Scan = supdb::Result<Vec<(Vec<u8>, Vec<u8>)>>;
    fn scan<B: Bytes>(blob: &Blob<B>, limit: usize) -> Scan {
        let mut got = Vec::new();
        blob.scan(
            b"",
            limit,
            kv(&mut |k: &[u8], v: &[u8]| got.push((k.to_vec(), v.to_vec()))),
        )?;
        Ok(got)
    }
    let lent = Blob::open(SliceBytes(&b)).unwrap();
    let copied = Blob::open(Copying(b.clone())).unwrap();
    let (_, e, _) = copied.exts_at_full(0).unwrap();
    assert!(
        !e[0].is_inline() && e[0].len == 0,
        "premise: `a` in the block"
    );
    let (_, e, _) = copied.exts_at_full(1).unwrap();
    assert!(
        (e[0].off + e[0].len) as usize <= chunk,
        "premise: `b` apart"
    );
    // The first key of a value ends the scan, short of the damaged chunk.
    let said = scan(&lent, 1).unwrap_err().to_string();
    assert_eq!(said, "supdb: block checksum mismatch");
    let b_alone: Vec<_> = (m[&b"b"[..]].iter())
        .map(|v| (b"b".to_vec(), v.clone()))
        .collect();
    assert_eq!(scan(&copied, 1).unwrap(), b_alone);
    for r in [
        lent.read_all(b"c", vf(&mut |_| ())),
        copied.read_all(b"c", vf(&mut |_| ())),
        scan(&lent, 9).map(|_| 0),
        scan(&copied, 9).map(|_| 0),
    ] {
        assert_eq!(r.unwrap_err().to_string(), "supdb: block checksum mismatch");
    }
}

/// A read of a short run of a compressed block asks memory for the chunks it
/// spans and not for the length the block's row claims, which is its word
/// and no checksum's: a few bytes of a file had a read ask for that length.
#[test]
fn a_read_of_a_long_block_asks_for_the_chunks_it_spans() {
    const LONG: usize = 24 << 20;
    let m: Model = [(b"k".to_vec(), vec![vec![b'x'; LONG]])].into();
    let good = written("hostile-spans", &m, 64, |w| w.set_compress(true));
    assert!(good.len() < LONG / 100, "premise: it compresses");
    let mut b = good.clone();
    let (_, e_at) = record_at(&b, 0);
    let len = |b: &[u8]| u32::from_le_bytes(b[e_at + 8..e_at + 12].try_into().unwrap());
    assert_eq!(len(&b) as usize, LONG, "premise: one run of one block");
    for (off, n) in [(0u32, 10u32), (4_090, 12), (LONG as u32 - 10, 10)] {
        b[e_at + 4..e_at + 8].copy_from_slice(&off.to_le_bytes());
        b[e_at + 8..e_at + 12].copy_from_slice(&n.to_le_bytes());
        forge_row(&mut b);
        fn read<B: Bytes>(what: &str, blob: &Blob<B>, n: u32) {
            PEAK.with(|p| p.set(0));
            for _ in 0..2 {
                let mut got = Vec::new();
                blob.read_all(b"k", vf(&mut |v| got.push(v.to_vec())))
                    .unwrap();
                assert_eq!(got, [vec![b'x'; n as usize]], "{what}");
            }
            let peak = PEAK.with(Cell::get);
            assert!(peak <= 1 << 20, "{what}: one allocation of {peak} bytes");
            assert_eq!(blob.decodes(), 1, "{what}: the second from the first's");
        }
        // The two threads' scratch is their own: nothing decoded before.
        std::thread::scope(|s| {
            let b = &b;
            s.spawn(move || {
                read(
                    &format!("lent at {off}"),
                    &Blob::open(SliceBytes(b)).unwrap(),
                    n,
                )
            });
            s.spawn(move || {
                read(
                    &format!("copied at {off}"),
                    &Blob::open(Copying(b.clone())).unwrap(),
                    n,
                )
            });
        });
    }
}

/// A record at a place that is no multiple of four, which no writer makes:
/// a compact one is the same values to every reader, and one with its extents
/// is refused by all.
#[test]
fn a_record_at_an_odd_place_is_one_thing_to_every_reader() {
    let m: Model = [
        (b"kk".to_vec(), vec![vec![7u8; 300]]),
        (b"z".to_vec(), vec![vec![1u8; 8]]),
    ]
    .into();
    let good = written("hostile-odd", &m, 1_000, |_| ());
    let (ko, _) = key_section(&good);
    let h = flatindex::Header::parse(&good[ko..]).unwrap();
    let compact = [2u8, 0, 0, 0x80, b'k', b'k', 0, 1, 0, 1, 64, 0x40];
    let mut full = vec![2u8, 0, 1, 0, b'k', b'k', 0, 0];
    for w in [
        supdb::index::Ext::INLINE,
        0,
        64,
        0,
        8 | supdb::index::Ext::FIXED,
    ] {
        full.extend_from_slice(&w.to_le_bytes());
    }
    for (rec, says) in [(&compact[..], Some(64)), (&full[..], None)] {
        let mut b = good.clone();
        let (at, _) = record_at(&b, 0);
        assert_eq!(at, ko + h.recs_off, "premise: the region's first");
        b[at..at + 300].fill(0);
        b[at + 1..at + 1 + rec.len()].copy_from_slice(rec);
        b[ko + h.dir_off..][..4].copy_from_slice(&1u32.to_le_bytes());
        let slot = (0..h.hash_cap)
            .map(|s| ko + h.hash_off + s * 8)
            .find(|&s| b[s..s + 7] == [0; 7] && b[s + 7] != 0)
            .unwrap();
        b[slot] = 1;
        forge_row(&mut b);
        fn hold<B: Bytes>(what: &str, blob: &Blob<B>, says: Option<u64>) {
            let mut n = 0;
            let r = blob.scan_at(0, 1, kv(&mut |_, _| n += 1));
            assert_eq!(r.ok().map(|_| n), says, "{what}: a scan");
            let mut n = 0;
            let r = blob.read_all(b"kk", vf(&mut |_| n += 1));
            assert_eq!(r.ok().filter(|&n| n > 0), says, "{what}: a read, {n}");
            let r = blob.values_at(0, vf(&mut |_| ()));
            assert_eq!(r.ok(), says, "{what}: a read by rank");
            assert_eq!(blob.count(b"kk").ok().filter(|&n| n > 0), says, "{what}");
        }
        hold("lent", &Blob::open(SliceBytes(&b)).unwrap(), says);
        hold("copied", &Blob::open(Copying(b.clone())).unwrap(), says);
    }
}

/// A fence said to end past the checksum row and inside the section, over
/// whatever else lies there, is refused by the reader that holds the section
/// and by the one that reads it by ranges.
#[test]
fn a_fence_past_the_row_is_refused_by_both_readers() {
    let m: Model = [(b"k".to_vec(), vec![vec![1u8; 8]])].into();
    let good = written("hostile-fence-row", &m, 64, |_| ());
    let (ko, _) = key_section(&good);
    let h = flatindex::Header::parse(&good[ko..]).unwrap();
    let sec_len = u64::from_le_bytes(good[32..40].try_into().unwrap()) as usize;
    let blob = h.fence_offs_off + (h.fence_n + 1) * 4;
    assert!(
        h.fence_n > 0 && h.hash_off > blob,
        "premise: a region past it"
    );
    for end in h.crc_off + 1..=sec_len {
        let mut b = good.clone();
        b[ko + blob - 4..ko + blob].copy_from_slice(&((end - blob) as u32).to_le_bytes());
        forge_row(&mut b);
        assert!(Blob::open(SliceBytes(&b)).is_err(), "whole: {end}");
        assert!(Blob::open(Copying(b.clone())).is_err(), "copied: {end}");
        assert!(
            SparseBlob::open(SliceBytes(&b)).is_err(),
            "by ranges: {end}"
        );
    }
}

/// A run at the end of a block that says it is as long as a 32-bit word
/// counts, which 255 times its stored bytes allow: read, by a
/// host of 32-bit words too (`web/hostile.test.mjs`).
#[test]
fn a_run_at_the_end_of_the_longest_block_is_read() {
    const UN: usize = u32::MAX as usize;
    let m: Model = [(b"k".to_vec(), vec![vec![b'x'; 200_000]])].into();
    let mut b = written("hostile-longest", &m, 64, |w| w.set_compress(true));
    let (at, off) = (block_row(&b, 0), b.len().next_multiple_of(4096));
    assert!(b[at + 24] & 2 != 0, "premise: a chunked block");
    // Its last chunk alone holds bytes, stored as they are.
    let (n, last) = (UN.div_ceil(4096), UN % 4096);
    let head = 8 + 4 * (n + 1) + 4 * n;
    let stored = UN.div_ceil(255);
    assert!(head + last <= stored);
    b.resize(off + stored, 0);
    let word = |b: &mut [u8], at: usize, w: usize| {
        b[at..at + 4].copy_from_slice(&(w as u32).to_le_bytes())
    };
    word(&mut b, off, 4096);
    word(&mut b, off + 4, n);
    word(&mut b, off + 8 + 4 * n, last);
    b[off + head..off + head + last].fill(b'y');
    let sum = common::crc32c_from(0, &b[off + head..off + head + last]);
    word(&mut b, off + head - 4, sum as usize);
    word(&mut b, at + 8, stored);
    word(&mut b, at + 12, UN);
    word(&mut b, at + 16, stored);
    forge_block_at(&mut b, 0, off);
    let end = b.len() as u64;
    for slot in [0, 512] {
        b[slot + 96..slot + 104].copy_from_slice(&end.to_le_bytes());
    }
    forge_super(&mut b);
    let (_, e_at) = record_at(&b, 0);
    word(&mut b, e_at + 4, UN - 10);
    word(&mut b, e_at + 8, 10);
    forge_row(&mut b);
    fn read<B: Bytes>(what: &str, blob: &Blob<B>) {
        let mut got = Vec::new();
        blob.read_all(b"k", vf(&mut |v| got.push(v.to_vec())))
            .unwrap();
        assert_eq!(got, [[b'y'; 10]], "{what}");
    }
    read("lent", &Blob::open(SliceBytes(&b)).unwrap());
    read("copied", &Blob::open(Copying(b.clone())).unwrap());
    let m: Model = [(b"k".to_vec(), vec![vec![b'y'; 10]])].into();
    dump_model(1_000, &m);
    dump("read whole: the longest block", 1_000, &b, false);
}

/// A hash table whose every slot names one record of many extents, under the
/// tag of a key that is not there: a read of that key compares the record's
/// key and reads none of its extents, whose count a slot each multiplied.
#[test]
fn a_record_of_another_key_is_refused_by_its_key_alone() {
    let m: Model = (0..64u32)
        .map(|i| (format!("k{i:03}").into_bytes(), vec![vec![1u8; 4_000]]))
        .collect();
    let good = written("hostile-slots", &m, 40_000, |_| ());
    let (ko, _) = key_section(&good);
    let h = flatindex::Header::parse(&good[ko..]).unwrap();
    let mut b = good.clone();
    // The record's extents no reader can take: a lookup that parsed them
    // finds a record that does not read, where one that asks the key first
    // finds another key's.
    let (at, _) = record_at(&b, 5);
    let word = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let off = word(&b, ko + h.dir_off + 5 * 4);
    b[at + 2..at + 4].copy_from_slice(&0x7ffeu16.to_le_bytes());
    for i in 0..4u32 {
        let absent = format!("absent-{i}").into_bytes();
        // Every slot the record's, under the tag this key looks for.
        let hash = Blob::open(SliceBytes(&good)).unwrap().key_hash().unwrap();
        let tag = (hash.hash(&absent).bits() >> 56) as u8 | 1;
        for s in 0..h.hash_cap {
            let to = ko + h.hash_off + s * 8;
            b[to..to + 4].copy_from_slice(&off.to_le_bytes());
            b[to + 4..to + 8].copy_from_slice(&[0, 0, 0, tag]);
        }
        forge_row(&mut b);
        fn none<B: Bytes>(blob: &Blob<B>, k: &[u8]) {
            assert_eq!(blob.read_all(k, vf(&mut |_| ())).unwrap(), 0);
            assert!(blob.lookup_full(k).is_none());
            // The record's own key finds it, and that it does not read.
            assert!(blob.exts_at(5).is_none());
        }
        none(&Blob::open(SliceBytes(&b)).unwrap(), &absent);
        none(&Blob::open(Copying(b.clone())).unwrap(), &absent);
    }
    // The premise: the record itself does not read.
    let blob = Blob::open(SliceBytes(&b)).unwrap();
    assert!(blob.exts_at(5).is_none() && blob.key_at(5).is_some());
}

/// A block of one LZ4 stream longer than a chunk, which no writer makes, is
/// refused by every read of it: a stream is decoded whole for each key that
/// names a part of it, so a long one of many keys was decoded for all of
/// them again and again.
#[test]
fn a_block_of_one_stream_longer_than_a_chunk_is_refused() {
    let m: Model = (0..40u32)
        .map(|i| (format!("k{i:02}").into_bytes(), vec![vec![i as u8; 1_500]]))
        .collect();
    let good = written("hostile-stream", &m, 0, |w| {
        w.set_compress(true);
        w.set_chunk_bytes(64 << 10).unwrap();
    });
    assert_eq!(blocks_of(&good), 1, "premise");
    let row = block_row(&good, 0);
    assert_eq!(good[row + 24] & 2, 0, "premise: of one stream");
    assert_ne!(good[row + 8..row + 12], good[row + 12..row + 16], "premise");
    assert_eq!(taken(&good, b"k07").len(), 16, "premise: read by every way");
    let flags = u64::from_le_bytes(good[72..80].try_into().unwrap());
    assert_ne!(flags & 0xff00, 0, "premise: a chunk of its own size");
    let mut b = good.clone();
    set_super(&mut b, 9, flags & !0xff00);
    forge_super(&mut b);
    assert!(Blob::open(SliceBytes(&b)).is_ok());
    assert_eq!(taken(&b, b"k07"), []);
}

/// A run's values are as many as its extent says: a prefixed run of two said
/// to hold one, three or none is refused by its read in the compact record
/// and in the full one, and a run of bytes that says none is no record.
#[test]
fn a_run_of_other_values_than_its_count_is_refused() {
    let m: Model = [(b"k".to_vec(), vec![b"one".to_vec(), b"three".to_vec()])].into();
    for compact in [true, false] {
        let good = {
            let dir = common::scratch("hostile-count");
            let path = dir.join("segment.supdb");
            let opts = SegmentOptions {
                compact_records: compact,
                ..SegmentOptions::default()
            };
            let mut w = SegmentWriter::create(&path, &opts).unwrap();
            w.set_inline_max(64);
            w.begin(b"k").unwrap();
            m[&b"k"[..]].iter().for_each(|v| w.value(v));
            w.end().unwrap();
            w.finish(1).unwrap();
            let b = std::fs::read(&path).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            b
        };
        let (_, e_at) = record_at(&good, 0);
        let at = e_at + if compact { 2 } else { 16 };
        assert_eq!(good[at..at + 2], [2, 0], "premise: the count's place");
        assert_eq!(taken(&good, b"k").len(), 16);
        for n in [0u8, 1, 3, 4] {
            let mut b = good.clone();
            b[at] = n;
            forge_row(&mut b);
            assert_eq!(taken(&b, b"k"), [], "{n} of 2, compact: {compact}");
            if n == 0 {
                let blob = Blob::open(SliceBytes(&b)).unwrap();
                assert!(blob.count(b"k").is_err(), "compact: {compact}");
                let sparse = SparseBlob::open(SliceBytes(&b)).unwrap();
                let walk = sparse.dictionary_walk(b"", None, |_: &[u8], _: &_, _: &[u8]| true);
                assert!(walk.is_err(), "compact: {compact}");
            }
        }
    }
}

/// A checksum row said to begin ahead of what it covers is refused at the
/// open: the bytes past it were read under no checksum at all, though the
/// open had verified the section.
#[test]
fn a_checksum_row_ahead_of_the_content_is_refused() {
    let m: Model = (0..40u32)
        .map(|i| {
            (
                vec![b'a' + (i / 26) as u8, b'a' + (i % 26) as u8],
                vec![vec![7u8; 8]],
            )
        })
        .collect();
    let good = written("hostile-row", &m, 64, |_| ());
    let (ko, co) = key_section(&good);
    let h = flatindex::Header::parse(&good[ko..]).unwrap();
    assert!(h.fence_n > 0, "premise: a fence");
    let offs = (h.fence_n + 1) * 4;
    let keys_at = ko + h.fence_offs_off + offs - 4;
    let keys = u32::from_le_bytes(good[keys_at..keys_at + 4].try_into().unwrap()) as usize;
    // The section again past the end of the file, one of its regions copied
    // to be the last of it, and the row `short` bytes ahead of that one's end.
    let moved = |word: usize, from: usize, n: usize, short: usize| {
        let mut sec = good[ko..ko + co].to_vec();
        sec.resize(sec.len().next_multiple_of(8), 0);
        let at = sec.len();
        sec.extend_from_within(from..from + n);
        sec.resize(sec.len().next_multiple_of(4), 0);
        let row_at = sec.len() - short;
        sec[word..word + 8].copy_from_slice(&(at as u64).to_le_bytes());
        sec[160..168].copy_from_slice(&(row_at as u64).to_le_bytes());
        let mut b = good.clone();
        b.resize(b.len().next_multiple_of(4096), 0);
        let to = b.len();
        let row = flatindex::checksum_row(&sec[..row_at], flatindex::PIECE_SHIFT, to as u64);
        sec.resize(row_at + row.len().max(short), 0);
        sec[row_at..row_at + row.len()].copy_from_slice(&row);
        b.extend_from_slice(&sec);
        for (word, v) in [(3, to), (4, sec.len()), (5, sec.len()), (12, b.len())] {
            set_super(&mut b, word, v as u64);
        }
        b[1024..1024 + supdb::blob::SX_BYTES].fill(0);
        forge_super(&mut b);
        b
    };
    for (what, word, from, n, short) in [
        ("the hash", 72, h.hash_off, h.hash_cap * 8, 4),
        ("the directory", 80, h.dir_off, h.nkeys * 4, 4),
        ("the records", 88, h.recs_off, h.recs_cap, 4),
        ("the fence's keys", 120, h.fence_offs_off, offs + keys, 4),
        ("the fence", 120, h.fence_offs_off, offs + keys, 4 + keys),
    ] {
        let short = short.next_multiple_of(4);
        let whole = moved(word, from, n, 0);
        assert_eq!(taken(&whole, b"aa").len(), 16, "premise: {what} last");
        let b = moved(word, from, n, short);
        let ranged = SparseBlob::open(SliceBytes(&b));
        assert!(
            ranged.is_err(),
            "a row ahead of the end of {what}, by ranges"
        );
        for all in [true, false] {
            let opts = supdb::blob::BlobOptions {
                verify_index: all,
                ..Default::default()
            };
            let lent = Blob::open_with(SliceBytes(&b), opts);
            assert!(lent.is_err(), "a row ahead of the end of {what}, {all}");
            let copied = Blob::open_with(Copying(b.clone()), opts);
            assert!(copied.is_err(), "a row ahead of the end of {what}, {all}");
        }
    }
}

/// A store whose newer manifest slot does not read and whose older one, under
/// a checksum of its own, has the second partition's low fence emptied, so
/// that the first lies inside it: the store fuzz target's own damage, with
/// the partition's file under the name that gives. The open is refused with
/// the directory as found.
#[test]
fn a_slot_whose_partitions_overlap_is_refused_past_a_torn_one() {
    let dir = common::scratch("hostile-overlap");
    let opts = || supdb::Options {
        partition_bytes: Some(16 << 10),
        ..common::files(common::options())
    };
    let mut db = supdb::Db::create(&dir, opts()).unwrap();
    for i in 0..330u32 {
        db.append(format!("k{i:05}").as_bytes(), &[b'v'; 40]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (2, 0), "premise: two partitions");
    db.close().unwrap();
    let slots = ["manifest", "manifest.alt"].map(|n| dir.join(n));
    let read = |p: &PathBuf| std::fs::read(p).unwrap();
    let seq = |b: &[u8]| u64::from_le_bytes(b[9..17].try_into().unwrap());
    let [a, b] = [read(&slots[0]), read(&slots[1])];
    let (mut torn, older) = if seq(&a) > seq(&b) { (a, 1) } else { (b, 0) };
    let mut forged = torn.clone();
    // The second name's low fence, past the first name: a kind, an id and an
    // end, the empty low fence, that a high one is there, and it.
    let name = 25 + 12;
    let word = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    let high = name + 17 + 6 + 1;
    let low = high + 6 + word(&forged, high + 2) as usize + 17;
    let shared = forged[low..low + 2].to_vec();
    assert!(
        shared[0] > 0 && word(&forged, low + 2) == 0,
        "premise: the first's high fence, shared whole"
    );
    forged[low..low + 2].fill(0);
    let len = word(&forged, 17) as usize;
    let sum = common::crc32c_from(0, &forged[9..17]);
    let sum = common::crc32c_from(sum, &forged[25..25 + len]);
    forged[21..25].copy_from_slice(&sum.to_le_bytes());
    torn[25] ^= 1;
    std::fs::write(&slots[older], &forged).unwrap();
    std::fs::write(&slots[1 - older], &torn).unwrap();
    let names = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap());
    let names: Vec<String> = names
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    let last = names
        .iter()
        .find(|n| n.starts_with("par-") && n.ends_with("-.sup"))
        .expect("premise: the last partition's file");
    let mut fields: Vec<&str> = last.split('-').collect();
    assert!(!fields[3].is_empty(), "premise: a low fence: {last}");
    fields[3] = "";
    std::fs::rename(dir.join(last), dir.join(fields.join("-"))).unwrap();
    let found = || -> BTreeMap<PathBuf, Vec<u8>> {
        let files = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path());
        files.map(|p| (p.clone(), read(&p))).collect()
    };
    let before = found();
    let e = supdb::Db::open(&dir, opts()).err().expect("refused");
    assert_eq!(e.kind(), ErrorKind::Damaged, "{e}");
    let words = "partitions that leave a key to none or to two";
    assert!(e.to_string().contains(words), "{e}");
    assert!(found() == before, "the directory is left as found");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The key section's row computed again over the section as it stands.
fn forge_row(b: &mut [u8]) {
    let (ko, co) = key_section(b);
    let row = flatindex::checksum_row(&b[ko..ko + co], flatindex::PIECE_SHIFT, ko as u64);
    b[ko + co..ko + co + row.len()].copy_from_slice(&row);
}

/// What one reader did with one case.
#[derive(Debug, PartialEq)]
enum Verdict {
    Refused,
    Answered,
    /// Opened and answered something that was never written.
    Misread(String),
}

fn blob_verdict<B: Bytes>(open: supdb::Result<Blob<B>>, m: &Model) -> Verdict {
    let Ok(blob) = open else {
        return Verdict::Refused;
    };
    for (k, want) in m {
        let mut got: Vec<Vec<u8>> = Vec::new();
        if let Ok(n) = blob.read_all(k, vf(&mut |v| got.push(v.to_vec()))) {
            if got != *want || n as usize != want.len() {
                return Verdict::Misread(format!("read_all({k:02x?}) gave {} values", got.len()));
            }
        }
        if let Ok(c) = blob.count(k) {
            if c as usize != want.len() {
                return Verdict::Misread(format!("count({k:02x?}) = {c}"));
            }
        }
    }
    let mut seen = Vec::new();
    if blob
        .scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| seen.push((k.to_vec(), v.to_vec()))),
        )
        .is_ok()
    {
        let want: Vec<(Vec<u8>, Vec<u8>)> = m
            .iter()
            .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
            .collect();
        if seen != want {
            return Verdict::Misread(format!("scan gave {} pairs of {}", seen.len(), want.len()));
        }
    }
    Verdict::Answered
}

fn sparse_verdict<B: Bytes>(open: supdb::Result<SparseBlob<B>>, m: &Model) -> Verdict {
    let Ok(sp) = open else {
        return Verdict::Refused;
    };
    let mut walked = Vec::new();
    let r = sp.dictionary_counts(b"", None, |k: &[u8], n: u64| {
        walked.push((k.to_vec(), n));
        true
    });
    // A record with no value is no key of the walk's (`Blob::scan`).
    let want: Vec<(Vec<u8>, u64)> = m
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| (k.clone(), v.len() as u64))
        .collect();
    if r.is_ok() && walked != want {
        return Verdict::Misread(format!("dictionary_counts gave {} keys", walked.len()));
    }
    Verdict::Answered
}

/// Every reader over `b`, by name, each with the largest allocation it
/// asked for.
fn every_reader(b: &[u8], m: &Model) -> Vec<(&'static str, Verdict, usize)> {
    let path = common::scratch_name("hostile-map");
    std::fs::write(&path, b).unwrap();
    let mapped = unsafe { MmapBytes::open(&path) };
    let _ = std::fs::remove_file(&path);
    let mut out = Vec::new();
    let mut run = |name: &'static str, f: &mut dyn FnMut() -> Verdict| {
        PEAK.set(0);
        let v = f();
        out.push((name, v, PEAK.get()));
    };
    run("Blob(lent)", &mut || {
        blob_verdict(Blob::open(SliceBytes(b)), m)
    });
    run("Blob(copying)", &mut || {
        blob_verdict(Blob::open(Copying(b.to_vec())), m)
    });
    let mut mapped = Some(mapped);
    run("Blob(mapped)", &mut || match mapped.take().unwrap() {
        Ok(src) => blob_verdict(Blob::open(src), m),
        Err(_) => Verdict::Refused,
    });
    run("SparseBlob(lent)", &mut || {
        sparse_verdict(SparseBlob::open(SliceBytes(b)), m)
    });
    run("SparseBlob(copying)", &mut || {
        sparse_verdict(SparseBlob::open(Copying(b.to_vec())), m)
    });
    out
}

/// One case: no reader misreads or allocates past the bound, and where
/// `refuse` says so every reader refuses.
fn hold(name: &str, shape: usize, b: &[u8], m: &Model, refuse: bool) {
    for (reader, v, peak) in every_reader(b, m) {
        assert!(
            peak <= ALLOC_BOUND,
            "{name}: {reader} asked for {peak} bytes in one allocation"
        );
        if refuse {
            assert_eq!(v, Verdict::Refused, "{name}: {reader} opened");
        } else {
            assert!(!matches!(v, Verdict::Misread(_)), "{name}: {reader}: {v:?}");
        }
    }
    dump(name, shape, b, refuse);
}

/// A thread's peak is its own: an allocation on another raises none of it,
/// and one of its own is read whatever another thread sets.
#[test]
fn a_threads_peak_is_its_own() {
    PEAK.set(0);
    let mine = vec![0u8; 3 << 20];
    std::thread::spawn(|| {
        PEAK.set(0);
        std::hint::black_box(vec![0u8; 9 << 20]);
        assert!(PEAK.get() >= 9 << 20);
    })
    .join()
    .unwrap();
    std::hint::black_box(&mine);
    assert!((3 << 20..9 << 20).contains(&PEAK.get()), "{}", PEAK.get());
}

/// The fixture's premise: every pristine shape opens in every reader and
/// answers what was written, and names its row.
#[test]
fn every_reader_answers_every_pristine_shape() {
    for (i, (b, m)) in shapes().iter().enumerate() {
        assert!(key_section(b).1 > 0, "shape {i} names a row");
        dump_model(i, m);
        dump(&format!("pristine shape{i}"), i, b, false);
        for (reader, v, _) in every_reader(b, m) {
            assert_eq!(v, Verdict::Answered, "shape {i}: {reader}");
        }
    }
}

/// The reader by ranges reads what the whole reader reads, and refuses what
/// it refuses, at the words only one of them needs: a records' length short
/// of the region's, whose last record is then past it; a copy of a head
/// reserve past the object, which the open does not read; and a fence's copy
/// of another length than the fence, which neither reads and no plan names.
#[test]
fn the_reader_by_ranges_and_the_whole_one_take_the_same_files() {
    let (b, m) = &shapes()[0];
    let (ko, _) = key_section(b);
    let ext_word = |b: &mut [u8], word: usize, v: u64| {
        b[1024 + 8 * word..1032 + 8 * word].copy_from_slice(&v.to_le_bytes());
        forge_ext_header(b, |_| ());
    };
    let walked = |b: &[u8]| -> supdb::Result<usize> {
        SparseBlob::open(SliceBytes(b))?.dictionary_counts(b"", None, |_: &[u8], _: u64| true)
    };
    let keys = m.values().filter(|v| !v.is_empty()).count();
    let whole = |b: &[u8]| blob_verdict(Blob::open(SliceBytes(b)), m);

    let mut short = b.clone();
    let len = u64::from_le_bytes(short[ko + 96..ko + 104].try_into().unwrap()) - 1;
    short[ko + 96..ko + 104].copy_from_slice(&len.to_le_bytes());
    forge_ext_header(&mut short, |h| {
        h[96..104].copy_from_slice(&len.to_le_bytes())
    });
    forge_row(&mut short);
    assert_eq!(whole(&short), Verdict::Answered);
    assert_eq!(walked(&short).unwrap(), keys);

    let mut past = b.clone();
    ext_word(&mut past, 16, 1 << 50);
    assert_eq!(whole(&past), Verdict::Refused);
    assert!(walked(&past).is_err(), "a copy past the object");

    let mut other = b.clone();
    ext_word(&mut other, 12, 1 << 50);
    ext_word(&mut other, 13, 7);
    assert_eq!(whole(&other), Verdict::Answered);
    assert_eq!(walked(&other).unwrap(), keys);
    let plan = supdb::blob::open_sparse_ranges(&other[..4096], other.len() as u64).unwrap();
    let fence = ko as u64 + u64::from_le_bytes(other[ko + 120..ko + 128].try_into().unwrap());
    assert!(
        plan.iter().any(|&(at, n)| at <= fence && fence < at + n),
        "the plan names the fence the open reads: {plan:?}"
    );
}

/// A key index's hash and its superblock's magic are written together: a
/// keyed index (version 4) under the magic 0008, an index by FNV-1a
/// (version 3) under 0007. A segment of this writer with its magic set back
/// to 0007, and one with its key index's version set back to 3, each forged
/// whole -- the superblock's FNV, the extension's copy of the header and
/// the section's row -- would be read with a hash its writer never used and
/// find no key, so every reader refuses both.
#[test]
fn a_key_index_of_another_hash_than_its_magic_names_is_refused() {
    let (b, m) = &shapes()[0];
    let mut old_magic = b.clone();
    for slot in [0usize, 512] {
        old_magic[slot + 128..slot + 136].copy_from_slice(&0x5355_5044_4200_0007u64.to_ne_bytes());
    }
    forge_super(&mut old_magic);
    hold("a keyed index under the magic 0007", 0, &old_magic, m, true);

    let mut old_index = b.clone();
    let (ko, _) = key_section(&old_index);
    assert_eq!(
        &old_index[ko + 4..ko + 8],
        &4u32.to_le_bytes(),
        "the premise: a keyed index"
    );
    old_index[ko + 4..ko + 8].copy_from_slice(&3u32.to_le_bytes());
    forge_ext_header(&mut old_index, |h| {
        h[4..8].copy_from_slice(&3u32.to_le_bytes())
    });
    forge_row(&mut old_index);
    hold(
        "an index by FNV-1a under the magic 0008",
        0,
        &old_index,
        m,
        true,
    );
}

/// HI-1. A key section's `crc_off` word zeroed, in the section and in the
/// extension's copy of its header, and one bit flipped behind the header:
/// a row named as absent turned verification off and the flip was answered
/// as fact. Every segment names its row, so every reader refuses.
#[test]
fn a_key_section_that_names_no_row_is_refused() {
    for (i, (pristine, m)) in shapes().iter().enumerate() {
        let (ko, co) = key_section(pristine);
        for seed in 0..20u64 {
            let mut b = pristine.clone();
            b[ko + 160..ko + 168].fill(0);
            let mut r = seed ^ 0xc0ff;
            if seed >= 1 {
                let at = ko + 192 + (splitmix(&mut r) % (co - 192) as u64) as usize;
                b[at] ^= 1 << (splitmix(&mut r) % 8);
            }
            // The section's word alone: the sparse reader takes the header
            // from the extension's copy, which still names the row, and so
            // verifies what it reads; nobody may answer the flip.
            hold(
                &format!("crcoff shape{i} seed {seed} section"),
                i,
                &b,
                m,
                false,
            );
            forge_ext_header(&mut b, |h| h[160..168].fill(0));
            hold(&format!("crcoff shape{i} seed {seed}"), i, &b, m, true);
        }
    }
}

/// Superblock field `i` of both slots set to `v`.
fn set_super(b: &mut [u8], i: usize, v: u64) {
    for slot in [0usize, 512] {
        b[slot + i * 8..slot + i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
}

/// HI-2. Lengths in the file that sized an allocation before anything
/// held them to the object: a block table entry's stored length
/// (`bytes::take`'s scratch), which is read before the entry's checksum is
/// asked, and its uncompressed length (`Blob`'s decode buffer), which an
/// entry written with no checksum has nothing to hold, and the superblock's section lengths
/// under a forged FNV (`Sec::read`), which panicked on a capacity overflow
/// past `isize::MAX` and asked for the forged size below it. No reader asks
/// for more than the bound; a section past the high water is refused.
#[test]
fn a_length_from_the_file_sizes_nothing_the_object_cannot_hold() {
    for (i, (pristine, m)) in shapes().iter().enumerate() {
        let blk_off = u64::from_le_bytes(pristine[48..56].try_into().unwrap()) as usize;
        let n = u64::from_le_bytes(pristine[blk_off + 8..blk_off + 16].try_into().unwrap());
        assert!(n > 0, "shape {i} has blocks");
        for e in 0..n.min(6) as usize {
            let at = blk_off + 16 + e * 32;
            for (field, v) in [
                (8, 0xffff_ffffu32),
                (8, 0x7fff_ffff),
                (12, 0xffff_fff0),
                (12, 0x7fff_ffff),
            ] {
                let mut b = pristine.clone();
                b[at + field..at + field + 4].copy_from_slice(&v.to_le_bytes());
                let what = if field == 8 { "stored" } else { "uncompressed" };
                hold(
                    &format!("block shape{i} entry {e} {what}={v:#x}"),
                    i,
                    &b,
                    m,
                    false,
                );
            }
        }
        // The key section (fields 4 and 5) and the block table (7 and 8),
        // each length set in both its words so the open does not refuse it
        // as compressed first.
        for (stored, unc) in [(4, 5), (7, 8)] {
            for v in [3u64 << 30, 1 << 62, u64::MAX - 4095, u64::MAX] {
                let mut b = pristine.clone();
                set_super(&mut b, stored, v);
                set_super(&mut b, unc, v);
                forge_super(&mut b);
                hold(
                    &format!("superblock shape{i} f{stored}={v:#x}"),
                    i,
                    &b,
                    m,
                    true,
                );
            }
        }
    }
}

/// The superblock extension's word `i` (at 1024) set to `v`, its FNV
/// computed again.
fn forge_ext_word(b: &mut [u8], i: usize, v: u64) {
    let (at, n) = (1024, supdb::blob::SX_BYTES);
    b[at + i * 8..at + i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    let h = fnv(&b[at..at + n - 8]);
    b[at + n - 8..at + n].copy_from_slice(&h.to_le_bytes());
}

/// A redo log's place and a block table's length that a forger wrote under
/// checksums that hold: one past the object is refused as damage by every
/// open and every plan of one, before a byte of either is asked for.
#[test]
fn a_forged_log_or_table_past_the_object_is_refused_by_plan_and_open() {
    let (good, _) = shapes().remove(1);
    let kinds = |b: &[u8]| {
        let (head, n) = (&b[..4096], b.len() as u64);
        [
            Blob::open(SliceBytes(b)).err().map(|e| e.kind()),
            supdb::blob::open_ranges(head, n).err().map(|e| e.kind()),
            SparseBlob::open(SliceBytes(b)).err().map(|e| e.kind()),
            supdb::blob::open_sparse_ranges_opts(head, n, false)
                .err()
                .map(|e| e.kind()),
        ]
    };
    let n = good.len() as u64;
    let damaged = Some(ErrorKind::Damaged);
    for (off, kind) in [
        (n - 3, damaged),
        (n, damaged),
        ((1 << 32) + 8, damaged),
        (u64::MAX - 1, damaged),
        (n - 4, None),
    ] {
        let mut b = good.clone();
        b[n as usize - 4..].fill(0);
        for slot in [0usize, 512] {
            b[slot + 104..slot + 112].copy_from_slice(&off.to_le_bytes());
            b[slot + 112..slot + 120].copy_from_slice(&4u64.to_le_bytes());
        }
        forge_super(&mut b);
        // The object's last word may be a sum the open checks; the plan reads
        // none.
        match kind {
            Some(_) => assert_eq!(kinds(&b), [kind; 4], "a log at {off}"),
            None => assert_eq!(kinds(&b)[1], None, "a log in the last word"),
        }
    }

    // The extension names the table where the superblock does, as if that
    // were the copy a head reserve holds.
    let slot = if good[24..32] == [0u8; 8] { 512 } else { 0 };
    let word = |i: usize| {
        let at = slot + i * 8;
        u64::from_le_bytes(good[at..at + 8].try_into().unwrap())
    };
    let (off, len) = (word(6), word(7));
    let mut good = good.clone();
    forge_ext_word(&mut good, 10, off);
    forge_ext_word(&mut good, 11, len);
    assert_eq!(kinds(&good), [None; 4], "the premise, a table by the copy");
    for (i, v) in [
        (11, len + (1 << 32)),
        (11, u64::MAX),
        (10, off + (1 << 32)),
        (10, n - len + 1),
    ] {
        let mut b = good.clone();
        forge_ext_word(&mut b, i, v);
        assert_eq!(kinds(&b)[2..], [damaged; 2], "word {i} as {v}");
    }
}

/// Block `i`'s row, its offset in the file (`docs/layout.md`, 6.12).
fn block_row(b: &[u8], i: usize) -> usize {
    u64::from_le_bytes(b[48..56].try_into().unwrap()) as usize + 16 + i * 32
}

fn blocks_of(b: &[u8]) -> usize {
    let at = block_row(b, 0) - 8;
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap()) as usize
}

/// Block `i` said to lie at `off`, its checksums those of the bytes there.
fn forge_block_at(b: &mut [u8], i: usize, off: usize) {
    let (at, n) = (block_row(b, i), blocks_of(b));
    let stored = u32::from_le_bytes(b[at + 8..at + 12].try_into().unwrap()) as usize;
    b[at..at + 8].copy_from_slice(&(off as u64).to_le_bytes());
    let crc = |b: &[u8]| common::crc32c_from(0, b).to_le_bytes();
    let sum = crc(&b[off..off + stored]);
    b[at + 20..at + 24].copy_from_slice(&sum);
    let row = block_row(b, 0) + n * 32 + i * 64;
    if b[at + 24] & 4 != 0 {
        for (j, from) in (0..stored).step_by(4096).enumerate() {
            let sum = crc(&b[off + from..off + stored.min(from + 4096)]);
            b[row + j * 4..row + j * 4 + 4].copy_from_slice(&sum);
        }
    } else if b[at + 24] & 8 != 0 {
        let sum = crc(&b[at..at + 32]);
        b[row..row + 4].copy_from_slice(&sum);
    }
}

/// `b`, whose blocks `over` a reader is to refuse by their place: every
/// reader opens it, whether or not its open verifies the key section; every
/// key that names one of those blocks is refused by its read, its plan and
/// a scan from it, the second time as the first; and every other key is
/// answered. A file with no block checksums is refused at its open instead,
/// since no read of its blocks asks anything of them.
fn refused_by_place(name: &str, b: &[u8], m: &Model, over: impl Fn(usize) -> bool) {
    fn hold<B: Bytes>(name: &str, blob: &Blob<B>, m: &Model, over: &dyn Fn(usize) -> bool) {
        let mut refused = 0;
        for (rank, (k, want)) in m.iter().enumerate() {
            let (key, exts, _) = blob.exts_at_full(rank).unwrap();
            assert_eq!(key, k, "{name}");
            let is = (exts.iter()).any(|e| !e.is_inline() && over(e.block as usize));
            let mut got = Vec::new();
            let read = blob.read_all(k, vf(&mut |v| got.push(v.to_vec())));
            let scan = blob.scan_at(rank, 1, kv(&mut |_, _| ()));
            if is {
                refused += 1;
                let says = read.expect_err(name).to_string();
                assert!(says.contains("lies over the key index"), "{name}: {says}");
                assert!(blob.ranges_for(k).is_err(), "{name}: the plan");
                assert!(scan.is_err(), "{name}: a scan");
                let again = blob.read_all(k, vf(&mut |_| ())).expect_err(name);
                assert_eq!(again.to_string(), says, "{name}: again");
            } else {
                read.unwrap_or_else(|e| panic!("{name}: {k:02x?}: {e}"));
                assert_eq!(got, *want, "{name}");
                blob.ranges_for(k).unwrap();
            }
        }
        assert!(refused > 0, "{name}: no key names one");
    }
    let opts = |verify_index| supdb::blob::BlobOptions {
        verify_index,
        ..Default::default()
    };
    if u64::from_le_bytes(b[9 * 8..10 * 8].try_into().unwrap()) & 1 != 0 {
        for all in [true, false] {
            let says = Blob::open_with(SliceBytes(b), opts(all)).map(|_| ());
            let says = says.expect_err(name).to_string();
            assert!(says.contains("lies over the key index"), "{name}: {says}");
        }
        let says = SparseBlob::open(SliceBytes(b)).map(|_| ());
        let says = says.expect_err(name).to_string();
        assert!(says.contains("lies over the key index"), "{name}: {says}");
        return;
    }
    for all in [true, false] {
        let lent = Blob::open_with(SliceBytes(b), opts(all)).unwrap();
        hold(&format!("{name}, lent, {all}"), &lent, m, &over);
        let copied = Blob::open_with(Copying(b.to_vec()), opts(all)).unwrap();
        hold(&format!("{name}, copied, {all}"), &copied, m, &over);
    }
    let sparse = SparseBlob::open(SliceBytes(b)).unwrap();
    let mut walked = 0;
    sparse
        .dictionary_walk(
            b"",
            None,
            |_: &[u8], exts: &[supdb::index::Ext], _: &[u8]| {
                let is = (exts.iter()).any(|e| !e.is_inline() && over(e.block as usize));
                assert_eq!(
                    sparse.ranges_for_exts(exts).is_err(),
                    is,
                    "{name}: by ranges"
                );
                walked += usize::from(is);
                true
            },
        )
        .unwrap();
    assert!(walked > 0, "{name}: by ranges, no key names one");
}

/// A block and the key section that take the same bytes, under checksums that
/// hold there or under none that do: the block's reads fail, by its place
/// alone, and the rest of the file is read. The four orders a writer leaves
/// open: the section alone, blocks behind it, ahead of it, and on both sides.
#[test]
fn a_block_over_the_key_section_is_refused_and_every_order_of_them_opens() {
    let dir = common::scratch("hostile-orders");
    let mut all = shapes();
    let common_shapes = all.len();
    // The section alone, and one whose blocks outgrew its records before its
    // records outgrew them.
    for long in [0usize, 100] {
        let path = dir.join(format!("segment-{long}.supdb"));
        let opts = SegmentOptions {
            block_size: 512,
            ..SegmentOptions::default()
        };
        let mut w = SegmentWriter::create(&path, &opts).unwrap();
        w.set_inline_max(64);
        w.hold_the_smaller();
        let mut m = Model::new();
        for i in 0..200 + 100 * long {
            let k = format!("key-{i:06}").into_bytes();
            let v = vec![b'v'; if i % 10_000 < long { 3000 } else { 60 }];
            w.begin(&k).unwrap();
            w.value(&v);
            w.end().unwrap();
            m.insert(k, vec![v]);
        }
        w.finish(1).unwrap();
        all.push((std::fs::read(&path).unwrap(), m));
    }
    let mut orders = std::collections::BTreeSet::new();
    for (i, (good, m)) in all.iter().enumerate() {
        // The browser reader's cases of these two name their models.
        if i >= common_shapes {
            dump_model(i, m);
        }
        let (ko, _) = key_section(good);
        let len = u64::from_le_bytes(good[32..40].try_into().unwrap()) as usize;
        let n = blocks_of(good);
        let place = |b: usize| {
            let at = block_row(good, b);
            u64::from_le_bytes(good[at..at + 8].try_into().unwrap()) as usize
        };
        orders.insert(((0..n).any(|b| place(b) < ko), (0..n).any(|b| place(b) > ko)));
        for (reader, v, _) in every_reader(good, m) {
            assert_eq!(v, Verdict::Answered, "shape {i}: {reader}");
        }
        for b in [0, n / 2, n.saturating_sub(1)]
            .into_iter()
            .take(3 * n.min(1))
        {
            let stored = {
                let at = block_row(good, b);
                u32::from_le_bytes(good[at + 8..at + 12].try_into().unwrap()) as usize
            };
            // Inside the section, and over its first byte and its last.
            for off in [
                ko + 256,
                ko - stored.min(ko) + 1,
                ko + len - stored.min(len),
            ] {
                // Not where it takes the table too, which holds the
                // checksums of what it takes.
                let table = block_row(good, 0) - 16;
                if off + stored > good.len() || off < table + 16 + n * 96 && off + stored > table {
                    continue;
                }
                for holds in [true, false] {
                    let mut forged = good.clone();
                    let name = format!("overlap shape{i} block {b} at {off} ({holds})");
                    if holds {
                        forge_block_at(&mut forged, b, off);
                    } else {
                        let at = block_row(good, b);
                        forged[at..at + 8].copy_from_slice(&(off as u64).to_le_bytes());
                    }
                    refused_by_place(&name, &forged, m, |id| id == b);
                    hold(&name, i, &forged, m, false);
                }
            }
        }
        // The section said to run on over the blocks behind it.
        if (0..n).any(|b| place(b) >= ko + len) {
            let mut forged = good.clone();
            let first = (0..n).map(place).filter(|&p| p >= ko + len).min().unwrap();
            for word in [4, 5] {
                set_super(&mut forged, word, (first + 1 - ko) as u64);
            }
            forge_super(&mut forged);
            let name = format!("shape {i}, a longer section");
            refused_by_place(&name, &forged, m, |b| place(b) == first);
        }
    }
    assert_eq!(orders.len(), 4, "the premise, every order: {orders:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The bytes a reader took, and nothing lent.
struct Counted<'a>(&'a [u8], &'a std::sync::atomic::AtomicU64);

impl Bytes for Counted<'_> {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        self.1.fetch_add(dst.len() as u64, Ordering::Relaxed);
        SliceBytes(self.0).read_at(off, dst)
    }
}

/// An open reads the file a few times over at most, whatever its block table
/// says: a table of two thousand rows, each naming most of the file and the
/// key section with it, costs what one row does.
#[test]
fn an_open_reads_no_block_a_table_names() {
    let (good, _) = &shapes()[1];
    let mut read = Vec::new();
    for rows in [1usize, 2000] {
        let mut b = good.clone();
        b.resize(b.len().next_multiple_of(8), 0);
        let (at, stored) = (b.len(), (good.len() - 4096) as u32);
        b.extend(0x4B4C_4253u32.to_le_bytes());
        b.extend(32u32.to_le_bytes());
        b.extend((rows as u64).to_le_bytes());
        for _ in 0..rows {
            b.extend(4096u64.to_le_bytes());
            for w in [stored, stored, stored, 0xdead_beef] {
                b.extend(w.to_le_bytes());
            }
            b.extend([0u8; 8]);
        }
        let len = b.len();
        for (word, v) in [(6, at), (7, 16 + 32 * rows), (8, 16 + 32 * rows), (12, len)] {
            set_super(&mut b, word, v as u64);
        }
        forge_super(&mut b);
        let n = std::sync::atomic::AtomicU64::new(0);
        assert_eq!(Blob::open(Counted(&b, &n)).unwrap().blocks(), rows);
        let whole = n.swap(0, Ordering::Relaxed);
        SparseBlob::open(Counted(&b, &n)).unwrap();
        let sparse = n.load(Ordering::Relaxed);
        assert!(
            whole.max(sparse) <= 2 * len as u64,
            "{whole}, {sparse} of {len}"
        );
        read.push(whole.max(sparse));
    }
    assert!(read[1] - read[0] <= 2000 * 32 + 4096, "{read:?}");
}

/// A block's own checksum word is one a reader does not always ask: of a
/// chunked block it is ignored, and past a row's sixteen chunks a plain
/// block's bytes have no other. A block over the key section is refused with
/// that word wrong as with it right.
#[test]
fn a_block_over_the_key_section_is_refused_whichever_checksum_its_reads_ask() {
    let dir = common::scratch("hostile-asked");
    let mut r = 7;
    let few: Vec<u8> = (0..20_000).map(|_| splitmix(&mut r) as u8 & 3).collect();
    let long: Vec<u8> = (0..100_000).map(|_| splitmix(&mut r) as u8).collect();
    for (name, v, compress) in [
        ("chunked", &few, true),
        ("a long plain block", &long, false),
    ] {
        let path = dir.join("segment.supdb");
        let opts = SegmentOptions {
            block_size: 256 << 10,
            ..SegmentOptions::default()
        };
        let mut w = SegmentWriter::create(&path, &opts).unwrap();
        w.set_inline_max(64);
        w.set_compress(compress);
        let m: Model = [
            (b"a".to_vec(), vec![b"inline".to_vec()]),
            (b"b".to_vec(), vec![v.clone()]),
        ]
        .into();
        for (k, vs) in &m {
            w.begin(k).unwrap();
            w.value(&vs[0]);
            w.end().unwrap();
        }
        w.finish(1).unwrap();
        let mut b = std::fs::read(&path).unwrap();
        assert_eq!(blocks_of(&b), 1);
        let row = block_row(&b, 0);
        assert_eq!(b[row + 24] & 2 != 0, compress, "{name}");
        let at = u64::from_le_bytes(b[row..row + 8].try_into().unwrap()) as usize;
        let n = u32::from_le_bytes(b[row + 8..row + 12].try_into().unwrap()) as usize;
        // The block's bytes again past the end of the file, its row naming
        // them there, and the key section said to run on over them.
        let there = b.len();
        b.extend_from_within(at..at + n);
        b[row..row + 8].copy_from_slice(&(there as u64).to_le_bytes());
        if compress {
            b[row + 20..row + 24].fill(0);
        }
        if b[row + 24] & 8 != 0 {
            let sum = common::crc32c_from(0, &b[row..row + 32]).to_le_bytes();
            b[row + 32..row + 36].copy_from_slice(&sum);
        }
        let (ko, _) = key_section(&b);
        let len = b.len();
        for (word, to) in [(4, len - ko), (5, len - ko), (12, len)] {
            set_super(&mut b, word, to as u64);
        }
        forge_super(&mut b);
        refused_by_place(name, &b, &m, |_| true);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A superblock extension whose copy of the key section's header is another
/// one, under a checksum that holds: a reader that opens by the copy answered
/// an empty dictionary, or a part of one, where the reader that opens by the
/// section handed out every key. Every reader refuses it: the whole one at
/// its open, however it checks the keys, and the sparse one by its own walk of
/// the dictionary.
#[test]
fn an_extension_that_is_no_copy_of_the_header_is_refused() {
    for (i, (good, m)) in shapes().iter().enumerate() {
        let word =
            |b: &[u8], w: usize| u64::from_le_bytes(b[1024 + w * 8..][..8].try_into().unwrap());
        let nkeys = word(good, 20 + 7);
        assert_eq!(nkeys as usize, m.len(), "the premise, the copy's key count");
        for n in [0, 1, nkeys - 1] {
            for places_too in [false, true] {
                let mut b = good.clone();
                forge_ext_header(&mut b, |h| h[56..64].copy_from_slice(&n.to_le_bytes()));
                if places_too {
                    forge_ext_word(&mut b, 5, n * 4);
                }
                hold_refused(&b, m, &format!("shape {i}: {n} keys, {places_too}"));
            }
        }
        for w in 2..10 {
            let mut b = good.clone();
            let v = word(&b, w);
            forge_ext_word(&mut b, w, v + 8);
            hold_refused(&b, m, &format!("shape {i}: word {w}"));
        }
    }
}

/// The copies a head reserve holds of the fence, the row and the directory,
/// each a byte off and under a checksum made again: a reader over the file
/// answers by the section and one by its ranges by the copies, so an open that
/// has both refuses the file.
#[test]
fn a_head_reserves_copy_that_is_not_the_sections_is_refused() {
    let path = common::scratch("hostile-reserve").join("segment.supdb");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
    w.set_head_reserve(64 << 10);
    let mut m = Model::new();
    for i in 0..400 {
        let k = format!("key-{i:04}").into_bytes();
        w.begin(&k).unwrap();
        w.value(b"value");
        w.end().unwrap();
        m.insert(k, vec![b"value".to_vec()]);
    }
    w.finish(1).unwrap();
    let good = std::fs::read(&path).unwrap();
    dump_model(1_001, &m);
    dump("pristine: a head reserve's copies", 1_001, &good, false);
    // One said to end past the object is damage to the open and to its plan.
    let mut past = good.clone();
    forge_ext_word(&mut past, 12, good.len() as u64 - 8);
    let plan = supdb::blob::open_ranges(&past[..4096], past.len() as u64);
    let open = Blob::open(SliceBytes(&past)).map(|_| Vec::new());
    for (what, got) in [("plan", plan), ("open", open)] {
        let e = got.expect_err(what);
        assert_eq!(e.kind(), ErrorKind::Damaged, "{what}: {e}");
    }
    for (reader, v, _) in every_reader(&good, &m) {
        assert_eq!(v, Verdict::Answered, "{reader}");
    }
    let word =
        |w: usize| u64::from_le_bytes(good[1024 + w * 8..][..8].try_into().unwrap()) as usize;
    // Each copy's place, its length and the word of its checksum: the row's
    // is its own.
    for (name, at, len, sum) in [
        ("fence", word(12), word(13), Some(14)),
        ("row", word(15), word(9), None),
        ("directory", word(16), word(5), Some(17)),
    ] {
        assert!(at >= 4096 && len > 0, "the premise, a copy of the {name}");
        for i in [0, len - 1] {
            let mut b = good.clone();
            b[at + i] ^= 1;
            if let Some(w) = sum {
                let crc = common::crc32c_from(0, &b[at..at + len]);
                forge_ext_word(&mut b, w, crc.into());
            }
            let e = Blob::open(SliceBytes(&b)).err().expect(name);
            assert_eq!(e.kind(), ErrorKind::Damaged, "{name}: {e}");
            assert!(e.to_string().contains("copies"), "{name}: {e}");
        }
    }
}

/// What one reader alone holds of a head reserve refuses the file to that one
/// alone: a copy's checksum to the reader by ranges that takes the copy, and
/// the section's own row to the whole reader. The others answer what the file
/// was written with, values and all.
#[test]
fn a_side_of_a_head_reserve_is_refused_by_the_reader_that_reads_it() {
    let m: Model = (0..400u32)
        .map(|i| {
            let vs = (0..i % 4).map(|v| vec![v as u8 + 1; 5 + i as usize % 90]);
            (format!("key-{i:04}").into_bytes(), vs.collect())
        })
        .collect();
    let good = written("hostile-reserve-side", &m, 0, |w| {
        w.set_head_reserve(64 << 10)
    });
    let word = |w: usize| u64::from_le_bytes(good[1024 + w * 8..][..8].try_into().unwrap());
    for w in [12, 15, 16] {
        assert_ne!(word(w), 0, "premise: the copy word {w} places");
    }
    // A reader's answer, held to the model, or its refusal's words.
    let whole = |b: &[u8]| -> Result<(), String> {
        for v in [
            blob_verdict(Blob::open(SliceBytes(b)), &m),
            blob_verdict(Blob::open(Copying(b.to_vec())), &m),
        ] {
            assert!(!matches!(v, Verdict::Misread(_)), "{v:?}");
        }
        let r = Blob::open(SliceBytes(b));
        let copied = Blob::open(Copying(b.to_vec()));
        assert_eq!(r.is_ok(), copied.is_ok());
        r.map(|_| ()).map_err(|e| e.to_string())
    };
    let ranged = |b: &[u8], resident_directory: bool| -> Result<(), String> {
        let o = supdb::BlobOptions {
            resident_directory,
            ..Default::default()
        };
        let s = SparseBlob::open_with(SliceBytes(b), o).map_err(|e| e.to_string())?;
        let mut got = Model::new();
        s.dictionary_walk(b"", None, |k: &[u8], e: &[supdb::index::Ext], t: &[u8]| {
            let mut vs = Vec::new();
            s.read_exts(e, t, vf(&mut |v: &[u8]| vs.push(v.to_vec())))
                .unwrap();
            got.insert(k.to_vec(), vs);
            true
        })
        .map_err(|e| e.to_string())?;
        assert_eq!(got, m, "with its directory: {resident_directory}");
        Ok(())
    };
    let all = |b: &[u8]| [whole(b), ranged(b, false), ranged(b, true)];
    assert_eq!(all(&good), [Ok(()), Ok(()), Ok(())], "premise: sound");

    let copy = |what: &str| {
        Err(format!(
            "supdb: the {what} copy in the head reserve does not match its checksum"
        ))
    };
    let mut b = good.clone();
    forge_ext_word(&mut b, 14, word(14) ^ 1);
    assert_eq!(all(&b), [Ok(()), copy("fence"), copy("fence")]);
    let mut b = good.clone();
    forge_ext_word(&mut b, 17, word(17) ^ 1);
    assert_eq!(all(&b), [Ok(()), Ok(()), copy("directory")]);
    let mut b = good.clone();
    b[word(8) as usize] ^= 1;
    let row = Err("supdb: key index checksum mismatch in piece 0".to_string());
    assert_eq!(all(&b), [row, Ok(()), Ok(())]);
}

/// Every reader refuses `b` at its open or errs over its whole dictionary, and
/// the opens of every kind of a whole reader refuse it.
fn hold_refused(b: &[u8], m: &Model, what: &str) {
    for (reader, v, _) in every_reader(b, m) {
        if reader.starts_with("Blob") {
            assert_eq!(v, Verdict::Refused, "{what}: {reader}");
        }
    }
    let path = common::scratch_name("hostile-lazy");
    std::fs::write(&path, b).unwrap();
    let src = unsafe { MmapBytes::open(&path) }.unwrap();
    let _ = std::fs::remove_file(&path);
    let lazy = Blob::open_checked_as_read(src, supdb::BlobOptions::default());
    assert!(lazy.is_err(), "{what}: checked as it is read");
    for resident_directory in [false, true] {
        let o = supdb::BlobOptions {
            resident_directory,
            ..Default::default()
        };
        if let Ok(s) = SparseBlob::open_with(SliceBytes(b), o) {
            let r = s.dictionary_counts(b"", None, |_, _| true);
            assert_eq!(r.unwrap_err().kind(), ErrorKind::Damaged, "{what}");
        }
    }
}

/// A slot that holds under supdb's magic of another version is a file of
/// another release, said as one: it is not damaged. Under its old checksum
/// it is damage, and so is a magic that is not supdb's.
#[test]
fn a_segment_of_another_version_is_unsupported_and_not_damaged() {
    let (good, _) = shapes().remove(1);
    let kinds = |b: &[u8]| {
        let head = &b[..4096];
        [
            Blob::open(SliceBytes(b)).err().map(|e| e.kind()),
            SparseBlob::open(SliceBytes(b)).err().map(|e| e.kind()),
            supdb::blob::open_sparse_ranges_opts(head, b.len() as u64, false)
                .err()
                .map(|e| e.kind()),
        ]
    };
    for (magic, forged, kind) in [
        (0x5355_5044_4200_0009u64, true, ErrorKind::Unsupported),
        (0x5355_5044_4200_0006, true, ErrorKind::Unsupported),
        (0x5355_5044_4200_0009, false, ErrorKind::Damaged),
        (0x5355_5044_4300_0009, true, ErrorKind::Damaged),
    ] {
        let mut b = good.clone();
        for slot in [0usize, 512] {
            b[slot + 128..slot + 136].copy_from_slice(&magic.to_le_bytes());
        }
        if forged {
            forge_super(&mut b);
        }
        assert_eq!(kinds(&b), [Some(kind); 3], "{magic:x}, forged {forged}");
    }
    // The second slot alone.
    let mut b = good.clone();
    b.copy_within(0..512, 512);
    b[..512].fill(0);
    b[512 + 128..512 + 136].copy_from_slice(&0x5355_5044_4200_0009u64.to_le_bytes());
    let h = fnv(&b[512..512 + 136]);
    b[512 + 136..512 + 144].copy_from_slice(&h.to_le_bytes());
    assert_eq!(kinds(&b), [Some(ErrorKind::Unsupported); 3]);
}

/// A fence key made a lesser rank's, under checksums that hold: a range
/// whose window that moves past its first keys is refused by the reader that
/// goes by the window, and every other range answers what the whole reader
/// does.
#[test]
fn a_range_short_of_a_key_by_a_forged_fence_is_refused() {
    let dir = common::scratch("hostile-fence");
    let path = dir.join("segment.supdb");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
    let key = |i: usize| format!("key-{i:04}").into_bytes();
    for i in 0..120 {
        w.begin(&key(i)).unwrap();
        w.value(b"v");
        w.end().unwrap();
    }
    w.finish(1).unwrap();
    let b = std::fs::read(&path).unwrap();
    let (ko, _) = key_section(&b);
    let word = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap()) as usize;
    let (offs, n, stride) = (word(&b, ko + 120), word(&b, ko + 128), word(&b, ko + 136));
    assert_eq!((n, stride), (8, 16), "the premise, a key in sixteen");
    let third = u32::from_le_bytes(b[ko + offs + 12..ko + offs + 16].try_into().unwrap()) as usize;
    let at = ko + offs + 4 * (n + 1) + third;
    assert_eq!(
        b[at..at + 8],
        key(48),
        "the premise, the fence's fourth key"
    );
    let sound = b;
    // Named below its rank's key, 48, the fence moves a window past the
    // first keys of a range; named above it, short of the last.
    for (named, refusals) in [(33, 45), (63, 30)] {
        let mut b = sound.clone();
        b[at..at + 8].copy_from_slice(&key(named));
        forge_row(&mut b);
        let whole = Blob::open(SliceBytes(&b)).unwrap();
        let sparse = SparseBlob::open(SliceBytes(&b)).unwrap();
        let mut refused = 0;
        for lo in 0..120 {
            for hi in [Some(lo + 1), Some(lo + 20), None] {
                let hi = hi.filter(|&h| h < 120);
                let mut want = Vec::new();
                whole
                    .scan_counts(&key(lo), usize::MAX, |k, n| {
                        if hi.is_some_and(|h| k >= &key(h)[..]) {
                            return false;
                        }
                        want.push((k.to_vec(), n));
                        true
                    })
                    .unwrap();
                assert_eq!(want.len(), hi.unwrap_or(120) - lo, "the whole reader");
                let mut got = Vec::new();
                let end = hi.map(key);
                match sparse.dictionary_counts(&key(lo), end.as_deref(), |k, n| {
                    got.push((k.to_vec(), n));
                    true
                }) {
                    Ok(_) => assert_eq!(got, want, "{lo}..{hi:?}"),
                    Err(e) => {
                        assert_eq!(e.kind(), ErrorKind::Damaged, "{e}");
                        assert!(got.is_empty(), "{lo}..{hi:?} refused past a key");
                        assert!(
                            (named + 1..=48).contains(&lo)
                                || hi.is_some_and(|h| (49..=named).contains(&h)),
                            "{lo}..{hi:?} refused"
                        );
                        refused += 1;
                    }
                }
            }
        }
        assert_eq!(refused, refusals, "fence at {named}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The sparse open's two plans over `b`, as a host that fetches by range
/// asks for them: each refuses or names ranges inside the object.
fn plans_hold(name: &str, b: &[u8]) {
    let len = b.len() as u64;
    let inside = |v: &[(u64, u64)]| {
        v.iter()
            .all(|&(o, l)| o.checked_add(l).is_some_and(|e| e <= len))
    };
    for directory in [false, true] {
        if let Ok(v) = supdb::blob::open_sparse_ranges_opts(&b[..4096], len, directory) {
            assert!(inside(&v), "{name}: the first plan names {v:?}");
        }
        if let Ok(v) = supdb::blob::sparse_open_ranges_via_opts(&SliceBytes(b), directory) {
            assert!(inside(&v), "{name}: the first plan names {v:?}");
        }
        let ko = u64::from_le_bytes(b[24..32].try_into().unwrap()) as usize;
        if let Some(h) = b.get(ko..ko.saturating_add(flatindex::HEADER_BYTES)) {
            if let Ok(v) = supdb::blob::open_sparse_fence_ranges_opts(&b[..4096], len, h, directory)
            {
                assert!(inside(&v), "{name}: the fence plan names {v:?}");
            }
        }
    }
}

/// HI-3. The sparse open summed offsets out of the file unchecked: the
/// superblock's `key_off` at the top of the u64 range under a forged FNV
/// overflowed the sum of it and the fence's offset (a panic in a checked
/// build, an index out of the verified-piece bitmap in release), and the
/// open plans summed the extension's ranges and the key header's offsets
/// the same way. Every sum is checked now, and every planned range is held
/// to the object.
#[test]
fn an_offset_at_the_top_of_the_range_panics_no_sparse_open() {
    for (i, (pristine, m)) in shapes().iter().enumerate() {
        for v in [u64::MAX - 4095, u64::MAX] {
            for both in [false, true] {
                let mut b = pristine.clone();
                b[24..32].copy_from_slice(&v.to_le_bytes());
                if both {
                    b[512 + 24..512 + 32].copy_from_slice(&v.to_le_bytes());
                }
                forge_super(&mut b);
                let name = format!("key_off shape{i} {v:#x} both {both}");
                plans_hold(&name, &b);
                hold(&name, i, &b, m, true);
            }
        }
        // The extension's fence, directory, hash and row ranges (words 2
        // to 9) and its copies' offsets (10, 12, 15, 16).
        for w in [2usize, 3, 4, 5, 6, 7, 8, 9, 10, 12, 15, 16] {
            for v in [u64::MAX - 4095, u64::MAX, 1 << 62] {
                let mut b = pristine.clone();
                forge_ext_word(&mut b, w, v);
                let name = format!("extension shape{i} w{w}={v:#x}");
                plans_hold(&name, &b);
                hold(&name, i, &b, m, false);
            }
        }
        // With the extension gone, the fence plan reads the key header:
        // its directory and row offsets at the top of the range, the row
        // computed again.
        let (ko, _) = key_section(pristine);
        for w in [10usize, 15, 20] {
            for v in [u64::MAX - 4095, u64::MAX] {
                let mut b = pristine.clone();
                b[1024..1032].fill(0);
                b[ko + w * 8..ko + w * 8 + 8].copy_from_slice(&v.to_le_bytes());
                if w != 20 {
                    forge_row(&mut b);
                }
                let name = format!("key header shape{i} w{w}={v:#x}");
                plans_hold(&name, &b);
                hold(&name, i, &b, m, false);
            }
        }
    }
}

/// A key section whose header lays its hash, its directory or its records over
/// one another, or says of the records that they have room past the section,
/// under checksums that hold: every reader refuses it at its open.
#[test]
fn regions_over_each_other_are_refused_by_every_reader() {
    for (i, (good, m)) in shapes().iter().enumerate() {
        let ko = key_section(good).0;
        let word =
            |w: usize| u64::from_le_bytes(good[ko + w * 8..][..8].try_into().unwrap()) as usize;
        // Words 8, 9: the hash's slots and place. 10: the directory's place.
        // 11, 13: the records' place and room.
        let (hash, dir, recs) = (word(9), word(10), word(11));
        let len = u64::from_le_bytes(good[32..40].try_into().unwrap()) as usize;
        let sets = [
            ("the hash over the directory", 9, dir),
            ("the directory over the hash", 10, hash),
            ("the directory over the records", 10, recs),
            ("the hash over the records", 9, recs),
            ("room past the section", 13, len - recs + 1),
            ("room into the rest", 13, hash.max(dir).max(recs) + 4 - recs),
        ];
        for (what, w, v) in sets {
            // With the records behind both, the rest is the row alone.
            if what == "room into the rest" && hash.max(dir) < recs {
                continue;
            }
            let mut b = good.clone();
            let v = (v as u64).to_le_bytes();
            b[ko + w * 8..ko + w * 8 + 8].copy_from_slice(&v);
            forge_row(&mut b);
            forge_ext_header(&mut b, |h| h[w * 8..w * 8 + 8].copy_from_slice(&v));
            // The extension's own words of the two places.
            for (x, of) in [(4, 10), (6, 9)] {
                if of == w {
                    forge_ext_word(&mut b, x, u64::from_le_bytes(v));
                }
            }
            hold(&format!("{what} shape{i}"), i, &b, m, true);
        }
    }
}

/// HI-4. A u64 header word narrowed to `usize`: on wasm32 `2^32` read as
/// 0, and the key header's `recs_cap` (word 13) at `2^32` or `2^62` made
/// the parse `clamp` with its minimum past its maximum, which panicked,
/// and under the browser module's `panic = "abort"` killed the instance.
/// Every word of the key header from the key count on is set past 32 bits
/// with the row computed again, and the superblock's lengths under a
/// forged FNV: a 64-bit reader refuses or answers as written, and the
/// browser reader (`web/hostile.test.mjs`) the same, never trapping.
#[test]
fn a_header_word_past_32_bits_is_refused_and_never_narrowed() {
    for (i, (pristine, m)) in shapes().iter().enumerate() {
        let (ko, _) = key_section(pristine);
        for w in 7..20usize {
            for v in [1u64 << 32, (1 << 32) + 1, 1 << 62, u64::MAX] {
                let mut b = pristine.clone();
                b[ko + w * 8..ko + w * 8 + 8].copy_from_slice(&v.to_le_bytes());
                forge_row(&mut b);
                // The extension's copy, which the sparse open reads first.
                forge_ext_header(&mut b, |h| {
                    h[w * 8..w * 8 + 8].copy_from_slice(&v.to_le_bytes())
                });
                hold(&format!("keyheader shape{i} w{w}={v:#x}"), i, &b, m, false);
            }
        }
        for f in [4usize, 7] {
            for v in [1u64 << 32, (1 << 32) + 4096] {
                let mut b = pristine.clone();
                set_super(&mut b, f, v);
                set_super(&mut b, f + 1, v);
                forge_super(&mut b);
                hold(&format!("superblock shape{i} f{f}={v:#x}"), i, &b, m, true);
            }
        }
    }
}

/// The cases, for the browser reader (`web/hostile.test.mjs`): each case's
/// bytes and whether every reader must refuse it, under the directory
/// `SUPDB_HOSTILE_DUMP` names. Every other test here writes its cases there
/// when it is set; this one writes the pristine shapes and their models.
fn dump(name: &str, shape: usize, b: &[u8], refuse: bool) {
    let Some(d) = std::env::var_os("SUPDB_HOSTILE_DUMP") else {
        return;
    };
    use std::io::Write;
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = PathBuf::from(d);
    std::fs::create_dir_all(&d).unwrap();
    let n = N.fetch_add(1, Ordering::Relaxed);
    let file = format!("{}-{n}.sup", std::process::id());
    std::fs::write(d.join(&file), b).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(d.join("cases.tsv"))
        .unwrap();
    let verdict = if refuse { "refuse" } else { "hold" };
    // One write a line, under a lock: the tests run on threads of their
    // own, and a formatted write is several.
    static LINE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _held = LINE.lock().unwrap();
    f.write_all(format!("{file}\t{shape}\t{verdict}\t{name}\n").as_bytes())
        .unwrap();
}

/// Shape `i`'s model for the browser reader: each key, in hex, and its
/// count of values.
fn dump_model(i: usize, m: &Model) {
    let Some(d) = std::env::var_os("SUPDB_HOSTILE_DUMP") else {
        return;
    };
    let d = PathBuf::from(d);
    std::fs::create_dir_all(&d).unwrap();
    let rows: Vec<String> = m
        .iter()
        .map(|(k, v)| {
            let hex: String = k.iter().map(|b| format!("{b:02x}")).collect();
            format!("[\"{hex}\",{}]", v.len())
        })
        .collect();
    std::fs::write(
        d.join(format!("shape{i}.json")),
        format!("[{}]", rows.join(",")),
    )
    .unwrap();
}

// -------------------------------------------------------------- the store

/// Every value of `key` the store answers.
fn values(db: &supdb::Db, key: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    db.read_all(key, vf(&mut |v| out.push(v.to_vec()))).unwrap();
    out
}

/// Every key the store's scan answers, with its value's length.
fn scanned(db: &supdb::Db) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| out.push((k.len(), v.len()))),
    )
    .unwrap();
    out
}

fn refused(r: supdb::Result<()>, what: &str) {
    let e = r.expect_err(what);
    assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{what}: {e}");
    assert!(e.to_string().contains("longer than"), "{what}: {e}");
}

/// A handle's writes (`Options::shared_writers`) of `key` and `value`, one
/// of them past its limit: each refused with nothing written.
fn handle_refuses(key: &[u8], value: &[u8]) {
    let dir = common::scratch("handle");
    let mut db = supdb::Db::create(
        &dir,
        supdb::Options {
            sync: supdb::SyncPolicy::Unlogged,
            scan_block_cache: false,
            upkeep: supdb::Upkeep::Inline,
            direct_ingest: false,
            atomicity: supdb::Atomicity::Write,
            shared_writers: true,
            ..common::options()
        },
    )
    .unwrap();
    let h = db.writer().unwrap();
    let mut answers = vec![
        h.put(key, value),
        h.append(key, value),
        // The writes on a condition, and the read-modify-write.
        h.put_if(key, None, value).map(|_| true),
        h.rmw(key, value, common::vf(&mut |_| {})),
    ];
    if value.len() <= supdb::MAX_VALUE_LEN {
        answers.push(h.delete(key));
        answers.push(h.delete_if(key, None).map(|_| true));
    }
    for r in answers {
        let e = r.expect_err("a handle's write");
        assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{e}");
    }
    drop(h);
    db.commit().unwrap();
    assert!(values(&db, key).is_empty());
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// HI-5. A key over 65,535 bytes was stored in release as another key: its
/// length went into a 16-bit word, so 65,536 bytes landed on the empty key
/// and 70,000 on its first 4,464 bytes, and a checked build panicked. Every
/// write entry point refuses it now -- `put`, `append`, `delete`, both
/// batches, a transaction, a handle's write, an ordered load's next key,
/// and the public segment writer -- with nothing of the write taken, and
/// 65,535 bytes round-trips through the live table, a flush and a reopen.
/// In a store in the clear and in a store in one file.
#[test]
fn a_key_past_65535_bytes_is_refused_at_every_write() {
    for one_file in [false, true] {
        let dir = common::scratch(if one_file { "bigkey-one" } else { "bigkey" });
        let opts = || supdb::Options {
            one_file,
            ..common::options()
        };
        let mut db = supdb::Db::create(&dir, opts()).unwrap();
        // An ordered load first, so the last refusal below is an ordered
        // load's next key.
        for i in 0..100u32 {
            db.append(format!("a{i:04}").as_bytes(), b"v");
        }
        db.commit().unwrap();
        // The load is a direct run, and its next key past the limit is
        // refused with the run left open.
        assert!(
            db.run_synced_bytes().is_some(),
            "the load is an ordered run"
        );
        let mut last = vec![b'z'; supdb::MAX_KEY_LEN + 1];
        last[0] = b'~';
        db.append(&last, b"4");
        refused(db.commit(), "an ordered load's next key");
        assert!(db.run_synced_bytes().is_some(), "the refusal left the run");
        assert!(values(&db, &last).is_empty());
        db.append(b"", b"the empty key's");
        db.commit().unwrap();
        let edge = vec![b'k'; supdb::MAX_KEY_LEN];
        db.put(&edge, b"edge");
        db.commit().unwrap();
        for n in [supdb::MAX_KEY_LEN + 1, 70_000] {
            let long = vec![b'k'; n];
            db.append(&long, b"long");
            refused(db.commit(), "append");
            db.put(&long, b"long");
            refused(db.commit(), "put");
            db.delete(&long);
            refused(db.commit(), "delete");
            // The writes on a condition answer the refusal themselves.
            refused(db.put_if(&long, None, b"long").map(|_| ()), "put_if");
            refused(db.delete_if(&long, None).map(|_| ()), "delete_if");
            // A batch is refused whole: its key that fits is not written.
            db.append_batch(&[(b"b-fits", b"1"), (&long, b"2")]);
            refused(db.commit(), "append_batch");
            db.put_batch(&[(b"c-fits", b"1"), (&long, b"2")]);
            refused(db.commit(), "put_batch");
            let mut t = db.begin();
            t.append(b"d-fits", b"1");
            t.append(&long, b"2");
            refused(t.commit(), "a transaction");
            // Nothing of any of them landed, on the key or on another.
            db.commit().unwrap();
            assert!(values(&db, &long).is_empty(), "{n}: the long key");
            assert!(values(&db, &long[..n % 65_536]).is_empty() || n % 65_536 == 0);
            assert_eq!(values(&db, b""), vec![b"the empty key's".to_vec()], "{n}");
            for k in [&b"b-fits"[..], b"c-fits", b"d-fits"] {
                assert!(values(&db, k).is_empty(), "{n}: {k:?}");
            }
        }
        let want = |db: &supdb::Db| {
            assert_eq!(values(db, &edge), vec![b"edge".to_vec()]);
            assert_eq!(values(db, b""), vec![b"the empty key's".to_vec()]);
            let s = scanned(db);
            assert_eq!(s.len(), 102, "{s:?}");
            assert!(s.iter().all(|&(k, _)| k <= supdb::MAX_KEY_LEN));
        };
        want(&db);
        db.flush().unwrap();
        want(&db);
        db.close().unwrap();
        let db = supdb::Db::open(&dir, opts()).unwrap();
        want(&db);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    handle_refuses(&vec![b'k'; supdb::MAX_KEY_LEN + 1], b"v");
    // The public segment writer.
    let dir = common::scratch("bigkey-seg");
    let long = vec![b'k'; supdb::MAX_KEY_LEN + 1];
    let opts = SegmentOptions::default();
    let mut w = SegmentWriter::create(dir.join("a.sup"), &opts).unwrap();
    assert!(w.begin(&long).is_err(), "begin");
    let mut w = SegmentWriter::create(dir.join("b.sup"), &opts).unwrap();
    assert!(w.put_one(&long, b"v").is_err(), "put_one");
    let _ = std::fs::remove_dir_all(&dir);
}

/// HI-5's values: a value's length is a 32-bit word in the live table, so a
/// value past 4 GiB would be stored as a shorter one. Refused at the store's
/// writes as a long key is, its bytes never touched: the value is a mapping
/// of a sparse file, so no memory backs it.
#[cfg(target_pointer_width = "64")]
#[test]
fn a_value_past_4_gib_is_refused_at_every_write() {
    let dir = common::scratch("bigvalue");
    let path = dir.join("value");
    let f = std::fs::File::create(&path).unwrap();
    f.set_len(supdb::MAX_VALUE_LEN as u64 + 1).unwrap();
    drop(f);
    let map = unsafe { MmapBytes::open(&path) }.unwrap();
    let big = map.slice_at(0, supdb::MAX_VALUE_LEN + 1).unwrap();
    let store = dir.join("store");
    std::fs::create_dir_all(&store).unwrap();
    let mut db = supdb::Db::create(&store, common::options()).unwrap();
    db.append(b"k", big);
    refused(db.commit(), "append");
    db.put(b"k", big);
    refused(db.commit(), "put");
    db.append_batch(&[(b"j", b"1"), (b"k", big)]);
    refused(db.commit(), "append_batch");
    db.put_batch(&[(b"j", b"1"), (b"k", big)]);
    refused(db.commit(), "put_batch");
    db.commit().unwrap();
    assert!(values(&db, b"k").is_empty() && values(&db, b"j").is_empty());
    db.close().unwrap();
    handle_refuses(b"k", big);
    drop(map);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A run of ordered ingest keeps a value in its record stream and names
/// its length in 24 bits (`ref_pack`), and took any value `inline_bytes`
/// let inline: with `inline_bytes` past 16 MiB, a value of 17 MiB went
/// into the run with its length cut to its low 24 bits in release, and a
/// checked build panicked. A value past what the run names goes the
/// general way now. And the general table gave a value past its arena's
/// block of 4 MiB a block of its own, whose rounding's room the next
/// reservation took, at an offset whose slot was never published: a
/// panic, in either build. Each value reads back whole, live, after a
/// flush and after a reopen, beside the short ones either side of it.
/// The reopened store reads its key sections whole or by the piece, as its
/// check of them says (`KeyCheck`): a record past any window is no absent
/// key.
#[test]
fn a_value_past_what_a_run_names_is_taken_whole() {
    for check in [
        supdb::KeyCheck::AtOpen,
        supdb::KeyCheck::AtFirstRead,
        supdb::KeyCheck::Never,
    ] {
        long_values_read_whole(check);
    }
}

fn long_values_read_whole(key_check: supdb::KeyCheck) {
    let dir = common::scratch("direct-long");
    let opts = supdb::Options {
        inline_bytes: 32 << 20,
        key_check,
        ..common::options()
    };
    let long: Vec<u8> = (0..(17u32 << 20)).map(|i| (i % 251) as u8).collect();
    let mut db = supdb::Db::create(&dir, opts.clone()).unwrap();
    // Appends in key order into an empty store: the run's shape.
    db.append(b"a", b"short");
    db.append(b"b", &long);
    db.append(b"c", b"after");
    db.commit().unwrap();
    // And a put of the long value into the general table, with a short
    // value behind it in the same table: a value past the arena's block
    // has a block of its own, which the next reservation stepped into.
    db.put(b"d", &long);
    db.put(b"e", b"behind");
    db.commit().unwrap();
    let check = |db: &supdb::Db, what: &str| {
        assert_eq!(values(db, b"a"), [b"short".to_vec()], "{what}");
        let got = values(db, b"b");
        assert!(
            got.len() == 1 && got[0] == long,
            "{what}: the long value whole"
        );
        assert_eq!(values(db, b"c"), [b"after".to_vec()], "{what}");
        let got = values(db, b"d");
        assert!(
            got.len() == 1 && got[0] == long,
            "{what}: the long put whole"
        );
        assert_eq!(values(db, b"e"), [b"behind".to_vec()], "{what}");
    };
    check(&db, "live");
    db.flush().unwrap();
    check(&db, "flushed");
    db.close().unwrap();
    let db = supdb::Db::open(&dir, opts.clone()).unwrap();
    check(&db, "reopened");
    db.close().unwrap();
    // Read by the piece, as a store checked at first read is: a record
    // that holds its value inline is as long as the value, past any window
    // a reader starts with.
    let db = supdb::Db::open(
        &dir,
        supdb::Options {
            key_check: supdb::KeyCheck::AtFirstRead,
            ..opts
        },
    )
    .unwrap();
    check(&db, "reopened, read by the piece");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A key of more values than an extent counts is cut into several extents as
/// a run past its length is, each counting no more than one may
/// (`set_max_extent_values`), by a record of either layout and whatever its
/// values are; a key of exactly as many is one extent.
#[test]
fn a_key_of_more_values_than_an_extent_counts_is_cut_and_read_as_one_key() {
    const MOST: usize = 100;
    let dir = common::scratch("cut-values");
    for (shape, inline) in [0usize, 1 << 20].into_iter().enumerate() {
        let path = dir.join(format!("cut-{shape}.sup"));
        let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
        w.set_inline_max(inline);
        w.set_max_extent_values(MOST);
        let value = |k: u8, i: usize| match k {
            b'e' => Vec::new(),
            b'm' => vec![i as u8; i % 4],
            _ => (i as u32).to_le_bytes().to_vec(),
        };
        let mut m = Model::new();
        for (k, n) in [
            (&b"a-at"[..], MOST),
            (b"b-past", MOST + 1),
            (b"e-empties", 250),
            (b"f-fixed", 2 * MOST),
            (b"m-mixed", 250),
            (b"z-one", 1),
        ] {
            let vs: Vec<Vec<u8>> = (0..n).map(|i| value(k[0], i)).collect();
            w.begin(k).unwrap();
            vs.iter().for_each(|v| w.value(v));
            w.end().unwrap();
            m.insert(k.to_vec(), vs);
        }
        w.finish(1).unwrap();
        let b = std::fs::read(&path).unwrap();
        let blob = Blob::open(SliceBytes(&b)).unwrap();
        for rank in 0..blob.keys() {
            let (k, exts) = blob.exts_at(rank).unwrap();
            let n = m[k].len();
            assert_eq!(exts.len(), n.div_ceil(MOST), "inline {inline}: {k:?}");
            assert!(exts.iter().all(|e| e.records() as usize <= MOST));
            // Cut, it is written prefixed: one that is not, is not.
            assert!(k != b"a-at" || exts[0].is_fixed(), "inline {inline}");
            assert_eq!(blob.count(k).unwrap(), n as u64);
        }
        drop(blob);
        let id = 200 + shape;
        dump_model(id, &m);
        hold(&format!("pristine cut values {inline}"), id, &b, &m, false);
        for (reader, v, _) in every_reader(&b, &m) {
            assert_eq!(v, Verdict::Answered, "inline {inline}: {reader}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A key's run past what one extent's length holds: cut into several
/// extents of one record, which every reader reads as one key. The cut's
/// limit is 4 GiB less a byte; a test's seam (`set_max_extent`) sets it
/// small, so runs of a few hundred bytes are cut as a run past 4 GiB is.
/// Among the values: the empty value, one exactly at the limit, one past
/// it (alone in its extent), and runs of one width (fixed) and of many.
/// Each shape is read by every reader against what was written, and its
/// premise held: the cut keys' records name several extents.
#[test]
fn a_run_past_an_extent_is_cut_into_several_and_read_as_one_key() {
    const CUT: usize = 100;
    let dir = common::scratch("cut");
    for (shape, (compress, block)) in [(false, 4096), (true, 4096), (false, 512)]
        .into_iter()
        .enumerate()
    {
        let path = dir.join(format!("cut-{shape}.sup"));
        let opts = SegmentOptions {
            block_size: block,
            ..SegmentOptions::default()
        };
        let mut w = SegmentWriter::create(&path, &opts).unwrap();
        w.set_compress(compress);
        w.set_inline_max(64);
        w.set_max_extent(CUT);
        let mut m = Model::new();
        let mut r = 0xc07 ^ shape as u64;
        let runs: Vec<(Vec<u8>, Vec<Vec<u8>>)> = vec![
            (b"a-small".to_vec(), vec![b"x".to_vec()]),
            (b"b-at-limit".to_vec(), vec![vec![7u8; CUT]]),
            (
                b"c-past-limit".to_vec(),
                vec![vec![8u8; CUT + 1], b"after".to_vec()],
            ),
            (
                b"d-fixed".to_vec(),
                (0..40).map(|i| vec![i as u8; 8]).collect(),
            ),
            (
                b"e-mixed".to_vec(),
                (0..60)
                    .map(|i| match i % 7 {
                        0 => Vec::new(),
                        3 => vec![9u8; CUT],
                        _ => (0..splitmix(&mut r) % 50)
                            .map(|_| splitmix(&mut r) as u8)
                            .collect(),
                    })
                    .collect(),
            ),
            (b"f-empties".to_vec(), vec![Vec::new(); 300]),
            (b"g-small".to_vec(), vec![b"y".to_vec(), b"z".to_vec()]),
        ];
        for (k, vs) in &runs {
            w.begin(k).unwrap();
            for v in vs {
                w.value(v);
            }
            w.end().unwrap();
            m.insert(k.clone(), vs.clone());
        }
        w.finish(1).unwrap();
        let b = std::fs::read(&path).unwrap();
        let blob = Blob::open(SliceBytes(&b)).unwrap();
        let several: Vec<&[u8]> = (0..blob.keys())
            .filter_map(|rank| {
                blob.exts_at(rank)
                    .filter(|(_, e)| e.len() > 1)
                    .map(|(k, _)| k)
            })
            .collect();
        for k in [&b"c-past-limit"[..], b"d-fixed", b"e-mixed", b"f-empties"] {
            assert!(
                several.contains(&k),
                "shape {shape}: {k:?} names one extent: {several:?}"
            );
        }
        assert!(
            !several.contains(&&b"b-at-limit"[..]),
            "shape {shape}: a run at the limit is cut"
        );
        drop(blob);
        let id = 100 + shape;
        dump_model(id, &m);
        hold(&format!("pristine cut shape{shape}"), id, &b, &m, false);
        for (reader, v, _) in every_reader(&b, &m) {
            assert_eq!(v, Verdict::Answered, "cut shape {shape}: {reader}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The fields of `file` that section 10 of docs/layout.md says no reader
/// reads, as it names them.
fn ignored(file: &str) -> Vec<String> {
    let doc = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/layout.md");
    let doc = std::fs::read_to_string(doc).unwrap();
    let rows: Vec<String> = doc[doc.find("## 10. Spare fields").unwrap()..]
        .lines()
        .take_while(|l| !l.starts_with("## 11"))
        .filter_map(|l| {
            let c: Vec<&str> = l.split('|').map(str::trim).collect();
            (c.len() == 6 && c[1] == file && c[4].starts_with("ignored")).then(|| c[2].to_string())
        })
        .collect();
    assert!(!rows.is_empty(), "the premise, section 10's rows of {file}");
    rows
}

/// The bytes of a segment that section 10 says a reader ignores as `field`.
fn field_bytes(b: &[u8], field: &str) -> Vec<usize> {
    let word = |at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap()) as usize;
    let half = |at: usize| u16::from_le_bytes(b[at..at + 2].try_into().unwrap()) as usize;
    let four = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
    let slots = |f: &[usize]| -> Vec<usize> {
        let at = |s: usize| {
            f.iter()
                .flat_map(move |f| (0..8).map(move |i| s + f * 8 + i))
        };
        [0, 512].into_iter().flat_map(at).collect()
    };
    let ext = |w: usize, from: usize| 1024 + w * 8 + from..1024 + w * 8 + 8;
    let (ko, co) = key_section(b);
    let (bo, blocks) = (word(6 * 8), word(word(6 * 8) + 8));
    let entry = |i: usize| bo + 16 + 32 * i;
    let row = |i: usize| bo + 16 + 32 * blocks + 64 * i;
    let entries = |of: std::ops::Range<usize>| -> Vec<usize> {
        let at = |i: usize| of.clone().map(move |x| entry(i) + x);
        (0..blocks).flat_map(at).collect()
    };
    let hdr = flatindex::Header::parse(&b[ko..]).unwrap();
    let recs: Vec<usize> = (0..hdr.nkeys)
        .map(|r| ko + hdr.recs_off + four(ko + hdr.dir_off + 4 * r))
        .collect();
    // What of `from..to` no span covers.
    let gaps = |from: usize, to: usize, mut spans: Vec<(usize, usize)>| -> Vec<usize> {
        spans.sort_unstable();
        spans.push((to, to));
        let (mut at, mut out) = (from, Vec::new());
        for (a, z) in spans {
            out.extend(at..a.max(at));
            at = at.max(z);
        }
        out
    };
    let blob_end = || {
        let last = ko + hdr.fence_offs_off + 4 * hdr.fence_n;
        hdr.fence_offs_off + 4 * (hdr.fence_n + 1) + four(last)
    };
    match field {
        "Superblock field 1 `history_from`" => slots(&[1]),
        "Superblock fields 10, 11" => slots(&[10, 11]),
        "Superblock field 15 `index_gen`" => slots(&[15]),
        "Page bytes 144..512, 656..1024, 1384..2048, 2080..2560, 2584..3072, 3104..4096" => {
            let of = field.trim_start_matches("Page bytes ").split(", ");
            of.flat_map(|r| {
                let (a, z) = r.split_once("..").unwrap();
                a.parse().unwrap()..z.parse().unwrap()
            })
            .collect()
        }
        "Extension words 14, 17, high 32 bits" => ext(14, 4).chain(ext(17, 4)).collect(),
        "Extension word 19" => ext(19, 0).collect(),
        "Note at 3072 when the note at 2048 is a merge note" => (3072..3104).collect(),
        "Merge note bytes 24..32" => (2072..2080).collect(),
        "Header `prev_*` (16..56)" => (ko + 16..ko + 56).collect(),
        "Header `bump` (112)" => (ko + 112..ko + 120).collect(),
        "Key pad, tail pad, run pad in records" => {
            let mut out = Vec::new();
            for &r in &recs {
                let (klen, n) = (half(r), half(r + 2));
                let e = r + (4 + klen).next_multiple_of(4);
                out.extend(r + 4 + klen..e);
                let (tail, len) = if n == 0x8000 {
                    (e + 4, half(e))
                } else {
                    let exts = (0..n).map(|i| e + 20 * i);
                    let inline = exts.filter(|&x| four(x) == u32::MAX as usize);
                    let len = inline.map(|x| four(x + 4) + four(x + 8)).max();
                    (e + 20 * n, len.unwrap_or(0))
                };
                out.extend(tail + len..tail + len.next_multiple_of(4));
            }
            out
        }
        "Gaps between key-section regions" => {
            let spans = vec![
                (0, 192),
                (hdr.recs_off, hdr.recs_off + hdr.recs_len),
                (hdr.fence_offs_off, blob_end()),
                (hdr.dir_off, hdr.dir_off + 4 * hdr.nkeys),
                (hdr.hash_off, hdr.hash_off + 8 * hdr.hash_cap),
            ];
            gaps(0, co, spans).into_iter().map(|x| ko + x).collect()
        }
        "Fence pad up to the next region" => {
            let end = [hdr.dir_off, hdr.hash_off, hdr.recs_off, co]
                .into_iter()
                .filter(|&x| x >= blob_end())
                .min();
            (ko + blob_end()..ko + end.unwrap()).collect()
        }
        "Zero pads between two blocks, before the key section and before the block table" => {
            let mut spans: Vec<(usize, usize)> = (0..blocks)
                .map(|i| (word(entry(i)), word(entry(i)) + four(entry(i) + 8)))
                .collect();
            spans.push((ko, ko + word(4 * 8)));
            spans.push((bo, row(blocks)));
            gaps(4096, b.len(), spans)
        }
        "Block entry `cap`" => entries(16..20),
        "Block entry pad (25..32)" => entries(25..32),
        "Block entry flags bit 0" | "Block entry flags bits 4-7" => entries(24..25),
        "Block entry `crc` of a chunked block" => (0..blocks)
            .filter(|&i| b[entry(i) + 24] & 2 != 0)
            .flat_map(|i| entry(i) + 20..entry(i) + 24)
            .collect(),
        f if f.starts_with("Chunk row words past the block's chunks") => (0..blocks)
            .flat_map(|i| {
                let used = match b[entry(i) + 24] & 12 {
                    4 => four(entry(i) + 8).div_ceil(4096),
                    8 => 1,
                    _ => 0,
                };
                row(i) + 4 * used..row(i) + 64
            })
            .collect(),
        f => panic!("section 10 has a row no test sets: {f}"),
    }
}

/// Every byte of a segment that section 10 of docs/layout.md calls ignored,
/// set to what no writer writes there under checksums made again: every
/// reader answers as it did.
#[test]
fn a_segments_ignored_fields_are_read_by_nobody() {
    let mut shapes = shapes();
    // One with a reserve's copies, which words 14 and 17 are of, and one of
    // compressed blocks long enough to be chunked.
    let path = common::scratch("hostile-spare").join("segment.supdb");
    for reserve in [true, false] {
        let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
        w.set_head_reserve(if reserve { 64 << 10 } else { 0 });
        w.set_compress(!reserve);
        let mut m = Model::new();
        for i in 0..400 {
            let k = format!("key-{i:04}").into_bytes();
            let v = b"value".repeat(if reserve { 1 } else { 60 });
            w.begin(&k).unwrap();
            w.value(&v);
            w.end().unwrap();
            m.insert(k, vec![v]);
        }
        w.finish(1).unwrap();
        shapes.push((std::fs::read(&path).unwrap(), m));
        std::fs::remove_file(&path).unwrap();
    }
    let mut set = BTreeMap::new();
    for field in ignored("segment") {
        let bits = match field.as_str() {
            "Block entry flags bit 0" => 1,
            "Block entry flags bits 4-7" => 0xf0,
            _ => 0xa5,
        };
        for (i, (good, m)) in shapes.iter().enumerate() {
            // The bytes past a reserve's copies are the copies'.
            if i == 7 && field.starts_with("Zero pads") {
                continue;
            }
            let mut b = good.clone();
            let at = field_bytes(good, &field);
            *set.entry(field.clone()).or_insert(0) += at.len();
            for x in at {
                b[x] ^= bits;
            }
            // The checksums that cover it: an entry's, the row, the
            // extension's copy of the header and the superblocks'.
            let bo = u64::from_le_bytes(b[48..56].try_into().unwrap()) as usize;
            let blocks = u64::from_le_bytes(b[bo + 8..bo + 16].try_into().unwrap()) as usize;
            for e in 0..blocks {
                let at = bo + 16 + 32 * e;
                let row = bo + 16 + 32 * blocks + 64 * e;
                if b[at + 24] & 8 != 0 {
                    let sum = common::crc32c_from(0, &b[at..at + 32]);
                    b[row..row + 4].copy_from_slice(&sum.to_le_bytes());
                }
            }
            forge_row(&mut b);
            let word = |b: &[u8], w: usize| {
                u64::from_le_bytes(b[1024 + w * 8..][..8].try_into().unwrap()) as usize
            };
            // A reserve's copies of the fence, under a sum in word 14, and of
            // the row.
            for (copy, from, len) in [(12, 2, 13), (15, 8, 9)] {
                let (to, from, len) = (word(&b, copy), word(&b, from), word(&b, len));
                if to != 0 {
                    b.copy_within(from..from + len, to);
                }
                if to != 0 && copy == 12 {
                    let sum = common::crc32c_from(0, &b[to..to + len]);
                    b[1024 + 14 * 8..1024 + 14 * 8 + 4].copy_from_slice(&sum.to_le_bytes());
                }
            }
            let (ko, _) = key_section(&b);
            let hdr = b[ko..ko + flatindex::HEADER_BYTES].to_vec();
            forge_ext_header(&mut b, |h| h.copy_from_slice(&hdr));
            forge_super(&mut b);
            for (reader, v, _) in every_reader(&b, m) {
                assert_eq!(v, Verdict::Answered, "{field}, shape {i}: {reader}");
            }
        }
    }
    for (field, n) in set {
        assert!(n > 0, "no shape has {field}");
    }
}
