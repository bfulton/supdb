//! A reader whose source lends its bytes off the alignment the parsers read
//! in place: the key index's records borrow their extents where they lie
//! (4-aligned) and the block table's entries are 8-aligned structures, and
//! a byte vector promises neither. Rust's allocator contract lets a `Vec<u8>`
//! land at any address, so this binary's global allocator puts every
//! allocation of alignment below 8 at 1 past a multiple of 8, and the
//! premise is asserted at each fixture. A binary of its own, since the
//! allocator and the count of copies (`blob::realigned`) are the process's.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::{Path, PathBuf};
use supdb::bytes::{Bytes, MmapBytes, VecBytes};
use supdb::{Blob, SegmentOptions, SegmentWriter, SparseBlob};

/// Every allocation asking less than 8 lands at 1 past a multiple of 8.
struct Misplacing;

// SAFETY: each block is the system's, `MISPLACE` bytes larger where moved,
// given back from where the system put it under the layout it was asked
// with.
unsafe impl GlobalAlloc for Misplacing {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        match moved(l) {
            // SAFETY: a layout of non-zero size, as `l`'s.
            Some(m) => {
                let p = unsafe { System.alloc(m) };
                if p.is_null() {
                    p
                } else {
                    // SAFETY: within the `MISPLACE` bytes added.
                    unsafe { p.add(1) }
                }
            }
            // SAFETY: as the caller's.
            None => unsafe { System.alloc(l) },
        }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        match moved(l) {
            // SAFETY: the block `alloc` moved by one, under its layout.
            Some(m) => unsafe { System.dealloc(p.sub(1), m) },
            // SAFETY: as the caller's.
            None => unsafe { System.dealloc(p, l) },
        }
    }
}

const MISPLACE: usize = 8;

/// The system's layout for a block this allocator moves, `None` for one it
/// leaves where the system puts it.
fn moved(l: Layout) -> Option<Layout> {
    if l.align() >= MISPLACE {
        return None;
    }
    Layout::from_size_align(l.size() + MISPLACE, MISPLACE).ok()
}

#[global_allocator]
static ALLOC: Misplacing = Misplacing;

/// Taken by each test whole: the count of copies is the process's, and a
/// test reads it across its own opens alone.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("supdb-next-realign-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("scratch dir");
    d.join("segment.supdb")
}

type Want = Vec<(Vec<u8>, Vec<Vec<u8>>)>;

/// A segment whose runs straddle the inline limit, so that the index holds
/// records with their extents borrowed in place beside inline ones.
fn build(path: &Path) -> Want {
    let mut w = SegmentWriter::create(path, &SegmentOptions::default()).expect("create");
    let mut want = Vec::new();
    for k in 0..400usize {
        let key = format!("term={k:08}").into_bytes();
        let n = [1, 2, 17, 200, 1500, 3, 40][k % 7];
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

/// Bytes off the parsers' alignment, as this allocator places them.
fn misplaced(raw: &[u8]) -> Vec<u8> {
    let v = raw.to_vec();
    assert_eq!(
        v.as_ptr() as usize % 8,
        1,
        "the fixture's premise: a byte vector lies 1 past a multiple of 8"
    );
    v
}

fn reads_every_key<B: Bytes>(blob: &Blob<B>, want: &Want) {
    assert_eq!(blob.keys(), want.len(), "key count");
    for (key, vals) in want {
        let mut got: Vec<Vec<u8>> = Vec::new();
        let mut push = |v: &[u8]| got.push(v.to_vec());
        let n = blob.read_all(key, common::vf(&mut push)).expect("read");
        assert_eq!(
            n,
            vals.len() as u64,
            "{}: present",
            String::from_utf8_lossy(key)
        );
        assert_eq!(&got, vals, "values of {}", String::from_utf8_lossy(key));
    }
}

/// A source that cannot lend: its sections are copied at open, into words.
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
fn a_source_that_cannot_lend_opens_and_answers_every_key_under_a_misplacing_allocator() {
    let _one = one_at_a_time();
    let path = scratch("copying");
    let want = build(&path);
    let raw = misplaced(&std::fs::read(&path).unwrap());
    let blob = Blob::open(Copying(raw)).expect("open over a copying source");
    assert!(!blob.zero_copy());
    reads_every_key(&blob, &want);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_source_lending_off_the_alignment_is_copied_once_and_answers_every_key() {
    let _one = one_at_a_time();
    let path = scratch("lent-off");
    let want = build(&path);
    let raw = misplaced(&std::fs::read(&path).unwrap());
    let before = supdb::blob::realigned();
    let blob = Blob::open(VecBytes(raw)).expect("open over bytes lent off 8");
    assert!(
        supdb::blob::realigned() >= before + 2,
        "the key index and the block table copied into words"
    );
    assert!(!blob.zero_copy(), "a reader that copied says so");
    reads_every_key(&blob, &want);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_sparse_reader_lent_off_the_alignment_opens_and_counts_every_key() {
    let _one = one_at_a_time();
    let path = scratch("sparse-off");
    let want = build(&path);
    let raw = misplaced(&std::fs::read(&path).unwrap());
    let sparse = SparseBlob::open(VecBytes(raw)).expect("sparse open over bytes lent off 8");
    assert_eq!(sparse.keys(), want.len());
    let mut got: Vec<(Vec<u8>, u64)> = Vec::new();
    let handed = sparse
        .dictionary_counts(b"", None, |k, n| {
            got.push((k.to_vec(), n));
            true
        })
        .expect("the dictionary, every record");
    assert_eq!(handed, want.len(), "every key handed over");
    let counts: Vec<(Vec<u8>, u64)> = want
        .iter()
        .map(|(k, v)| (k.clone(), v.len() as u64))
        .collect();
    assert_eq!(got, counts, "each key and its count");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_mapped_file_is_never_copied() {
    let _one = one_at_a_time();
    let path = scratch("mapped");
    let want = build(&path);
    let before = supdb::blob::realigned();
    // SAFETY: the file is this test's, and nothing writes it while mapped.
    let blob = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("open mapped");
    assert!(blob.zero_copy(), "a mapping lends its sections in place");
    reads_every_key(&blob, &want);
    assert_eq!(
        supdb::blob::realigned(),
        before,
        "a mapping's sections copied"
    );
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
