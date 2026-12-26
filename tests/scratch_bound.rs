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

/// A thread gives back what a long run made it hold: a run far past a block
/// is read once, decoded and over a source that copies, and the reader
/// dropped, and the thread holds what it held before.
#[test]
fn a_long_run_read_once_leaves_the_thread_holding_nothing_of_it() {
    use supdb::{Blob, SegmentOptions, SegmentWriter};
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
