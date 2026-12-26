use super::*;
use std::time::Duration;

/// Longer than any test runs: a wait that ends by its bound ends no test.
const LONG: Duration = Duration::from_secs(3600);

/// `f`'s answer, or this process's end where it takes a minute.
fn ends<T>(what: &'static str, f: impl FnOnce() -> T) -> T {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let dog = std::thread::spawn(move || {
        if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
            rx.recv_timeout(Duration::from_secs(60))
        {
            eprintln!("watchdog: {what} did not end");
            std::process::exit(101);
        }
    });
    let out = f();
    drop(tx);
    dog.join().unwrap();
    out
}

fn store(name: &str) -> (std::path::PathBuf, Db) {
    let d = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let opts = Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        ..Options::default()
    };
    let mut db = Db::create(&d, opts).unwrap();
    for i in 0..5_000u32 {
        db.put(format!("k{i:06}").as_bytes(), &[7; 100]);
        if i % 1_000 == 999 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    assert!(db.direct.is_some(), "premise: a run of ordered ingest");
    (d, db)
}

fn run_len(d: &std::path::Path) -> Option<u64> {
    std::fs::read_dir(d).unwrap().find_map(|e| {
        let e = e.unwrap();
        let name = e.file_name().into_string().unwrap();
        (name.starts_with("direct-")).then(|| e.metadata().unwrap().len())
    })
}

/// A closing run's trailer is not written while the writer's sync of the
/// run's file is under way, and is once that has returned.
#[test]
fn a_trailer_waits_for_the_writers_sync_of_its_file() {
    let (d, mut db) = store("trailer-waits");
    db.trailer_waits = LONG;
    let h = db.reader().unwrap();
    let before = run_len(&d).expect("the run's file");
    h.hold_presync(true);
    ends("a flush whose trailer waits", || {
        std::thread::scope(|s| {
            let flush = s.spawn(|| db.flush());
            let waited = || {
                h.shared
                    .seal_counts
                    .trailers_waited
                    .load(AtomicOrdering::Acquire)
            };
            while waited() == 0 || !h.presync_hold_state().1 {
                assert!(!flush.is_finished(), "the flush ended with its sync held");
                std::thread::yield_now();
            }
            assert_eq!(run_len(&d), Some(before), "the trailer waits");
            h.hold_presync(false);
            flush.join().unwrap().unwrap();
        });
    });
    drop(h);
    assert_eq!(db.count(b"k004999").unwrap(), 1);
    drop(db);
    let db = Db::open(&d, Options::default()).unwrap();
    assert_eq!(db.count(b"k000000").unwrap(), 1);
    drop(db);
    std::fs::remove_dir_all(&d).unwrap();
}

/// The writer's sync that failed is over too, one never made because the
/// system refused the seal its thread leaves nobody waiting, and a store
/// crashed or dropped after either ends.
#[test]
fn a_trailer_does_not_wait_past_a_sync_that_failed_or_was_not_made() {
    for (refused, crash) in [(false, false), (false, true), (true, false), (true, true)] {
        let (d, mut db) = store("trailer-failed");
        db.trailer_waits = LONG;
        match refused {
            true => {
                let bits = &db.shared.refuse_threads;
                bits.fetch_or(REFUSE_SEAL, AtomicOrdering::AcqRel);
            }
            false => db.fail_next_presync(),
        }
        ends("a flush whose sync failed or was not made", || {
            db.flush().expect_err("the failure is the answer");
            match crash {
                true => db.crash(),
                false => drop(db),
            }
        });
        std::fs::remove_dir_all(&d).unwrap();
    }
}

/// A writer that panics at its sync says it over by unwinding.
#[test]
fn a_trailer_does_not_wait_past_a_writer_that_panicked() {
    let (d, mut db) = store("trailer-panic");
    db.trailer_waits = LONG;
    let seam = &db.shared.presync_seam;
    seam.fetch_or(PRESYNC_PANIC, AtomicOrdering::AcqRel);
    ends("a flush whose writer panicked", || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.flush()));
        assert!(r.is_err(), "premise: the writer panicked");
        drop(db);
    });
    std::fs::remove_dir_all(&d).unwrap();
}

/// A sync that takes longer than the bound is not waited out: the segment is
/// in place with the writer still held at its sync.
#[test]
fn a_trailer_waits_no_longer_than_its_bound() {
    let (d, mut db) = store("trailer-bound");
    db.trailer_waits = Duration::from_millis(1);
    let h = db.reader().unwrap();
    let before = run_len(&d).expect("the run's file");
    h.hold_presync(true);
    ends("a trailer past its bound", || {
        std::thread::scope(|s| {
            let flush = s.spawn(|| db.flush());
            while run_len(&d) == Some(before) || !h.presync_hold_state().1 {
                assert!(!flush.is_finished(), "the flush ended with its sync held");
                std::thread::yield_now();
            }
            h.hold_presync(false);
            flush.join().unwrap().unwrap();
        });
    });
    drop((h, db));
    std::fs::remove_dir_all(&d).unwrap();
}
