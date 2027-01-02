//! A store in a child its process forked.
//!
//! The child has a copy of everything the store holds in memory and shares
//! the open files under it, and none of the store's threads. What it wrote
//! would land over its parent's bytes, in the same log at the same place,
//! and take commits its parent was told were durable; and a close would
//! wait for threads the child does not have. So a `fork` leaves the store
//! in the child as one that keeps a failure (`Shared::wedge`): every call
//! that promises anything answers it, by the tests those calls make already
//! and at no cost to any of them, and nothing of the store reaches its files
//! from there. A write that would end an ordered run is refused as well, since
//! it closes the run's file, and puts on it first what of its commits waits in
//! memory (`Db::leave_direct`, `Db::close_cut_run`, `Db::run_tail_out`); and the
//! step a closed run owes the log is its parent's (`Db::say_loose_run`).
//!
//! A child the C library makes runs the handlers here (`pthread_atfork`:
//! `fork`, the Python `multiprocessing` default). One made by the `clone`
//! system call directly, past the library, does not, and is a copy of the
//! process the process cannot see.

use super::*;
use std::sync::{Mutex, MutexGuard};

/// How many times a process of this line has been the child of a `fork`.
static FORKS: AtomicU64 = AtomicU64::new(0);

/// The stores open in this process.
static OPEN: Mutex<Vec<Opened>> = Mutex::new(Vec::new());

/// A store in `OPEN`: there from its open until its `Shared` drops, which
/// takes it out first (`Shared::unlist`).
struct Opened(*const Shared);

// SAFETY: followed only under `OPEN`'s lock, where the pointee is alive
// (above) and shared as `Shared` is.
unsafe impl Send for Opened {}

/// `OPEN`'s guard across a `fork`, the door's lists of the stores it finds
/// files for, and the lists of the mapped blocks (`blocks::hold_live`): taken
/// before it and let go after it on both sides, so the child's copy of each
/// list is a whole one, and none is held there by a thread it does not have.
struct Across(std::cell::UnsafeCell<Option<Lists>>);

type Lists = (
    MutexGuard<'static, Vec<Opened>>,
    vault::Registered,
    blocks::Live,
);

// SAFETY: written and read only by the thread that holds `OPEN`, which the
// guard in it is the holding of.
unsafe impl Sync for Across {}

static ACROSS: Across = Across(std::cell::UnsafeCell::new(None));

extern "C" fn before() {
    let open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    let held = (open, vault::hold_registered(), blocks::hold_live());
    // SAFETY: this thread holds the lock.
    unsafe { *ACROSS.0.get() = Some(held) };
}

extern "C" fn in_parent() {
    // SAFETY: the thread that forked, which `before` left holding the lock.
    drop(unsafe { (*ACROSS.0.get()).take() });
}

extern "C" fn in_child() {
    FORKS.fetch_add(1, AtomicOrdering::Relaxed);
    // SAFETY: as `in_parent`, in the copy of that thread the child is.
    let Some((open, registered, _live)) = (unsafe { (*ACROSS.0.get()).take() }) else {
        return;
    };
    registered.left_to_parent();
    for o in open.iter() {
        // SAFETY: `Opened`. Atomics alone are written: another thread of the
        // parent's may have held any lock of the store's at the fork.
        unsafe { (*o.0).left_to_parent() };
    }
}

/// `FORKS`, the handlers asked for from now on; an error where the platform
/// would not register them.
pub(super) fn forks() -> Result<u64> {
    static ASKED: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    // SAFETY: the parent's handlers take and give up a lock no thread holds
    // across a fork of its own; the child's stores to atomics of its own
    // memory and gives up its copy of that lock.
    let asked = *ASKED.get_or_init(|| unsafe {
        libc::pthread_atfork(Some(before), Some(in_parent), Some(in_child))
    });
    if asked != 0 {
        return Err(std::io::Error::other(format!(
            "a store could not watch for a fork (pthread_atfork: {asked})"
        )));
    }
    Ok(forks_now())
}

/// `FORKS`, for one that took it by `forks` to compare.
#[inline(always)]
pub(super) fn forks_now() -> u64 {
    FORKS.load(AtomicOrdering::Relaxed)
}

/// What a store in a forked child answers.
pub(super) fn refusal() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "refused: this store was opened by the process this one was forked from, which has it \
         open: a child that is to open a store is forked once its parent has closed every one",
    )
}

/// `Shared`'s part in a `fork`.
pub(super) struct Forked {
    /// Whether this process is a child forked from the one that opened the
    /// store.
    here: std::sync::atomic::AtomicBool,
    /// The refusal the child's writer finds waiting, made ahead: a child may
    /// not allocate as it is forked.
    waiting: AtomicPtr<std::io::Error>,
}

impl Forked {
    pub(super) fn new() -> Forked {
        Forked {
            here: std::sync::atomic::AtomicBool::new(false),
            waiting: AtomicPtr::new(Box::into_raw(Box::new(refusal()))),
        }
    }

    pub(super) fn here(&self) -> bool {
        self.here.load(AtomicOrdering::Relaxed)
    }
}

impl Drop for Forked {
    fn drop(&mut self) {
        let p = *self.waiting.get_mut();
        if !p.is_null() {
            // SAFETY: made by `new`, and taken by nobody (`left_to_parent`).
            drop(unsafe { Box::from_raw(p) });
        }
    }
}

impl Shared {
    /// The store in `OPEN` from here on.
    pub(super) fn list(self: &std::sync::Arc<Shared>) -> Result<()> {
        forks()?;
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        open.push(Opened(std::sync::Arc::as_ptr(self)));
        Ok(())
    }

    /// The store out of `OPEN`, before anything of it is freed.
    pub(super) fn unlist(&self) {
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|o| !std::ptr::eq(o.0, self));
    }

    /// The store refused to the process this is, a child just forked: the
    /// seal queue stopped, and the refusal where the writer's next commit
    /// looks, as `wedge` leaves them. What was waiting there is leaked.
    fn left_to_parent(&self) {
        self.forked.here.store(true, AtomicOrdering::Relaxed);
        self.seal_wedged.store(true, AtomicOrdering::Release);
        let p = self
            .forked
            .waiting
            .swap(std::ptr::null_mut(), AtomicOrdering::Relaxed);
        if !p.is_null() {
            self.maint_err.store(p, AtomicOrdering::Release);
        }
        // What waits for the parent's readers is the parent's to free: a
        // sweep in the child would give its memory back through those locks.
        self.retired.leave();
        self.retired_forms.leave();
        self.retired_snaps.leave();
        self.retired_z.leave();
        self.retired_heads.leave();
        self.readers.freer.leave();
    }
}

impl Db {
    /// The drop of a store in a forked child: its files are its parent's and
    /// its threads are not here, so nothing is written, removed or waited
    /// for. What would do any of it as it drops is leaked: the log, whose
    /// drop writes what it holds, says so by `stray`; the vault stops its
    /// cache's thread; a run's writer and the segment work join theirs,
    /// which a C library answers in a child as it likes; and their memory
    /// goes back through locks another thread may have held at the fork, as
    /// the shared state's would, which the segment work holds a share of, the
    /// writer's forms' and snapshot's, a handed table's, whose last holder
    /// this may be, and that of the word a closed run's helper left, which
    /// holds the pool of blocks (`LooseRun::helper`). A mapped block of a size
    /// no pool keeps, as the writer's
    /// memo of decoded groups may have, goes back as in the parent: the list
    /// it is on is held across the fork.
    /// The trim of a store that closes, whose look takes one of those locks,
    /// finds nothing counted for it here (`TrimAtClose::own`).
    #[cold]
    #[inline(never)]
    pub(super) fn drop_in_child(&mut self) {
        self.wal.stray = true;
        std::mem::forget(self.direct.take());
        std::mem::forget(std::mem::take(&mut self.loose_runs));
        #[cfg(feature = "cipher")]
        std::mem::forget(self.vault.take());
        let gone = MaintHome::Away(MaintAway {
            tx: None,
            thread: None,
            handle: None,
        });
        std::mem::forget(std::mem::replace(&mut self.maint, gone));
        std::mem::forget(self.r.fs.0.get_mut().take());
        std::mem::forget(self.mem_handed.take());
    }
}
