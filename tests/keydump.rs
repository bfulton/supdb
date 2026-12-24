//! What a core file and swap can take of a store under a cipher: no key.
//!
//! A store under a cipher holds keys in memory -- the caller's cipher, the
//! store's own key, a key a file -- and the ciphers made of them, whose key
//! schedules hold each key whole. It keeps them in memory of its own
//! (`pager::secret`), left out of a core file and locked out of swap. This
//! looks: a child process runs a store, records a fingerprint of every key
//! the store hands its cipher's constructor, and waits; the parent reads
//! the child's memory as the kernel's core dump would, mapping by mapping,
//! and finds each key whole only where the mapping is left out of a dump
//! (`dd`) and locked (`lo`). Then the child aborts, and where the kernel
//! writes core files to a file, the core it wrote is read for every key
//! and holds none.
//!
//! A binary of its own: it reads the whole of a process. Linux only, as the
//! store under a cipher is, and not under qemu-user, which takes the
//! advice and the lock as no-ops (`supdb_emulated`).

#![cfg(feature = "cipher")]
#![cfg(all(target_os = "linux", not(supdb_emulated)))]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use supdb::{Db, Encryption, Options, StoreCipher};

mod common;
use common::{vf, Gcm};

/// The environment variable that makes the test binary the child, naming
/// the directory it works in.
const CHILD: &str = "SUPDB_KEYDUMP_CHILD";

/// Bytes the child holds on its heap, in memory a core file takes: what
/// the core is held to holding, so that a core with no key in it is a core
/// that was read.
const SENTINEL: [u8; 32] = *b"supdb keydump sentinel, in heap.";

/// What is kept of a key: its first eight bytes, which a scan looks for at
/// every offset, and a digest of the whole, which says a match is the key.
/// Never the key.
type Print = (u64, [u8; 32]);

fn digest(b: &[u8]) -> [u8; 32] {
    ring::digest::digest(&ring::digest::SHA256, b)
        .as_ref()
        .try_into()
        .unwrap()
}

fn print(key: &[u8; 32]) -> Print {
    (
        u64::from_le_bytes(key[..8].try_into().unwrap()),
        digest(key),
    )
}

/// The keys the store handed its cipher's constructor, as prints.
static PRINTS: Mutex<Vec<Print>> = Mutex::new(Vec::new());

/// The caller's key: made from a seed where it is used, and wiped after.
/// The seed is opaque to the compiler, which would otherwise fold the key
/// into a constant of the binary's (aarch64 lays it in the text segment's
/// literals), where the scan finds the test's own key and not the store's.
fn caller_key(seed: u8) -> [u8; 32] {
    let seed = std::hint::black_box(seed);
    let mut k = [0u8; 32];
    for (i, b) in k.iter_mut().enumerate() {
        *b = seed ^ (i as u8).wrapping_mul(151).wrapping_add(7);
    }
    k
}

#[inline(never)]
fn caller_cipher(seed: u8) -> StoreCipher {
    let mut k = caller_key(seed);
    PRINTS.lock().unwrap().push(print(&k));
    let c = StoreCipher::new(Gcm::new(&k), |k: &[u8; 32]| {
        PRINTS.lock().unwrap().push(print(k));
        Gcm::new(k)
    });
    for b in k.iter_mut() {
        // SAFETY: a write to a local.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    c
}

/// The stack below this frame zeroed: what the child's own frames left of
/// the caller's key is the caller's, and not what is looked for.
#[inline(never)]
fn scrub() {
    let mut below = [0x5au8; 64 << 10];
    // SAFETY: a write to a local.
    unsafe { std::ptr::write_bytes(below.as_mut_ptr(), 0, below.len()) };
    std::hint::black_box(&mut below);
}

fn options() -> Options {
    Options {
        seal_bytes: 256 << 10,
        partition_bytes: Some(256 << 10),
        l0_trigger: 2,
        one_file: common::one_file_switch(),
        ..Options::default()
    }
}

/// The child: a store made, written past several seals and merges, closed,
/// opened again and read, and held open; the prints written; then a wait
/// for the parent's word, and an abort with a core file asked for.
#[test]
#[ignore = "the child of a_core_file_and_swap_hold_no_key"]
fn keydump_child() {
    let Some(dir) = std::env::var_os(CHILD).map(PathBuf::from) else {
        return;
    };
    let store = dir.join("store");
    let sentinel = Box::new(SENTINEL);
    {
        let mut db = Db::create(
            &store,
            Options {
                encryption: Encryption::Cipher(caller_cipher(3)),
                ..options()
            },
        )
        .unwrap();
        for i in 0..40_000u32 {
            db.put(format!("key{i:08}").as_bytes(), &[i as u8; 64]);
            if i % 5000 == 4999 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.close().unwrap();
    }
    let mut db = Db::open(
        &store,
        Options {
            encryption: Encryption::Cipher(caller_cipher(3)),
            ..options()
        },
    )
    .unwrap();
    // Drained, so that what comes next is an ordered run: keys above the
    // store's greatest into an empty table, streamed to a file the writer
    // maps (`Options::direct_ingest`), open at the dump.
    db.flush().unwrap();
    for i in 40_000..41_000u32 {
        db.append(format!("key{i:08}").as_bytes(), &[i as u8; 64]);
    }
    db.commit().unwrap();
    assert!(db.direct_runs().0 > 0, "no ordered run is open at the dump");
    let mut n = 0;
    for i in (0..41_000u32).step_by(97) {
        db.read_all(format!("key{i:08}").as_bytes(), vf(&mut |_| n += 1))
            .unwrap();
    }
    assert!(n > 0);
    let counts = db.cipher_counts().unwrap();
    scrub();
    {
        let prints = PRINTS.lock().unwrap();
        let mut f = std::fs::File::create(dir.join("prints")).unwrap();
        for (head, d) in prints.iter() {
            writeln!(f, "{head:016x} {}", hex(d)).unwrap();
        }
        f.sync_all().unwrap();
    }
    println!(
        "ready {:x} {} {}",
        &*sentinel as *const _ as usize, counts.secret_maps, counts.secret_unlocked
    );
    std::io::stdout().flush().unwrap();
    let mut word = String::new();
    std::io::stdin().read_line(&mut word).unwrap();
    std::hint::black_box(&db);
    std::hint::black_box(&sentinel);
    // A core file of everything a core file takes, wherever the kernel's
    // pattern names a file, in the child's directory.
    let all = libc::rlimit {
        rlim_cur: libc::RLIM_INFINITY,
        rlim_max: libc::RLIM_INFINITY,
    };
    // SAFETY: plain system calls on this process.
    unsafe {
        libc::setrlimit(libc::RLIMIT_CORE, &all);
    }
    std::fs::write("/proc/self/coredump_filter", "0x33").ok();
    std::env::set_current_dir(&dir).unwrap();
    std::process::abort();
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// Where each key whose print is in `prints` lies whole in `bytes`, as
/// offsets and which key.
fn find(bytes: &[u8], prints: &HashMap<u64, Vec<[u8; 32]>>) -> Vec<(usize, [u8; 32])> {
    let mut out = Vec::new();
    if bytes.len() < 32 {
        return out;
    }
    for at in 0..=bytes.len() - 32 {
        let head = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        if let Some(ds) = prints.get(&head) {
            let d = digest(&bytes[at..at + 32]);
            if ds.contains(&d) {
                out.push((at, d));
            }
        }
    }
    out
}

/// A mapping of the child's, as `smaps` says it.
struct Region {
    start: u64,
    end: u64,
    readable: bool,
    flags: Vec<String>,
    name: String,
}

fn regions(pid: u32) -> Vec<Region> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/smaps")).unwrap();
    let mut out: Vec<Region> = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmFlags:") {
            out.last_mut().unwrap().flags = rest.split_whitespace().map(String::from).collect();
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(range) = parts.next() else { continue };
        let Some((a, b)) = range.split_once('-') else {
            continue;
        };
        let (Ok(start), Ok(end)) = (u64::from_str_radix(a, 16), u64::from_str_radix(b, 16)) else {
            continue;
        };
        let perms = parts.next().unwrap_or("");
        let name = parts.nth(3).unwrap_or("").to_string();
        out.push(Region {
            start,
            end,
            readable: perms.starts_with('r'),
            flags: Vec::new(),
            name,
        });
    }
    out
}

/// A store under a cipher that ran holds each of its keys only where a
/// core file does not take it and swap cannot: in the child's memory, read
/// as a dump reads it, and in the core file the child's abort writes.
#[test]
fn a_core_file_and_swap_hold_no_key() {
    let dir = common::scratch("keydump");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "keydump_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let (sentinel_at, maps, unlocked) = loop {
        let mut line = String::new();
        assert!(
            out.read_line(&mut line).unwrap() > 0,
            "the child ended before it was ready"
        );
        // Behind whatever the harness wrote on the line before it ("test
        // keydump_child ... ", with no line's end until the test's).
        if let Some((_, rest)) = line.trim().split_once("ready ") {
            let v: Vec<&str> = rest.split(' ').collect();
            break (
                u64::from_str_radix(v[0], 16).unwrap(),
                v[1].parse::<u64>().unwrap(),
                v[2].parse::<u64>().unwrap(),
            );
        }
    };
    assert!(maps > 0, "the store made no secret mapping");
    assert_eq!(
        unlocked, 0,
        "a secret mapping's lock against swap was refused"
    );

    let mut prints: HashMap<u64, Vec<[u8; 32]>> = HashMap::new();
    let mut keys = 0;
    for line in std::fs::read_to_string(dir.join("prints")).unwrap().lines() {
        let (head, d) = line.split_once(' ').unwrap();
        let d: [u8; 32] = unhex(d).try_into().unwrap();
        prints
            .entry(u64::from_str_radix(head, 16).unwrap())
            .or_default()
            .push(d);
        keys += 1;
    }
    // The caller's key, the store's, and a key for each of several files.
    assert!(keys >= 4, "only {keys} keys were made");

    // The child's memory, mapping by mapping, as a dump walks it.
    let mem = std::fs::File::open(format!("/proc/{pid}/mem")).unwrap();
    let (mut seen, mut sentinel_seen) = (Vec::new(), false);
    let mut exposed = Vec::new();
    // The store's memory files mapped: the cache's views, and a writer's
    // view of a run it is writing. Each reads plaintext.
    let (mut memfds, mut memfds_out) = (0, Vec::new());
    for r in regions(pid) {
        if r.name.starts_with("/memfd:") {
            memfds += 1;
            if !r.flags.iter().any(|f| f == "dd") {
                memfds_out.push(format!(
                    "{:x}-{:x} {} {:?}",
                    r.start, r.end, r.name, r.flags
                ));
            }
        }
        if !r.readable || r.name == "[vvar]" || r.name == "[vsyscall]" {
            continue;
        }
        let mut bytes = vec![0u8; (r.end - r.start) as usize];
        use std::os::unix::fs::FileExt;
        if mem.read_exact_at(&mut bytes, r.start).is_err() {
            continue;
        }
        if (r.start..r.end).contains(&sentinel_at) {
            let at = (sentinel_at - r.start) as usize;
            sentinel_seen = bytes[at..at + 32] == SENTINEL;
        }
        let dd = r.flags.iter().any(|f| f == "dd");
        let lo = r.flags.iter().any(|f| f == "lo");
        for (at, d) in find(&bytes, &prints) {
            seen.push(d);
            if !(dd && lo) {
                exposed.push(format!(
                    "{:x} in {:x}-{:x} {} flags {:?}",
                    r.start + at as u64,
                    r.start,
                    r.end,
                    r.name,
                    r.flags
                ));
            }
        }
    }
    assert!(sentinel_seen, "the scan did not read the child's heap");
    eprintln!("memory files mapped: {memfds}");
    assert!(
        memfds > 0,
        "the child maps no memory file: nothing of its plaintext was looked at"
    );
    assert!(
        memfds_out.is_empty(),
        "plaintext mapped where a core file takes it:\n{}",
        memfds_out.join("\n")
    );
    assert!(
        exposed.is_empty(),
        "keys where a core file or swap takes them:\n{}",
        exposed.join("\n")
    );
    // The scan sees keys: the store holds its own key's cipher, and the
    // files' it reads, whole in its memory.
    seen.sort();
    seen.dedup();
    assert!(
        seen.len() >= 2,
        "the scan found {} keys: it does not see keys",
        seen.len()
    );

    // The core the kernel writes, where its pattern is a file name.
    let pattern = std::fs::read_to_string("/proc/sys/kernel/core_pattern").unwrap_or_default();
    child.stdin.take().unwrap().write_all(b"dump\n").unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success(), "the child was to abort");
    let pattern = pattern.trim();
    if pattern.starts_with('|') || pattern.contains('/') || pattern.contains('%') {
        eprintln!("the kernel writes core files through {pattern:?}: the core itself is not read");
    } else {
        let core = dir.join(pattern);
        let mut bytes = Vec::new();
        std::fs::File::open(&core)
            .unwrap_or_else(|e| panic!("no core file at {}: {e}", core.display()))
            .read_to_end(&mut bytes)
            .unwrap();
        assert!(
            bytes.windows(32).any(|w| w == SENTINEL),
            "the core file does not hold the child's heap"
        );
        let found = find(&bytes, &prints);
        assert!(found.is_empty(), "the core file holds {} keys", found.len());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Sixteen bytes of a key, as they are looked for: never as they are.
type Window = (u64, u64);

/// `b`'s first sixteen bytes, masked before they are kept anywhere.
#[inline(never)]
fn window(b: &[u8]) -> Window {
    let (x, y) = b[..16].split_at(8);
    (
        u64::from_le_bytes(x.try_into().unwrap()) ^ 0x9e37_79b9_7f4a_7c15,
        u64::from_le_bytes(y.try_into().unwrap()) ^ 0xc2b2_ae3d_27d4_eb4f,
    )
}

/// How far into a key its window is taken: past what the allocator writes
/// at the head of a block that is freed.
const INTO: usize = 8;

/// A cipher that panics at the encryption its count comes to, of a key,
/// with the key left in the buffer as it was given, and keeps the window
/// of that key.
struct Leaves {
    inner: Gcm,
    left: std::sync::Arc<std::sync::atomic::AtomicI64>,
    kept: std::sync::Arc<Mutex<Option<Window>>>,
}

impl supdb::crypt::Aead for Leaves {
    fn encrypt(&self, nonce: &[u8; 12], aad: &[u8], buf: &mut [u8]) -> [u8; 16] {
        use std::sync::atomic::Ordering;
        if buf.len() == 32 && self.left.fetch_sub(1, Ordering::SeqCst) == 1 {
            *self.kept.lock().unwrap() = Some(window(&buf[INTO..]));
            panic!("a test's panic of a cipher with a key in its hands");
        }
        self.inner.encrypt(nonce, aad, buf)
    }
    fn decrypt(&self, nonce: &[u8; 12], aad: &[u8], buf: &mut [u8], tag: &[u8; 16]) -> bool {
        self.inner.decrypt(nonce, aad, buf, tag)
    }
}

/// Where `looked` lies in this process's memory that a core file takes, but
/// for the bytes the scan reads into.
fn windows_held(looked: &[Window]) -> Vec<(u64, Window)> {
    use std::os::unix::fs::FileExt;
    let mem = std::fs::File::open("/proc/self/mem").unwrap();
    let mut bytes = vec![0u8; 1 << 20];
    let own = bytes.as_ptr() as u64..bytes.as_ptr() as u64 + bytes.len() as u64;
    let mut out = Vec::new();
    for r in regions(std::process::id()) {
        if !r.readable || r.name.starts_with("[v") || r.flags.iter().any(|f| f == "dd") {
            continue;
        }
        let mut at = r.start;
        while at < r.end {
            let n = ((r.end - at) as usize).min(bytes.len());
            if mem.read_exact_at(&mut bytes[..n], at).is_ok() {
                for i in 0..n.saturating_sub(15) {
                    let w = window(&bytes[i..]);
                    if looked.contains(&w) && !own.contains(&(at + i as u64)) {
                        out.push((at + i as u64, w));
                    }
                }
            }
            // The pieces overlap by what a window reaches.
            at += if n == bytes.len() {
                n as u64 - 15
            } else {
                n as u64
            };
        }
    }
    out
}

/// A cipher that panics as it wraps a key, and leaves the key in the buffer
/// it was given, leaves it nowhere: the store's own key under the caller's
/// cipher, and a file's under the store's. The call that made the key
/// answers the panic or raises it, and the buffer goes back to the
/// allocator zeroed.
#[test]
fn a_cipher_that_panics_as_it_wraps_a_key_leaves_it_nowhere() {
    use std::sync::atomic::{AtomicI64, Ordering};
    for (what, outer, inner) in [("the store's key", 1, 0), ("a file's key", 0, 1)] {
        let dir = common::scratch("keydump-wrap");
        let kept = std::sync::Arc::new(Mutex::new(None));
        let cipher = |key: &[u8; 32], nth: i64| Leaves {
            inner: Gcm::new(key),
            left: std::sync::Arc::new(AtomicI64::new(nth)),
            kept: kept.clone(),
        };
        let left = std::sync::Arc::new(AtomicI64::new(inner));
        let c = {
            let (left, kept) = (left.clone(), kept.clone());
            StoreCipher::new(cipher(&[17; 32], outer), move |key: &[u8; 32]| Leaves {
                inner: Gcm::new(key),
                left: left.clone(),
                kept: kept.clone(),
            })
        };
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Db::create(
                &dir.join("store"),
                Options {
                    encryption: Encryption::Cipher(c),
                    ..options()
                },
            )
            .map(drop)
        }));
        assert!(
            !matches!(made, Ok(Ok(()))),
            "{what}: a store made under a key no wrap of which was made"
        );
        assert!(left.load(Ordering::SeqCst) <= 0);
        let key = kept.lock().unwrap().take();
        let key = key.unwrap_or_else(|| panic!("{what}: the premise: a wrap that panicked"));
        // What the scan is held to finding.
        let sentinel = Box::new(*b"a window in heap");
        let held = windows_held(&[key, window(&*sentinel)]);
        assert!(
            held.contains(&(&*sentinel as *const _ as u64, window(&*sentinel))),
            "{what}: the scan did not read the heap"
        );
        let whole: Vec<_> = held.iter().filter(|(_, w)| *w == key).collect();
        assert!(whole.is_empty(), "{what}: left in memory at {whole:x?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
