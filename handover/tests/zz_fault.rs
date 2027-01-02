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

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// A store v0.1.0 wrote copied to `d`: its key's byte, its history and how
/// much of that had returned.
fn old_store(d: &Path, name: &str) -> (u8, Hist) {
    let from = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/v0.1.0")
        .join(name);
    for f in std::fs::read_dir(from.join("store")).unwrap() {
        let f = f.unwrap();
        std::fs::copy(f.path(), d.join(f.file_name())).unwrap();
    }
    let text = std::fs::read_to_string(from.join("expected.txt")).unwrap();
    let mut n = 0;
    let mut units = vec![Vec::new()];
    let mut acked = 1;
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let w: Vec<&str> = line.split(' ').collect();
        match w[0] {
            "cipher" => n = w[1].parse().unwrap(),
            "key" => {
                for v in &w[2..] {
                    units[0].push(Op::Append(unhex(w[1]), unhex(v)));
                }
            }
            "batch" => {
                if w[2] == "acked" {
                    acked += 1;
                }
                units.push(
                    w[3..]
                        .iter()
                        .map(|p| {
                            let (k, v) = p.split_once('=').unwrap();
                            Op::Append(unhex(k), unhex(v))
                        })
                        .collect(),
                );
            }
            s => panic!("a line of {s}"),
        }
    }
    let h = Hist {
        units,
        kill: acked,
        power: acked,
    };
    (n, h)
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

fn seed(seed: u64, loud: bool) -> Result<(), String> {
    let mut rng = Rng(seed.wrapping_mul(0x1234_5678_9abc_def1) ^ 77);
    let d = common::scratch(&format!("hop-{seed}"));
    let mut one_file = rng.one_in(8);
    let mut sealed = if rng.one_in(3) { 7 } else { 0 };
    let mut old = None;
    if rng.one_in(5) {
        one_file = rng.one_in(2);
        let name = match (one_file, rng.one_in(2)) {
            (false, false) => "files-clear",
            (false, true) => "files-cipher",
            (true, false) => "onefile-clear",
            (true, true) => "onefile-cipher",
        };
        let (n, h) = old_store(&d, name);
        sealed = n;
        old = Some(h);
    }
    let s = cutfs::watch(&[&d]);
    let mut trail: Vec<String> = Vec::new();
    let r = run(&mut rng, &d, &s, (one_file, sealed), old, &mut trail);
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

fn run(
    rng: &mut Rng,
    d: &Path,
    s: &cutfs::Session,
    (one_file, sealed): (bool, u8),
    old: Option<Hist>,
    trail: &mut Vec<String>,
) -> Result<(), String> {
    let mut made = old.is_some();
    let mut h = old.unwrap_or(Hist {
        units: Vec::new(),
        kill: 0,
        power: 0,
    });
    let mut top = 0u64;
    let lives = 3 + rng.below(5);
    let mut n_val = 0u64;
    for life in 0..lives {
        let o = draw(rng, one_file, sealed);
        trail.push(format!(
            "life {life}: {} one {one_file} sealed {sealed}",
            mode_of(&o)
        ));
        // A cut in the open itself, now and then.
        if made && rng.one_in(6) {
            s.cut_at(s.steps() + 1 + rng.below(12));
        } else if made && rng.one_in(2) {
            s.cut_at(s.steps() + 1 + rng.below(200));
        }
        let opened = if made {
            Db::open(d, o.clone())
        } else {
            Db::create(d, o.clone())
        };
        let mut db = match opened {
            Ok(db) => db,
            Err(e) => {
                let names: Vec<String> = std::fs::read_dir(d)
                    .unwrap()
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                return Err(format!("life {life}: open: {e}; {names:?}"));
            }
        };
        if made {
            // The writer's read, which settles nothing of the store's.
            let got = contents(&db).map_err(|e| format!("life {life}: {e}"))?;
            let p = (h.kill.min(h.units.len())..=h.units.len())
                .rev()
                .find(|&p| h.model(p) == got);
            let Some(p) = p else {
                let any = (0..h.units.len()).rev().find(|&p| h.model(p) == got);
                let last = h.model(h.units.len());
                let miss: Vec<String> = last
                    .iter()
                    .filter(|(k, v)| got.get(*k) != Some(v))
                    .take(6)
                    .map(|(k, v)| {
                        format!(
                            "{}: {} values for {}",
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
                return Err(format!(
                    "life {life}: the store holds {any:?} units, promised {} of {}; off {miss:?}; more {more:?}",
                    h.kill,
                    h.units.len()
                ));
            };
            trail.push(format!(
                "  found {p} of {} (at least {})",
                h.units.len(),
                h.kill
            ));
            h.units.truncate(p);
            if !s.taken() {
                h.kill = p;
                h.power = p;
            } else {
                // The open had not returned at the cut: what it found stands
                // no better than it did.
                h.kill = p;
            }
        }
        if !made && rng.one_in(2) {
            s.cut_at(s.steps() + 1 + rng.below(200));
        }
        made = true;
        let by_write = o.atomicity == Atomicity::Write;
        let logged = !matches!(o.sync, SyncPolicy::Explicit | SyncPolicy::Unlogged);
        let mut staged: Vec<Op> = Vec::new();
        let steps = 5 + rng.below(90);
        let handle = (by_write && rng.one_in(2)).then(|| db.writer());
        let handle = match handle {
            Some(Ok(h)) => Some(h),
            Some(Err(e)) => return Err(format!("life {life}: writer: {e}")),
            None => None,
        };
        let snap = rng.one_in(3).then(|| db.reader().unwrap());
        let mut snap_model: Option<Model> = None;
        let commit = |db: &mut Db, h: &mut Hist, staged: &mut Vec<Op>| -> Result<(), String> {
            let r = db.commit();
            if let Err(e) = r {
                return Err(format!("life {life}: commit: {e}"));
            }
            if !by_write && !staged.is_empty() {
                h.units.push(std::mem::take(staged));
            }
            if !s.taken() {
                let n = h.units.len();
                match o.sync {
                    SyncPolicy::Always => {
                        h.kill = n;
                        h.power = n;
                    }
                    SyncPolicy::EveryN(k) => {
                        h.kill = n;
                        h.power = h.power.max(n.saturating_sub(k as usize - 1));
                    }
                    _ => {}
                }
            }
            Ok(())
        };
        for _ in 0..steps {
            let what = rng.below(100);
            let len = match rng.below(10) {
                0 => 0,
                1 => 300 + rng.below(3000),
                2..=4 => 200,
                _ => 1 + rng.below(60),
            } as usize;
            n_val += 1;
            let mut v = format!("{n_val:08}").into_bytes();
            v.resize(len.max(8), b'v');
            let old = format!("k{:04}", rng.below(40)).into_bytes();
            let op = match what {
                0..=44 => {
                    top += 1 + rng.below(3);
                    let k = format!("z{top:08}").into_bytes();
                    Some(if rng.one_in(4) {
                        Op::Put(k, v)
                    } else {
                        Op::Append(k, v)
                    })
                }
                45..=56 => Some(Op::Put(old, v)),
                57..=66 => Some(Op::Append(old, v)),
                67..=74 => Some(Op::Del(old)),
                75..=78 if top > 0 => {
                    let k = format!("z{:08}", 1 + rng.below(top)).into_bytes();
                    Some(if rng.one_in(2) {
                        Op::Del(k)
                    } else {
                        Op::Put(k, v)
                    })
                }
                _ => None,
            };
            if let Some(op) = op {
                let through = handle.is_some() && rng.one_in(3);
                if through {
                    let w = handle.as_ref().unwrap();
                    let mut tries = 0;
                    loop {
                        let took = match &op {
                            Op::Append(k, v) => w.append(k, v),
                            Op::Put(k, v) => w.put(k, v),
                            Op::Del(k) => w.delete(k),
                        };
                        match took {
                            Ok(true) => break,
                            Ok(false) => {
                                tries += 1;
                                if tries > 50 {
                                    return Err(format!("life {life}: a handle refused 50 times"));
                                }
                                commit(&mut db, &mut h, &mut staged)?;
                            }
                            Err(e) => return Err(format!("life {life}: a handle's write: {e}")),
                        }
                    }
                } else {
                    match &op {
                        Op::Append(k, v) => db.append(k, v),
                        Op::Put(k, v) => db.put(k, v),
                        Op::Del(k) => db.delete(k),
                    }
                }
                if by_write {
                    h.units.push(vec![op]);
                } else {
                    staged.push(op);
                }
                if rng.one_in(2) {
                    commit(&mut db, &mut h, &mut staged)?;
                }
                continue;
            }
            let all = |h: &mut Hist, staged: &mut Vec<Op>| {
                if !by_write && !staged.is_empty() {
                    h.units.push(std::mem::take(staged));
                }
                if !s.taken() {
                    h.kill = h.units.len();
                    h.power = h.units.len();
                }
            };
            match what {
                79..=82 => {
                    db.sync().map_err(|e| format!("life {life}: sync: {e}"))?;
                    all(&mut h, &mut staged);
                }
                83..=84 => {
                    db.flush().map_err(|e| format!("life {life}: flush: {e}"))?;
                    all(&mut h, &mut staged);
                }
                85..=87 => {
                    db.seal().map_err(|e| format!("life {life}: seal: {e}"))?;
                    if !by_write && !staged.is_empty() {
                        h.units.push(std::mem::take(&mut staged));
                    }
                }
                88 => {
                    db.settle()
                        .map_err(|e| format!("life {life}: settle: {e}"))?;
                }
                89..=90 => {
                    db.rollback()
                        .map_err(|e| format!("life {life}: rollback: {e}"))?;
                    staged.clear();
                }
                91..=93 => {
                    let r = db.reader().unwrap();
                    let got = contents(&r).map_err(|e| format!("life {life}: {e}"))?;
                    if got != h.model(h.units.len()) {
                        return Err(format!("life {life}: a handle reads another store"));
                    }
                }
                94..=95 => {
                    if let (Some(r), None) = (&snap, &snap_model) {
                        r.snapshot();
                        snap_model = Some(h.model(h.units.len()));
                    }
                }
                96..=97 => {
                    if let (Some(r), Some(m)) = (&snap, &snap_model) {
                        let got = contents(r).map_err(|e| format!("life {life}: snapshot: {e}"))?;
                        if &got != m {
                            return Err(format!("life {life}: a snapshot moved"));
                        }
                    }
                }
                _ => {
                    if let Some(r) = &snap {
                        r.release();
                        snap_model = None;
                    }
                }
            }
        }
        // What is staged is nobody's at the end but a commit's.
        if rng.one_in(2) {
            commit(&mut db, &mut h, &mut staged)?;
        }
        let pending = !staged.is_empty();
        drop((snap, handle));
        let end = if s.taken() {
            3 + rng.below(2)
        } else {
            rng.below(6)
        };
        match end {
            0 => {
                db.close().map_err(|e| format!("life {life}: close: {e}"))?;
                if pending {
                    h.units.push(std::mem::take(&mut staged));
                }
                trail.push(format!("  close at {}", h.units.len()));
                if !s.taken() {
                    h.kill = h.units.len();
                    h.power = h.units.len();
                    // The cut, if it is armed still, comes no more.
                    if rng.one_in(3) {
                        s.cut_now();
                        s.restore(Mode::Drop);
                    } else {
                        s.cut_now();
                        s.kill();
                    }
                } else {
                    power(rng, s, &mut h, trail);
                }
            }
            1 | 2 => {
                drop(db);
                trail.push(format!("  drop at {}", h.units.len()));
                let taken = s.taken();
                if !taken {
                    if logged || o.sync == SyncPolicy::Explicit {
                        h.kill = h.units.len();
                    }
                    if rng.one_in(3) {
                        power(rng, s, &mut h, trail);
                    } else {
                        s.cut_now();
                        s.kill();
                    }
                } else {
                    power(rng, s, &mut h, trail);
                }
            }
            3 => {
                s.cut_now();
                drop(db);
                trail.push(format!("  kill at {} ({:?})", h.units.len(), s.cut_step()));
                s.kill();
            }
            _ => {
                s.cut_now();
                drop(db);
                power(rng, s, &mut h, trail);
            }
        }
        if pending && !staged.is_empty() {
            // Whether the last batch went with the end is nobody's promise
            // but that it is whole: a drop commits none.
            staged.clear();
        }
    }
    Ok(())
}

fn power(rng: &mut Rng, s: &cutfs::Session, h: &mut Hist, trail: &mut Vec<String>) {
    s.cut_now();
    let mode = match rng.below(3) {
        0 => Mode::Drop,
        1 => Mode::Tear(rng.next()),
        _ => Mode::TearSlot(rng.next()),
    };
    trail.push(format!(
        "  power cut {mode:?} at {} ({:?}), durable {}",
        h.units.len(),
        s.cut_step(),
        h.power
    ));
    s.restore(mode);
    h.kill = h.power;
}

// ---- Handles writing beside the writer, and what a crash leaves of them.

#[derive(Clone, Debug)]
enum Kind {
    Unique,
    Counter(u64),
    Shared,
    List,
    Victim,
    Refused,
    /// A write of the `Db`'s in a life whose device refused something: it may
    /// be there or not.
    Unsure,
}

#[derive(Clone, Debug)]
struct Did {
    who: usize,
    kind: Kind,
    key: Vec<u8>,
    val: Vec<u8>,
    begin: u64,
    end: u64,
}

fn show(d: &Did) -> String {
    format!(
        "{} {:?} {} [{}..{}]",
        d.who,
        d.kind,
        String::from_utf8_lossy(&d.key),
        d.begin,
        d.end
    )
}

fn value(rng: &mut Rng, token: &str) -> Vec<u8> {
    let mut v = format!("{token}|").into_bytes();
    let n = match rng.below(12) {
        0 => 300 + rng.below(2000),
        1..=4 => 200,
        _ => rng.below(50),
    } as usize;
    v.resize(v.len() + n, b'.');
    v
}

/// One thread's writes: through a handle, or the `Db` itself by `own`.
#[allow(clippy::too_many_arguments)]
fn next_op(
    rng: &mut Rng,
    life: u64,
    who: usize,
    i: u64,
    count: &mut u64,
    victims: &mut Vec<Vec<u8>>,
) -> (Kind, Vec<u8>, Vec<u8>) {
    let tok = format!("{life}.{who}.{i}");
    let val = value(rng, &tok);
    match rng.below(10) {
        0..=4 => {
            let h = (i.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) & 0xffff;
            (
                Kind::Unique,
                format!("u{h:05}-{life}-{who}-{i:06}").into_bytes(),
                val,
            )
        }
        5 | 6 => {
            *count += 1;
            let mut v = format!("{count:08}|").into_bytes();
            v.extend_from_slice(&val);
            (
                Kind::Counter(*count),
                format!("c-{life}-{who}").into_bytes(),
                v,
            )
        }
        7 => (Kind::Shared, format!("s-{life}").into_bytes(), val),
        8 => (Kind::List, format!("a-{life}-{}", i % 3).into_bytes(), val),
        _ => match victims.pop() {
            Some(k) => (Kind::Victim, k, Vec::new()),
            None => (
                Kind::Unique,
                format!("w-{life}-{who}-{i:06}").into_bytes(),
                val,
            ),
        },
    }
}

static STATS: [std::sync::atomic::AtomicU64; 8] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 8];

fn stat(i: usize, n: u64) {
    STATS[i].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

fn settle_fates(
    dids: &[Did],
    got: &Model,
    base: &Model,
    promised: u64,
    closed: bool,
) -> Result<Model, String> {
    let mut alive: Vec<&Did> = Vec::new();
    let mut lost: Vec<&Did> = Vec::new();
    let mut touched: std::collections::BTreeSet<Vec<u8>> = Default::default();
    let mut shared: BTreeMap<&[u8], Vec<&Did>> = BTreeMap::new();
    let mut lists: BTreeMap<&[u8], Vec<&Did>> = BTreeMap::new();
    for d in dids {
        touched.insert(d.key.clone());
        let at = got.get(&d.key);
        match &d.kind {
            Kind::Unsure => {}
            Kind::Refused => {
                if let Some(vs) = at {
                    if vs.contains(&d.val) {
                        return Err(format!("a refused write is in the store: {}", show(d)));
                    }
                }
            }
            Kind::Unique => match at {
                None => lost.push(d),
                Some(v) if v.len() == 1 && v[0] == d.val => alive.push(d),
                Some(v) => return Err(format!("{}: {} values, not its own", show(d), v.len())),
            },
            Kind::Counter(j) => {
                let now = match at {
                    None => 0,
                    Some(v) if v.len() == 1 => std::str::from_utf8(&v[0][..8])
                        .unwrap()
                        .parse::<u64>()
                        .unwrap(),
                    Some(v) => return Err(format!("{}: a counter of {} values", show(d), v.len())),
                };
                if now == *j && at.unwrap()[0] != d.val {
                    return Err(format!("{}: a torn counter", show(d)));
                }
                if *j <= now {
                    alive.push(d)
                } else {
                    lost.push(d)
                }
            }
            Kind::Shared => shared.entry(&d.key).or_default().push(d),
            Kind::List => lists.entry(&d.key).or_default().push(d),
            Kind::Victim => {
                if at.is_some() {
                    lost.push(d)
                } else {
                    alive.push(d)
                }
            }
        }
    }
    for (k, ds) in shared {
        match got.get(k) {
            None => lost.extend(ds),
            Some(v) if v.len() == 1 => {
                let Some(x) = ds.iter().find(|d| d.val == v[0]) else {
                    return Err(format!(
                        "{}: a value nobody put",
                        String::from_utf8_lossy(k)
                    ));
                };
                alive.push(x);
                for d in &ds {
                    if d.begin > x.end {
                        lost.push(d);
                    }
                }
            }
            Some(v) => {
                return Err(format!(
                    "{}: {} values of a put key",
                    String::from_utf8_lossy(k),
                    v.len()
                ))
            }
        }
    }
    for (k, ds) in lists {
        let none = Vec::new();
        let vs = got.get(k).unwrap_or(&none);
        let mut seq: Vec<&Did> = Vec::new();
        for v in vs {
            let Some(d) = ds.iter().find(|d| d.val == *v) else {
                return Err(format!(
                    "{}: a value nobody appended",
                    String::from_utf8_lossy(k)
                ));
            };
            if seq.iter().any(|s| s.begin == d.begin) {
                return Err(format!("{}: a value twice", show(d)));
            }
            seq.push(d);
        }
        for (i, a) in seq.iter().enumerate() {
            if let Some(b) = seq[i + 1..].iter().find(|b| b.end < a.begin) {
                return Err(format!("{} reads behind {}", show(b), show(a)));
            }
        }
        for d in &ds {
            if seq.iter().any(|s| s.begin == d.begin) {
                alive.push(d)
            } else {
                lost.push(d)
            }
        }
    }
    stat(0, 1);
    stat(1, u64::from(!lost.is_empty() && !alive.is_empty()));
    stat(2, alive.len() as u64);
    stat(3, lost.len() as u64);
    stat(
        4,
        u64::from(alive.iter().any(|d| d.begin > promised) && !lost.is_empty()),
    );
    if let Some(d) = lost.iter().find(|d| d.end < promised) {
        return Err(format!(
            "{} returned before a sync begun at {promised} and is lost",
            show(d)
        ));
    }
    if closed {
        if let Some(d) = lost.first() {
            return Err(format!("{} is lost over a close that answered Ok", show(d)));
        }
    }
    let first_lost = lost.iter().min_by_key(|d| d.end);
    let last_alive = alive.iter().max_by_key(|d| d.begin);
    if let (Some(l), Some(a)) = (first_lost, last_alive) {
        if l.end < a.begin {
            return Err(format!(
                "no moment: {} is lost and {}, begun after it returned, is there ({} lost, {} there)",
                show(l),
                show(a),
                lost.len(),
                alive.len()
            ));
        }
    }
    for (k, v) in base {
        if !touched.contains(k) && got.get(k) != Some(v) {
            return Err(format!(
                "{}: from an earlier life, changed",
                String::from_utf8_lossy(k)
            ));
        }
    }
    for k in got.keys() {
        if !touched.contains(k) && !base.contains_key(k) {
            return Err(format!("{}: nobody's key", String::from_utf8_lossy(k)));
        }
    }
    Ok(got.clone())
}

fn beside(seed: u64, loud: bool) -> Result<(), String> {
    let mut rng = Rng(seed.wrapping_mul(0x9876_5432_1fed_cba9) ^ 1234);
    let d = common::scratch(&format!("beside-{seed}"));
    let s = cutfs::watch(&[&d]);
    let one_file = rng.one_in(8);
    let sealed = if rng.one_in(4) { 7 } else { 0 };
    let mut trail = Vec::new();
    let r = beside_in(&mut rng, &d, &s, (one_file, sealed), &mut trail);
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

fn beside_in(
    rng: &mut Rng,
    d: &Path,
    s: &cutfs::Session,
    (one_file, sealed): (bool, u8),
    trail: &mut Vec<String>,
) -> Result<(), String> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
    let mut base = Model::new();
    for life in 0..2 + rng.below(3) {
        let mut o = draw(rng, one_file, sealed);
        o.sync = SyncPolicy::Unlogged;
        o.atomicity = Atomicity::Write;
        if rng.one_in(3) {
            o.shared_index_slots = 1 << 12;
        }
        o.shared_table_bytes = rng.of(&[0usize, 0, 64 << 10, 256 << 10, 2 << 20]);
        trail.push(format!(
            "life {life}: {} one {one_file} sealed {sealed}",
            mode_of(&o)
        ));
        let mut db = if life == 0 {
            Db::create(d, o.clone()).map_err(|e| format!("create: {e}"))?
        } else {
            Db::open(d, o.clone()).map_err(|e| format!("life {life}: open: {e}"))?
        };
        let mut all_victims = Vec::new();
        for t in 0..3 {
            let mut vs = Vec::new();
            for i in 0..30 {
                let k = format!("v-{life}-{t}-{i:03}").into_bytes();
                db.append(&k, b"victim");
                base.insert(k.clone(), vec![b"victim".to_vec()]);
                vs.push(k);
            }
            all_victims.push(vs);
        }
        db.commit().map_err(|e| format!("life {life}: load: {e}"))?;
        db.sync().map_err(|e| format!("life {life}: load: {e}"))?;
        let clock = AtomicU64::new(1);
        let (stop, pause) = (AtomicBool::new(false), AtomicBool::new(false));
        let mut promised = 0u64;
        let mut closed = false;
        if rng.one_in(2) {
            s.cut_at(s.steps() + 1 + rng.below(120));
        }
        let faulty = rng.one_in(2);
        let sync_fails = rng.one_in(2);
        let mut erred: Vec<String> = Vec::new();
        let seeds = [rng.next(), rng.next()];
        let mut own_victims = all_victims.pop().unwrap();
        let handles: Vec<_> = (0..2).map(|_| db.writer().unwrap()).collect();
        let reader = db.reader().unwrap();
        if faulty {
            let mut at = 1 + rng.below(if sync_fails { 12 } else { 60 });
            let mut len = if sync_fails { 1 } else { 1 + rng.below(40) };
            s.fault(Box::new(move |w: &str, _: &Path| {
                let hit = if sync_fails {
                    w.contains("sync")
                } else {
                    w.contains("write") || w.contains("rename") || w.contains("link")
                };
                if !hit || len == 0 {
                    return None;
                }
                if at > 0 {
                    at -= 1;
                    return None;
                }
                len -= 1;
                Some(if sync_fails { libc::EIO } else { libc::ENOSPC })
            }));
        }
        let steps = 10 + rng.below(60);
        let end = rng.below(5);
        let r: Result<Vec<Did>, String> = std::thread::scope(|sc| {
            let (clock, stop, pause) = (&clock, &stop, &pause);
            let threads: Vec<_> = handles
                .into_iter()
                .enumerate()
                .map(|(who, w)| {
                    let mut victims = all_victims.pop().unwrap();
                    let mut rng = Rng(seeds[who]);
                    sc.spawn(move || -> Result<Vec<Did>, String> {
                        let mut did = Vec::new();
                        let mut count = 0;
                        let mut i = 0;
                        while !stop.load(SeqCst) && i < 4000 {
                            if pause.load(SeqCst) {
                                std::thread::yield_now();
                                continue;
                            }
                            i += 1;
                            let (kind, key, val) =
                                next_op(&mut rng, life, who, i, &mut count, &mut victims);
                            let begin = clock.fetch_add(1, SeqCst);
                            loop {
                                let took = match kind {
                                    Kind::Unique | Kind::List => w.append(&key, &val),
                                    Kind::Counter(_) | Kind::Shared => w.put(&key, &val),
                                    Kind::Victim => w.delete(&key),
                                    Kind::Refused | Kind::Unsure => unreachable!(),
                                };
                                match took {
                                    Ok(true) => {
                                        let end = clock.fetch_add(1, SeqCst);
                                        did.push(Did {
                                            who,
                                            kind,
                                            key,
                                            val,
                                            begin,
                                            end,
                                        });
                                        break;
                                    }
                                    Ok(false) => {
                                        if stop.load(SeqCst) {
                                            return Ok(did);
                                        }
                                        std::thread::yield_now();
                                    }
                                    Err(_) => {
                                        // The store ended.
                                        let end = clock.fetch_add(1, SeqCst);
                                        if !matches!(kind, Kind::Victim) {
                                            did.push(Did {
                                                who,
                                                kind: Kind::Refused,
                                                key,
                                                val,
                                                begin,
                                                end,
                                            });
                                        }
                                        return Ok(did);
                                    }
                                }
                            }
                            if rng.one_in(200) {
                                std::thread::sleep(std::time::Duration::from_micros(
                                    rng.below(2000),
                                ));
                            }
                        }
                        Ok(did)
                    })
                })
                .collect();
            let mut did: Vec<Did> = Vec::new();
            let mut work = || -> Result<(), String> {
                macro_rules! told {
                    ($what:expr, $r:expr) => {
                        match $r {
                            Ok(()) => {
                                // Behind a kept failure nothing is promised.
                                if let Some(k) = erred.iter().find(|e| e.contains("Kept")) {
                                    return Err(format!("{} answers Ok behind {k}", $what));
                                }
                                true
                            }
                            Err(e) if faulty => {
                                erred.push(format!("{}: {e:?}", $what));
                                false
                            }
                            Err(e) => return Err(format!("{}: {e}", $what)),
                        }
                    };
                }
                let mut count = 0;
                let mut i = 0;
                let mut top = 0;
                for _ in 0..steps {
                    match rng.below(16) {
                        0 => {
                            let at = clock.fetch_add(1, SeqCst);
                            if told!("sync", db.sync()) && !s.taken() {
                                promised = at;
                            }
                        }
                        1 => {
                            let at = clock.fetch_add(1, SeqCst);
                            if told!("flush", db.flush()) && !s.taken() {
                                promised = at;
                            }
                        }
                        2 => {
                            told!("seal", db.seal());
                        }
                        3 => {
                            reader.release();
                            reader.snapshot();
                            let a = contents(&reader)?;
                            told!("commit", db.commit());
                            let b = contents(&reader)?;
                            if a != b {
                                return Err("a snapshot moved".into());
                            }
                            reader.release();
                        }
                        4 => {
                            let mut n = 0;
                            reader
                                .scan(b"", usize::MAX, kv(&mut |_, _| n += 1))
                                .map_err(|e| format!("scan: {e}"))?;
                        }
                        5 | 6 => {
                            // Keys in order, with the handles at rest or not.
                            let rest = rng.one_in(2);
                            pause.store(rest, SeqCst);
                            for _ in 0..1 + rng.below(6) {
                                for _ in 0..1 + rng.below(60) {
                                    top += 1;
                                    i += 1;
                                    let key = format!("z-{life}-{top:08}").into_bytes();
                                    let val = value(rng, &format!("{life}.9.{i}"));
                                    let begin = clock.fetch_add(1, SeqCst);
                                    if rng.one_in(3) {
                                        db.put(&key, &val);
                                    } else {
                                        db.append(&key, &val);
                                    }
                                    let end = clock.fetch_add(1, SeqCst);
                                    did.push(Did {
                                        who: 9,
                                        kind: Kind::Unique,
                                        key,
                                        val,
                                        begin,
                                        end,
                                    });
                                }
                                told!("commit", db.commit());
                            }
                            pause.store(false, SeqCst);
                        }
                        7 => std::thread::sleep(std::time::Duration::from_micros(rng.below(3000))),
                        8 => {
                            told!("settle", db.settle());
                        }
                        _ => {
                            for _ in 0..rng.below(30) {
                                i += 1;
                                let (mut kind, mut key, val) =
                                    next_op(rng, life, 9, i, &mut count, &mut own_victims);
                                if faulty && matches!(kind, Kind::Shared | Kind::List) {
                                    key = format!("w-{life}-9-{i:06}").into_bytes();
                                    kind = Kind::Unique;
                                }
                                let begin = clock.fetch_add(1, SeqCst);
                                match kind {
                                    Kind::Unique | Kind::List => db.append(&key, &val),
                                    Kind::Counter(_) | Kind::Shared => db.put(&key, &val),
                                    Kind::Victim => db.delete(&key),
                                    Kind::Refused | Kind::Unsure => unreachable!(),
                                }
                                let end = clock.fetch_add(1, SeqCst);
                                did.push(Did {
                                    who: 9,
                                    kind,
                                    key,
                                    val,
                                    begin,
                                    end,
                                });
                            }
                            told!("commit", db.commit());
                        }
                    }
                }
                Ok(())
            };
            let worked = work();
            pause.store(false, SeqCst);
            let mut ended = Ok(());
            match end {
                // Closed or dropped beside the handles' writes.
                0 => {
                    let r = db.close();
                    if r.is_ok() && !s.taken() {
                        closed = true;
                    }
                    ended = r.map_err(|e| format!("close: {e}"));
                    if faulty {
                        ended = Ok(());
                    }
                }
                1 => drop(db),
                2 => {
                    s.cut_now();
                    drop(db);
                }
                _ => {
                    stop.store(true, SeqCst);
                    while threads.iter().any(|t| !t.is_finished()) {
                        if let Err(e) = db.commit() {
                            if faulty {
                                continue;
                            }
                            ended = Err(format!("commit: {e}"));
                            break;
                        }
                    }
                    if end == 3 {
                        let r = db.close();
                        if r.is_ok() && !s.taken() {
                            closed = true;
                        }
                        if !faulty {
                            ended = ended.and(r.map_err(|e| format!("close: {e}")));
                        }
                    } else {
                        drop(db);
                    }
                }
            }
            stop.store(true, SeqCst);
            for t in threads {
                did.extend(t.join().unwrap()?);
            }
            worked?;
            ended?;
            Ok(did)
        });
        if s.faults() > 0 {
            stat(5, 1);
            stat(6, u64::from(erred.iter().any(|e| e.contains("Kept"))));
            stat(
                7,
                u64::from(!erred.is_empty() && !erred.iter().any(|e| e.contains("Kept"))),
            );
        }
        if faulty {
            trail.push(format!(
                "  {} faults, sync {sync_fails}: {:?}",
                s.faults(),
                erred.iter().take(3).collect::<Vec<_>>()
            ));
        }
        let mut dids = r.map_err(|e| format!("life {life}: {e}"))?;
        if faulty {
            for d in dids.iter_mut().filter(|d| d.who == 9) {
                d.kind = Kind::Unsure;
            }
        }
        drop(reader);
        let taken = s.taken();
        let how = if faulty {
            1 + rng.below(2)
        } else {
            rng.below(3)
        };
        trail.push(format!(
            "  end {end}, {} writes, promised {promised}, cut {taken} {:?}, {}",
            dids.len(),
            s.cut_step(),
            if how == 0 { "a kill" } else { "a power cut" }
        ));
        s.cut_now();
        match how {
            0 => s.kill(),
            1 => drop(s.restore(Mode::Drop)),
            _ => drop(s.restore(Mode::Tear(rng.next()))),
        }
        // Opened in some mode, and read.
        let o = draw(rng, one_file, sealed);
        trail.push(format!("  read under {}", mode_of(&o)));
        let db = Db::open(d, o).map_err(|e| format!("life {life}: reopened: {e}"))?;
        let got = contents(&db).map_err(|e| format!("life {life}: reopened: {e}"))?;
        base = settle_fates(&dids, &got, &base, promised, closed)
            .map_err(|e| format!("life {life}: {e}"))?;
        if rng.one_in(2) {
            db.close()
                .map_err(|e| format!("life {life}: closed again: {e}"))?;
        } else {
            db.crash();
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
fn a_faulty() {
    over(range_of("ZZ_FAULTY", "0..100000"), 250, 3, beside);
    let n: Vec<u64> = STATS
        .iter()
        .map(|s| s.load(std::sync::atomic::Ordering::Relaxed))
        .collect();
    println!(
        "lives {}, with some lost and some there {}, there {}, lost {}, past the promise and not all {}, faulted {}, kept {}, told once {}",
        n[0], n[1], n[2], n[3], n[4], n[5], n[6], n[7]
    );
}

/// Under `Atomicity::Write`, a valid write made into a shared table a snapshot
/// has closed while a refused write waits for its answer, which a `rollback`
/// then takes.
#[test]
fn c_a_write_lost_with_no_error_at_all() {
    for (name, how) in [("put", 0), ("append", 1), ("delete", 2)] {
        let d = common::scratch("lost-quieter");
        let o = Options {
            sync: SyncPolicy::Unlogged,
            atomicity: Atomicity::Write,
            ..common::defaults()
        };
        let mut db = Db::create(&d, o.clone()).unwrap();
        for i in 0..400 {
            db.append(format!("key{i:05}").as_bytes(), b"loaded");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        // Two puts of the writer's own, which its commits make a shared table for.
        for _ in 0..3 {
            db.put(b"key00001", b"own");
            db.commit().unwrap();
        }
        let r = db.reader().unwrap();
        r.snapshot();
        r.release();
        db.append(&vec![b'x'; 65536], b"v");
        match how {
            0 => db.put(b"key00003", b"second"),
            1 => db.append(b"key00003", b"second"),
            _ => db.delete(b"key00003"),
        }
        println!("C {name}: rollback {:?}", db.rollback());
        println!("C {name}: commit {:?} sync {:?}", db.commit(), db.sync());
        let mut got = Vec::new();
        db.read_all(
            b"key00003",
            vf(&mut |v| got.push(String::from_utf8_lossy(v).into_owned())),
        )
        .unwrap();
        println!("C {name}: key00003 {got:?}");
        drop(r);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}
