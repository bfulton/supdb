//! Review, second reader: every public size of `Options` at its ends, in each
//! mode, a store written, read, sealed and reopened against a model. Each
//! configuration in a process of its own, so that a panic, an abort and a
//! hang are told apart.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use supdb::{Atomicity, Db, Options, SyncPolicy};

type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

fn step(x: &mut u64) -> u64 {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    *x
}

const KNOBS: [&str; 15] = [
    "seal_bytes",
    "l0_trigger",
    "seal_sync_every",
    "inline_bytes",
    "partition_bytes",
    "scan_readahead_bytes",
    "scan_cache_bytes",
    "shared_table_bytes",
    "shared_index_slots",
    "wal_hold_bytes",
    "memory_budget",
    "segment.block_size",
    "segment.write_piece",
    "segment.sync_ahead",
    "every_n",
];

const AT: [u64; 14] = [
    0,
    1,
    2,
    3,
    4095,
    4097,
    65_535,
    1 << 20,
    (1 << 31) - 1,
    u32::MAX as u64 - 1,
    u32::MAX as u64,
    1 << 32,
    i64::MAX as u64,
    u64::MAX,
];

const MODES: [&str; 6] = [
    "batch-always",
    "batch-every",
    "batch-explicit",
    "batch-unlogged",
    "write-unlogged",
    "write-unlogged-handles",
];

fn options(mode: &str, knob: &str, n: u64) -> Options {
    let mut o = Options {
        sync: match mode {
            "batch-always" => SyncPolicy::Always,
            "batch-every" => SyncPolicy::EveryN(3),
            "batch-explicit" => SyncPolicy::Explicit,
            _ => SyncPolicy::Unlogged,
        },
        atomicity: if mode.starts_with("write") {
            Atomicity::Write
        } else {
            Atomicity::Batch
        },
        ..Options::default()
    };
    let u = n as usize;
    match knob {
        "seal_bytes" => o.seal_bytes = u,
        "l0_trigger" => o.l0_trigger = u,
        "seal_sync_every" => o.seal_sync_every = u,
        "inline_bytes" => o.inline_bytes = u,
        "partition_bytes" => o.partition_bytes = Some(u),
        "scan_readahead_bytes" => o.scan_readahead_bytes = u,
        "scan_cache_bytes" => o.scan_cache_bytes = u,
        "shared_table_bytes" => o.shared_table_bytes = u,
        "shared_index_slots" => o.shared_index_slots = u,
        "wal_hold_bytes" => o.wal_hold_bytes = u,
        "memory_budget" => o.memory_budget = Some(n),
        "segment.block_size" => o.segment.block_size = u,
        "segment.write_piece" => o.segment.write_piece = u,
        "segment.sync_ahead" => o.segment.sync_ahead = n,
        "every_n" => o.sync = SyncPolicy::EveryN(n as u32),
        _ => panic!("no such knob {knob}"),
    }
    o
}

fn small(i: u64) -> Vec<u8> {
    match i % 96 {
        0 => Vec::new(),
        1 => vec![0],
        2 => vec![0xff; 17],
        3 => vec![0xff; 40],
        n if n < 20 => vec![b'a', n as u8],
        n => format!("k{n:07}").into_bytes(),
    }
}

fn holds(what: &str, r: &supdb::Reader, m: &Model) {
    for i in 0..96 {
        let k = small(i);
        let want = m.get(&k).cloned().unwrap_or_default();
        let mut got = Vec::new();
        r.read_all(&k, |v| got.push(v.to_vec())).unwrap();
        assert!(
            got == want,
            "{what}: read_all of {k:?}: {} values for {}",
            got.len(),
            want.len()
        );
    }
    let want: Vec<(Vec<u8>, Vec<u8>)> = m
        .iter()
        .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
        .collect();
    for _ in 0..2 {
        let mut got = Vec::new();
        r.scan(b"", usize::MAX, |k, v| got.push((k.to_vec(), v.to_vec())))
            .unwrap();
        assert!(
            got == want,
            "{what}: a scan gives {} pairs for {}",
            got.len(),
            want.len()
        );
    }
}

/// One configuration, named by the environment.
#[test]
fn zx_one() {
    let Ok(mode) = std::env::var("ZX_MODE") else {
        return;
    };
    let knob = std::env::var("ZX_KNOB").unwrap();
    let n: u64 = std::env::var("ZX_N").unwrap().parse().unwrap();
    let d = std::env::temp_dir().join(format!("zx-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let t = Instant::now();
    let mut db = match Db::create(&d, options(&mode, &knob, n)) {
        Ok(db) => db,
        Err(e) => {
            println!("ZX refused: {:?}: {e}", e.kind());
            return;
        }
    };
    let by_handles = mode.ends_with("handles");
    let mut m = Model::new();
    let mut x = 0x1234_5678_9ABC_DEF1u64 ^ n.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut i = 0u64;
    let mut hs: Vec<supdb::Reader> = Vec::new();
    for round in 0..5 {
        if by_handles && hs.is_empty() {
            hs = (0..2).map(|_| db.writer().unwrap()).collect();
        }
        for _ in 0..300 {
            i += 1;
            let k = small(step(&mut x));
            let len = [8usize, 100, 300, 5_000, 70_000][(step(&mut x) % 25).min(4) as usize];
            let len = if step(&mut x) % 40 == 0 {
                300_000
            } else {
                len.min(5_000)
            };
            let mut v = vec![i as u8; len];
            v[..8].copy_from_slice(&i.to_be_bytes());
            let what = step(&mut x) % 8;
            let h = if by_handles {
                hs.get((step(&mut x) % 3) as usize)
            } else {
                None
            };
            match h {
                None => match what {
                    0..=3 => db.put(&k, &v),
                    4..=6 => db.append(&k, &v),
                    _ => db.delete(&k),
                },
                Some(h) => {
                    let mut tries = 0;
                    while !match what {
                        0..=3 => h.put(&k, &v).unwrap(),
                        4..=6 => h.append(&k, &v).unwrap(),
                        _ => h.delete(&k).unwrap(),
                    } {
                        tries += 1;
                        assert!(tries < 200, "no room for a value of {len} in 200 commits");
                        db.commit().unwrap();
                    }
                }
            }
            match what {
                0..=3 => {
                    m.insert(k, vec![v]);
                }
                4..=6 => m.entry(k).or_default().push(v),
                _ => {
                    m.remove(&k);
                }
            }
            if i % 9 == 0 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        holds(&format!("round {round}"), &db.reader().unwrap(), &m);
        match round {
            1 => db.flush().unwrap(),
            2 => db.sync().unwrap(),
            3 => {
                hs.clear();
                db.close().unwrap();
                db = Db::open(&d, options(&mode, &knob, n)).unwrap();
                holds("reopened", &db.reader().unwrap(), &m);
            }
            _ => {}
        }
    }
    hs.clear();
    db.close().unwrap();
    let db = Db::open(&d, Options::default()).unwrap();
    holds("reopened with the defaults", &db.reader().unwrap(), &m);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let peak = s
        .lines()
        .find(|l| l.starts_with("VmHWM"))
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u64>()
        .unwrap()
        >> 10;
    println!(
        "ZX ok in {:.2} s, at most {peak} MiB",
        t.elapsed().as_secs_f64()
    );
}

/// Each knob at each of its ends in each mode, in a process of its own.
#[test]
fn zx_extremes() {
    let me = std::env::current_exe().unwrap();
    let only = std::env::var("ZX_ONLY").unwrap_or_default();
    let secs: u64 = std::env::var("ZX_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);
    let (mut ran, mut bad, mut refused) = (0, 0, 0);
    for mode in MODES {
        for knob in KNOBS {
            if !only.is_empty() && !format!("{mode} {knob}").contains(&only) {
                continue;
            }
            if knob == "every_n" && mode != "batch-every" {
                continue;
            }
            let mut line = Vec::new();
            for n in AT {
                let t = Instant::now();
                let mut c = std::process::Command::new(&me)
                    .args(["--exact", "zx_one", "--nocapture"])
                    .env("ZX_MODE", mode)
                    .env("ZX_KNOB", knob)
                    .env("ZX_N", n.to_string())
                    .env("RUST_BACKTRACE", "0")
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                let pid = c.id();
                let end = loop {
                    if let Some(s) = c.try_wait().unwrap() {
                        break Some(s);
                    }
                    if t.elapsed() > Duration::from_secs(secs) {
                        let _ = c.kill();
                        let _ = c.wait();
                        break None;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                };
                use std::io::Read;
                let (mut out, mut err) = (String::new(), String::new());
                let _ = c.stdout.take().unwrap().read_to_string(&mut out);
                let _ = c.stderr.take().unwrap().read_to_string(&mut err);
                let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("zx-{pid}")));
                ran += 1;
                let said = out
                    .lines()
                    .find_map(|l| l.split_once("ZX ").map(|(_, s)| s.to_string()))
                    .unwrap_or_default();
                match end {
                    Some(s) if s.success() => {
                        if said.starts_with("refused") {
                            refused += 1;
                            line.push(format!("{n}: {said}"));
                        } else if t.elapsed() > Duration::from_secs(5)
                            || said.contains("at most ")
                                && said
                                    .rsplit("at most ")
                                    .next()
                                    .unwrap()
                                    .trim_end_matches(" MiB")
                                    .parse::<u64>()
                                    .unwrap_or(0)
                                    > 300
                        {
                            line.push(format!("{n}: {said}"));
                        }
                    }
                    Some(s) => {
                        bad += 1;
                        let why: Vec<&str> = err
                            .lines()
                            .chain(out.lines())
                            .filter(|l| {
                                !l.trim().is_empty()
                                    && !l.starts_with("running")
                                    && !l.starts_with("test ")
                                    && !l.starts_with("note:")
                            })
                            .take(4)
                            .collect();
                        println!("ZX BAD {mode} {knob} {n}: {s}: {}", why.join(" / "));
                    }
                    None => {
                        bad += 1;
                        println!("ZX HANG {mode} {knob} {n}: past {secs} s");
                    }
                }
            }
            if !line.is_empty() {
                println!("ZX {mode} {knob}: {}", line.join("; "));
            }
        }
    }
    println!("ZX {ran} configurations, {refused} refused at the open, {bad} bad");
}
