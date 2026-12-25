//! PROBE, never to be joined: where the pages of the store's files lie in
//! memory, by a mapping of its own of each file this process has mapped.
use std::fmt::Write as _;
use std::os::unix::fs::FileExt as _;

const P: usize = 4096;

fn words(path: &str, at: u64, n: usize) -> Option<Vec<u64>> {
    let mut b = vec![0u8; n * 8];
    std::fs::File::open(path)
        .ok()?
        .read_exact_at(&mut b, at * 8)
        .ok()?;
    Some(
        b.chunks_exact(8)
            .map(|c| u64::from_ne_bytes(c.try_into().unwrap()))
            .collect(),
    )
}

fn kb(smaps: &str, key: &str) -> u64 {
    smaps
        .lines()
        .find(|l| l.starts_with(key))
        .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
        .unwrap_or(0)
}

/// `pfns` in groups of `n` that start at a multiple of it in the file: the
/// share, in thousandths, whose pages lie side by side in memory, and, apart,
/// from a multiple of `n` there too.
fn beside(pfns: &[u64], n: usize) -> (usize, usize) {
    let of = pfns.len() / n;
    if of == 0 {
        return (0, 0);
    }
    let next = |g: &&[u64]| g[0] != 0 && g.windows(2).all(|w| w[1] == w[0] + 1);
    let all = pfns.chunks_exact(n).filter(next).count();
    let even = pfns
        .chunks_exact(n)
        .filter(next)
        .filter(|g| g[0] % n as u64 == 0)
        .count();
    (all * 1000 / of, even * 1000 / of)
}

pub fn look(when: &str) {
    if let Some(f) = std::env::var_os("BENCH_MARK") {
        let _ = std::fs::write(
            f,
            format!(
                "phase {when} {} {}",
                std::process::id(),
                std::fs::read_dir("/proc/self/task").map_or(String::new(), |d| {
                    d.flatten()
                        .map(|t| t.file_name().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join(",")
                })
            ),
        );
    }
    match std::env::var("BENCH_LAYOUT").as_deref() {
        Ok("files") => {}
        Ok("tasks") => return tasks(when),
        _ => return,
    }
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let mut seen = std::collections::BTreeMap::new();
    for l in maps.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() == 6 && f[5].ends_with(".sup") {
            let (a, b) = f[0].split_once('-').unwrap();
            let (a, b) = (
                usize::from_str_radix(a, 16).unwrap(),
                usize::from_str_radix(b, 16).unwrap(),
            );
            let off = usize::from_str_radix(f[2], 16).unwrap();
            seen.entry(f[5].to_string())
                .or_insert_with(Vec::new)
                .push((a, b, off));
        }
    }
    let mut out = String::new();
    for (path, at) in &seen {
        let Ok(f) = std::fs::File::open(path) else {
            continue;
        };
        let len = f.metadata().map_or(0, |m| m.len() as usize);
        if len < 1 << 20 {
            continue;
        }
        let n = len.div_ceil(P);
        let mut own = vec![0u64; 0];
        // SAFETY: a mapping of a file held open, read through /proc alone.
        unsafe {
            use std::os::fd::AsRawFd as _;
            let p = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED | libc::MAP_POPULATE,
                f.as_raw_fd(),
                0,
            );
            if p != libc::MAP_FAILED {
                own = words("/proc/self/pagemap", p as u64 / P as u64, n).unwrap_or_default();
                libc::munmap(p, len);
            }
        }
        let pfns: Vec<u64> = own
            .iter()
            .map(|w| if w >> 63 == 1 { w & ((1 << 55) - 1) } else { 0 })
            .collect();
        let mut runs = 0;
        for i in 0..pfns.len() {
            runs += usize::from(i == 0 || pfns[i] != pfns[i - 1] + 1);
        }
        let (mut orders, mut dirty, mut back) = (std::collections::BTreeMap::new(), 0, 0);
        let (mut colours, mut last) = ([0usize; 16], 0usize);
        if let Ok(k) = std::fs::File::open("/proc/kpageflags") {
            for &p in &pfns {
                let mut b = [0u8; 8];
                if p == 0 || k.read_exact_at(&mut b, p * 8).is_err() {
                    continue;
                }
                let w = u64::from_ne_bytes(b);
                colours[p as usize % 16] += 1;
                dirty += w >> 4 & 1;
                back += w >> 8 & 1;
                if w >> 16 & 1 == 1 {
                    last += 1;
                    continue;
                }
                if last > 0 {
                    *orders.entry(last).or_insert(0usize) += 1;
                }
                last = 1;
            }
            if last > 0 {
                *orders.entry(last).or_insert(0) += 1;
            }
        }
        let mapped: usize = at
            .iter()
            .map(|&(a, b, _)| {
                words("/proc/self/pagemap", (a / P) as u64, (b - a) / P)
                    .map_or(0, |w| w.iter().filter(|w| *w >> 63 == 1).count())
            })
            .sum();
        let _ = write!(
            out,
            "layout {when} {} pages {n} known {} runs {runs}",
            path.rsplit('/').next().unwrap(),
            pfns.iter().filter(|p| **p != 0).count()
        );
        for g in [2, 4, 8, 16, 64, 512] {
            let (a, e) = beside(&pfns, g);
            let _ = write!(out, " {}K {a}/{e}", g * 4);
        }
        let _ = writeln!(out, " folios {orders:?} dirty {dirty} back {back} colours {}-{} maps {} first {:x} off {:x} mapped {mapped}",
            colours.iter().min().unwrap(), colours.iter().max().unwrap(), at.len(), at[0].0, at[0].2);
    }
    let r = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let _ = writeln!(
        out,
        "layout {when} rss {} anon {} anonhuge {} filepmd {} threads {} cpu_us {} ctx {:?}",
        kb(&r, "Rss:"),
        kb(&r, "Anonymous:"),
        kb(&r, "AnonHugePages:"),
        kb(&r, "FilePmdMapped:"),
        std::fs::read_dir("/proc/self/task").map_or(0, |d| d.count()),
        crate::run::thread_cpu_us(),
        std::fs::read_to_string("/proc/self/status")
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("ctxt"))
            .filter_map(|l| l.split_whitespace().nth(1).map(str::to_string))
            .collect::<Vec<_>>()
    );
    eprint!("{out}");
}

fn tasks(when: &str) {
    let mut out = String::new();
    if let Ok(d) = std::fs::read_dir("/proc/self/task") {
        for t in d.flatten() {
            let of = |f: &str| std::fs::read_to_string(t.path().join(f)).unwrap_or_default();
            let stat = of("stat");
            let f: Vec<&str> = stat
                .rsplit(')')
                .next()
                .unwrap_or("")
                .split_whitespace()
                .collect();
            let _ = writeln!(
                out,
                "layout {when} task {} sched {} utime {} stime {} minflt {}",
                of("comm").trim().replace(' ', "_"),
                of("schedstat").trim(),
                f.get(11).unwrap_or(&"-"),
                f.get(12).unwrap_or(&"-"),
                f.get(7).unwrap_or(&"-")
            );
        }
    }
    eprint!("{out}");
}
