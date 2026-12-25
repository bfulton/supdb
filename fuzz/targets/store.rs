//! A whole store with some of its files' bytes changed, every checksum made
//! to match (`supdb_guided`) and every tag of the cipher too: opened, read by
//! every kind of read, written, sealed, merged, closed and opened again.
//! No thread of it panics, runs without end, or takes memory without end.
#![no_main]
use libfuzzer_sys::fuzz_target;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use supdb::crypt::{Aead, NONCE, TAG};
use supdb::{
    Db, Encryption, Isolation, KeyCheck, Options, StoreCipher, SyncPolicy, Upkeep, ZPages, ZStride,
};

struct Null;
impl Aead for Null {
    fn encrypt(&self, _: &[u8; NONCE], _: &[u8], _: &mut [u8]) -> [u8; TAG] {
        [0x5a; TAG]
    }
    fn decrypt(&self, _: &[u8; NONCE], _: &[u8], _: &mut [u8], _: &[u8; TAG]) -> bool {
        true
    }
}

const SHAPES: usize = 5;

fn options(shape: usize) -> Options {
    let mut o = Options {
        seal_bytes: 8 << 10,
        partition_bytes: Some(12 << 10),
        l0_trigger: 3,
        sync: SyncPolicy::Explicit,
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        zpages_stride: ZStride::Off,
        upkeep: Upkeep::Inline,
        ..Options::default()
    };
    match shape {
        1 => o.one_file = true,
        2 => o.zpages_stride = ZStride::Forced,
        3 => {
            o.encryption = Encryption::Cipher(StoreCipher::new(Null, |_: &[u8; 32]| Null).key_id(7))
        }
        4 => o.zpages = ZPages::Off,
        _ => {}
    }
    o
}

fn key(i: u32) -> Vec<u8> {
    format!("k{i:05}").into_bytes()
}

/// A store with every kind of file: partitions with their ordered indexes and
/// forms, pieces of L0, a run of ordered ingest, a log with batches, deletes
/// and long values, and both manifest slots.
fn build(d: &Path, shape: usize) {
    let mut db = Db::create(d, options(shape)).unwrap();
    for round in 0..3u32 {
        for i in 0..260u32 {
            let k = i.wrapping_mul(97) % 260;
            db.append(
                &key(k),
                format!("v{round}-{k}")
                    .repeat(1 + (k % 5) as usize)
                    .as_bytes(),
            );
            if i % 40 == 39 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    db.settle().unwrap();
    for i in 0..60u32 {
        db.put(&key(i * 3 % 60), format!("w{i}").as_bytes());
    }
    db.delete(&key(7));
    db.append(&key(9), &vec![b'L'; 5000]);
    db.commit().unwrap();
    db.flush().unwrap();
    for i in 0..300u32 {
        db.put(&key(1000 + i), format!("run{i}").as_bytes());
        if i % 50 == 49 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.sync().unwrap();
    db.put(&key(5), b"late");
    db.delete(&key(11));
    db.append(&key(12), &vec![b'M'; 3000]);
    db.append(b"", b"");
    db.append(&[0xff; 20], b"last");
    db.commit().unwrap();
    db.scan(b"", 10_000, |_: &[u8], _: &[u8]| ()).unwrap();
    db.sync().unwrap();
    // As a kill leaves it: the log unsealed, the run open.
    db.crash();
}

type Files = Vec<(PathBuf, Vec<u8>)>;

/// Every file under `at`, by its path from `root`: one a store open there
/// takes away meanwhile is left out.
fn walk(root: &Path, at: &Path, out: &mut Files) {
    let mut names: Vec<_> = std::fs::read_dir(at)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    names.sort();
    for p in names {
        if p.is_dir() {
            walk(root, &p, out);
        } else {
            match std::fs::read(&p) {
                Ok(b) => out.push((p.strip_prefix(root).unwrap().to_path_buf(), b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => panic!("{}: {e}", p.display()),
            }
        }
    }
}

/// The directory `d` made of `files` and nothing else.
fn lay(d: &Path, files: &Files) {
    let _ = std::fs::remove_dir_all(d);
    std::fs::create_dir_all(d).unwrap();
    for (n, b) in files {
        let p = d.join(n);
        if let Some(up) = p.parent() {
            std::fs::create_dir_all(up).unwrap();
        }
        std::fs::write(p, b).unwrap();
    }
}

fn root() -> PathBuf {
    std::env::temp_dir().join(format!("supdb-next-guided-{}", std::process::id()))
}

/// The stores the inputs edit, one a shape. Two builds of one differ, in
/// whether its last run had closed and in the names and bytes a cipher
/// draws, and an input is of the store it was found over: under
/// `GUIDED_STORES` they are kept in the directory it names, and taken from
/// there where they stand.
fn pristine() -> &'static Vec<Files> {
    static P: OnceLock<Vec<Files>> = OnceLock::new();
    P.get_or_init(|| {
        let kept = std::env::var_os("GUIDED_STORES").map(PathBuf::from);
        (0..SHAPES)
            .map(|s| {
                let mut f = Vec::new();
                let kept = kept.as_ref().map(|k| k.join(format!("p{s}")));
                if let Some(k) = kept.as_ref().filter(|k| k.exists()) {
                    walk(k, k, &mut f);
                    return f;
                }
                let d = root().join(format!("p{s}"));
                let _ = std::fs::remove_dir_all(&d);
                std::fs::create_dir_all(d.parent().unwrap()).unwrap();
                build(&d, s);
                walk(&d, &d, &mut f);
                if let Some(k) = &kept {
                    lay(k, &f);
                }
                if std::env::var_os("LIST").is_some() {
                    for (n, b) in &f {
                        eprintln!("shape {s}: {} {}", n.display(), b.len());
                    }
                }
                let _ = std::fs::remove_dir_all(&d);
                f
            })
            .collect()
    })
}

struct In<'a>(&'a [u8]);
impl In<'_> {
    fn u8(&mut self) -> u8 {
        let (a, b) = self.0.split_first().map_or((0, &[][..]), |(a, b)| (*a, b));
        self.0 = b;
        a
    }
    fn u16(&mut self) -> usize {
        self.u8() as usize | (self.u8() as usize) << 8
    }
    fn u64(&mut self) -> u64 {
        (0..8).fold(0, |a, i| a | (self.u8() as u64) << (8 * i))
    }
}

fn edit(f: &mut Files, r: &mut In<'_>) {
    let mut edits = 0;
    while !r.0.is_empty() && edits < 24 && !f.is_empty() {
        edits += 1;
        let what = r.u8();
        let n = r.u8() as usize % f.len();
        let hi = r.u8() as usize;
        let at = r.u16() | hi << 16;
        let len = f[n].1.len();
        let b = &mut f[n].1;
        let put = |b: &mut Vec<u8>, at: usize, v: &[u8]| {
            if b.is_empty() {
                return;
            }
            let at = at % b.len();
            let e = (at + v.len()).min(b.len());
            b[at..e].copy_from_slice(&v[..e - at]);
        };
        match what % 14 {
            0 => {
                let v = r.u8();
                put(b, at, &[v]);
            }
            1 | 2 => {
                let v = r.u16() as u16;
                put(b, at, &v.to_le_bytes());
            }
            3 | 4 => {
                let v = r.u64() as u32;
                put(b, at & !3, &v.to_le_bytes());
            }
            5 | 6 => {
                let v = r.u64();
                put(b, at & !7, &v.to_le_bytes());
            }
            7 => b.truncate(at % (len + 1)),
            8 => {
                let add = r.u16() % 9000;
                b.resize(len + add, 0);
            }
            9 => {
                let m = r.u8() as usize % f.len();
                let t = f[m].1.clone();
                f[n].1 = t;
            }
            10 => {
                f.remove(n);
            }
            11 => {
                // A stretch of the file over another of it.
                let (from, n) = (r.u16(), 1 + r.u8() as usize * 16);
                if len > n {
                    let v = b[from % (len - n)..][..n].to_vec();
                    put(b, at, &v);
                }
            }
            12 => {
                // One less, one more, near the top.
                if len >= 8 {
                    let at = (at % (len - 7)) & !7;
                    let w = u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
                    let w = match r.u8() % 6 {
                        0 => w.wrapping_add(1),
                        1 => w.wrapping_sub(1),
                        2 => u64::MAX,
                        3 => 0,
                        4 => w << 32,
                        _ => u64::MAX - 7,
                    };
                    b[at..at + 8].copy_from_slice(&w.to_le_bytes());
                }
            }
            _ => {
                if len >= 4 {
                    let at = (at % (len - 3)) & !3;
                    let w = u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
                    let w = match r.u8() % 6 {
                        0 => w.wrapping_add(1),
                        1 => w.wrapping_sub(1),
                        2 => u32::MAX,
                        3 => 0,
                        4 => w ^ 0x8000_0000,
                        _ => w << 8,
                    };
                    b[at..at + 4].copy_from_slice(&w.to_le_bytes());
                }
            }
        }
    }
}

fn reads(db: &supdb::Reader) {
    for i in [5u32, 9, 11, 12, 100, 1000, 1299] {
        let k = key(i);
        let _ = db.read_all(&k, |_: &[u8]| ());
        let _ = db.count(&k);
        let _ = db.scan(&k, 4, |_: &[u8], _: &[u8]| ());
    }
    let _ = db.read_all(b"", |_: &[u8]| ());
    let _ = db.read_all(&[0xff; 20], |_: &[u8]| ());
    let _ = db.scan(b"", 3000, |_: &[u8], _: &[u8]| ());
    let _ = db.scan_page(&key(40), 30, |_: &[u8], _: &[u8]| ());
    let mut c = db.cursor(b"", 700);
    while let Ok(Some(_)) = c.next_value() {}
}

fuzz_target!(
    init: {
        pristine();
        if std::env::var_os("LIST").is_some() {
            std::process::exit(0);
        }
    },
    |data: &[u8]| {
        let mut r = In(data);
        let shape = r.u8() as usize % SHAPES;
        let how = r.u8();
        let mut f = pristine()[shape].clone();
        edit(&mut f, &mut r);
        let d = root().join("s");
        lay(&d, &f);
        let mut o = options(shape);
        if how & 1 != 0 {
            o.key_check = KeyCheck::AtFirstRead;
        }
        if how & 2 != 0 {
            o.key_check = KeyCheck::Never;
        }
        if how & 4 != 0 {
            o.zpages = ZPages::Off;
        }
        let Ok(mut db) = Db::open(&d, o) else { return };
        reads(&db);
        if how & 64 != 0 {
            if let Ok(h) = db.reader() {
                reads(&h);
            }
            for i in [Isolation::Snapshot, Isolation::Dirty] {
                if let Ok(h) = db.reader() {
                    let _ = h.set_isolation(i);
                    let _ = h.scan(b"", 500, |_: &[u8], _: &[u8]| ());
                }
            }
        }
        if how & 8 != 0 {
            for i in 0..200u32 {
                db.append(&key(i * 7 % 200), b"again and again");
            }
            db.delete(&key(3));
            let _ = db.commit();
            let _ = db.flush();
            let _ = db.settle();
            reads(&db);
        }
        if how & 16 != 0 {
            // As a kill leaves it: the files as they stand while the store is
            // open, laid again once it has closed. `Db::crash` keeps its
            // store's memory for good, which a process of this many stores
            // has not got.
            let mut left = Files::new();
            walk(&d, &d, &mut left);
            let _ = db.close();
            lay(&d, &left);
        } else {
            let _ = db.close();
        }
        if how & 32 != 0 {
            if let Ok(db) = Db::open(&d, options(shape)) {
                reads(&db);
                let _ = db.close();
            }
        }
    }
);
