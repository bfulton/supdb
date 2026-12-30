//! The first engine that reads back what it wrote: the engine at the commit
//! `vendor/v0/PIN` names (`19131fa`, 2026-08-22), the commit that fixed the
//! one before it, which handed one slot to three blocks under updates. Its
//! arms are in no roster: they are what today's engine is read against
//! (`bench cells`, the first version's counts).
//!
//! It is built as it was, its own sources and release profile under the
//! compiler its directory names, by `scripts/v0.sh`, into a library with a
//! C interface (`vendor/v0/src/lib.rs`), since a Rust interface does not
//! cross from one compiler to another. The arms open that library where the
//! script leaves it (`library`) and refuse to run without it.
//!
//! What it promises, by arm. Its `Store` has no read: a read goes through a
//! `Reader` of the last checkpoint, so every read after a write takes a
//! checkpoint of the whole key set and a reader of it, which is how it
//! reads its own writes, and a checkpoint is its one way to put anything on
//! the device: its commit is in the process's memory until one. `supdb-v0`
//! takes a checkpoint at every batch, which is the durable group's promise.
//! `supdb-v0held` takes one at `sync` and wherever a read asks for one, which
//! is the promise of the group FASTER is in. It has no arm in the buffered
//! group: a batch it has handed the kernel is unreachable without the index
//! a checkpoint writes, so a killed process loses every commit since the
//! last checkpoint, which is less than that group promises and no setting
//! of the engine's gives more short of a checkpoint. It cannot reopen a
//! store for writing (`Store::create` truncates, and there is no open), so
//! it runs no recovery workload (`engines::ALLOWED_GAPS`). Its block
//! checksums are off, as every arm's that can leave them off is.

use crate::engines::{
    dir_size, Engine, Features, ReaderOpener, Res, SnapshotHold, ThreadReader, ThreadWriter,
    WriterOpener,
};
use std::ffi::{c_char, c_void, CStr};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[repr(C)]
struct Item {
    k: *const u8,
    klen: usize,
    v: *const u8,
    vlen: usize,
}

type Handle = *mut c_void;

/// The library's functions, as `vendor/v0/src/lib.rs` declares them.
struct Lib {
    stamp: unsafe extern "C" fn() -> *const c_char,
    create: unsafe extern "C" fn(*const u8, usize, i32) -> Handle,
    handle: unsafe extern "C" fn(Handle) -> Handle,
    write: unsafe extern "C" fn(Handle, *const Item, usize, i32) -> i32,
    get: unsafe extern "C" fn(Handle, *const u8, usize) -> i64,
    range: unsafe extern "C" fn(Handle, *const u8, usize, usize) -> i64,
    fresh: unsafe extern "C" fn(Handle) -> i32,
    sync: unsafe extern "C" fn(Handle) -> i32,
    counts: unsafe extern "C" fn(Handle, *mut u64),
    close: unsafe extern "C" fn(Handle),
    sink_holds: unsafe extern "C" fn(*const u8, usize) -> i32,
    sink_start: unsafe extern "C" fn(usize),
    #[cfg(test)]
    sink_at: unsafe extern "C" fn() -> usize,
}

/// Where `scripts/v0.sh` leaves the library: its own target directory
/// under this crate's.
pub fn library() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "vendor/v0/target/release/{}supdb_v0{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ))
}

fn lib() -> Res<&'static Lib> {
    static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(|| {
        let path = library();
        let c = std::ffi::CString::new(path.to_string_lossy().into_owned())
            .map_err(|e| e.to_string())?;
        // SAFETY: a library whose functions are declared above as it
        // declares them, opened once for the process and never closed.
        unsafe {
            let h = libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if h.is_null() {
                let why = libc::dlerror();
                let why = if why.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(why).to_string_lossy().into_owned()
                };
                return Err(format!(
                    "the first engine's library is not at {} ({why}): sh scripts/v0.sh builds it",
                    path.display()
                ));
            }
            let sym = |name: &str| -> Result<*mut c_void, String> {
                let n = std::ffi::CString::new(name).map_err(|e| e.to_string())?;
                let p = libc::dlsym(h, n.as_ptr());
                if p.is_null() {
                    Err(format!("{} has no {name}", path.display()))
                } else {
                    Ok(p)
                }
            };
            Ok(Lib {
                stamp: std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> *const c_char>(
                    sym("v0_stamp")?,
                ),
                create: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*const u8, usize, i32) -> Handle,
                >(sym("v0_create")?),
                handle: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> Handle>(
                    sym("v0_handle")?,
                ),
                write: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Handle, *const Item, usize, i32) -> i32,
                >(sym("v0_write")?),
                get: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Handle, *const u8, usize) -> i64,
                >(sym("v0_get")?),
                range: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(Handle, *const u8, usize, usize) -> i64,
                >(sym("v0_range")?),
                fresh: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> i32>(
                    sym("v0_fresh")?,
                ),
                sync: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle) -> i32>(sym(
                    "v0_sync",
                )?),
                counts: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle, *mut u64)>(
                    sym("v0_counts")?,
                ),
                close: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Handle)>(sym(
                    "v0_close",
                )?),
                sink_holds: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*const u8, usize) -> i32,
                >(sym("v0_sink_holds")?),
                sink_start: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(usize)>(sym(
                    "v0_sink_start",
                )?),
                #[cfg(test)]
                sink_at: std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> usize>(sym(
                    "v0_sink_at",
                )?),
            })
        }
    })
    .as_ref()
    .map_err(|e| e.clone())
}

/// The library's stamp: the engine's commit, its compiler and the flags it
/// was built with. What a row of the arms records beside its own build.
pub fn stamp() -> Res<String> {
    let lib = lib()?;
    // SAFETY: a static NUL-terminated string the library holds.
    Ok(unsafe { CStr::from_ptr((lib.stamp)()) }
        .to_string_lossy()
        .into_owned())
}

/// Whether this thread's copy of the last value the library read holds
/// `v`, as `engines::sink_holds` says of the suite's own copy.
pub fn sink_holds(v: &[u8]) -> Res<bool> {
    let lib = lib()?;
    // SAFETY: the bytes lent for the call.
    Ok(unsafe { (lib.sink_holds)(v.as_ptr(), v.len()) } != 0)
}

/// Has the library copy long values to the place in a page the suite's own
/// buffer has (`sink::start`).
pub(crate) fn place_sink() -> Res<()> {
    let lib = lib()?;
    // SAFETY: a number, handed over.
    unsafe { (lib.sink_start)(crate::sink::start()) };
    Ok(())
}

/// Where the last long value the library read on this thread was copied to.
#[cfg(test)]
pub(crate) fn sink_at() -> Res<usize> {
    let lib = lib()?;
    // SAFETY: an address answered, and not read through.
    Ok(unsafe { (lib.sink_at)() })
}

/// A handle the library made, given up once.
struct Owned {
    lib: &'static Lib,
    h: Handle,
}

// SAFETY: a handle is the library's `Handle`, an `Arc` of the engine's store
// (locks and a file) and a reader, with no tie to the thread that made it;
// each is used by one thread at a time, its owner's.
unsafe impl Send for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle the library made, closed once.
        unsafe { (self.lib.close)(self.h) }
    }
}

impl Owned {
    fn write(&self, items: &[(&[u8], &[u8])], buf: &mut Vec<Item>, replace: bool) -> Res<()> {
        buf.clear();
        buf.extend(items.iter().map(|(k, v)| Item {
            k: k.as_ptr(),
            klen: k.len(),
            v: v.as_ptr(),
            vlen: v.len(),
        }));
        // SAFETY: the records point into `items`, lent for the call.
        let r = unsafe { (self.lib.write)(self.h, buf.as_ptr(), buf.len(), i32::from(replace)) };
        if r != 0 {
            return Err("the first engine's write failed".to_string());
        }
        Ok(())
    }
    fn get(&self, key: &[u8]) -> Res<usize> {
        // SAFETY: the key's bytes, lent for the call.
        bytes_of(
            unsafe { (self.lib.get)(self.h, key.as_ptr(), key.len()) },
            "get",
        )
    }
    fn range(&self, from: &[u8], n: usize) -> Res<usize> {
        // SAFETY: as `get`.
        bytes_of(
            unsafe { (self.lib.range)(self.h, from.as_ptr(), from.len(), n) },
            "scan",
        )
    }
    fn fresh(&self) -> Res<()> {
        // SAFETY: the open handle.
        if unsafe { (self.lib.fresh)(self.h) } != 0 {
            return Err("the first engine's reader did not open".to_string());
        }
        Ok(())
    }
    /// Another handle on the same store, for a thread of its own.
    fn another(&self) -> Owned {
        Owned {
            lib: self.lib,
            // SAFETY: the open handle.
            h: unsafe { (self.lib.handle)(self.h) },
        }
    }
}

fn bytes_of(n: i64, what: &str) -> Res<usize> {
    usize::try_from(n).map_err(|_| format!("the first engine's {what} failed"))
}

pub struct V0 {
    h: Owned,
    dir: PathBuf,
    name: &'static str,
    durable: bool,
    items: Vec<Item>,
}

// SAFETY: `items` holds pointers only within a call of `write`, which
// fills and empties its meaning there.
unsafe impl Send for V0 {}

impl V0 {
    /// A store at `dir`, checkpointed at every batch where `durable`.
    pub fn create(dir: &Path, name: &'static str, durable: bool) -> Res<V0> {
        let lib = lib()?;
        place_sink()?;
        let d = dir.to_str().ok_or("a store path that is not UTF-8")?;
        // SAFETY: the path's bytes, lent for the call.
        let h = unsafe { (lib.create)(d.as_ptr(), d.len(), i32::from(durable)) };
        if h.is_null() {
            return Err("the first engine made no store".to_string());
        }
        Ok(V0 {
            h: Owned { lib, h },
            dir: dir.to_path_buf(),
            name,
            durable,
            items: Vec::new(),
        })
    }
}

impl Engine for V0 {
    /// By the library's own buffer, which its reads copy into.
    fn holds(&mut self, key: &[u8], value: &[u8]) -> Res<bool> {
        Ok(self.h.get(key)? == value.len() && sink_holds(value)?)
    }
    fn name(&self) -> &'static str {
        self.name
    }
    fn features(&self) -> Features {
        Features {
            durable_commit: self.durable,
            // Whole where each batch ends in a checkpoint. Without, a reader
            // on another thread may take one while the writer is in a batch.
            transactions: self.durable,
            checksums: false,
            reopen_for_write: false,
            // By a checkpoint and a reader of it, which every read after a
            // write takes.
            read_your_writes: true,
            ordered_scan: true,
            write_calls: true,
        }
    }
    /// Appends, the engine's load verb, as today's supdb arms' is.
    fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        self.h.write(items, &mut self.items, false)
    }
    /// Puts, which replace what the key holds.
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        self.h.write(items, &mut self.items, true)
    }
    fn appends(&self) -> bool {
        true
    }
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        self.h.get(key)
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        self.h.range(from, n)
    }
    /// A checkpoint, unless one covers every write: the engine's way to
    /// make the store durable and readable.
    fn sync(&mut self) -> Res<()> {
        // SAFETY: the open handle.
        if unsafe { (self.h.lib.sync)(self.h.h) } != 0 {
            return Err("the first engine's checkpoint failed".to_string());
        }
        Ok(())
    }
    fn size_bytes(&self) -> u64 {
        dir_size(&self.dir)
    }
    /// A reader of the newest checkpoint held on a thread of its own: the
    /// engine's snapshot. The engine counts a reader abandoned once it has
    /// held its slot thirty seconds (`readers::STALE_MILLIS` there) and
    /// reuses what it pinned, which a hold that long reads as kept nothing.
    fn hold_snapshot(&mut self) -> Res<Option<SnapshotHold>> {
        let h = self.h.another();
        SnapshotHold::on_thread(move |holding| {
            h.fresh()?;
            holding.until_dropped();
            drop(h);
            Ok(())
        })
        .map(Some)
    }
    fn thread_reader(&self) -> Res<ReaderOpener> {
        let h = self.h.another();
        Ok(Box::new(move || {
            Ok(Box::new(V0Thread {
                h,
                items: Vec::new(),
            }) as Box<dyn ThreadReader>)
        }))
    }
    /// A handle a thread: the engine's store takes writes from several
    /// threads at once, each under its shard's lock, and each handle reads
    /// through a reader of its own, after a checkpoint where any thread's
    /// writes stand past the last.
    fn thread_writers(&mut self, n: usize) -> Res<Vec<WriterOpener<'_>>> {
        Ok((0..n)
            .map(|_| {
                let h = self.h.another();
                Box::new(move || {
                    Ok(Box::new(V0Thread {
                        h,
                        items: Vec::new(),
                    }) as Box<dyn ThreadWriter>)
                }) as WriterOpener<'_>
            })
            .collect())
    }
    fn counters(&self) -> Vec<(&'static str, f64)> {
        let mut c = [0u64; 2];
        // SAFETY: the open handle and two words to fill.
        unsafe { (self.h.lib.counts)(self.h.h, c.as_mut_ptr()) };
        vec![("v0_checkpoints", c[0] as f64), ("v0_readers", c[1] as f64)]
    }
}

/// A thread's handle: a reader of its own, and the store's writes.
struct V0Thread {
    h: Owned,
    items: Vec<Item>,
}

// SAFETY: as `V0`'s.
unsafe impl Send for V0Thread {}

impl ThreadReader for V0Thread {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        self.h.get(key)
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        self.h.range(from, n)
    }
    /// A reader of the newest checkpoint, after a checkpoint where writes
    /// stand past it, as the writer's own read would take.
    fn fresh(&mut self) -> Res<()> {
        self.h.fresh()
    }
}

impl ThreadWriter for V0Thread {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        self.h.get(key)
    }
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        self.h.write(items, &mut self.items, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(k: u64, round: u64) -> Vec<u8> {
        (0..crate::run::VALUE_SIZE as u64)
            .map(|i| (k * 31 + round * 7 + i) as u8)
            .collect()
    }

    fn key(k: u64) -> Vec<u8> {
        format!("{k:016}").into_bytes()
    }

    /// The library is the one the pin names, built by the compiler its
    /// directory names, and says so.
    #[test]
    fn the_library_names_its_commit_and_its_compiler() {
        let pin =
            std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/v0/PIN"))
                .unwrap();
        let toolchain = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/v0/rust-toolchain.toml"),
        )
        .unwrap();
        let channel = toolchain
            .lines()
            .find_map(|l| l.strip_prefix("channel = \""))
            .and_then(|l| l.strip_suffix('"'))
            .unwrap();
        let s = stamp().unwrap();
        assert!(s.starts_with(&pin.trim()[..7]), "{s}");
        assert!(s.contains(&format!("rustc {channel} ")), "{s}");
    }

    /// Each arm reads back every value it wrote: on its own handle after
    /// each batch, through readers on threads of their own, and through
    /// writers on threads of their own, each reading its own updates and
    /// every other thread's once a checkpoint has taken them. Every value
    /// read is held to the copy the library made of it, so a read that
    /// answered the right length from the wrong value fails here.
    #[test]
    fn each_arm_reads_back_every_value_it_wrote_under_threads() {
        for (arm, durable) in [("supdb-v0", true), ("supdb-v0held", false)] {
            let root =
                std::env::temp_dir().join(format!("supdb-bench-v0-{arm}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let mut e = V0::create(&root, arm, durable).unwrap();
            assert_eq!(e.features().durable_commit, durable);
            let n = 3_000u64;
            for b in 0..n / 1_000 {
                let ks: Vec<Vec<u8>> = (b * 1_000..(b + 1) * 1_000).map(key).collect();
                let vs: Vec<Vec<u8>> = (b * 1_000..(b + 1) * 1_000).map(|k| value(k, 0)).collect();
                let items: Vec<(&[u8], &[u8])> = ks
                    .iter()
                    .zip(&vs)
                    .map(|(k, v)| (k.as_slice(), v.as_slice()))
                    .collect();
                e.write_batch(&items).unwrap();
                // Its own writes, before any sync.
                let last = (b + 1) * 1_000 - 1;
                assert_eq!(e.get(&key(last)).unwrap(), crate::run::VALUE_SIZE);
                assert!(sink_holds(&value(last, 0)).unwrap(), "{arm} {last}");
            }
            e.sync().unwrap();
            for k in 0..n {
                assert_eq!(e.get(&key(k)).unwrap(), crate::run::VALUE_SIZE, "{arm} {k}");
                assert!(sink_holds(&value(k, 0)).unwrap(), "{arm} {k}");
            }
            assert_eq!(e.get(b"absent").unwrap(), 0);
            assert_eq!(
                e.range(&key(10), 50).unwrap(),
                50 * crate::run::VALUE_SIZE,
                "{arm}"
            );
            // An update replaces what the key holds, read back at once.
            let (k5, v5) = (key(5), value(5, 1));
            e.update_batch(&[(k5.as_slice(), v5.as_slice())]).unwrap();
            assert_eq!(e.get(&k5).unwrap(), crate::run::VALUE_SIZE);
            assert!(sink_holds(&v5).unwrap(), "{arm}: the update read back");
            assert!(e.holds(&k5, &v5).unwrap(), "{arm}");
            assert!(!e.holds(&k5, &value(5, 0)).unwrap(), "{arm}: the old value");
            assert!(!e.holds(b"absent", &v5).unwrap(), "{arm}");
            // Readers on threads of their own.
            let openers: Vec<ReaderOpener> = (0..3).map(|_| e.thread_reader().unwrap()).collect();
            std::thread::scope(|s| {
                for (t, open) in openers.into_iter().enumerate() {
                    s.spawn(move || {
                        let mut r = open().unwrap();
                        for k in (t as u64..n).step_by(3) {
                            let round = u64::from(k == 5);
                            assert_eq!(r.get(&key(k)).unwrap(), crate::run::VALUE_SIZE);
                            assert!(sink_holds(&value(k, round)).unwrap(), "{arm} {k}");
                        }
                    });
                }
            });
            // Writers on threads of their own, each its own third of the
            // keys, read back by the writer and then by every thread.
            let writers = e.thread_writers(3).unwrap();
            std::thread::scope(|s| {
                for (t, open) in writers.into_iter().enumerate() {
                    s.spawn(move || {
                        let mut w = open().unwrap();
                        for k in (t as u64..n).step_by(3).take(200) {
                            let (kb, vb) = (key(k), value(k, 2));
                            w.update_batch(&[(kb.as_slice(), vb.as_slice())]).unwrap();
                            assert_eq!(w.get(&kb).unwrap(), crate::run::VALUE_SIZE);
                            assert!(sink_holds(&vb).unwrap(), "{arm} {k}: its own update");
                        }
                    });
                }
            });
            for t in 0..3u64 {
                for k in (t..n).step_by(3).take(200) {
                    assert_eq!(e.get(&key(k)).unwrap(), crate::run::VALUE_SIZE);
                    assert!(
                        sink_holds(&value(k, 2)).unwrap(),
                        "{arm} {k}: a thread's update"
                    );
                }
            }
            let c = e.counters();
            assert!(
                c.iter().any(|(n, v)| *n == "v0_checkpoints" && *v > 0.0),
                "{c:?}"
            );
            drop(e);
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// A reader held on a thread of its own keeps the store it opened on:
    /// the engine's snapshot, which the snapshot cell holds across a
    /// rewrite.
    #[test]
    fn a_held_snapshot_is_the_engines_reader() {
        let root = std::env::temp_dir().join(format!("supdb-bench-v0-hold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut e = V0::create(&root, "supdb-v0", true).unwrap();
        let (k, v) = (key(1), value(1, 0));
        e.write_batch(&[(k.as_slice(), v.as_slice())]).unwrap();
        let hold = e.hold_snapshot().unwrap();
        assert!(hold.is_some());
        let (k2, v2) = (key(2), value(2, 0));
        e.write_batch(&[(k2.as_slice(), v2.as_slice())]).unwrap();
        assert_eq!(e.get(&k2).unwrap(), crate::run::VALUE_SIZE);
        drop(hold);
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }
}
