//! A store of single writes under every kind of use at once, by the public
//! interface alone.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use supdb::{Atomicity, CondWrite, Db, Isolation, Options, Reader, SyncPolicy};

const HANDLES: usize = 3;
const PAIRS: usize = 6;
const CTRS: usize = 3;
const TOKS: usize = 3;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 11) % n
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

/// `o`, under a cipher where the run asks for one.
fn ciphered(o: Options) -> Options {
    let o = Options {
        one_file: env("RV_ONEFILE", 0) == 1,
        ..o
    };
    if env("RV_CIPHER", 0) == 0 {
        return o;
    }
    Options {
        encryption: supdb::Encryption::Cipher(
            supdb::StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new)
                .key_id(1)
                .cache_bytes(env("RV_CACHE", 1 << 20)),
        ),
        ..o
    }
}

/// `o` with the documented options drawn by `seed`, where the run asks.
fn mixed(o: Options, seed: u64) -> Options {
    let o = ciphered(o);
    if env("RV_MIX", 0) == 0 {
        return o;
    }
    let mut g = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1);
    for _ in 0..5 {
        g.next();
    }
    let mut of = |n: u64| g.below(n) as usize;
    use supdb::{KeyCheck, ReadAdvice, Upkeep, ZPages};
    Options {
        inline_bytes: [256, 0, 8, 4096][of(4)],
        l0_trigger: [4, 1, 2, 8][of(4)],
        partition_on_flush: of(4) != 0,
        partition_bytes: [Some(64 << 20), Some(64 << 10), Some(16 << 10), None][of(4)],
        read_advice: [
            ReadAdvice::Adaptive,
            ReadAdvice::Random,
            ReadAdvice::Prefetch,
            ReadAdvice::Normal,
        ][of(4)],
        scan_block_cache: of(4) != 0,
        scan_cache_bytes: [o.scan_cache_bytes, 64 << 10][of(2)],
        upkeep: [
            o.upkeep,
            Upkeep::Inline,
            Upkeep::Background(1),
            Upkeep::Background(2),
        ][of(4)],
        zpages: [ZPages::Auto, ZPages::Always, ZPages::Off][of(3)],
        key_check: [KeyCheck::AtOpen, KeyCheck::AtFirstRead, KeyCheck::Never][of(3)],
        shared_index_slots: [0, 16, 64, 1024, 1 << 16][of(5)],
        memory_budget: [None, None, Some(32 << 20), Some(128 << 20)][of(4)],
        ..o
    }
}

fn value(n: u64, len: usize) -> Vec<u8> {
    let mut v = n.to_le_bytes().to_vec();
    v.resize(8 + len, n as u8);
    v
}

fn number(v: &[u8], what: &dyn Fn() -> String) -> u64 {
    assert!(v.len() >= 8, "{}: a value of {} bytes", what(), v.len());
    let n = u64::from_le_bytes(v[..8].try_into().unwrap());
    assert!(
        v[8..].iter().all(|&b| b == n as u8),
        "{}: torn, {n}: {:?}",
        what(),
        &v[..v.len().min(64)]
    );
    n
}

fn one(r: &Reader, k: &str) -> Option<u64> {
    let mut got = None;
    let n = r
        .read_all(k.as_bytes(), |v: &[u8]| {
            assert!(got.is_none(), "{k}: two values");
            got = Some(number(v, &|| k.to_string()));
        })
        .unwrap();
    assert_eq!(n, u64::from(got.is_some()), "{k}");
    got
}

fn many(r: &Reader, k: &str) -> Vec<u64> {
    let mut got = Vec::new();
    r.read_all(k.as_bytes(), |v: &[u8]| {
        got.push(number(v, &|| k.to_string()))
    })
    .unwrap();
    got
}

fn pair(t: usize, i: usize, end: char) -> String {
    format!("{end}-pair-{t}-{i}")
}

struct Sh {
    stop: AtomicBool,
    quiet: AtomicBool,
    gen: AtomicU64,
    applied: [AtomicU64; CTRS],
    beat: [AtomicU64; 8],
    refused: AtomicU64,
    wrote: AtomicU64,
    snaps: [AtomicU64; 4],
    back: Mutex<Vec<(usize, u64)>>,
    put: Mutex<Vec<(usize, u64)>>,
}

/// What a snapshot holds, held to being of one moment.
fn looked(r: &Reader, sh: &Sh, how: &str) -> Vec<(String, Vec<u64>)> {
    let mut all = Vec::new();
    let mut rev = Vec::new();
    for t in 0..=HANDLES {
        for i in 0..PAIRS {
            rev.push((t, i));
        }
    }
    if how.len() % 2 == 0 {
        rev.reverse();
    }
    for (t, i) in rev {
        let (ka, kz) = (pair(t, i, 'a'), pair(t, i, 'z'));
        let a = one(r, &ka).unwrap_or(0);
        let z = one(r, &kz).unwrap_or(0);
        assert!(
            a == z || a == z + 1,
            "{how}: a snapshot of no one moment: {ka} is {a}, {kz} is {z}"
        );
        all.push((ka, vec![a]));
        all.push((kz, vec![z]));
    }
    for t in 0..=HANDLES {
        let k = format!("m-list-{t}");
        let l = many(r, &k);
        assert!(
            l.windows(2).all(|w| w[1] == w[0] + 1),
            "{how}: a list with a hole: {l:?}"
        );
        assert_eq!(r.count(k.as_bytes()).unwrap(), l.len() as u64, "{how}: {k}");
        all.push((k, l));
    }
    // The ordered keys: a prefix of what the writer appended.
    let gen = sh.gen.load(SeqCst);
    let pre = format!("zz-{gen:08}-");
    let mut n = 0u64;
    r.scan_prefix(pre.as_bytes(), usize::MAX, |k: &[u8], v: &[u8]| {
        let at: u64 = std::str::from_utf8(&k[pre.len()..])
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(at, n, "{how}: a hole in the ordered keys");
        assert_eq!(number(v, &|| "ordered".into()), n);
        n += 1;
    })
    .unwrap();
    all.push((pre, vec![n]));
    // And by a scan.
    let mut by = HashMap::new();
    r.scan_prefix(b"a-pair-", usize::MAX, |k: &[u8], v: &[u8]| {
        by.insert(
            String::from_utf8(k.to_vec()).unwrap(),
            number(v, &|| "scan".into()),
        );
    })
    .unwrap();
    for (k, v) in all.iter().filter(|(k, _)| k.starts_with("a-pair")) {
        assert_eq!(
            by.get(k).copied().unwrap_or(0),
            v[0],
            "{how}: {k} by a scan and by a read"
        );
    }
    all
}

fn reader(r: Reader, sh: Arc<Sh>, me: usize, seed: u64, inside: bool) {
    let mut g = Rng(seed | 1);
    let mut last: HashMap<String, u64> = HashMap::new();
    while !sh.stop.load(SeqCst) {
        sh.beat[me].fetch_add(1, SeqCst);
        let hold = Duration::from_micros(g.below(4000));
        let how = if inside {
            g.below(4)
        } else {
            [0, 3][g.below(2) as usize]
        };
        match how {
            0 => {
                r.snapshot();
                let a = looked(&r, &sh, "outside");
                std::thread::sleep(hold);
                let gen = a
                    .iter()
                    .find(|(k, _)| k.starts_with("zz"))
                    .unwrap()
                    .0
                    .clone();
                let b = looked(&r, &sh, "outside.");
                for (k, v) in &b {
                    if k.starts_with("zz") && *k != gen {
                        continue;
                    }
                    let was = &a.iter().find(|(l, _)| l == k).unwrap().1;
                    assert_eq!(was, v, "a snapshot moved: {k}");
                }
                r.release();
                sh.snaps[0].fetch_add(1, SeqCst);
            }
            1 => {
                let mut first = true;
                let mut a = Vec::new();
                r.scan(b"", 3, |_: &[u8], _: &[u8]| {
                    if std::mem::take(&mut first) {
                        r.snapshot();
                        a = looked(&r, &sh, "inside a scan");
                    }
                })
                .unwrap();
                if !first {
                    std::thread::sleep(hold);
                    let gen = a
                        .iter()
                        .find(|(k, _)| k.starts_with("zz"))
                        .unwrap()
                        .0
                        .clone();
                    for (k, v) in looked(&r, &sh, "after the scan") {
                        if k.starts_with("zz") && k != gen {
                            continue;
                        }
                        let was = &a.iter().find(|(l, _)| *l == k).unwrap().1;
                        assert_eq!(*was, v, "a snapshot moved past its scan: {k}");
                    }
                }
                r.release();
                sh.snaps[1].fetch_add(1, SeqCst);
            }
            2 => {
                let mut c = r.cursor(b"", 50);
                let _ = c.next_value().unwrap();
                r.snapshot();
                let a = looked(&r, &sh, "beside a cursor");
                drop(c);
                std::thread::sleep(hold);
                let gen = a
                    .iter()
                    .find(|(k, _)| k.starts_with("zz"))
                    .unwrap()
                    .0
                    .clone();
                for (k, v) in looked(&r, &sh, "after the cursor") {
                    if k.starts_with("zz") && k != gen {
                        continue;
                    }
                    let was = &a.iter().find(|(l, _)| *l == k).unwrap().1;
                    assert_eq!(*was, v, "a snapshot moved past its cursor: {k}");
                }
                r.release();
                sh.snaps[2].fetch_add(1, SeqCst);
            }
            _ => {
                for _ in 0..20 {
                    let (t, i) = (
                        g.below(HANDLES as u64 + 1) as usize,
                        g.below(PAIRS as u64) as usize,
                    );
                    let (ka, kz) = (pair(t, i, 'a'), pair(t, i, 'z'));
                    let z = one(&r, &kz).unwrap_or(0);
                    let a = one(&r, &ka).unwrap_or(0);
                    assert!(a >= z, "{kz} read {z} and then {ka} {a}");
                    for (k, v) in [(ka, a), (kz, z)] {
                        let was = last.entry(k.clone()).or_insert(0);
                        assert!(v >= *was, "{k} went back from {was} to {v}");
                        *was = v;
                    }
                }
                let mut seen = Vec::new();
                r.scan_prefix(b"a-pair-", usize::MAX, |k: &[u8], v: &[u8]| {
                    seen.push((
                        String::from_utf8(k.to_vec()).unwrap(),
                        number(v, &|| "a scan".into()),
                    ));
                })
                .unwrap();
                for (k, v) in seen {
                    let was = last.entry(k.clone()).or_insert(0);
                    assert!(v >= *was, "{k} went back from {was} to {v} in a scan");
                    *was = v;
                }
                sh.snaps[3].fetch_add(1, SeqCst);
            }
        }
    }
}

fn until(sh: &Sh, mut f: impl FnMut() -> bool) {
    while !f() {
        sh.refused.fetch_add(1, SeqCst);
        if sh.stop.load(SeqCst) && std::thread::panicking() {
            return;
        }
        std::thread::sleep(Duration::from_micros(30));
    }
    sh.wrote.fetch_add(1, SeqCst);
}

fn writes(h: Reader, sh: Arc<Sh>, me: usize, seed: u64) {
    let mut g = Rng(seed | 1);
    let mut at = [0u64; PAIRS];
    let mut list = (1u64, 1u64);
    let mut tok = 0u64;
    let lens = |g: &mut Rng| match g.below(10) {
        0 => g.below(300) as usize,
        1 => 0,
        _ => 92,
    };
    while !sh.stop.load(SeqCst) {
        sh.beat[me].fetch_add(1, SeqCst);
        if sh.quiet.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        match g.below(100) {
            0..=59 => {
                let i = g.below(PAIRS as u64) as usize;
                let n = at[i] + 1;
                for end in ['a', 'z'] {
                    let k = pair(me, i, end);
                    let v = value(n, lens(&mut g));
                    match g.below(4) {
                        0 => {
                            // Inside a read of its own.
                            let mut done = false;
                            h.scan(b"", 1, |_: &[u8], _: &[u8]| {
                                if !done {
                                    done = h.put(k.as_bytes(), &v).unwrap();
                                    if done {
                                        assert_eq!(one(&h, &k), Some(n), "its own, nested");
                                    }
                                }
                            })
                            .unwrap();
                            if !done {
                                until(&sh, || h.put(k.as_bytes(), &v).unwrap());
                            }
                        }
                        1 => {
                            let mut old = None;
                            until(&sh, || {
                                h.rmw(k.as_bytes(), &v, |o: &[u8]| {
                                    assert!(old.is_none());
                                    old = Some(number(o, &|| k.clone()));
                                })
                                .unwrap()
                            });
                            assert_eq!(old.unwrap_or(0), n - 1, "{k}: what an rmw replaced");
                        }
                        2 => {
                            let c = h.cursor(b"", 5);
                            until(&sh, || h.put(k.as_bytes(), &v).unwrap());
                            assert_eq!(one(&h, &k), Some(n), "its own, beside a cursor");
                            drop(c);
                        }
                        _ => until(&sh, || h.put(k.as_bytes(), &v).unwrap()),
                    }
                    assert_eq!(one(&h, &k), Some(n), "its own write");
                }
                at[i] = n;
            }
            60..=74 => {
                let k = format!("m-list-{me}");
                let (from, to) = list;
                if to - from > 12 && g.below(3) == 0 {
                    until(&sh, || h.delete(k.as_bytes()).unwrap());
                    list = (to, to);
                    assert_eq!(h.count(k.as_bytes()).unwrap(), 0, "its own delete");
                } else {
                    let v = value(to, lens(&mut g));
                    until(&sh, || h.append(k.as_bytes(), &v).unwrap());
                    list = (from, to + 1);
                }
                let l = many(&h, &k);
                assert_eq!(l, (list.0..list.1).collect::<Vec<_>>(), "its own list");
            }
            75..=89 => {
                let c = g.below(CTRS as u64) as usize;
                let k = format!("k-ctr-{c}");
                let mut was = Vec::new();
                h.read_all(k.as_bytes(), |v: &[u8]| was = v.to_vec())
                    .unwrap();
                let n = if was.is_empty() {
                    0
                } else {
                    number(&was, &|| k.clone())
                };
                let v = value(n + 1, lens(&mut g));
                let expect = (!was.is_empty()).then_some(was.as_slice());
                loop {
                    match h.put_if(k.as_bytes(), expect, &v).unwrap() {
                        CondWrite::Applied => {
                            sh.applied[c].fetch_add(1, SeqCst);
                            break;
                        }
                        CondWrite::Refused => break,
                        CondWrite::Full => {
                            sh.refused.fetch_add(1, SeqCst);
                            std::thread::sleep(Duration::from_micros(30));
                        }
                    }
                }
            }
            _ => {
                let c = g.below(TOKS as u64) as usize;
                let k = format!("t-tok-{c}");
                tok += 1;
                let mine = (me as u64 + 1) << 40 | tok;
                let v = value(mine, lens(&mut g));
                let mut old = Vec::new();
                until(&sh, || {
                    h.rmw(k.as_bytes(), &v, |o: &[u8]| {
                        old.push((c, number(o, &|| k.clone())))
                    })
                    .unwrap()
                });
                assert!(old.len() <= 1);
                sh.back.lock().unwrap().extend(old);
                sh.put.lock().unwrap().push((c, mine));
            }
        }
    }
}

#[test]
fn rv_stress() {
    let secs = env("RV_SECS", 20);
    let seed = env("RV_SEED", 1);
    let inside = env("RV_INSIDE", 1) == 1;
    let own_if = env("RV_OWN_IF", 0) == 1;
    let dir = std::env::temp_dir().join(format!("rv-stress-{}-{seed}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        seal_bytes: env("RV_SEAL", 128 << 10) as usize,
        shared_table_bytes: env("RV_TABLE", 128 << 10) as usize,
        ..Options::default()
    };
    let opts = mixed(opts, seed);
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    db.put(b"0", b"0");
    let sh = Arc::new(Sh {
        stop: AtomicBool::new(false),
        quiet: AtomicBool::new(false),
        gen: AtomicU64::new(0),
        applied: Default::default(),
        beat: Default::default(),
        refused: AtomicU64::new(0),
        wrote: AtomicU64::new(0),
        snaps: Default::default(),
        back: Mutex::new(Vec::new()),
        put: Mutex::new(Vec::new()),
    });
    let mut all = Vec::new();
    for t in 0..HANDLES {
        let h = if t % 2 == 0 {
            db.writer().unwrap()
        } else {
            db.reader().unwrap()
        };
        let s = sh.clone();
        all.push(std::thread::spawn(move || {
            writes(h, s, t, seed * 977 + t as u64)
        }));
    }
    for t in 0..2 {
        let r = db.reader().unwrap();
        if t == 1 {
            r.set_isolation(Isolation::Latest);
        }
        let s = sh.clone();
        all.push(std::thread::spawn(move || {
            reader(r, s, HANDLES + t, seed * 7919 + t as u64, inside)
        }));
    }
    let end = Instant::now() + Duration::from_secs(secs);
    let mut g = Rng(seed * 31 | 1);
    let mut at = [0u64; PAIRS];
    let mut list = (1u64, 1u64);
    let mut flip = Instant::now();
    let (mut flushes, mut runs, mut commits) = (0u64, 0u64, 0u64);
    let mut beat = (Instant::now(), [0u64; 8]);
    let mut next = 0u64;
    while Instant::now() < end && !all.iter().any(|t| t.is_finished()) {
        if flip.elapsed() > Duration::from_millis(60 + g.below(200)) {
            flip = Instant::now();
            let q = !sh.quiet.load(SeqCst);
            sh.quiet.store(q, SeqCst);
        }
        let quiet = sh.quiet.load(SeqCst);
        match g.below(1000) {
            0..=299 => {
                let i = g.below(PAIRS as u64) as usize;
                at[i] += 1;
                let len = if g.below(8) == 0 {
                    g.below(300) as usize
                } else {
                    92
                };
                for end in ['a', 'z'] {
                    let k = pair(HANDLES, i, end);
                    db.put(k.as_bytes(), &value(at[i], len));
                    assert_eq!(one(&db, &k), Some(at[i]), "the writer's own");
                }
            }
            300..=349 => {
                let k = format!("m-list-{HANDLES}");
                if list.1 - list.0 > 12 && g.below(3) == 0 {
                    db.delete(k.as_bytes());
                    list = (list.1, list.1);
                } else {
                    db.append(k.as_bytes(), &value(list.1, 20));
                    list.1 += 1;
                }
                assert_eq!(many(&db, &k), (list.0..list.1).collect::<Vec<_>>());
            }
            350..=449 if quiet || g.below(20) == 0 => {
                // A run of ordered keys.
                if next > 2000 {
                    next = 0;
                    sh.gen.fetch_add(1, SeqCst);
                }
                let gen = sh.gen.load(SeqCst);
                if g.below(4) == 0 {
                    db.flush().unwrap();
                    flushes += 1;
                }
                for _ in 0..g.below(200) {
                    db.append(
                        format!("zz-{gen:08}-{next:08}").as_bytes(),
                        &value(next, 40),
                    );
                    next += 1;
                    if g.below(40) == 0 {
                        db.commit().unwrap();
                    }
                }
                runs += 1;
            }
            450..=469 if own_if => {
                let c = g.below(CTRS as u64) as usize;
                let k = format!("k-ctr-{c}");
                let mut was = Vec::new();
                db.read_all(k.as_bytes(), |v: &[u8]| was = v.to_vec())
                    .unwrap();
                let n = if was.is_empty() {
                    0
                } else {
                    number(&was, &|| k.clone())
                };
                let expect = (!was.is_empty()).then_some(was.as_slice());
                if db.put_if(k.as_bytes(), expect, &value(n + 1, 92)).unwrap() {
                    sh.applied[c].fetch_add(1, SeqCst);
                }
            }
            470..=472 => {
                db.flush().unwrap();
                flushes += 1;
            }
            473..=475 => db.sync().unwrap(),
            476..=490 => {
                let mut n = 0;
                db.scan(b"", 2000, |_: &[u8], _: &[u8]| n += 1).unwrap();
            }
            _ => {
                db.commit().unwrap();
                commits += 1;
                std::thread::yield_now();
            }
        }
        if beat.0.elapsed() > Duration::from_secs(30) {
            let now: Vec<u64> = sh.beat.iter().map(|b| b.load(SeqCst)).collect();
            for (t, (was, is)) in beat.1.iter().zip(&now).enumerate().take(HANDLES + 2) {
                assert!(was != is, "thread {t} stands still");
            }
            beat = (Instant::now(), now.try_into().unwrap());
        }
    }
    sh.stop.store(true, SeqCst);
    // The handles' last writes may wait for a commit.
    while all.iter().any(|t| !t.is_finished()) {
        db.commit().unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut failed = false;
    for t in all {
        failed |= t.join().is_err();
    }
    println!(
        "RV stress seed {seed}: writes {}, refused {}, snapshots outside/scan/cursor {:?}, commits {commits}, flushes {flushes}, runs {runs}, segments {:?}",
        sh.wrote.load(SeqCst),
        sh.refused.load(SeqCst),
        sh.snaps.iter().map(|s| s.load(SeqCst)).collect::<Vec<_>>(),
        db.levels()
    );
    assert!(!failed, "a thread failed");
    let ends = |db: &Db| {
        for c in 0..CTRS {
            let n = one(db, &format!("k-ctr-{c}")).unwrap_or(0);
            assert_eq!(
                n,
                sh.applied[c].load(SeqCst),
                "counter {c}: the value and the writes applied"
            );
        }
        let mut back = sh.back.lock().unwrap().clone();
        for c in 0..TOKS {
            if let Some(n) = one(db, &format!("t-tok-{c}")) {
                back.push((c, n));
            }
        }
        let mut put = sh.put.lock().unwrap().clone();
        back.sort();
        put.sort();
        assert_eq!(back.len(), put.len(), "tokens put and given back");
        assert!(back == put, "tokens");
    };
    ends(&db);
    db.close().unwrap();
    let db = Db::open(&dir, opts).unwrap();
    ends(&db);
    for i in 0..PAIRS {
        assert_eq!(one(&db, &pair(HANDLES, i, 'a')).unwrap_or(0), at[i]);
        assert_eq!(one(&db, &pair(HANDLES, i, 'z')).unwrap_or(0), at[i]);
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Snapshots taken beside a cursor while the writer leaves runs of ordered
/// keys: nothing but the public interface.
#[test]
fn rv_c1_public() {
    let secs = env("RV_SECS", 20);
    let seed = env("RV_SEED", 1);
    let beside = env("RV_INSIDE", 1) == 1;
    let dir = std::env::temp_dir().join(format!("rv-c1-{}-{seed}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..500u32 {
        db.append(&i.to_be_bytes(), &value(0, 92));
    }
    db.commit().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let round = Arc::new(AtomicU64::new(0));
    let r = db.reader().unwrap();
    let (s, at) = (stop.clone(), round.clone());
    let t = std::thread::spawn(move || {
        let what = |r: &Reader| {
            let (mut n, mut sum) = (0u64, 0u64);
            r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
                n += 1;
                sum = sum
                    .wrapping_mul(31)
                    .wrapping_add(number(v, &|| "a value".into()))
                    .wrapping_add(u64::from(u32::from_be_bytes(k.try_into().unwrap())));
            })
            .unwrap();
            (n, sum)
        };
        let mut n = 0u64;
        while !s.load(SeqCst) {
            if beside {
                let c = r.cursor(b"", usize::MAX);
                r.snapshot();
                drop(c);
            } else {
                r.snapshot();
            }
            let first = what(&r);
            let from = at.load(SeqCst);
            while at.load(SeqCst) < from + 4 && !s.load(SeqCst) {
                std::thread::yield_now();
            }
            let again = what(&r);
            assert_eq!(first, again, "snapshot {n}: what it holds moved");
            r.release();
            n += 1;
        }
        n
    });
    let end = Instant::now() + Duration::from_secs(secs);
    let (mut top, mut n) = (10_000u32, 1u64);
    while Instant::now() < end && !t.is_finished() {
        // A run of ordered keys, the last of them in no commit, and a key
        // below them, which the run cannot take.
        for i in 0..8 {
            db.append(&top.to_be_bytes(), &value(n, 20));
            top += 1;
            if i == 5 {
                db.commit().unwrap();
            }
        }
        db.put(&(n as u32 % 500).to_be_bytes(), &value(n, 92));
        db.commit().unwrap();
        db.seal().unwrap();
        n += 1;
        round.fetch_add(1, SeqCst);
        if n % 512 == 0 {
            db.flush().unwrap();
        }
        if top > 40_000 {
            for k in 10_000..top {
                db.delete(&k.to_be_bytes());
            }
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            top = 10_000;
        }
    }
    stop.store(true, SeqCst);
    println!("RV c1 public: {n} runs left");
    let snaps = t.join().expect("the handle's thread");
    println!("RV c1 public: {snaps} snapshots, each read twice and the same");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

type Model = std::collections::BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

fn key_of(g: &mut Rng) -> Vec<u8> {
    match g.below(24) {
        0 | 1 => Vec::new(),
        2 => vec![0xff; g.below(4) as usize + 1],
        3 => vec![0; g.below(4) as usize + 1],
        4 => {
            let mut k = vec![b'L'; 3000];
            k.push(g.below(4) as u8);
            k
        }
        5 => {
            let mut k = vec![b'M'; supdb::MAX_KEY_LEN - 1];
            k.push(g.below(3) as u8);
            k
        }
        6..=10 => format!("u{}", g.below(40)).into_bytes(),
        _ => (g.below(50) as u32).to_be_bytes().to_vec(),
    }
}

fn val_of(g: &mut Rng) -> Vec<u8> {
    let len = match g.below(18) {
        0 | 1 => 0,
        2 => 1,
        3 => 7,
        4 => 8,
        5 => 9,
        6 => 127,
        7 => 128,
        8 => 1000 + g.below(100) as usize,
        9 => 5000,
        10 if g.below(4) == 0 => (128 << 10) - 1 + g.below(3) as usize,
        11 if g.below(8) == 0 => 1 << 20,
        12 => g.below(300) as usize,
        _ => 92,
    };
    let at = g.next();
    (0..len)
        .map(|i| (at >> (8 * (i % 8))) as u8 ^ (i / 8) as u8)
        .collect()
}

fn short(k: &[u8]) -> String {
    format!("{} bytes {:?}", k.len(), &k[..k.len().min(6)])
}

fn sizes(v: &[Vec<u8>]) -> Vec<(usize, Vec<u8>)> {
    v.iter()
        .map(|v| (v.len(), v[..v.len().min(8)].to_vec()))
        .collect()
}

fn same(r: &Reader, m: &Model, k: &[u8], what: &str) {
    let mut got: Vec<Vec<u8>> = Vec::new();
    let n = r.read_all(k, |v: &[u8]| got.push(v.to_vec())).unwrap();
    let want = m.get(k).cloned().unwrap_or_default();
    assert_eq!(n, got.len() as u64, "{what}: {}", short(k));
    assert!(
        got == want,
        "{what}: {}: read {:?}, holds {:?}",
        short(k),
        sizes(&got),
        sizes(&want)
    );
    assert_eq!(r.count(k).unwrap(), n, "{what}: the count of {}", short(k));
}

fn walked(r: &Reader, m: &Model, g: &mut Rng, what: &str) {
    let from = if g.below(3) == 0 {
        Vec::new()
    } else {
        key_of(g)
    };
    let limit = match g.below(4) {
        0 => usize::MAX,
        n => g.below(30 * n) as usize,
    };
    let all = |m: &Model, to: Option<&[u8]>, limit: usize| {
        m.range(from.clone()..)
            .take_while(|(k, _)| to.is_none_or(|to| k.as_slice() < to))
            .take(limit)
            .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
            .collect::<Vec<_>>()
    };
    let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let (how, want) = match g.below(5) {
        0 | 1 => {
            r.scan(&from, limit, |k: &[u8], v: &[u8]| {
                got.push((k.to_vec(), v.to_vec()))
            })
            .unwrap();
            ("a scan", all(m, None, limit))
        }
        2 => {
            let to = key_of(g);
            r.scan_range(&from, &to, limit, |k: &[u8], v: &[u8]| {
                got.push((k.to_vec(), v.to_vec()))
            })
            .unwrap();
            let want = if to <= from {
                Vec::new()
            } else {
                all(m, Some(&to), limit)
            };
            ("a range", want)
        }
        3 => {
            let mut next = Some(from.clone());
            let page = 1 + g.below(9) as usize;
            while let Some(at) = next {
                next = r
                    .scan_page(&at, page, |k: &[u8], v: &[u8]| {
                        got.push((k.to_vec(), v.to_vec()))
                    })
                    .unwrap()
                    .next;
            }
            ("pages", all(m, None, usize::MAX))
        }
        _ => {
            let mut c = r.cursor(&from, limit);
            while let Some((k, v)) = c.next_value().unwrap() {
                got.push((k.to_vec(), v.to_vec()));
            }
            ("a cursor", all(m, None, limit))
        }
    };
    if got != want {
        let at = got.iter().zip(&want).position(|(a, b)| a != b);
        let at = at.unwrap_or(got.len().min(want.len()));
        panic!(
            "{what}: {how} from {} to {limit} keys: {} values for {}, the first apart {at}: {:?} for {:?}",
            short(&from),
            got.len(),
            want.len(),
            got.get(at).map(|(k, v)| (short(k), sizes(std::slice::from_ref(v)))),
            want.get(at).map(|(k, v)| (short(k), sizes(std::slice::from_ref(v)))),
        );
    }
}

/// One write through `h`, until the store takes it, `room` making room; none
/// where there is none to be made.
fn written(
    h: &Reader,
    m: &mut Model,
    g: &mut Rng,
    room: &mut dyn FnMut() -> bool,
) -> Option<Vec<u8>> {
    let k = key_of(g);
    let v = val_of(g);
    let newest = m.get(&k).and_then(|l| l.last()).cloned();
    let kind = g.below(12);
    let wrong = match &newest {
        Some(n) if g.below(2) == 0 => {
            let mut n = n.clone();
            n.push(1);
            Some(n)
        }
        Some(_) => None,
        None => Some(vec![1]),
    };
    for _ in 0..50 {
        let done = match kind {
            0..=4 => h.put(&k, &v).unwrap(),
            5 | 6 => h.append(&k, &v).unwrap(),
            7 => h.delete(&k).unwrap(),
            8 => {
                let mut old = Vec::new();
                let done = h.rmw(&k, &v, |o: &[u8]| old.push(o.to_vec())).unwrap();
                if done {
                    let want = m.get(&k).cloned().unwrap_or_default();
                    assert!(
                        old == want,
                        "an rmw of {} gave {:?} for {:?}",
                        short(&k),
                        sizes(&old),
                        sizes(&want)
                    );
                } else {
                    assert!(old.is_empty());
                }
                done
            }
            9 | 10 => {
                let wrong_one = h.put_if(&k, wrong.as_deref(), &v).unwrap();
                assert_ne!(wrong_one, CondWrite::Applied, "{}", short(&k));
                match h.put_if(&k, newest.as_deref(), &v).unwrap() {
                    CondWrite::Applied => true,
                    CondWrite::Full => false,
                    CondWrite::Refused => panic!("a put_if of what stands refused: {}", short(&k)),
                }
            }
            _ => match h.delete_if(&k, newest.as_deref()).unwrap() {
                CondWrite::Applied => true,
                CondWrite::Full => false,
                CondWrite::Refused => panic!("a delete_if of what stands refused: {}", short(&k)),
            },
        };
        if done {
            match kind {
                5 | 6 => m.entry(k.clone()).or_default().push(v),
                7 | 11 => {
                    m.remove(&k);
                }
                _ => {
                    m.insert(k.clone(), vec![v]);
                }
            }
            return Some(k);
        }
        if !room() {
            return None;
        }
    }
    panic!("no room made for a write in fifty commits");
}

fn modelled(seed: u64, ops: u64) -> [u64; 6] {
    let mut g = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    for _ in 0..8 {
        g.next();
    }
    let dir = std::env::temp_dir().join(format!("rv-model-{}-{seed}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        seal_bytes: [64 << 10, 256 << 10, 2 << 20][g.below(3) as usize],
        shared_table_bytes: [0, 64 << 10, 1 << 20][g.below(3) as usize],
        shared_index_slots: [0, 16, 256][g.below(3) as usize],
        ..Options::default()
    };
    let opts = mixed(opts, seed);
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    let mut m = Model::new();
    let mut counts = [0u64; 6];
    let hands = |db: &mut Db, g: &mut Rng| -> Vec<Reader> {
        (0..2)
            .map(|_| {
                if g.below(2) == 0 {
                    db.writer().unwrap()
                } else {
                    db.reader().unwrap()
                }
            })
            .collect()
    };
    let mut hs = hands(&mut db, &mut g);
    let mut snaps: Vec<(Reader, Model)> = Vec::new();
    let mut top = 0u64;
    for op in 0..ops {
        let what = format!("seed {seed}, operation {op}");
        let w = g.below(2) as usize;
        match g.below(100) {
            0..=29 => {
                counts[0] += 1;
                let (h, db) = (&hs[w], &mut db);
                let k = written(h, &mut m, &mut g, &mut || {
                    db.commit().unwrap();
                    true
                })
                .unwrap();
                same(h, &m, &k, &what);
                same(&hs[1 - w], &m, &k, &what);
                same(db, &m, &k, &what);
            }
            30..=44 => {
                // The writer's own.
                let k = key_of(&mut g);
                let v = val_of(&mut g);
                match g.below(8) {
                    0..=3 => {
                        db.put(&k, &v);
                        m.insert(k.clone(), vec![v]);
                    }
                    4 => {
                        db.append(&k, &v);
                        m.entry(k.clone()).or_default().push(v);
                    }
                    5 => {
                        db.delete(&k);
                        m.remove(&k);
                    }
                    6 => {
                        let newest = m.get(&k).and_then(|l| l.last()).cloned();
                        assert!(db.put_if(&k, newest.as_deref(), &v).unwrap(), "{what}");
                        m.insert(k.clone(), vec![v]);
                    }
                    _ => {
                        let more: Vec<_> = (0..g.below(6))
                            .map(|_| (key_of(&mut g), val_of(&mut g)))
                            .collect();
                        let items: Vec<(&[u8], &[u8])> = more
                            .iter()
                            .map(|(k, v)| (k.as_slice(), v.as_slice()))
                            .collect();
                        if g.below(2) == 0 {
                            db.put_batch(&items);
                            for (k, v) in &more {
                                m.insert(k.clone(), vec![v.clone()]);
                            }
                        } else {
                            db.append_batch(&items);
                            for (k, v) in &more {
                                m.entry(k.clone()).or_default().push(v.clone());
                            }
                        }
                        for (k, _) in &more {
                            same(&hs[w], &m, k, &what);
                        }
                    }
                }
                same(&db, &m, &k, &what);
                same(&hs[w], &m, &k, &what);
            }
            45..=49 => {
                // Keys in order, above all.
                if top > 300 {
                    for i in 0..=top {
                        let mut k = vec![0xff; 5];
                        k.extend_from_slice(&i.to_be_bytes());
                        db.delete(&k);
                        m.remove(&k);
                    }
                    top = 0;
                }
                if g.below(3) == 0 {
                    db.flush().unwrap();
                }
                for _ in 0..g.below(40) {
                    top += 1;
                    let mut k = vec![0xff; 5];
                    k.extend_from_slice(&top.to_be_bytes());
                    let v = val_of(&mut g);
                    if g.below(2) == 0 {
                        db.append(&k, &v);
                    } else {
                        db.put(&k, &v);
                    }
                    m.entry(k.clone()).or_default().push(v);
                    if g.below(12) == 0 {
                        db.commit().unwrap();
                    }
                    if g.below(6) == 0 {
                        same(&hs[w], &m, &k, &what);
                    }
                }
                counts[1] += 1;
            }
            50..=57 => {
                // Inside a read of the handle's own: writes, reads, and a
                // snapshot of another handle's.
                counts[2] += 1;
                let h = &hs[w];
                let from = key_of(&mut g);
                let mut left = 1 + g.below(3);
                h.scan(&from, 4, |_: &[u8], _: &[u8]| {
                    if left == 0 {
                        return;
                    }
                    left -= 1;
                    if let Some(k) = written(h, &mut m, &mut g, &mut || false) {
                        same(h, &m, &k, &what);
                        let other = key_of(&mut g);
                        same(h, &m, &other, &what);
                        walked(h, &m, &mut g, &what);
                    }
                })
                .unwrap();
            }
            58..=62 => {
                // Beside a cursor of the handle's own.
                counts[3] += 1;
                let (h, db) = (&hs[w], &mut db);
                // Every moment since the cursor was made: it hands over a page
                // it read at one of them.
                let mut was = vec![m.clone()];
                let from = key_of(&mut g);
                let mut c = h.cursor(&from, 20);
                for _ in 0..1 + g.below(4) {
                    let k = written(h, &mut m, &mut g, &mut || {
                        db.commit().unwrap();
                        true
                    })
                    .unwrap();
                    was.push(m.clone());
                    same(h, &m, &k, &what);
                    walked(h, &m, &mut g, &what);
                    if let Some((k, v)) = c.next_value().unwrap() {
                        let of = |m: &Model| m.get(k).is_some_and(|l| l.iter().any(|x| x == v));
                        let at: Vec<bool> = was.iter().map(of).collect();
                        if env("RV_MOMENTS", 0) == 1 && !at[0] && !at[at.len() - 1] {
                            println!(
                                "{what}: of {} moments the value of {} is of {at:?}",
                                at.len(),
                                short(k)
                            );
                        }
                        assert!(
                            at.iter().any(|&a| a),
                            "{what}: a cursor's value of {} ({} bytes) is of no moment",
                            short(k),
                            v.len()
                        );
                    }
                }
            }
            63..=70 => {
                let k = key_of(&mut g);
                same(&hs[w], &m, &k, &what);
                walked(&hs[w], &m, &mut g, &what);
            }
            71..=74 => walked(&db, &m, &mut g, &what),
            75..=80 if snaps.len() < 3 => {
                counts[4] += 1;
                let r = db.reader().unwrap();
                match g.below(3) {
                    0 if env("RV_INSIDE", 1) == 1 => {
                        let c = r.cursor(b"", 10);
                        r.snapshot();
                        drop(c);
                    }
                    1 => {
                        r.set_isolation(Isolation::Snapshot);
                    }
                    _ => r.snapshot(),
                }
                snaps.push((r, m.clone()));
            }
            81..=88 if !snaps.is_empty() => {
                let i = g.below(snaps.len() as u64) as usize;
                let what = format!("{what}, a snapshot");
                {
                    let (r, m) = &snaps[i];
                    for _ in 0..4 {
                        let k = key_of(&mut g);
                        same(r, m, &k, &what);
                    }
                    walked(r, m, &mut g, &what);
                }
                if g.below(2) == 0 {
                    let (r, _) = snaps.swap_remove(i);
                    r.release();
                    let k = key_of(&mut g);
                    same(&r, &m, &k, &what);
                }
            }
            89..=92 => db.commit().unwrap(),
            93 => db.seal().unwrap(),
            94 => db.flush().unwrap(),
            95 => db.sync().unwrap(),
            96 => db.settle().unwrap(),
            97 => hs = hands(&mut db, &mut g),
            98 if g.below(4) == 0 => {
                counts[5] += 1;
                for (r, m) in snaps.drain(..) {
                    walked(&r, &m, &mut g, &what);
                }
                hs.clear();
                db.close().unwrap();
                db = Db::open(&dir, opts.clone()).unwrap();
                hs = hands(&mut db, &mut g);
                for k in m.keys() {
                    same(&db, &m, k, &what);
                }
            }
            _ => {
                // An idle stretch of scans, which closes an unwritten table.
                for _ in 0..g.below(6) {
                    let mut n = 0;
                    hs[w]
                        .scan(b"", usize::MAX, |_: &[u8], _: &[u8]| n += 1)
                        .unwrap();
                    assert_eq!(n, m.values().map(Vec::len).sum::<usize>(), "{what}");
                }
            }
        }
    }
    drop(snaps);
    drop(hs);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    counts
}

#[test]
fn rv_model() {
    let (from, n, ops) = (env("RV_SEED", 1), env("RV_SEEDS", 20), env("RV_OPS", 1500));
    let end = Instant::now() + Duration::from_secs(env("RV_SECS", 100));
    let mut all = [0u64; 6];
    let mut ran = 0;
    for seed in from..from + n {
        if Instant::now() > end {
            break;
        }
        let c = modelled(seed, ops);
        all.iter_mut().zip(c).for_each(|(a, c)| *a += c);
        ran += 1;
    }
    println!("RV model: {ran} seeds of {ops}: handles' writes, runs, nested, beside a cursor, snapshots, reopened: {all:?}");
}

/// What a scan handed over, read by key after it through the same handle:
/// never older. By the public interface alone.
#[test]
fn rv_scan_then_read() {
    let secs = env("RV_SECS", 20);
    let (writers, readers) = (env("RV_WRITERS", 6) as usize, env("RV_READERS", 3) as usize);
    let keys = env("RV_KEYS", 20_000);
    let dir = std::env::temp_dir().join(format!("rv-scanread-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        shared_table_bytes: env("RV_TABLE", 1 << 20) as usize,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let key = |t: usize, i: u64| format!("t{t:02}-{i:08}").into_bytes();
    let stop = Arc::new(AtomicBool::new(false));
    let at: Arc<Vec<AtomicU64>> = Arc::new((0..writers).map(|_| AtomicU64::new(0)).collect());
    let mut all = Vec::new();
    for t in 0..writers {
        let (h, stop, at) = (db.writer().unwrap(), stop.clone(), at.clone());
        all.push(std::thread::spawn(move || {
            let mut n = 0u64;
            while !stop.load(SeqCst) {
                let (round, i) = (n / keys + 1, n % keys);
                let v = value(round, 32);
                while !h.put(&key(t, i), &v).unwrap() {
                    if stop.load(SeqCst) {
                        return n;
                    }
                    std::thread::yield_now();
                }
                n += 1;
                at[t].store(n, SeqCst);
            }
            n
        }));
    }
    let back = Arc::new(Mutex::new(Vec::new()));
    let looks = Arc::new(AtomicU64::new(0));
    let mut reading = Vec::new();
    for s in 0..readers {
        let (r, stop, at) = (db.reader().unwrap(), stop.clone(), at.clone());
        let (back, looks) = (back.clone(), looks.clone());
        reading.push(std::thread::spawn(move || {
            let mut g = Rng(0x1234_5678_9abc_def1 ^ (s as u64 * 7919));
            while !stop.load(SeqCst) {
                let t = g.below(writers as u64) as usize;
                let i = at[t].load(SeqCst) % keys;
                let mut seen: Vec<(Vec<u8>, u64)> = Vec::new();
                let mut inside: Vec<(Vec<u8>, u64, u64)> = Vec::new();
                let nested = g.below(2) == 0;
                r.scan(&key(t, i), 3, |k: &[u8], v: &[u8]| {
                    let n = number(v, &|| "a scan".into());
                    if nested {
                        let mut m = 0;
                        r.read_all(k, |v: &[u8]| m = number(v, &|| "a read".into())).unwrap();
                        if m < n {
                            inside.push((k.to_vec(), n, m));
                        }
                    } else {
                        seen.push((k.to_vec(), n));
                    }
                })
                .unwrap();
                looks.fetch_add(1, SeqCst);
                for (k, n, m) in inside {
                    let mut later = 0;
                    std::thread::sleep(Duration::from_millis(20));
                    r.read_all(&k, |v: &[u8]| later = number(v, &|| "a read".into())).unwrap();
                    back.lock().unwrap().push(format!(
                        "{}: the scan gave its callback the value {n}, a read in the callback {m}, a read 20 ms later {later}",
                        String::from_utf8_lossy(&k)
                    ));
                }
                for (k, n) in seen {
                    let mut m = 0;
                    r.read_all(&k, |v: &[u8]| m = number(v, &|| "a read".into())).unwrap();
                    if m < n {
                        let c = r.count(&k).unwrap();
                        let mut later = 0;
                        std::thread::sleep(Duration::from_millis(20));
                        r.read_all(&k, |v: &[u8]| later = number(v, &|| "a read".into())).unwrap();
                        back.lock().unwrap().push(format!(
                            "{}: a scan gave the value {n}, the read after it {m} (count {c}), a read 20 ms later {later}",
                            String::from_utf8_lossy(&k)
                        ));
                    }
                }
            }
        }));
    }
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end && back.lock().unwrap().len() < 40 {
        db.commit().unwrap();
        std::thread::sleep(Duration::from_micros(100));
    }
    stop.store(true, SeqCst);
    while all.iter().any(|t| !t.is_finished()) || reading.iter().any(|t| !t.is_finished()) {
        db.commit().unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    let n: u64 = all.into_iter().map(|t| t.join().unwrap()).sum();
    for t in reading {
        t.join().unwrap();
    }
    let back = back.lock().unwrap();
    println!(
        "RV scan then read: {n} puts, {} scans, {} reads older than the scan before them",
        looks.load(SeqCst),
        back.len()
    );
    for b in back.iter().take(12) {
        println!("RV   {b}");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(back.is_empty(), "reads older than the scan before them");
}

/// Two writes made while a scan is on its way to their keys, the second
/// begun after the first had returned: what the scan gives of each.
#[test]
fn rv_scan_as_it_comes() {
    let dir = std::env::temp_dir().join(format!("rv-comes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let h = db.writer().unwrap();
    let r = db.reader().unwrap();
    for k in 0..10u8 {
        while !h.put(&[k], b"old").unwrap() {
            db.commit().unwrap();
        }
    }
    db.flush().unwrap();
    while !h.put(&[8], b"old").unwrap() {
        db.commit().unwrap();
    }
    let mut got = Vec::new();
    r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
        if k == [2] {
            assert!(h.put(&[7], b"new").unwrap());
            assert!(h.put(&[8], b"new").unwrap());
        }
        got.push((k[0], String::from_utf8_lossy(v).into_owned()));
    })
    .unwrap();
    println!("RV comes: the scan gave {:?}", &got[2..]);
    let mut c = r.cursor(b"", usize::MAX);
    let mut by = Vec::new();
    while let Some((k, v)) = c.next_value().unwrap() {
        by.push((k[0], String::from_utf8_lossy(v).into_owned()));
    }
    drop(c);
    println!("RV comes: a cursor after it {:?}", &by[2..]);
    let mut c = r.cursor(b"", usize::MAX);
    assert!(h.put(&[8], b"NEW").unwrap());
    let mut by = Vec::new();
    while let Some((k, v)) = c.next_value().unwrap() {
        by.push((k[0], String::from_utf8_lossy(v).into_owned()));
    }
    drop(c);
    println!(
        "RV comes: a cursor made before it gives the put of NEW as {:?}",
        by[8]
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    let of = |n: u8| got.iter().find(|g| g.0 == n).unwrap().1.clone();
    assert_eq!(
        (of(7).as_str(), of(8).as_str()),
        ("new", "new"),
        "a scan reads each key as it comes to it"
    );
}

/// One key and a counter in it, raised by conditional puts alone: two
/// handles' without a stop, and the writer's, each after a flush. Every one
/// that answered that it was made raised it.
#[test]
fn rv_c2_public() {
    let secs = env("RV_SECS", 20);
    let dir = std::env::temp_dir().join(format!("rv-c2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let k = b"counter";
    db.put(k, &0u64.to_le_bytes());
    db.flush().unwrap();
    let flushes = env("RV_FLUSH", 1) == 1;
    let (stop, applied) = (AtomicBool::new(false), AtomicU64::new(0));
    let read = |r: &Reader| {
        let mut n = None;
        r.read_all(k, |v: &[u8]| {
            n = Some(u64::from_le_bytes(v.try_into().unwrap()))
        })
        .unwrap();
        n.unwrap()
    };
    let (mut own, mut lost) = (0u64, None);
    std::thread::scope(|s| {
        for _ in 0..2 {
            let h = db.reader().unwrap();
            let (stop, applied) = (&stop, &applied);
            s.spawn(move || {
                while !stop.load(SeqCst) {
                    let n = read(&h);
                    match h
                        .put_if(k, Some(&n.to_le_bytes()), &(n + 1).to_le_bytes())
                        .unwrap()
                    {
                        CondWrite::Applied => drop(applied.fetch_add(1, SeqCst)),
                        CondWrite::Refused | CondWrite::Full => {}
                    }
                }
            });
        }
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if flushes {
                db.flush().unwrap();
            }
            for _ in 0..4 {
                let n = read(&db);
                if db
                    .put_if(k, Some(&n.to_le_bytes()), &(n + 1).to_le_bytes())
                    .unwrap()
                {
                    applied.fetch_add(1, SeqCst);
                    own += 1;
                }
            }
            db.commit().unwrap();
        }
        stop.store(true, SeqCst);
    });
    db.commit().unwrap();
    let (is, made) = (read(&db), applied.load(SeqCst));
    if is != made {
        lost = Some(made - is);
    }
    println!("RV c2 public: {made} conditional puts answered as made, {own} the writer's: the counter is {is}, {lost:?} lost");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(is, made, "a conditional put that answered as made was not");
}

/// Scans beside a handle that `Db::writer` gave and that writes nothing,
/// against the same beside a reader's.
#[test]
fn rv_idle_writer() {
    let keys = env("RV_KEYS", 200_000) as u32;
    let of = env("RV_OF", 20) as usize;
    let mut all = Vec::new();
    for round in 0..2 {
        for how in [
            "no other handle",
            "a reader's",
            "a writer's, idle",
            "a writer's, one put",
        ] {
            let dir = std::env::temp_dir().join(format!("rv-idle-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let opts = Options {
                sync: SyncPolicy::Unlogged,
                atomicity: Atomicity::Write,
                ..Options::default()
            };
            let mut db = Db::create(&dir, opts).unwrap();
            for i in 0..keys {
                db.append(&i.to_be_bytes(), &value(u64::from(i), 92));
            }
            db.flush().unwrap();
            db.settle().unwrap();
            let h = match how {
                "no other handle" => None,
                "a reader's" => Some(db.reader().unwrap()),
                _ => Some(db.writer().unwrap()),
            };
            if how.ends_with("one put") {
                assert!(h
                    .as_ref()
                    .unwrap()
                    .put(&5u32.to_be_bytes(), &value(5, 92))
                    .unwrap());
            }
            let r = db.reader().unwrap();
            let mut g = Rng(round * 2 + 1);
            let mut ns = Vec::new();
            for turn in 0..6 {
                let t = Instant::now();
                let n = 20_000;
                for _ in 0..n {
                    let from = (g.below(u64::from(keys)) as u32).to_be_bytes();
                    let mut sum = 0usize;
                    r.scan(&from, of, |_: &[u8], v: &[u8]| sum += v.len())
                        .unwrap();
                    std::hint::black_box(sum);
                }
                if turn > 2 {
                    ns.push(t.elapsed().as_nanos() as u64 / n);
                }
                db.commit().unwrap();
            }
            ns.sort();
            println!("RV idle: {how}: a scan of {of} keys takes {} ns", ns[1]);
            all.push((how, ns[1]));
            drop(h);
            drop(db);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// A store of single writes killed with its handles and its writer writing,
/// and what it reopens to: every write that had returned by one moment, at or
/// after the last sync, and none begun after it.
#[cfg(target_os = "linux")]
mod kill {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::path::{Path, PathBuf};

    const T: usize = 4;
    const MOST: usize = 150_000;
    const WORDS: usize = 64 + T * MOST * 2;

    /// A file both processes map: a clock, and each write's start and end
    /// by it.
    struct Marks(*mut u64);
    unsafe impl Send for Marks {}
    unsafe impl Sync for Marks {}

    impl Marks {
        fn open(path: &Path) -> Marks {
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
                .unwrap();
            f.set_len(WORDS as u64 * 8).unwrap();
            let p = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    WORDS * 8,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    f.as_raw_fd(),
                    0,
                )
            };
            assert!(p != libc::MAP_FAILED);
            Marks(p.cast())
        }
        fn at(&self, i: usize) -> &AtomicU64 {
            assert!(i < WORDS);
            unsafe { &*(self.0.add(i) as *const AtomicU64) }
        }
        fn tick(&self) -> u64 {
            self.at(0).fetch_add(1, SeqCst) + 1
        }
        fn of(t: usize, i: usize) -> usize {
            64 + (t * MOST + i) * 2
        }
        fn begin(&self, t: usize, i: usize) {
            let c = self.tick();
            self.at(Self::of(t, i)).store(c, SeqCst);
        }
        fn end(&self, t: usize, i: usize) {
            let c = self.tick();
            self.at(Self::of(t, i) + 1).store(c, SeqCst);
        }
    }

    impl Drop for Marks {
        fn drop(&mut self) {
            unsafe { libc::munmap(self.0.cast(), WORDS * 8) };
        }
    }

    enum Did {
        /// A key of this write's own.
        One(String),
        /// A key this thread's writes put over each other.
        Over(String),
        /// A key they put and delete by turns: this one a put.
        Off(String),
        /// And this one a delete.
        Gone(String),
        /// A list they append to.
        List(String),
    }

    fn mix(t: usize, i: usize) -> u64 {
        let mut g =
            Rng(((t as u64 + 1) << 32 | i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        g.next();
        g.next()
    }

    fn write(t: usize, i: usize, run: bool) -> (Did, Vec<u8>) {
        let m = mix(t, i);
        let n = m >> 20;
        let len = match m % 16 {
            0 => 0,
            1 => (n % 400) as usize,
            _ => 92,
        };
        let v = value(i as u64, len);
        if run {
            return (Did::One(format!("z-{i:08}")), v);
        }
        let d = match (m >> 8) % 10 {
            0..=3 => Did::One(format!("u-{t}-{:04}-{i:08}", n % 7919)),
            4..=6 => Did::Over(format!("o-{t}-{}", n % 30)),
            7 => Did::List(format!("l-{t}-{}", n % 6)),
            8 => Did::Off(format!("d-{t}-{}", n % 10)),
            _ => Did::Gone(format!("d-{t}-{}", n % 10)),
        };
        (d, v)
    }

    fn opts(seed: u64) -> Options {
        mixed(
            Options {
                sync: SyncPolicy::Unlogged,
                atomicity: Atomicity::Write,
                seal_bytes: 32 << 10 << (seed % 5),
                shared_table_bytes: 32 << 10 << (seed / 5 % 5),
                ..Options::default()
            },
            seed,
        )
    }

    /// Which of the writer's writes are of a run: by the number, so that
    /// the parent knows.
    fn of_run(t: usize, i: usize) -> bool {
        t == T - 1 && mix(9, i / 50) % 2 == 0
    }

    #[test]
    fn rv_kill_child() {
        let Ok(dir) = std::env::var("RV_KILL_DIR") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let seed = env("RV_KILL_SEED", 1);
        let m = Arc::new(Marks::open(&dir.join("marks")));
        let mut db = Db::create(&dir.join("store"), opts(seed)).unwrap();
        let quiet = Arc::new(AtomicBool::new(false));
        for t in 0..T - 1 {
            let h = if t == 0 {
                db.writer().unwrap()
            } else {
                db.reader().unwrap()
            };
            let (m, quiet) = (m.clone(), quiet.clone());
            std::thread::spawn(move || {
                let mut g = Rng(seed * 77 + t as u64 | 1);
                for i in 0..MOST {
                    while quiet.load(SeqCst) {
                        std::thread::yield_now();
                    }
                    let (d, v) = write(t, i, false);
                    m.begin(t, i);
                    loop {
                        let made = match &d {
                            Did::One(k) | Did::Off(k) => h.put(k.as_bytes(), &v),
                            Did::Over(k) if i % 3 == 0 => h.rmw(k.as_bytes(), &v, |_: &[u8]| {}),
                            Did::Over(k) => h.put(k.as_bytes(), &v),
                            Did::Gone(k) => h.delete(k.as_bytes()),
                            Did::List(k) => h.append(k.as_bytes(), &v),
                        };
                        if made.unwrap() {
                            break;
                        }
                        std::thread::yield_now();
                    }
                    m.end(t, i);
                    if g.below(200) == 0 {
                        h.snapshot();
                        h.release();
                    }
                }
            });
        }
        let t = T - 1;
        let mut g = Rng(seed * 131 | 1);
        let mut i = 0;
        m.at(1).store(1, SeqCst);
        loop {
            match g.below(100) {
                0 if g.below(6) == 0 => {
                    let c = m.tick();
                    db.flush().unwrap();
                    m.at(2).store(c, SeqCst);
                }
                1 if g.below(6) == 0 => {
                    let c = m.tick();
                    db.sync().unwrap();
                    m.at(2).store(c, SeqCst);
                }
                2 => db.seal().unwrap(),
                3 if g.below(4) == 0 => {
                    let q = quiet.load(SeqCst);
                    quiet.store(!q, SeqCst);
                }
                4..=50 => db.commit().unwrap(),
                _ if i < MOST => {
                    for _ in 0..g.below(8) {
                        if i == MOST {
                            break;
                        }
                        let (d, v) = write(t, i, of_run(t, i));
                        m.begin(t, i);
                        match &d {
                            Did::One(k) if i % 2 == 0 => db.append(k.as_bytes(), &v),
                            Did::One(k) | Did::Off(k) | Did::Over(k) => db.put(k.as_bytes(), &v),
                            Did::Gone(k) => db.delete(k.as_bytes()),
                            Did::List(k) => db.append(k.as_bytes(), &v),
                        }
                        m.end(t, i);
                        i += 1;
                    }
                }
                _ => std::thread::yield_now(),
            }
        }
    }

    /// What the reopened store holds of the writes the marks name: how many
    /// stand and how many are gone, or what is wrong with them.
    fn held(db: &Db, m: &Marks) -> Result<(u64, u64), String> {
        // The last write seen to stand, and the first returned that is gone.
        let mut last: Option<(u64, usize, usize)> = None;
        let mut first: Option<(u64, usize, usize)> = None;
        let (mut stand, mut gone) = (0, 0);
        for t in 0..T {
            let begun = (0..MOST)
                .position(|i| m.at(Marks::of(t, i)).load(SeqCst) == 0)
                .unwrap_or(MOST);
            let mut by: HashMap<String, Vec<(usize, bool)>> = HashMap::new();
            let mut say = |i: usize, there: bool| {
                if there {
                    stand += 1;
                    let b = m.at(Marks::of(t, i)).load(SeqCst);
                    if last.is_none_or(|l| b > l.0) {
                        last = Some((b, t, i));
                    }
                } else {
                    gone += 1;
                    let e = m.at(Marks::of(t, i) + 1).load(SeqCst);
                    if e != 0 && first.is_none_or(|f| e < f.0) {
                        first = Some((e, t, i));
                    }
                }
            };
            for i in 0..begun {
                let (d, v) = write(t, i, of_run(t, i));
                match d {
                    Did::One(k) => {
                        let mut got = Vec::new();
                        db.read_all(k.as_bytes(), |v: &[u8]| got.push(v.to_vec()))
                            .unwrap();
                        match got.as_slice() {
                            [] => say(i, false),
                            [g] if *g == v => say(i, true),
                            _ => return Err(format!("{k}: {} values, or another's", got.len())),
                        }
                    }
                    Did::Over(k) | Did::Off(k) | Did::List(k) => {
                        by.entry(k).or_default().push((i, true))
                    }
                    Did::Gone(k) => by.entry(k).or_default().push((i, false)),
                }
            }
            for (k, w) in by {
                let got = many(db, &k);
                if k.starts_with("l-") {
                    let all: Vec<u64> = w.iter().map(|w| w.0 as u64).collect();
                    if !all.starts_with(&got) {
                        return Err(format!("{k}: a list that is no prefix: {got:?} of {all:?}"));
                    }
                    for (n, w) in w.iter().enumerate() {
                        say(w.0, n < got.len());
                    }
                    continue;
                }
                if got.len() > 1 {
                    return Err(format!("{k}: {} values", got.len()));
                }
                match got.first() {
                    Some(&g) => {
                        if !w.contains(&(g as usize, true)) {
                            return Err(format!("{k}: {g}, which nobody put there"));
                        }
                        for w in &w {
                            if w.0 >= g as usize {
                                say(w.0, w.0 == g as usize);
                            }
                        }
                    }
                    None if k.starts_with("o-") => {
                        for w in &w {
                            say(w.0, false);
                        }
                    }
                    // Deleted last, or none of it there.
                    None => {}
                }
            }
        }
        if let (Some(l), Some(f)) = (last, first) {
            if f.0 < l.0 {
                return Err(format!(
                    "write {} of thread {} returned at {} and is gone, and write {} of thread {}, begun at {}, stands",
                    f.2, f.1, f.0, l.2, l.1, l.0
                ));
            }
        }
        let synced = m.at(2).load(SeqCst);
        if let Some(f) = first.filter(|f| f.0 < synced) {
            return Err(format!(
                "write {} of thread {} returned at {} and is gone, and a sync begun at {synced} had returned",
                f.2, f.1, f.0
            ));
        }
        Ok((stand, gone))
    }

    #[test]
    fn rv_kill() {
        let secs = env("RV_SECS", 20);
        let mut seed = env("RV_SEED", 1);
        let end = Instant::now() + Duration::from_secs(secs);
        let mut sums = (0u64, 0u64, 0u64, 0u64);
        while Instant::now() < end {
            let dir = std::env::temp_dir().join(format!("rv-kill-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let m = Marks::open(&dir.join("marks"));
            let mut c = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["rv_kill_child", "--nocapture", "--test-threads=1"])
                .env("RV_KILL_DIR", &dir)
                .env("RV_KILL_SEED", seed.to_string())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let asked = Instant::now();
            while m.at(1).load(SeqCst) == 0 {
                assert!(
                    asked.elapsed() < Duration::from_secs(30),
                    "the child did not start"
                );
                assert!(c.try_wait().unwrap().is_none(), "the child ended");
                std::thread::sleep(Duration::from_micros(200));
            }
            let mut g = Rng(seed * 40_503 | 1);
            g.next();
            let most = [3_000, 20_000, 120_000, 400_000][g.below(4) as usize];
            std::thread::sleep(Duration::from_micros(g.below(most)));
            if let Some(s) = c.try_wait().unwrap() {
                panic!("seed {seed}: the child ended by itself: {s}");
            }
            c.kill().unwrap();
            c.wait().unwrap();
            for again in 0..2 {
                let db = Db::open(&dir.join("store"), opts(seed))
                    .unwrap_or_else(|e| panic!("seed {seed}: the open: {e}"));
                match held(&db, &m) {
                    Ok((a, b)) if again == 0 => {
                        sums.0 += 1;
                        sums.1 += a;
                        sums.2 += b;
                        sums.3 += u64::from(m.at(2).load(SeqCst) > 0);
                    }
                    Ok(_) => {}
                    Err(e) => panic!("seed {seed}, open {again}: {e}"),
                }
                if again == 0 && g.below(2) == 0 {
                    db.close().unwrap();
                }
            }
            drop(m);
            let _ = std::fs::remove_dir_all(&dir);
            seed += 1;
        }
        println!(
            "RV kill: {} stores killed, {} of them synced before, writes standing {} and gone {}",
            sums.0, sums.3, sums.1, sums.2
        );
    }
}

/// Rounds of one conditional put each by a handle and by the writer over
/// one value, the live table the writer's own and empty: one is made.
#[test]
fn rv_c2_rounds() {
    let secs = env("RV_SECS", 20);
    let dir = std::env::temp_dir().join(format!("rv-c2r-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let k = b"k";
    db.put(k, &0u64.to_le_bytes());
    db.flush().unwrap();
    let (go, done) = (AtomicU64::new(0), AtomicU64::new(0));
    let (made, full) = (AtomicU64::new(0), AtomicU64::new(0));
    let from = AtomicU64::new(0);
    let read = |r: &Reader| {
        let mut n = None;
        r.read_all(k, |v: &[u8]| {
            n = Some(u64::from_le_bytes(v.try_into().unwrap()))
        })
        .unwrap();
        n.unwrap()
    };
    let (mut rounds, mut both, mut none, mut own) = (0u64, 0u64, 0u64, 0u64);
    let mut first = None;
    std::thread::scope(|s| {
        let h = db.reader().unwrap();
        let (go, done, made, full, from) = (&go, &done, &made, &full, &from);
        s.spawn(move || {
            let mut at = 0;
            loop {
                let mut now = go.load(SeqCst);
                while now == at {
                    std::hint::spin_loop();
                    now = go.load(SeqCst);
                }
                if now == u64::MAX {
                    return;
                }
                at = now;
                // The one value both put over, which the writer read.
                let was = from.load(SeqCst);
                loop {
                    match h
                        .put_if(k, Some(&was.to_le_bytes()), &(at * 2).to_le_bytes())
                        .unwrap()
                    {
                        CondWrite::Applied => {
                            made.store(1, SeqCst);
                            break;
                        }
                        CondWrite::Refused => {
                            made.store(0, SeqCst);
                            break;
                        }
                        CondWrite::Full => {
                            full.fetch_add(1, SeqCst);
                        }
                    }
                }
                done.store(at, SeqCst);
            }
        });
        let end = Instant::now() + Duration::from_secs(secs);
        let mut g = Rng(7);
        while Instant::now() < end {
            rounds += 1;
            // A table sealed as the handle's, and one that no handle wrote:
            // the writer's own, and empty.
            db.flush().unwrap();
            db.flush().unwrap();
            db.commit().unwrap();
            let was = read(&db);
            from.store(was, SeqCst);
            go.store(rounds, SeqCst);
            for _ in 0..g.below(3000) {
                std::hint::spin_loop();
            }
            let mine = db
                .put_if(k, Some(&was.to_le_bytes()), &(rounds * 2 + 1).to_le_bytes())
                .unwrap();
            while done.load(SeqCst) != rounds {
                db.commit().unwrap();
            }
            let his = made.load(SeqCst) == 1;
            own += u64::from(mine);
            if mine && his {
                both += 1;
                first.get_or_insert((rounds, was, read(&db)));
            }
            none += u64::from(!mine && !his);
        }
        go.store(u64::MAX, SeqCst);
    });
    println!(
        "RV c2 rounds: {rounds} rounds, the writer's made in {own}, both made in {both}, neither in {none}, full {}: the first (round, both expected, the key after) {first:?}",
        full.load(SeqCst)
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(both, 0, "two conditional puts over one value both made");
}

/// Writes of four threads, each stamped by one clock at its start and its
/// end, held to what every read, scan, cursor and snapshot beside them may
/// have seen; and the store closed or dropped with the handles writing.
#[cfg(target_os = "linux")]
mod fresh {
    use super::*;

    const T: usize = 4;
    const K: usize = 120;

    struct Log {
        clock: AtomicU64,
        most: usize,
        stamps: Vec<AtomicU64>,
        stop: AtomicBool,
        quiet: AtomicBool,
        seen: Vec<AtomicU64>,
        asks: [AtomicU64; 6],
        pool: Mutex<Vec<Reader>>,
        swapped: AtomicU64,
    }

    fn of(t: usize, j: usize) -> usize {
        let mut g =
            Rng(((t as u64 + 1) << 32 | j as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        g.next();
        g.next();
        g.below(K as u64) as usize
    }

    fn key(t: usize, q: usize) -> String {
        format!("{}-{q:03}-{t}", ["a", "m", "z"][q % 3])
    }

    impl Log {
        fn tick(&self) -> u64 {
            self.clock.fetch_add(1, SeqCst) + 1
        }
        fn begin(&self, t: usize, j: usize) -> &AtomicU64 {
            &self.stamps[(t * self.most + j) * 2]
        }
        fn end(&self, t: usize, j: usize) -> &AtomicU64 {
            &self.stamps[(t * self.most + j) * 2 + 1]
        }
        /// When the write after `j` to its key had returned, `u64::MAX`
        /// where it has not; `j` none for a key nobody was seen to write.
        fn next(&self, t: usize, q: usize, j: Option<u64>) -> u64 {
            let mut i = j.map_or(0, |j| j as usize + 1);
            while i < self.most {
                if self.begin(t, i).load(SeqCst) == 0 {
                    return u64::MAX;
                }
                if of(t, i) == q {
                    let e = self.end(t, i).load(SeqCst);
                    return if e == 0 { u64::MAX } else { e };
                }
                i += 1;
            }
            u64::MAX
        }
    }

    fn see(r: &Reader, k: &str) -> Option<u64> {
        one(r, k)
    }

    fn looks(mut r: Reader, l: Arc<Log>, me: usize, seed: u64) {
        let mut g = Rng(seed | 1);
        while !l.stop.load(SeqCst) {
            if g.below(40) == 0 {
                if let Some(n) = l.pool.lock().unwrap().pop() {
                    r = n;
                    l.swapped.fetch_add(1, SeqCst);
                }
            }
            match g.below(20) {
                0 => {
                    // A snapshot: one moment for every key.
                    let from = l.tick();
                    r.snapshot();
                    let to = l.tick();
                    let mut last = (0, String::new());
                    let mut first = (u64::MAX, String::new());
                    let by = g.below(3);
                    let mut got: HashMap<String, u64> = HashMap::new();
                    if by == 0 {
                        r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
                            got.insert(
                                String::from_utf8(k.to_vec()).unwrap(),
                                number(v, &|| "a snapshot's scan".into()),
                            );
                        })
                        .unwrap();
                    }
                    for t in 0..T {
                        for q in 0..K {
                            let k = key(t, q);
                            let j = if by == 0 {
                                got.get(&k).copied()
                            } else {
                                see(&r, &k)
                            };
                            if let Some(j) = j {
                                let b = l.begin(t, j as usize).load(SeqCst);
                                assert!(b < to, "{k}: a write begun after the snapshot is in it");
                                if b > last.0 {
                                    last = (b, k.clone());
                                }
                            }
                            let e = l.next(t, q, j);
                            assert!(
                                e > from,
                                "{k}: {j:?}, and a write returned before the snapshot is not in it"
                            );
                            if e < first.0 {
                                first = (e, k.clone());
                            }
                        }
                    }
                    assert!(
                        last.0 < first.0,
                        "a snapshot of no one moment: it has {last:?}'s and lacks {first:?}'s, returned before that began"
                    );
                    r.release();
                    l.asks[0].fetch_add(1, SeqCst);
                }
                1 | 2 => {
                    let from = l.tick();
                    let cursor = g.below(2) == 0;
                    let mut got: HashMap<String, u64> = HashMap::new();
                    if cursor {
                        let mut c = r.cursor(b"", usize::MAX);
                        while let Some((k, v)) = c.next_value().unwrap() {
                            got.insert(
                                String::from_utf8(k.to_vec()).unwrap(),
                                number(v, &|| "a cursor".into()),
                            );
                        }
                    } else {
                        r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
                            got.insert(
                                String::from_utf8(k.to_vec()).unwrap(),
                                number(v, &|| "a scan".into()),
                            );
                        })
                        .unwrap();
                    }
                    for t in 0..T {
                        for q in 0..K {
                            let k = key(t, q);
                            let j = got.get(&k).copied();
                            let e = l.next(t, q, j);
                            assert!(
                                e > from,
                                "{k}: {j:?} in a scan (a cursor: {cursor}), and the write after it returned at {e}, before the scan began at {from}"
                            );
                        }
                    }
                    l.asks[1 + usize::from(cursor)].fetch_add(1, SeqCst);
                }
                _ => {
                    for _ in 0..50 {
                        let (t, q) = (g.below(T as u64) as usize, g.below(K as u64) as usize);
                        let k = key(t, q);
                        let was = l.seen[t * K + q].load(SeqCst);
                        let from = l.tick();
                        let j = see(&r, &k);
                        let e = l.next(t, q, j);
                        assert!(
                            e > from,
                            "{k}: {j:?} by a read, and the write after it returned at {e}, before the read began at {from}"
                        );
                        let at = j.map_or(0, |j| j + 1);
                        assert!(
                            at >= was,
                            "{k}: {at} by a read, and a read that had ended saw {was}"
                        );
                        l.seen[t * K + q].fetch_max(at, SeqCst);
                    }
                    l.asks[3].fetch_add(1, SeqCst);
                }
            }
            l.asks[4 + me % 2].fetch_add(1, SeqCst);
        }
    }

    fn made(db: &mut Db, l: &Arc<Log>, seed: u64) -> Vec<std::thread::JoinHandle<()>> {
        let mut all = Vec::new();
        for t in 0..T - 1 {
            let mut h = if t == 0 {
                db.writer().unwrap()
            } else {
                db.reader().unwrap()
            };
            let l = l.clone();
            all.push(std::thread::spawn(move || {
                let mut g = Rng(seed * 77 + t as u64 | 1);
                for j in 0..l.most {
                    if g.below(300) == 0 {
                        // Another handle in its place.
                        if let Some(n) = l.pool.lock().unwrap().pop() {
                            h = n;
                            l.swapped.fetch_add(1, SeqCst);
                        }
                    }
                    while l.quiet.load(SeqCst) && !l.stop.load(SeqCst) {
                        std::thread::yield_now();
                    }
                    let k = key(t, of(t, j));
                    let v = value(
                        j as u64,
                        if g.below(12) == 0 {
                            g.below(300) as usize
                        } else {
                            92
                        },
                    );
                    l.begin(t, j).store(l.tick(), SeqCst);
                    loop {
                        let w = match g.below(4) {
                            0 => h.rmw(k.as_bytes(), &v, |_: &[u8]| {}),
                            _ => h.put(k.as_bytes(), &v),
                        };
                        match w {
                            Ok(true) => break,
                            Ok(false) => std::thread::yield_now(),
                            // The store's end.
                            Err(e) => {
                                assert!(l.stop.load(SeqCst), "a write refused: {e}");
                                return;
                            }
                        }
                    }
                    l.end(t, j).store(l.tick(), SeqCst);
                    if l.stop.load(SeqCst) && g.below(64) == 0 {
                        // Goes on a little past the word to stop, so that
                        // the store ends with writes in flight.
                        std::thread::yield_now();
                    }
                }
            }));
        }
        all
    }

    fn log(most: usize) -> Arc<Log> {
        Arc::new(Log {
            clock: AtomicU64::new(0),
            most,
            stamps: (0..T * most * 2).map(|_| AtomicU64::new(0)).collect(),
            stop: AtomicBool::new(false),
            quiet: AtomicBool::new(false),
            seen: (0..T * K).map(|_| AtomicU64::new(0)).collect(),
            asks: Default::default(),
            pool: Mutex::new(Vec::new()),
            swapped: AtomicU64::new(0),
        })
    }

    #[test]
    fn rv_fresh() {
        let secs = env("RV_SECS", 20);
        let mut seed = env("RV_SEED", 1);
        let end = Instant::now() + Duration::from_secs(secs);
        let (mut closed, mut gone, mut wrote, mut asks) = (0u64, 0u64, 0u64, [0u64; 6]);
        let mut swapped = 0u64;
        while Instant::now() < end {
            let dir = std::env::temp_dir().join(format!("rv-fresh-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let opts = mixed(
                Options {
                    sync: SyncPolicy::Unlogged,
                    atomicity: Atomicity::Write,
                    seal_bytes: 32 << 10 << (seed % 6),
                    shared_table_bytes: 32 << 10 << (seed / 6 % 6),
                    ..Options::default()
                },
                seed,
            );
            let mut db = Db::create(&dir, opts.clone()).unwrap();
            let l = log(400_000);
            let mut g = Rng(seed * 40_503 | 1);
            g.next();
            let hands = made(&mut db, &l, seed);
            let mut eyes = Vec::new();
            for n in 0..2 {
                let (r, l) = (db.reader().unwrap(), l.clone());
                eyes.push(std::thread::spawn(move || {
                    looks(r, l, n, seed * 7919 + n as u64)
                }));
            }
            let most = [2, 20, 300, 2500][g.below(4) as usize];
            let until = Instant::now() + Duration::from_millis(1 + g.below(most));
            let (t, mut j) = (T - 1, 0);
            while Instant::now() < until && !eyes.iter().any(|t| t.is_finished()) {
                match g.below(200) {
                    0 => db.flush().unwrap(),
                    1 => db.sync().unwrap(),
                    7..=12 if l.pool.lock().unwrap().len() < 3 => {
                        let h = if g.below(3) == 0 {
                            db.writer().unwrap()
                        } else {
                            db.reader().unwrap()
                        };
                        l.pool.lock().unwrap().push(h);
                    }
                    2 | 3 => db.seal().unwrap(),
                    4 | 5 => {
                        let q = l.quiet.load(SeqCst);
                        l.quiet.store(!q, SeqCst);
                    }
                    6..=90 => db.commit().unwrap(),
                    _ => {
                        let k = key(t, of(t, j));
                        let v = value(
                            j as u64,
                            if g.below(12) == 0 {
                                g.below(300) as usize
                            } else {
                                92
                            },
                        );
                        l.begin(t, j).store(l.tick(), SeqCst);
                        db.put(k.as_bytes(), &v);
                        l.end(t, j).store(l.tick(), SeqCst);
                        assert_eq!(see(&db, &k), Some(j as u64));
                        j += 1;
                    }
                }
            }
            swapped += l.swapped.load(SeqCst);
            // The store's end, with the handles writing.
            l.quiet.store(false, SeqCst);
            l.stop.store(true, SeqCst);
            for t in eyes {
                // The readers out first: a handle whose writes wait for a
                // commit needs one from here.
                while !t.is_finished() {
                    db.commit().unwrap();
                }
                t.join().unwrap_or_else(|_| panic!("seed {seed}: a reader"));
            }
            let close = g.below(2) == 0;
            if close {
                db.close().unwrap();
            } else {
                drop(db);
            }
            let ended = l.tick();
            for t in hands {
                t.join().unwrap_or_else(|_| panic!("seed {seed}: a handle"));
            }
            let db = Db::open(&dir, opts).unwrap();
            let (mut last, mut first) = ((0, String::new()), (u64::MAX, String::new()));
            for t in 0..T {
                for q in 0..K {
                    let k = key(t, q);
                    let j = see(&db, &k);
                    if let Some(j) = j {
                        let b = l.begin(t, j as usize).load(SeqCst);
                        assert!(
                            b < ended,
                            "seed {seed}: {k}: a write begun past the store's end"
                        );
                        if b > last.0 {
                            last = (b, k.clone());
                        }
                    }
                    let e = l.next(t, q, j);
                    if e < first.0 {
                        first = (e, k.clone());
                    }
                    gone += u64::from(e != u64::MAX);
                    assert!(
                        !close || e == u64::MAX,
                        "seed {seed}: {k}: {j:?} after a close, and the write after it had returned at {e}, the close at {ended}"
                    );
                }
            }
            assert!(
                last.0 < first.0,
                "seed {seed}: (closed: {close}) what reopens is of no one moment: it has {last:?}'s and lacks {first:?}'s"
            );
            drop(db);
            for t in 0..T {
                wrote += (0..l.most)
                    .position(|j| l.begin(t, j).load(SeqCst) == 0)
                    .unwrap_or(l.most) as u64;
            }
            for (a, b) in asks.iter_mut().zip(&l.asks) {
                *a += b.load(SeqCst);
            }
            closed += 1;
            seed += 1;
            let _ = std::fs::remove_dir_all(&dir);
        }
        println!(
            "RV fresh: {closed} stores ended under their writers, {wrote} writes, {swapped} handles changed, {gone} keys behind at a drop, asks (snapshots, scans, cursors, reads by fifty) {:?}",
            &asks[..4]
        );
    }
}

/// Values of nothing to a mebibyte put over each other, mostly where they
/// lie, by two handles and the writer, over the empty key and others, with
/// every kind of read beside them: no value is torn, none is of a length
/// nobody wrote, and nobody stands still.
#[test]
fn rv_large() {
    const LENS: [usize; 12] = [
        0,
        1,
        8,
        255,
        4096,
        65_535,
        65_536,
        131_071,
        131_072,
        131_073,
        1 << 20,
        (1 << 20) + 3,
    ];
    const KEYS: [&[u8]; 6] = [
        b"",
        b"a",
        b"big",
        b"\xff",
        b"\xff\xff\xff\xff\xff\xff\xff\xff\xff",
        b"list",
    ];
    let secs = env("RV_SECS", 20);
    let seed = env("RV_SEED", 1);
    let dir = std::env::temp_dir().join(format!("rv-large-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        seal_bytes: 8 << 20,
        shared_table_bytes: [0, 4 << 20, 64 << 20][seed as usize % 3],
        ..Options::default()
    };
    let opts = mixed(opts, seed);
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    db.put(b"b", b"b");
    let whole = |k: &[u8], v: &[u8]| {
        assert!(
            LENS.contains(&v.len()),
            "{k:?}: a value of {} bytes",
            v.len()
        );
        if let Some(b) = v.first() {
            let at = v.iter().position(|x| x != b);
            assert!(at.is_none(), "{k:?}: torn at {at:?} of {}", v.len());
        }
    };
    let len = |g: &mut Rng, k: usize| match g.below(8) {
        0 => LENS[g.below(LENS.len() as u64) as usize],
        _ => [0, 131_072, 1 << 20, 8, 65_536, 4096][k],
    };
    let stop = AtomicBool::new(false);
    let beats: [AtomicU64; 5] = Default::default();
    std::thread::scope(|s| {
        for t in 0..2usize {
            let h = if t == 0 {
                db.writer().unwrap()
            } else {
                db.reader().unwrap()
            };
            let (stop, beats, whole, len) = (&stop, &beats, &whole, &len);
            s.spawn(move || {
                let mut g = Rng(seed * 31 + t as u64 * 7 + 1);
                while !stop.load(SeqCst) {
                    let k = g.below(6) as usize;
                    let v = vec![g.below(251) as u8; len(&mut g, k)];
                    let what = g.below(20);
                    while !stop.load(SeqCst) {
                        let key = KEYS[k];
                        let done = match what {
                            _ if k == 5 && what < 16 => h.append(key, &v),
                            0 | 5 => h.delete(key),
                            1..=4 => h.rmw(key, &v, |o: &[u8]| whole(key, o)),
                            _ => h.put(key, &v),
                        };
                        if done.unwrap() {
                            break;
                        }
                        std::thread::yield_now();
                    }
                    beats[t].fetch_add(1, SeqCst);
                }
            });
        }
        for t in 2..4usize {
            let r = db.reader().unwrap();
            let (stop, beats, whole) = (&stop, &beats, &whole);
            s.spawn(move || {
                let mut g = Rng(seed * 131 + t as u64 * 7 + 1);
                while !stop.load(SeqCst) {
                    let k = KEYS[g.below(6) as usize];
                    let mut n = 0;
                    match g.below(8) {
                        0 => {
                            r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
                                if k != b"b" {
                                    whole(k, v)
                                }
                            })
                            .unwrap();
                        }
                        1 => {
                            let mut c = r.cursor(b"", usize::MAX);
                            while let Some((k, v)) = c.next_value().unwrap() {
                                if k != b"b" {
                                    whole(k, v)
                                }
                            }
                        }
                        2 => {
                            r.snapshot();
                            let all = |r: &Reader| {
                                let mut got = Vec::new();
                                r.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
                                    if k != b"b" {
                                        whole(k, v);
                                        got.push((k.to_vec(), v.len(), v.first().copied()));
                                    }
                                })
                                .unwrap();
                                got
                            };
                            let first = all(&r);
                            std::thread::yield_now();
                            assert_eq!(first, all(&r), "a snapshot moved");
                            r.release();
                        }
                        3 => drop(r.count(k).unwrap()),
                        _ => {
                            r.read_all(k, |v: &[u8]| {
                                whole(k, v);
                                n += 1;
                            })
                            .unwrap();
                            assert!(k == b"list" || n <= 1, "{k:?}: {n} values");
                        }
                    }
                    beats[t].fetch_add(1, SeqCst);
                }
            });
        }
        let end = Instant::now() + Duration::from_secs(secs);
        let mut g = Rng(seed * 977 + 1);
        let mut seen = (Instant::now(), [0u64; 4]);
        while Instant::now() < end {
            match g.below(64) {
                0 => db.flush().unwrap(),
                1 => {
                    // The list kept from growing for good.
                    db.delete(KEYS[5]);
                }
                2..=12 => {
                    let k = g.below(5) as usize;
                    let v = vec![g.below(251) as u8; len(&mut g, k)];
                    db.put(KEYS[k], &v);
                }
                _ => {
                    db.commit().unwrap();
                    std::thread::yield_now();
                }
            }
            beats[4].fetch_add(1, SeqCst);
            if seen.0.elapsed() > Duration::from_secs(15) {
                let now: Vec<u64> = beats[..4].iter().map(|b| b.load(SeqCst)).collect();
                for (t, (a, b)) in seen.1.iter().zip(&now).enumerate() {
                    if a == b {
                        println!("RV large: thread {t} stood still for fifteen seconds");
                        std::process::abort();
                    }
                }
                seen = (Instant::now(), now.try_into().unwrap());
            }
        }
        stop.store(true, SeqCst);
    });
    db.close().unwrap();
    let db = Db::open(&dir, opts).unwrap();
    db.scan(b"", usize::MAX, |k: &[u8], v: &[u8]| {
        if k != b"b" {
            whole(k, v)
        }
    })
    .unwrap();
    println!(
        "RV large seed {seed}: writes {:?}, reads {:?}, the writer's turns {}",
        [beats[0].load(SeqCst), beats[1].load(SeqCst)],
        [beats[2].load(SeqCst), beats[3].load(SeqCst)],
        beats[4].load(SeqCst)
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under `RV_POISON=1`, what is given back to the allocator is filled with one
/// byte and kept a while before it goes: a read of it reads that byte, and a
/// write of it, or past the end of any block, is found when it goes. What is
/// unmapped stays as address space nothing may touch, kept a while too: a read
/// of it is a fault, and never another mapping's bytes.
mod poison {
    #![allow(unsafe_op_in_unsafe_fn)]
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::UnsafeCell;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::*};

    const BYTE: u8 = 0xdb;
    const RED: u8 = 0xee;
    const ZONE: usize = 16;
    const MOST: usize = 32 << 20;

    type Gone = (*mut u8, usize, usize);

    /// What was given back last, oldest first.
    struct Ring<const N: usize> {
        lock: AtomicBool,
        at: UnsafeCell<[Gone; N]>,
        /// The oldest, how many, and their bytes.
        of: UnsafeCell<(usize, usize, usize)>,
        cap: usize,
    }

    unsafe impl<const N: usize> Sync for Ring<N> {}

    impl<const N: usize> Ring<N> {
        const fn new(cap: usize) -> Ring<N> {
            Ring {
                lock: AtomicBool::new(false),
                at: UnsafeCell::new([(std::ptr::null_mut(), 0, 0); N]),
                of: UnsafeCell::new((0, 0, 0)),
                cap,
            }
        }

        /// `g` in, and the oldest out that there is no room for.
        unsafe fn put(&self, g: Gone, mut out_of: impl FnMut(Gone)) {
            let mut out = [(std::ptr::null_mut(), 0, 0); 8];
            let mut n = 0;
            let mut spins = 0;
            while self.lock.swap(true, Acquire) {
                spins += 1;
                if spins > 200 {
                    libc::sched_yield();
                }
                std::hint::spin_loop();
            }
            let (at, of) = (&mut *self.at.get(), &mut *self.of.get());
            while n < out.len() && (of.1 == N || (of.1 > 0 && of.2 + g.1 > self.cap)) {
                out[n] = at[of.0];
                of.0 = (of.0 + 1) % N;
                of.1 -= 1;
                of.2 -= out[n].1;
                n += 1;
            }
            at[(of.0 + of.1) % N] = g;
            of.1 += 1;
            of.2 += g.1;
            self.lock.store(false, Release);
            out[..n].iter().for_each(|&g| out_of(g));
        }
    }

    pub static WROTE: AtomicU64 = AtomicU64::new(0);
    pub static UNMAPPED: AtomicU64 = AtomicU64::new(0);
    static SMALL: Ring<{ 1 << 20 }> = Ring::new(128 << 20);
    static LARGE: Ring<{ 1 << 17 }> = Ring::new(768 << 20);
    static MAPS: Ring<{ 1 << 14 }> = Ring::new(1 << 40);
    static ON: AtomicU8 = AtomicU8::new(0);

    pub fn on() -> bool {
        match ON.load(Relaxed) {
            0 => {
                let v = unsafe { libc::getenv(c"RV_POISON".as_ptr()) };
                let on = !v.is_null() && unsafe { *v } == b'1' as libc::c_char;
                ON.store(1 + u8::from(on), Relaxed);
                on
            }
            n => n == 2,
        }
    }

    unsafe fn said(text: &[u8], len: usize, at: usize) -> ! {
        libc::write(2, text.as_ptr().cast(), text.len());
        WROTE.store((len as u64) << 32 | at as u64, SeqCst);
        libc::abort();
    }

    unsafe fn freed((p, len, align): Gone) {
        let b = std::slice::from_raw_parts(p, len);
        if let Some(i) = b.iter().position(|&b| b != BYTE) {
            said(b"RV poison: written after it was freed\n", len, i);
        }
        System.dealloc(p, Layout::from_size_align_unchecked(len, align));
    }

    unsafe fn larger(l: Layout) -> Layout {
        Layout::from_size_align_unchecked(l.size() + ZONE, l.align())
    }

    pub struct Poison;

    unsafe impl GlobalAlloc for Poison {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            if !on() {
                return System.alloc(l);
            }
            let p = System.alloc(larger(l));
            if !p.is_null() {
                if l.size() <= 64 << 10 {
                    std::ptr::write_bytes(p, 0xa5, l.size());
                }
                std::ptr::write_bytes(p.add(l.size()), RED, ZONE);
            }
            p
        }

        unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
            if !on() {
                return System.alloc_zeroed(l);
            }
            let p = System.alloc_zeroed(larger(l));
            if !p.is_null() {
                std::ptr::write_bytes(p.add(l.size()), RED, ZONE);
            }
            p
        }

        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            if !on() {
                return System.dealloc(p, l);
            }
            let past = std::slice::from_raw_parts(p.add(l.size()), ZONE);
            if let Some(i) = past.iter().position(|&b| b != RED) {
                said(b"RV poison: written past its end\n", l.size(), i);
            }
            let l = larger(l);
            if l.size() > MOST {
                return System.dealloc(p, l);
            }
            std::ptr::write_bytes(p, BYTE, l.size());
            let g = (p, l.size(), l.align());
            if l.size() < 200 {
                SMALL.put(g, |g| freed(g))
            } else {
                LARGE.put(g, |g| freed(g))
            }
        }
    }

    /// The system's own, for every caller in this program.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn munmap(p: *mut libc::c_void, len: usize) -> libc::c_int {
        let gone = |(p, len, _): Gone| {
            libc::syscall(libc::SYS_munmap, p, len);
        };
        if !on() {
            return libc::syscall(libc::SYS_munmap, p, len) as libc::c_int;
        }
        let how = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED | libc::MAP_NORESERVE;
        let len = len.next_multiple_of(4096);
        let q = libc::syscall(libc::SYS_mmap, p, len, libc::PROT_NONE, how, -1i32, 0i64);
        if q != p as libc::c_long {
            return libc::syscall(libc::SYS_munmap, p, len) as libc::c_int;
        }
        UNMAPPED.fetch_add(1, Relaxed);
        MAPS.put((p.cast(), len, 0), gone);
        0
    }
}

#[global_allocator]
static POISON: poison::Poison = poison::Poison;

/// The instrument itself: what it is to catch, caught.
#[test]
fn rv_poison_fires() {
    let how = env("RV_FIRE", 0);
    if how == 0 || !poison::on() {
        return;
    }
    unsafe {
        match how {
            1 => {
                let v = vec![7u64; 1000];
                let p = v.as_ptr();
                drop(v);
                assert_eq!(std::ptr::read_volatile(p), 0xdbdb_dbdb_dbdb_dbdb);
                println!("RV poison: a read after a free reads the byte");
            }
            2 => {
                let mut v = vec![7u8; 100];
                std::ptr::write_volatile(v.as_mut_ptr().add(103), 1);
                drop(v);
                unreachable!("a write past the end passed");
            }
            3 => {
                let n = 1 << 20;
                let how = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
                let p = libc::mmap(std::ptr::null_mut(), n, libc::PROT_READ, how, -1, 0);
                assert_eq!(libc::munmap(p, n), 0);
                let q = libc::mmap(std::ptr::null_mut(), n, libc::PROT_READ, how, -1, 0);
                println!("RV poison: the same address again: {}", p == q);
                std::ptr::read_volatile(p as *const u8);
                unreachable!("a read of what was unmapped passed");
            }
            _ => {
                // The engine's own: a store made, filled, sealed and dropped.
                let dir = std::env::temp_dir().join(format!("rv-fire-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                let mut db = Db::create(&dir, Options::default()).unwrap();
                for i in 0..200_000u32 {
                    db.put(&i.to_be_bytes(), &[1; 100]);
                }
                db.flush().unwrap();
                drop(db);
                let _ = std::fs::remove_dir_all(&dir);
                println!(
                    "RV poison: the store unmapped {}",
                    poison::UNMAPPED.load(SeqCst)
                );
            }
        }
    }
}

/// One thread writes one key without a stop and another reads it: how many
/// reads end, and the longest. `RV_HOW`: 0 puts of one length, 1 appends to a
/// key of `len / 100` values, 2 the puts of 0 with a scan for the read.
/// `RV_BATCH=1`: the store's own thread under `Atomicity::Batch`, a commit a
/// write, for the comparison. `RV_GAP`: what the writer does between two
/// writes, in passes over its value.
#[test]
fn rv_starved() {
    let secs = env("RV_SECS", 2);
    let how = env("RV_HOW", 0);
    let batch = env("RV_BATCH", 0) == 1;
    let gap = env("RV_GAP", 0);
    for len in [
        64usize,
        1 << 10,
        4 << 10,
        16 << 10,
        64 << 10,
        256 << 10,
        1 << 20,
    ] {
        if env("RV_LEN", 0) != 0 && env("RV_LEN", 0) as usize != len {
            continue;
        }
        let dir = std::env::temp_dir().join(format!("rv-starved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            sync: SyncPolicy::Unlogged,
            atomicity: if batch {
                Atomicity::Batch
            } else {
                Atomicity::Write
            },
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        let values = (len / 100).max(1);
        if how == 1 {
            (0..values).for_each(|_| db.append(b"hot", &[7; 100]));
        } else {
            db.put(b"hot", &vec![7; len]);
        }
        db.commit().unwrap();
        let stop = AtomicBool::new(false);
        let (puts, refused, reads, longest) = (
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
            AtomicU64::new(0),
        );
        let r = db.reader().unwrap();
        let h = if batch {
            None
        } else {
            Some(db.writer().unwrap())
        };
        std::thread::scope(|s| {
            let (stop, puts, refused, reads, longest) = (&stop, &puts, &refused, &reads, &longest);
            if let Some(h) = h {
                // The list whole in the table the handles write, as the
                // values are after their first put.
                if how == 1 {
                    while !h.delete(b"hot").unwrap() {
                        db.commit().unwrap();
                    }
                    (0..values).for_each(|_| {
                        while !h.append(b"hot", &[7; 100]).unwrap() {
                            db.commit().unwrap();
                        }
                    });
                }
                s.spawn(move || {
                    let mut v = vec![7u8; if how == 1 { 100 } else { len }];
                    while !stop.load(SeqCst) {
                        for _ in 0..gap {
                            let to = v[0].wrapping_add(1);
                            v.fill(std::hint::black_box(to));
                        }
                        let done = match how {
                            1 => h.append(b"hot", &v),
                            _ => h.put(b"hot", &v),
                        };
                        match done.unwrap() {
                            true => puts.fetch_add(1, SeqCst),
                            false => {
                                std::thread::yield_now();
                                refused.fetch_add(1, SeqCst)
                            }
                        };
                    }
                });
            }
            s.spawn(move || {
                while !stop.load(SeqCst) {
                    let t = Instant::now();
                    let mut n = 0;
                    match how {
                        2 => drop(r.scan(b"", 10, |_: &[u8], _: &[u8]| n += 1).unwrap()),
                        _ => drop(r.read_all(b"hot", |_: &[u8]| n += 1).unwrap()),
                    }
                    assert!(n > 0, "the key was there before the first read");
                    let took = t.elapsed().as_micros() as u64;
                    longest.fetch_max(took, SeqCst);
                    reads.fetch_add(1, SeqCst);
                }
            });
            let end = Instant::now() + Duration::from_secs(secs);
            let v = vec![7u8; len];
            while Instant::now() < end {
                if batch {
                    match how {
                        1 => db.append(b"hot", &v[..100.min(len)]),
                        _ => db.put(b"hot", &v),
                    }
                    db.commit().unwrap();
                    puts.fetch_add(1, SeqCst);
                } else {
                    db.commit().unwrap();
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            stop.store(true, SeqCst);
        });
        println!(
            "RV starved: {} {len} bytes: {} writes ({} refused), {} reads in {secs} s, the longest {} us",
            ["puts of", "appends to a list of", "puts beside scans of"][how as usize],
            puts.load(SeqCst),
            refused.load(SeqCst),
            reads.load(SeqCst),
            longest.load(SeqCst)
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Handles append values with a number of their own each, and others take
/// them by read-modify-writes: every value is handed over once, by one call
/// or the read at the end, whatever freezes, lands or fills meanwhile; and
/// of each appender's the numbers a call hands over rise. `RV_KEYS`,
/// `RV_APP`, `RV_RMW`, `RV_LEN`, `RV_FLUSH_MS`, `RV_TABLE`, `RV_SEAL`.
#[test]
fn rv_drain() {
    let (secs, seed) = (env("RV_SECS", 10), env("RV_SEED", 1));
    let (keys, app, rmw) = (env("RV_KEYS", 1), env("RV_APP", 1), env("RV_RMW", 1));
    let (len, every) = (env("RV_LEN", 92) as usize, env("RV_FLUSH_MS", 1000));
    let dir = std::env::temp_dir().join(format!("rv-drain-{}-{seed}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let d = Options::default();
    let opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        seal_bytes: env("RV_SEAL", d.seal_bytes as u64) as usize,
        shared_table_bytes: env("RV_TABLE", d.shared_table_bytes as u64) as usize,
        ..d
    };
    let opts = mixed(opts, seed);
    let mut db = Db::create(&dir, opts).unwrap();
    db.put(b"0", b"0");
    db.commit().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let key = |i: u64| format!("list{i}").into_bytes();
    let mut ts = Vec::new();
    for a in 0..app {
        let (h, stop) = (db.writer().unwrap(), stop.clone());
        let mut g = Rng(seed * 131 + a + 1);
        ts.push(std::thread::spawn(move || {
            let (mut n, mut refused) = (0u64, 0u64);
            // `RV_PACE_NS`: an append every so often, those missed made up.
            let (pace, from) = (env("RV_PACE_NS", 0), Instant::now());
            while !stop.load(SeqCst) {
                while pace > 0 && (from.elapsed().as_nanos() as u64) < n * pace {
                    std::hint::spin_loop();
                }
                let k = key(g.below(keys));
                let mut v = vec![a as u8; 9 + len];
                v[1..9].copy_from_slice(&n.to_le_bytes());
                if h.append(&k, &v).unwrap() {
                    n += 1;
                } else {
                    refused += 1;
                    std::thread::sleep(Duration::from_micros(50));
                }
            }
            (n, refused)
        }));
    }
    let mut rs = Vec::new();
    for a in 0..rmw {
        let (h, stop) = (db.writer().unwrap(), stop.clone());
        let mut g = Rng(seed * 733 + a + 1);
        rs.push(std::thread::spawn(move || {
            let mut got: HashMap<u8, Vec<u64>> = HashMap::new();
            let (mut n, mut refused, mut longest, mut most, mut gap, mut run) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
            let mut last = Instant::now();
            let mut worst = String::new();
            while !stop.load(SeqCst) {
                // `RV_RMW_EVERY_US`: a read-modify-write, and then a rest.
                if env("RV_RMW_EVERY_US", 0) > 0 {
                    std::thread::sleep(Duration::from_micros(env("RV_RMW_EVERY_US", 0)));
                }
                let k = key(g.below(keys));
                let mut v = vec![200 + a as u8; 9 + len];
                v[1..9].copy_from_slice(&n.to_le_bytes());
                let at = Instant::now();
                let (mut here, mut before) = (0u64, HashMap::<u8, u64>::new());
                let done = h
                    .rmw(&k, &v, |o: &[u8]| {
                        let id = u64::from_le_bytes(o[1..9].try_into().unwrap());
                        assert!(o[9..].iter().all(|&b| b == o[0]), "torn");
                        if let Some(b) = before.insert(o[0], id) {
                            assert!(b < id, "{} of {} after {b}", id, o[0]);
                        }
                        got.entry(o[0]).or_default().push(id);
                        here += 1;
                    })
                    .unwrap();
                let took = at.elapsed().as_micros() as u64;
                longest = longest.max(took);
                if done {
                    n += 1;
                    let since = last.elapsed().as_micros() as u64;
                    if here > most {
                        most = here;
                        worst = format!("{here} values by a call of {took} us, {since} us after the last one made, {run} refused between");
                    }
                    gap = gap.max(since);
                    last = Instant::now();
                    run = 0;
                } else {
                    refused += 1;
                    run += 1;
                    std::thread::sleep(Duration::from_micros(50));
                }
            }
            (got, n, refused, longest, gap, worst)
        }));
    }
    let end = Instant::now() + Duration::from_secs(secs);
    let mut flushed = Instant::now();
    let mut longest_commit = 0u64;
    while Instant::now() < end && !rs.iter().any(|t| t.is_finished()) {
        let at = Instant::now();
        db.commit().unwrap();
        longest_commit = longest_commit.max(at.elapsed().as_micros() as u64);
        if flushed.elapsed() >= Duration::from_millis(every) {
            db.flush().unwrap();
            flushed = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    stop.store(true, SeqCst);
    let mut wrote: HashMap<u8, u64> = HashMap::new();
    let mut of_app = 0;
    for (a, t) in ts.into_iter().enumerate() {
        let (n, r) = t.join().unwrap();
        wrote.insert(a as u8, n);
        of_app += r;
    }
    let mut all: HashMap<u8, Vec<u64>> = HashMap::new();
    for (a, t) in rs.into_iter().enumerate() {
        let (got, n, refused, longest, gap, worst) = t.join().unwrap();
        println!("RV drain: {a}: {n} made, {refused} refused, the longest call {longest} us, the longest without one {gap} us; the most: {worst}");
        wrote.insert(200 + a as u8, n);
        for (k, v) in got {
            all.entry(k).or_default().extend(v);
        }
    }
    println!("RV drain: the appenders were refused {of_app} times; the longest commit {longest_commit} us");
    for i in 0..keys {
        db.read_all(&key(i), |o: &[u8]| {
            all.entry(o[0])
                .or_default()
                .push(u64::from_le_bytes(o[1..9].try_into().unwrap()));
        })
        .unwrap();
    }
    for (who, n) in &wrote {
        let mut got = all.remove(who).unwrap_or_default();
        got.sort_unstable();
        let twice = got.windows(2).filter(|w| w[0] == w[1]).count();
        got.dedup();
        println!(
            "RV drain: of {who}: {n} written, {} handed over, {twice} twice",
            got.len()
        );
        assert!(
            twice == 0 && got.len() as u64 == *n,
            "of {who}: {n} written, {} handed over, {twice} twice",
            got.len()
        );
    }
    assert!(all.is_empty());
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Handles append to one key without a pause, and another reads it, by the
/// public calls alone: how many reads end, the longest of them, and the time
/// from the last one to end to the appenders' stop. `RV_APP`, `RV_LEN`,
/// `RV_FLUSH_MS` (0: no flush), `RV_SCAN=1`: by a scan.
#[test]
fn rv_read_a_list() {
    let (secs, app) = (env("RV_SECS", 10), env("RV_APP", 1));
    let (len, every) = (env("RV_LEN", 92) as usize, env("RV_FLUSH_MS", 0));
    let scan = env("RV_SCAN", 0) == 1;
    let dir = std::env::temp_dir().join(format!("rv-list-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    db.put(b"0", b"0");
    db.commit().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let wrote = Arc::new(AtomicU64::new(0));
    let mut ts = Vec::new();
    for a in 0..app {
        let (h, stop, wrote) = (db.writer().unwrap(), stop.clone(), wrote.clone());
        ts.push(std::thread::spawn(move || {
            let v = vec![a as u8; 8 + len];
            // `RV_PACE_NS`: an append every so often, those missed made up.
            let (pace, from, mut n) = (env("RV_PACE_NS", 0), Instant::now(), 0u64);
            while !stop.load(SeqCst) {
                while pace > 0 && (from.elapsed().as_nanos() as u64) < n * pace {
                    std::hint::spin_loop();
                }
                n += 1;
                if h.append(b"list", &v).unwrap() {
                    wrote.fetch_add(1, SeqCst);
                } else {
                    std::thread::sleep(Duration::from_micros(50));
                }
            }
        }));
    }
    let r = db.reader().unwrap();
    let (s2, w2) = (stop.clone(), wrote.clone());
    let t = std::thread::spawn(move || {
        let (mut reads, mut longest, mut most, mut begun) = (0u64, 0u64, 0u64, 0u64);
        while !s2.load(SeqCst) {
            if env("RV_READ_EVERY_US", 0) > 0 {
                std::thread::sleep(Duration::from_micros(env("RV_READ_EVERY_US", 0)));
            }
            let at = Instant::now();
            begun += 1;
            let was = w2.load(SeqCst);
            let mut n = 0u64;
            if scan {
                r.scan(b"list", 1, |_: &[u8], _: &[u8]| n += 1).unwrap();
            } else {
                r.read_all(b"list", |_: &[u8]| n += 1).unwrap();
            }
            longest = longest.max(at.elapsed().as_micros() as u64);
            most = most.max(n);
            assert!(n >= was, "{n} values of {was} that were in before the read");
            if !s2.load(SeqCst) {
                reads += 1;
            }
        }
        (reads, begun, longest, most)
    });
    let end = Instant::now() + Duration::from_secs(secs);
    let mut flushed = Instant::now();
    while Instant::now() < end {
        db.commit().unwrap();
        if every > 0 && flushed.elapsed() >= Duration::from_millis(every) {
            db.flush().unwrap();
            flushed = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    stop.store(true, SeqCst);
    for t in ts {
        t.join().unwrap();
    }
    let (reads, begun, longest, most) = t.join().unwrap();
    println!("RV list: {app} appending {} bytes for {secs} s: {} values, {begun} reads begun, {reads} ended before the appenders, the longest {longest} us, of {most} values at the most", 8 + len, wrote.load(SeqCst));
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
