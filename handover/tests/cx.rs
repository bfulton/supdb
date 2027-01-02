//! A store of batches under every mode, every read form and every call that
//! makes a store durable at once, each read held to one commit.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use supdb::{
    Atomicity, Db, Isolation, KeyCheck, Options, ReadAdvice, Reader, SyncPolicy, Upkeep, ZPages,
};

const G: usize = 10;
const M: usize = 5;
const L: usize = 4;
const POISON: u64 = 1 << 63;

struct Rng(u64);
impl Rng {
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
    fn of<T: Copy>(&mut self, v: &[T]) -> T {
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

/// The store at one commit.
#[derive(Clone, PartialEq, Debug, Default)]
struct St {
    g: [u64; G],
    l: [(u64, u64); L],
    /// The generations of ordered keys that stand, each with its keys.
    o: Arc<Vec<(u64, u64)>>,
}

impl St {
    fn gen(&self, gen: u64) -> u64 {
        self.o.iter().find(|x| x.0 == gen).map_or(0, |x| x.1)
    }
    fn ordered(&self) -> u64 {
        self.o.iter().map(|x| x.1).sum()
    }
}

fn gk(g: usize, m: usize) -> Vec<u8> {
    let p = [b'a', b'f', b'm', b't', b'y'][m];
    let mut k = vec![p];
    match g % 3 {
        0 => k.extend(format!("{g:02}").bytes()),
        1 => k.extend(format!("-a-common-prefix-of-the-keys-{g:02}-and-more").bytes()),
        _ => {
            k.extend(format!("{g:02}").bytes());
            k.extend([0xff, 0, 0xff]);
        }
    }
    k
}
fn lk(l: usize) -> Vec<u8> {
    format!("h-list-{l}").into_bytes()
}
fn ok(gen: u64, i: u64) -> Vec<u8> {
    format!("zz{gen:06}{i:07}").into_bytes()
}

fn value(n: u64, len: usize) -> Vec<u8> {
    let mut v = n.to_le_bytes().to_vec();
    v.resize(8 + len, n as u8);
    v
}
fn len_of(n: u64, m: u64) -> usize {
    let h = (n.wrapping_mul(31).wrapping_add(m)).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40;
    match h % 200 {
        0 => 70_000,
        1..=5 => 5_000,
        6..=15 => 300,
        16..=25 => 0,
        26..=60 => (h % 97) as usize,
        _ => 92,
    }
}
fn number(v: &[u8], what: &str) -> u64 {
    assert!(v.len() >= 8, "{what}: a value of {} bytes", v.len());
    let n = u64::from_le_bytes(v[..8].try_into().unwrap());
    assert!(
        v[8..].iter().all(|&b| b == n as u8),
        "{what}: torn, {n:#x}: {:?}",
        &v[..v.len().min(64)]
    );
    n
}

#[derive(Clone, Debug)]
enum Obs {
    G(usize, usize, u64),
    L(usize, Vec<u64>),
    C(usize, u64),
    /// Of a generation, the keys from one on: one past the last.
    O(u64, u64, u64),
    K(u64, u64, bool),
    Full(St),
}

fn fits(s: &St, o: &Obs) -> bool {
    match o {
        Obs::G(g, _, n) => s.g[*g] == *n,
        Obs::L(l, v) => v.iter().copied().eq(s.l[*l].0..s.l[*l].1),
        Obs::C(l, n) => s.l[*l].1 - s.l[*l].0 == *n,
        Obs::O(gen, from, to) => *to == s.gen(*gen).max(*from),
        Obs::K(gen, i, there) => (*i < s.gen(*gen)) == *there,
        Obs::Full(f) => s == f,
    }
}

struct Sh {
    stop: AtomicBool,
    hist: RwLock<Vec<St>>,
    begun: AtomicUsize,
    done: AtomicUsize,
    ops: [AtomicU64; 12],
}

impl Sh {
    fn held(&self, lo: usize, obs: &[Obs], how: &str) {
        let hi = self.begun.load(SeqCst);
        let hist = self.hist.read().unwrap();
        if hist[lo..=hi].iter().any(|s| obs.iter().all(|o| fits(s, o))) {
            return;
        }
        let not: Vec<(usize, String)> = (lo..=hi)
            .map(|i| {
                let bad: Vec<&Obs> = obs.iter().filter(|o| !fits(&hist[i], o)).collect();
                (
                    i,
                    format!("{} do not fit, first {:?}", bad.len(), bad.first()),
                )
            })
            .take(8)
            .collect();
        let one: Vec<String> = obs
            .iter()
            .filter(|o| !hist[lo..=hi].iter().any(|s| fits(s, o)))
            .map(|o| {
                let at: Vec<usize> = (0..hist.len())
                    .rev()
                    .filter(|&i| fits(&hist[i], o))
                    .take(3)
                    .collect();
                format!("{o:?} fits none of them, but {at:?}")
            })
            .take(6)
            .collect();
        self.stop.store(true, SeqCst);
        panic!(
            "{how}: {} things seen fit no one commit of {lo}..={hi}: {not:?}; {one:?}; the state at {lo}: {:?}",
            obs.len(),
            hist[lo]
        );
    }
}

fn group_of(k: &[u8]) -> Option<(usize, usize)> {
    (0..G)
        .flat_map(|g| (0..M).map(move |m| (g, m)))
        .find(|&(g, m)| gk(g, m) == k)
}

/// What a walk handed over, kept as it comes.
#[derive(Default)]
struct Walk {
    g: Vec<(usize, usize, u64)>,
    l: [Vec<u64>; L],
    o: Vec<(u64, u64)>,
    last: Vec<u8>,
    n: u64,
}
impl Walk {
    fn take(&mut self, k: &[u8], v: &[u8], how: &str) {
        assert!(
            self.last.as_slice() <= k,
            "{how}: out of order at {:?}",
            String::from_utf8_lossy(k)
        );
        let again = self.last.as_slice() == k;
        let n = number(v, how);
        self.n += 1;
        if k.starts_with(b"zz") {
            assert!(!again, "{how}: two values of an ordered key");
            let gen: u64 = std::str::from_utf8(&k[2..8]).unwrap().parse().unwrap();
            let i: u64 = std::str::from_utf8(&k[8..]).unwrap().parse().unwrap();
            assert_eq!(n, i, "{how}: an ordered key's value");
            match self.o.last_mut() {
                Some(x) if x.0 == gen => {
                    assert_eq!(x.1, i, "{how}: a hole in generation {gen}");
                    x.1 += 1;
                }
                _ => {
                    assert_eq!(i, 0, "{how}: generation {gen} begins late");
                    self.o.push((gen, 1));
                }
            }
        } else if k.starts_with(b"h-list-") {
            self.l[(k[7] - b'0') as usize].push(n);
        } else {
            let (g, m) = group_of(k).unwrap_or_else(|| panic!("{how}: an unknown key {k:?}"));
            assert!(!again, "{how}: two values of {k:?}");
            self.g.push((g, m, n));
        }
        self.last.clear();
        self.last.extend_from_slice(k);
    }
    /// Of a walk of every key below the ordered ones.
    fn obs(&self) -> Vec<Obs> {
        let mut out = Vec::new();
        for g in 0..G {
            for m in 0..M {
                let n = self
                    .g
                    .iter()
                    .find(|x| (x.0, x.1) == (g, m))
                    .map_or(0, |x| x.2);
                out.push(Obs::G(g, m, n));
            }
        }
        for (l, v) in self.l.iter().enumerate() {
            out.push(Obs::L(l, v.clone()));
        }
        out
    }
    /// Of a walk of every key.
    fn whole(&self) -> Vec<Obs> {
        let mut out = self.obs();
        let mut s = St::default();
        for &(g, _, n) in &self.g {
            s.g[g] = n;
        }
        for (l, v) in self.l.iter().enumerate() {
            s.l[l] = (
                v.first().copied().unwrap_or(0),
                v.last().map_or(0, |x| x + 1),
            );
        }
        for &(gen, n) in &self.o {
            out.push(Obs::O(gen, 0, n));
        }
        out.push(Obs::C(0, self.l[0].len() as u64));
        out
    }
}

fn one(r: &Reader, k: &[u8], how: &str) -> u64 {
    let mut got = None;
    let n = r
        .read_all(k, |v: &[u8]| {
            assert!(got.is_none(), "{how}: two values of {k:?}");
            got = Some(number(v, how));
        })
        .unwrap();
    assert_eq!(n, u64::from(got.is_some()));
    got.unwrap_or(0)
}
fn many(r: &Reader, k: &[u8], how: &str) -> Vec<u64> {
    let mut got = Vec::new();
    r.read_all(k, |v: &[u8]| got.push(number(v, how))).unwrap();
    got
}

fn point(r: &Reader, g: &mut Rng, at: &St, how: &str) -> Obs {
    match g.below(10) {
        0..=5 => {
            let (a, m) = (g.below(G as u64) as usize, g.below(M as u64) as usize);
            Obs::G(a, m, one(r, &gk(a, m), how))
        }
        6 => {
            let l = g.below(L as u64) as usize;
            Obs::L(l, many(r, &lk(l), how))
        }
        7 => {
            let l = g.below(L as u64) as usize;
            Obs::C(l, r.count(&lk(l)).unwrap())
        }
        _ => {
            let Some(&(gen, n)) = at.o.get(g.below(at.o.len().max(1) as u64) as usize) else {
                return Obs::G(0, 0, one(r, &gk(0, 0), how));
            };
            // By the end most often, where a batch in the making lies.
            let i = if g.pct(70) {
                n + g.below(30)
            } else {
                g.below(n + 3)
            };
            let got = one_ord(r, gen, i, how);
            Obs::K(gen, i, got)
        }
    }
}
fn one_ord(r: &Reader, gen: u64, i: u64, how: &str) -> bool {
    let mut got = false;
    r.read_all(&ok(gen, i), |v: &[u8]| {
        assert!(!got, "{how}: two values of an ordered key");
        assert_eq!(number(v, how), i);
        got = true;
    })
    .unwrap();
    got
}

fn reader(mut r: Reader, sh: Arc<Sh>, seed: u64, me: usize, most: u64) {
    let mut g = Rng(seed | 1);
    for _ in 0..4 {
        g.next();
    }
    let now = |sh: &Sh| {
        let lo = sh.done.load(SeqCst);
        let s = sh.hist.read().unwrap()[lo].clone();
        (lo, s)
    };
    let low = b"zz".to_vec();
    while !sh.stop.load(SeqCst) {
        let (lo, at) = now(&sh);
        let what = g.below(100);
        let op = match what {
            0..=7 if at.ordered() <= most => {
                let mut w = Walk::default();
                r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
                    w.take(k, v, "a scan of everything")
                })
                .unwrap();
                sh.held(lo, &w.whole(), "a scan of everything");
                0
            }
            0..=17 => {
                let mut w = Walk::default();
                r.scan_range(b"", &low, usize::MAX, |k: &[u8], v: &[u8]| {
                    w.take(k, v, "a range")
                })
                .unwrap();
                sh.held(lo, &w.obs(), "a range");
                1
            }
            18..=47 => {
                for _ in 0..8 {
                    let (lo, at) = now(&sh);
                    let o = point(&r, &mut g, &at, "a point read");
                    sh.held(lo, &[o], "a point read");
                }
                2
            }
            48..=55 => {
                let mut obs = Vec::new();
                r.scan_prefix(
                    [b"a".as_slice(), b"f", b"y"][g.below(3) as usize],
                    usize::MAX,
                    |k: &[u8], v: &[u8]| {
                        let (a, m) = group_of(k).expect("a group's key");
                        obs.push(Obs::G(a, m, number(v, "a scan with reads inside")));
                        let m = g.below(M as u64) as usize;
                        obs.push(Obs::G(a, m, one(&r, &gk(a, m), "inside a scan")));
                        if g.pct(20) {
                            obs.push(point(&r, &mut g, &at, "inside a scan"));
                        }
                        if g.pct(5) {
                            let mut w = Walk::default();
                            r.scan_range(b"", &low, usize::MAX, |k: &[u8], v: &[u8]| {
                                w.take(k, v, "a range in a scan")
                            })
                            .unwrap();
                            obs.extend(w.obs());
                        }
                    },
                )
                .unwrap();
                sh.held(lo, &obs, "a scan with reads inside");
                3
            }
            56..=62 => {
                let mut obs = Vec::new();
                let mut w = Walk::default();
                let mut whole = true;
                {
                    let mut c = r.cursor(b"", usize::MAX);
                    let pause = g.pct(20);
                    // A cursor that has answered its end holds nothing.
                    let mut stands = false;
                    while let Some((k, v)) = c.next_value().unwrap() {
                        if k.starts_with(b"zz") {
                            stands = true;
                            break;
                        }
                        w.take(k, v, "a cursor");
                        if g.pct(10) {
                            obs.push(point(&r, &mut g, &at, "beside a cursor"));
                        }
                        if g.pct(1) {
                            whole = false;
                            stands = true;
                            break;
                        }
                        if pause && g.pct(3) {
                            std::thread::sleep(Duration::from_micros(g.below(2000)));
                        }
                    }
                    if stands && g.pct(50) {
                        obs.push(point(&r, &mut g, &at, "beside a cursor at its end"));
                    }
                }
                if whole {
                    obs.extend(w.obs());
                } else {
                    obs.extend(w.g.iter().map(|&(a, m, n)| Obs::G(a, m, n)));
                }
                sh.held(lo, &obs, "a cursor");
                4
            }
            63..=72 => {
                if g.pct(50) {
                    r.snapshot();
                } else {
                    r.set_isolation(Isolation::Snapshot);
                }
                let mut obs = Vec::new();
                let hi = sh.begun.load(SeqCst);
                for round in 0..1 + g.below(3) {
                    if round > 0 {
                        std::thread::sleep(Duration::from_micros(g.below(6000)));
                    }
                    for _ in 0..6 {
                        obs.push(point(&r, &mut g, &at, "a snapshot"));
                    }
                    let mut w = Walk::default();
                    if at.ordered() <= most && g.pct(30) {
                        r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
                            w.take(k, v, "a snapshot's scan")
                        })
                        .unwrap();
                        obs.extend(w.whole());
                    } else if g.pct(50) {
                        r.scan_range(b"", &low, usize::MAX, |k: &[u8], v: &[u8]| {
                            w.take(k, v, "a snapshot's range")
                        })
                        .unwrap();
                        obs.extend(w.obs());
                    } else {
                        let mut from = Vec::new();
                        let page = 1 + g.below(30) as usize;
                        loop {
                            let p = r
                                .scan_page(&from, page, |k: &[u8], v: &[u8]| {
                                    if !k.starts_with(b"zz") {
                                        w.take(k, v, "a snapshot's pages")
                                    }
                                })
                                .unwrap();
                            match p.next {
                                Some(n) if !n.starts_with(b"zz") => from = n,
                                _ => break,
                            }
                        }
                        obs.extend(w.obs());
                    }
                }
                if g.pct(50) {
                    r.release();
                } else {
                    r.set_isolation(Isolation::Latest);
                }
                let hist = sh.hist.read().unwrap();
                let fits_one = hist[lo..=hi].iter().any(|s| obs.iter().all(|o| fits(s, o)));
                drop(hist);
                if !fits_one {
                    sh.held(lo, &obs, "a snapshot");
                    panic!("a snapshot of a commit past its call");
                }
                5
            }
            73..=82 => {
                let Some(&(gen, n)) = at.o.last() else {
                    continue;
                };
                let from = n.saturating_sub(g.below(200));
                let mut next = from;
                r.scan_range(
                    &ok(gen, from),
                    &ok(gen + 1, 0),
                    usize::MAX,
                    |k: &[u8], v: &[u8]| {
                        assert_eq!(k, ok(gen, next), "the ordered tail from {from}: a hole");
                        assert_eq!(number(v, "the ordered tail"), next);
                        next += 1;
                    },
                )
                .unwrap();
                sh.held(lo, &[Obs::O(gen, from, next)], "the ordered tail");
                6
            }
            83..=89 => {
                let mut from = Vec::new();
                let page = 1 + g.below(40) as usize;
                let mut last = Vec::new();
                loop {
                    let (lo, _) = now(&sh);
                    let mut w = Walk::default();
                    let p = r
                        .scan_page(&from, page, |k: &[u8], v: &[u8]| {
                            if !k.starts_with(b"zz") {
                                w.take(k, v, "a page")
                            }
                        })
                        .unwrap();
                    assert!(
                        last.is_empty() || w.last.is_empty() || w.last > last,
                        "a page went back"
                    );
                    last.clone_from(&w.last);
                    let mut obs: Vec<Obs> = w.g.iter().map(|&(a, m, n)| Obs::G(a, m, n)).collect();
                    for (l, v) in w.l.iter().enumerate().filter(|x| !x.1.is_empty()) {
                        obs.push(Obs::L(l, v.clone()));
                    }
                    sh.held(lo, &obs, "a page");
                    match p.next {
                        Some(n) if !n.starts_with(b"zz") => from = n,
                        _ => break,
                    }
                }
                7
            }
            90..=94 => {
                // What is staged may be seen, and dropped again.
                r.set_isolation(Isolation::Dirty);
                for _ in 0..g.below(6) {
                    let mut last = Vec::new();
                    r.scan(b"", 2000, |k: &[u8], v: &[u8]| {
                        number(v, "a dirty scan");
                        assert!(last.as_slice() <= k, "a dirty scan out of order");
                        last.clear();
                        last.extend_from_slice(k);
                    })
                    .unwrap();
                    let (a, m) = (g.below(G as u64) as usize, g.below(M as u64) as usize);
                    one(&r, &gk(a, m), "a dirty read");
                    many(&r, &lk(g.below(L as u64) as usize), "a dirty read");
                }
                r.set_isolation(Isolation::Latest);
                8
            }
            95..=96 => {
                let n = r.reader().unwrap();
                r = n;
                9
            }
            _ => {
                std::thread::sleep(Duration::from_micros(g.below(20_000) * u64::from(me == 2)));
                10
            }
        };
        sh.ops[op].fetch_add(1, SeqCst);
    }
}

fn draw(g: &mut Rng) -> Options {
    let d = Options::default();
    let sync = match env("CX_SYNC", 9) {
        0 => SyncPolicy::Always,
        1 => SyncPolicy::EveryN(1 + g.below(60) as u32),
        2 => SyncPolicy::Explicit,
        3 => SyncPolicy::Unlogged,
        _ => match g.below(6) {
            0 => SyncPolicy::Always,
            1 => SyncPolicy::EveryN(1 + g.below(60) as u32),
            2 | 3 => SyncPolicy::Explicit,
            _ => SyncPolicy::Unlogged,
        },
    };
    let mut o = Options {
        sync,
        atomicity: Atomicity::Batch,
        seal_bytes: g.of(&[64 << 10, 200 << 10, 1 << 20, 8 << 20, 32 << 20]),
        ..d.clone()
    };
    if g.pct(70) {
        o.inline_bytes = g.of(&[256, 0, 8, 4096, 65536]);
        o.l0_trigger = g.of(&[4, 1, 2, 8]);
        o.partition_on_flush = g.pct(75);
        o.partition_bytes = g.of(&[
            None,
            Some(64 << 20),
            Some(256 << 10),
            Some(64 << 10),
            Some(16 << 10),
        ]);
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
        o.wal_hold_bytes = g.of(&[d.wal_hold_bytes, 1 << 20, 4 << 20, 0]);
        o.seal_sync_every = g.of(&[d.seal_sync_every, 0, 1 << 20]);
        if g.pct(30) {
            o.segment.write_piece = g.of(&[64 << 10, 256 << 10, 1 << 20]);
        }
    }
    o.one_file = match env("CX_ONEFILE", 2) {
        0 => false,
        1 => true,
        _ => g.pct(25),
    };
    if env("CX_170", 0) == 1 && g.pct(70) {
        o.sync = SyncPolicy::Explicit;
        o.seal_bytes = g.of(&[8 << 20, 64 << 10, 200 << 10]);
        o.partition_bytes = Some(64 << 10);
        o.partition_on_flush = g.pct(50);
        o.l0_trigger = 4;
        o.scan_block_cache = true;
        o.scan_cache_bytes = 0;
        o.upkeep = Upkeep::Background(2);
        o.zpages = ZPages::Always;
        o.key_check = KeyCheck::AtFirstRead;
        o.memory_budget = Some(32 << 20);
        o.inline_bytes = 0;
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

fn whole(r: &Reader, how: &str) -> Vec<Obs> {
    let mut w = Walk::default();
    r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| w.take(k, v, how))
        .unwrap();
    let mut obs = w.whole();
    for g in 0..G {
        for m in 0..M {
            obs.push(Obs::G(g, m, one(r, &gk(g, m), how)));
        }
    }
    for l in 0..L {
        obs.push(Obs::L(l, many(r, &lk(l), how)));
    }
    obs
}

/// The store as the writer reads it, held to `at`.
fn own(db: &Db, at: &St, g: &mut Rng, most: u64, how: &str) {
    let mut obs = Vec::new();
    if g.pct(20) {
        let mut w = Walk::default();
        if at.ordered() <= most {
            db.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| w.take(k, v, how))
                .unwrap();
            obs.extend(w.whole());
        } else {
            db.scan_range(b"", b"zz", usize::MAX, |k: &[u8], v: &[u8]| {
                w.take(k, v, how)
            })
            .unwrap();
            obs.extend(w.obs());
        }
    }
    for _ in 0..4 {
        obs.push(point(db, g, at, how));
    }
    if let Some(&(gen, n)) = at.o.last() {
        obs.push(Obs::K(gen, n, one_ord(db, gen, n, how)));
        if n > 0 {
            obs.push(Obs::K(gen, n - 1, one_ord(db, gen, n - 1, how)));
        }
    }
    for o in &obs {
        assert!(
            fits(at, o),
            "{how}: the writer reads {o:?} where it holds {at:?}"
        );
    }
}

/// A batch staged over `s`: what it makes.
fn stage(db: &mut Db, s: &St, c: u64, g: &mut Rng, phase: u64, bad: bool) -> St {
    let mut w = s.clone();
    let n = if bad { POISON | c } else { c };
    if phase != 1 {
        for _ in 0..1 + g.below(3) {
            let a = g.below(G as u64) as usize;
            let mut order: Vec<usize> = (0..M).collect();
            if g.pct(50) {
                order.reverse();
            }
            if g.pct(8) {
                for m in order {
                    db.delete(&gk(a, m));
                }
                w.g[a] = 0;
                continue;
            }
            match g.below(4) {
                0 => {
                    let kv: Vec<(Vec<u8>, Vec<u8>)> = order
                        .iter()
                        .map(|&m| (gk(a, m), value(n, len_of(n, m as u64))))
                        .collect();
                    let it: Vec<(&[u8], &[u8])> =
                        kv.iter().map(|(k, v)| (&k[..], &v[..])).collect();
                    db.put_batch(&it);
                }
                1 => {
                    for m in order {
                        let k = gk(a, m);
                        let mut was = None;
                        db.read_all(&k, |v: &[u8]| was = Some(v.to_vec())).unwrap();
                        let v = value(n, len_of(n, m as u64));
                        assert!(!db.put_if(&k, Some(b"never"), b"never").unwrap());
                        assert!(
                            db.put_if(&k, was.as_deref(), &v).unwrap(),
                            "put_if of what was read"
                        );
                    }
                }
                _ => {
                    for m in order {
                        db.put(&gk(a, m), &value(n, len_of(n, m as u64)));
                    }
                }
            }
            w.g[a] = n;
        }
        for _ in 0..g.below(3) {
            let l = g.below(L as u64) as usize;
            let (from, to) = w.l[l];
            if to - from > 10 && g.pct(40) {
                if g.pct(50) {
                    db.delete(&lk(l));
                    w.l[l] = (to, to);
                } else {
                    db.put(&lk(l), &value(to, 20));
                    w.l[l] = (to, to + 1);
                }
            } else {
                let more = 1 + g.below(3);
                let kv: Vec<(Vec<u8>, Vec<u8>)> = (to..to + more)
                    .map(|i| (lk(l), value(i, len_of(i, 9) % 400)))
                    .collect();
                let it: Vec<(&[u8], &[u8])> = kv.iter().map(|(k, v)| (&k[..], &v[..])).collect();
                db.append_batch(&it);
                w.l[l] = (from, to + more);
            }
        }
    }
    if phase != 0 {
        let mut o = (*w.o).clone();
        let fresh = o.last().is_none_or(|x| x.1 > 4000);
        if fresh || g.pct(1) {
            let gen = o.last().map_or(1, |x| x.0 + 1);
            o.push((gen, 0));
            if o.len() > 4 {
                let (old, k) = o.remove(0);
                for i in 0..k {
                    db.delete(&ok(old, i));
                }
            }
        }
        let many = [1, 20, 200, 1000][g.below(4) as usize];
        let at = o.last_mut().unwrap();
        let (gen, from) = *at;
        let many = 1 + g.below(many);
        match g.below(3) {
            0 => {
                let kv: Vec<(Vec<u8>, Vec<u8>)> = (from..from + many)
                    .map(|i| (ok(gen, i), value(i, len_of(i, 3) % 500)))
                    .collect();
                let it: Vec<(&[u8], &[u8])> = kv.iter().map(|(k, v)| (&k[..], &v[..])).collect();
                db.append_batch(&it);
            }
            1 => {
                for i in from..from + many {
                    db.append(&ok(gen, i), &value(i, 92));
                }
            }
            _ => {
                for i in from..from + many {
                    db.put(&ok(gen, i), &value(i, 92));
                }
            }
        }
        at.1 += many;
        w.o = Arc::new(o);
    }
    w
}

fn scratch(seed: u64) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cx-{}-{seed}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(seed: u64) -> [u64; 12] {
    let mut g = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    for _ in 0..8 {
        g.next();
    }
    let top = scratch(seed);
    let dir = top.join("store");
    let most = 12_000;
    let cipher = match env("CX_CIPHER", 2) {
        0 => false,
        1 => true,
        _ => g.pct(20),
    };
    let one_file = env("CX_ONEFILE", 2) == 1 || (env("CX_ONEFILE", 2) == 2 && g.pct(25));
    let cache = g.of(&[256 << 10, 4 << 20, 64 << 20]);
    let fix = |o: Options| ciphered(Options { one_file, ..o }, cipher, cache);
    let mut opts = fix(draw(&mut g));
    let say = |o: &Options| {
        format!(
            "{:?} seal {} part {:?}/{} l0 {} cache {}/{} {:?} {:?} {:?} budget {:?} hold {} piece {} inline {} one {} cipher {cipher}",
            o.sync,
            o.seal_bytes,
            o.partition_bytes,
            o.partition_on_flush,
            o.l0_trigger,
            o.scan_block_cache,
            o.scan_cache_bytes,
            o.upkeep,
            o.zpages,
            o.key_check,
            o.memory_budget,
            o.wal_hold_bytes,
            o.segment.write_piece,
            o.inline_bytes,
            o.one_file
        )
    };
    let mut first = vec![St::default()];
    let mut ops = [0u64; 12];
    let lives = env("CX_LIVES", 3);
    let life = Duration::from_millis(env("CX_LIFE_MS", 1500));
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    for turn in 0..lives {
        println!("seed {seed} life {turn}: {}", say(&opts));
        let sh = Arc::new(Sh {
            stop: AtomicBool::new(false),
            hist: RwLock::new(std::mem::take(&mut first)),
            begun: AtomicUsize::new(0),
            done: AtomicUsize::new(0),
            ops: Default::default(),
        });
        let readers: Vec<_> = (0..3)
            .map(|t| {
                let (r, s) = (db.reader().unwrap(), sh.clone());
                let sd = seed.wrapping_mul(7919).wrapping_add(turn * 31 + t as u64);
                std::thread::spawn(move || reader(r, s, sd, t, most))
            })
            .collect();
        // One more, which holds a snapshot past the store's end.
        let stays = db.reader().unwrap();
        let mut kept: Option<(usize, Vec<Obs>)> = None;
        let end = Instant::now() + life;
        let mut phase = g.below(3);
        let mut flip = Instant::now();
        let mut synced = 0usize;
        let mut commits = 0u64;
        while Instant::now() < end
            && !sh.stop.load(SeqCst)
            && readers.iter().all(|t| !t.is_finished())
        {
            if flip.elapsed() > Duration::from_millis(40) {
                flip = Instant::now();
                phase = g.below(4);
            }
            if phase == 3 {
                std::thread::sleep(Duration::from_millis(g.below(5)));
                phase = g.below(3);
                continue;
            }
            let at = sh.hist.read().unwrap().last().unwrap().clone();
            let c = {
                let n = sh.hist.read().unwrap().len() as u64;
                // Above every number of the lives before.
                n + turn * 10_000_000 + 1
            };
            if g.pct(6) {
                // A batch that is dropped.
                let bad = stage(&mut db, &at, c, &mut g, phase, true);
                if g.pct(40) {
                    own(&db, &bad, &mut g, most, "staged to be dropped");
                }
                db.rollback().unwrap();
                own(&db, &at, &mut g, most, "behind a dropped batch");
            }
            if g.pct(4) {
                // A transaction that is given up.
                let mut t = db.begin();
                t.put(&gk(0, 0), &value(POISON | 1, 5));
                t.append(&lk(0), &value(POISON | 2, 5));
                t.append(&ok(999_999, 0), &value(POISON, 5));
                assert_eq!(t.count(&gk(0, 0)).unwrap(), 1);
                if g.pct(50) {
                    t.abort();
                }
            }
            let next = if g.pct(8) {
                // By a transaction.
                let mut w = at.clone();
                let a = g.below(G as u64) as usize;
                let mut t = db.begin();
                for m in 0..M {
                    t.put(&gk(a, m), &value(c, len_of(c, m as u64)));
                }
                w.g[a] = c;
                let l = g.below(L as u64) as usize;
                t.append(&lk(l), &value(w.l[l].1, 7));
                w.l[l].1 += 1;
                let mut n = 0;
                t.read_all(&lk(l), |v: &[u8]| n = number(v, "in a transaction"))
                    .unwrap();
                assert_eq!(n, w.l[l].1 - 1);
                {
                    sh.hist.write().unwrap().push(w.clone());
                    sh.begun.fetch_add(1, SeqCst);
                }
                t.commit().unwrap();
                sh.done.fetch_add(1, SeqCst);
                w
            } else {
                let w = stage(&mut db, &at, c, &mut g, phase, false);
                if g.pct(6) {
                    own(&db, &w, &mut g, most, "staged");
                }
                {
                    sh.hist.write().unwrap().push(w.clone());
                    sh.begun.fetch_add(1, SeqCst);
                }
                db.commit().unwrap();
                sh.done.fetch_add(1, SeqCst);
                w
            };
            commits += 1;
            if matches!(opts.sync, SyncPolicy::Always) {
                synced = sh.done.load(SeqCst);
            }
            if g.pct(5) {
                own(&db, &next, &mut g, most, "committed");
            }
            match g.below(1000) {
                0..=7 => db.seal().unwrap(),
                8..=12 => {
                    db.flush().unwrap();
                    synced = sh.done.load(SeqCst);
                }
                13..=27 => {
                    db.sync().unwrap();
                    synced = sh.done.load(SeqCst);
                }
                28..=30 => db.settle().unwrap(),
                31..=33 if !cipher => {
                    let to = top.join("copy");
                    db.checkpoint(&to).unwrap();
                    synced = sh.done.load(SeqCst);
                    let mut o = draw(&mut g);
                    o.one_file = one_file;
                    let d = Db::open(&to, o).unwrap();
                    for o in whole(&d, "a checkpoint") {
                        assert!(fits(&next, &o), "a checkpoint holds {o:?}, not {next:?}");
                    }
                    drop(d);
                    std::fs::remove_dir_all(&to).unwrap();
                }
                34..=60 => {
                    let lo = sh.done.load(SeqCst);
                    if let Some((_, was)) = kept.take() {
                        let now = whole(&stays, "a kept snapshot");
                        assert_eq!(
                            format!("{was:?}"),
                            format!("{now:?}"),
                            "a kept snapshot moved"
                        );
                        stays.release();
                    }
                    stays.snapshot();
                    if next.ordered() <= most {
                        kept = Some((lo, whole(&stays, "a kept snapshot")));
                    } else {
                        stays.release();
                    }
                }
                _ => {}
            }
        }
        sh.stop.store(true, SeqCst);
        let mut failed = false;
        for t in readers {
            failed |= t.join().is_err();
        }
        assert!(!failed, "seed {seed} life {turn}: a reader failed");
        for (a, b) in ops.iter_mut().zip(&sh.ops) {
            *a += b.load(SeqCst);
        }
        ops[11] += commits;
        let mut last = sh.done.load(SeqCst);
        // Staged and never committed: lost whichever way the store ends.
        if g.pct(30) {
            let at = sh.hist.read().unwrap()[last].clone();
            stage(&mut db, &at, 77, &mut g, 2, true);
            if g.pct(50) {
                db.rollback().unwrap();
            } else {
                // A close commits what is staged, which the model does not take.
                db.rollback().unwrap();
            }
        }
        let how = g.below(6);
        match how {
            0 => {
                db.close().unwrap();
                synced = last;
            }
            1 => {
                db.sync().unwrap();
                synced = last;
                drop(db);
            }
            _ => {
                // A process's death takes no commit of these.
                if matches!(opts.sync, SyncPolicy::Always | SyncPolicy::EveryN(_)) {
                    synced = last;
                }
                if how < 4 {
                    drop(db);
                } else {
                    db.crash();
                }
            }
        }
        if let Some((_, was)) = kept.take() {
            let now = whole(&stays, "a snapshot past the store's end");
            assert_eq!(
                format!("{was:?}"),
                format!("{now:?}"),
                "a snapshot past the store's end moved"
            );
        }
        drop(stays);
        opts = fix(draw(&mut g));
        db = Db::open(&dir, opts.clone()).unwrap();
        let obs = whole(&db, "reopened");
        let hist = sh.hist.read().unwrap();
        let at = (synced..=last)
            .rev()
            .find(|&i| obs.iter().all(|o| fits(&hist[i], o)));
        let Some(at) = at else {
            let bad: Vec<String> = obs
                .iter()
                .filter(|o| !fits(&hist[last], o))
                .map(|o| {
                    let at: Vec<usize> = (0..=last)
                        .rev()
                        .filter(|&i| fits(&hist[i], o))
                        .take(2)
                        .collect();
                    format!("{o:?} of {at:?}")
                })
                .take(5)
                .collect();
            panic!("seed {seed} life {turn}: reopened (end {how}) to no commit of {synced}..={last}: {bad:?}");
        };
        last = at;
        first = vec![hist[last].clone()];
    }
    drop(db);
    let _ = std::fs::remove_dir_all(Path::new(&top));
    ops
}

#[test]
fn cx() {
    let (from, to) = (env("CX_FROM", 1), env("CX_TO", 3));
    let t0 = Instant::now();
    let mut all = [0u64; 12];
    for seed in from..to {
        for (a, b) in all.iter_mut().zip(run(seed)) {
            *a += b;
        }
    }
    println!(
        "CX seeds {from}..{to} in {:?}: scans {} ranges {} point rounds {} nested {} cursors {} snapshots {} tails {} pages {} dirty {} claims {} waits {} commits {}",
        t0.elapsed(), all[0], all[1], all[2], all[3], all[4], all[5], all[6], all[7], all[8], all[9], all[10], all[11]
    );
}
