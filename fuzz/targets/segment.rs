//! One segment's bytes, every checksum made to match (`supdb_guided`), read
//! by every reader; what two readers both answer is the same answer.
#![no_main]
use libfuzzer_sys::fuzz_target;
use supdb::bytes::{Bytes, SliceBytes};
use supdb::{Blob, SegmentOptions, SegmentWriter, SparseBlob};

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

#[derive(PartialEq, Debug)]
struct Said {
    keys: usize,
    at: Vec<Option<Vec<u8>>>,
    gets: Vec<Option<Vec<Vec<u8>>>>,
    counts: Vec<Option<u64>>,
    /// Or the words it was refused with.
    scan: Result<Pairs, String>,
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
        .map(|_| p)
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
    if scan.is_ok() {
        let Some(mut counted) = scan_counts.clone() else {
            panic!("a scan reads the keys that a count of them refuses");
        };
        counted.retain(|c| c.1 > 0);
        // One key of two ranks side by side, which the order of the keys does
        // not rule out in a forged file, is one to the scan's callback.
        counted.dedup_by(|b, a| {
            let same = a.0 == b.0;
            a.1 += if same { b.1 } else { 0 };
            same
        });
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

/// What docs/layout.md has a reader by ranges refuse where one that holds the
/// section whole goes on (6.6, 6.8), and a copy of a head reserve that only
/// the reader that reads it can hold to its part: every other file is refused
/// by both readers or by none.
fn may_differ(words: &str) -> bool {
    [
        "the dictionary is out of key order",
        "the key index names a fence outside its section",
        "the fence names a key its rank does not hold",
        "the superblock extension's copies are not the key index's own",
    ]
    .iter()
    .any(|w| words.contains(w))
}

/// Two readers of the same bytes, `a` lent them and `b` copying, give one
/// answer, and one refuses what the other refuses, but in a scan: the lending
/// one holds a plain block whole to its checksums at the first key that names
/// it, since it keeps the block for the keys after, and the copying one the
/// chunks a run spans, so a damaged chunk that no run touches refuses the
/// lending scan alone.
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
    match (&a.scan, &b.scan) {
        (Err(_), Err(_)) => (),
        (Err(e), Ok(_)) if e == "supdb: block checksum mismatch" => (),
        (x, y) => assert_eq!(x, y, "{who}: scan"),
    }
    assert_eq!(a.scan_counts, b.scan_counts, "{who}: scan_counts");
}

fn sparse<B: Bytes>(s: &SparseBlob<B>, probes: &[Vec<u8>]) -> Result<Vec<(Vec<u8>, u64)>, String> {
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
    let mut c = Vec::new();
    let mut whole = true;
    s.dictionary_counts(b"", None, |k: &[u8], n: u64| {
        c.push((k.to_vec(), n));
        whole = c.len() < RANKS;
        whole
    })
    .map_err(|e| e.to_string())?;
    Ok(c)
}

fn seeds(dir: &std::path::Path) {
    std::fs::create_dir_all(dir).unwrap();
    for shape in 0..11u64 {
        let path = dir.join(format!("seg-{shape}"));
        let opts = SegmentOptions {
            block_size: if shape == 3 { 512 } else { 4096 },
            checksums: shape != 4,
            compact_records: shape != 5,
            ..SegmentOptions::default()
        };
        let mut w = SegmentWriter::create(&path, &opts).unwrap();
        w.set_inline_max(if shape == 1 || shape == 6 { 0 } else { 64 });
        w.set_compress(shape == 2 || shape == 6);
        let mut r = 0x5eed ^ shape;
        let n = [40, 40, 40, 40, 40, 40, 40, 1, 300, 0, 12][shape as usize];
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
        let (mut walked, mut keys) = (None, RANKS);
        if let (Ok(a), Ok(b)) = (&a, &b) {
            let (x, y) = (said(a, &probes), said(b, &probes));
            alike(&x, &y, "lent and copying");
            (keys, walked) = (x.keys, x.scan_counts);
        }
        let s = SparseBlob::open(SliceBytes(data));
        let t = SparseBlob::open(Copying(data.to_vec()));
        assert_eq!(s.is_ok(), t.is_ok(), "one sparse reader opens it and the other does not");
        if let (Ok(_), Err(e)) = (&a, &s) {
            let e = e.to_string();
            assert!(may_differ(&e), "the whole reader opens it and the sparse one says: {e}");
        }
        if let (Ok(s), Ok(t)) = (&s, &t) {
            let (x, y) = (sparse(s, &probes), sparse(t, &probes));
            assert_eq!(x, y, "sparse lent and copying");
            // The sparse reader opens a file by a part of it, and says of
            // the rest at the reads.
            if let (Err(e), Ok(x)) = (&a, &x) {
                let e = e.to_string();
                assert!(may_differ(&e), "the sparse reader walks {} keys and the whole one says: {e}", x.len());
            }
            if keys < RANKS {
                match (&x, &walked) {
                    (Ok(x), Some(w)) => assert_eq!(x, w, "sparse and whole"),
                    (Err(e), Some(_)) => assert!(may_differ(e), "the whole reader walks the keys and the sparse one says: {e}"),
                    (Ok(_), None) => panic!("the sparse reader walks the keys and the whole one does not"),
                    (Err(_), None) => (),
                }
            }
        }
    }
);
