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
    /// number over a bit that says whether it had enough. 4 and 5: when it
    /// came to an even and an odd round of `meet`.
    fn word(&self, kind: usize, side: usize) -> &AtomicU64 {
        let at = (kind * 2 + side) * 64;
        assert!(at + 8 <= self.page.len());
        // SAFETY: in the page, eight-aligned, and touched as an atomic alone.
        unsafe { &*(self.page.as_ptr().add(at) as *const AtomicU64) }
    }

    /// When a side came to `round`, a slot a round in turn: the other side
    /// may have left this one, and come to the next, before its time is read.
    fn came(&self, round: u64, side: usize) -> &AtomicU64 {
        self.word(4 + (round % 2) as usize, side)
    }
}

/// The number of this run, which both sides are given alike: none where the
/// process is given none.
fn run_number() -> Option<u32> {
    let run = std::env::var("BENCH_DUET_RUN").ok()?;
    Some(run.parse().expect("BENCH_DUET_RUN is a run's number"))
}

/// Where in its page the buffer starts that a pass copies a long value into
/// (`sink`), on every thread: a multiple of sixteen bytes, as an allocator
/// gives. The multiples of the fraction of two's square root fill a page
/// evenly, as those of `scatter`'s do, so values straddle a page's end in the
/// share of the runs that their length is of a page. They are not in step with
/// `scatter`'s: a buffer at one distance from the blocks in every run would be
/// one place again.
fn sink_place(run: u32) -> usize {
    let place = (f64::from(run) * std::f64::consts::SQRT_2).fract() * 256.0;
    place as usize * 16
}

/// Puts that buffer where the run's number says, which both sides are given
/// alike, or in no numbered run where the rep's says, which every arm is. With
/// `SUPDB_SCAN_OPS` a line gives the place.
pub(crate) fn place_sink(arm: &str, rep: usize) {
    let run = run_number().unwrap_or(rep as u32);
    crate::sink::start_at(sink_place(run));
    if std::env::var_os("SUPDB_SCAN_OPS").is_some() {
        eprintln!("sinkplace {arm} {rep} {}", crate::sink::start());
    }
}

/// How many heaps `scatter` moves beside the first: as many as threads may
/// allocate at once in an engine of one store.
const HEAPS: usize = 8;

/// Moves the blocks this process carves from its heaps from here on, by none
/// to some four thousand bytes, as the number of the run says
/// (`BENCH_DUET_RUN`), which both sides are given alike. Where such a block
/// lies in its lines and its page is otherwise what the blocks before it made
/// it, the same in every run of one build and another in the next build's,
/// whose path is longer or which keeps a field more. Two kinds stay where they
/// were: a block that fits in room given back before this, and one so large
/// that the allocator maps it on its own, which starts sixteen bytes into a
/// page in any run. The multiples of the golden ratio's fraction fill a page
/// evenly after any count of runs.
pub fn scatter() {
    let Some(run) = run_number() else {
        return;
    };
    let place = (f64::from(run) * 0.618_033_988_749_895).fract() * 256.0;
    // Past a page, since a smaller block may be one that was given back, which
    // moves nothing.
    let bytes = 4096 + place as usize * 16;
    // The compiler leaves out a block that nothing is done with.
    let give_up = || std::mem::forget(std::hint::black_box(Vec::<u8>::with_capacity(bytes)));
    // A thread allocates in a heap of its own, and one that ends leaves its
    // heap to the next: these are at one moment all alive, so each has one.
    let all = std::sync::Barrier::new(HEAPS);
    std::thread::scope(|s| {
        let threads = [(); HEAPS].map(|()| {
            s.spawn(|| {
                give_up();
                all.wait();
            })
        });
        // To their ends, by when they have given back what they had of the
        // first heap.
        for t in threads {
            t.join().expect("a thread that takes a block");
        }
    });
    give_up();
}

/// How many times this side has come to meet the other.
#[cfg(test)]
pub(crate) fn met() -> u64 {
    duet().map_or(0, |d| d.word(0, d.side).load(SeqCst))
}

/// Whether this process is one side of a duet.
pub fn on() -> bool {
    duet().is_some()
}

/// How long both sides sleep once both have come, and how much longer the
/// one that is not to go first: more than the kernel lets a timer slip (50
/// microseconds), and less than a turn on the CPU.
const REST_NS: u64 = 1_000_000;
const TURN_NS: u64 = 200_000;

/// The clock both processes read.
fn now_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a clock read into a timespec on the stack.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// Waits for the other side at a pass's start, and leaves with it. Were the
/// side that came last to go straight on, it would have what is left of its
/// turn on the CPU and then wait a whole turn of the other's with its clock
/// running, while the other's clock starts with that turn: a load of two
/// turns read a third slower for what its side did before the clock. So once
/// both are here both sleep to one moment, which leaves neither owed any CPU,
/// and each wakes to a turn of its own, one first in one round and the other
/// in the next.
pub fn meet() {
    let Some(d) = duet() else { return };
    let cpu = crate::run::thread_cpu_us();
    let round = d.word(0, d.side).load(SeqCst) + 1;
    d.came(round, d.side).store(now_ns(), SeqCst);
    d.word(0, d.side).store(round, SeqCst);
    let t = Instant::now();
    while d.word(0, 1 - d.side).load(SeqCst) < round {
        assert!(t.elapsed() < WAIT, "the duet's other side never came");
        std::thread::yield_now();
    }
    let last = d
        .came(round, 0)
        .load(SeqCst)
        .max(d.came(round, 1).load(SeqCst));
    let at = last + REST_NS + (round + d.side as u64) % 2 * TURN_NS;
    while let Some(left @ 1..) = at.checked_sub(now_ns()) {
        std::thread::sleep(Duration::from_nanos(left));
    }
    d.spun_us
        .fetch_add(crate::run::thread_cpu_us() - cpu, SeqCst);
}

/// The clock of what lasts a few turns on the CPU, a load, one of its
/// commits and an open: the time since it was started and, in a duet, less
/// what this thread waited for the CPU since. The sides take turns of about
/// four milliseconds, so by the clock on the wall what lasts a little longer
/// than a turn waits out a whole one of the other's, and one part in twenty
/// more of work can read as twice the time. A wait for the device or for
/// another thread is no wait for the CPU, and stays.
/// Linux alone keeps the count, and `perf` runs there alone: elsewhere the
/// clock is the wall's.
#[derive(Clone, Copy)]
pub struct Clock {
    at: Instant,
    waited: Option<Duration>,
}

impl Clock {
    // The count is read inside the clock at both ends, so that a turn lost
    // between the two is left in the time and never taken out of the work.
    pub fn start() -> Clock {
        let at = Instant::now();
        let waited = (cfg!(target_os = "linux") && on()).then(waited);
        Clock { at, waited }
    }

    pub fn elapsed(&self) -> Duration {
        let waits = self.waited.map_or(Duration::ZERO, |w| waited() - w);
        self.at.elapsed().saturating_sub(waits)
    }
}

/// How long this thread has been able to run and had no CPU, by the kernel's
/// count.
#[cfg(target_os = "linux")]
fn waited() -> Duration {
    use std::os::unix::fs::FileExt as _;
    thread_local! {
        static COUNT: std::fs::File = std::fs::File::open("/proc/thread-self/schedstat")
            .expect("the kernel's count of a thread's waits for the CPU");
    }
    let mut line = [0u8; 96];
    let n = COUNT
        .with(|f| f.read_at(&mut line, 0))
        .expect("the kernel's count of a thread's waits for the CPU");
    let line = String::from_utf8_lossy(&line[..n]);
    waited_in(&line).unwrap_or_else(|| panic!("the kernel counts no waits: {line:?}"))
}

/// Nothing where no count of them is at hand: `perf`'s duets are Linux's
/// alone (`scripts/check.sh`), and a side's time is then the wall's.
#[cfg(not(target_os = "linux"))]
fn waited() -> Duration {
    Duration::ZERO
}

/// The second of `schedstat`'s three: the nanoseconds a thread was on the CPU,
/// those it waited for it, and its turns. A thread that reads its own is in
/// one, so none is a kernel that does not count.
#[cfg(any(test, target_os = "linux"))]
fn waited_in(line: &str) -> Option<Duration> {
    let mut of = line.split_ascii_whitespace().map(|w| w.parse::<u64>().ok());
    let (_ran, waited, turns) = (of.next()??, of.next()??, of.next()??);
    (turns > 0).then(|| Duration::from_nanos(waited))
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
pub(crate) mod tests {
    use super::*;

    /// A page of zeroes for the two sides.
    pub(crate) fn page(tag: &str) -> std::fs::File {
        let path = std::env::temp_dir().join(format!("supdb-{tag}-{}", std::process::id()));
        std::fs::write(&path, [0u8; 4096]).unwrap();
        let options = std::fs::File::options().read(true).write(true).open(&path);
        std::fs::remove_file(&path).unwrap();
        options.unwrap()
    }

    /// The threads a store's engine may have at once beside the first, by this
    /// test's own word and not by `HEAPS`, which it holds.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    const AT_ONCE: usize = 8;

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

    /// Two processes of one run have a block at one place of its page, on the
    /// thread that asked for it and on every one that comes later, `AT_ONCE`
    /// of them alive together; another run's have it elsewhere. A block the
    /// allocator maps on its own is at one place in any run.
    #[test]
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn a_run_says_where_a_block_lies_on_every_thread() {
        let name = "duet::tests::a_run_says_where_a_block_lies_on_every_thread";
        if std::env::var_os("BENCH_DUET_RUN").is_some() {
            let block = |bytes| std::hint::black_box(Vec::<u8>::with_capacity(bytes));
            // Room given back before, a piece of every size up to a page, each
            // between two blocks that stand: what fits one moves nothing.
            let blocks: Vec<_> = (0..512)
                .map(|i| block(if i % 2 == 0 { i * 8 } else { 16 }))
                .collect();
            let odd = |(i, b)| (i % 2 == 1).then_some(b);
            let _stand: Vec<_> = blocks.into_iter().enumerate().filter_map(odd).collect();
            scatter();
            let place = || {
                let block = block(5000);
                block.as_ptr() as usize % 4096
            };
            let here = place();
            // Past the most glibc carves from a heap, 32 MiB.
            let large = block(64 << 20);
            assert_eq!(large.as_ptr() as usize % 4096, 16);
            let all = std::sync::Barrier::new(AT_ONCE);
            let later = std::thread::scope(|s| {
                let threads = [(); AT_ONCE].map(|()| {
                    s.spawn(|| {
                        let place = place();
                        all.wait();
                        place
                    })
                });
                threads.map(|t| t.join().unwrap())
            });
            println!("\nplaces {here} {later:?}");
            return;
        }
        let of = |run: &str| {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env("BENCH_DUET_RUN", run)
                .output()
                .unwrap();
            let said = String::from_utf8(out.stdout).unwrap();
            let line = said.lines().find_map(|l| l.strip_prefix("places "));
            line.unwrap_or_else(|| panic!("{said}"))
                .split(|c: char| !c.is_ascii_digit())
                .filter_map(|n| n.parse().ok())
                .collect::<Vec<usize>>()
        };
        // The first run's place, and two others': 48 bytes past it and 2,528.
        let [first, again, near, far] = ["00", "00", "34", "01"].map(of);
        assert_eq!(first.len(), 1 + AT_ONCE);
        assert_eq!(first, again);
        for other in [near, far] {
            assert!(
                first.iter().zip(&other).all(|(a, b)| a != b),
                "{first:?} {other:?}"
            );
        }
    }

    /// Forty runs' places are in every eighth of the page alike, and so past
    /// the last place a value ends in its page from, in its length's share.
    #[test]
    fn the_places_of_a_long_value_fill_the_page() {
        let runs: Vec<usize> = (0..40).map(sink_place).collect();
        assert!(runs.iter().all(|p| p % 16 == 0 && *p < 4096), "{runs:?}");
        for eighth in 0..8 {
            let there = runs.iter().filter(|p| **p / 512 == eighth).count();
            assert!((3..=7).contains(&there), "{eighth}: {there} of {runs:?}");
        }
        for (len, share) in [(300, 2..=4), (1024, 9..=11)] {
            let over = runs.iter().filter(|p| **p + len > 4096).count();
            assert!(share.contains(&over), "{len} bytes: {over} of {runs:?}");
        }
    }

    /// Whichever side comes last, both leave a round once both have slept,
    /// and by turns: the side whose turn it is not leaves that much later.
    /// The bounds are the least a sleep lasts, so no load makes them false.
    #[test]
    fn the_sides_leave_their_meeting_rested_and_by_turns() {
        let page = page("meet");
        let side = |side: usize| {
            thread_is(&page, side);
            (0..8)
                .map(|round| {
                    // Each side is the last in two rounds of four, of either turn.
                    if (round / 2) % 2 == side {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let came = now_ns();
                    meet();
                    (came, now_ns())
                })
                .collect::<Vec<_>>()
        };
        let (a, b) = std::thread::scope(|s| {
            let a = s.spawn(|| side(0));
            let b = s.spawn(|| side(1));
            (a.join().unwrap(), b.join().unwrap())
        });
        let mut later = [0; 2];
        for (a, b) in a.iter().zip(&b) {
            let both = a.0.max(b.0) + REST_NS;
            assert!(
                a.1 >= both && b.1 >= both,
                "a side left before both had slept: {a:?} {b:?}"
            );
            later[0] += u32::from(a.1 >= both + TURN_NS);
            later[1] += u32::from(b.1 >= both + TURN_NS);
        }
        assert!(
            later[0] >= 4 && later[1] >= 4,
            "one side's turn alone: {later:?}"
        );
    }

    /// The other side at its next round already when this one looks for the
    /// time it came to this one, which it still finds.
    #[test]
    fn a_side_reads_the_time_of_the_round_it_is_in() {
        thread_is(&page("round"), 0);
        let d = duet().unwrap();
        let now = now_ns();
        d.came(1, 1).store(now, SeqCst);
        d.came(2, 1).store(now + 10_000_000_000, SeqCst);
        d.word(0, 1).store(2, SeqCst);
        let t = Instant::now();
        meet();
        assert!(t.elapsed().as_secs() < 5, "slept to the next round's time");
    }

    /// Two sides that each work for forty milliseconds on one CPU: by the
    /// wall each has the other's turns too, by the clock its own work.
    #[test]
    #[cfg(target_os = "linux")]
    fn the_clock_of_a_side_is_less_the_others_turns() {
        const WORK_US: u64 = 40_000;
        let size = std::mem::size_of::<libc::cpu_set_t>();
        // SAFETY: a set of CPUs is bits, none of them set.
        let mut may: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: this thread's own set, read into one of the size it is told.
        assert_eq!(unsafe { libc::sched_getaffinity(0, size, &mut may) }, 0);
        let cpu = (0..libc::CPU_SETSIZE as usize)
            // SAFETY: a CPU a set has a bit for.
            .find(|c| unsafe { libc::CPU_ISSET(*c, &may) })
            .expect("a CPU this thread may have");
        let page = page("clock");
        let side = |side: usize| {
            thread_is(&page, side);
            // SAFETY: as above.
            let mut one: libc::cpu_set_t = unsafe { std::mem::zeroed() };
            // SAFETY: a CPU a set has a bit for.
            unsafe { libc::CPU_SET(cpu, &mut one) };
            // SAFETY: a set on the stack, of the size it is told.
            assert_eq!(unsafe { libc::sched_setaffinity(0, size, &one) }, 0);
            meet();
            let (clock, wall) = (Clock::start(), Instant::now());
            let had = crate::run::thread_cpu_us();
            while crate::run::thread_cpu_us() - had < WORK_US {
                std::hint::spin_loop();
            }
            (clock.elapsed(), wall.elapsed())
        };
        let of = std::thread::scope(|s| {
            let a = s.spawn(|| side(0));
            let b = s.spawn(|| side(1));
            [a.join().unwrap(), b.join().unwrap()]
        });
        let work = Duration::from_micros(WORK_US);
        for (clock, wall) in of {
            assert!(wall > work.mul_f64(1.3), "no turn was the other's: {of:?}");
            assert!(clock >= work, "less than its work: {of:?}");
            assert!(clock < wall.mul_f64(0.8), "with the other's turns: {of:?}");
        }
    }

    #[test]
    fn a_kernel_that_counts_no_waits_is_told_from_a_thread_that_had_none() {
        let ns = |n| Some(Duration::from_nanos(n));
        assert_eq!(waited_in("5003 4202 7\n"), ns(4202));
        assert_eq!(waited_in("5003 0 1\n"), ns(0));
        for none in ["0 0 0\n", "5003 4202\n", "5003 - 7\n", ""] {
            assert_eq!(waited_in(none), None, "{none:?}");
        }
    }

    /// Outside a duet the clock is the wall's.
    #[test]
    fn a_clock_outside_a_duet_takes_nothing_out() {
        assert!(!on());
        assert!(Clock::start().waited.is_none());
    }
}
