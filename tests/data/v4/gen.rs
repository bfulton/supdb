//! Writes the stores of `tests/data/v4/` with this tree's engine.
//!
//! Built as an example by `make.sh`, which copies it into a worktree of the
//! commit it names; it is not part of the crate. `gen.rs <out>
//! <files|onefile> <clean|crashed>` makes one store at `<out>/store`, its
//! expected contents at `<out>/expected.txt`, and for a store of files
//! each segment's contents as the engine's own reader reads them at
//! `<out>/segments.txt`.
//!
//! The parent writes base keys, flushes them into partitions with a form
//! file each, seals a level-0 piece beside them and drops the store
//! unclosed, since a close would merge the piece. A child then opens the
//! store and commits batches to the log.
//!
//! Crashed: the child freezes the log's batches into a seal held before it
//! lands (so the log's frames stand past the last seal), and ingests in
//! key order above the store's greatest, each batch acknowledged on stdout
//! once its commit returned. The parent kills it with SIGKILL after `ACKS`
//! acknowledgements and records every one it read.
//!
//! Clean: the child commits the same batches and `ACKS` batches of
//! ordered ingest, then closes the store.
//!
//! `gen.rs <out> runs` makes three small stores of files, `runs-unread`,
//! `runs-named` and `runs-noted`, of one history: a run of ordered ingest,
//! then log frames that delete a key of the run and add to another. In
//! the first a crash found the run under its temporary name alone. In the
//! second a crash cut the open that took the run after the slot named its
//! segment and before the `cov-` file said so. The third has the `cov-`
//! file. One `expected.txt` is all three's.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use supdb::{Blob, Db, Options, VecBytes, ZPages};

/// Acknowledged ingest batches before the kill.
const ACKS: usize = 12;
/// Keys a batch of ordered ingest holds.
const RUN_BATCH: usize = 6;

fn options(one_file: bool, seal_bytes: usize) -> Options {
    Options {
        one_file,
        seal_bytes,
        partition_bytes: Some(8 << 10),
        l0_trigger: 4,
        // A form file for every partition: the compact form, and the
        // stride form where a partition's keys and values allow it.
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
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
    // One run of numbers at one width, each with one eight-byte value:
    // partitions of these take the stride form.
    for i in 0..1200u64 {
        out.push((
            format!("n{i:011}").into_bytes(),
            vec![i.to_le_bytes().to_vec()],
        ));
    }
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
fn parent_phases(dir: &Path, one_file: bool, m: &mut Model) {
    let mut db = Db::create(dir, options(one_file, 16 << 10)).unwrap();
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

/// The child: the log's batches, then ordered ingest above the greatest
/// key, acknowledged on stdout. Crashed: the log's batches frozen into a
/// seal held before it lands, and the ingest goes on until the parent
/// kills it. Clean: `ACKS` batches of ingest and a close.
fn child(dir: &Path, one_file: bool, clean: bool) {
    let mut db = Db::open(dir, options(one_file, 1 << 20)).unwrap();
    let mut m = Model::default(); // the parent keeps the record
    for b in log_ops() {
        for op in b {
            m.apply(&mut db, op);
        }
        db.commit().unwrap();
    }
    if !clean {
        db.hold_seal_landing(true);
        db.seal().unwrap();
        assert_eq!(db.frozen_tables(), 1, "the log's seal is in flight");
    }
    let out = std::io::stdout();
    writeln!(out.lock(), "log").unwrap();
    for b in 0.. {
        if clean && b == ACKS {
            break;
        }
        for j in 0..RUN_BATCH {
            db.append(&run_key(b, j), &run_val(b, j));
        }
        db.commit().unwrap();
        let mut o = out.lock();
        writeln!(o, "ack {b}").unwrap();
        o.flush().unwrap();
        if !clean {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    db.close().unwrap();
}

/// Each segment file of a store of files, as the engine's reader reads it:
/// `seg <name> <keys>`, then a line for each pair a scan hands over,
/// `kv <key> <value>` in hex.
fn segments(dir: &Path, out: &Path) {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".sup") || n.starts_with("direct-"))
        .collect();
    names.sort();
    let mut f = std::fs::File::create(out).unwrap();
    writeln!(f, "# each segment as Blob reads it: seg <file> <keys>,").unwrap();
    writeln!(
        f,
        "# then kv <key> <value> in hex for each pair a scan hands over"
    )
    .unwrap();
    for n in names {
        let bytes = std::fs::read(dir.join(&n)).unwrap();
        let Ok(b) = Blob::open(VecBytes(bytes)) else {
            writeln!(f, "unread {n}").unwrap();
            continue;
        };
        writeln!(f, "seg {n} {}", b.keys()).unwrap();
        b.scan(b"", usize::MAX, |k, v| {
            writeln!(f, "kv {} {}", hex(k), hex(v)).unwrap();
        })
        .unwrap();
    }
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for f in std::fs::read_dir(from).unwrap() {
        let f = f.unwrap();
        std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
    }
}

fn names(dir: &Path, prefix: &str) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(prefix))
        .collect()
}

/// The three states a run of ordered ingest is met in with log frames
/// after it.
fn runs(out: &Path) {
    let key = |i: usize| format!("k{i:03}").into_bytes();
    let opts = || Options {
        zpages: ZPages::Off,
        seal_bytes: 1 << 20,
        ..Options::default()
    };
    let unread = out.join("runs-unread/store");
    std::fs::create_dir_all(&unread).unwrap();
    let mut m = Model::default();
    let mut db = Db::create(&unread, opts()).unwrap();
    for i in [3usize, 1, 2, 0] {
        m.apply(&mut db, Op::Append(key(i), val("base", i)));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // Nothing the writer hands over lands from here on. The seal leaves
    // the live table empty, which a run needs to begin.
    m.apply(&mut db, Op::Append(key(0), val("before", 0)));
    db.commit().unwrap();
    db.hold_seal_landing(true);
    db.seal().unwrap();
    for b in 0..3 {
        for j in 0..2 {
            let i = 10 + 2 * b + j;
            m.apply(&mut db, Op::Append(key(i), val("run", i)));
        }
        db.commit().unwrap();
    }
    m.apply(&mut db, Op::Delete(key(10)));
    m.apply(&mut db, Op::Append(key(11), val("after", 11)));
    m.apply(&mut db, Op::Append(key(0), val("after", 0)));
    db.commit().unwrap();
    db.crash();
    let tmp: Vec<String> = names(&unread, "direct-")
        .into_iter()
        .filter(|n| std::fs::metadata(unread.join(n)).unwrap().len() > 0)
        .collect();
    assert_eq!(tmp.len(), 1, "one run: {tmp:?}");

    let noted = out.join("runs-noted/store");
    copy(&unread, &noted);
    let before = [names(&noted, "seg-"), names(&noted, "pcs-")].concat();
    let db = Db::open(&noted, opts()).unwrap();
    db.crash();
    let cov = names(&noted, "cov-");
    assert_eq!(cov.len(), 1, "the run's range: {cov:?}");

    let named = out.join("runs-named/store");
    copy(&noted, &named);
    std::fs::remove_file(named.join(&cov[0])).unwrap();
    let made: Vec<String> = [names(&named, "seg-"), names(&named, "pcs-")]
        .concat()
        .into_iter()
        .filter(|n| !before.contains(n))
        .collect();
    assert_eq!(made.len(), 1, "the run's segment: {made:?}");
    std::fs::copy(named.join(&made[0]), named.join(&tmp[0])).unwrap();

    for d in ["runs-unread", "runs-named", "runs-noted"] {
        let mut f = std::fs::File::create(out.join(d).join("expected.txt")).unwrap();
        writeln!(f, "# key <hex> then its values in order").unwrap();
        writeln!(f, "cipher 0").unwrap();
        for (k, vs) in &m.0 {
            let vs: Vec<String> = vs.iter().map(|v| hex(v)).collect();
            writeln!(f, "key {} {}", hex(k), vs.join(" ")).unwrap();
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out = PathBuf::from(&args[1]);
    if args[2] == "runs" {
        let _ = std::fs::remove_dir_all(&out);
        runs(&out);
        return;
    }
    let one_file = match args[2].as_str() {
        "files" => false,
        "onefile" => true,
        s => panic!("store kind {s}"),
    };
    let clean = match args[3].as_str() {
        "clean" => true,
        "crashed" => false,
        s => panic!("state {s}"),
    };
    let dir = out.join("store");
    if args.get(4).map(String::as_str) == Some("child") {
        child(&dir, one_file, clean);
        return;
    }
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let mut m = Model::default();
    parent_phases(&dir, one_file, &mut m);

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
    if clean {
        assert!(c.wait().unwrap().success(), "the child's close");
    } else {
        c.kill().unwrap();
        let _ = c.wait();
    }
    for l in lines.map_while(Result::ok) {
        acked.push(l.strip_prefix("ack ").unwrap().parse::<usize>().unwrap());
    }
    assert_eq!(acked, (0..acked.len()).collect::<Vec<_>>());
    if !one_file {
        segments(&dir, &out.join("segments.txt"));
    }

    let mut f = std::fs::File::create(out.join("expected.txt")).unwrap();
    writeln!(
        f,
        "# supdb store format 4 or 5 fixture: {} {}",
        args[2], args[3]
    )
    .unwrap();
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
    writeln!(f, "cipher 0").unwrap();
    for (k, vs) in &m.0 {
        let vs: Vec<String> = vs.iter().map(|v| hex(v)).collect();
        writeln!(f, "key {} {}", hex(k), vs.join(" ")).unwrap();
    }
    let n = acked.len();
    // A clean store has no batch in flight.
    for b in 0..n + usize::from(!clean) {
        let kvs: Vec<String> = (0..RUN_BATCH)
            .map(|j| format!("{}={}", hex(&run_key(b, j)), hex(&run_val(b, j))))
            .collect();
        let what = if b < n { "acked" } else { "maybe" };
        writeln!(f, "batch {b} {what} {}", kvs.join(" ")).unwrap();
    }
}
