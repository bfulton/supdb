//! What an engine did in each second of a long pass (`long`, `moves`): the
//! operations that ended in it, the slowest and the ninety-ninth hundredth
//! of its calls, the bytes the store's device had written by its end, and
//! the engine's own counts beside them (`Engine::marks`,
//! `Engine::standing`).
//!
//! `Timed` is an engine that stands before another: the suite's own loops
//! drive it as they drive any engine, so a long pass draws the keys and
//! commits the batches the suite's does. It reads the clock on both sides
//! of every commit and of one read in so many (`READS`), for every arm
//! alike, so that the clock is little of a read that is served from memory
//! (DESIGN.md, *Long passes*, has its price). The slowest read of a second is
//! the slowest of those timed.
//!
//! An operation belongs to the second it ends in. A second in which nothing
//! ended is there with none, so a stall is a gap in the line and not a line
//! with fewer seconds. The counts are read as the first call past a second's
//! end returns, and once for each second a stall covered.

use crate::engines::{Engine, Features, ReaderOpener, Res, ZState};
use crate::env::DeviceWrites;
use crate::hist::Hist;
use crate::run::free_bytes;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The reads for each one timed.
pub const READS: u32 = 16;

/// A pass by the second. The first five lists have an element a second; the
/// device's bytes and the engine's counts are as read, at the pass's start
/// and then at each second's end, so they have one more.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Line {
    /// Gets, scans and records committed.
    pub ops: Vec<u64>,
    /// The slowest call, and the ninety-ninth hundredths of the reads
    /// (gets and scans) and of the commits: microseconds, zero in a second
    /// with none.
    pub slowest_us: Vec<f64>,
    pub read_p99_us: Vec<f64>,
    pub commit_p99_us: Vec<f64>,
    /// The device's count of the bytes written to it, empty where the store
    /// is on no device the kernel counts.
    pub device_bytes: Vec<u64>,
    pub marks: BTreeMap<String, Vec<u64>>,
    pub standing: BTreeMap<String, Vec<u64>>,
    /// Every operation of the pass, those of the last part of a second too,
    /// and the records committed among them.
    pub total_ops: u64,
    pub total_written: u64,
    /// The pass's seconds, and those of them the reading of the counts took.
    pub secs: f64,
    pub sampling_secs: f64,
}

/// An engine timed call by call (`Line`), from `begin`.
pub struct Timed<'a> {
    e: &'a mut dyn Engine,
    device: Option<DeviceWrites>,
    dir: PathBuf,
    /// The free bytes under which the pass stops: an engine that appends
    /// its updates fills a disk in a long enough pass.
    floor: u64,
    /// The seconds the pass is to last, at a tenth of which the disk is
    /// asked to have room for the rest, and the free bytes it began with.
    secs: f64,
    free: Option<u64>,
    /// The reads for each one timed, and those since the last.
    every: u32,
    untimed: u32,
    start: Instant,
    line: Line,
    /// The second being filled.
    ops: u64,
    slowest: u64,
    reads: Hist,
    commits: Hist,
    /// Why the pass was stopped, where it was.
    pub stopped: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Call {
    Read,
    Commit,
}

impl<'a> Timed<'a> {
    /// The line starts now, over the store at `dir`, for `secs` seconds,
    /// with one read in `every` timed.
    pub fn begin(
        e: &'a mut dyn Engine,
        dir: &Path,
        floor: u64,
        secs: f64,
        every: u32,
    ) -> Timed<'a> {
        let mut t = Timed {
            device: DeviceWrites::of(dir),
            e,
            dir: dir.to_path_buf(),
            floor,
            secs,
            free: free_bytes(dir),
            every: every.max(1),
            untimed: 0,
            start: Instant::now(),
            line: Line::default(),
            ops: 0,
            slowest: 0,
            reads: Hist::new(),
            commits: Hist::new(),
            stopped: None,
        };
        t.sample();
        t.start = Instant::now();
        t
    }

    /// The seconds since the line's start.
    pub fn elapsed(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    /// The line, its last whole second closed.
    pub fn finish(mut self) -> Line {
        let secs = self.elapsed();
        self.close(secs as usize);
        self.line.secs = secs;
        self.line
    }

    /// The counts as they stand, one more element of each.
    fn sample(&mut self) {
        let t = Instant::now();
        if let Some(b) = self.device.as_ref().and_then(DeviceWrites::written_bytes) {
            self.line.device_bytes.push(b);
        }
        for (name, n) in self.e.marks() {
            self.line.marks.entry(name.into()).or_default().push(n);
        }
        for (name, n) in self.e.standing() {
            self.line.standing.entry(name.into()).or_default().push(n);
        }
        self.line.sampling_secs += t.elapsed().as_secs_f64();
    }

    /// Closes every second before second `upto`: the first with what ended
    /// in it, and those a stall covered with nothing.
    fn close(&mut self, upto: usize) {
        while self.line.ops.len() < upto {
            let p99 = |h: &Hist| h.percentile(99.0) as f64 / 1e3;
            let l = &mut self.line;
            l.ops.push(std::mem::take(&mut self.ops));
            l.slowest_us
                .push(std::mem::take(&mut self.slowest) as f64 / 1e3);
            l.read_p99_us.push(p99(&self.reads));
            l.commit_p99_us.push(p99(&self.commits));
            self.reads = Hist::new();
            self.commits = Hist::new();
            self.sample();
            let at = self.line.ops.len();
            let Some(free) = free_bytes(&self.dir) else {
                continue;
            };
            if free < self.floor {
                self.stopped = Some(format!(
                    "stopped at second {at}: {free} bytes of the disk left, under {}",
                    self.floor
                ));
            } else if at == (self.secs / 10.0) as usize {
                let began = self.free.unwrap_or(free);
                self.stopped = short(began, free, at as f64, self.secs, self.floor);
            }
        }
    }

    fn timed<T>(
        &mut self,
        call: Call,
        ops: u64,
        f: impl FnOnce(&mut dyn Engine) -> Res<T>,
    ) -> Res<T> {
        if let Some(why) = &self.stopped {
            return Err(why.clone());
        }
        if call == Call::Read {
            self.untimed += 1;
            if self.untimed < self.every {
                self.ops += ops;
                self.line.total_ops += ops;
                return f(self.e);
            }
            self.untimed = 0;
        }
        let t0 = Instant::now();
        let got = f(self.e)?;
        let t1 = Instant::now();
        let ns = (t1 - t0).as_nanos() as u64;
        let at = (t1 - self.start).as_secs() as usize;
        if at > self.line.ops.len() {
            self.close(at);
        }
        self.ops += ops;
        self.line.total_ops += ops;
        self.slowest = self.slowest.max(ns);
        match call {
            Call::Read => self.reads.record(ns),
            Call::Commit => {
                self.line.total_written += ops;
                self.commits.record(ns);
            }
        }
        Ok(got)
    }
}

/// Why a pass of `secs` cannot end over a disk that had `began` bytes free
/// and has `free` after `at` seconds, where at that rate it would be left
/// under `floor`.
fn short(began: u64, free: u64, at: f64, secs: f64, floor: u64) -> Option<String> {
    let took = began.saturating_sub(free) as f64;
    let rest = (took / at * (secs - at)) as u64;
    (free < rest.saturating_add(floor)).then(|| {
        format!(
            "stopped at second {at:.0}: the store grew {took:.0} bytes in it, so the rest of a \
             pass of {secs:.0} s needs {rest} and leaves {floor}, and {free} bytes of the disk \
             are left"
        )
    })
}

impl Engine for Timed<'_> {
    fn name(&self) -> &'static str {
        self.e.name()
    }
    fn features(&self) -> Features {
        self.e.features()
    }
    fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        self.timed(Call::Commit, items.len() as u64, |e| e.write_batch(items))
    }
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        self.timed(Call::Commit, items.len() as u64, |e| e.update_batch(items))
    }
    fn delete_batch(&mut self, keys: &[&[u8]]) -> Res<()> {
        self.timed(Call::Commit, keys.len() as u64, |e| e.delete_batch(keys))
    }
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        self.timed(Call::Read, 1, |e| e.get(key))
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        self.timed(Call::Read, 1, |e| e.range(from, n))
    }
    // The rest is the engine's, outside the line.
    fn holds(&mut self, key: &[u8], value: &[u8]) -> Res<bool> {
        self.e.holds(key, value)
    }
    fn sync(&mut self) -> Res<()> {
        self.e.sync()
    }
    fn settle(&mut self) -> Res<()> {
        self.e.settle()
    }
    fn size_bytes(&self) -> u64 {
        self.e.size_bytes()
    }
    fn thread_reader(&self) -> Res<ReaderOpener> {
        self.e.thread_reader()
    }
    fn appends(&self) -> bool {
        self.e.appends()
    }
    fn marks(&self) -> Vec<(&'static str, u64)> {
        self.e.marks()
    }
    fn standing(&self) -> Vec<(&'static str, u64)> {
        self.e.standing()
    }
    fn zpages_state(&self) -> Option<ZState> {
        self.e.zpages_state()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// An engine whose get takes as long as its key says, in hundredths of a
    /// second, and whose one count is the calls made.
    struct Slow(u64);

    impl Engine for Slow {
        fn name(&self) -> &'static str {
            "slow"
        }
        fn features(&self) -> Features {
            unreachable!("nothing here asks")
        }
        fn write_batch(&mut self, _: &[(&[u8], &[u8])]) -> Res<()> {
            self.0 += 1;
            Ok(())
        }
        fn get(&mut self, key: &[u8]) -> Res<usize> {
            self.0 += 1;
            std::thread::sleep(Duration::from_millis(10 * u64::from(key[0])));
            Ok(1)
        }
        fn range(&mut self, _: &[u8], _: usize) -> Res<usize> {
            self.get(&[0])
        }
        fn sync(&mut self) -> Res<()> {
            Ok(())
        }
        fn size_bytes(&self) -> u64 {
            0
        }
        fn thread_reader(&self) -> Res<ReaderOpener> {
            Err("no threads".into())
        }
        fn marks(&self) -> Vec<(&'static str, u64)> {
            vec![("calls", self.0)]
        }
    }

    /// A stall is seconds with nothing in them and one slow call in the
    /// second it ends in; every operation is in the second it ended in; and
    /// the counts are as read at each second's end, the start's first.
    #[test]
    fn a_stall_is_seconds_with_nothing_in_them() {
        let mut slow = Slow(0);
        let mut t = Timed::begin(&mut slow, &std::env::temp_dir(), 0, 1e3, 1);
        // Three calls in the first second, one of a commit of two records,
        // then one that begins in it and ends in the fourth.
        t.get(&[1]).unwrap();
        t.range(&[], 5).unwrap();
        t.write_batch(&[(b"a", b"1"), (b"b", b"2")]).unwrap();
        t.get(&[250]).unwrap();
        t.get(&[60]).unwrap();
        let line = t.finish();
        assert_eq!(line.ops, [4, 0, 1]);
        assert_eq!((line.total_ops, line.total_written), (6, 2));
        assert!((2.4e6..3.0e6).contains(&line.slowest_us[2]), "{line:?}");
        assert!((1e4..1e6).contains(&line.slowest_us[0]), "{line:?}");
        assert_eq!(line.slowest_us[1], 0.0);
        assert!(line.read_p99_us[2] > 2.4e6 && line.read_p99_us[1] == 0.0);
        assert!(line.commit_p99_us[0] > 0.0 && line.commit_p99_us[2] == 0.0);
        // The start, and three ends; the two a stall covered read when it
        // ended.
        assert_eq!(line.marks["calls"], [0, 4, 4, 5]);
        assert!(line.device_bytes.is_empty() || line.device_bytes.len() == 4);
        assert!(line.secs >= 3.0 && line.sampling_secs < 1.0);
    }

    /// Every operation is counted and one read in so many timed, every
    /// commit among them.
    #[test]
    fn one_read_in_so_many_is_timed_and_all_are_counted() {
        let mut slow = Slow(0);
        let mut t = Timed::begin(&mut slow, &std::env::temp_dir(), 0, 1e3, 4);
        for n in 1..=8 {
            t.get(&[if n % 4 == 0 { 2 } else { 9 }]).unwrap();
        }
        t.write_batch(&[(b"a", b"1")]).unwrap();
        assert_eq!((t.reads.len(), t.commits.len()), (2, 1));
        t.get(&[60]).unwrap();
        t.get(&[0]).unwrap();
        let line = t.finish();
        assert_eq!((line.total_ops, line.total_written), (11, 1));
        // The nines were not timed, and the twos were.
        assert!((2e4..8e4).contains(&line.slowest_us[0]), "{line:?}");
    }

    /// A pass whose store is growing past the disk is refused a tenth of
    /// the way in, with what it would need.
    #[test]
    fn a_pass_is_refused_once_its_growth_says_it_will_not_fit() {
        // Ten bytes a second, ninety seconds to go: nine hundred, and fifty
        // to leave.
        assert_eq!(short(1_050, 950, 10.0, 100.0, 50), None);
        let why = short(1_049, 949, 10.0, 100.0, 50).unwrap();
        assert!(why.contains("needs 900 and leaves 50"), "{why}");
        assert_eq!(short(100, 200, 10.0, 100.0, 50), None, "it shrank");
    }

    /// A pass that would fill the disk is stopped, and says so.
    #[test]
    fn a_pass_stops_before_the_disk_is_full() {
        assert!(free_bytes(&std::env::temp_dir()).unwrap() > 0);
        let mut slow = Slow(0);
        let mut t = Timed::begin(&mut slow, &std::env::temp_dir(), u64::MAX, 1e3, 1);
        t.get(&[110]).unwrap();
        let why = t.get(&[0]).unwrap_err();
        assert!(why.contains("of the disk left"), "{why}");
        assert_eq!(t.stopped.as_ref(), Some(&why));
        assert_eq!(t.finish().total_ops, 1, "nothing after it is asked");
    }
}
