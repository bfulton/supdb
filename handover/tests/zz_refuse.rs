//! Review probe: one store opened in one mode after another, ended every
//! way, and read against the prefix of its writes each end promised.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::path::Path;
use supdb::{Atomicity, Db, Options, SyncPolicy};

mod common;
mod cutfs;
use common::{kv, vf};
use cutfs::Mode;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
    fn of<T: Clone>(&mut self, v: &[T]) -> T {
        v[self.below(v.len() as u64) as usize].clone()
    }
}

#[derive(Clone, Debug)]
enum Op {
    Append(Vec<u8>, Vec<u8>),
    Put(Vec<u8>, Vec<u8>),
    Del(Vec<u8>),
}
type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

fn apply(m: &mut Model, op: &Op) {
    match op {
        Op::Append(k, v) => m.entry(k.clone()).or_default().push(v.clone()),
        Op::Put(k, v) => {
            m.insert(k.clone(), vec![v.clone()]);
        }
        Op::Del(k) => {
            m.remove(k);
        }
    }
}

fn contents(r: &supdb::Reader) -> Result<Model, String> {
    let mut m = Model::new();
    r.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| m.entry(k.to_vec()).or_default().push(v.to_vec())),
    )
    .map_err(|e| format!("a scan: {e}"))?;
    for (k, want) in &m {
        let mut got = Vec::new();
        r.read_all(k, vf(&mut |v| got.push(v.to_vec())))
            .map_err(|e| format!("a read: {e}"))?;
        if &got != want {
            return Err(format!(
                "{}: a read gives {} values, the scan {}",
                String::from_utf8_lossy(k),
                got.len(),
                want.len()
            ));
        }
    }
    Ok(m)
}

struct Hist {
    units: Vec<Vec<Op>>,
    /// Units a process's death may not take, and a power cut may not.
    kill: usize,
    power: usize,
}

impl Hist {
    fn model(&self, n: usize) -> Model {
        let mut m = Model::new();
        for u in &self.units[..n] {
            for op in u {
                apply(&mut m, op);
            }
        }
        m
    }
}

fn cipher(n: u8) -> supdb::StoreCipher {
    supdb::StoreCipher::new(common::Gcm::new(&[n; 32]), common::Gcm::new).key_id(u64::from(n))
}

fn draw(rng: &mut Rng, one_file: bool, sealed: u8) -> Options {
    let sync = match rng.below(7) {
        0 => SyncPolicy::Always,
        1 => SyncPolicy::EveryN(3),
        2 => SyncPolicy::EveryN(1000),
        3 | 4 => SyncPolicy::Explicit,
        _ => SyncPolicy::Unlogged,
    };
    let atomicity = if sync == SyncPolicy::Unlogged && !rng.one_in(3) {
        Atomicity::Write
    } else {
        Atomicity::Batch
    };
    let mut o = Options {
        sync,
        atomicity,
        one_file,
        held_runs_whole: !rng.one_in(3),
        partition_on_flush: !rng.one_in(3),
        seal_bytes: rng.of(&[4usize << 10, 16 << 10, 64 << 10, 1 << 20, 32 << 20]),
        wal_hold_bytes: rng.of(&[64usize << 20, 64 << 20, 8 << 20, 2 << 10, 0]),
        direct_ingest: !rng.one_in(6),
        direct_puts: !rng.one_in(4),
        run_spare: !rng.one_in(4),
        memory_budget: Some(common::ROOM),
        ..common::defaults()
    };
    if sealed != 0 {
        o.encryption = supdb::Encryption::Cipher(cipher(sealed));
    }
    o.segment.write_piece = rng.of(&[4usize << 10, 4 << 10, 16 << 10, 1 << 20]);
    if rng.one_in(4) {
        o.upkeep = supdb::Upkeep::Inline;
    }
    o
}

fn mode_of(o: &Options) -> String {
    format!(
        "{:?}/{:?} held {} pof {} seal {} hold {} direct {} puts {} spare {} piece {} {:?}",
        o.sync,
        o.atomicity,
        o.held_runs_whole,
        o.partition_on_flush,
        o.seal_bytes,
        o.wal_hold_bytes,
        o.direct_ingest,
        o.direct_puts,
        o.run_spare,
        o.segment.write_piece,
        o.upkeep
    )
}

static STATS: [std::sync::atomic::AtomicU64; 10] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 10];

fn stat(i: usize, n: u64) {
    STATS[i].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

fn seed(seed: u64, loud: bool) -> Result<(), String> {
    let mut rng = Rng(seed.wrapping_mul(0x9876_5432_1357_9bdf) ^ 41);
    let d = common::scratch(&format!("refuse-{seed}"));
    let one_file = rng.one_in(8);
    let sealed = if rng.one_in(4) { 7 } else { 0 };
    let s = cutfs::watch(&[&d]);
    let mut trail: Vec<String> = Vec::new();
    let r = run(&mut rng, &d, &s, (one_file, sealed), &mut trail);
    drop(s);
    if r.is_ok() {
        let _ = std::fs::remove_dir_all(&d);
    }
    if loud || r.is_err() {
        for t in &trail {
            println!("  {t}");
        }
    }
    r.map_err(|e| format!("seed {seed}: {e}"))
}

fn arm(rng: &mut Rng, s: &cutfs::Session) -> (bool, String) {
    let kind = rng.below(6);
    let near = if rng.one_in(2) { 20 } else { 200 };
    let long = rng.below(near);
    let mut at = long;
    let many = if rng.one_in(2) { 3 } else { 60 };
    let mut len = 1 + rng.below(many);
    if kind == 5 {
        s.fail_writeback(Box::new(move |w, _| {
            if !w.contains("write") || len == 0 {
                return false;
            }
            if at > 0 {
                at -= 1;
                return false;
            }
            len -= 1;
            true
        }));
        return (true, format!("writeback fails after {long}"));
    }
    if kind == 1 {
        len = 1;
        at = rng.below(30);
    }
    let what = format!("kind {kind} after {at} for {len}");
    let mut dice = Rng(rng.next());
    s.fault(Box::new(move |w: &str, _: &Path| {
        let write = w.contains("write") && w != "writeback";
        let hit = match kind {
            0 | 3 => write,
            1 => w == "fsync" || w == "fdatasync",
            2 => write || ["rename", "link", "create", "mkdir", "fallocate"].contains(&w),
            _ => write && dice.one_in(9),
        };
        if !hit || len == 0 {
            return None;
        }
        if at > 0 {
            at -= 1;
            return None;
        }
        len -= 1;
        Some(if kind == 1 { libc::EIO } else { libc::ENOSPC })
    }));
    (kind == 1, what)
}

fn kept(e: &supdb::Error) -> bool {
    e.kind() == supdb::ErrorKind::Kept
}

fn run(
    rng: &mut Rng,
    d: &Path,
    s: &cutfs::Session,
    (one_file, sealed): (bool, u8),
    trail: &mut Vec<String>,
) -> Result<(), String> {
    let mut h = Hist {
        units: Vec::new(),
        kill: 0,
        power: 0,
    };
    let mut extra: Option<Vec<Op>> = None;
    let (mut top, mut n_val) = (0u64, 0u64);
    // Pages a failed sync lost and no restore has laid since.
    let mut lossy = false;
    for life in 0..2 + rng.below(4) {
        let mut o = draw(rng, one_file, sealed);
        o.atomicity = Atomicity::Batch;
        trail.push(format!(
            "life {life}: {} one {one_file} sealed {sealed}",
            mode_of(&o)
        ));
        let opened = if life > 0 {
            Db::open(d, o.clone()).or_else(|e| {
                stat(7, 1);
                trail.push(format!("  the first open: {e}"));
                Db::open(d, o.clone())
            })
        } else {
            Db::create(d, o.clone())
        };
        let mut db = opened.map_err(|e| format!("life {life}: open: {e}"))?;
        if life > 0 {
            let got = contents(&db).map_err(|e| format!("life {life}: {e}"))?;
            let n = h.units.len();
            let mut p = (h.kill.min(n)..=n).rev().find(|&p| h.model(p) == got);
            if let (None, Some(x)) = (p, &extra) {
                let mut m = h.model(n);
                x.iter().for_each(|op| apply(&mut m, op));
                if m == got {
                    h.units.push(x.clone());
                    p = Some(n + 1);
                    stat(6, 1);
                }
            }
            let Some(p) = p else {
                let any = (0..=n).rev().find(|&p| h.model(p) == got);
                let last = h.model(n);
                let odd: Vec<String> = last
                    .iter()
                    .filter(|(k, v)| got.get(*k) != Some(v))
                    .take(6)
                    .map(|(k, v)| {
                        format!(
                            "{}: {} for {}",
                            String::from_utf8_lossy(k),
                            got.get(k).map_or(0, |g| g.len()),
                            v.len()
                        )
                    })
                    .collect();
                let more: Vec<String> = got
                    .keys()
                    .filter(|k| !last.contains_key(*k))
                    .take(6)
                    .map(|k| String::from_utf8_lossy(k).into_owned())
                    .collect();
                return Err(format!("life {life}: the store holds {any:?} units, promised {} of {n}; off {odd:?}; more {more:?}", h.kill));
            };
            trail.push(format!(
                "  found {p} of {} (at least {})",
                h.units.len(),
                h.kill
            ));
            h.units.truncate(p);
            h.kill = p;
            h.power = p;
        }
        extra = None;
        let logged = matches!(o.sync, SyncPolicy::Always | SyncPolicy::EveryN(_));
        let faulty = !rng.one_in(5);
        let mut syncs = false;
        if faulty {
            let what;
            (syncs, what) = arm(rng, s);
            lossy |= syncs;
            trail.push(format!("  {what}"));
        }
        let before = s.faults();
        let mut lost: Option<String> = None;
        let mut staged: Vec<Op> = Vec::new();
        let steps = 10 + rng.below(90);
        let ordered = rng.one_in(2);
        for _ in 0..steps {
            for _ in 0..1 + rng.below(12) {
                n_val += 1;
                let len = match rng.below(10) {
                    0 => 0,
                    1 => 300 + rng.below(3000),
                    2..=6 => 200,
                    _ => 1 + rng.below(60),
                } as usize;
                let mut v = format!("{n_val:08}").into_bytes();
                v.resize(len.max(8), b'v');
                let old = format!("k{:04}", rng.below(40)).into_bytes();
                let what = if ordered && !rng.one_in(40) {
                    0
                } else {
                    rng.below(10)
                };
                let op = match what {
                    0..=5 => {
                        top += 1 + rng.below(3);
                        let k = format!("z{top:08}").into_bytes();
                        if rng.one_in(4) {
                            Op::Put(k, v)
                        } else {
                            Op::Append(k, v)
                        }
                    }
                    6 | 7 => Op::Put(old, v),
                    8 => Op::Append(old, v),
                    _ => Op::Del(old),
                };
                match &op {
                    Op::Append(k, v) => db.append(k, v),
                    Op::Put(k, v) => db.put(k, v),
                    Op::Del(k) => db.delete(k),
                }
                staged.push(op);
            }
            let n = h.units.len();
            let mut failed = None;
            match db.commit() {
                Ok(()) => {
                    if let Some(l) = &lost {
                        return Err(format!("life {life}: a commit answers Ok behind {l}"));
                    }
                    h.units.push(std::mem::take(&mut staged));
                    let n = n + 1;
                    match o.sync {
                        SyncPolicy::Always => (h.kill, h.power) = (n, n),
                        SyncPolicy::EveryN(k) => {
                            h.kill = n;
                            h.power = h.power.max(n.saturating_sub(k as usize - 1));
                        }
                        _ => {}
                    }
                    let what = rng.below(20);
                    let r = match what {
                        0 | 1 => Some(("sync", db.sync())),
                        2 => Some(("flush", db.flush())),
                        3 => Some(("seal", db.seal())),
                        4 => Some(("settle", db.settle())),
                        _ => None,
                    };
                    match r {
                        Some((_, Ok(()))) if what < 3 => (h.kill, h.power) = (n, n),
                        Some((w, Err(e))) => failed = Some((w, e)),
                        _ => {}
                    }
                }
                Err(e) => failed = Some(("commit", e)),
            }
            let Some((w, e)) = failed else { continue };
            if !faulty {
                return Err(format!("life {life}: {w} with no fault: {e}"));
            }
            let batch = std::mem::take(&mut staged);
            // Kept, or answered once.
            let again = db.commit();
            let holds = again.as_ref().err().is_some_and(kept);
            if lost.is_none() {
                trail.push(format!(
                    "  {w} of {}: {:?} {e}; again {:?}",
                    h.units.len(),
                    e.kind(),
                    again.as_ref().err().map(|e| e.kind())
                ));
            }
            if holds {
                if w == "commit" && lost.is_none() && !batch.is_empty() {
                    extra = Some(batch);
                }
                if lost.is_none() {
                    stat(3, 1);
                }
                lost.get_or_insert(format!("{w}: {e}"));
            } else {
                if let Some(l) = &lost {
                    return Err(format!("life {life}: {again:?} behind {l}"));
                }
                stat(4, 1);
            }
            // What the process reads is what was committed.
            let got = contents(&db).map_err(|e| format!("life {life}: after a failure: {e}"))?;
            if got != h.model(h.units.len()) {
                return Err(format!(
                    "life {life}: the writer reads another store after {w}: {e}"
                ));
            }
            if holds && rng.one_in(2) {
                break;
            }
        }
        let fired = s.faults() > before;
        stat(0, 1);
        stat(1, u64::from(fired));
        stat(2, u64::from(lost.is_some()));
        let n = h.units.len();
        let end = rng.below(6);
        // Begun again over the files as they lie, or cut.
        let cut = end > 2 || rng.one_in(2);
        match end {
            0 => {
                let r = db.close();
                trail.push(format!(
                    "  close at {n}: {:?}",
                    r.as_ref().err().map(|e| e.to_string())
                ));
                match r {
                    Ok(()) => {
                        if let Some(l) = &lost {
                            return Err(format!("life {life}: a close answers Ok behind {l}"));
                        }
                        (h.kill, h.power) = (n, n);
                    }
                    Err(e) if !faulty => return Err(format!("life {life}: close: {e}")),
                    Err(_) => {}
                }
            }
            1 | 2 => {
                drop(db);
                trail.push(format!("  drop at {n}"));
                if o.sync == SyncPolicy::Explicit && !faulty {
                    h.kill = n;
                }
            }
            _ => {
                s.cut_now();
                drop(db);
                trail.push(format!("  an end at {n}"));
            }
        }
        if logged {
            // What a device lost at a failed sync is no process's death.
            h.kill = if syncs { h.power } else { n };
        }
        s.fault(Box::new(|_, _| None));
        s.fail_writeback(Box::new(|_, _| false));
        if !cut {
            trail.push("  the files as they lie".into());
        } else if !lossy && rng.one_in(2) {
            trail.push("  a kill".into());
            s.kill();
        } else {
            let mode = match rng.below(3) {
                0 => Mode::Drop,
                1 => Mode::Tear(rng.next()),
                _ => Mode::TearSlot(rng.next()),
            };
            trail.push(format!("  power cut {mode:?}, durable {}", h.power));
            s.restore(mode);
            lossy = false;
            h.kill = h.power;
        }
    }
    Ok(())
}

fn range_of(var: &str, or: &str) -> (u64, u64) {
    let range = std::env::var(var).unwrap_or_else(|_| or.into());
    let (a, b) = range.split_once("..").unwrap();
    (a.parse().unwrap(), b.parse().unwrap())
}

fn over(
    (a, b): (u64, u64),
    secs: u64,
    threads: usize,
    f: impl Fn(u64, bool) -> Result<(), String> + Sync + std::panic::RefUnwindSafe,
) {
    let loud = std::env::var("ZZ_LOUD").is_ok();
    let t0 = std::time::Instant::now();
    let next = std::sync::atomic::AtomicU64::new(a);
    let bad = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|t| {
        for _ in 0..threads {
            t.spawn(|| loop {
                if t0.elapsed().as_secs() > secs {
                    break;
                }
                let n = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if n >= b {
                    break;
                }
                let r = std::panic::catch_unwind(|| f(n, loud));
                let e = match r {
                    Ok(Ok(())) => continue,
                    Ok(Err(e)) => e,
                    Err(_) => format!("seed {n}: a panic"),
                };
                println!("FAILED {e}");
                bad.lock().unwrap().push(e);
            });
        }
    });
    let bad = bad.into_inner().unwrap();
    println!(
        "{} seeds failed, up to seed {}, in {:?}",
        bad.len(),
        next.load(std::sync::atomic::Ordering::Relaxed),
        t0.elapsed()
    );
    assert!(bad.is_empty());
}

#[test]
fn a_refused() {
    over(range_of("ZZ_REFUSED", "0..1000000"), 400, 3, seed);
    let n: Vec<u64> = STATS
        .iter()
        .map(|s| s.load(std::sync::atomic::Ordering::Relaxed))
        .collect();
    println!(
        "lives {}, faulted {}, kept {} ({}), told once {}, unknown batch there {}, second opens {}",
        n[0], n[1], n[2], n[3], n[4], n[6], n[7]
    );
}
