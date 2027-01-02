//! A store that takes each write by itself, written by its `Db` in every way
//! a `Db` writes beside handles that write, read in every form, and ended in
//! every way: each read held to what had returned before it.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use supdb::{
    Atomicity, CondWrite, Db, Isolation, KeyCheck, Options, ReadAdvice, Reader, SyncPolicy, Upkeep,
    ZPages,
};

/// Threads that write: the `Db` and the handles.
const T: usize = 4;
const REGS: usize = 1600;
const SEQ: usize = 16;
const LISTS: usize = 3;
const COUNTERS: usize = 4;
const STAMPS: usize = 1 << 20;

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Rng {
        let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        for _ in 0..8 {
            r.next();
        }
        r
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 11) % n
    }
    fn pct(&mut self, p: u64) -> bool {
        self.below(100) < p
    }
    fn of<X: Copy>(&mut self, v: &[X]) -> X {
        v[self.below(v.len() as u64) as usize]
    }
}

fn env(name: &str, or: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(or)
}

struct Gcm(ring::aead::LessSafeKey);
impl Gcm {
    fn new(key: &[u8; 32]) -> Gcm {
        Gcm(ring::aead::LessSafeKey::new(
            ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, key).unwrap(),
        ))
    }
}
impl supdb::crypt::Aead for Gcm {
    fn encrypt(
        &self,
        nonce: &[u8; supdb::crypt::NONCE],
        aad: &[u8],
        buf: &mut [u8],
    ) -> [u8; supdb::crypt::TAG] {
        let nonce = ring::aead::Nonce::assume_unique_for_key(*nonce);
        let tag = self
            .0
            .seal_in_place_separate_tag(nonce, ring::aead::Aad::from(aad), buf)
            .unwrap();
        tag.as_ref().try_into().unwrap()
    }
    fn decrypt(
        &self,
        nonce: &[u8; supdb::crypt::NONCE],
        aad: &[u8],
        buf: &mut [u8],
        tag: &[u8; supdb::crypt::TAG],
    ) -> bool {
        let nonce = ring::aead::Nonce::assume_unique_for_key(*nonce);
        self.0
            .open_in_place_separate_tag(
                nonce,
                ring::aead::Aad::from(aad),
                ring::aead::Tag::from(*tag),
                buf,
                0..,
            )
            .is_ok()
    }
}

/// A value: its number, the life it was written in, when it was begun, and
/// bytes that follow from the three.
fn value(n: u64, life: u64, stamp: u64, len: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(24 + len);
    v.extend(n.to_le_bytes());
    v.extend(life.to_le_bytes());
    v.extend(stamp.to_le_bytes());
    let b = (n ^ life ^ stamp) as u8;
    v.resize(24 + len, b);
    v
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Val {
    n: u64,
    life: u64,
    stamp: u64,
}
fn val(v: &[u8], what: &str) -> Val {
    assert!(v.len() >= 24, "{what}: a value of {} bytes", v.len());
    let at = |i: usize| u64::from_le_bytes(v[i..i + 8].try_into().unwrap());
    let x = Val {
        n: at(0),
        life: at(8),
        stamp: at(16),
    };
    let b = (x.n ^ x.life ^ x.stamp) as u8;
    assert!(
        v[24..].iter().all(|&c| c == b),
        "{what}: torn, {x:?}: {:?}",
        &v[..v.len().min(60)]
    );
    x
}
fn len_of(n: u64, k: u64) -> usize {
    let h = (n / 5)
        .wrapping_mul(31)
        .wrapping_add(k)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        >> 40;
    match h % 400 {
        0 => 70_000,
        1..=8 => 5_000,
        9..=28 => 300,
        29..=50 => 0,
        51..=100 => (h % 97) as usize,
        _ => 76,
    }
}
/// Whether the register's version `n` is a delete.
fn is_del(n: u64) -> bool {
    n == 0 || n % 9 == 8
}

fn rk(i: usize) -> Vec<u8> {
    match i % 4 {
        0 => format!("m{i:05}").into_bytes(),
        1 => format!("m{i:05}-with-a-longer-name-than-the-others-have").into_bytes(),
        2 => {
            let mut k = format!("m{i:05}").into_bytes();
            k.extend([0xff, 0xff, 0]);
            k
        }
        _ => format!("m{i:05}x").into_bytes(),
    }
}
fn sk(t: usize, j: u64) -> Vec<u8> {
    // Two halves of the key space, the registers between them.
    let p = if j % 2 == 0 { 'a' } else { 'w' };
    format!("{p}seq-{t}-{j:02}").into_bytes()
}
fn lk(t: usize, l: usize) -> Vec<u8> {
    format!("list-{t}-{l}").into_bytes()
}
fn ck(j: usize) -> Vec<u8> {
    format!("counter-{j}").into_bytes()
}
fn ok(g: u64, i: u64) -> Vec<u8> {
    format!("zz{g:05}{i:08}").into_bytes()
}

/// What had begun and what had returned, of each thing.
struct Sh {
    life: u64,
    stop: AtomicBool,
    clock: AtomicU64,
    reg_beg: Vec<AtomicU64>,
    reg_end: Vec<AtomicU64>,
    /// The version each register was recovered at: one above it is of this
    /// life, one at or below it of one before.
    reg_base: Vec<u64>,
    seq_beg: Vec<AtomicU64>,
    seq_end: Vec<AtomicU64>,
    seq_base: Vec<u64>,
    /// By thread and number, when a write of the sequence had returned.
    ended: Vec<Vec<AtomicU64>>,
    /// The lists' versions, `(from, to)` each, and how many have begun and
    /// returned.
    lists: Vec<RwLock<Vec<(u64, u64)>>>,
    list_beg: Vec<AtomicU64>,
    list_end: Vec<AtomicU64>,
    counted: Vec<AtomicU64>,
    counting: Vec<AtomicU64>,
    counter_base: Vec<u64>,
    /// The generation of ordered keys and its length, as one word each.
    ord_beg: AtomicU64,
    ord_end: AtomicU64,
    /// A handle waits for room.
    waits: AtomicU64,
    idle: AtomicBool,
    db: Mutex<Option<Db>>,
    ops: [AtomicU64; 24],
}

fn packed(o: (u64, u64)) -> u64 {
    o.0 << 32 | o.1
}
fn unpacked(w: u64) -> (u64, u64) {
    (w >> 32, w & 0xffff_ffff)
}

struct At {
    regs: Vec<u64>,
    seqs: Vec<u64>,
    lists: Vec<u64>,
    counters: Vec<u64>,
    ord: (u64, u64),
}

impl Sh {
    fn ended_at(&self) -> At {
        At {
            regs: self.reg_end.iter().map(|a| a.load(SeqCst)).collect(),
            seqs: self.seq_end.iter().map(|a| a.load(SeqCst)).collect(),
            lists: self.list_end.iter().map(|a| a.load(SeqCst)).collect(),
            counters: self.counted.iter().map(|a| a.load(SeqCst)).collect(),
            ord: unpacked(self.ord_end.load(SeqCst)),
        }
    }
    fn begun_at(&self) -> At {
        At {
            regs: self.reg_beg.iter().map(|a| a.load(SeqCst)).collect(),
            seqs: self.seq_beg.iter().map(|a| a.load(SeqCst)).collect(),
            lists: self.list_beg.iter().map(|a| a.load(SeqCst)).collect(),
            counters: self.counting.iter().map(|a| a.load(SeqCst)).collect(),
            ord: unpacked(self.ord_beg.load(SeqCst)),
        }
    }
    fn reg(&self, i: usize, got: Option<Val>, lo: u64, hi: u64, how: &str) {
        let fits = match got {
            None => (lo..=hi).any(is_del),
            Some(v) => {
                (lo..=hi).contains(&v.n)
                    && !is_del(v.n)
                    && (v.life == self.life) == (v.n > self.reg_base[i])
            }
        };
        assert!(
            fits,
            "{how}: register {i} ({:?}) reads {got:?}, where {lo} had returned and {hi} begun, in life {} over {}",
            String::from_utf8_lossy(&rk(i)),
            self.life,
            self.reg_base[i]
        );
    }
    fn seq(&self, t: usize, j: u64, got: Option<Val>, lo: u64, hi: u64, how: &str) {
        // The largest number of residue j up to a bound.
        let last = |x: u64| {
            let r = j;
            if x < r || (r == 0 && x == 0) {
                0
            } else {
                x - (x - r) % SEQ as u64
            }
        };
        let n = got.map_or(0, |v| v.n);
        assert!(
            n >= last(lo) && n <= hi && (n == 0 || n % SEQ as u64 == j % SEQ as u64),
            "{how}: sequence {t}, key {j}, reads {got:?} where {lo} had returned and {hi} begun"
        );
    }
    fn list(&self, at: usize, got: &[u64], lo: u64, hi: u64, how: &str) {
        let h = self.lists[at].read().unwrap();
        let fits = h[lo as usize..=(hi as usize).min(h.len() - 1)]
            .iter()
            .any(|&(a, b)| got.iter().copied().eq(a..b));
        assert!(
            fits,
            "{how}: list {at} reads {:?}..{:?} ({}) where its versions from {lo} to {hi} are {:?}",
            got.first(),
            got.last(),
            got.len(),
            &h[lo as usize..=(hi as usize).min(h.len() - 1)]
        );
    }
}

#[derive(Default)]
struct Walk {
    last: Vec<u8>,
    regs: Vec<(usize, Val)>,
    seqs: Vec<(usize, u64, Val)>,
    lists: Vec<(usize, Vec<u64>)>,
    counters: Vec<(usize, Val)>,
    ords: Vec<(u64, u64)>,
    /// The newest stamp of an ordered key, and of a list's value, by life.
    others: Vec<(u64, u64)>,
    n: u64,
}
impl Walk {
    fn other(&mut self, x: Val) {
        match self.others.iter_mut().find(|o| o.0 == x.life) {
            Some(o) => o.1 = o.1.max(x.stamp),
            None => self.others.push((x.life, x.stamp)),
        }
    }
    fn take(&mut self, k: &[u8], v: &[u8], how: &str) {
        assert!(
            self.last.as_slice() <= k,
            "{how}: {:?} after {:?}",
            String::from_utf8_lossy(k),
            String::from_utf8_lossy(&self.last)
        );
        let again = self.last.as_slice() == k && self.n > 0;
        let x = val(v, how);
        self.n += 1;
        let num = |r: std::ops::Range<usize>| -> u64 {
            std::str::from_utf8(&k[r]).unwrap().parse().unwrap()
        };
        match k[0] {
            b'm' => {
                assert!(
                    !again,
                    "{how}: two values of {:?}",
                    String::from_utf8_lossy(k)
                );
                let i = num(1..6) as usize;
                assert_eq!(k, rk(i), "{how}: a key nobody wrote");
                self.regs.push((i, x));
            }
            b'a' | b'w' => {
                assert!(
                    !again,
                    "{how}: two values of {:?}",
                    String::from_utf8_lossy(k)
                );
                self.seqs.push((num(5..6) as usize, num(7..9), x));
            }
            b'l' => {
                let at = num(5..6) as usize * LISTS + num(7..8) as usize;
                self.other(x);
                if again {
                    self.lists.last_mut().unwrap().1.push(x.n);
                } else {
                    self.lists.push((at, vec![x.n]));
                }
            }
            b'c' => {
                assert!(!again, "{how}: two values of a counter");
                self.counters.push((num(8..9) as usize, x));
                self.other(x);
            }
            b'z' => {
                assert!(!again, "{how}: two values of an ordered key");
                let (g, i) = (num(2..7), num(7..15));
                assert_eq!(x.n, i, "{how}: an ordered key's value");
                self.ords.push((g, i));
                self.other(x);
            }
            _ => panic!("{how}: a key nobody wrote: {k:?}"),
        }
        self.last.clear();
        self.last.extend_from_slice(k);
    }
    /// Held to what had returned before the walk and begun by its end, of
    /// every key in `[from, to)` as the walk passed it.
    fn held(&self, sh: &Sh, lo: &At, hi: &At, from: &[u8], to: Option<&[u8]>, how: &str) {
        let within = |k: &[u8]| k >= from && to.is_none_or(|t| k < t);
        let mut got = self.regs.iter().peekable();
        for i in 0..REGS {
            if !within(&rk(i)) {
                continue;
            }
            let g = got.next_if(|x| x.0 == i).map(|x| x.1);
            sh.reg(i, g, lo.regs[i], hi.regs[i], how);
        }
        assert!(got.next().is_none(), "{how}: registers out of order");
        for t in 0..T {
            for j in 0..SEQ as u64 {
                if within(&sk(t, j)) {
                    let g = self.seqs.iter().find(|x| (x.0, x.1) == (t, j)).map(|x| x.2);
                    sh.seq(t, j, g, lo.seqs[t], hi.seqs[t], how);
                }
            }
            for l in 0..LISTS {
                if within(&lk(t, l)) {
                    let at = t * LISTS + l;
                    let g: &[u64] = self.lists.iter().find(|x| x.0 == at).map_or(&[], |x| &x.1);
                    sh.list(at, g, lo.lists[at], hi.lists[at], how);
                }
            }
        }
        for j in 0..COUNTERS {
            if within(&ck(j)) {
                let g = self.counters.iter().find(|x| x.0 == j).map_or(0, |x| x.1.n);
                assert!(
                    (lo.counters[j]..=hi.counters[j]).contains(&g),
                    "{how}: counter {j} reads {g}, where {} were counted and {} begun",
                    lo.counters[j],
                    hi.counters[j]
                );
            }
        }
        if lo.ord.0 == hi.ord.0 && to.is_none() {
            let g = lo.ord.0;
            // The first of them at or above the walk's start.
            let mut want = 0;
            if from > ok(g, 0).as_slice() {
                if &from[..7] != &ok(g, 0)[..7] {
                    return;
                }
                want = std::str::from_utf8(&from[7..15])
                    .unwrap()
                    .parse::<u64>()
                    .unwrap()
                    + u64::from(from.len() > 15);
            }
            for &(h, i) in &self.ords {
                if h != g {
                    continue;
                }
                assert!(
                    i < hi.ord.1,
                    "{how}: an ordered key {i} nobody began, past {}",
                    hi.ord.1
                );
                if i != want {
                    assert!(
                        i > want && want >= lo.ord.1,
                        "{how}: ordered keys {want}..{i} are missing, where {} had returned",
                        lo.ord.1
                    );
                }
                want = i + 1;
            }
            assert!(
                want >= lo.ord.1,
                "{how}: the ordered keys end at {want}, where {} had returned",
                lo.ord.1
            );
        }
    }
    /// Held to one moment: of each thread's sequence a prefix, and no write
    /// missing that had returned before one that is there was begun.
    fn of_one_moment(&self, sh: &Sh, how: &str) -> Vec<u64> {
        let mut p = vec![0u64; T];
        let mut newest = 0u64;
        for &(t, _, x) in &self.seqs {
            p[t] = p[t].max(x.n);
            if x.life == sh.life {
                newest = newest.max(x.stamp);
            }
        }
        for &(_, x) in self.regs.iter().filter(|x| x.1.life == sh.life) {
            newest = newest.max(x.stamp);
        }
        for o in self.others.iter().filter(|o| o.0 == sh.life) {
            newest = newest.max(o.1);
        }
        for &(t, j, x) in &self.seqs {
            let last = p[t] - (p[t] + SEQ as u64 - j) % SEQ as u64;
            assert_eq!(
                x.n, last,
                "{how}: of sequence {t} up to {} the key {j} holds {x:?}: not of one moment",
                p[t]
            );
        }
        for t in 0..T {
            let have = self.seqs.iter().filter(|x| x.0 == t).count() as u64;
            assert_eq!(
                have,
                p[t].min(SEQ as u64),
                "{how}: of sequence {t} up to {} the keys there are {have}",
                p[t]
            );
            // The first write of the thread's that is not there.
            let first = p[t] + 1 - sh.seq_base[t].min(p[t] + 1);
            if p[t] >= sh.seq_base[t] && (first as usize) < STAMPS {
                let e = sh.ended[t][first as usize].load(SeqCst);
                assert!(
                    e == 0 || e > newest,
                    "{how}: sequence {t} is there up to {}, and the one after had returned at {e}, before {newest}, when one that is there was begun",
                    p[t]
                );
            }
        }
        p
    }
}

fn one(r: &Reader, k: &[u8], how: &str) -> Option<Val> {
    let mut got = None;
    let n = r
        .read_all(k, |v: &[u8]| {
            assert!(
                got.is_none(),
                "{how}: two values of {:?}",
                String::from_utf8_lossy(k)
            );
            got = Some(val(v, how));
        })
        .unwrap();
    assert_eq!(n, u64::from(got.is_some()), "{how}");
    got
}

/// A point read of anything, held to what had returned before it and, where
/// it is made inside another, before that.
fn point(sh: &Sh, r: &Reader, g: &mut Rng, outer: Option<&At>, how: &str) {
    match g.below(10) {
        0..=5 => {
            let i = g.below(REGS as u64) as usize;
            let lo = outer.map_or_else(|| sh.reg_end[i].load(SeqCst), |o| o.regs[i]);
            let got = one(r, &rk(i), how);
            sh.reg(i, got, lo, sh.reg_beg[i].load(SeqCst), how);
        }
        6 => {
            let (t, j) = (g.below(T as u64) as usize, g.below(SEQ as u64));
            let lo = outer.map_or_else(|| sh.seq_end[t].load(SeqCst), |o| o.seqs[t]);
            let got = one(r, &sk(t, j), how);
            sh.seq(t, j, got, lo, sh.seq_beg[t].load(SeqCst), how);
        }
        7 => {
            let at = g.below((T * LISTS) as u64) as usize;
            let lo = outer.map_or_else(|| sh.list_end[at].load(SeqCst), |o| o.lists[at]);
            let mut got = Vec::new();
            r.read_all(&lk(at / LISTS, at % LISTS), |v: &[u8]| {
                got.push(val(v, how).n)
            })
            .unwrap();
            sh.list(at, &got, lo, sh.list_beg[at].load(SeqCst), how);
        }
        8 => {
            let j = g.below(COUNTERS as u64) as usize;
            let lo = outer.map_or_else(|| sh.counted[j].load(SeqCst), |o| o.counters[j]);
            let got = one(r, &ck(j), how).map_or(0, |v| v.n);
            let hi = sh.counting[j].load(SeqCst);
            assert!(
                (lo..=hi).contains(&got),
                "{how}: counter {j} reads {got}, where {lo} were counted and {hi} begun"
            );
        }
        _ => {
            let (gen, lo) = outer.map_or_else(|| unpacked(sh.ord_end.load(SeqCst)), |o| o.ord);
            if lo == 0 {
                return;
            }
            let i = if g.pct(50) { lo - 1 } else { g.below(lo) };
            let got = one(r, &ok(gen, i), how);
            // A generation is dropped whole once the next has begun.
            if unpacked(sh.ord_beg.load(SeqCst)).0 == gen {
                assert_eq!(
                    got.map(|v| v.n),
                    Some(i),
                    "{how}: an ordered key, where {lo} had returned"
                );
            }
        }
    }
}

/// One read of any form.
fn read(sh: &Sh, r: &Reader, g: &mut Rng, caller: bool) -> Option<Reader> {
    let mut another = None;
    let what = g.below(100);
    let op = match what {
        0..=49 => {
            for _ in 0..16 {
                point(sh, r, g, None, "a point read");
            }
            0
        }
        50..=57 => {
            let lo = sh.ended_at();
            let mut w = Walk::default();
            let inside = g.pct(40);
            let mut p = Rng::new(g.next());
            r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
                w.take(k, v, "a scan");
                if inside && p.pct(1) {
                    point(sh, r, &mut p, Some(&lo), "inside a scan");
                }
            })
            .unwrap();
            w.held(sh, &lo, &sh.begun_at(), b"", None, "a scan");
            1
        }
        58..=67 => {
            let lo = sh.ended_at();
            let (a, b) = (g.below(REGS as u64) as usize, g.below(REGS as u64) as usize);
            let (from, to) = (rk(a.min(b)), rk(a.max(b)));
            let mut w = Walk::default();
            r.scan_range(&from, &to, usize::MAX, |k: &[u8], v: &[u8]| {
                w.take(k, v, "a range")
            })
            .unwrap();
            if from < to {
                w.held(sh, &lo, &sh.begun_at(), &from, Some(&to), "a range");
            } else {
                assert_eq!(w.n, 0);
            }
            2
        }
        68..=74 => {
            let lo = sh.ended_at();
            let mut w = Walk::default();
            let mut whole = true;
            {
                let mut c = r.cursor(b"", usize::MAX);
                while let Some((k, v)) = c.next_value().unwrap() {
                    w.take(k, v, "a cursor");
                    if g.pct(2) {
                        point(sh, r, g, Some(&lo), "beside a cursor");
                    }
                    if g.below(3000) == 0 {
                        whole = false;
                        break;
                    }
                    if g.below(4000) == 0 {
                        std::thread::sleep(Duration::from_micros(g.below(3000)));
                    }
                }
            }
            if whole {
                w.held(sh, &lo, &sh.begun_at(), b"", None, "a cursor");
            }
            3
        }
        75..=82 => {
            // Pages, each a scan of its own.
            let mut from = Vec::new();
            loop {
                let lo = sh.ended_at();
                let mut w = Walk::default();
                let page = 1 + g.below(600) as usize;
                let p = r
                    .scan_page(&from, page, |k: &[u8], v: &[u8]| w.take(k, v, "a page"))
                    .unwrap();
                let hi = sh.begun_at();
                let to = p.next.clone();
                if to.as_deref().is_none_or(|t| !t.starts_with(b"zz")) {
                    w.held(sh, &lo, &hi, &from, to.as_deref(), "a page");
                }
                match to {
                    Some(t) if !t.starts_with(b"zz") || g.pct(50) => from = t,
                    _ => break,
                }
            }
            4
        }
        83..=86 if caller => {
            let lo = sh.ended_at();
            if g.pct(50) {
                r.snapshot();
            } else {
                r.set_isolation(Isolation::Snapshot);
            }
            let hi = sh.begun_at();
            let mut first: Option<(Vec<u64>, String)> = None;
            for round in 0..2 + g.below(3) {
                if round > 0 && g.pct(50) {
                    std::thread::sleep(Duration::from_micros(g.below(8000)));
                }
                let mut w = Walk::default();
                match g.below(3) {
                    0 => {
                        r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
                            w.take(k, v, "a snapshot")
                        })
                        .unwrap();
                    }
                    1 => {
                        let mut c = r.cursor(b"", usize::MAX);
                        while let Some((k, v)) = c.next_value().unwrap() {
                            w.take(k, v, "a snapshot's cursor");
                        }
                    }
                    _ => {
                        let mut from = Vec::new();
                        while let Some(n) = r
                            .scan_page(&from, 1 + g.below(700) as usize, |k: &[u8], v: &[u8]| {
                                w.take(k, v, "a snapshot's page")
                            })
                            .unwrap()
                            .next
                        {
                            from = n;
                        }
                    }
                }
                w.held(sh, &lo, &hi, b"", None, "a snapshot");
                let p = w.of_one_moment(sh, "a snapshot");
                // And the point reads of it.
                for _ in 0..40 {
                    let i = g.below(REGS as u64) as usize;
                    let got = one(r, &rk(i), "a snapshot's read");
                    let was = w.regs.iter().find(|x| x.0 == i).map(|x| x.1);
                    assert_eq!(
                        got, was,
                        "a snapshot's read of register {i} beside its scan"
                    );
                }
                for t in 0..T {
                    let j = g.below(SEQ as u64);
                    let got = one(r, &sk(t, j), "a snapshot's read");
                    let was = w.seqs.iter().find(|x| (x.0, x.1) == (t, j)).map(|x| x.2);
                    assert_eq!(
                        got, was,
                        "a snapshot's read of sequence {t} key {j} beside its scan"
                    );
                }
                let all = format!(
                    "{:?} {:?} {:?} {:?} {:?}",
                    w.regs, w.seqs, w.lists, w.counters, w.ords
                );
                match &first {
                    None => first = Some((p, all)),
                    Some((q, was)) => {
                        assert_eq!(&p, q, "a snapshot moved");
                        assert!(*was == all, "a snapshot moved");
                    }
                }
            }
            if g.pct(50) {
                r.release();
            } else {
                r.set_isolation(g.of(&[Isolation::Latest, Isolation::Dirty]));
            }
            5
        }
        87..=92 if caller => {
            r.set_isolation(g.of(&[Isolation::Dirty, Isolation::Latest]));
            6
        }
        93 if caller => {
            another = Some(r.reader().unwrap());
            7
        }
        _ => {
            let t = g.below(T as u64) as usize;
            let lo = sh.ended_at();
            let mut w = Walk::default();
            let pre = format!("aseq-{t}-");
            r.scan_prefix(pre.as_bytes(), usize::MAX, |k: &[u8], v: &[u8]| {
                w.take(k, v, "a prefix")
            })
            .unwrap();
            let hi = sh.begun_at();
            for j in (0..SEQ as u64).step_by(2) {
                let got = w.seqs.iter().find(|x| x.1 == j).map(|x| x.2);
                sh.seq(t, j, got, lo.seqs[t], hi.seqs[t], "a prefix");
            }
            8
        }
    };
    sh.ops[op].fetch_add(1, SeqCst);
    another
}

/// What a thread that writes has written, as it alone knows.
struct Mine {
    t: usize,
    regs: Vec<u64>,
    last: Vec<Option<Vec<u8>>>,
    seq: u64,
    lists: Vec<(u64, u64)>,
}

/// How a thread writes: the `Db`, or a handle with a way to ask for room.
enum By<'a> {
    Db(&'a mut Db),
    Handle(&'a Reader),
}

fn room(sh: &Sh) {
    sh.waits.fetch_add(1, SeqCst);
    if let Ok(mut db) = sh.db.try_lock() {
        if let Some(db) = db.as_mut() {
            db.commit().unwrap();
        }
    } else {
        std::thread::yield_now();
    }
}

/// A write of a handle's, asked until it is made; false where the store has
/// been stopped first.
fn until(sh: &Sh, mut f: impl FnMut() -> supdb::Result<bool>) -> bool {
    let t0 = Instant::now();
    loop {
        match f() {
            Ok(true) => return true,
            Ok(false) => {}
            // A write of a store that has ended says so.
            Err(e) => {
                let gone = sh.db.lock().unwrap().is_none();
                assert!(
                    gone && e.kind() == supdb::ErrorKind::Refused,
                    "a handle's write answers {e:?}, the store gone: {gone}"
                );
                return false;
            }
        }
        if sh.stop.load(SeqCst) {
            return false;
        }
        room(sh);
        assert!(
            t0.elapsed() < Duration::from_secs(60),
            "a handle's write waited a minute for room"
        );
    }
}

fn write_reg(sh: &Sh, by: &mut By, m: &mut Mine, g: &mut Rng) -> bool {
    let i = (g.below((REGS / T) as u64) as usize) * T + m.t;
    let at = i / T;
    let n = m.regs[at] + 1;
    let stamp = sh.clock.fetch_add(1, SeqCst);
    let k = rk(i);
    let v = (!is_del(n)).then(|| value(n, sh.life, stamp, len_of(n, i as u64)));
    sh.reg_beg[i].store(n, SeqCst);
    let was = m.last[at].clone();
    let done = match by {
        By::Db(db) => {
            match &v {
                None if g.pct(50) => {
                    assert!(
                        db.delete_if(&k, was.as_deref()).unwrap(),
                        "a delete_if of what the writer wrote"
                    );
                    if was.is_some() {
                        assert!(
                            !db.delete_if(&k, was.as_deref()).unwrap(),
                            "a delete_if again"
                        );
                    }
                }
                None => db.delete(&k),
                Some(v) => match g.below(4) {
                    0 => {
                        assert!(!db.put_if(&k, Some(b"never"), v).unwrap());
                        assert!(
                            db.put_if(&k, was.as_deref(), v).unwrap(),
                            "a put_if of what the writer wrote"
                        );
                    }
                    1 => {
                        let mut t = db.begin();
                        t.put(&k, v);
                        t.commit().unwrap();
                    }
                    2 => db.put_batch(&[(&k[..], &v[..])]),
                    _ => db.put(&k, v),
                },
            }
            true
        }
        By::Handle(r) => match &v {
            None if g.pct(50) => until(sh, || match r.delete_if(&k, was.as_deref())? {
                CondWrite::Applied => Ok(true),
                CondWrite::Full => Ok(false),
                CondWrite::Refused => panic!(
                    "a handle's delete_if of what it wrote was refused: {was:?}, {:?}",
                    one(r, &k, "")
                ),
            }),
            None => until(sh, || r.delete(&k)),
            Some(v) => match g.below(3) {
                0 => until(sh, || match r.put_if(&k, was.as_deref(), v)? {
                    CondWrite::Applied => Ok(true),
                    CondWrite::Full => Ok(false),
                    CondWrite::Refused => {
                        panic!(
                            "a handle's put_if of what it wrote was refused: {:?}, {:?}",
                            was.as_deref().map(|w| val(w, "")),
                            one(r, &k, "")
                        )
                    }
                }),
                1 => until(sh, || {
                    let mut old = None;
                    let done = r.rmw(&k, v, |x: &[u8]| {
                        assert!(old.is_none(), "an rmw of a register of two values");
                        old = Some(x.to_vec());
                    })?;
                    if done {
                        assert_eq!(old, was, "an rmw hands over what the handle wrote");
                    } else {
                        assert!(old.is_none());
                    }
                    Ok(done)
                }),
                _ => until(sh, || r.put(&k, v)),
            },
        },
    };
    if !done {
        return false;
    }
    sh.reg_end[i].store(n, SeqCst);
    m.regs[at] = n;
    m.last[at] = v;
    if g.pct(4) {
        let r: &Reader = match by {
            By::Db(db) => db,
            By::Handle(r) => r,
        };
        let mut got = None;
        r.read_all(&k, |x: &[u8]| got = Some(x.to_vec())).unwrap();
        assert!(
            got == m.last[at],
            "a thread's read of its own write of register {i} at {n}"
        );
    }
    true
}

fn write_seq(sh: &Sh, by: &mut By, m: &mut Mine) -> bool {
    let n = m.seq + 1;
    let j = n % SEQ as u64;
    sh.seq_beg[m.t].store(n, SeqCst);
    let stamp = sh.clock.fetch_add(1, SeqCst);
    let v = value(n, sh.life, stamp, 40 + (n / 64 % 3) as usize);
    let k = sk(m.t, j);
    let done = match by {
        By::Db(db) => {
            db.put(&k, &v);
            true
        }
        By::Handle(r) => until(sh, || r.put(&k, &v)),
    };
    if !done {
        return false;
    }
    let e = sh.clock.fetch_add(1, SeqCst);
    let at = (n - sh.seq_base[m.t]) as usize;
    if at < STAMPS {
        sh.ended[m.t][at].store(e, SeqCst);
    }
    sh.seq_end[m.t].store(n, SeqCst);
    m.seq = n;
    true
}

fn write_list(sh: &Sh, by: &mut By, m: &mut Mine, g: &mut Rng) -> bool {
    let l = g.below(LISTS as u64) as usize;
    let at = m.t * LISTS + l;
    let (from, to) = m.lists[l];
    let k = lk(m.t, l);
    let stamp = sh.clock.fetch_add(1, SeqCst);
    let v = value(to, sh.life, stamp, len_of(to, 77) % 400);
    let what = if to - from > 20 { g.below(5) } else { 2 };
    let now = match what {
        0 => (to, to),
        1 => (to, to + 1),
        _ => (from, to + 1),
    };
    sh.lists[at].write().unwrap().push(now);
    sh.list_beg[at].fetch_add(1, SeqCst);
    let done = match (by, what) {
        (By::Db(db), 0) => {
            db.delete(&k);
            true
        }
        (By::Db(db), 1) => {
            db.put(&k, &v);
            true
        }
        (By::Db(db), _) if g.pct(20) => {
            let mut t = db.begin();
            t.append(&k, &v);
            t.commit().unwrap();
            true
        }
        (By::Db(db), _) => {
            db.append(&k, &v);
            true
        }
        (By::Handle(r), 0) => until(sh, || r.delete(&k)),
        (By::Handle(r), 1) if g.pct(50) => until(sh, || {
            let mut old = Vec::new();
            let done = r.rmw(&k, &v, |x: &[u8]| old.push(val(x, "an rmw of a list").n))?;
            assert!(
                !done || old.iter().copied().eq(from..to),
                "an rmw of a list hands over {old:?}, not {from}..{to}"
            );
            Ok(done)
        }),
        (By::Handle(r), 1) => until(sh, || r.put(&k, &v)),
        (By::Handle(r), _) => until(sh, || r.append(&k, &v)),
    };
    if !done {
        return false;
    }
    sh.list_end[at].fetch_add(1, SeqCst);
    m.lists[l] = now;
    true
}

fn count_up(sh: &Sh, r: &Reader, g: &mut Rng) -> bool {
    let j = g.below(COUNTERS as u64) as usize;
    let k = ck(j);
    sh.counting[j].fetch_add(1, SeqCst);
    let done = until(sh, || loop {
        let mut was = None;
        r.read_all(&k, |v: &[u8]| was = Some(v.to_vec())).unwrap();
        let n = was.as_deref().map_or(0, |v| val(v, "a counter").n);
        let v = value(n + 1, sh.life, sh.clock.fetch_add(1, SeqCst), 12);
        match r.put_if(&k, was.as_deref(), &v)? {
            CondWrite::Applied => break Ok(true),
            CondWrite::Full => break Ok(false),
            CondWrite::Refused => {}
        }
    });
    if done {
        sh.counted[j].fetch_add(1, SeqCst);
    }
    done
}

fn handle(sh: Arc<Sh>, mut r: Reader, mut m: Mine, seed: u64) -> Mine {
    let mut g = Rng::new(seed);
    while !sh.stop.load(SeqCst) {
        // What it does for a while.
        let until_then = Instant::now() + Duration::from_millis(1 + g.below(40));
        let mode = if sh.idle.load(SeqCst) {
            3 + g.below(2)
        } else {
            g.below(5)
        };
        while Instant::now() < until_then && !sh.stop.load(SeqCst) {
            let w = match mode {
                0 | 1 => g.below(100),
                2 => g.below(140),
                3 => 110,
                _ => 200,
            };
            let on = match w {
                0..=49 => write_reg(&sh, &mut By::Handle(&r), &mut m, &mut g),
                50..=74 => write_seq(&sh, &mut By::Handle(&r), &mut m),
                75..=89 => write_list(&sh, &mut By::Handle(&r), &mut m, &mut g),
                90..=99 => count_up(&sh, &r, &mut g),
                100..=139 => {
                    if let Some(n) = read(&sh, &r, &mut g, true) {
                        r = n;
                    }
                    true
                }
                _ => {
                    std::thread::sleep(Duration::from_micros(300));
                    true
                }
            };
            sh.ops[9].fetch_add(1, SeqCst);
            if !on {
                return m;
            }
        }
    }
    m
}

fn reader(sh: Arc<Sh>, mut r: Reader, seed: u64) {
    let mut g = Rng::new(seed);
    while !sh.stop.load(SeqCst) {
        if let Some(n) = read(&sh, &r, &mut g, true) {
            r = n;
        }
    }
}

fn draw(g: &mut Rng, write: bool) -> Options {
    let d = Options::default();
    let mut o = Options {
        sync: if write {
            SyncPolicy::Unlogged
        } else {
            g.of(&[
                SyncPolicy::Always,
                SyncPolicy::Explicit,
                SyncPolicy::EveryN(7),
                SyncPolicy::Unlogged,
            ])
        },
        atomicity: if write {
            Atomicity::Write
        } else {
            Atomicity::Batch
        },
        seal_bytes: g.of(&[128 << 10, 512 << 10, 4 << 20, 32 << 20]),
        ..d.clone()
    };
    if g.pct(75) {
        o.shared_table_bytes = g.of(&[d.shared_table_bytes, 256 << 10, 2 << 20, 16 << 20]);
        o.shared_index_slots = g.of(&[d.shared_index_slots, d.shared_index_slots, 1000, 100_000]);
        o.inline_bytes = g.of(&[256, 0, 8, 4096, 65536]);
        o.l0_trigger = g.of(&[4, 1, 2, 8]);
        o.partition_on_flush = g.pct(75);
        o.partition_bytes = g.of(&[None, Some(64 << 20), Some(256 << 10), Some(64 << 10)]);
        o.read_advice = g.of(&[
            ReadAdvice::Adaptive,
            ReadAdvice::Random,
            ReadAdvice::Prefetch,
            ReadAdvice::Normal,
        ]);
        o.scan_block_cache = g.pct(80);
        o.scan_cache_bytes = g.of(&[d.scan_cache_bytes, 64 << 10, 1 << 20]);
        o.upkeep = g.of(&[
            d.upkeep,
            d.upkeep,
            Upkeep::Inline,
            Upkeep::Background(1),
            Upkeep::Background(2),
        ]);
        o.zpages = g.of(&[ZPages::Auto, ZPages::Always, ZPages::Off]);
        o.key_check = g.of(&[KeyCheck::AtOpen, KeyCheck::AtFirstRead, KeyCheck::Never]);
        o.memory_budget = g.of(&[None, None, Some(32 << 20), Some(128 << 20)]);
        o.seal_sync_every = g.of(&[d.seal_sync_every, 0, 1 << 20]);
    }
    o
}

fn ciphered(o: Options, yes: bool, cache: u64) -> Options {
    if !yes {
        return o;
    }
    Options {
        encryption: supdb::Encryption::Cipher(
            supdb::StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new)
                .key_id(1)
                .cache_bytes(cache),
        ),
        ..o
    }
}

fn scratch(seed: u64) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cw-{}-{seed}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// What a store holds, walked whole.
fn all(r: &Reader, how: &str) -> Walk {
    let mut w = Walk::default();
    r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| w.take(k, v, how))
        .unwrap();
    w
}

/// The `Db`'s thread for one life.
fn main_thread(
    sh: &Arc<Sh>,
    m: &mut Mine,
    g: &mut Rng,
    top: &Path,
    secs: f64,
    fix: &dyn Fn(Options) -> Options,
    cipher: bool,
    lo: &mut At,
) {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    let mut ord = unpacked(sh.ord_end.load(SeqCst));
    while Instant::now() < end && !sh.stop.load(SeqCst) {
        let until_then = Instant::now() + Duration::from_millis(1 + g.below(30));
        let mode = g.below(8);
        sh.idle.store(g.pct(if mode < 2 { 70 } else { 35 }), SeqCst);
        let mut held = sh.db.lock().unwrap();
        let db = held.as_mut().unwrap();
        while Instant::now() < until_then {
            match mode {
                0 | 1 => {
                    // In order, past every key.
                    let n = 1 + g.below(300);
                    if ord.1 > 30_000 {
                        sh.ord_beg.store(packed((ord.0 + 1, 0)), SeqCst);
                        for i in 0..ord.1 {
                            db.delete(&ok(ord.0, i));
                        }
                        ord = (ord.0 + 1, 0);
                        sh.ord_end.store(packed(ord), SeqCst);
                    }
                    sh.ord_beg.store(packed((ord.0, ord.1 + n)), SeqCst);
                    let how = g.below(4);
                    let stamp = sh.clock.fetch_add(1, SeqCst);
                    let wide = 120 + (ord.0 % 3) as usize * 30;
                    let of = |i: u64| value(i, sh.life, stamp, wide + (i / 1000 % 3) as usize);
                    match how {
                        0 => {
                            let kv: Vec<(Vec<u8>, Vec<u8>)> =
                                (ord.1..ord.1 + n).map(|i| (ok(ord.0, i), of(i))).collect();
                            let it: Vec<(&[u8], &[u8])> =
                                kv.iter().map(|(k, v)| (&k[..], &v[..])).collect();
                            db.append_batch(&it);
                        }
                        1 => {
                            for i in ord.1..ord.1 + n {
                                db.put(&ok(ord.0, i), &of(i));
                            }
                        }
                        _ => {
                            for i in ord.1..ord.1 + n {
                                db.append(&ok(ord.0, i), &of(i));
                                if g.pct(1) {
                                    sh.ord_end.store(packed((ord.0, i + 1)), SeqCst);
                                }
                            }
                        }
                    }
                    ord.1 += n;
                    sh.ord_end.store(packed(ord), SeqCst);
                    if g.pct(60) {
                        db.commit().unwrap();
                    }
                }
                2 | 3 => {
                    write_reg(sh, &mut By::Db(db), m, g);
                    write_seq(sh, &mut By::Db(db), m);
                    write_list(sh, &mut By::Db(db), m, g);
                    if g.pct(20) {
                        db.commit().unwrap();
                    }
                }
                4 => {
                    read(sh, db, g, false);
                    if g.pct(30) {
                        db.commit().unwrap();
                    }
                }
                5 => {
                    db.commit().unwrap();
                    std::thread::yield_now();
                }
                6 => {
                    let now = sh.ended_at();
                    match g.below(20) {
                        0..=5 => db.seal().unwrap(),
                        6..=8 => {
                            db.flush().unwrap();
                            *lo = now;
                        }
                        9..=12 => {
                            db.sync().unwrap();
                            *lo = now;
                        }
                        13 => db.settle().unwrap(),
                        14 | 15 if !cipher => {
                            let to = top.join("copy");
                            db.checkpoint(&to).unwrap();
                            let hi = sh.begun_at();
                            // What had returned before the call stands for
                            // what the copy holds at least.
                            let of_batch = g.pct(50);
                            let o = fix(draw(g, of_batch));
                            let d = Db::open(&to, o).unwrap();
                            let w = all(&d, "a checkpoint");
                            w.held(sh, &now, &hi, b"", None, "a checkpoint");
                            w.of_one_moment(sh, "a checkpoint");
                            drop(d);
                            std::fs::remove_dir_all(&to).unwrap();
                            *lo = now;
                        }
                        16 => {
                            db.rollback().unwrap();
                        }
                        _ => {
                            drop(db.writer().unwrap());
                        }
                    }
                    break;
                }
                _ => {
                    drop(held);
                    std::thread::sleep(Duration::from_millis(g.below(6)));
                    held = sh.db.lock().unwrap();
                    break;
                }
            }
            sh.ops[10].fetch_add(1, SeqCst);
        }
        drop(held);
        std::thread::yield_now();
    }
}

fn run(seed: u64) -> [u64; 24] {
    let mut g = Rng::new(seed);
    let top = scratch(seed);
    let dir = top.join("store");
    let cipher = match env("CW_CIPHER", 2) {
        0 => false,
        1 => true,
        _ => g.pct(15),
    };
    let one_file = match env("CW_ONEFILE", 2) {
        0 => false,
        1 => true,
        _ => g.pct(20),
    };
    let cache = g.of(&[256 << 10, 4 << 20, 64 << 20]);
    let fix = move |o: Options| ciphered(Options { one_file, ..o }, cipher, cache);
    let mut ops = [0u64; 24];
    let secs = env("CW_LIFE_MS", 2000) as f64 / 1000.0;
    let mut mine: Vec<Mine> = (0..T)
        .map(|t| Mine {
            t,
            regs: vec![0; REGS / T],
            last: vec![None; REGS / T],
            seq: 0,
            lists: vec![(0, 0); LISTS],
        })
        .collect();
    let mut counters = vec![0u64; COUNTERS];
    let mut ord = (1u64, 0u64);
    let mut opts = fix(draw(&mut g, true));
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    for life in 1..=env("CW_LIVES", 3) {
        println!(
            "seed {seed} life {life}: seal {} table {} slots {} part {:?}/{} l0 {} cache {}/{} {:?} {:?} {:?} budget {:?} inline {} one {one_file} cipher {cipher}/{cache}",
            opts.seal_bytes, opts.shared_table_bytes, opts.shared_index_slots, opts.partition_bytes, opts.partition_on_flush, opts.l0_trigger,
            opts.scan_block_cache, opts.scan_cache_bytes, opts.upkeep, opts.zpages, opts.key_check, opts.memory_budget, opts.inline_bytes
        );
        let regs = |i: usize| mine[i % T].regs[i / T];
        let sh = Arc::new(Sh {
            life,
            stop: AtomicBool::new(false),
            clock: AtomicU64::new(1),
            reg_beg: (0..REGS).map(|i| AtomicU64::new(regs(i))).collect(),
            reg_end: (0..REGS).map(|i| AtomicU64::new(regs(i))).collect(),
            reg_base: (0..REGS).map(regs).collect(),
            seq_beg: (0..T).map(|t| AtomicU64::new(mine[t].seq)).collect(),
            seq_end: (0..T).map(|t| AtomicU64::new(mine[t].seq)).collect(),
            seq_base: (0..T).map(|t| mine[t].seq).collect(),
            ended: (0..T)
                .map(|_| (0..STAMPS).map(|_| AtomicU64::new(0)).collect())
                .collect(),
            lists: (0..T * LISTS)
                .map(|a| RwLock::new(vec![mine[a / LISTS].lists[a % LISTS]]))
                .collect(),
            list_beg: (0..T * LISTS).map(|_| AtomicU64::new(0)).collect(),
            list_end: (0..T * LISTS).map(|_| AtomicU64::new(0)).collect(),
            counted: counters.iter().map(|&n| AtomicU64::new(n)).collect(),
            counting: counters.iter().map(|&n| AtomicU64::new(n)).collect(),
            counter_base: counters.clone(),
            ord_beg: AtomicU64::new(packed(ord)),
            ord_end: AtomicU64::new(packed(ord)),
            waits: AtomicU64::new(0),
            idle: AtomicBool::new(false),
            db: Mutex::new(None),
            ops: Default::default(),
        });
        let mut ms = mine.drain(..);
        let mut own = ms.next().unwrap();
        let writers: Vec<_> = ms
            .by_ref()
            .map(|m| {
                let r = if g.pct(50) {
                    db.writer().unwrap()
                } else {
                    db.reader().unwrap()
                };
                let (s, sd) = (sh.clone(), g.next());
                std::thread::spawn(move || handle(s, r, m, sd))
            })
            .collect();
        drop(ms);
        let readers: Vec<_> = (0..1)
            .map(|_| {
                let (s, r, sd) = (sh.clone(), db.reader().unwrap(), g.next());
                std::thread::spawn(move || reader(s, r, sd))
            })
            .collect();
        let stays = db.reader().unwrap();
        *sh.db.lock().unwrap() = Some(db);
        let mut lo = sh.ended_at();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            main_thread(&sh, &mut own, &mut g, &top, secs, &fix, cipher, &mut lo)
        }));
        // The store ended with its handles writing, or behind them.
        let how = g.below(6);
        let take = |sh: &Sh| {
            sh.db
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap()
        };
        let beside = how % 2 == 0 && r.is_ok();
        let mut ended = None;
        if beside {
            let db = take(&sh);
            let before = sh.ended_at();
            match how {
                0 => {
                    db.close().unwrap();
                    lo = before;
                }
                2 => drop(db),
                _ => db.crash(),
            }
            ended = Some(());
        }
        sh.stop.store(true, SeqCst);
        let mut failed = r.is_err();
        let mut back = vec![own];
        for t in writers {
            match t.join() {
                Ok(m) => back.push(m),
                Err(_) => failed = true,
            }
        }
        for t in readers {
            failed |= t.join().is_err();
        }
        assert!(!failed, "seed {seed} life {life}: a thread failed");
        let hi = sh.begun_at();
        if ended.is_none() {
            let db = take(&sh);
            // Nobody writes: the store is what each thread knows of it, but
            // for the writes that were given up half way.
            let now = sh.ended_at();
            let w = all(&db, "at rest");
            w.held(&sh, &now, &hi, b"", None, "at rest");
            w.of_one_moment(&sh, "at rest");
            stays.snapshot();
            let was = all(&stays, "a snapshot kept past the store");
            was.held(&sh, &now, &hi, b"", None, "a snapshot at rest");
            match how {
                1 => {
                    db.close().unwrap();
                    lo = now;
                }
                3 => drop(db),
                _ => db.crash(),
            }
            let then = all(&stays, "a snapshot kept past the store");
            assert!(
                was.regs == then.regs
                    && was.seqs == then.seqs
                    && was.ords == then.ords
                    && was.lists == then.lists,
                "a snapshot kept past the store moved"
            );
        }
        for (a, b) in ops.iter_mut().zip(&sh.ops) {
            *a += b.load(SeqCst);
        }
        ops[11] += sh.waits.load(SeqCst);
        ops[12] += sh
            .seq_end
            .iter()
            .zip(&sh.seq_base)
            .map(|(a, b)| a.load(SeqCst) - b)
            .sum::<u64>();
        ops[13] += hi.ord.1;
        drop(stays);
        // And opened again: a store of one moment, at or past the last that
        // was made durable.
        let as_write = g.pct(80);
        opts = fix(draw(&mut g, as_write));
        db = Db::open(&dir, opts.clone()).unwrap();
        let w = all(&db, "reopened");
        let text = format!("reopened after end {how} in life {life}");
        w.held(&sh, &lo, &hi, b"", None, &text);
        let p = w.of_one_moment(&sh, &text);
        // From here the store is this.
        back.sort_by_key(|m| m.t);
        for (t, m) in back.iter_mut().enumerate() {
            m.seq = p[t];
            for (at, x) in m.regs.iter_mut().enumerate() {
                let i = at * T + t;
                match w.regs.iter().find(|y| y.0 == i) {
                    Some(y) => {
                        *x = y.1.n;
                        let mut b = None;
                        db.read_all(&rk(i), |v: &[u8]| b = Some(v.to_vec()))
                            .unwrap();
                        m.last[at] = b;
                    }
                    None => {
                        // A delete between the two: any of them reads alike.
                        *x = (lo.regs[i]..=hi.regs[i])
                            .rev()
                            .find(|&n| is_del(n))
                            .unwrap();
                        m.last[at] = None;
                    }
                }
            }
            for l in 0..LISTS {
                let got = w.lists.iter().find(|x| x.0 == t * LISTS + l);
                m.lists[l] = match got {
                    Some((_, v)) => (v[0], v[v.len() - 1] + 1),
                    None => {
                        let h = sh.lists[t * LISTS + l].read().unwrap();
                        let (a, b) = (
                            lo.lists[t * LISTS + l] as usize,
                            hi.lists[t * LISTS + l] as usize,
                        );
                        *h[a..=b.min(h.len() - 1)]
                            .iter()
                            .rev()
                            .find(|x| x.0 == x.1)
                            .unwrap()
                    }
                };
            }
        }
        for (j, c) in counters.iter_mut().enumerate() {
            *c = w.counters.iter().find(|x| x.0 == j).map_or(0, |x| x.1.n);
        }
        // The ordered keys begun again under a generation nobody used.
        let gens: std::collections::BTreeSet<u64> = w.ords.iter().map(|x| x.0).collect();
        for &(a, i) in &w.ords {
            db.delete(&ok(a, i));
        }
        ord = (gens.last().copied().unwrap_or(ord.0).max(hi.ord.0) + 1, 0);
        db.commit().unwrap();
        mine = back;
        if !as_write {
            // A life of batches says it holds the same, and is closed.
            db.close().unwrap();
            opts = fix(draw(&mut g, true));
            db = Db::open(&dir, opts.clone()).unwrap();
            let again = all(&db, "opened again");
            assert!(
                again.regs == w.regs
                    && again.seqs == w.seqs
                    && again.lists == w.lists
                    && again.ords.is_empty(),
                "a store closed and opened again is another"
            );
        }
        let _ = &sh.counter_base;
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&top);
    ops
}

#[test]
fn cw() {
    let (from, to) = (env("CW_FROM", 1), env("CW_TO", 3));
    let t0 = Instant::now();
    let mut all = [0u64; 24];
    for seed in from..to {
        for (a, b) in all.iter_mut().zip(run(seed)) {
            *a += b;
        }
    }
    println!(
        "CW seeds {from}..{to} in {:?}: points {} scans {} ranges {} cursors {} pages {} snapshots {} toggles {} claims {} prefixes {} handle ops {} db ops {} waits {} seq {} ord {}",
        t0.elapsed(), all[0], all[1], all[2], all[3], all[4], all[5], all[6], all[7], all[8], all[9], all[10], all[11], all[12], all[13]
    );
}
