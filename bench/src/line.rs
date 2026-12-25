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
//! An operation belongs to the second it ends in, but for a read that is not
//! timed: that looks at no clock, and is counted in the second of the last call
//! that was. A second in which nothing ended is there with none, so a stall is a
//! gap in the line and not a line with fewer seconds. The counts are read as the
//! first call past a second's end returns, and once for each second a stall
//! covered.

use crate::bound::{page_size, Bound};
use crate::engines::{Engine, Features, ReaderOpener, Res, ZState};
use crate::env::DeviceWrites;
use crate::hist::Hist;
use crate::run::{free_bytes, PhaseTrace};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The reads for each one timed.
pub const READS: u32 = 16;

/// What an engine was asked, by kind, as it was handed each call: gets,
/// scans, records put and records deleted, and the commits they came in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    pub gets: u64,
    pub scans: u64,
    pub puts: u64,
    pub deletes: u64,
    pub commits: u64,
}

impl Asked {
    pub fn ops(&self) -> u64 {
        self.gets + self.scans + self.written()
    }

    pub fn written(&self) -> u64 {
        self.puts + self.deletes
    }

    fn since(&self, from: &Asked) -> Asked {
        Asked {
            gets: self.gets - from.gets,
            scans: self.scans - from.scans,
            puts: self.puts - from.puts,
            deletes: self.deletes - from.deletes,
            commits: self.commits - from.commits,
        }
    }
}

/// What a pass's group had done and held as a phase began or the pass ended
/// (`Bound::stat`): the kernel's count of the file pages it read back in after
/// taking them, of the major faults, and the bytes the pass's process read
/// from the device; and what was charged to the group, and the least room the
/// groups above it left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Taken {
    pub refaults: u64,
    pub majfaults: u64,
    pub read_bytes: Option<u64>,
    pub charge: u64,
    pub room_above: Option<u64>,
}

impl Taken {
    fn now(group: &Bound) -> Option<Taken> {
        let s = group.stat().ok()?;
        Some(Taken {
            refaults: s.workingset_refault_file,
            majfaults: s.pgmajfault,
            read_bytes: crate::run::process_read_bytes(),
            charge: group.usage().ok()?,
            room_above: group.room_above(),
        })
    }
}

/// Where a phase of a pass began (`Timed::phase`), which is seldom at a
/// second's start.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Phase {
    pub name: String,
    pub at: f64,
    /// What the engine had been asked by then.
    pub before: Asked,
    /// The most records the phase's writes were ahead of an even pace over
    /// its length, as each commit was handed over: none where the phase was
    /// held to no pace (`Timed::paced`).
    #[serde(default)]
    pub ahead: Option<u64>,
    /// The engine's own counts (`Engine::marks`) by then.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub counts: BTreeMap<String, u64>,
    /// The bytes of the store's files by then (`Engine::size_bytes`).
    #[serde(default)]
    pub files: u64,
    /// The group's memory by then, under a limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Taken>,
}

/// A stretch of a pass: a phase, or the whole of a pass of none.
#[derive(Clone, Debug, PartialEq)]
pub struct Span<'a> {
    pub name: &'a str,
    pub from: f64,
    pub to: f64,
    pub asked: Asked,
    pub ahead: Option<u64>,
}

impl Span<'_> {
    pub fn secs(&self) -> f64 {
        self.to - self.from
    }

    /// Operations a second, of its own operations over its own time.
    pub fn rate(&self) -> f64 {
        self.asked.ops() as f64 / self.secs().max(1e-9)
    }
}

/// A pass by the second. The first four lists have an element a second; the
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
    /// Everything the engine was asked, in the last part of a second too.
    pub asked: Asked,
    /// The second the last commit that inserted returned in, where the pass
    /// went on to write keys that were there: a mix past the count of its
    /// inserts (`run::one_mix`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inserts_ended: Option<f64>,
    /// The phases, in order, where the pass has some.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<Phase>,
    /// The engine's own counts as the last phase ended.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub counts: BTreeMap<String, u64>,
    /// The group's memory at the pass's start and at its end, under a limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_start: Option<Taken>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Taken>,
    /// The pass's seconds, and those of them the reading of the counts took.
    pub secs: f64,
    pub sampling_secs: f64,
}

impl Line {
    /// The pass's phases, each to the next one's start, or the pass.
    pub fn spans(&self) -> Vec<Span<'_>> {
        if self.phases.is_empty() {
            return vec![Span {
                name: "",
                from: 0.0,
                to: self.secs,
                asked: self.asked,
                ahead: None,
            }];
        }
        let next = self.phases.iter().skip(1).map(|p| (p.at, p.before));
        let ends = next.chain([(self.secs, self.asked)]);
        let of = |(p, (to, asked)): (_, (f64, Asked))| {
            let p: &Phase = p;
            Span {
                name: &p.name,
                from: p.at,
                to,
                asked: asked.since(&p.before),
                ahead: p.ahead,
            }
        };
        self.phases.iter().zip(ends).map(of).collect()
    }

    /// The bytes of file pages each phase read back in after the kernel had
    /// taken them, or none where a phase's group was not read.
    pub fn refaulted_bytes(&self) -> Option<Vec<u64>> {
        let ends = self.phases.iter().skip(1).map(|p| p.memory);
        let ends = ends.chain([self.memory]);
        let back = |(p, end): (&Phase, Option<Taken>)| {
            Some((end?.refaults.saturating_sub(p.memory?.refaults)) * page_size())
        };
        self.phases.iter().zip(ends).map(back).collect()
    }

    /// How far the engine's own count `name` moved over each phase, or none
    /// where it keeps no such count.
    pub fn moved(&self, name: &str) -> Option<Vec<u64>> {
        let ends = self.phases.iter().skip(1).map(|p| &p.counts);
        let moved = |(p, end): (&Phase, &BTreeMap<String, u64>)| {
            Some(end.get(name)?.saturating_sub(*p.counts.get(name)?))
        };
        let ends = ends.chain([&self.counts]);
        self.phases.iter().zip(ends).map(moved).collect()
    }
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
    /// The first call, which the line's time is from: a loop draws its keys'
    /// space before it, and that is no stall of the engine's.
    start: Option<Instant>,
    line: Line,
    /// The second being filled.
    ops: u64,
    slowest: u64,
    reads: Hist,
    commits: Hist,
    /// When the last commit that inserted returned.
    inserted: Option<f64>,
    /// The records the phase is to write, over how many seconds.
    pace: Option<(u64, f64)>,
    /// The pass's group, and where each phase's end is left for the process
    /// that started it.
    group: Option<Bound>,
    trace: Option<PhaseTrace>,
    /// Why the pass was stopped, where it was.
    pub stopped: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Call {
    Get,
    Scan,
    Insert,
    Put,
    Delete,
}

impl<'a> Timed<'a> {
    /// A line over the store at `dir`, for `secs` seconds from the first
    /// call, with one read in `every` timed.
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
            start: None,
            line: Line::default(),
            ops: 0,
            slowest: 0,
            reads: Hist::new(),
            commits: Hist::new(),
            inserted: None,
            pace: None,
            group: None,
            trace: None,
            stopped: None,
        };
        t.sample();
        t
    }

    /// Reads `group`'s memory at the start, at each phase and at the end, and
    /// leaves each phase's name in `trace` as it ends.
    pub fn watching(mut self, group: Option<&Bound>, trace: PhaseTrace) -> Timed<'a> {
        self.group = group.cloned();
        self.trace = Some(trace);
        self.line.memory_start = self.taken();
        self
    }

    fn taken(&self) -> Option<Taken> {
        self.group.as_ref().and_then(Taken::now)
    }

    /// Leaves word that the phase at hand has ended, where there is one.
    fn ended(&self) {
        if let (Some(trace), Some(p)) = (&self.trace, self.line.phases.last()) {
            trace.mark(p.name.clone(), self.group.as_ref());
        }
    }

    fn started(&mut self) -> Instant {
        *self.start.get_or_insert_with(now)
    }

    /// The seconds since the line's start, which this is where there has
    /// been no call.
    pub fn elapsed(&mut self) -> f64 {
        let start = self.started();
        (now() - start).as_secs_f64()
    }

    /// A phase begins now, at the second returned.
    pub fn phase(&mut self, name: &str) -> f64 {
        let at = self.elapsed();
        self.pace = None;
        self.ended();
        let counts = self.counts();
        let files = self.e.size_bytes();
        let memory = self.taken();
        self.line.phases.push(Phase {
            name: name.into(),
            at,
            before: self.line.asked,
            ahead: None,
            counts,
            files,
            memory,
        });
        at
    }

    /// The phase is to write `records` evenly over `secs`: every commit from
    /// here is held to that by the clock (`Phase::ahead`).
    pub fn paced(&mut self, records: u64, secs: f64) {
        self.pace = Some((records, secs));
        if let Some(p) = self.line.phases.last_mut() {
            p.ahead = Some(0);
        }
    }

    /// The line, its last whole second closed.
    pub fn finish(mut self) -> Line {
        let secs = self.elapsed();
        self.close(secs as usize);
        if !self.line.phases.is_empty() {
            self.line.counts = self.counts();
        }
        self.ended();
        self.line.memory = self.taken();
        self.line.secs = secs;
        self.line
    }

    /// The engine's own counts as they stand.
    fn counts(&mut self) -> BTreeMap<String, u64> {
        let t = now();
        let named = self.e.marks().into_iter();
        let counts = named.map(|(name, n)| (name.to_string(), n)).collect();
        self.line.sampling_secs += (now() - t).as_secs_f64();
        counts
    }

    /// The counts as they stand, one more element of each.
    fn sample(&mut self) {
        let t = now();
        if let Some(b) = self.device.as_ref().and_then(DeviceWrites::written_bytes) {
            self.line.device_bytes.push(b);
        }
        for (name, n) in self.e.marks() {
            self.line.marks.entry(name.into()).or_default().push(n);
        }
        for (name, n) in self.e.standing() {
            self.line.standing.entry(name.into()).or_default().push(n);
        }
        self.line.sampling_secs += (now() - t).as_secs_f64();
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

    /// `ops` operations of a kind, in the second being filled.
    fn count(&mut self, call: Call, ops: u64) {
        self.ops += ops;
        let asked = &mut self.line.asked;
        match call {
            Call::Get => asked.gets += ops,
            Call::Scan => asked.scans += ops,
            Call::Insert | Call::Put => asked.puts += ops,
            Call::Delete => asked.deletes += ops,
        }
        asked.commits += u64::from(!matches!(call, Call::Get | Call::Scan));
    }

    /// Holds a commit of `ops` records, handed over at `at`, to the phase's
    /// pace.
    fn hold_pace(&mut self, ops: u64, at: f64) {
        let (Some((records, secs)), Some(p)) = (self.pace, self.line.phases.last_mut()) else {
            return;
        };
        let due = records as f64 * ((at - p.at) / secs).min(1.0);
        let written = self.line.asked.written() - p.before.written() + ops;
        p.ahead = p.ahead.max(Some(written.saturating_sub(due as u64)));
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
        let start = self.started();
        let read = matches!(call, Call::Get | Call::Scan);
        if read {
            self.untimed += 1;
            if self.untimed < self.every {
                self.count(call, ops);
                return f(self.e);
            }
            self.untimed = 0;
        }
        let t0 = now();
        if !read {
            self.hold_pace(ops, (t0 - start).as_secs_f64());
        }
        let got = f(self.e)?;
        let t1 = now();
        let ns = (t1 - t0).as_nanos() as u64;
        let at = (t1 - start).as_secs() as usize;
        if at > self.line.ops.len() {
            self.close(at);
        }
        self.count(call, ops);
        match call {
            Call::Insert => {
                self.inserted = Some((t1 - start).as_secs_f64());
                self.line.inserts_ended = None;
            }
            Call::Put => self.line.inserts_ended = self.inserted,
            _ => {}
        }
        self.slowest = self.slowest.max(ns);
        if read {
            self.reads.record(ns);
        } else {
            self.commits.record(ns);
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
        self.timed(Call::Insert, items.len() as u64, |e| e.write_batch(items))
    }
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        self.timed(Call::Put, items.len() as u64, |e| e.update_batch(items))
    }
    fn delete_batch(&mut self, keys: &[&[u8]]) -> Res<()> {
        self.timed(Call::Delete, keys.len() as u64, |e| e.delete_batch(keys))
    }
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        self.timed(Call::Get, 1, |e| e.get(key))
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        self.timed(Call::Scan, 1, |e| e.range(from, n))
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

/// The line's clock, which a test of the line moves itself: which second a
/// call falls in is not left to when a busy host wakes a sleeper.
fn now() -> Instant {
    #[cfg(test)]
    if let Some(at) = tests::CLOCK.get() {
        return at;
    }
    Instant::now()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::time::Duration;

    thread_local! {
        /// Where the line's clock stands on this thread while a test holds it.
        pub(super) static CLOCK: Cell<Option<Instant>> = const { Cell::new(None) };
    }

    /// Moves the clock on by `ms` thousandths of a second.
    fn pass(ms: u64) {
        let at = CLOCK.get().expect("a held clock");
        CLOCK.set(Some(at + Duration::from_millis(ms)));
    }

    /// An engine whose get takes as long as its key says, in hundredths of a
    /// second of the clock it holds, and whose commit a thousandth, and whose
    /// one count is the calls made.
    struct Slow(u64);

    impl Slow {
        fn new() -> Slow {
            CLOCK.set(Some(Instant::now()));
            Slow(0)
        }
    }

    impl Drop for Slow {
        fn drop(&mut self) {
            CLOCK.set(None);
        }
    }

    impl Engine for Slow {
        fn name(&self) -> &'static str {
            "slow"
        }
        fn features(&self) -> Features {
            unreachable!("nothing here asks")
        }
        fn write_batch(&mut self, _: &[(&[u8], &[u8])]) -> Res<()> {
            self.0 += 1;
            pass(1);
            Ok(())
        }
        fn delete_batch(&mut self, _: &[&[u8]]) -> Res<()> {
            Ok(())
        }
        fn get(&mut self, key: &[u8]) -> Res<usize> {
            self.0 += 1;
            pass(10 * u64::from(key[0]));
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
        let mut slow = Slow::new();
        let mut t = Timed::begin(&mut slow, &std::env::temp_dir(), 0, 1e3, 1);
        // What the loop does before its first call is none of the line's.
        pass(1_100);
        // Three calls in the first second, one of a commit of two records,
        // then one that begins in it and ends in the fourth.
        t.get(&[1]).unwrap();
        t.range(&[], 5).unwrap();
        t.write_batch(&[(b"a", b"1"), (b"b", b"2")]).unwrap();
        t.get(&[250]).unwrap();
        t.get(&[60]).unwrap();
        let line = t.finish();
        assert_eq!(line.ops, [4, 0, 1]);
        assert_eq!((line.asked.ops(), line.asked.written()), (6, 2));
        let by_kind = Asked {
            gets: 3,
            scans: 1,
            puts: 2,
            deletes: 0,
            commits: 1,
        };
        assert_eq!(line.asked, by_kind);
        assert_eq!(line.slowest_us, [1e4, 0.0, 2.5e6]);
        assert!(line.read_p99_us[2] > 2.4e6 && line.read_p99_us[1] == 0.0);
        assert!(line.commit_p99_us[0] > 0.0 && line.commit_p99_us[2] == 0.0);
        // The start, and three ends; the two a stall covered read when it
        // ended.
        assert_eq!(line.marks["calls"], [0, 4, 4, 5]);
        assert!(line.device_bytes.is_empty() || line.device_bytes.len() == 4);
        assert_eq!((line.secs, line.sampling_secs), (3.111, 0.0));
    }

    /// Every operation is counted and one read in so many timed, every
    /// commit among them.
    #[test]
    fn one_read_in_so_many_is_timed_and_all_are_counted() {
        let mut slow = Slow::new();
        let mut t = Timed::begin(&mut slow, &std::env::temp_dir(), 0, 1e3, 4);
        for n in 1..=8 {
            t.get(&[if n % 4 == 0 { 2 } else { 9 }]).unwrap();
        }
        t.write_batch(&[(b"a", b"1")]).unwrap();
        assert_eq!((t.reads.len(), t.commits.len()), (2, 1));
        t.get(&[60]).unwrap();
        t.get(&[0]).unwrap();
        let line = t.finish();
        assert_eq!((line.asked.ops(), line.asked.written()), (11, 1));
        // The nines were not timed, and the twos were.
        assert_eq!(line.slowest_us, [2e4]);
    }

    /// A read that is not timed is in no slowest call and is counted in the
    /// second it begins in; what is after it shows as the seconds it took.
    #[test]
    fn a_stall_in_an_untimed_read_is_seconds_after_it() {
        let mut slow = Slow::new();
        let mut t = Timed::begin(&mut slow, &std::env::temp_dir(), 0, 1e3, 4);
        t.get(&[220]).unwrap();
        t.write_batch(&[(b"a", b"1")]).unwrap();
        let line = t.finish();
        assert_eq!(line.ops, [1, 0], "{line:?}");
        assert_eq!(line.slowest_us, [0.0, 0.0]);
    }

    /// The inserts end at the return of the last commit of them, and only
    /// where an update follows it.
    #[test]
    fn the_inserts_end_where_updates_follow_them() {
        let batch: [(&[u8], &[u8]); 1] = [(b"a", b"1")];
        let of = |calls: &str| {
            let mut slow = Slow::new();
            let mut t = Timed::begin(&mut slow, &std::env::temp_dir(), 0, 1e3, 1);
            for call in calls.chars() {
                match call {
                    'i' => t.write_batch(&batch).unwrap(),
                    'u' => t.update_batch(&batch).unwrap(),
                    _ => assert_eq!(t.get(&[10]), Ok(1)),
                }
            }
            t.finish().inserts_ended
        };
        for none in ["", "g", "i", "u", "ug", "ui", "iui"] {
            assert_eq!(of(none), None, "{none}");
        }
        // A get is a tenth of a second and a commit a thousandth.
        for (calls, at) in [("iggu", 0.001), ("giggu", 0.101), ("giguigu", 0.203)] {
            assert_eq!(of(calls), Some(at), "{calls}");
        }
    }

    /// A phase is what was asked between its start and the next one's, over
    /// the time between them, wherever in a second either falls; and its
    /// writes are held to an even pace as each is handed over.
    #[test]
    fn a_phase_is_its_own_operations_over_its_own_time() {
        let mut slow = Slow::new();
        let mut t = Timed::begin(&mut slow, &std::env::temp_dir(), 0, 1e3, 1);
        let batch: [(&[u8], &[u8]); 2] = [(b"a", b"1"), (b"b", b"2")];
        t.phase("first");
        t.get(&[30]).unwrap();
        // Of ten records in a hundredth of a second, all are due by now; of
        // ten in a thousand seconds, none is.
        let at = t.phase("second");
        assert_eq!(at, 0.3);
        t.paced(10, 0.01);
        t.get(&[5]).unwrap();
        t.write_batch(&batch).unwrap();
        t.range(&[], 1).unwrap();
        t.phase("third");
        t.paced(10, 1e3);
        t.write_batch(&batch).unwrap();
        t.delete_batch(&[b"a"]).unwrap();
        t.phase("fourth");
        t.write_batch(&batch).unwrap();
        let line = t.finish();
        let spans = line.spans();
        let ops: Vec<u64> = spans.iter().map(|s| s.asked.ops()).collect();
        assert_eq!(ops, [1, 4, 3, 2]);
        let of = |s: &Span| (s.asked.gets, s.asked.scans, s.asked.puts, s.asked.deletes);
        assert_eq!(of(&spans[1]), (1, 1, 2, 0));
        assert_eq!(of(&spans[2]), (0, 0, 2, 1));
        assert_eq!(spans[2].asked.commits, 2);
        assert_eq!(
            spans.iter().map(|s| s.ahead).collect::<Vec<_>>(),
            [None, Some(0), Some(3), None]
        );
        assert_eq!(spans[1].from, at);
        assert_eq!(spans[0].to, at);
        assert_eq!(spans[3].to, line.secs);
        assert!((spans[1].rate() * (spans[2].from - at) - 4.0).abs() < 1e-6);
        assert_eq!(spans[0].from, line.phases[0].at);
        // Every read of the clock is of the one the test holds.
        assert_eq!(line.sampling_secs, 0.0);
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
        let mut slow = Slow::new();
        let mut t = Timed::begin(&mut slow, &std::env::temp_dir(), u64::MAX, 1e3, 1);
        t.get(&[110]).unwrap();
        let why = t.get(&[0]).unwrap_err();
        assert!(why.contains("of the disk left"), "{why}");
        assert_eq!(t.stopped.as_ref(), Some(&why));
        assert_eq!(t.finish().asked.ops(), 1, "nothing after it is asked");
    }
}
