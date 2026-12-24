//! What a commit of a never-synced ordered load waits for: loads made as the
//! suite makes them, by its clock, and a second thread, on the other
//! processors, that writes down where every thread of the process stands once
//! a commit has taken seven tenths of a millisecond and its thread sleeps.
use std::fmt::Write as _;
use std::os::unix::fs::FileExt as _;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use supdb_bench::engines::{self, Batch};
use supdb_bench::workload::{db_key_into, Payload, Rng};

static BEGUN: AtomicU64 = AtomicU64::new(0);
static COMMIT: AtomicU64 = AtomicU64::new(0);

fn waited(f: &std::fs::File) -> u64 {
    let mut line = [0u8; 96];
    let n = f.read_at(&mut line, 0).unwrap();
    let s = std::str::from_utf8(&line[..n]).unwrap();
    s.split_ascii_whitespace().nth(1).unwrap().parse().unwrap()
}

fn look(out: &mut String, me: i32) {
    for t in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        let id = t.file_name().into_string().unwrap();
        if id == me.to_string() {
            continue;
        }
        let of = |what: &str| {
            std::fs::read_to_string(format!("/proc/self/task/{id}/{what}")).unwrap_or_default()
        };
        let state = of("stat").rsplit(')').next().unwrap_or("").chars().nth(1).unwrap_or('?');
        let stack: Vec<String> = of("stack")
            .lines()
            .filter_map(|l| l.split_whitespace().nth(1))
            .map(|f| f.split('+').next().unwrap_or("").to_string())
            .collect();
        let _ = write!(
            out,
            "\n    {} {state} call {} at {}",
            of("comm").trim(),
            of("syscall").split_whitespace().next().unwrap_or("-"),
            stack.join("<")
        );
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (name, put) = (a[1].clone(), a[2] == "put");
    let (reps, size): (usize, u64) = (a[3].parse().unwrap(), a[4].parse().unwrap());
    let f = std::fs::File::open("/proc/thread-self/schedstat").unwrap();
    let t = Instant::now();
    let writer = std::process::id();
    let watch = std::thread::spawn(move || {
        // SAFETY: a plain set, handed to a call that reads it.
        let me = unsafe {
            let mut here: libc::cpu_set_t = std::mem::zeroed();
            libc::sched_getaffinity(0, std::mem::size_of_val(&here), &mut here);
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            for c in 0..libc::sysconf(libc::_SC_NPROCESSORS_CONF) as usize {
                if !libc::CPU_ISSET(c, &here) {
                    libc::CPU_SET(c, &mut set);
                }
            }
            libc::sched_setaffinity(0, std::mem::size_of_val(&set), &set);
            libc::syscall(libc::SYS_gettid) as i32
        };
        let mut seen: Vec<(u64, String)> = Vec::new();
        let (mut of, mut times) = (0, 0);
        loop {
            std::thread::sleep(Duration::from_micros(100));
            let (c, b) = (COMMIT.load(SeqCst), BEGUN.load(SeqCst));
            if b == u64::MAX {
                return seen;
            }
            if c != of {
                (of, times) = (c, 0);
            }
            let past = (t.elapsed().as_micros() as u64).saturating_sub(b);
            let sleeps = || {
                let s = std::fs::read_to_string(format!("/proc/self/task/{writer}/stat")).unwrap();
                s.rsplit(')').next().and_then(|s| s.chars().nth(1)) != Some('R')
            };
            if b != 0 && times < 3 && past > [700, 1500, 3000][times] && sleeps() {
                times += 1;
                let mut s = format!("  store {}:{} after {past} us", c >> 32, c as u32);
                look(&mut s, me);
                seen.push((c, s));
            }
        }
    });
    let payload = Payload::new(100, 0.5, 0xE1);
    let root = std::env::temp_dir().join("supdb-commits");
    let mut kb = [0u8; 16];
    let (mut worst, mut long) = (Vec::new(), Vec::new());
    let mut keys = Vec::new();
    for rep in 0..reps {
        let dir = root.join(format!("r{rep}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let gb = supdb_bench::run::lmdb_map_gb(size, supdb_bench::run::KEY_SIZE + payload.value_size());
        let mut e = engines::open("supdb-ingest", &dir, gb).unwrap();
        let mut vrng = Rng::new(0xE1);
        let mut buf = Batch::with_capacity(1000, payload.value_size());
        std::thread::sleep(Duration::from_millis(2));
        let mut most = 0f64;
        for i in 0..size {
            db_key_into(i, &mut kb);
            buf.push(&kb, payload.get(&mut vrng));
            if buf.len() == 1000 {
                COMMIT.store((rep as u64) << 32 | i / 1000, SeqCst);
                let w0 = waited(&f);
                let at = Instant::now();
                BEGUN.store(t.elapsed().as_micros() as u64, SeqCst);
                if put {
                    buf.flush_updates(e.as_mut()).unwrap()
                } else {
                    buf.flush(e.as_mut()).unwrap()
                };
                BEGUN.store(0, SeqCst);
                let wall = at.elapsed().as_nanos() as u64;
                let us = wall.saturating_sub(waited(&f) - w0) as f64 / 1e3;
                most = most.max(us);
                if us > 1500.0 {
                    keys.push((rep as u64) << 32 | i / 1000);
                    long.push(format!("{rep}:{} {us:.0}", i / 1000));
                }
            }
        }
        e.sync().unwrap();
        drop(e);
        let _ = std::fs::remove_dir_all(&dir);
        worst.push(most);
    }
    BEGUN.store(u64::MAX, SeqCst);
    let seen = watch.join().unwrap();
    worst.sort_by(f64::total_cmp);
    let n = worst.len();
    println!(
        "{name} {} {size}: {n} stores, slowest commit us: median {:.0}, ninth tenth {:.0}, most {:.0}; stores with one over 1.5 ms: {}\n  long (store:commit us): {}",
        a[2],
        worst[n / 2],
        worst[n * 9 / 10],
        worst[n - 1],
        worst.iter().filter(|w| **w > 1500.0).count(),
        long.join(", ")
    );
    for (_, s) in seen.iter().filter(|(c, _)| keys.contains(c)).take(30) {
        println!("{s}");
    }
}
