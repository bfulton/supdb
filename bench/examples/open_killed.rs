//! One open of a store whose writer was killed with nothing sealed or
//! flushed since, timed, with the megabytes the device gave for it: what an
//! open reads again from the device, since a sync may have failed over it
//! before the kill, by the policy and the order the store was written under.
//!
//!   open_killed make DIR KEYS ordered|shuffled always|buffered
//!   open_killed open DIR always|buffered
//!
//! Under `always` every commit of a thousand keys is synced; under
//! `buffered` none is, and the open finds the pages dirty, as a kill leaves
//! them. A store is made for each open: an open recovers it, and a copy's
//! files are in the page cache in larger pieces than a writer leaves, which
//! the kernel gives back whole. Two builds are compared with their opens
//! alternated. The line is the open's wall in milliseconds and the megabytes
//! read.
use std::path::Path;
use std::time::Instant;
use supdb::{Db, Options, SyncPolicy};

/// The process ended as a kill ends it: nothing of the store closed.
fn killed() -> ! {
    // SAFETY: a signal to this process, which nothing outlives.
    unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
    unreachable!("killed")
}

/// The bytes the device has given this process.
fn read_bytes() -> u64 {
    let io = std::fs::read_to_string("/proc/self/io").expect("the process's own counts");
    io.lines()
        .find_map(|l| l.strip_prefix("read_bytes: "))
        .and_then(|v| v.parse().ok())
        .expect("a count of bytes read")
}

fn make(dir: &Path, keys: u64, shuffled: bool, opts: Options) {
    let mut db = Db::create(dir, opts).expect("create");
    let mut x = 1u64;
    for i in 0..keys {
        // A step prime to any count of keys that is not its multiple.
        let k = if shuffled {
            i.wrapping_mul(7_368_787) % keys
        } else {
            i
        };
        let mut value = [0u8; 100];
        for c in value.chunks_mut(8) {
            x = x
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            c.copy_from_slice(&x.to_le_bytes()[..c.len()]);
        }
        db.put(format!("{k:016}").as_bytes(), &value);
        if i % 1000 == 999 {
            db.commit().expect("commit");
        }
    }
    db.commit().expect("commit");
    killed()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let opts = |policy: &str| Options {
        sync: match policy {
            "always" => SyncPolicy::Always,
            _ => SyncPolicy::EveryN(1 << 30),
        },
        ..Options::default()
    };
    match args[..] {
        ["make", dir, keys, order @ ("ordered" | "shuffled"), policy @ ("always" | "buffered")] => {
            let keys = keys.parse().expect("a count of keys");
            make(Path::new(dir), keys, order == "shuffled", opts(policy));
        }
        ["open", dir, policy @ ("always" | "buffered")] => {
            let before = read_bytes();
            let t = Instant::now();
            let db = Db::open(Path::new(dir), opts(policy)).expect("open");
            let ms = t.elapsed().as_secs_f64() * 1e3;
            let read = (read_bytes() - before) as f64 / 1e6;
            println!("open_ms {ms:.1} read_mb {read:.1}");
            std::mem::forget(db);
            killed()
        }
        _ => {
            eprintln!("open_killed make DIR KEYS ordered|shuffled always|buffered");
            eprintln!("open_killed open DIR always|buffered");
            std::process::exit(2);
        }
    }
}
