//! A panic on a thread the store made fails the run that saw it.
//!
//! Such a panic ends that thread and no other. The store answers it as a
//! failure where something waits on the thread, and nothing at all where
//! nothing does, so the test beside it passes. Here it is kept as it is
//! raised, and the process that saw one ends with 101 whatever its tests
//! answered, after a line that names the thread.
//!
//! Every thread the store makes is named `supdb-` and what it does, which
//! `tests/source.rs` holds, and a scope's threads hand their panic to the
//! thread that made them. A panic a test asked for says so in its first
//! words (`ASKED`), or, where the words are the library's, is on a thread
//! named for it (`ASKING`).
//!
//! Each test binary has this through `tests/common`, and the library's own
//! tests through `src/db.rs`. It is set before `main`, so that no test has
//! to ask for it.

use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};

/// How the store's threads' names begin.
pub const STORES: &str = "supdb-";
/// How a panic begins that a test asked a thread of the store for.
pub const ASKED: &str = "a test's panic of ";
/// A thread of a test's own that stands for one of the store's and panics
/// in the library's words. No store makes one of this name.
pub const ASKING: &str = "supdb-x";

static SEEN: AtomicUsize = AtomicUsize::new(0);

/// The panics on the store's threads this process has seen that no test
/// asked for.
#[allow(dead_code)]
pub fn seen() -> usize {
    SEEN.load(Ordering::SeqCst)
}

/// Whether a panic on the thread `name`, in these words, fails the run.
pub fn fails(name: Option<&str>, words: &str) -> bool {
    name.is_some_and(|n| n.starts_with(STORES) && n != ASKING) && !words.starts_with(ASKED)
}

extern "C" fn watch() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        before(info);
        let p = info.payload();
        let words = p
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| p.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("");
        let thread = std::thread::current();
        if fails(thread.name(), words) {
            SEEN.fetch_add(1, Ordering::SeqCst);
            // Past the test harness, which keeps what `eprintln` says under a
            // test and drops it where the test passes.
            let _ = writeln!(
                std::io::stderr(),
                "\nPANIC on the store's thread {} at {}: {words}\n\
                 No test asked for it: this process will end with 101.",
                thread.name().unwrap_or(""),
                info.location().map_or(String::new(), |l| l.to_string()),
            );
        }
    }));
    // Miri runs no `atexit`, and no test of a store under it.
    if !cfg!(miri) {
        // SAFETY: registers a function that lives as long as the process.
        let rc = unsafe { libc::atexit(end) };
        assert_eq!(rc, 0, "the process's end is watched");
    }
}

extern "C" fn end() {
    let n = seen();
    if n > 0 {
        eprintln!("{n} panics on the store's threads that no test asked for: the run fails");
        // SAFETY: ends the process where it was ending, by another answer.
        unsafe { libc::_exit(101) }
    }
}

// The loader calls this before `main`.
#[used]
#[cfg_attr(target_os = "macos", link_section = "__DATA,__mod_init_func")]
#[cfg_attr(not(target_os = "macos"), link_section = ".init_array")]
static WATCH: extern "C" fn() = watch;
