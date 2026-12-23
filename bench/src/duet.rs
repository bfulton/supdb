//! Two builds run as a duet on one CPU: each waits for the other where a
//! pass starts, and neither ends a pass before both have made theirs, so
//! that what the host takes from one it takes from the other. `BENCH_DUET`
//! is `FILE:SIDE`, a zeroed page both map and 0 or 1. Without it, nothing.
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

struct Duet {
    page: memmap2::MmapMut,
    side: usize,
}

/// What this process's sides spun in `meet`, in microseconds of CPU.
static SPUN_US: AtomicU64 = AtomicU64::new(0);

/// The CPU this process has spent waiting for the other side, which is no
/// phase's work.
pub fn spun_us() -> u64 {
    SPUN_US.load(SeqCst)
}

const WAIT: Duration = Duration::from_secs(60);

fn duet() -> Option<&'static Duet> {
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
        Some(Duet { page, side })
    })
    .as_ref()
}

impl Duet {
    /// `kind` 0: the passes a side has started. 1: the last it has made.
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
    SPUN_US.fetch_add(crate::run::thread_cpu_us() - cpu, SeqCst);
}

/// This side has made the pass it is in; whether the other has too.
pub fn made() -> bool {
    let Some(d) = duet() else { return true };
    let round = d.word(0, d.side).load(SeqCst);
    d.word(1, d.side).store(round, SeqCst);
    d.word(1, 1 - d.side).load(SeqCst) >= round
}
