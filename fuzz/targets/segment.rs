//! One segment's bytes, every checksum made to match (`supdb_guided`), read
//! by every reader; what two readers both answer is the same answer.
#![no_main]
use libfuzzer_sys::fuzz_target;
use supdb::bytes::{Bytes, SliceBytes};
use supdb::{Blob, BlobOptions, SegmentOptions, SegmentWriter, SparseBlob};

struct Copying(Vec<u8>);
impl Bytes for Copying {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        SliceBytes(&self.0).read_at(off, dst)
    }
}

fn splitmix(s: &mut u64) -> u64 {
    *s = s.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *s;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

const RANKS: usize = 600;

type Pairs = Vec<(Vec<u8>, Vec<u8>)>;
type Counts = Vec<(Vec<u8>, u64)>;
/// The keys from one on, and up to another where one is named.
type Range = (Vec<u8>, Option<Vec<u8>>);

#[derive(PartialEq, Debug)]
struct Said {
    keys: usize,
    at: Vec<Option<Vec<u8>>>,
    gets: Vec<Option<Vec<Vec<u8>>>>,
    counts: Vec<Option<u64>>,
    /// What the scan handed over, before its refusal too.
    handed: Pairs,
    /// Or the words it was refused with.
    scan: Result<(), String>,
    scan_counts: Option<Counts>,
}

fn said<B: Bytes>(b: &Blob<B>, probes: &[Vec<u8>]) -> Said {
    let keys = b.keys();
    let n = keys.min(RANKS);
    let at: Vec<Option<Vec<u8>>> = (0..n).map(|r| b.key_at(r).map(|k| k.to_vec())).collect();
    let mut gets = Vec::new();
    let mut counts = Vec::new();
    let own: Vec<Vec<u8>> = at.iter().flatten().step_by(5).cloned().collect();
    for k in probes.iter().chain(&own) {
        let mut v: Vec<Vec<u8>> = Vec::new();
        let mut bytes = 0usize;
        let read = b
            .read_all(k, |x: &[u8]| {
                bytes += x.len();
                if v.len() < 64 && bytes < 1 << 20 {
                    v.push(x.to_vec())
                }
            })
            .ok();
        gets.push(read.map(|_| v));
        counts.push(b.count(k).ok());
        let _ = b.stored_bytes(k);
        let _ = b.count_fixed(k, 8);
        // One reader's calls against each other: a run that is read has a
        // plan, and is of as many values as are counted.
        if let Some(n) = read {
            assert_eq!(b.count(k).ok(), Some(n), "a run read whole and its count");
            if let Err(e) = b.ranges_for(k) {
                panic!("a run is read and its plan says: {e}");
            }
        }
        let r = b.seek(k);
        let _ = b
            .exts_at_full(r)
            .map(|(k, e, t)| k.len() + e.len() + t.len());
        let _ = b.scan_at(r, 3, |_: &[u8], _: &[u8]| ());
        b.prefetch_ranks(r, 4, 64);
        let _ = b.record_offset(r);
    }
    for r in (0..n).step_by(9) {
        let _ = b.values_at(r, |_: &[u8]| ());
    }
    let mut p: Pairs = Vec::new();
    // A key's bytes are stored once, whatever it has of values.
    let (mut total, mut last) = (0usize, None);
    let mut each: Counts = Vec::new();
    let scan = b
        .scan(b"", n, |k: &[u8], v: &[u8]| {
            if last.as_deref() != Some(k) {
                total += k.len();
                last = Some(k.to_vec());
            }
            total += v.len();
            let full = each.len() >= 4096;
            match each.last_mut().filter(|e| e.0 == k) {
                Some(e) => e.1 += 1,
                None if !full => each.push((k.to_vec(), 1)),
                None => {}
            }
            if p.len() < 4096 && total < 4 << 20 {
                p.push((k.to_vec(), v.to_vec()))
            }
        })
        .map(|_| ())
        .map_err(|e| e.to_string());
    let mut c = Vec::new();
    let scan_counts = b
        .scan_counts(b"", n, |k: &[u8], n: u64| {
            c.push((k.to_vec(), n));
            c.len() < 4096
        })
        .ok()
        .map(|_| c);
    // The file's bytes, and what its blocks decode to, once each.
    let size = b.source().len() as usize;
    let most = size + decoded_most(b.source());
    assert!(
        total <= most,
        "a scan hands out {total} bytes of {size}, which hold {most} at the most"
    );
    // One reader's walks against each other: what one reads whole the other
    // counts, the keys of no value aside.
    if scan.is_ok() && scan_counts.is_none() {
        panic!("a scan reads the keys that a count of them refuses");
    }
    if let Some(mut counted) = scan_counts.clone() {
        counted.retain(|c| c.1 > 0);
        // One key of two ranks side by side, which the order of the keys does
        // not rule out in a forged file, is one to the scan's callback.
        counted.dedup_by(|b, a| {
            let same = a.0 == b.0;
            a.1 += if same { b.1 } else { 0 };
            same
        });
        // A refused scan has handed over the first of them, and of the last
        // some values, or more than its count, which is held once they are
        // read.
        if let (Err(_), Some(last)) = (&scan, each.last()) {
            let n = each.len();
            counted.truncate(n);
            if let Some(c) = counted.get_mut(n - 1) {
                c.1 = last.1;
            }
        } else if scan.is_err() {
            counted.clear();
        }
        assert!(
            each == counted,
            "a scan and its counts: {each:02x?} {counted:02x?}"
        );
    }
    if probes.len() > 1 {
        let _ = b.intersect_fixed(&probes[0], &probes[1], 8);
    }
    let _ = b.prefetch_scan(b"", 50);
    let _ = (
        b.payload_bytes(),
        b.z_source_facts().is_some(),
        b.key_row_crc(),
    );
    Said {
        keys,
        at,
        gets,
        counts,
        handed: p,
        scan,
        scan_counts,
    }
}

/// What the blocks of a file decode to at the most, by the rows of its table
/// (docs/layout.md, 6.12): each row's length, held to 255 times those of its
/// stored bytes that no row before it, by place, names.
fn decoded_most(src: &impl Bytes) -> usize {
    let mut b = vec![0; src.len() as usize];
    src.read_at(0, &mut b).unwrap();
    let word = |at: usize, n: usize| {
        let mut w = [0u8; 8];
        w[..n].copy_from_slice(b.get(at..at.checked_add(n)?)?);
        usize::try_from(u64::from_le_bytes(w)).ok()
    };
    let of = |slot: usize| {
        let table = word(slot + 48, 8)?;
        let mut rows = Vec::new();
        for i in 0..word(table.checked_add(8)?, 8)?.min(b.len() / 32) {
            let at = table.checked_add(16 + i * 32)?;
            rows.push((word(at, 8)?, word(at + 8, 4)?, word(at + 12, 4)?));
        }
        rows.sort_unstable();
        let (mut past, mut most) = (0, 0usize);
        for (off, stored, un) in rows {
            let end = off.saturating_add(stored);
            let fresh = end.saturating_sub(past.max(off));
            most = most.saturating_add(un.min(fresh.saturating_mul(255)));
            past = past.max(end);
        }
        Some(most)
    };
    [0, 512].into_iter().filter_map(of).max().unwrap_or(0)
}

/// What every checksum is in a build with `supdb_guided`.
const SUM: usize = 0x5afe_c0de;

/// The number in the `n` bytes at `at` of the file.
fn word(b: &[u8], at: usize, n: usize) -> Option<usize> {
    let mut w = [0u8; 8];
    w[..n].copy_from_slice(b.get(at..at.checked_add(n)?)?);
    usize::try_from(u64::from_le_bytes(w)).ok()
}

/// Bytes of the key section and the extension's copy of them, each by where it
/// lies (docs/layout.md, 6.2): the header and, where there is a head reserve,
/// what the words for the place, the length and the copy's place name. `None`
/// without a copy.
type Copied = fn(&[u8]) -> Option<[std::ops::Range<usize>; 2]>;
fn named(b: &[u8], [place, len, copy]: [usize; 3]) -> Option<[std::ops::Range<usize>; 2]> {
    let of = |w: usize| word(b, 1024 + w * 8, 8);
    let n = of(len)?;
    let lies = |at: usize| Some(at..at.checked_add(n).filter(|&end| end <= b.len())?);
    Some([lies(of(place)?)?, lies(of(copy).filter(|&at| at != 0)?)?])
}
const HEADER: Copied = |b| {
    let at = word(b, 24, 8)?;
    let end = at.checked_add(192).filter(|&end| end <= b.len())?;
    Some([at..end, 1184..1376])
};
const FENCE: Copied = |b| named(b, [2, 3, 12]);
const DIRECTORY: Copied = |b| named(b, [4, 5, 16]);
const ROW: Copied = |b| named(b, [8, 9, 15]);

/// Whether the copy differs from the section's own bytes. `None` without one.
fn copy_differs(b: &[u8], copied: Copied) -> Option<bool> {
    let [own, copy] = copied(b)?;
    Some(b.get(own)? != b.get(copy)?)
}

/// The file with those copies in the place of the section's own bytes: what a
/// reader that reads the copies alone has read.
fn mended(b: &[u8], copies: &[Copied]) -> Vec<u8> {
    let mut m = b.to_vec();
    for [own, copy] in copies.iter().filter_map(|c| c(b)) {
        if let Some(copy) = b.get(copy) {
            m[own].copy_from_slice(copy);
        }
    }
    m
}

// What docs/layout.md has one reader refuse where another goes on (6.6, 6.8,
// 6.13), by the reader that refuses, in its words, and only of a file they are
// true of: every other file is refused by both readers or by none.

/// The open of the reader by ranges, where the whole one opens the file.
fn sparse_open_may(words: &str, b: &[u8]) -> bool {
    match words {
        "supdb: the key index names a fence outside its section" => true,
        "supdb: the fence copy in the head reserve does not match its checksum" => {
            copy_differs(b, FENCE).is_some() && word(b, 1136, 4) != Some(SUM)
        }
        _ => false,
    }
}

/// The open that holds the directory, where the one that does not goes on.
fn resident_open_may(words: &str, b: &[u8]) -> bool {
    words == "supdb: the directory copy in the head reserve does not match its checksum"
        && copy_differs(b, DIRECTORY).is_some()
        && word(b, 1160, 4) != Some(SUM)
}

/// The whole reader's open, where the reader by ranges walks every key.
fn whole_open_may(words: &str, b: &[u8]) -> bool {
    let piece = words.strip_prefix("supdb: key index checksum mismatch in piece ");
    match piece.map(str::parse::<usize>) {
        Some(n) => n.is_ok() && copy_differs(b, ROW) == Some(true),
        None => {
            words == "supdb: the superblock extension's copies are not the key index's own"
                && [FENCE, DIRECTORY, ROW]
                    .iter()
                    .any(|&c| copy_differs(b, c) == Some(true))
        }
    }
}

/// A walk of the reader by ranges, where the whole one walks every key, `at`.
fn walk_may(words: &str, b: &[u8], at: &[Option<Vec<u8>>]) -> bool {
    match words {
        "supdb: the dictionary is out of key order" => !ascends(at),
        "supdb: the fence names a key its rank does not hold" => fence_lies(b, at),
        _ => false,
    }
}

/// Two readers of the same bytes, `a` lent them and `b` copying, give one
/// answer, and one refuses what the other refuses, but in a scan: the lending
/// one holds a plain block whole to its checksums at the first key that names
/// it, since it keeps the block for the keys after, and the copying one the
/// chunks a run spans, so a damaged chunk that no run touches refuses the
/// lending scan alone, and what it handed over is the start of what the other
/// did. Refused for anything else, the two have handed over the same.
fn alike(a: &Said, b: &Said, who: &str) {
    assert_eq!(a.keys, b.keys, "{who}: keys");
    for (i, (x, y)) in a.at.iter().zip(&b.at).enumerate() {
        assert_eq!(x, y, "{who}: key_at({i})");
    }
    for (i, (x, y)) in a.gets.iter().zip(&b.gets).enumerate() {
        assert_eq!(x, y, "{who}: get {i}");
    }
    for (i, (x, y)) in a.counts.iter().zip(&b.counts).enumerate() {
        assert_eq!(x, y, "{who}: count {i}");
    }
    let (x, y) = (&a.handed, &b.handed);
    if a.scan
        .as_ref()
        .is_err_and(|e| e == "supdb: block checksum mismatch")
    {
        assert!(
            y.starts_with(x),
            "{who}: before a refusal: {x:02x?} {y:02x?}"
        );
    } else {
        assert_eq!(
            a.scan.is_ok(),
            b.scan.is_ok(),
            "{who}: scan: {:?} {:?}",
            a.scan,
            b.scan
        );
        assert_eq!(x, y, "{who}: scan");
    }
    assert_eq!(a.scan_counts, b.scan_counts, "{who}: scan_counts");
}

/// Ranges between the probes and the file's own keys `at`, and to and from
/// the dictionary's ends.
fn ranges_of(probes: &[Vec<u8>], at: &[Option<Vec<u8>>]) -> Vec<Range> {
    let own = at.iter().flatten().step_by((at.len() / 6).max(1));
    let mut ends: Vec<Vec<u8>> = probes.iter().chain(own).cloned().collect();
    ends.sort();
    ends.dedup();
    let mut r: Vec<Range> = Vec::new();
    for (i, k) in ends.iter().enumerate() {
        r.push((k.clone(), None));
        r.push((Vec::new(), Some(k.clone())));
        r.push((k.clone(), ends.get(i + 1).cloned()));
    }
    r
}

/// A range's walk by the reader by ranges against `walked`, the whole
/// reader's of every key, `at`. A file whose keys are out of order is not
/// refused for it (docs/layout.md, 6.6), and a range that does not meet the
/// disorder leaves out keys that lie elsewhere, and hands out no others.
fn ranged(got: &Counts, walked: &Counts, at: &[Option<Vec<u8>>], (lo, hi): &Range) {
    let mut of = (walked.iter()).filter(|(k, _)| k >= lo && hi.as_ref().is_none_or(|h| k < h));
    if ascends(at) {
        assert!(
            of.eq(got),
            "a range and the whole: {lo:02x?} {hi:02x?} {got:02x?} {walked:02x?}"
        );
    } else {
        for g in got {
            assert!(
                of.any(|w| w == g),
                "a range and the whole, out of order: {lo:02x?} {hi:02x?} {g:02x?}"
            );
        }
    }
}

/// Whether a fence of the file names another key than its rank holds in `at`
/// (docs/layout.md, 6.4, 6.8).
fn fence_lies(b: &[u8], at: &[Option<Vec<u8>>]) -> bool {
    let word = |at: usize, n: usize| word(b, at, n);
    let of = |slot: usize| {
        let sec = word(slot + 24, 8)?;
        let of = |field: usize| word(sec.checked_add(field)?, 8);
        let (offs, n, stride) = (sec.checked_add(of(120)?)?, of(128)?, of(136)?);
        let blob = offs.checked_add(n.checked_add(1)?.checked_mul(4)?)?;
        let blob = Some(blob).filter(|&at| at <= b.len())?;
        let key =
            |i: usize| b.get(blob + word(offs + i * 4, 4)?..blob + word(offs + i * 4 + 4, 4)?);
        Some((0..n).any(|i| match at.get(i.saturating_mul(stride)) {
            Some(k) => k.as_deref() != key(i),
            None => false,
        }))
    };
    [0, 512].into_iter().filter_map(of).any(|lies| lies)
}

/// Whether the keys of the file are in order, each once.
fn ascends(at: &[Option<Vec<u8>>]) -> bool {
    at.windows(2).all(|w| w[0] < w[1])
}

/// The whole reader's walk of every key: how many, the keys and their counts.
struct Whole {
    keys: usize,
    at: Vec<Option<Vec<u8>>>,
    walked: Option<Counts>,
}

/// By a reader that does not hold the section to its row nor to the copies.
fn unheld(data: &[u8]) -> Whole {
    let o = BlobOptions {
        verify_index: false,
        ..BlobOptions::default()
    };
    let Ok(u) = Blob::open_with(SliceBytes(data), o) else {
        return Whole {
            keys: 0,
            at: Vec::new(),
            walked: None,
        };
    };
    let n = u.keys().min(RANKS);
    let mut c = Vec::new();
    let read = u.scan_counts(b"", n, |k: &[u8], n: u64| {
        c.push((k.to_vec(), n));
        true
    });
    Whole {
        keys: u.keys(),
        at: (0..n).map(|r| u.key_at(r).map(|k| k.to_vec())).collect(),
        walked: read.ok().map(|_| c),
    }
}

/// The walks of a reader by ranges against the whole reader's, which opens the
/// file (`opens`) or has it mended.
fn walks_held(
    who: &str,
    (x, each): &(Walk, Vec<Walk>),
    ranges: &[Range],
    whole: &Whole,
    opens: bool,
    data: &[u8],
) {
    let Whole { keys, at, walked } = whole;
    if *keys >= RANKS {
        return;
    }
    match (x, walked) {
        (Ok(x), Some(w)) => assert_eq!(x, w, "{who} and whole"),
        (Err(e), Some(_)) if opens => assert!(
            walk_may(e, data, at),
            "the whole reader walks the keys and the {who} one says: {e}"
        ),
        (Ok(_), None) => panic!("the {who} reader walks the keys and the whole one does not"),
        (Err(_), _) => (),
    }
    for (got, range) in each.iter().zip(ranges) {
        match (got, walked) {
            (Ok(got), Some(w)) => ranged(got, w, at, range),
            (Err(e), Some(_)) if opens => assert!(
                walk_may(e, data, at),
                "the whole reader walks the keys and a range says: {e}"
            ),
            // The range alone is read, and not what the whole walk is refused
            // for.
            _ => (),
        }
    }
}

type Walk = Result<Counts, String>;

fn walk<B: Bytes>(s: &SparseBlob<B>, lo: &[u8], hi: Option<&[u8]>) -> Walk {
    let mut c = Vec::new();
    s.dictionary_counts(lo, hi, |k: &[u8], n: u64| {
        c.push((k.to_vec(), n));
        c.len() < RANKS
    })
    .map_err(|e| e.to_string())?;
    Ok(c)
}

/// The walk of every key, and one of each range.
fn sparse<B: Bytes>(s: &SparseBlob<B>, probes: &[Vec<u8>], ranges: &[Range]) -> (Walk, Vec<Walk>) {
    for k in probes.iter().take(6) {
        let _ = s.dictionary_plan(k, None);
        let _ = s.dictionary_plan(b"", Some(k));
        let _ = s.dictionary_plan_records(k, None);
        let mut n = 0;
        let _ = s.dictionary_walk(k, None, |_: &[u8], e: &[supdb::index::Ext], t: &[u8]| {
            let _ = s.ranges_for_exts(e);
            let _ = s.read_exts(e, t, |_: &[u8]| ());
            n += 1;
            n < 8
        });
    }
    let _ = (
        s.has_fence(),
        s.directory_resident(),
        s.opened_from_extension(),
        s.index_bytes(),
    );
    let each = ranges.iter().map(|(lo, hi)| walk(s, lo, hi.as_deref()));
    (walk(s, b"", None), each.collect())
}

fn seeds(dir: &std::path::Path) {
    std::fs::create_dir_all(dir).unwrap();
    for shape in 0..13u64 {
        let path = dir.join(format!("seg-{shape}"));
        let opts = SegmentOptions {
            block_size: if shape == 3 { 512 } else { 4096 },
            checksums: shape != 4,
            compact_records: shape != 5,
            ..SegmentOptions::default()
        };
        let mut w = SegmentWriter::create(&path, &opts).unwrap();
        w.set_inline_max(if [1, 6, 11, 12].contains(&shape) {
            0
        } else {
            64
        });
        w.set_compress([2, 6, 12].contains(&shape));
        if shape == 11 {
            w.set_head_reserve(4096);
        }
        if shape == 12 {
            w.set_chunk_bytes(512).unwrap();
        }
        let mut r = 0x5eed ^ shape;
        let n = [40, 40, 40, 40, 40, 40, 40, 1, 300, 0, 12, 40, 40][shape as usize];
        let mut keys: Vec<Vec<u8>> = (0..n)
            .map(|i| {
                let pad = (splitmix(&mut r) % 24) as usize;
                format!("k{i:05}{}", "x".repeat(pad)).into_bytes()
            })
            .collect();
        // The last of records a scan's own loop walks alone.
        let common = shape == 10;
        if n > 1 && !common {
            keys.extend([Vec::new(), vec![0xff; 33]]);
        }
        keys.sort();
        keys.dedup();
        for k in keys {
            w.begin(&k).unwrap();
            let n = match splitmix(&mut r) % 10 {
                _ if common => 1,
                0 => 0,
                1 => 12,
                _ => 1 + (splitmix(&mut r) % 3) as usize,
            };
            let fixed = splitmix(&mut r) % 4 == 0 || common;
            for _ in 0..n {
                let len = match (fixed, splitmix(&mut r) % 20) {
                    (true, _) => 8,
                    (false, 0) => 900,
                    (false, 1) => 0,
                    _ => 8 + (splitmix(&mut r) % 60) as usize,
                };
                let v: Vec<u8> = (0..len)
                    .map(|i| (i % 7) as u8 + splitmix(&mut r) as u8 % 3)
                    .collect();
                w.value(&v);
            }
            w.end_with(n == 0 && shape == 0).unwrap();
        }
        w.finish(1).unwrap();
    }
}

fuzz_target!(
    init: {
        if let Some(d) = std::env::var_os("MKSEEDS") {
            seeds(std::path::Path::new(&d));
            std::process::exit(0);
        }
    },
    |data: &[u8]| {
        let probes: Vec<Vec<u8>> = [&b""[..], b"k00000", b"k00001", b"k0001", b"k00039x", b"zz", &[0xff; 33], &[0xff; 40]]
            .iter()
            .map(|k| k.to_vec())
            .collect();
        let a = Blob::open(SliceBytes(data));
        let b = Blob::open(Copying(data.to_vec()));
        assert_eq!(a.is_ok(), b.is_ok(), "one reader opens it and the other does not: {:?} {:?}", a.as_ref().err(), b.as_ref().err());
        let mut whole = None;
        if let (Ok(a), Ok(b)) = (&a, &b) {
            let (x, y) = (said(a, &probes), said(b, &probes));
            alike(&x, &y, "lent and copying");
            whole = Some(Whole { keys: x.keys, at: x.at, walked: x.scan_counts });
        }
        let s = SparseBlob::open(SliceBytes(data));
        let t = SparseBlob::open(Copying(data.to_vec()));
        assert_eq!(s.is_ok(), t.is_ok(), "one sparse reader opens it and the other does not");
        if let (Ok(_), Err(e)) = (&a, &s) {
            assert!(sparse_open_may(&e.to_string(), data), "the whole reader opens it and the sparse one says: {e}");
        }
        // One that holds the directory whole from its open on.
        let held = BlobOptions { resident_directory: true, ..BlobOptions::default() };
        let r = SparseBlob::open_with(Copying(data.to_vec()), held);
        if let (Ok(_), Ok(_), Err(e)) = (&a, &s, &r) {
            assert!(resident_open_may(&e.to_string(), data), "the sparse reader opens it, and not with its directory: {e}");
        }
        // Of a file the whole reader does not open, a reader by ranges may
        // read what is sound: what it answers is the whole reader's answer
        // of the file as the copies it opened by have it.
        let of = |from_extension: bool, copies: &[Copied]| unheld(&mended(data, if from_extension { copies } else { &[] }));
        if let (Ok(s), Ok(t)) = (&s, &t) {
            let mended = whole.is_none().then(|| of(s.opened_from_extension(), &[HEADER, FENCE]));
            let whole = whole.as_ref().or(mended.as_ref()).unwrap();
            let ranges = ranges_of(&probes, &whole.at);
            let x = sparse(s, &probes, &ranges);
            assert_eq!(x, sparse(t, &probes, &ranges), "sparse lent and copying");
            // The sparse reader opens a file by a part of it, and says of
            // the rest at the reads.
            if let (Err(e), Ok(x)) = (&a, &x.0) {
                assert!(whole_open_may(&e.to_string(), data), "the sparse reader walks {} keys and the whole one says: {e}", x.len());
            }
            walks_held("sparse", &x, &ranges, whole, a.is_ok(), data);
            if let (Ok(_), Ok(r)) = (&a, &r) {
                assert_eq!(x, sparse(r, &probes, &ranges), "sparse and with its directory");
            }
        }
        if let (None, Ok(r)) = (&whole, &r) {
            assert!(r.directory_resident());
            let from_extension = r.opened_from_extension();
            let whole = of(from_extension, &[HEADER, FENCE, DIRECTORY]);
            let ranges = ranges_of(&probes, &whole.at);
            let x = sparse(r, &probes, &ranges);
            // Its walks read no directory but the copy, and need not read the
            // section's first piece, where the header is (docs/layout.md,
            // 6.2): damage to either refuses the file to the whole one.
            if let (Err(e), Ok(x)) = (&a, &x.0) {
                let other = from_extension && [HEADER, DIRECTORY].iter().any(|&c| copy_differs(data, c) == Some(true));
                assert!(other || whole_open_may(&e.to_string(), data), "the reader with its directory walks {} keys and the whole one says: {e}", x.len());
            }
            walks_held("resident", &x, &ranges, &whole, false, data);
        }
    }
);
