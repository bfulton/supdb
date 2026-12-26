//! Writes the stores of `tests/data/v0.1.0/` with the released v0.1.0.
//!
//! Built as an example of the tag's crate by `make.sh`, which copies it in;
//! it is not part of today's crate. `gen.rs <out> <files|onefile> <clear|cipher>`
//! makes one store at `<out>/store` and its expected contents at
//! `<out>/expected.txt`.
//!
//! The parent writes base keys, flushes them into partitions, seals a
//! level-0 piece beside them and drops the store unclosed, since a close
//! would merge the piece. A child then opens the store,
//! commits batches to the log, freezes them into a seal held before it
//! lands (so the log's frames stand past the last seal and the live table
//! is empty), and ingests in key order above the store's greatest, each
//! batch acknowledged on stdout once its commit returned. The parent kills
//! it with SIGKILL after `ACKS` acknowledgements and records every one it
//! read.
//!
//! `gen.rs <out> pending <clear|cipher>` makes a store of files under
//! `manifest_pending` instead (`pending`), without an `expected.txt`.
//!
//! `gen.rs <out> merging <clear|cipher>` makes a store of files as a kill
//! leaves it between a merge's manifest and the unlink of its inputs
//! (`merging`), without an `expected.txt`: the newer slot names the output,
//! and the older one the inputs, which stand.
//!
//! `gen.rs <out> sealed <clear|cipher>` makes one as a kill leaves it behind a
//! seal and ahead of its log file's retirement (`sealed`), of the same records.
//!
//! `gen.rs <out> merged <clear|cipher>` makes a store in one file closed in
//! order after a merge (`merged`), of the same records: the older slot names
//! the inputs, whose room in the data file still holds them.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use ring::aead::{Aad, LessSafeKey, Nonce, Tag, UnboundKey, AES_256_GCM};
use supdb::{Db, Encryption, Options, StoreCipher, SyncPolicy};

/// AES-256-GCM as v0.1.0's `tests/common` defines it.
pub struct Gcm(LessSafeKey);

impl Gcm {
    pub fn new(key: &[u8; 32]) -> Gcm {
        Gcm(LessSafeKey::new(
            UnboundKey::new(&AES_256_GCM, key).expect("a 32-byte key"),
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
        let nonce = Nonce::assume_unique_for_key(*nonce);
        let tag = self
            .0
            .seal_in_place_separate_tag(nonce, Aad::from(aad), buf)
            .expect("a chunk is far under the cipher's limit");
        tag.as_ref().try_into().expect("a sixteen-byte tag")
    }
    fn decrypt(
        &self,
        nonce: &[u8; supdb::crypt::NONCE],
        aad: &[u8],
        buf: &mut [u8],
        tag: &[u8; supdb::crypt::TAG],
    ) -> bool {
        let nonce = Nonce::assume_unique_for_key(*nonce);
        self.0
            .open_in_place_separate_tag(nonce, Aad::from(aad), Tag::from(*tag), buf, 0..)
            .is_ok()
    }
}

/// The key byte of the test cipher: `cipher(n)` of v0.1.0's `tests/cipher.rs`.
const CIPHER_N: u8 = 7;
/// Acknowledged ingest batches before the kill.
const ACKS: usize = 12;
/// Keys a batch of ordered ingest holds.
const RUN_BATCH: usize = 6;

fn cipher(n: u8) -> StoreCipher {
    StoreCipher::new(Gcm::new(&[n; 32]), Gcm::new).key_id(u64::from(n))
}

fn options(one_file: bool, cipher_on: bool, seal_bytes: usize) -> Options {
    Options {
        one_file,
        encryption: if cipher_on {
            Encryption::Cipher(cipher(CIPHER_N))
        } else {
            Encryption::None
        },
        seal_bytes,
        partition_bytes: Some(8 << 10),
        l0_trigger: 4,
        ..Options::default()
    }
}

/// The store's contents as the calls made them: append adds a value, put
/// replaces the run with one, delete takes the key away.
#[derive(Default)]
struct Model(BTreeMap<Vec<u8>, Vec<Vec<u8>>>);

enum Op {
    Append(Vec<u8>, Vec<u8>),
    Put(Vec<u8>, Vec<u8>),
    Delete(Vec<u8>),
}

impl Model {
    fn apply(&mut self, db: &mut Db, op: Op) {
        match &op {
            Op::Append(k, v) => {
                db.append(k, v);
            }
            Op::Put(k, v) => {
                db.put(k, v);
            }
            Op::Delete(k) => {
                db.delete(k);
            }
        }
        self.record(op);
    }

    fn record(&mut self, op: Op) {
        match op {
            Op::Append(k, v) => self.0.entry(k).or_default().push(v),
            Op::Put(k, v) => drop(self.0.insert(k, vec![v])),
            Op::Delete(k) => drop(self.0.remove(&k)),
        }
    }
}

fn val(tag: &str, i: usize) -> Vec<u8> {
    format!("{tag}{i:05}").into_bytes()
}

/// Every key the parent writes first, with the values appended to it.
fn base() -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    let mut out: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
    // Keys of 16 bytes: partitions fenced by whole keys.
    for i in 0..300 {
        out.push((format!("k16:{i:012}").into_bytes(), vec![val("a", i)]));
    }
    // A long shared prefix, past the 16 bytes a fence keeps: fences cut
    // inside it name the prefix and nothing of what follows.
    for i in 0..120 {
        let k = format!("a-shared-prefix-longer-than-any-fence/{i:05}");
        out.push((k.into_bytes(), vec![val("p", i)]));
    }
    // A prefix of fifteen bytes: fences differ in the last byte they keep.
    for i in 0..120 {
        out.push((
            format!("fifteen-bytes-p{i:03}").into_bytes(),
            vec![val("q", i)],
        ));
    }
    // Mixed lengths, one to sixty bytes.
    for i in 0..120 {
        let mut k = format!("mix{i:03}").into_bytes();
        k.truncate(1 + i % 7);
        k.extend(std::iter::repeat_n(b'x', i % 54));
        k.extend(format!("{i}").into_bytes());
        out.push((k, vec![val("m", i)]));
    }
    // The empty key, and keys of 0x00 and 0xff bytes.
    out.push((Vec::new(), vec![b"empty-0".to_vec(), b"empty-1".to_vec()]));
    out.push((vec![0x00], vec![b"zero".to_vec()]));
    out.push((
        b"emptyval".to_vec(),
        vec![Vec::new(), b"x".to_vec(), Vec::new()],
    ));
    out.push((vec![0xff], vec![b"ff1".to_vec()]));
    out.push((vec![0xff; 17], vec![b"ff17".to_vec()]));
    // Keys over 64 bytes.
    for (i, n) in [65usize, 100, 300, 1200].into_iter().enumerate() {
        let mut k = format!("long{i}:").into_bytes();
        k.resize(n, b'L');
        out.push((k, vec![val("l", i), val("l2-", i)]));
    }
    // Keys of several values.
    for i in 0..40 {
        let vs = (0..1 + i % 6)
            .map(|j| val(&format!("multi{j}-"), i))
            .collect();
        out.push((format!("multi:{i:03}").into_bytes(), vs));
    }
    // Values past `inline_bytes` (256).
    out.push((b"big:0".to_vec(), vec![vec![0xb0; 300]]));
    out.push((b"big:1".to_vec(), vec![vec![0xb1; 3000], b"small".to_vec()]));
    out.push((
        b"big:2".to_vec(),
        (0..12).map(|j| vec![0xb2 ^ j as u8; 40]).collect(),
    ));
    out
}

/// A fixed shuffle: the base keys are not written in key order, so no run
/// of ordered ingest takes them.
fn shuffled<T>(mut v: Vec<T>) -> Vec<T> {
    let mut s = 0x5eed_u64;
    for i in (1..v.len()).rev() {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        v.swap(i, (s >> 33) as usize % (i + 1));
    }
    v
}

fn hex(b: &[u8]) -> String {
    if b.is_empty() {
        return "-".into();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The keys of ingest batch `b`: above every key the store holds.
fn run_key(b: usize, j: usize) -> Vec<u8> {
    let mut k = vec![0xff; 20];
    k.extend(format!("run{b:04}-{j}").into_bytes());
    k
}

fn run_val(b: usize, j: usize) -> Vec<u8> {
    format!("r{b}.{j}").into_bytes()
}

/// The log's batches past the last seal, applied by the child to `m`.
fn log_ops() -> Vec<Vec<Op>> {
    let mut batches = Vec::new();
    for c in 0..4usize {
        let mut b = Vec::new();
        for i in 0..20 {
            let n = c * 70 + i * 3;
            b.push(Op::Append(format!("k16:{n:012}").into_bytes(), val("w", c)));
        }
        b.push(Op::Delete(format!("k16:{:012}", 500 + c).into_bytes()));
        b.push(Op::Put(
            format!("multi:{:03}", 10 + c).into_bytes(),
            val("wput", c),
        ));
        b.push(Op::Append(
            format!("logonly:{c}").into_bytes(),
            val("lo", c),
        ));
        b.push(Op::Append(Vec::new(), format!("empty-w{c}").into_bytes()));
        batches.push(b);
    }
    batches.push(vec![
        Op::Delete(b"big:0".to_vec()),
        Op::Append(b"big:1".to_vec(), vec![0xb3; 700]),
        Op::Delete(format!("fifteen-bytes-p{:03}", 7).into_bytes()),
    ]);
    batches
}

/// The parent's phases: every key, flushed into partitions; then deletes,
/// replacements and appends sealed into one level-0 piece beside them.
fn parent_phases(dir: &Path, one_file: bool, cipher_on: bool, m: &mut Model) {
    let mut db = Db::create(dir, options(one_file, cipher_on, 16 << 10)).unwrap();
    // Values of one key keep their order: shuffle by key, then emit each
    // key's values together.
    let ops = shuffled(base());
    for (n, (k, vs)) in ops.into_iter().enumerate() {
        for v in vs {
            m.apply(&mut db, Op::Append(k.clone(), v));
        }
        if n % 400 == 399 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();

    // The level-0 piece: across the whole key range.
    for i in (0..300).step_by(23) {
        m.apply(&mut db, Op::Delete(format!("k16:{i:012}").into_bytes()));
    }
    for i in (0..120).step_by(17) {
        let k = format!("a-shared-prefix-longer-than-any-fence/{i:05}").into_bytes();
        m.apply(&mut db, Op::Put(k, val("P", i)));
    }
    for i in (0..40).step_by(3) {
        m.apply(
            &mut db,
            Op::Append(format!("multi:{i:03}").into_bytes(), val("l0-", i)),
        );
    }
    m.apply(&mut db, Op::Append(Vec::new(), b"empty-l0".to_vec()));
    m.apply(&mut db, Op::Append(b"l0only".to_vec(), vec![0x10; 500]));
    m.apply(&mut db, Op::Delete(vec![0x00]));
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    // Not `close`: its flush would merge the piece into the partitions.
    // Every commit is synced and the seal landed, so the drop loses
    // nothing.
    drop(db);
}

/// The child: the log's batches frozen into a seal held before it lands,
/// then ordered ingest above the greatest key, acknowledged on stdout.
fn child(dir: &Path, one_file: bool, cipher_on: bool) -> ! {
    let mut db = Db::open(dir, options(one_file, cipher_on, 1 << 20)).unwrap();
    let mut m = Model::default(); // the parent keeps the record
    for b in log_ops() {
        for op in b {
            m.apply(&mut db, op);
        }
        db.commit().unwrap();
    }
    db.hold_seal_landing(true);
    db.seal().unwrap();
    assert_eq!(db.frozen_tables(), 1, "the log's seal is in flight");
    let out = std::io::stdout();
    writeln!(out.lock(), "log").unwrap();
    for b in 0.. {
        for j in 0..RUN_BATCH {
            db.append(&run_key(b, j), &run_val(b, j));
        }
        db.commit().unwrap();
        let mut o = out.lock();
        writeln!(o, "ack {b}").unwrap();
        o.flush().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    unreachable!()
}

/// A store under `manifest_pending`, of two lives, whose newest slot names
/// its one segment pending and whose older slot names nothing. It ends by
/// `abort`, with a commit in the log behind the segment.
fn pending(dir: &Path, cipher_on: bool) -> ! {
    // The first life's one commit takes the log past `seal_bytes`, and the
    // log goes on in its next file: an open keeps the last one live.
    let opts = |seal_bytes| Options {
        sync: SyncPolicy::EveryN(1000),
        manifest_pending: true,
        direct_ingest: false,
        compact: false,
        ..options(false, cipher_on, seal_bytes)
    };
    let mut db = Db::create(dir, opts(3000)).unwrap();
    for i in 0..60 {
        db.put(format!("sealed{i:03}").as_bytes(), &val("s", i));
    }
    db.commit().unwrap();
    drop(db);
    let mut db = Db::open(dir, opts(1 << 20)).unwrap();
    db.seal().unwrap();
    while dir.join("wal-00000000").exists() {
        std::thread::yield_now();
    }
    db.put(b"logged", b"behind the segment");
    db.commit().unwrap();
    std::process::abort();
}

/// What `merging`'s store holds under key `i`, of forty.
fn merging_record(i: usize) -> (Vec<u8>, Vec<u8>) {
    let len = if i % 4 == 0 { 1000 } else { 100 };
    (format!("key{i:05}").into_bytes(), vec![i as u8; len])
}

/// A partition, and a flush that seals a piece beside it and merges the two.
/// Each file the store makes meanwhile is given a second name under `out`,
/// which keeps what the merge unlinks, and the slots are copied behind it.
fn merging(dir: &Path, out: &Path, cipher_on: bool) {
    let mut db = Db::create(dir, options(false, cipher_on, 1 << 20)).unwrap();
    let mut fill = |db: &mut Db, part: usize| {
        for i in (part..40).step_by(2) {
            let (k, v) = merging_record(i);
            db.put(&k, &v);
        }
        db.commit().unwrap();
    };
    fill(&mut db, 0);
    db.flush().unwrap();
    std::fs::create_dir_all(out).unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                for e in std::fs::read_dir(dir).unwrap().flatten() {
                    let n = e.file_name().into_string().unwrap();
                    let made = ["x-", "seg-", "pcs-", "par-", "ord-"]
                        .iter()
                        .any(|p| n.starts_with(p));
                    if made && !n.ends_with(".tmp") {
                        let _ = std::fs::hard_link(e.path(), out.join(n));
                    }
                }
            }
        });
        fill(&mut db, 1);
        db.flush().unwrap();
        done.store(true, Ordering::Relaxed);
    });
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let n = e.file_name().into_string().unwrap();
        // The lock is made by any open, and an empty run file holds nothing.
        if !out.join(&n).exists() && n != "LOCK" && !n.starts_with("direct-") {
            std::fs::copy(e.path(), out.join(n)).unwrap();
        }
    }
    drop(db);
    whole_by_either_slot(dir, out, cipher_on);
}

/// The store in `out` whole by either slot, to the release that wrote it.
fn whole_by_either_slot(dir: &Path, out: &Path, cipher_on: bool) {
    for gone in ["", "manifest", "manifest.alt"] {
        let t = dir.with_extension("read");
        std::fs::create_dir_all(&t).unwrap();
        for e in std::fs::read_dir(out).unwrap().flatten() {
            if e.file_name() != gone {
                std::fs::copy(e.path(), t.join(e.file_name())).unwrap();
            }
        }
        let db = Db::open(&t, options(false, cipher_on, 1 << 20)).unwrap();
        for (k, v) in (0..40).map(merging_record) {
            let mut read = Vec::new();
            db.read_all(&k, |v| read.push(v.to_vec())).unwrap();
            assert_eq!(read, [v], "without {gone:?}");
        }
        drop(db);
        std::fs::remove_dir_all(&t).unwrap();
    }
}

/// A partition, and a piece sealed beside it whose log file stands: the newer
/// slot names both, and the older one the partition, the log holding the rest.
fn sealed(dir: &Path, out: &Path, cipher_on: bool) {
    let mut db = Db::create(dir, options(false, cipher_on, 1 << 20)).unwrap();
    // The records of 1,000 bytes last: a sealed piece has value blocks.
    for part in [1, 0] {
        for i in (part..40).step_by(2) {
            let (k, v) = merging_record(i);
            db.put(&k, &v);
        }
        db.commit().unwrap();
        if part == 1 {
            db.flush().unwrap();
        }
    }
    let slots = || ["manifest", "manifest.alt"].map(|n| std::fs::read(dir.join(n)).unwrap());
    let before = slots();
    db.seal().unwrap();
    while slots() == before {
        std::thread::yield_now();
    }
    db.settle().unwrap();
    std::fs::create_dir_all(out).unwrap();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let n = e.file_name().into_string().unwrap();
        if n != "LOCK" && !n.starts_with("direct-") {
            std::fs::copy(e.path(), out.join(n)).unwrap();
        }
    }
    drop(db);
    whole_by_either_slot(dir, out, cipher_on);
}

/// A partition, a flush that seals a piece beside it and merges the two, and
/// a close: one file, whose bytes at the inputs' places nothing wrote over.
fn merged(dir: &Path, out: &Path, cipher_on: bool) {
    let mut db = Db::create(dir, options(true, cipher_on, 1 << 20)).unwrap();
    for part in [0, 1] {
        for i in (part..40).step_by(2) {
            let (k, v) = merging_record(i);
            db.put(&k, &v);
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    db.close().unwrap();
    std::fs::create_dir_all(out).unwrap();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let n = e.file_name().into_string().unwrap();
        if n != "LOCK" && !n.starts_with("direct-") {
            std::fs::copy(e.path(), out.join(n)).unwrap();
        }
    }
    whole_by_either_slot(dir, out, cipher_on);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out = PathBuf::from(&args[1]);
    if args[2] == "pending" {
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        pending(&out.join("store"), args[3] == "cipher");
    }
    if args[2] == "merging" {
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        return merging(&out.join("live"), &out.join("store"), args[3] == "cipher");
    }
    if args[2] == "sealed" {
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        return sealed(&out.join("live"), &out.join("store"), args[3] == "cipher");
    }
    if args[2] == "merged" {
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        return merged(&out.join("live"), &out.join("store"), args[3] == "cipher");
    }
    let one_file = match args[2].as_str() {
        "files" => false,
        "onefile" => true,
        s => panic!("store kind {s}"),
    };
    let cipher_on = match args[3].as_str() {
        "clear" => false,
        "cipher" => true,
        s => panic!("cipher {s}"),
    };
    let dir = out.join("store");
    if args.get(4).map(String::as_str) == Some("child") {
        child(&dir, one_file, cipher_on);
    }
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let mut m = Model::default();
    parent_phases(&dir, one_file, cipher_on, &mut m);

    let mut c = Command::new(std::env::current_exe().unwrap())
        .args([&args[1], &args[2], &args[3], "child"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(c.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "log");
    // The log's batches: committed before "log" was written.
    for op in log_ops().into_iter().flatten() {
        m.record(op);
    }
    let mut acked = Vec::new();
    while acked.len() < ACKS {
        let l = lines.next().expect("the child ended").unwrap();
        acked.push(l.strip_prefix("ack ").unwrap().parse::<usize>().unwrap());
    }
    c.kill().unwrap();
    let _ = c.wait();
    for l in lines.map_while(Result::ok) {
        acked.push(l.strip_prefix("ack ").unwrap().parse::<usize>().unwrap());
    }
    assert_eq!(acked, (0..acked.len()).collect::<Vec<_>>());

    let mut f = std::fs::File::create(out.join("expected.txt")).unwrap();
    writeln!(f, "# supdb v0.1.0 fixture: {} {}", args[2], args[3]).unwrap();
    writeln!(f, "# key <hex> then its values in order; - is empty").unwrap();
    writeln!(
        f,
        "# batch <n> acked|maybe then key=value pairs of ordered ingest"
    )
    .unwrap();
    writeln!(
        f,
        "# acked: its commit returned; maybe: begun, whole or absent"
    )
    .unwrap();
    writeln!(f, "cipher {}", if cipher_on { CIPHER_N } else { 0 }).unwrap();
    for (k, vs) in &m.0 {
        let vs: Vec<String> = vs.iter().map(|v| hex(v)).collect();
        writeln!(f, "key {} {}", hex(k), vs.join(" ")).unwrap();
    }
    let n = acked.len();
    for b in 0..=n {
        let kvs: Vec<String> = (0..RUN_BATCH)
            .map(|j| format!("{}={}", hex(&run_key(b, j)), hex(&run_val(b, j))))
            .collect();
        let what = if b < n { "acked" } else { "maybe" };
        writeln!(f, "batch {b} {what} {}", kvs.join(" ")).unwrap();
    }
}
