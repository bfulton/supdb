//! The first engine that reads back what it wrote, behind a C interface:
//! the suite's adapter (`bench/src/v0.rs`) opens this library and calls
//! these functions, since the two are built by different compilers and a
//! Rust interface does not cross that line.
//!
//! The engine's read model is its own adapter's at the pinned commit
//! (`bench/external/src/engines.rs` there): `Store` has no read method,
//! and a read goes through a `Reader` opened on the last checkpoint, so a
//! read after a write takes a checkpoint and a fresh reader, both of the
//! whole key set. A checkpoint already taken is not taken again, and a
//! reader of the newest checkpoint is kept. The store is the engine's to
//! share between threads (`Store` is locks and a file), so every thread's
//! handle writes and checkpoints through it at once; the adapter only
//! takes its checkpoints one at a time, which the engine does not promise
//! to make safe beside each other.
//!
//! Every value read is copied into the reading thread's own buffer, as the
//! suite's harness copies every arm's (`consume`, in its `engines.rs`).

use std::ffi::c_char;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use supdb::{Options, Reader, Reclaim, Store};

/// One record of a batch, lent for the call.
#[repr(C)]
pub struct Item {
    k: *const u8,
    klen: usize,
    v: *const u8,
    vlen: usize,
}

/// The buffer the first suite gave the engine (`build(&root, which, 256)`
/// in its `bench/external/src/main.rs`).
const BUFFER_MB: usize = 256;

/// What every handle shares: the store and the adapter's account of its
/// checkpoints.
struct Shared {
    store: Store,
    file: PathBuf,
    /// Held across a checkpoint and the test that asks for one, so that a
    /// handle that waited on it finds its writes covered.
    ckpt: Mutex<()>,
    /// The batches written, counted as each returns.
    writes: AtomicU64,
    /// The batches the last checkpoint covers: `writes` as it read before
    /// the checkpoint began, stored once it has returned.
    covered: AtomicU64,
    /// The generation of the last checkpoint taken, zero before the first,
    /// stored before `covered`.
    latest: AtomicU64,
    checkpoints: AtomicU64,
    reopens: AtomicU64,
}

impl Shared {
    /// A checkpoint where writes stand past the last one, or where none
    /// has been taken, which a reader needs to open on.
    fn settle(&self) -> std::io::Result<()> {
        let _g = self.ckpt.lock().unwrap_or_else(|e| e.into_inner());
        let w = self.writes.load(Ordering::Acquire);
        if w != self.covered.load(Ordering::Acquire) || self.latest.load(Ordering::Acquire) == 0 {
            let gen = self.store.checkpoint()?;
            self.latest.store(gen, Ordering::Release);
            self.covered.store(w, Ordering::Release);
            self.checkpoints.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    /// `reader` made one of the newest checkpoint, after a checkpoint of
    /// what stands past it. A read with nothing written since its reader's
    /// checkpoint takes no lock and writes nothing shared: two loads.
    fn refresh(&self, reader: &mut Option<Reader>) -> std::io::Result<()> {
        if let Some(r) = reader.as_ref() {
            if self.writes.load(Ordering::Acquire) == self.covered.load(Ordering::Acquire)
                && r.version().0 >= self.latest.load(Ordering::Acquire)
            {
                return Ok(());
            }
        }
        self.settle()?;
        let latest = self.latest.load(Ordering::Acquire);
        if reader.as_ref().is_none_or(|r| r.version().0 < latest) {
            // The old reader's slot is given up before the new one is taken.
            *reader = None;
            *reader = Some(Reader::open(&self.file)?);
            self.reopens.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    fn write(&self, items: &[Item], replace: bool, durable: bool) -> std::io::Result<()> {
        for it in items {
            // SAFETY: the caller lends each record's bytes for the call.
            let (k, v) = unsafe { (bytes(it.k, it.klen), bytes(it.v, it.vlen)) };
            if replace {
                self.store.put(k, v)?;
            } else {
                self.store.append(k, v)?;
            }
        }
        self.writes.fetch_add(1, Ordering::AcqRel);
        if durable {
            self.settle()?;
        }
        Ok(())
    }
}

/// A thread's handle on the store: the writer's, or one a thread of the
/// suite's reads or writes through.
pub struct Handle {
    shared: Arc<Shared>,
    reader: Option<Reader>,
    /// A checkpoint at every batch, the engine's one way to put a batch on
    /// the device.
    durable: bool,
}

/// The suite's own, one definition of where a long value goes.
#[path = "../../../src/sink.rs"]
mod sink;

const VALUE_SIZE: usize = 100;
const SINK_FIXED: usize = 256;

thread_local! {
    static SINK_BUF: std::cell::UnsafeCell<[u8; SINK_FIXED]> =
        const { std::cell::UnsafeCell::new([0u8; SINK_FIXED]) };
    static SINK: std::cell::RefCell<sink::Sink> = const { std::cell::RefCell::new(sink::Sink::new()) };
}

/// The suite's `consume`, line for line: a value of the suite's size copied
/// at a constant length into the thread's fixed buffer, any other at its
/// own length there or into the thread's `Sink` past it.
#[inline]
fn consume(v: &[u8]) -> usize {
    if v.len() == VALUE_SIZE {
        SINK_BUF.with(|s| {
            let p = s.get().cast::<u8>();
            // SAFETY: this thread's buffer, VALUE_SIZE bytes of it in bounds.
            unsafe {
                std::ptr::copy_nonoverlapping(v.as_ptr(), p, VALUE_SIZE);
                std::hint::black_box(std::slice::from_raw_parts(p, VALUE_SIZE));
            }
        });
    } else {
        consume_any(v);
    }
    v.len()
}

#[inline(never)]
fn consume_any(v: &[u8]) {
    if v.len() <= SINK_FIXED {
        SINK_BUF.with(|s| {
            let p = s.get().cast::<u8>();
            // SAFETY: as in `consume`, `v.len()` bytes in bounds.
            unsafe {
                std::ptr::copy_nonoverlapping(v.as_ptr(), p, v.len());
                std::hint::black_box(std::slice::from_raw_parts(p, v.len()));
            }
        });
    } else {
        SINK.with(|s| {
            let mut s = s.borrow_mut();
            s.take(v);
            std::hint::black_box(s.holds());
        });
    }
}

/// # Safety
/// `p` points at `n` readable bytes, or `n` is zero.
unsafe fn bytes<'a>(p: *const u8, n: usize) -> &'a [u8] {
    if n == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(p, n)
    }
}

fn say(what: &str, e: std::io::Error) {
    eprintln!("supdb-v0: {what}: {e}");
}

fn get(h: &mut Handle, key: &[u8]) -> i64 {
    if let Err(e) = h.shared.refresh(&mut h.reader) {
        say("refresh", e);
        return -1;
    }
    let Some(r) = h.reader.as_ref() else {
        return -1;
    };
    let mut n = 0usize;
    match r.read_all(key, |v| n += consume(v)) {
        Ok(_) => n as i64,
        Err(e) => {
            say("read_all", e);
            -1
        }
    }
}

fn range(h: &mut Handle, from: &[u8], limit: usize) -> i64 {
    if let Err(e) = h.shared.refresh(&mut h.reader) {
        say("refresh", e);
        return -1;
    }
    let Some(r) = h.reader.as_ref() else {
        return -1;
    };
    let mut n = 0usize;
    match r.scan(Some(from), limit, |_k, v| n += consume(v)) {
        Ok(_) => n as i64,
        Err(e) => {
            say("scan", e);
            -1
        }
    }
}

/// The library's stamp: the engine's commit, the compiler and the flags it
/// was built with, NUL-terminated.
#[no_mangle]
pub extern "C" fn v0_stamp() -> *const c_char {
    concat!(env!("SUPDB_V0_STAMP"), "\0").as_ptr().cast()
}

/// A store made at `dir`, its one file `supdb.dat`, or null.
///
/// # Safety
/// `dir` points at `dirlen` bytes of UTF-8.
#[no_mangle]
pub unsafe extern "C" fn v0_create(dir: *const u8, dirlen: usize, durable: i32) -> *mut Handle {
    let Ok(dir) = std::str::from_utf8(bytes(dir, dirlen)) else {
        return std::ptr::null_mut();
    };
    let dir = Path::new(dir);
    if let Err(e) = std::fs::create_dir_all(dir) {
        say("create_dir_all", e);
        return std::ptr::null_mut();
    }
    let file = dir.join("supdb.dat");
    let store = match Store::create(
        &file,
        Options {
            buffer_bytes: BUFFER_MB << 20,
            reclaim: Reclaim::AfterReads,
            // Off, as the suite's arms are matched: an engine that can leave
            // its block checksums unchecked does.
            checksums: false,
            ..Default::default()
        },
    ) {
        Ok(s) => s,
        Err(e) => {
            say("create", e);
            return std::ptr::null_mut();
        }
    };
    Box::into_raw(Box::new(Handle {
        shared: Arc::new(Shared {
            store,
            file,
            ckpt: Mutex::new(()),
            writes: AtomicU64::new(0),
            covered: AtomicU64::new(0),
            latest: AtomicU64::new(0),
            checkpoints: AtomicU64::new(0),
            reopens: AtomicU64::new(0),
        }),
        reader: None,
        durable: durable != 0,
    }))
}

/// Another handle on the store `h` is a handle on, for a thread of its own.
///
/// # Safety
/// `h` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn v0_handle(h: *const Handle) -> *mut Handle {
    let h = &*h;
    Box::into_raw(Box::new(Handle {
        shared: Arc::clone(&h.shared),
        reader: None,
        durable: h.durable,
    }))
}

/// A batch: `replace` zero appends each value to its key, the engine's
/// load verb, and nonzero puts it in place of what the key holds. Under a
/// durable handle a checkpoint follows. 0, or -1 where the engine failed.
///
/// # Safety
/// `h` is a live handle used on one thread, `items` points at `n` records.
#[no_mangle]
pub unsafe extern "C" fn v0_write(
    h: *mut Handle,
    items: *const Item,
    n: usize,
    replace: i32,
) -> i32 {
    let h = &mut *h;
    let items = if n == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(items, n)
    };
    match h.shared.write(items, replace != 0, h.durable) {
        Ok(()) => 0,
        Err(e) => {
            say("write", e);
            -1
        }
    }
}

/// The bytes of every value of the key, each copied out; -1 on a failure.
///
/// # Safety
/// `h` is a live handle used on one thread, `k` points at `klen` bytes.
#[no_mangle]
pub unsafe extern "C" fn v0_get(h: *mut Handle, k: *const u8, klen: usize) -> i64 {
    get(&mut *h, bytes(k, klen))
}

/// The bytes of the values of `n` keys from `from`, each copied out.
///
/// # Safety
/// As `v0_get`.
#[no_mangle]
pub unsafe extern "C" fn v0_range(h: *mut Handle, from: *const u8, flen: usize, n: usize) -> i64 {
    range(&mut *h, bytes(from, flen), n)
}

/// This handle's reader made one of the newest checkpoint, after a
/// checkpoint of what stands past it. 0, or -1.
///
/// # Safety
/// As `v0_get`.
#[no_mangle]
pub unsafe extern "C" fn v0_fresh(h: *mut Handle) -> i32 {
    let h = &mut *h;
    match h.shared.refresh(&mut h.reader) {
        Ok(()) => 0,
        Err(e) => {
            say("refresh", e);
            -1
        }
    }
}

/// Everything written made durable and readable: a checkpoint, unless one
/// already covers every write. 0, or -1.
///
/// # Safety
/// `h` is a live handle.
#[no_mangle]
pub unsafe extern "C" fn v0_sync(h: *mut Handle) -> i32 {
    match (*h).shared.settle() {
        Ok(()) => 0,
        Err(e) => {
            say("checkpoint", e);
            -1
        }
    }
}

/// The checkpoints taken and the readers opened, into `out[0..2]`.
///
/// # Safety
/// `h` is a live handle, `out` two writable words.
#[no_mangle]
pub unsafe extern "C" fn v0_counts(h: *const Handle, out: *mut u64) {
    let s = &(*h).shared;
    *out = s.checkpoints.load(Ordering::Relaxed);
    *out.add(1) = s.reopens.load(Ordering::Relaxed);
}

/// The handle given up; the store with its last one.
///
/// # Safety
/// `h` is a handle `v0_create` or `v0_handle` made, closed once.
#[no_mangle]
pub unsafe extern "C" fn v0_close(h: *mut Handle) {
    drop(Box::from_raw(h));
}

/// Where in its page a value past the fixed buffer is copied to, from each
/// thread's next one on.
#[no_mangle]
pub extern "C" fn v0_sink_start(place: usize) {
    sink::start_at(place);
}

/// Where this thread's last such value was copied to: a test's.
#[no_mangle]
pub extern "C" fn v0_sink_at() -> usize {
    SINK.with(|s| s.borrow().holds().as_ptr() as usize)
}

/// Whether this thread's buffer holds the `n` bytes at `p`, as `consume`
/// of them leaves it: a test's, to hold the copy to having been made.
///
/// # Safety
/// `p` points at `n` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn v0_sink_holds(p: *const u8, n: usize) -> i32 {
    let v = bytes(p, n);
    let holds = if v.len() <= SINK_FIXED {
        SINK_BUF.with(|s| (&(*s.get()))[..v.len()] == *v)
    } else {
        SINK.with(|s| s.borrow().holds() == v)
    };
    i32::from(holds)
}
