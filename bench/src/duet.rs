//! Two builds run as a duet on one CPU: each waits for the other where a
//! pass's clock starts, and neither ends a pass before both have made
//! theirs, so that what the host takes from one it takes from the other. A
//! pass made of whole stores built again until its time is up makes as many
//! on either side (`both`). `BENCH_DUET`
//! is `FILE:SIDE`, a zeroed page both map and 0 or 1. Without it, nothing.
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

struct Duet {
    page: memmap2::MmapMut,
    side: usize,
    /// What this side has spun waiting for the other, in microseconds of CPU.
    spun_us: AtomicU64,
}

/// The CPU this process, as one side, has spent waiting for the other, which
/// is no phase's work: none where it is no side. The count is the side's
/// own, so that a test's sides, threads of one process, take nothing from
/// what another test counts.
pub fn spun_us() -> u64 {
    duet().map_or(0, |d| d.spun_us.load(SeqCst))
}

const WAIT: Duration = Duration::from_secs(60);

#[cfg(test)]
thread_local! {
    /// A test's: the side this thread is, in place of the process's.
    static OF_THREAD: std::cell::Cell<Option<&'static Duet>> = const { std::cell::Cell::new(None) };
}

/// A test's: this thread is side `side` of a duet over `file`'s page.
#[cfg(test)]
pub(crate) fn thread_is(file: &std::fs::File, side: usize) {
    // SAFETY: a page made for the two sides, which only `word` reads and
    // writes, as atomics.
    let page = unsafe { memmap2::MmapMut::map_mut(file) }.expect("the page");
    let spun_us = AtomicU64::new(0);
    OF_THREAD.set(Some(Box::leak(Box::new(Duet {
        page,
        side,
        spun_us,
    }))));
}

fn duet() -> Option<&'static Duet> {
    #[cfg(test)]
    if let Some(d) = OF_THREAD.get() {
        return Some(d);
    }
    static D: OnceLock<Option<Duet>> = OnceLock::new();
    D.get_or_init(|| {
        let v = std::env::var("BENCH_DUET").ok()?;
        let (path, side) = v.rsplit_once(':').expect("BENCH_DUET is FILE:SIDE");
        let f = std::fs::File::options()
            .read(true)
            .write(true)
            .open(path)
            .expect("BENCH_DUET's file");
        // SAFETY: a page made for the two processes, which only `word` reads
        // and writes, as atomics.
        let page = unsafe { memmap2::MmapMut::map_mut(&f) }.expect("BENCH_DUET's page");
        let side = side.parse::<usize>().expect("BENCH_DUET's side") & 1;
        Some(Duet {
            page,
            side,
            spun_us: AtomicU64::new(0),
        })
    })
    .as_ref()
}

impl Duet {
    /// `kind` 0: the passes a side has started. 1: the last it has made.
    /// 2 and 3: its answer to an even and an odd ask of `both`, the ask's
    /// number over a bit that says whether it had enough.
    fn word(&self, kind: usize, side: usize) -> &AtomicU64 {
        let at = (kind * 2 + side) * 64;
        assert!(at + 8 <= self.page.len());
        // SAFETY: in the page, eight-aligned, and touched as an atomic alone.
        unsafe { &*(self.page.as_ptr().add(at) as *const AtomicU64) }
    }
}

/// Whether this process is one side of a duet.
pub fn on() -> bool {
    duet().is_some()
}

/// Waits for the other side at a pass's start.
pub fn meet() {
    let Some(d) = duet() else { return };
    let round = d.word(0, d.side).fetch_add(1, SeqCst) + 1;
    let cpu = crate::run::thread_cpu_us();
    let t = Instant::now();
    while d.word(0, 1 - d.side).load(SeqCst) < round {
        assert!(t.elapsed() < WAIT, "the duet's other side never came");
        std::thread::yield_now();
    }
    d.spun_us
        .fetch_add(crate::run::thread_cpu_us() - cpu, SeqCst);
}

/// This side has made the pass it is in; whether the other has too.
pub fn made() -> bool {
    let Some(d) = duet() else { return true };
    let round = d.word(0, d.side).load(SeqCst);
    d.word(1, d.side).store(round, SeqCst);
    d.word(1, 1 - d.side).load(SeqCst) >= round
}

/// Whether both sides have had enough, asked by both after each store of a
/// pass that builds one again until its time is up: the answer is the same on
/// either side, so both build as many. The side that asks first keeps the CPU
/// busy until the other does: were it to sleep, or to build a store more, the
/// other's last stretch would be timed with the CPU to itself or beside
/// another's work, and the first to end by a hair would read a fifth faster.
pub fn both(enough: bool) -> bool {
    let Some(d) = duet() else { return enough };
    let last = |side| {
        d.word(2, side)
            .load(SeqCst)
            .max(d.word(3, side).load(SeqCst))
            >> 1
    };
    let ask = last(d.side) + 1;
    // A slot an ask in turn, since the other side, answered, may be at its
    // next before this one has read the answer.
    let kind = 2 + (ask % 2) as usize;
    d.word(kind, d.side)
        .store(ask << 1 | u64::from(enough), SeqCst);
    let cpu = crate::run::thread_cpu_us();
    let t = Instant::now();
    let theirs = loop {
        let said = d.word(kind, 1 - d.side).load(SeqCst);
        if said >> 1 == ask {
            break said & 1 == 1;
        }
        assert!(t.elapsed() < WAIT, "the duet's other side never answered");
        std::hint::spin_loop();
    };
    d.spun_us
        .fetch_add(crate::run::thread_cpu_us() - cpu, SeqCst);
    enough && theirs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a side spins, at a pass's start and at an ask, is counted for
    /// that side, and for no other thread of the process.
    #[test]
    fn a_side_counts_its_own_waits() {
        let path = std::env::temp_dir().join(format!("supdb-bench-spun-{}", std::process::id()));
        let page = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        page.set_len(4096).unwrap();
        // The other side comes late, by a wait that takes no CPU.
        let late = || std::thread::sleep(Duration::from_millis(30));
        std::thread::scope(|s| {
            s.spawn(|| {
                thread_is(&page, 0);
                assert_eq!(spun_us(), 0);
                meet();
                let met = spun_us();
                assert!(met > 0, "the wait at the start is not counted");
                assert!(both(true));
                let asked = spun_us();
                assert!(asked > met, "the wait at the ask is not counted");
                assert!(asked <= crate::run::thread_cpu_us(), "{asked}");
            });
            s.spawn(|| {
                thread_is(&page, 1);
                late();
                meet();
                late();
                assert!(both(true));
            });
        });
        assert_eq!(spun_us(), 0, "a thread that is no side was charged");
        let _ = std::fs::remove_file(&path);
    }
}
