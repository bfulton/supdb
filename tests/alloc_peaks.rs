//! What a store's background jobs hold in the allocator while they run: the
//! peak of the live bytes by phase of a store's life and by thread, and the
//! large allocations of the flush after scattered updates with where each
//! was made. That one is a measurement and no check, so it is ignored:
//!
//! ```text
//! RUST_BACKTRACE=1 cargo test --profile checked --test alloc_peaks -- --ignored --nocapture
//! ```
//!
//! Its own test binary, as `tests/leak.rs` is, because it counts every
//! allocation the process makes. The memtables' blocks are mapped by the
//! engine and are not in the count; what is in it
//! is every `Vec` a seal, a merge, a run's close or a form file's build
//! holds, which is what the allocator keeps in the arena of a thread that
//! has ended (`docs/measurements.md`, the engine's blocks and jobs'
//! arrays mapped from the kernel).
//! `PROBE_N` is the store's key count, six hundred thousand unless set;
//! `PROBE_BIG` the size an allocation is printed from, two megabytes unless
//! set; and `PROBE_MEMO_SLAB=1` runs the store under
//! `Options::zpages_memo_slab`. The jobs' large arrays and the memos'
//! slabs are mappings the allocator never sees: the bytes mapped at each phase's
//! end are printed beside its line.
#![cfg(target_os = "linux")]

mod common;
#[path = "common/counting.rs"]
mod counting;
use counting::{threads, BIG, BIG_FROM, LIVE, PEAK, TRACE};
use std::sync::atomic::Ordering;
use supdb::{Db, Options, ZPages, ZStride};

fn phase<T>(what: &str, n: usize, f: impl FnOnce() -> T) -> T {
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    BIG.store(0, Ordering::Relaxed);
    let t = f();
    let (peak, live, big) = (
        PEAK.load(Ordering::Relaxed),
        LIVE.load(Ordering::Relaxed),
        BIG.load(Ordering::Relaxed),
    );
    eprintln!(
        "probe {what:28} peak +{:7.2} MB ({:5.1} B/key)  kept +{:6.2} MB  largest alloc {:6.2} MB  mapped {:6.2} MB",
        (peak - base) as f64 / 1e6,
        (peak - base) as f64 / n as f64,
        (live - base) as f64 / 1e6,
        big as f64 / 1e6,
        Db::mapped_bytes() as f64 / 1e6
    );
    threads(what.trim());
    t
}

/// A value read: nothing kept of it.
fn got_len(v: &[u8]) {
    std::hint::black_box(v.len());
}

fn key(i: usize) -> Vec<u8> {
    format!("{i:016}").into_bytes()
}

/// An open reads its log where it is mapped: no allocation of it, on any
/// thread, comes near the log's length, over a log a kill left with every
/// commit in it, whether the records are laid into the live table or read
/// where they lie (`Options::found_log_bytes`).
#[test]
fn an_open_takes_no_buffer_of_its_logs_length() {
    let dir = common::scratch_name("open-log-heap");
    let opts = || Options {
        direct_ingest: false,
        ..common::files(common::options())
    };
    let mut db = Db::create(&dir, opts()).unwrap();
    for i in 0..256 {
        db.append(&key(i), &[0x5a; 64 << 10]);
        db.commit().unwrap();
    }
    let (_, _, log) = db.wal_durable();
    assert!(log > 16 << 20, "premise: every commit in one file: {log}");
    db.crash();
    for (how, o) in [("laid", common::laid(opts())), ("served", opts())] {
        BIG.store(0, Ordering::Relaxed);
        let db = Db::open(&dir, o).unwrap();
        let big = BIG.load(Ordering::Relaxed);
        assert!(big > 0, "premise: the open's allocations are counted");
        assert!(
            big < 4 << 20,
            "{how}: one allocation of {big} over a log of {log}"
        );
        assert_eq!(
            db.seal_waits().found_logs,
            u64::from(how == "served"),
            "premise: {how}"
        );
        assert_eq!(db.count(&key(255)).unwrap(), 1);
        db.crash();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "a measurement: run it by name with --ignored --nocapture"]
fn the_peaks_by_phase_and_thread() {
    let n: usize = std::env::var("PROBE_N")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600_000);
    let dir = common::scratch_name("alloc-peaks");
    let val = vec![0x5au8; 100];
    // `PROBE_MEMO_SLAB=1`: the handles' memos in slabs of their own
    // (`Options::zpages_memo_slab`), mappings too.
    let memo_slab = std::env::var("PROBE_MEMO_SLAB").is_ok_and(|v| v == "1");
    // `PROBE_BIG`: the size from which an allocation of the traced flush
    // is printed with where it was made, two megabytes unless set.
    if let Some(b) = std::env::var("PROBE_BIG").ok().and_then(|s| s.parse().ok()) {
        BIG_FROM.store(b, Ordering::Relaxed);
    }
    let off = || Options {
        zpages: ZPages::Off,
        ..Options::default()
    };
    let mut db = Db::create(&dir, off()).unwrap();
    phase("ordered load, commits", n, || {
        for chunk in (0..n).collect::<Vec<_>>().chunks(1000) {
            for &i in chunk {
                db.append(&key(i), &val);
            }
            db.commit().unwrap();
        }
    });
    phase("  its flush and settle", n, || {
        db.flush().unwrap();
        db.settle().unwrap();
    });
    // A hash table's seal: every key updated once, scattered.
    let m = n / 2;
    phase("updates, commits", m, || {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut i = 0;
        while i < m {
            for _ in 0..1000 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let k = (x % n as u64) as usize;
                db.delete(&key(k));
                db.append(&key(k), &val);
                i += 1;
            }
            db.commit().unwrap();
        }
    });
    TRACE.store(true, Ordering::Relaxed);
    phase("  their flush and settle", m, || {
        db.flush().unwrap();
        db.settle().unwrap();
    });
    TRACE.store(false, Ordering::Relaxed);
    db.close().unwrap();
    for (what, stride) in [
        ("block builds", ZStride::Off),
        ("stride builds", ZStride::Forced),
    ] {
        let o = Options {
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            zpages_stride: stride,
            zpages_stride_room: false,
            zpages_memo_slab: memo_slab,
            ..Options::default()
        };
        // The form files of the run before, gone: each run builds its own.
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.file_name().unwrap().to_string_lossy().starts_with("zpg-") {
                std::fs::remove_file(p).unwrap();
            }
        }
        let mut db = phase(&format!("open for {what}"), n, || {
            Db::open(&dir, o).unwrap()
        });
        phase(what, n, || db.zpages_settle().unwrap());
        let c = db.zpage_counts();
        eprintln!(
            "probe   {} form files, {} stride, {} partitions",
            c.form_files, c.stride_files, c.partitions
        );
        // What a reader handle's thread holds: three threads, a handle
        // each, reading uniformly through the form, and then scanning from
        // uniform starts over a store with a few thousand keys unsealed.
        // Each thread drops its handle as it ends, and what it peaked at is
        // what its arena keeps.
        let readers = |db: &Db, what: &str, f: &(dyn Fn(&supdb::db::Reader, u64) + Sync)| {
            phase(what, n, || {
                std::thread::scope(|s| {
                    for t in 0..3u64 {
                        let r = db.reader().unwrap();
                        std::thread::Builder::new()
                            .name("probe-reader".into())
                            .spawn_scoped(s, move || f(&r, t))
                            .unwrap();
                    }
                });
            });
        };
        let next = |x: &mut u64| {
            *x ^= *x << 13;
            *x ^= *x >> 7;
            *x ^= *x << 17;
            *x
        };
        readers(&db, &format!("  point reads, {what}"), &|r, t| {
            let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ (t + 1);
            let mut got = 0u64;
            for _ in 0..200_000 {
                let k = (next(&mut x) % n as u64) as usize;
                got += r.read_all(&key(k), &mut |v: &[u8]| got_len(v)).unwrap();
            }
            assert_eq!(got, 200_000);
        });
        let mut x = 0xD1B5_4A32_D192_ED03u64;
        for _ in 0..5 {
            for _ in 0..1000 {
                let k = (next(&mut x) % n as u64) as usize;
                db.delete(&key(k));
                db.append(&key(k), &val);
            }
            db.commit().unwrap();
        }
        readers(&db, &format!("  scans, {what}"), &|r, t| {
            let mut x = 0x2545_F491_4F6C_DD1Du64 ^ (t + 1);
            let mut got = 0u64;
            for _ in 0..20_000 {
                let k = (next(&mut x) % n as u64) as usize;
                r.scan(&key(k), 100, &mut |_: &[u8], v: &[u8]| {
                    got += v.len() as u64;
                })
                .unwrap();
            }
            assert!(got > 0);
        });
        db.close().unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}
