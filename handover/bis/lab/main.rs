//! One released or unreleased engine in the suite's shapes, for counting.
use engine as k;
use std::path::Path;
use std::time::Instant;
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 { self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15); let mut z = self.0; z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9); z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB); z ^ (z >> 31) }
    fn below(&mut self, n: u64) -> u64 { ((self.next() as u128 * n as u128) >> 64) as u64 }
}
fn key(n: u64, b: &mut [u8; 16]) { let mut v = n; for i in (0..16).rev() { b[i] = b'0' + (v % 10) as u8; v /= 10; } }
fn opts(sync: &str) -> k::Options {
    k::Options { segment: k::SegmentOptions { checksums: false, ..Default::default() }, sync: if sync == "always" { k::SyncPolicy::Always } else { k::SyncPolicy::EveryN(u32::MAX) }, ..Default::default() }
}
#[inline(never)]
#[no_mangle]
pub extern "C" fn phase_gets(r: &k::Reader, n: u64, ops: u64, odd: u64) -> u64 {
    let mut rng = Rng(0xAB5E); let mut b = [0u8; 16]; let mut got = 0u64;
    for _ in 0..ops { key(2 * rng.below(n - 1) + odd, &mut b); let _ = r.read_all(&b, |v| got += v.len() as u64); }
    got
}
#[inline(never)]
#[no_mangle]
pub extern "C" fn phase_keys(n: u64, ops: u64, odd: u64) -> u64 {
    let mut rng = Rng(0xAB5E); let mut b = [0u8; 16]; let mut got = 0u64;
    for _ in 0..ops { key(2 * rng.below(n - 1) + odd, &mut b); got += std::hint::black_box(&b)[15] as u64; }
    got
}
fn cpu() -> f64 { let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 }; unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut t) }; t.tv_sec as f64 + t.tv_nsec as f64 * 1e-9 }
fn mycpu() -> f64 { let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 }; unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) }; t.tv_sec as f64 + t.tv_nsec as f64 * 1e-9 }
fn load(db: &mut k::Db, n: u64, step: u64, pool: &[u8], lat: &mut Vec<f64>) {
    let mut vr = Rng(0xE1); let mut keys = vec![[0u8; 16]; 1000];
    let mut at = 0;
    while at < n {
        let c = (n - at).min(1000) as usize;
        for i in 0..c { key(step * (at + i as u64), &mut keys[i]); }
        let items: Vec<(&[u8], &[u8])> = (0..c).map(|i| { let o = vr.next() as usize % (pool.len() - 100); (&keys[i][..], &pool[o..o + 100]) }).collect();
        let t = Instant::now();
        db.append_batch(&items); db.commit().map_err(|e| e.to_string()).unwrap();
        lat.push(t.elapsed().as_secs_f64() * 1e6);
        at += c as u64;
    }
}
/// A permutation of 0..n: a cycle-walking Feistel over the next power of four.
struct Perm { n: u64, half: u32, seed: u64 }
impl Perm {
    fn new(n: u64, seed: u64) -> Perm { let mut half = 1; while 1u64 << (2 * half) < n { half += 1; } Perm { n, half, seed } }
    fn at(&self, i: u64) -> u64 {
        let m = (1u64 << self.half) - 1; let mut x = i;
        loop {
            let (mut l, mut r) = (x >> self.half, x & m);
            for k in 0..4u64 { let mut h = Rng(r ^ self.seed ^ (k << 40)); let t = l ^ (h.next() & m); l = r; r = t; }
            x = (l << self.half) | r;
            if x < self.n { return x; }
        }
    }
}
fn batch(db: &mut k::Db, ks: impl Iterator<Item = u64>, vr: &mut Rng, pool: &[u8], append: bool, lat: &mut Vec<f64>) {
    let mut keys = Vec::with_capacity(1000); for n in ks { let mut b = [0u8; 16]; key(n, &mut b); keys.push(b); }
    let items: Vec<(&[u8], &[u8])> = keys.iter().map(|k| { let o = vr.next() as usize % (pool.len() - 100); (&k[..], &pool[o..o + 100]) }).collect();
    let t = Instant::now();
    if append { db.append_batch(&items) } else { db.put_batch(&items) }; db.commit().map_err(|e| e.to_string()).unwrap();
    lat.push(t.elapsed().as_secs_f64() * 1e6);
}
fn lag(dir: &Path, sync: &str, n: u64, pool: &[u8]) {
    let mut db = k::Db::create(dir, opts(sync)).map_err(|e| e.to_string()).unwrap();
    let (mut vr, order, mut lat) = (Rng(0x1A5), Perm::new(n, 0xC0DE), Vec::new());
    let mut at = 0; let t = Instant::now();
    while at < n { let to = (at + 1000).min(n); batch(&mut db, (at..to).map(|i| order.at(i)), &mut vr, pool, true, &mut lat); at = to; }
    let load = t.elapsed().as_secs_f64();
    db.flush().map_err(|e| e.to_string()).unwrap(); db.settle().map_err(|e| e.to_string()).unwrap();
    let (upd, mut done, mut kg) = (Perm::new(n, 0x0DD5), 0u64, Rng(0x1A7));
    let mut out = format!("{} {sync} load {:.0}K/s", env!("CARGO_PKG_NAME"), n as f64 / load / 1e3);
    for pct in [0u64, 1, 10, 100] {
        let want = n * pct / 100; let wrote = want - done; lat.clear();
        let (t, c, m) = (Instant::now(), cpu(), mycpu());
        while done < want { let to = (done + 1000).min(want); batch(&mut db, (done..to).map(|i| upd.at(i)), &mut vr, pool, false, &mut lat); done = to; }
        let (s, c, m) = (t.elapsed().as_secs_f64(), cpu() - c, mycpu() - m);
        if wrote > 0 { lat.sort_by(|x, y| x.total_cmp(y)); out += &format!(" | {pct}%: {:.4}s cpu {:.2} (w {:.2}) p50 {:.0} p99 {:.0}", s, c / wrote as f64 * 1e6, m / wrote as f64 * 1e6, lat[lat.len() / 2], lat[lat.len() * 99 / 100]); }
        let (t, mut e, mut b) = (Instant::now(), 0u64, [0u8; 16]);
        while t.elapsed().as_secs_f64() < 0.1 || e < 3_000_00 { key(kg.below(n - 100), &mut b); db.scan(&b, 100, |_, v| e += (v.len() > 0) as u64).map_err(|e| e.to_string()).unwrap(); }
        out += &format!(" scan {:.1}M/s", e as f64 / t.elapsed().as_secs_f64() / 1e6);
    }
    println!("{out}");
}
/// The store the bursts stand on: loaded in random order, flushed, settled, scanned.
fn laid(dir: &Path, sync: &str, n: u64, pool: &[u8], vr: &mut Rng) -> k::Db {
    let _ = std::fs::remove_dir_all(dir);
    let mut db = k::Db::create(dir, opts(sync)).map_err(|e| e.to_string()).unwrap();
    let (order, mut lat, mut at) = (Perm::new(n, 0xC0DE), Vec::new(), 0);
    while at < n { let to = (at + 1000).min(n); batch(&mut db, (at..to).map(|i| order.at(i)), vr, pool, true, &mut lat); at = to; }
    db.flush().map_err(|e| e.to_string()).unwrap(); db.settle().map_err(|e| e.to_string()).unwrap();
    db
}
fn scans(db: &mut k::Db, kg: &mut Rng, n: u64, secs: f64) -> f64 {
    let (t, mut e, mut b) = (Instant::now(), 0u64, [0u8; 16]);
    while t.elapsed().as_secs_f64() < secs { key(kg.below(n - 100), &mut b); db.scan(&b, 100, |_, v| e += (v.len() > 0) as u64).map_err(|e| e.to_string()).unwrap(); }
    e as f64 / t.elapsed().as_secs_f64() / 1e6
}
fn med(v: &mut [f64]) -> f64 { v.sort_by(|x, y| x.total_cmp(y)); v[v.len() / 2] }
/// Bursts of a hundredth of the store, a pass of scans after each.
fn bursts(dir: &Path, sync: &str, n: u64, pool: &[u8], reps: u32) {
    let (mut vr, mut kg, upd) = (Rng(0x1A5), Rng(0x1A7), Perm::new(n, 0x0DD5));
    let mut db = laid(dir, sync, n, pool, &mut vr);
    let first = scans(&mut db, &mut kg, n, 0.1);
    let (mut ms, mut cs, mut ws, mut all, mut worst, mut sc) = (vec![], vec![], vec![], vec![], vec![], vec![]);
    let (mut done, each) = (0u64, n / 100);
    let mut at: Vec<Vec<f64>> = Vec::new();
    for _ in 0..reps {
        let (mut lat, want) = (Vec::new(), done + each);
        let (t, c, m) = (Instant::now(), cpu(), mycpu());
        while done < want { let to = (done + 1000).min(want); batch(&mut db, (done..to).map(|i| upd.at(i % n)), &mut vr, pool, false, &mut lat); done = to; }
        ms.push(t.elapsed().as_secs_f64() * 1e3); cs.push((cpu() - c) / each as f64 * 1e6); ws.push((mycpu() - m) / each as f64 * 1e6);
        worst.push(lat.iter().cloned().fold(0.0, f64::max) / 1e3);
        for (i, l) in lat.iter().enumerate() { if at.len() <= i { at.push(Vec::new()); } at[i].push(*l); }
        all.extend(lat);
        sc.push(scans(&mut db, &mut kg, n, 0.1));
    }
    let by: Vec<String> = at.iter_mut().map(|v| { let mean = v.iter().sum::<f64>() / v.len() as f64; format!("{:.0}/{mean:.0}", med(v)) }).collect();
    let raw: Vec<String> = ms.iter().map(|x| format!("{x:.0}")).collect();
    all.sort_by(|x, y| x.total_cmp(y));
    println!("{} {sync} {n} first {first:.0}M/s burst med {:.1} ms mean {:.1} cpu {:.2} (w {:.2}) commit p50 {:.0} p90 {:.0} p99 {:.0} worst {:.1} ms scan {:.0}M/s | {}", env!("CARGO_PKG_NAME"), med(&mut ms), ms.iter().sum::<f64>() / ms.len() as f64, med(&mut cs), med(&mut ws), all[all.len() / 2], all[all.len() * 9 / 10], all[all.len() * 99 / 100], med(&mut worst), med(&mut sc), raw.join(" "));
    println!("   by commit, median/mean us: {}", by.join(" "));
}
/// What a store counted between two readings: the numbers of its `Debug` that moved.
fn moved(a: &str, b: &str) -> String {
    let (x, y): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let mut out = String::new();
    let mut name = "";
    for (i, l) in y.iter().enumerate() {
        let t = l.trim();
        if t.contains(':') { name = t.split(':').next().unwrap(); }
        if x.get(i) != Some(l) && t != "]," {
            let n = |s: &str| s.trim().trim_end_matches(',').rsplit(' ').next().unwrap().parse::<f64>().ok();
            if let (Some(p), Some(q)) = (x.get(i).and_then(|p| n(p)), n(l)) { out += &format!(" {name}{} {:+}", if t.contains(':') { String::new() } else { format!("@{i}") }, q - p); }
        }
    }
    out
}
/// Every key written over in random order, and then scans: how fast each stretch of them is.
fn after(dir: &Path, sync: &str, n: u64, pool: &[u8]) {
    let (mut vr, mut kg, upd) = (Rng(0x1A5), Rng(0x1A7), Perm::new(n, 0x0DD5));
    let mut db = laid(dir, sync, n, pool, &mut vr);
    let first = scans(&mut db, &mut kg, n, 0.1);
    let (mut lat, mut done, t) = (Vec::new(), 0u64, Instant::now());
    while done < n { let to = (done + 1000).min(n); batch(&mut db, (done..to).map(|i| upd.at(i)), &mut vr, pool, false, &mut lat); done = to; }
    let wrote = t.elapsed().as_secs_f64();
    let s0 = format!("{:#?}", db.stats());
    let (t, c) = (Instant::now(), cpu());
    key(kg.below(n - 100), &mut [0u8; 16]);
    { let mut b = [0u8; 16]; key(kg.below(n - 100), &mut b); db.scan(&b, 100, |_, _| ()).map_err(|e| e.to_string()).unwrap(); }
    let one = t.elapsed().as_secs_f64() * 1e3;
    let s1 = format!("{:#?}", db.stats());
    let (mut e, mut b, mut last, mut out, mut marks) = (0u64, [0u8; 16], (0.0f64, 0u64), String::new(), vec![300_000u64, 1_000_000, 3_000_000, 10_000_000, 30_000_000]);
    let (mut slice, mut reached) = (0.05f64, String::new());
    while last.0 < 4.0 {
        key(kg.below(n - 100), &mut b); db.scan(&b, 100, |_, v| e += (v.len() > 0) as u64).map_err(|e| e.to_string()).unwrap();
        let s = t.elapsed().as_secs_f64();
        while !marks.is_empty() && e >= marks[0] { reached += &format!(" {:.1}M at {:.0} ms", marks.remove(0) as f64 / 1e6, s * 1e3); }
        if s - last.0 >= slice { out += &format!(" {:.1}", (e - last.1) as f64 / (s - last.0) / 1e6); last = (s, e); if s > 0.5 { slice = 0.5; } }
    }
    println!("{} first scan {one:.1} ms:{}", env!("CARGO_PKG_NAME"), moved(&s0, &s1));
    println!("{} {sync} {n} first {first:.0}M/s rewrite {wrote:.2} s then M/s by 50 ms, by 500 ms from 0.5 s:{out} |{reached} | cpu {:.2} s of 4", env!("CARGO_PKG_NAME"), cpu() - c);
}
/// A handle's walk of the whole store after a burst of a hundredth of it: as a plain scan, under a snapshot taken after the
/// burst, and under one taken before another burst; each twice, in ms of the walking thread's time.
fn walks(dir: &Path, sync: &str, n: u64, pool: &[u8], reps: u32) {
    let (mut vr, mut kg, upd) = (Rng(0x1A5), Rng(0x1A7), Perm::new(n, 0x0DD5));
    let mut db = laid(dir, sync, n, pool, &mut vr);
    let _ = scans(&mut db, &mut kg, n, 0.1);
    let rd = db.reader().map_err(|e| e.to_string()).unwrap();
    let walk = |r: &k::Reader| -> f64 { let (m, mut e) = (mycpu(), 0u64); r.scan(b"", usize::MAX, |_, v| e += (v.len() > 0) as u64).map_err(|e| e.to_string()).unwrap(); assert_eq!(e, n); (mycpu() - m) * 1e3 };
    for _ in 0..3 { walk(&rd); }
    let (mut done, each, mut lat) = (0u64, n / 100, Vec::new());
    let mut burst = |db: &mut k::Db| { let want = done + each; while done < want { let to = (done + 1000).min(want); batch(db, (done..to).map(|i| upd.at(i % n)), &mut vr, pool, false, &mut lat); done = to; } };
    let names = ["plain", "plain again", "snapshot after", "again", "snapshot before", "again", "released", "again"];
    let mut ms: Vec<Vec<f64>> = vec![Vec::new(); names.len()];
    for _ in 0..reps {
        burst(&mut db); ms[0].push(walk(&rd)); ms[1].push(walk(&rd));
        burst(&mut db); rd.snapshot(); ms[2].push(walk(&rd)); ms[3].push(walk(&rd)); rd.release();
        burst(&mut db); let _ = walk(&rd); rd.snapshot(); burst(&mut db); ms[4].push(walk(&rd)); ms[5].push(walk(&rd)); rd.release();
        ms[6].push(walk(&rd)); ms[7].push(walk(&rd));
    }
    let said: Vec<String> = names.iter().zip(ms.iter_mut()).map(|(w, v)| format!("{w} {:.1}", med(v))).collect();
    println!("{} {sync} {n} walk, ms: {}", env!("CARGO_PKG_NAME"), said.join(" | "));
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (what, dir, sync) = (a[1].as_str(), Path::new(&a[2]), a[3].as_str());
    let n: u64 = a[4].parse().unwrap(); let ops: u64 = a.get(5).map_or(1_000_000, |s| s.parse().unwrap()); let reps: u32 = a.get(6).map_or(1, |s| s.parse().unwrap());
    let mut r = Rng(7); let pool: Vec<u8> = (0..(8usize << 20) + 100).map(|i| if i % 100 < 50 { b"the quick brown fox jumps over the lazy dog 0123456789 "[i % 55] } else { r.next() as u8 }).collect();
    let _ = std::fs::remove_dir_all(dir);
    if what == "burst" { bursts(dir, sync, n, &pool, reps); return; }
    if what == "walks" { walks(dir, sync, n, &pool, reps); return; }
    if what == "after" { for _ in 0..reps { after(dir, sync, n, &pool); } return; }
    if what == "lag" { for _ in 0..reps { let _ = std::fs::remove_dir_all(dir); lag(dir, sync, n, &pool); } return; }
    let mut db = k::Db::create(dir, opts(sync)).map_err(|e| e.to_string()).unwrap();
    let step = if what == "load" { 1 } else { 2 };
    let mut lat = Vec::new(); let (t, c, m) = (Instant::now(), cpu(), mycpu());
    load(&mut db, n, step, &pool, &mut lat);
    let (s, c, m) = (t.elapsed().as_secs_f64(), cpu() - c, mycpu() - m);
    lat.sort_by(|x, y| x.total_cmp(y));
    println!("{} load {n} {sync}: {:.0} ops/s, cpu {:.4} us/op (writer {:.4}), p50 {:.0} p99 {:.0} p999 {:.0} us", env!("CARGO_PKG_NAME"), n as f64 / s, c / n as f64 * 1e6, m / n as f64 * 1e6, lat[lat.len() / 2], lat[lat.len() * 99 / 100], lat[lat.len() * 999 / 1000]);
    let t = Instant::now(); db.flush().map_err(|e| e.to_string()).unwrap(); println!("   flush {:.4} s", t.elapsed().as_secs_f64());
    if what == "load" { return; }
    db.settle().map_err(|e| e.to_string()).unwrap();
    let rd = db.reader().map_err(|e| e.to_string()).unwrap();
    for odd in [1u64, 0] {
        for _ in 0..reps {
            let t = Instant::now(); let k0 = phase_keys(n, ops, odd); let tk = t.elapsed().as_secs_f64();
            let t = Instant::now(); let got = phase_gets(&rd, n, ops, odd); let s = t.elapsed().as_secs_f64();
            println!("   {} {:.1} ns a get ({:.1} of them the key's), {got} bytes {}", if odd == 1 { "absent" } else { "there" }, (s - tk) / ops as f64 * 1e9, tk / ops as f64 * 1e9, k0 & 1);
        }
    }
}
