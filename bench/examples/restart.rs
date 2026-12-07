//! A loaded store opened again, and what its first reads cost: the probe of
//! where the open's check of the key sections is paid
//! (`supdb::Options::key_check`), at the open or at each piece's first
//! read.
//!
//!   restart DIR SIZE ROUNDS ARM[:open|:first|:never]...
//!
//! Loads SIZE keys of the suite's shape in key order under the first ARM
//! into DIR, syncs and closes it, once. Then ROUNDS times, for each ARM in
//! an order that turns from one round to the next: the store's files are
//! dropped from the page cache where the round is cold (odd rounds) and
//! left there where it is warm (even rounds), the store is opened under the
//! ARM's options, and the line printed is the open's wall, the process's
//! device reads over it, the first thousand uniform point reads' wall,
//! and a pass of SIZE/10 uniform point reads and of SIZE/1000 scans of a
//! hundred entries after them, each with the device bytes it read.
use std::path::{Path, PathBuf};
use std::time::Instant;
use supdb_bench::engines::{self, Batch};
use supdb_bench::env::IoCounters;
use supdb_bench::workload::{db_key_into, KeyDist, KeyGen, Payload, Rng};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// Every file under `dir` synced and dropped from the page cache; synced
/// alone off Linux, where a round is as warm as the cache leaves it.
fn drop_cache(dir: &Path) {
    let mut fs = Vec::new();
    files(dir, &mut fs);
    for p in fs {
        if let Ok(f) = std::fs::File::open(&p) {
            let _ = f.sync_all();
            dont_need(&f);
        }
    }
}

#[cfg(target_os = "linux")]
fn dont_need(f: &std::fs::File) {
    use std::os::unix::io::AsRawFd as _;
    // SAFETY: advice over a file this process holds open.
    unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
}

#[cfg(not(target_os = "linux"))]
fn dont_need(_: &std::fs::File) {}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 4 {
        eprintln!("restart DIR SIZE ROUNDS ARM...");
        std::process::exit(2);
    }
    let dir = PathBuf::from(&args[0]);
    let size: u64 = args[1].parse().expect("SIZE");
    let rounds: usize = args[2].parse().expect("ROUNDS");
    let arms: Vec<String> = args[3..].to_vec();
    let mut kb = [0u8; 16];
    if !dir.exists() {
        std::fs::create_dir_all(&dir).unwrap();
        let payload = Payload::new(100, 0.5, 0xE1);
        let mut e = engines::open(&arms[0], &dir, 4).unwrap();
        let mut vrng = Rng::new(0xE1);
        let mut buf = Batch::with_capacity(1000, payload.value_size());
        for i in 0..size {
            db_key_into(i, &mut kb);
            buf.push(&kb, payload.get(&mut vrng));
            if buf.len() == 1000 {
                buf.flush(e.as_mut()).unwrap();
            }
        }
        buf.flush(e.as_mut()).unwrap();
        e.sync().unwrap();
        e.settle().unwrap();
        drop(e);
    }
    for round in 0..rounds {
        let cold = round % 2 == 1;
        for i in 0..arms.len() {
            let arm = &arms[(round + i) % arms.len()];
            if cold {
                drop_cache(&dir);
            }
            let io0 = IoCounters::read_now();
            let t = Instant::now();
            // An ARM may name the check its open takes after a colon: `open`,
            // `first` or `never` (`supdb::KeyCheck`), the arm's own otherwise.
            let (name, check) = match arm.split_once(':') {
                Some((a, "open")) => (a, Some(supdb::KeyCheck::AtOpen)),
                Some((a, "first")) => (a, Some(supdb::KeyCheck::AtFirstRead)),
                Some((a, "never")) => (a, Some(supdb::KeyCheck::Never)),
                _ => (arm.as_str(), None),
            };
            let mut e = engines::reopen_with(name, &dir, 4, check).unwrap();
            let open_ms = t.elapsed().as_secs_f64() * 1e3;
            let open_mb = IoCounters::read_now().since(&io0).read_bytes as f64 / 1e6;
            let mut g = KeyGen::new(KeyDist::Uniform, size, 7 + round as u64);
            let t = Instant::now();
            for _ in 0..1000 {
                db_key_into(g.next(), &mut kb);
                e.get(&kb).unwrap();
            }
            let first_ms = t.elapsed().as_secs_f64() * 1e3;
            let io1 = IoCounters::read_now();
            let t = Instant::now();
            for _ in 0..size / 10 {
                db_key_into(g.next(), &mut kb);
                e.get(&kb).unwrap();
            }
            let reads_s = (size / 10) as f64 / t.elapsed().as_secs_f64();
            let reads_mb = IoCounters::read_now().since(&io1).read_bytes as f64 / 1e6;
            let io2 = IoCounters::read_now();
            let t = Instant::now();
            let mut entries = 0usize;
            for _ in 0..size / 1000 {
                db_key_into(g.next(), &mut kb);
                entries += e.range(&kb, 100).unwrap();
            }
            let scan_s = entries as f64 / t.elapsed().as_secs_f64();
            let scan_mb = IoCounters::read_now().since(&io2).read_bytes as f64 / 1e6;
            println!(
                "round {round} {} {arm:22} open {open_ms:8.1} ms {open_mb:8.1} MB  first 1000 gets {first_ms:7.1} ms  \
                 reads {reads_s:10.0}/s {reads_mb:8.1} MB  scans {scan_s:11.0} entries/s {scan_mb:8.1} MB",
                if cold { "cold" } else { "warm" },
            );
            drop(e);
        }
    }
}
