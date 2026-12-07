//! What a second barrier per sync of a run would cost the ordered load
//! under `SyncPolicy::Always`, the price `bench/DESIGN.md` names for the
//! one barrier a sync the engine pays ("Acceptable losses").
//!
//! ```sh
//! cargo run --release --example second_sync -- [BATCHES] [ROUNDS]
//! ```
//!
//! Each round loads `BATCHES` ordered batches of a hundred keys of the
//! suite's shape (sixteen decimal digits a key, a hundred-byte value) into
//! a fresh store under `Always`, every commit a run's commit and its
//! fdatasync, twice: as the engine makes it, and with every fdatasync of a
//! run's file made twice -- what a claim written after the sync returns,
//! and synced, would add. The binary defines `fdatasync`, which the
//! static link binds the engine's calls to; the second arm's makes the
//! system call a second time on a run's file. The two arms alternate,
//! the first arm first in even rounds, and the median of each is printed
//! with the second's over the first's. Linux alone, where the run's file
//! is found by its descriptor's name.

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
use std::os::raw::{c_char, c_int};
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use std::time::Instant;
#[cfg(target_os = "linux")]
use supdb::{Db, Options, SyncPolicy};

#[cfg(target_os = "linux")]
/// Whether the second arm's fdatasync is in force.
static TWICE: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "linux")]
/// The second syncs made, for the line that says the arm fired.
static SECONDS: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "linux")]
/// # Safety
/// libc's `fdatasync`.
#[no_mangle]
pub unsafe extern "C" fn fdatasync(fd: c_int) -> c_int {
    // SAFETY: the system call of the function's own contract.
    let r = unsafe { libc::syscall(libc::SYS_fdatasync, fd) } as c_int;
    if r == 0 && TWICE.load(Ordering::Relaxed) && is_run(fd) {
        SECONDS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: as above.
        return unsafe { libc::syscall(libc::SYS_fdatasync, fd) } as c_int;
    }
    r
}

#[cfg(target_os = "linux")]
/// Whether `fd` is a run's file, by the name it was opened under.
fn is_run(fd: c_int) -> bool {
    let link = format!("/proc/self/fd/{fd}\0");
    let mut buf = [0u8; 512];
    // SAFETY: a NUL-terminated path and a buffer of its stated length.
    let n = unsafe {
        libc::readlink(
            link.as_ptr() as *const c_char,
            buf.as_mut_ptr() as *mut c_char,
            buf.len(),
        )
    };
    n > 0 && buf[..n as usize].windows(8).any(|w| w == b"/direct-")
}

#[cfg(target_os = "linux")]
fn load(dir: &std::path::Path, batches: u64) -> f64 {
    let _ = std::fs::remove_dir_all(dir);
    let mut db = Db::create(
        dir,
        Options {
            sync: SyncPolicy::Always,
            ..Options::default()
        },
    )
    .unwrap();
    let value = [0x5au8; 100];
    let t = Instant::now();
    for b in 0..batches {
        for j in 0..100u64 {
            db.append(format!("{:016}", b * 100 + j).as_bytes(), &value);
        }
        db.commit().unwrap();
    }
    let secs = t.elapsed().as_secs_f64();
    db.close().unwrap();
    secs
}

#[cfg(target_os = "linux")]
fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

#[cfg(target_os = "linux")]
fn main() {
    let mut args = std::env::args().skip(1);
    let batches: u64 = args.next().map_or(2000, |a| a.parse().expect("BATCHES"));
    let rounds: usize = args.next().map_or(9, |a| a.parse().expect("ROUNDS"));
    let dir = std::env::temp_dir().join(format!("supdb-second-sync-{}", std::process::id()));
    let (mut one, mut two) = (Vec::new(), Vec::new());
    for r in 0..rounds {
        for twice in if r % 2 == 0 {
            [false, true]
        } else {
            [true, false]
        } {
            TWICE.store(twice, Ordering::Relaxed);
            let s = load(&dir, batches);
            if twice {
                two.push(s);
            } else {
                one.push(s);
            }
        }
    }
    TWICE.store(false, Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(&dir);
    let (a, b) = (median(one), median(two));
    println!(
        "{batches} ordered commits of 100 keys under Always: one barrier {:.0} commits/s, two {:.0} commits/s, {:.2}x the time; second syncs made {}",
        batches as f64 / a,
        batches as f64 / b,
        b / a,
        SECONDS.load(Ordering::Relaxed)
    );
}
