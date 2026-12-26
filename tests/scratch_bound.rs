//! What a reader leaves a thread holding. Its own test binary, since it
//! counts every allocation the process makes (`tests/common/counting.rs`).
#![cfg(target_os = "linux")]

mod common;
#[path = "common/counting.rs"]
mod counting;
use counting::{LIVE, PEAK};
use std::sync::atomic::Ordering;

/// A source that copies: what a host with no memory to lend is.
struct Copying(Vec<u8>);

impl supdb::bytes::Bytes for Copying {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        dst.copy_from_slice(&self.0[off as usize..off as usize + dst.len()]);
        Ok(())
    }
}

/// The counts are the process's: one test at a time.
static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One that counts what it is asked to copy, and lends where its third says.
struct Counted(Copying, std::sync::atomic::AtomicU64, bool);

impl supdb::bytes::Bytes for Counted {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        self.1.fetch_add(1, Ordering::Relaxed);
        self.0.read_at(off, dst)
    }
    fn slice_at(&self, off: u64, len: usize) -> Option<&[u8]> {
        self.2.then(|| &self.0 .0[off as usize..off as usize + len])
    }
}

/// A thread gives back what a long run made it hold: a run far past a block
/// is read once, decoded and over a source that copies, and the reader
/// dropped, and the thread holds what it held before.
#[test]
fn a_long_run_read_once_leaves_the_thread_holding_nothing_of_it() {
    use supdb::{Blob, SegmentOptions, SegmentWriter};
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    const RUN: usize = 16 << 20;
    let dir = common::scratch("scratch-bound");
    // Half of every 4 KiB is noise, so the stored run is long as well.
    let mut x = 1u32;
    let value: Vec<u8> = (0..RUN)
        .map(|i| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            if i % 4096 < 2048 {
                (x >> 24) as u8
            } else {
                3
            }
        })
        .collect();
    for compress in [true, false] {
        let path = dir.join(format!("{compress}.supdb"));
        let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).expect("create");
        w.set_compress(compress);
        w.begin(b"k").unwrap();
        w.value(&value);
        w.end().unwrap();
        w.finish(1).expect("finish");
        let before = LIVE.load(Ordering::Relaxed);
        PEAK.store(before, Ordering::Relaxed);
        {
            let blob = Blob::open(Copying(std::fs::read(&path).unwrap())).expect("open");
            assert_eq!(blob.decodes(), 0);
            let mut right = false;
            blob.read_all(b"k", common::vf(&mut |v| right = v == value))
                .expect("read");
            assert!(right);
            assert_eq!(blob.decodes(), u64::from(compress), "the run's kind");
        }
        let (peak, after) = (PEAK.load(Ordering::Relaxed), LIVE.load(Ordering::Relaxed));
        assert!(
            peak - before > RUN as isize,
            "the read held the run: {} bytes",
            peak - before
        );
        assert!(
            after - before < 1 << 20,
            "compress {compress}: {} bytes held after the reader is gone",
            after - before
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A thread keeps the long block a short run lies in for the reader's other
/// keys, and gives it back with the reader, or at a read through another
/// where the reader stands.
#[test]
fn a_short_run_of_a_long_block_leaves_nothing_past_its_reader() {
    use supdb::{Blob, SegmentOptions, SegmentWriter};
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = common::scratch("scratch-block");
    let key = |k: u32| format!("key-{k:05}").into_bytes();
    let mut x = 1u32;
    let values: Vec<Vec<u8>> = (0..4000)
        .map(|_| {
            (0..1000)
                .map(|i| {
                    x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    if i < 500 {
                        (x >> 24) as u8
                    } else {
                        3
                    }
                })
                .collect()
        })
        .collect();
    let write = |name: &str, compress: bool, keys: u32, block: usize| {
        let path = dir.join(name);
        let opts = SegmentOptions {
            block_size: block,
            // A plain block without a sum of each chunk is fetched whole.
            checksums: false,
            ..SegmentOptions::default()
        };
        let mut w = SegmentWriter::create(&path, &opts).expect("create");
        w.set_compress(compress);
        w.set_inline_max(0);
        for k in 0..keys {
            w.begin(&key(k)).unwrap();
            w.value(&values[k as usize]);
            w.end().unwrap();
        }
        w.finish(1).expect("finish");
        std::fs::read(&path).unwrap()
    };
    // A copying source's block is held as fetched, and of a compressed one the
    // chunk decoded as well.
    for (compress, lends) in [(true, false), (true, true), (false, false)] {
        let counted = |b: &[u8]| Counted(Copying(b.to_vec()), Default::default(), lends);
        let long = write("long", compress, 4000, 8 << 20);
        let short = write("short", compress, 1, 4096);
        for other_reads in [false, true] {
            let before = LIVE.load(Ordering::Relaxed);
            let other = Blob::open(counted(&short)).expect("open");
            let blob = Blob::open(counted(&long)).expect("open");
            let read = |b: &Blob<Counted>, k: u32| {
                let mut right = false;
                b.read_all(
                    &key(k),
                    common::vf(&mut |v| right = v == values[k as usize]),
                )
                .expect("read");
                assert!(right);
            };
            let opened = LIVE.load(Ordering::Relaxed);
            read(&blob, 7);
            let held = LIVE.load(Ordering::Relaxed) - opened;
            // Lent, only what is decoded is held: a chunk, whatever the block's.
            assert_eq!(held > 1 << 20, !lends, "a long block held: {held}");
            let asked = blob.source().1.load(Ordering::Relaxed);
            read(&blob, 8);
            assert_eq!(
                blob.source().1.load(Ordering::Relaxed),
                asked,
                "compress {compress}, lends {lends}: the block serves its other keys"
            );
            if other_reads {
                read(&other, 0);
                let now = LIVE.load(Ordering::Relaxed) - opened;
                assert!(
                    now < 1 << 20,
                    "compress {compress}, lends {lends}: {now} bytes held past another's read"
                );
            }
            drop(blob);
            drop(other);
            let after = LIVE.load(Ordering::Relaxed) - before;
            assert!(
                after < 1 << 20,
                "compress {compress}, lends {lends}: {after} bytes held after the readers"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
