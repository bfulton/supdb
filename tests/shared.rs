//! The live table every handle writes (`Options::shared_writers`).
//!
//! Handles on several threads put, append and delete through one live
//! table at once, beside the writer, with no lock between them. These tests
//! hold the store to every write it took: across the freezes a full table
//! makes, through the seal that reads a frozen table while handles still
//! write, and across a reopen of what the flush made durable.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use supdb::{Atomicity, Db, Options, SyncPolicy, Upkeep};

mod common;
use common::beside::Beside;
use common::{kv, scratch, vf, wait_for, Watchdog};

/// A store whose live table every handle writes, with a table small enough
/// that a test's writes fill it many times over.
fn options(seal_bytes: usize) -> Options {
    Options {
        sync: SyncPolicy::Unlogged,
        scan_block_cache: false,
        upkeep: Upkeep::Inline,
        direct_ingest: false,
        atomicity: Atomicity::Write,
        shared_writers: true,
        seal_bytes,
        seal_max_pct: 0,
        ..common::options()
    }
}

/// Every value of `k`, oldest first, through `db`.
fn values(db: &supdb::Reader, k: &[u8]) -> Vec<Vec<u8>> {
    let mut got = Vec::new();
    db.read_all(k, vf(&mut |v| got.push(v.to_vec())))
        .unwrap_or_else(|e| panic!("read of {:?}: {e}", String::from_utf8_lossy(k)));
    got
}

fn own_key(t: usize, i: usize) -> Vec<u8> {
    format!("own-{t}-{i:06}").into_bytes()
}

fn common_key(i: usize) -> Vec<u8> {
    format!("common-{i:05}").into_bytes()
}

/// A closure run when the guard drops, a panic's unwind included: a
/// thread's release of a hold another thread waits in, so that a failed
/// assertion ends its test as itself, not as the watchdog's minute.
struct OnDrop<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// Every value of `k`, oldest first, through the handle `r`.
/// Until `count` is past nothing, a minute at most: a state a test waits
/// for by the count it leaves.
fn wait_for_count(count: &std::sync::atomic::AtomicU64, what: &str) {
    let t = std::time::Instant::now();
    while count.load(std::sync::atomic::Ordering::Relaxed) == 0 {
        assert!(t.elapsed() < std::time::Duration::from_secs(60), "{what}");
        std::thread::yield_now();
    }
}

fn handle_values(r: &supdb::Reader, k: &[u8]) -> Vec<Vec<u8>> {
    let mut got = Vec::new();
    let n = r
        .read_all(k, vf(&mut |v| got.push(v.to_vec())))
        .unwrap_or_else(|e| panic!("read of {:?}: {e}", String::from_utf8_lossy(k)));
    assert_eq!(n, got.len() as u64, "the count a read answers with");
    got
}

/// What thread `t`'s writes leave on its own key `i`: two puts, an append
/// on every third key, and a delete ending every tenth.
fn own_want(t: usize, i: usize) -> Vec<Vec<u8>> {
    if i.is_multiple_of(10) {
        return Vec::new();
    }
    let mut v = vec![format!("{t}-{i}-second").into_bytes()];
    if i.is_multiple_of(3) {
        v.push(format!("{t}-{i}-appended").into_bytes());
    }
    v
}

/// A handle's write made, the table frozen by the writer's commit and the
/// write made again wherever a full table refused it.
fn write(db: &Mutex<Db>, mut once: impl FnMut() -> supdb::Result<bool>) {
    loop {
        if once().unwrap() {
            return;
        }
        db.lock().unwrap().commit().unwrap();
    }
}

/// Handles on four threads each write keys of their own -- a put, a second
/// put, an append on every third, a delete ending every tenth -- and all of
/// them put one set of keys in common, while a fifth thread reads, under a
/// table small enough to freeze many times over. Each thread reads every
/// write of its own keys back through its handle as soon as it is made,
/// while the others make theirs. Every write lands: each thread's keys read
/// back what its writes leave, each common key one whole value some thread
/// put last, a scan lists every live key once, and all of it reads the
/// same after the flush and after a reopen.
#[test]
fn handles_on_threads_write_one_live_table_and_every_write_lands() {
    const THREADS: usize = 4;
    const OWN: usize = 3000;
    const COMMON: usize = 500;
    // A freeze that waits for a writer out of its table for ever -- a slot
    // given back read as a pin below the epoch -- hangs the writes behind
    // it, so the test says so rather than hangs.
    let _w = Watchdog::arm("the shared writers' test waited a minute: a freeze never let go");
    let d = scratch("threads");
    let db = Db::create(&d, options(256 << 10)).unwrap();
    let handles: Vec<supdb::Reader> = (0..THREADS + 1).map(|_| db.reader().unwrap()).collect();
    let seals0 = db.seal_waits().joins;
    let db = Arc::new(Mutex::new(db));
    let stop = std::sync::atomic::AtomicBool::new(false);
    let beside = Beside::new(1);
    std::thread::scope(|s| {
        let mut handles = handles.into_iter();
        let reader = handles.next().unwrap();
        let watcher = {
            let (stop, beside) = (&stop, &beside);
            s.spawn(move || {
                let _reading = beside.reader(0, stop);
                let mut seen = 0u64;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    for i in 0..COMMON {
                        reader
                            .read_all(
                                &common_key(i),
                                vf(&mut |v| {
                                    let s = std::str::from_utf8(v).expect("a value of one write");
                                    assert!(s.starts_with("common-"), "a value torn: {s:?}");
                                    seen += 1;
                                }),
                            )
                            .unwrap();
                    }
                    beside.read(0, seen);
                }
                seen
            })
        };
        let writers: Vec<_> = handles
            .enumerate()
            .map(|(t, r)| {
                let (db, beside) = (&db, &beside);
                s.spawn(move || {
                    for i in 0..OWN {
                        let k = own_key(t, i);
                        let first = format!("{t}-{i}-first").into_bytes();
                        let second = format!("{t}-{i}-second").into_bytes();
                        write(db, || r.put(&k, &first));
                        assert_eq!(
                            handle_values(&r, &k),
                            vec![first.clone()],
                            "{t}-{i}: its put"
                        );
                        write(db, || r.put(&k, &second));
                        assert_eq!(
                            handle_values(&r, &k),
                            vec![second.clone()],
                            "{t}-{i}: its second put"
                        );
                        if i.is_multiple_of(3) {
                            let app = format!("{t}-{i}-appended").into_bytes();
                            write(db, || r.append(&k, &app));
                            assert_eq!(
                                handle_values(&r, &k),
                                vec![second.clone(), app],
                                "{t}-{i}: its append"
                            );
                        }
                        if i.is_multiple_of(10) {
                            write(db, || r.delete(&k));
                            assert!(handle_values(&r, &k).is_empty(), "{t}-{i}: its delete");
                        }
                        let c = common_key((i * 7 + t) % COMMON);
                        write(db, || r.put(&c, format!("common-{t}-{i}").as_bytes()));
                        if (i + 1).is_multiple_of(OWN / 10) {
                            beside.through();
                        }
                    }
                })
            })
            .collect();
        let done: Vec<_> = writers.into_iter().map(|h| h.join()).collect();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let seen = watcher.join();
        for d in done {
            if let Err(p) = d {
                std::panic::resume_unwind(p);
            }
        }
        match seen {
            Ok(n) => assert!(n > 0, "the reader read nothing"),
            Err(p) => std::panic::resume_unwind(p),
        }
    });
    let mut db = Arc::try_unwrap(db).ok().unwrap().into_inner().unwrap();
    // The seals the freezes made land on the segment work's thread, up to
    // the frozen list's three of them still in flight as the writes end;
    // counted before they had, the freezes read short one run in hundreds.
    db.settle().unwrap();
    assert!(
        db.seal_waits().joins - seals0 >= 4,
        "the writes froze the table {} times, too few to cross a freeze",
        db.seal_waits().joins - seals0
    );
    let hold = |db: &Db, when: &str| {
        for t in 0..THREADS {
            for i in 0..OWN {
                assert_eq!(
                    values(db, &own_key(t, i)),
                    own_want(t, i),
                    "{when}: thread {t} key {i}"
                );
            }
        }
        for i in 0..COMMON {
            let v = values(db, &common_key(i));
            assert_eq!(v.len(), 1, "{when}: common key {i}: {v:?}");
            assert!(v[0].starts_with(b"common-"), "{when}: common key {i}");
        }
        // A scan lists every live key once, each with the values its point
        // read gives: a scan reads the live table by entry number, which a
        // table of records names in each record.
        let mut scanned: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
        db.scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| match scanned.last_mut() {
                Some((last, vs)) if last.as_slice() == k => vs.push(v.to_vec()),
                _ => scanned.push((k.to_vec(), vec![v.to_vec()])),
            }),
        )
        .unwrap();
        let mut want: Vec<Vec<u8>> = (0..THREADS)
            .flat_map(|t| {
                (0..OWN)
                    .filter(|i| !i.is_multiple_of(10))
                    .map(move |i| own_key(t, i))
            })
            .chain((0..COMMON).map(common_key))
            .collect();
        want.sort();
        let keys: Vec<Vec<u8>> = scanned.iter().map(|(k, _)| k.clone()).collect();
        assert_eq!(keys.len(), want.len(), "{when}: the scan's keys");
        assert_eq!(keys, want, "{when}: the scan's keys");
        for (k, vs) in &scanned {
            assert_eq!(
                vs,
                &values(db, k),
                "{when}: the scan's values of {}",
                String::from_utf8_lossy(k)
            );
        }
    };
    hold(&db, "before the flush");
    db.flush().unwrap();
    db.settle().unwrap();
    hold(&db, "after the flush");
    db.close().unwrap();
    let db = Db::open(&d, options(256 << 10)).unwrap();
    hold(&db, "after a reopen");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The value lengths of the in-place test: none, each under eight, eight,
/// multiples of eight and lengths either side of them, either side of 32,
/// 64 and 128, and either side of the longest value a lean read copies
/// (256), past which the layered path overwrites.
const INPLACE_LENS: [usize; 31] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 15, 16, 17, 24, 31, 32, 33, 40, 63, 64, 65, 100, 127, 128, 129,
    200, 255, 256, 257, 300, 511,
];

/// Handles on three threads put values over a set of keys in common, round
/// after round -- each put after a key's first in a table overwriting its
/// value where it lies, a key keeping its length -- while a handle on a
/// fourth reads every key, and the key the first writer is putting beside
/// each, and scans the store; the first writer seals at the end of each of
/// its rounds, so the live table freezes once a round under the others'
/// writes. Key `i`'s value is `INPLACE_LENS[i % 31]` long, and its key one
/// to eight bytes longer by `i / 31`, so values start at every alignment
/// the table gives them. Every
/// value a read or a scan meets is one put's whole, at its key's length and
/// each a run of one byte, which a read of bytes a writer was overwriting
/// would break; the writers made overwrites in the thousands; and each key
/// reads one whole value after the flush and after a reopen.
#[test]
fn handles_overwrite_in_place_beside_reads_and_scans_and_every_value_is_whole() {
    const THREADS: usize = 3;
    const KEYS: usize = INPLACE_LENS.len() * 8 * 4;
    const ROUNDS: usize = 60;
    let _w = Watchdog::arm("the in-place test waited a minute: a freeze never let go");
    let d = scratch("inplace");
    let db = Db::create(&d, options(256 << 10)).unwrap();
    let handles: Vec<supdb::Reader> = (0..THREADS + 1).map(|_| db.reader().unwrap()).collect();
    let db = Arc::new(Mutex::new(db));
    let stop = std::sync::atomic::AtomicBool::new(false);
    let beside = Beside::new(1);
    // The key the first writer is putting, which the reader reads beside
    // each key of its pass: a read of a key a writer is overwriting is
    // otherwise one read in the key count, and a torn copy one run in
    // several.
    let on = std::sync::atomic::AtomicUsize::new(0);
    let key = |i: usize| {
        let mut k = format!("inplace-{i:05}").into_bytes();
        k.extend(std::iter::repeat_n(b'k', 1 + (i / INPLACE_LENS.len()) % 8));
        k
    };
    let vlen = |i: usize| INPLACE_LENS[i % INPLACE_LENS.len()];
    let whole = |i: usize, v: &[u8]| v.len() == vlen(i) && v.iter().all(|&b| b == v[0]);
    let index = |k: &[u8]| -> usize { std::str::from_utf8(&k[8..13]).unwrap().parse().unwrap() };
    let rewrites: u64 = std::thread::scope(|s| {
        let mut handles = handles.into_iter();
        let reader = handles.next().unwrap();
        let watcher = {
            let (stop, beside, on) = (&stop, &beside, &on);
            s.spawn(move || {
                let _reading = beside.reader(0, stop);
                let mut seen = 0u64;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    for i in 0..KEYS {
                        for j in [i, on.load(std::sync::atomic::Ordering::Relaxed)] {
                            reader
                                .read_all(
                                    &key(j),
                                    vf(&mut |v| {
                                        assert!(
                                            whole(j, v),
                                            "key {j}: a read met a value torn: {v:?}"
                                        );
                                        seen += 1;
                                    }),
                                )
                                .unwrap();
                        }
                    }
                    reader
                        .scan(
                            b"",
                            usize::MAX,
                            kv(&mut |k, v| {
                                assert!(
                                    whole(index(k), v),
                                    "a scan met {}'s value torn",
                                    String::from_utf8_lossy(k)
                                );
                                seen += 1;
                            }),
                        )
                        .unwrap();
                    beside.read(0, seen);
                }
                seen
            })
        };
        let writers: Vec<_> = handles
            .enumerate()
            .map(|(t, r)| {
                let (db, beside, on) = (&db, &beside, &on);
                s.spawn(move || {
                    for round in 0..ROUNDS {
                        for i in 0..KEYS {
                            if t == 0 {
                                on.store(i, std::sync::atomic::Ordering::Relaxed);
                            }
                            let v = vec![(1 + (t * 31 + round * 7 + i) % 250) as u8; vlen(i)];
                            write(db, || r.put(&key(i), &v));
                        }
                        // A freeze a round, beside the others' writes: the
                        // key set fits a table, which overwrites in place do
                        // not grow.
                        if t == 0 {
                            db.lock().unwrap().seal().unwrap();
                        }
                        beside.through();
                    }
                    r.rewrites_made()
                })
            })
            .collect();
        let made: Vec<_> = writers.into_iter().map(|h| h.join()).collect();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let seen = watcher.join();
        let made: u64 = made
            .into_iter()
            .map(|m| m.unwrap_or_else(|p| std::panic::resume_unwind(p)))
            .sum();
        match seen {
            Ok(n) => assert!(n > 0, "the reader read nothing"),
            Err(p) => std::panic::resume_unwind(p),
        }
        made
    });
    let puts = (THREADS * ROUNDS * KEYS) as u64;
    assert!(
        rewrites > puts / 2,
        "{rewrites} of {puts} puts overwrote in place: the test did not take the path"
    );
    let mut db = Arc::try_unwrap(db).ok().unwrap().into_inner().unwrap();
    let hold = |db: &Db, when: &str| {
        for i in 0..KEYS {
            let v = values(db, &key(i));
            assert!(v.len() == 1 && whole(i, &v[0]), "{when}: key {i}: {v:?}");
        }
    };
    hold(&db, "before the flush");
    db.flush().unwrap();
    hold(&db, "after the flush");
    db.close().unwrap();
    let db = Db::open(&d, options(256 << 10)).unwrap();
    hold(&db, "after a reopen");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A table its freeze has closed takes no write: a handle's write, plain or
/// on condition, started once the freeze has closed and settled the table,
/// and before it has published it frozen, is answered as a full table's
/// is, with nothing written and nothing overwritten, and made again after
/// the flush it lands in the next table. A frozen table is then one nothing
/// writes, as
/// the one writer's is: a write that landed in it after its publish was
/// one a scan made before it had sorted the table without.
#[test]
fn a_put_into_a_table_its_freeze_closed_is_refused() {
    let _w = Watchdog::arm("the closed-table test waited a minute");
    let d = scratch("closed");
    let mut db = Db::create(&d, options(1 << 20)).unwrap();
    let r = db.reader().unwrap();
    assert!(r.put(b"k", &[1u8; 64]).unwrap());
    assert!(r.put(b"k", &[2u8; 64]).unwrap());
    assert_eq!(
        r.rewrites_made(),
        1,
        "a put of its length overwrote in place"
    );
    db.hold_shared_closed(true);
    let r = std::thread::scope(|s| {
        let put = s.spawn(move || {
            while !r.shared_closed_holding() {
                std::thread::yield_now();
            }
            // The freeze let go however this thread ends.
            let go = OnDrop(|| r.release_shared_closed());
            let before = r.rewrites_made();
            // Every kind of write, each refused.
            let mut read = 0;
            let refused = [
                r.put(b"k", &[3u8; 64]).unwrap(),
                r.put(b"new", b"v").unwrap(),
                r.append(b"k", b"more").unwrap(),
                r.delete(b"k").unwrap(),
                r.rmw(b"k", &[4u8; 64], vf(&mut |_| read += 1)).unwrap(),
            ];
            assert_eq!(refused, [false; 5], "a closed table took a write");
            assert_eq!(read, 0, "a refused read-modify-write read its key");
            // And every conditional write, each on the condition that holds:
            // of a key the table holds, and of one it lacks.
            let cond = [
                r.put_if(b"k", Some(&[2u8; 64]), &[5u8; 64]).unwrap(),
                r.put_if(b"new", None, b"v").unwrap(),
                r.delete_if(b"k", Some(&[2u8; 64])).unwrap(),
            ];
            assert_eq!(
                cond,
                [supdb::CondWrite::Full; 3],
                "a closed table took a conditional write"
            );
            assert_eq!(r.rewrites_made(), before, "a closed table was overwritten");
            assert_eq!(handle_values(&r, b"k"), vec![vec![2u8; 64]]);
            drop(go);
            r
        });
        db.flush().unwrap();
        put.join().unwrap()
    });
    db.hold_shared_closed(false);
    assert_eq!(
        values(&db, b"k"),
        vec![vec![2u8; 64]],
        "a refused write landed"
    );
    assert!(values(&db, b"new").is_empty());
    assert!(
        r.put(b"k", &[3u8; 64]).unwrap(),
        "the next table took no write"
    );
    assert_eq!(values(&db, b"k"), vec![vec![3u8; 64]]);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A freeze settles its table only once an overwrite in flight is through:
/// a handle's overwrite held inside its record's lock, the freeze held in
/// the grace that waits it out, and the live table reads not settled there
/// -- a table settled before its overwrites are through is read as one
/// that never rewrites while a value of it is being written.
#[test]
fn a_freeze_settles_its_table_only_once_an_overwrite_in_flight_is_through() {
    let _w = Watchdog::arm("the settling test waited a minute");
    let d = scratch("settles");
    let mut db = Db::create(&d, options(1 << 20)).unwrap();
    let w = db.reader().unwrap();
    let g = db.reader().unwrap();
    let h = db.reader().unwrap();
    assert!(w.put(b"k", &[1u8; 64]).unwrap());
    g.hold_rewrites(true);
    db.hold_shared_grace(true);
    let settled_in_grace = std::thread::scope(|s| {
        s.spawn(move || {
            assert!(w.put(b"k", &[2u8; 64]).unwrap());
            assert_eq!(w.rewrites_made(), 1, "the held put overwrote in place");
        });
        let gate = s.spawn(move || {
            while !g.rewrite_holding() {
                std::thread::yield_now();
            }
            while !g.shared_grace_holding() {
                std::thread::yield_now();
            }
            let settled = g.live_settled();
            g.release_shared_grace();
            g.hold_rewrites(false);
            settled
        });
        // The flush only once the put is held inside its record's lock: a
        // freeze that closed the table first left the put nothing to
        // overwrite and the gate waiting for a hold that never came, which a
        // put started late under load did.
        while !h.rewrite_holding() {
            std::thread::yield_now();
        }
        db.flush().unwrap();
        gate.join().unwrap()
    });
    db.hold_shared_grace(false);
    assert!(
        !settled_in_grace,
        "the table read settled with an overwrite in flight"
    );
    assert_eq!(values(&db, b"k"), vec![vec![2u8; 64]]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A hold's microseconds past every test's end: one that is lifted.
const HELD: u64 = 600_000_000;

/// The writer's flush beside a write that is held: it comes to wait for the
/// write, has not returned while the write is held, and does once `release`
/// has let the write go. A flush that waits for nobody returns, which ends
/// the wait for it to come to one. The grace's hold is what clears the word
/// of a wait before this one.
fn flush_waits_for(
    db: &mut Db,
    gate: supdb::Reader,
    what: &str,
    mut release: impl FnMut(&supdb::Reader) + Send,
) {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    db.hold_shared_grace(true);
    let back = AtomicBool::new(false);
    std::thread::scope(|s| {
        let back = &back;
        s.spawn(move || {
            let _go = OnDrop(|| {
                gate.release_shared_grace();
                release(&gate);
            });
            wait_for("the freeze to come to the writers", || {
                gate.shared_grace_holding()
            });
            gate.release_shared_grace();
            wait_for(
                "the freeze to wait for the write, or the flush to return",
                || gate.shared_grace_waits() || back.load(SeqCst),
            );
            assert!(!back.load(SeqCst), "the flush did not wait for {what}");
        });
        db.flush().unwrap();
        back.store(true, SeqCst);
    });
}

/// A freeze waits out the handle still writing the table it replaces: a
/// handle's write held between taking the state and writing its table, a
/// flush that freezes and seals the table meanwhile, and the write is in
/// what the flush made durable -- read back after the flush and after a
/// reopen -- where a seal that read the table before the write landed would
/// have left it in a table nothing reads.
#[test]
fn a_freeze_waits_out_a_write_holding_the_table_it_replaces() {
    let _w = Watchdog::arm_for(20, "the grace test's freeze never let go");
    let d = scratch("grace");
    let mut db = Db::create(&d, options(256 << 10)).unwrap();
    db.put(b"before", b"0");
    db.commit().unwrap();
    let r = db.reader().unwrap();
    let gate = db.reader().unwrap();
    db.hold_shared_writes(HELD);
    std::thread::scope(|s| {
        let held = s.spawn(move || {
            assert!(r.put(b"held", b"landed").unwrap());
            drop(r);
        });
        // The handle inside its hold before the flush freezes: a sleep
        // that bet the handle would be there by its end lost to a thread
        // started late under load.
        while db.shared_writes_held() == 0 {
            std::thread::yield_now();
        }
        flush_waits_for(&mut db, gate, "the held write", |gate| {
            gate.release_shared_writes()
        });
        held.join().unwrap();
    });
    db.hold_shared_writes(0);
    db.settle().unwrap();
    assert_eq!(values(&db, b"held"), vec![b"landed".to_vec()]);
    db.close().unwrap();
    let db = Db::open(&d, options(256 << 10)).unwrap();
    assert_eq!(
        values(&db, b"held"),
        vec![b"landed".to_vec()],
        "after a reopen"
    );
    assert_eq!(values(&db, b"before"), vec![b"0".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A freeze lets go of a handle dropped inside its grace: the freeze has
/// read the list of writers with the handle on it, the handle drops -- its
/// slot given back, which reads zero -- before the freeze reads the slot,
/// and the flush ends, with the handle's write in what it made durable. A
/// slot given back read as a pin below the epoch waited for ever, and only
/// a drop in that window shows it, so the grace is held there
/// (`Db::hold_shared_grace`) until the handle has gone.
#[test]
fn a_freeze_lets_go_of_a_writer_dropped_inside_its_grace() {
    let _w = Watchdog::arm("a freeze waited a minute on a writer that had dropped");
    let d = scratch("dropped");
    let mut db = Db::create(&d, options(256 << 10)).unwrap();
    let r = db.reader().unwrap();
    assert!(r.put(b"dropped", b"written").unwrap());
    let gate = db.reader().unwrap();
    db.hold_shared_grace(true);
    std::thread::scope(|s| {
        s.spawn(move || {
            while !gate.shared_grace_holding() {
                std::thread::yield_now();
            }
            drop(r);
            gate.release_shared_grace();
        });
        db.flush().unwrap();
    });
    db.hold_shared_grace(false);
    assert_eq!(values(&db, b"dropped"), vec![b"written".to_vec()]);
    db.close().unwrap();
    let db = Db::open(&d, options(256 << 10)).unwrap();
    assert_eq!(
        values(&db, b"dropped"),
        vec![b"written".to_vec()],
        "after a reopen"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle's read-modify-write reads what the key held and puts its value:
/// over a key only the partition holds, over a key the live table ends
/// with a put, and over one whose live chain is an append on the
/// partition's value, which the read takes whole, oldest first.
/// A handle's get, put and read-modify-write of a key the live table holds
/// in one put's shape go through the record's address, each counted lean,
/// and answer as the store was written. A key the live table has no record
/// of is read below it -- in the frozen table a held seal keeps, and in the
/// partition -- as the layered read reads it, the lean probe having said
/// the live table does not hold it.
#[test]
fn a_handles_lean_path_answers_as_the_store_was_written() {
    let _w = Watchdog::arm("the lean path's test waited a minute");
    let d = scratch("lean");
    let mut db = Db::create(&d, options(1 << 20)).unwrap();
    db.put(b"part", b"p1");
    db.put(b"frozen", b"f0");
    db.put(b"base", b"b0");
    db.commit().unwrap();
    db.flush().unwrap();
    let r = db.reader().unwrap();
    let rmw = |k: &[u8], v: &[u8]| {
        let mut g = Vec::new();
        assert!(r.rmw(k, v, |x| g.push(x.to_vec())).unwrap());
        g
    };
    // A key in a frozen table, its seal's landing held.
    assert!(r.put(b"frozen", &[9u8; 64]).unwrap());
    db.hold_seal_landing(true);
    db.seal().unwrap();
    assert_eq!(db.frozen_tables(), 1, "the frozen table");
    let mut got: Vec<Vec<Vec<u8>>> = Vec::new();
    let ops0 = r.stats().shared_lean_ops;
    let probes0 = r.placed_live_probes();
    got.push(handle_values(&r, b"frozen"));
    got.push(handle_values(&r, b"part"));
    assert_eq!(
        r.stats().shared_lean_ops,
        ops0,
        "reads the live table does not end"
    );
    // The read below the table probes the table again only where the
    // lean probe did not say it lacks the key. The placed read is the
    // one that counts, and under the stride switch a form file serves
    // the partition and the general read takes the key
    // (`common::stride_switch`).
    assert_eq!(
        r.placed_live_probes() - probes0,
        0,
        "the live table probed again"
    );
    assert!(r.put(b"k", &[1u8; 64]).unwrap());
    got.push(handle_values(&r, b"k"));
    assert!(r.put(b"k", &[2u8; 64]).unwrap());
    got.push(handle_values(&r, b"k"));
    got.push(rmw(b"k", &[3u8; 64]));
    got.push(handle_values(&r, b"k"));
    got.push(rmw(b"part", b"p2"));
    got.push(handle_values(&r, b"part"));
    assert!(r.delete(b"k").unwrap());
    got.push(handle_values(&r, b"k"));
    // A chain the lean path leaves to the layered read -- an append
    // over the partition's value, no tombstone under it -- read with
    // the partition below it, not as a key the table lacks.
    assert!(r.append(b"base", b"b1").unwrap());
    got.push(handle_values(&r, b"base"));
    // The reads of `k` and of `part` after its put, the put of `k`'s
    // length and its read-modify-write.
    assert_eq!(r.stats().shared_lean_ops - ops0, 7, "the lean operations");
    got.push(vec![r.rewrites_made().to_be_bytes().to_vec()]);
    drop(r);
    db.hold_seal_landing(false);
    db.flush().unwrap();
    for k in [&b"frozen"[..], b"part", b"k"] {
        got.push(values(&db, k));
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let a = &got;
    assert_eq!(a[0], vec![vec![9u8; 64]], "the frozen table's value");
    assert_eq!(a[1], vec![b"p1".to_vec()], "the partition's");
    assert_eq!(a[4], vec![vec![2u8; 64]], "the value the rmw replaced");
    assert_eq!(
        a[6],
        vec![b"p1".to_vec()],
        "the rmw's read of the partition"
    );
    assert_eq!(a[8], Vec::<Vec<u8>>::new(), "a deleted key");
    assert_eq!(
        a[9],
        vec![b"b0".to_vec(), b"b1".to_vec()],
        "an append over the partition's value"
    );
    assert_eq!(
        a[10],
        vec![2u64.to_be_bytes().to_vec()],
        "two overwrites in place"
    );
}

/// A store of several partitions with no piece and no frozen table, its
/// keys of several lengths, some past a word, loaded and drained, for the
/// reads below the shared table; the store, its keys, and keys it lacks
/// that fall between and beyond them.
fn partitioned(name: &str, o: Options) -> (PathBuf, Db, Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let d = scratch(name);
    let mut db = Db::create(
        &d,
        Options {
            partition_bytes: Some(1024),
            ..o
        },
    )
    .unwrap();
    let mut keys: Vec<Vec<u8>> = Vec::new();
    for i in 0..300 {
        keys.push(format!("pk-{i:04}").into_bytes());
        if i % 3 == 0 {
            keys.push(format!("pk-{i:04}-and-a-tail-past-a-word").into_bytes());
        }
    }
    keys.sort();
    for k in &keys {
        db.put(k, k);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let absent: Vec<Vec<u8>> = (0..300)
        .step_by(7)
        .map(|i| format!("pk-{i:04}x").into_bytes())
        .chain([
            b"pk".to_vec(),
            b"pk-9999".to_vec(),
            b"zz".to_vec(),
            Vec::new(),
        ])
        .collect();
    (d, db, keys, absent)
}

/// A key the shared table's lean probe finds no record of is read from
/// its partition alone where the store has no piece and no frozen table,
/// and the partition is placed by the fences' words: every answer is the
/// one the store was written with, over keys at, between and past the fences, and the reads are
/// counted by the read that answered them. A key the table holds is the
/// lean probe's, and a store with a frozen table is the placed read's.
#[test]
fn a_key_the_live_table_lacks_is_read_from_its_partition_alone() {
    let _w = Watchdog::arm("the lone read's test waited a minute");
    let (d, mut db, keys, absent) = partitioned("lone", options(1 << 20));
    assert!(db.segments() > 4, "partitions: {}", db.segments());
    let r = db.reader().unwrap();
    let mut got: Vec<Vec<Vec<u8>>> = Vec::new();
    let (lone0, layer0) = r.point_lean_reads();
    for k in keys.iter().chain(&absent) {
        got.push(handle_values(&r, k));
    }
    let (lone1, layer1) = r.point_lean_reads();
    // Every key's value is itself, and the keys the store lacks read absent.
    for (k, v) in keys.iter().chain(&absent).zip(&got) {
        let want = if keys.contains(k) {
            vec![k.clone()]
        } else {
            Vec::new()
        };
        assert_eq!(v, &want, "{}", String::from_utf8_lossy(k));
    }
    // Under the stride switch a form file serves the partitions and
    // the general read takes every key (`common::stride_switch`).
    if !common::stride_switch() {
        let n = (keys.len() + absent.len()) as u64;
        assert_eq!(
            (lone1 - lone0, layer1 - layer0),
            (n, 0),
            "the reads by the read that answered"
        );
    }
    // A key the table holds, and then a store with a frozen table.
    assert!(r.put(&keys[5], b"live").unwrap());
    let ops0 = r.stats().shared_lean_ops;
    got.push(handle_values(&r, &keys[5]));
    assert_eq!(
        r.stats().shared_lean_ops - ops0,
        1,
        "the table's key is the lean probe's"
    );
    assert!(r.put(&keys[7], b"frozen").unwrap());
    db.hold_seal_landing(true);
    db.seal().unwrap();
    assert_eq!(db.frozen_tables(), 1, "the frozen table");
    let (lone2, _) = r.point_lean_reads();
    got.push(handle_values(&r, &keys[7]));
    got.push(handle_values(&r, &keys[9]));
    assert_eq!(
        r.point_lean_reads().0,
        lone2,
        "a frozen table is the placed read's"
    );
    drop(r);
    db.hold_seal_landing(false);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let a = &got;
    assert!(
        a.iter().filter(|v| v.is_empty()).count() >= 4,
        "the keys the store lacks read absent"
    );
    let n = a.len();
    assert_eq!(a[n - 3], vec![b"live".to_vec()], "the table's value");
    assert_eq!(
        a[n - 2],
        vec![b"frozen".to_vec()],
        "the frozen table's value"
    );
}

/// A handle's read of a key the shared table has no record of goes below it
/// by the marks of the table's index: all but the few keys another key's
/// record is marked alike, and none of the keys the table holds. With the
/// marks off (`Options::shared_marks`) every read probes the index, and the
/// answers are the same.
#[test]
fn a_handles_read_of_a_key_the_table_lacks_goes_below_by_its_marks() {
    let _w = Watchdog::arm("the marks test waited a minute");
    let mut answers = Vec::new();
    for marks in [true, false] {
        let (d, db, keys, absent) = partitioned(
            &format!("marks-{marks}"),
            Options {
                shared_marks: marks,
                ..options(1 << 20)
            },
        );
        let r = db.reader().unwrap();
        assert!(r.put(b"hot", b"h").unwrap());
        assert!(r.append(&keys[3], b"more").unwrap());
        assert!(r.append(&keys[4], b"one").unwrap());
        assert!(r.append(&keys[4], b"two").unwrap());
        assert!(r.delete(&keys[5]).unwrap());
        let mut got: Vec<Vec<Vec<u8>>> = Vec::new();
        // A key the table holds, whatever its chain: a put's, one append's,
        // two, a delete's.
        for k in [&b"hot".to_vec(), &keys[3], &keys[4], &keys[5]] {
            got.push(handle_values(&r, k));
        }
        assert_eq!(
            r.stats().shared_marked_out,
            0,
            "marks {marks}: a key it holds"
        );
        let below: Vec<_> = keys[6..].iter().chain(&absent).collect();
        for k in &below {
            got.push(handle_values(&r, k));
        }
        let (out, n) = (r.stats().shared_marked_out, below.len() as u64);
        if marks {
            assert!(
                out <= n && out >= n - n / 8,
                "{out} of {n} reads by the marks"
            );
        } else {
            assert_eq!(out, 0, "an index without marks");
        }
        assert_eq!(got[0], [b"h".to_vec()]);
        assert_eq!(got[1], [keys[3].clone(), b"more".to_vec()]);
        assert_eq!(got[2], [keys[4].clone(), b"one".to_vec(), b"two".to_vec()]);
        assert!(got[3].is_empty(), "a deleted key");
        for (k, v) in keys[6..].iter().zip(&got[4..]) {
            assert_eq!(v, std::slice::from_ref(k), "a key of the partition's");
        }
        drop(r);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        answers.push(got);
    }
    assert_eq!(answers[0], answers[1], "with the marks and without");
}

/// A handle's read-modify-write of a key the shared table has no record of
/// reads the key below the table in the pin it asked the table in, by the
/// marks of the table's index but for the few keys another key's record is
/// marked alike: over keys at, between and past the fences, each first
/// touch is given the partition's value and puts its own, and a second
/// touch is the lean overwrite's.
#[test]
fn a_handles_rmw_of_a_key_the_table_lacks_reads_it_below_in_one_pin() {
    let _w = Watchdog::arm("the rmw-below test waited a minute");
    let (d, db, keys, missing) = partitioned("rmwbelow", options(1 << 20));
    let r = db.reader().unwrap();
    let rmw = |k: &[u8], v: &[u8]| {
        let mut g = Vec::new();
        assert!(r.rmw(k, v, |x| g.push(x.to_vec())).unwrap());
        g
    };
    let mut got: Vec<Vec<Vec<u8>>> = Vec::new();
    let (lone0, _) = r.point_lean_reads();
    for k in keys.iter().chain(&missing) {
        got.push(rmw(k, &[7u8; 16]));
    }
    let n = (keys.len() + missing.len()) as u64;
    // Each first touch read the partition alone, the table known not to
    // hold the key.
    if !common::stride_switch() {
        assert_eq!(r.point_lean_reads().0 - lone0, n, "the reads below");
    }
    assert_eq!(
        r.stats().shared_rmw_below,
        n,
        "the first touches read below in their pin"
    );
    let out = r.stats().shared_marked_out;
    assert!(
        out <= n && out >= n - n / 8,
        "{out} of {n} first touches by the marks"
    );
    // A second touch is the lean overwrite's, and no mark sends it below.
    let ops0 = r.stats().shared_lean_ops;
    got.push(rmw(&keys[0], &[8u8; 16]));
    assert_eq!(r.stats().shared_marked_out, out, "a second touch");
    let mut fresh = b"pk-0000".to_vec();
    fresh.extend_from_slice(b"-new");
    got.push(handle_values(&r, &fresh));
    for k in keys.iter().skip(1).take(19) {
        got.push(rmw(k, &[8u8; 16]));
    }
    assert_eq!(
        r.stats().shared_lean_ops - ops0,
        20,
        "a second touch is the lean overwrite's"
    );
    got.push(rmw(&fresh, &[9u8; 16]));
    for k in keys.iter().chain(&missing).chain([&fresh]) {
        got.push(handle_values(&r, k));
    }
    for (k, g) in keys.iter().zip(&got) {
        assert_eq!(g, &vec![k.clone()], "the partition's value of {k:?}");
    }
    for g in &got[keys.len()..keys.len() + missing.len()] {
        assert!(g.is_empty(), "a key the store lacks");
    }
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle's gets and puts read no length of the live table it shares,
/// whose inserts leave the length to its readers: after a handle's inserts
/// and its gets of them, the length is where the inserts left it, and the
/// handle's scan carries it over every entry written and lists every key.
#[test]
fn a_handles_point_operations_leave_the_shared_length_and_a_scan_carries_it() {
    let d = scratch("lazylen");
    let db = Db::create(&d, options(1 << 20)).unwrap();
    let r = db.reader().unwrap();
    for i in 0..50 {
        assert!(r.put(&common_key(i), b"v").unwrap());
    }
    for i in 0..50 {
        assert_eq!(handle_values(&r, &common_key(i)), vec![b"v".to_vec()]);
    }
    assert_eq!(
        r.shared_len_carried(),
        0,
        "the length after the inserts and the gets"
    );
    let mut keys = Vec::new();
    r.scan(b"common-", 100, kv(&mut |k, _| keys.push(k.to_vec())))
        .unwrap();
    assert_eq!(
        keys,
        (0..50).map(common_key).collect::<Vec<_>>(),
        "the scan's keys"
    );
    assert_eq!(r.shared_len_carried(), 50, "carried by the scan");
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_handles_rmw_reads_what_the_key_held_and_puts_its_value() {
    let _w = Watchdog::arm("the rmw's test waited a minute");
    let d = scratch("rmw");
    let mut db = Db::create(&d, options(1 << 20)).unwrap();
    db.put(b"loaded", b"base");
    db.put(b"appended", b"base");
    db.commit().unwrap();
    db.flush().unwrap();
    let r = db.reader().unwrap();
    let rmw = |k: &[u8], v: &[u8]| {
        let mut got = Vec::new();
        assert!(r.rmw(k, v, |x| got.push(x.to_vec())).unwrap());
        got
    };
    assert_eq!(
        rmw(b"loaded", b"one"),
        vec![b"base".to_vec()],
        "the partition's value"
    );
    assert_eq!(
        rmw(b"loaded", b"two"),
        vec![b"one".to_vec()],
        "the live table's"
    );
    assert_eq!(handle_values(&r, b"loaded"), vec![b"two".to_vec()]);
    assert!(r.append(b"appended", b"more").unwrap());
    assert_eq!(
        rmw(b"appended", b"replaced"),
        vec![b"base".to_vec(), b"more".to_vec()],
        "an append's chain reads the partition's value under it"
    );
    assert_eq!(handle_values(&r, b"appended"), vec![b"replaced".to_vec()]);
    assert_eq!(rmw(b"absent", b"first"), Vec::<Vec<u8>>::new());
    assert_eq!(handle_values(&r, b"absent"), vec![b"first".to_vec()]);
    drop(r);
    db.flush().unwrap();
    assert_eq!(values(&db, b"loaded"), vec![b"two".to_vec()]);
    assert_eq!(values(&db, b"appended"), vec![b"replaced".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A read through one handle that another's put lands inside answers one
/// version of the key: the values it held, or the put's alone. The put is
/// made from the read's own callback, at the partition's value, over a key
/// the shared table lacks, one it holds an append of, and one it holds more
/// of than a point read keeps on its frame, over the partition's value or
/// over a put; by point read, by a scan from the key and by one that comes to
/// it after the put; through a handle and through the writer; with a
/// tombstone in the store and without, over a partition and over a piece
/// alone.
#[test]
fn a_read_a_put_lands_inside_answers_one_version() {
    let _w = Watchdog::arm("a read with a put inside it waited a minute");
    for deleted in [false, true] {
        for sealed in [false, true] {
            for appends in [0usize, 1, 9] {
                for (by, writer, over) in ["read", "scan", "scan to it"]
                    .into_iter()
                    .flat_map(|b| [false, true].map(|w| (b, w)))
                    .flat_map(|(b, w)| [false, true].map(|o| (b, w, o)))
                {
                    let what = format!(
                        "{by}, the writer's {writer}, over a put {over}, a delete {deleted}, \
                             a piece alone {sealed}, {appends} appends"
                    );
                    let d = scratch("oneversion");
                    let mut db = Db::create(&d, options(1 << 20)).unwrap();
                    db.append(b"h", b"h");
                    db.append(b"k", b"p");
                    db.append(b"z", b"z");
                    if deleted {
                        db.delete(b"a");
                    }
                    db.commit().unwrap();
                    if sealed {
                        db.seal().unwrap();
                    } else {
                        db.flush().unwrap();
                    }
                    db.settle().unwrap();
                    let (r1, r2) = (db.reader().unwrap(), db.reader().unwrap());
                    assert!(r2.append(b"other", b"o").unwrap(), "{what}");
                    if deleted {
                        assert!(r2.delete(b"gone").unwrap(), "{what}");
                    }
                    if over {
                        assert!(r2.put(b"k", b"p").unwrap());
                    }
                    for i in 0..appends {
                        assert!(r2.append(b"k", format!("a{i}").as_bytes()).unwrap());
                    }
                    let old: Vec<Vec<u8>> = std::iter::once(b"p".to_vec())
                        .chain((0..appends).map(|i| format!("a{i}").into_bytes()))
                        .collect();
                    let r1: &supdb::Reader = if writer { &db } else { &r1 };
                    assert_eq!(handle_values(r1, b"k"), old, "{what}: the fixture");
                    let mut got: Vec<Vec<u8>> = Vec::new();
                    let mut wrote = false;
                    let mut on = |k: &[u8], v: &[u8]| {
                        if k == b"k" {
                            got.push(v.to_vec());
                        }
                        if !std::mem::replace(&mut wrote, true) {
                            assert!(r2.put(b"k", b"new").unwrap(), "{what}");
                        }
                    };
                    match by {
                        "read" => {
                            r1.read_all(b"k", vf(&mut |v| on(b"k", v))).unwrap();
                        }
                        _ => {
                            let from = if by == "scan" { b"k" } else { b"h" };
                            r1.scan(from, 2, common::kv(&mut on)).unwrap();
                        }
                    }
                    let new = [b"new".to_vec()];
                    assert!(
                        got == old || got == new,
                        "{what}: {:?}",
                        got.iter()
                            .map(|v| String::from_utf8_lossy(v))
                            .collect::<Vec<_>>()
                    );
                    drop((r1, r2));
                    drop(db);
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
        }
    }
}

/// A closure that panics in a read-modify-write leaves the put standing
/// and its key free: the panic passes through `rmw`, and the next read and
/// the next writes of the key, by this handle and by another, are made. On
/// the lean path, which a value of the length the key holds takes, and on
/// the layered, which a value of another length takes.
#[test]
fn a_closure_that_panics_in_an_rmw_leaves_the_put_and_its_key_free() {
    let _w = Watchdog::arm("a key was still held a minute after its rmw's closure panicked");
    let d = scratch("rmw-panic");
    let db = Db::create(&d, options(1 << 20)).unwrap();
    let r = db.reader().unwrap();
    let other = db.reader().unwrap();
    for (key, first, second, lean) in [
        (&b"the same length"[..], &b"aaaa"[..], &b"bbbb"[..], 1),
        (b"another length", b"aaaa", b"longer", 0),
    ] {
        let what = String::from_utf8_lossy(key);
        assert!(r.put(key, first).unwrap());
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            r.rmw(key, second, |old| {
                assert_eq!(old, first, "{what}");
                std::panic::panic_any("the closure's")
            })
        }));
        assert_eq!(
            caught.unwrap_err().downcast_ref::<&str>().copied(),
            Some("the closure's"),
            "{what}: the closure's own panic comes out of the rmw"
        );
        assert_eq!(
            handle_values(&r, key),
            vec![second.to_vec()],
            "{what}: the put stands"
        );
        assert!(r.put(key, first).unwrap());
        // The premise: the same rmw, with a closure that returns, takes the
        // path this case is for.
        let ops0 = r.stats().shared_lean_ops;
        let mut got = Vec::new();
        assert!(r.rmw(key, second, |x| got.push(x.to_vec())).unwrap());
        assert_eq!(
            r.stats().shared_lean_ops - ops0,
            lean,
            "{what}: the lean overwrites"
        );
        assert_eq!(got, vec![first.to_vec()], "{what}");
        assert!(other.put(key, b"last").unwrap(), "{what}");
        assert_eq!(handle_values(&other, key), vec![b"last".to_vec()], "{what}");
    }
    drop((r, other));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A closure that panics in a read-modify-write of a key the table has no
/// record of, whose read is made below the table and whose put is made
/// before the closure is given the values: the panic passes through, the
/// put stands and the key is free.
#[test]
fn a_closure_that_panics_past_an_rmws_put_leaves_the_put_and_its_key_free() {
    let _w = Watchdog::arm("a key was still held a minute after its rmw's closure panicked");
    let (d, db, keys, _) = partitioned("rmw-panic-below", options(1 << 20));
    let r = db.reader().unwrap();
    let other = db.reader().unwrap();
    let key = &keys[0][..];
    let below0 = r.stats().shared_rmw_below;
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        r.rmw(key, b"second", |old| {
            assert_eq!(old, key);
            std::panic::panic_any("the closure's")
        })
    }));
    assert_eq!(
        caught.unwrap_err().downcast_ref::<&str>().copied(),
        Some("the closure's")
    );
    assert_eq!(r.stats().shared_rmw_below - below0, 1, "the read was below");
    assert_eq!(handle_values(&r, key), vec![b"second".to_vec()]);
    let mut got = Vec::new();
    assert!(r.rmw(key, b"third", |x| got.push(x.to_vec())).unwrap());
    assert_eq!(got, vec![b"second".to_vec()]);
    assert!(other.put(key, b"last").unwrap());
    assert_eq!(handle_values(&other, key), vec![b"last".to_vec()]);
    drop((r, other));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Handles on threads read-modify-write one key the live table holds,
/// each putting a value of its own: every value but the last is read by
/// exactly one of them, and the last by none -- each read is of the value
/// its put replaced, which is what the one probe under the key's stripe
/// buys and a read and a put made apart do not.
#[test]
fn rmws_on_threads_each_replace_the_value_they_read() {
    const THREADS: usize = 3;
    const EACH: usize = 20_000;
    let _w = Watchdog::arm("the rmw test waited a minute");
    let d = scratch("rmwrace");
    let mut db = Db::create(&d, options(64 << 20)).unwrap();
    let handles: Vec<supdb::Reader> = (0..THREADS).map(|_| db.reader().unwrap()).collect();
    assert!(handles[0].put(b"hot", b"start").unwrap());
    let go = std::sync::Barrier::new(THREADS);
    let go = &go;
    let seen: Vec<Vec<(Vec<u8>, Vec<u8>)>> = std::thread::scope(|s| {
        let threads: Vec<_> = handles
            .into_iter()
            .enumerate()
            .map(|(t, r)| {
                s.spawn(move || {
                    go.wait();
                    let mut mine = Vec::with_capacity(EACH);
                    for i in 0..EACH {
                        let v = format!("{t}-{i}").into_bytes();
                        let mut read = Vec::new();
                        assert!(
                            r.rmw(b"hot", &v, |x| read.push(x.to_vec())).unwrap(),
                            "the table filled"
                        );
                        assert_eq!(read.len(), 1, "one value read: {read:?}");
                        mine.push((read.pop().unwrap(), v));
                    }
                    mine
                })
            })
            .collect();
        threads.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut read = std::collections::HashMap::<Vec<u8>, usize>::new();
    let mut written = std::collections::HashSet::new();
    for (r, w) in seen.into_iter().flatten() {
        *read.entry(r).or_default() += 1;
        written.insert(w);
    }
    let last = values(&db, b"hot");
    assert_eq!(last.len(), 1);
    assert_eq!(
        read.get(b"start".as_slice()),
        Some(&1),
        "the first value read once"
    );
    for w in &written {
        let n = read.get(w).copied().unwrap_or(0);
        if *w == last[0] {
            assert_eq!(n, 0, "the last value read by an rmw");
        } else {
            assert_eq!(n, 1, "{}: read by {n} rmws", String::from_utf8_lossy(w));
        }
    }
    db.flush().unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Handles on four threads read-modify-write three hot keys
/// (`Reader::rmw`), each putting a value of its own, under a table small
/// enough to freeze many times over, so that each fresh table lacks each
/// key and its first write of it is a read below the table and an insert
/// the threads race for. Of each key, every value but the last is read by
/// exactly one of them and the last by none. The race is made wide by a
/// hold in `a_handles_rmw_another_write_comes_into_replaces_that_write`;
/// here it is run as it comes, the reads below counted.
#[test]
fn rmws_on_threads_over_keys_a_fresh_table_lacks_each_replace_the_value_they_read() {
    const THREADS: usize = 4;
    const HOT: usize = 3;
    const EACH: usize = 3000;
    let _w = Watchdog::arm("the spread rmw test waited a minute");
    let d = scratch("rmwspread");
    let mut db = Db::create(&d, options(32 << 10)).unwrap();
    let hot = |k: usize| format!("hot-{k}").into_bytes();
    for k in 0..HOT {
        db.put(&hot(k), b"start");
    }
    db.commit().unwrap();
    let handles: Vec<supdb::Reader> = (0..THREADS).map(|_| db.reader().unwrap()).collect();
    let seals0 = db.seal_waits().joins;
    let db = Mutex::new(db);
    let go = std::sync::Barrier::new(THREADS);
    type Seen = Vec<(usize, Vec<u8>, Vec<u8>)>;
    let (seen, (below, again)): (Vec<Seen>, (u64, u64)) = std::thread::scope(|s| {
        let threads: Vec<_> = handles
            .into_iter()
            .enumerate()
            .map(|(t, r)| {
                let (db, go) = (&db, &go);
                s.spawn(move || {
                    go.wait();
                    let mut mine = Vec::with_capacity(EACH * HOT);
                    for i in 0..EACH {
                        let k = (i + t) % HOT;
                        let v = format!("{t}-{i}").into_bytes();
                        let mut read = Vec::new();
                        // Ballast with each, so the table fills.
                        let ballast = [b'o'; 100];
                        write(db, || r.put(&own_key(t, i), &ballast));
                        write(db, || {
                            read.clear();
                            r.rmw(&hot(k), &v, vf(&mut |x| read.push(x.to_vec())))
                        });
                        assert_eq!(read.len(), 1, "one value read: {read:?}");
                        mine.push((k, read.pop().unwrap(), v));
                    }
                    (mine, (r.stats().shared_rmw_below, r.stats().cond_again))
                })
            })
            .collect();
        let mut counts = (0, 0);
        let seen = threads
            .into_iter()
            .map(|h| {
                let (mine, (below, again)) = h.join().unwrap();
                counts.0 += below;
                counts.1 += again;
                mine
            })
            .collect();
        (seen, counts)
    });
    let mut db = db.into_inner().unwrap();
    // The seals land on the segment work's thread, some still in flight as
    // the writes end: counted once they have.
    db.settle().unwrap();
    assert!(
        db.seal_waits().joins > seals0 + 3,
        "the table froze between the rmws"
    );
    assert!(
        below > HOT as u64 * 3,
        "the rmws read the keys below a fresh table: {below}"
    );
    eprintln!("rmws read below the table {below}, made again {again}");
    let seen: Vec<_> = seen.into_iter().flatten().collect();
    for k in 0..HOT {
        let mut read = std::collections::HashMap::<&[u8], usize>::new();
        let mut written = Vec::new();
        for (_, r, w) in seen.iter().filter(|(kk, _, _)| *kk == k) {
            *read.entry(r.as_slice()).or_default() += 1;
            written.push(w.as_slice());
        }
        let last = values(&db, &hot(k));
        assert_eq!(last.len(), 1, "hot key {k}: one value");
        assert_eq!(
            read.get(b"start".as_slice()),
            Some(&1),
            "hot key {k}: the first value read once"
        );
        for w in written {
            let n = read.get(w).copied().unwrap_or(0);
            let want = usize::from(w != last[0].as_slice());
            assert_eq!(
                n,
                want,
                "hot key {k}: {} read by {n} rmws",
                String::from_utf8_lossy(w)
            );
        }
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle's read-modify-write of a key the live table lacks, held past
/// its read of the key below the table (`Reader::hold_rmw_reads`), while
/// another handle writes the key: the held one is put over what the key holds by
/// then, with nothing read again. Past the other's put it is handed that
/// value, and not the older one the put ended; past the other's append the
/// older one and the appended. And held past its probe instead
/// (`Reader::hold_cond_inserts`), over a key that is nowhere: the other's
/// insert takes the slot, and the held one probes again, once.
#[test]
fn a_handles_rmw_another_write_comes_into_replaces_that_write() {
    let _w = Watchdog::arm("the held rmw test waited a minute");
    let d = scratch("rmwagain");
    let mut db = Db::create(&d, options(64 << 20)).unwrap();
    db.put(b"seen", b"below");
    db.put(b"list", b"below");
    db.commit().unwrap();
    db.flush().unwrap();
    let (mut a, b) = (db.reader().unwrap(), db.reader().unwrap());
    for (what, key, want, again) in [
        ("read", b"seen".as_slice(), vec![b"from b".to_vec()], 0),
        (
            "append",
            b"list",
            vec![b"below".to_vec(), b"from b".to_vec()],
            0,
        ),
        ("insert", b"fresh", vec![b"from b".to_vec()], 1),
    ] {
        let hold = |on: bool| {
            if what == "insert" {
                b.hold_cond_inserts(on)
            } else {
                b.hold_rmw_reads(on)
            }
        };
        hold(true);
        let (got, back) = std::thread::scope(|s| {
            let h = s.spawn(move || {
                let mut got = Vec::new();
                assert!(a
                    .rmw(key, b"from a", vf(&mut |x| got.push(x.to_vec())))
                    .unwrap());
                (got, a)
            });
            wait_for("the first's insert held", || b.cond_insert_held());
            let other = match what {
                "append" => b.append(key, b"from b"),
                _ => b.put(key, b"from b"),
            };
            assert!(other.unwrap(), "{what}: the other's write");
            hold(false);
            h.join().unwrap()
        });
        a = back;
        assert_eq!(got, want, "{what}: the values the put replaced");
        assert_eq!(
            a.stats().cond_again,
            again,
            "{what}: the inserts that lost their slot"
        );
        assert_eq!(
            handle_values(&a, key),
            vec![b"from a".to_vec()],
            "{what}: the held one's value last"
        );
    }
    drop((a, b));
    db.flush().unwrap();
    for key in [&b"seen"[..], b"list", b"fresh"] {
        assert_eq!(values(&db, key), vec![b"from a".to_vec()]);
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A list one handle appends to as fast as it can while another takes what is
/// in it by read-modify-writes: every one of them ends, none going round for an
/// append that came between, and each value is taken once and in order, by
/// one of them or by the last, made with the appends over.
#[test]
fn a_list_taken_beside_the_handle_that_appends_to_it_is_taken_whole() {
    const VALUES: u64 = 100_000;
    let _w = Watchdog::arm("the taken list's test waited a minute");
    let d = scratch("takenlist");
    let mut db = Db::create(&d, options(256 << 20)).unwrap();
    db.append(b"list", &0u64.to_le_bytes());
    db.commit().unwrap();
    db.flush().unwrap();
    let (a, b) = (db.reader().unwrap(), db.reader().unwrap());
    let over = &std::sync::atomic::AtomicBool::new(false);
    let (taken, takes, again) = std::thread::scope(|s| {
        s.spawn(move || {
            for i in 1..VALUES {
                assert!(a.append(b"list", &i.to_le_bytes()).unwrap(), "room");
            }
            over.store(true, std::sync::atomic::Ordering::Release);
        });
        let (mut taken, mut takes) = (Vec::new(), 0);
        loop {
            let last = over.load(std::sync::atomic::Ordering::Acquire);
            let mut take = |v: &[u8]| {
                if !v.is_empty() {
                    taken.push(u64::from_le_bytes(v.try_into().unwrap()));
                }
            };
            assert!(b.rmw(b"list", b"", vf(&mut take)).unwrap(), "room");
            takes += 1;
            if last {
                break (taken, takes, b.stats().cond_again);
            }
        }
    });
    eprintln!(
        "{} values in {takes} takes, {again} slots lost",
        taken.len()
    );
    assert!(
        taken.iter().copied().eq(0..VALUES),
        "each once and in order: {} taken",
        taken.len()
    );
    // The key's one insert, which either may lose the slot to the other.
    assert!(again <= 1, "{again} takes made again");
    assert_eq!(handle_values(&b, b"list"), vec![b"".to_vec()]);
    drop((b, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// Four handles write one key at once, each by a call of its own -- an append,
/// a put, a put on condition of the value below the table and a read-modify-write
/// -- over keys the live table lacks: what each call answered and what the
/// key holds after them are those of the four made one after another in one
/// order, for every key.
#[test]
fn writes_of_one_key_by_four_handles_are_of_one_order() {
    use std::sync::atomic::{AtomicUsize, Ordering::AcqRel, Ordering::Acquire};
    const KEYS: usize = 20_000;
    /// The keys the four write between two meetings, each from another of them.
    const MET: usize = 4;
    /// What the read-modify-write replaced, whether the put on condition was
    /// made, and what the key holds.
    type Said = (Vec<Vec<u8>>, bool, Vec<Vec<u8>>);
    let _w = Watchdog::arm("the four handles' test waited a minute");
    let d = scratch("oneorder");
    let mut db = Db::create(&d, options(256 << 20)).unwrap();
    let k = |i: usize| format!("key-{i:06}").into_bytes();
    for i in 0..KEYS {
        db.append(&k(i), b"below");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    let handles = [(); 4].map(|()| db.reader().unwrap());
    let met = AtomicUsize::new(0);
    let mut of: Vec<Vec<(Vec<Vec<u8>>, bool)>> = std::thread::scope(|s| {
        let threads: Vec<_> = handles
            .into_iter()
            .enumerate()
            .map(|(t, r)| {
                let met = &met;
                s.spawn(move || {
                    let mut said = vec![(Vec::new(), false); KEYS];
                    for first in (0..KEYS).step_by(MET) {
                        met.fetch_add(1, AcqRel);
                        while met.load(Acquire) < 4 * (first / MET + 1) {
                            std::thread::yield_now();
                        }
                        for j in 0..MET {
                            let i = first + (j + t) % MET;
                            let (k, said) = (k(i), &mut said[i]);
                            match t {
                                0 => assert!(r.append(&k, b"appended").unwrap()),
                                1 => assert!(r.put(&k, b"put").unwrap()),
                                2 => {
                                    let done = r.put_if(&k, Some(b"below"), b"on condition");
                                    let done = done.unwrap();
                                    assert_ne!(done, supdb::CondWrite::Full, "room");
                                    said.1 = done == supdb::CondWrite::Applied;
                                }
                                _ => {
                                    let mut keep = |v: &[u8]| said.0.push(v.to_vec());
                                    assert!(r.rmw(&k, b"over it", vf(&mut keep)).unwrap());
                                }
                            }
                        }
                    }
                    said
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    // The four in each of their orders, each call's effect as it is documented.
    let mut orders: Vec<Said> = Vec::new();
    for order in 0..4usize.pow(4) {
        let calls = [0, 1, 2, 3].map(|at| order / 4usize.pow(at) % 4);
        if (0..4).any(|c| !calls.contains(&c)) {
            continue;
        }
        let (mut old, mut made, mut holds) = (Vec::new(), false, vec![b"below".to_vec()]);
        for call in calls {
            match call {
                0 => holds.push(b"appended".to_vec()),
                1 => holds = vec![b"put".to_vec()],
                2 => {
                    made = holds.last().is_some_and(|v| v == b"below");
                    if made {
                        holds = vec![b"on condition".to_vec()];
                    }
                }
                _ => old = std::mem::replace(&mut holds, vec![b"over it".to_vec()]),
            }
        }
        orders.push((old, made, holds));
    }
    assert_eq!(orders.len(), 24);
    let (rmws, conds) = (of.pop().unwrap(), of.pop().unwrap());
    let r = db.reader().unwrap();
    let mut came = std::collections::BTreeSet::new();
    for (i, (rmw, cond)) in rmws.into_iter().zip(conds).enumerate() {
        let said: Said = (rmw.0, cond.1, handle_values(&r, &k(i)));
        assert!(orders.contains(&said), "key {i}: {said:?} is of no order");
        came.insert(said);
    }
    eprintln!("the four came in {} orders told apart", came.len());
    assert!(came.len() > 1, "premise: more than one order came");
    drop((r, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A read of a key over a shared live table takes what the table holds of
/// it once: a put of the key made after that, here by the read's own
/// callback at its first value and through another handle, is no value of
/// the read's beside the older ones it replaced, a state the key never
/// had. By point reads, scans and pages, where the older values lie in
/// pieces, in partitions, and with more values in the live table than the
/// frame keeps, in a store whose every table is shared and in one that
/// shares as a handle asks to write, its block cache on.
#[test]
fn a_put_made_while_its_key_is_read_is_no_value_of_the_read() {
    type Read = fn(&supdb::Reader, &[u8], &mut dyn FnMut(&[u8]));
    let reads: [(&str, Read); 4] = [
        ("read_all", |r, k, f| {
            r.read_all(k, vf(f)).unwrap();
        }),
        ("scan", |r, k, f| {
            r.scan(k, 1, kv(&mut |_, v| f(v))).unwrap();
        }),
        ("scan_prefix", |r, k, f| {
            r.scan_prefix(k, usize::MAX, kv(&mut |_, v| f(v))).unwrap();
        }),
        ("scan_page", |r, k, f| {
            r.scan_page(k, 1, kv(&mut |_, v| f(v))).unwrap();
        }),
    ];
    // A store a read, so that each put is the first of its store and lays
    // the only tombstone in it.
    for (shape, (name, read)) in (0..8).flat_map(|s| reads.iter().map(move |r| (s, r))) {
        let (flushed, long, cache) = (shape & 1 != 0, shape & 2 != 0, shape & 4 != 0);
        let d = scratch("readonce");
        let mut db = Db::create(
            &d,
            Options {
                shared_writers: !cache,
                scan_block_cache: cache,
                ..options(64 << 20)
            },
        )
        .unwrap();
        let key = |i: usize| format!("key-{i:02}").into_bytes();
        for i in 0..4 {
            db.append(&key(i), b"below");
        }
        db.commit().unwrap();
        if flushed {
            db.flush().unwrap();
        } else {
            db.seal().unwrap();
        }
        let (r, w) = (db.reader().unwrap(), db.writer().unwrap());
        let live = if long { 12 } else { 1 };
        for i in 0..4 {
            for j in 0..live {
                while !w.append(&key(i), format!("live-{j}").as_bytes()).unwrap() {
                    db.commit().unwrap();
                }
            }
        }
        db.commit().unwrap();
        let mut want = vec![b"below".to_vec()];
        want.extend((0..live).map(|j| format!("live-{j}").into_bytes()));
        let what = format!("{name}, flushed {flushed}, long {long}, cache {cache}");
        let k = key(1);
        let mut got: Vec<Vec<u8>> = Vec::new();
        read(&r, &k, &mut |v| {
            if got.is_empty() {
                assert!(w.put(&k, b"put since").unwrap());
            }
            got.push(v.to_vec());
        });
        assert_eq!(got, want, "{what}: the values before the put");
        assert_eq!(
            handle_values(&r, &k),
            [b"put since"],
            "{what}: and after it"
        );
        drop((r, w, db));
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// What a read of one key answers.
#[derive(Clone, Debug, PartialEq)]
enum Answer {
    Values(Vec<Vec<u8>>),
    Count(u64),
}

/// The reads of a key a handle has, each answering all it read of the key:
/// the nested ones the outer read's answer and the inner's.
type KeyRead = fn(&supdb::Reader, &[u8]) -> Vec<Answer>;

/// A write of a key by a handle.
type KeyWrite = fn(&supdb::Reader, &[u8]) -> supdb::Result<bool>;

/// The values of `k` in what `scan` hands its callback.
fn scanned(k: &[u8], scan: impl FnOnce(&mut dyn FnMut(&[u8], &[u8]))) -> Answer {
    let mut got = Vec::new();
    scan(&mut |key, v| {
        if key == k {
            got.push(v.to_vec());
        }
    });
    Answer::Values(got)
}

fn scan_one(r: &supdb::Reader, k: &[u8]) -> Answer {
    scanned(k, |f| {
        r.scan(k, 1, kv(f)).unwrap();
    })
}

/// `outer` with `inner` run inside its callback at each value.
fn nested(
    outer: impl FnOnce(&mut dyn FnMut(&[u8])),
    mut inner: impl FnMut() -> Answer,
) -> Vec<Answer> {
    let (mut got, mut within) = (Vec::new(), Vec::new());
    outer(&mut |v| {
        got.push(v.to_vec());
        within.push(inner());
    });
    within.push(Answer::Values(got));
    within
}

/// The values of `k` in a scan from it on, which begins at the key after
/// where `k` has none.
fn scan_key(r: &supdb::Reader, k: &[u8], f: &mut dyn FnMut(&[u8])) {
    r.scan(
        k,
        1,
        kv(&mut |key, v| {
            if key == k {
                f(v)
            }
        }),
    )
    .unwrap();
}

const KEY_READS: &[(&str, KeyRead)] = &[
    ("read_all", |r, k| vec![Answer::Values(handle_values(r, k))]),
    ("count", |r, k| vec![Answer::Count(r.count(k).unwrap())]),
    ("cursor", |r, k| {
        let mut c = r.cursor(k, 1);
        let mut got = Vec::new();
        while let Some((key, v)) = c.next_value().unwrap() {
            if key == k {
                got.push(v.to_vec());
            }
        }
        vec![Answer::Values(got)]
    }),
    ("scan_page", |r, k| {
        vec![scanned(k, |f| {
            r.scan_page(k, 1, kv(f)).unwrap();
        })]
    }),
    ("scan", |r, k| vec![scan_one(r, k)]),
    ("scan of many", |r, k| {
        vec![scanned(k, |f| {
            r.scan(b"", usize::MAX, kv(f)).unwrap();
        })]
    }),
    ("scan_range", |r, k| {
        let to = [k, b"\0"].concat();
        vec![scanned(k, |f| {
            r.scan_range(k, &to, usize::MAX, kv(f)).unwrap();
        })]
    }),
    ("scan_prefix", |r, k| {
        vec![scanned(k, |f| {
            r.scan_prefix(k, usize::MAX, kv(f)).unwrap();
        })]
    }),
    // Each read of a snapshot answers one state; that they are all of one
    // moment is `tests/share.rs`'s to hold.
    ("snapshot", |r, k| {
        r.snapshot();
        let got = vec![
            Answer::Values(handle_values(r, k)),
            Answer::Count(r.count(k).unwrap()),
            scan_one(r, k),
        ];
        r.release();
        got
    }),
    ("scan in a read_all", |r, k| {
        nested(
            |f| {
                r.read_all(k, vf(f)).unwrap();
            },
            || scan_one(r, k),
        )
    }),
    ("read_all in a scan", |r, k| {
        nested(
            |f| {
                scan_key(r, k, f);
            },
            || Answer::Values(handle_values(r, k)),
        )
    }),
    ("scan in a scan", |r, k| {
        nested(
            |f| {
                scan_key(r, k, f);
            },
            || scan_one(r, k),
        )
    }),
];

/// Every read of a key over a shared live table answers one state the key
/// had between the read's start and its end, while a handle puts, appends,
/// deletes and appends to it: never a mix of two. The key has a value below
/// the live table and one or twelve in it, below in a segment, in a
/// partition or in one that has form files, and in the last round the
/// writer's flushes freeze, seal and merge the table under the reads.
#[test]
fn every_read_of_a_key_written_meanwhile_answers_one_state_it_had() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    const KEYS: usize = 40;
    let _w = Watchdog::arm_for(100, "the reads beside a key's writer never ended");
    let key = |i: usize| format!("key-{i:03}").into_bytes();
    for (below, live, landing) in [
        ("segment", 1, false),
        ("segment", 12, false),
        ("partition", 1, false),
        ("partition", 12, false),
        ("forms", 1, false),
        ("forms", 12, false),
        ("segment", 1, true),
        ("segment", 12, true),
    ] {
        for &(name, read) in KEY_READS {
            let what = format!("{name}, {below}, {live} live, landing {landing}");
            let d = scratch("onestate");
            let mut db = Db::create(
                &d,
                Options {
                    zpages: if below == "forms" {
                        supdb::ZPages::Always
                    } else {
                        supdb::ZPages::Off
                    },
                    zpages_min_bytes: 0,
                    ..options(16 << 20)
                },
            )
            .unwrap();
            for i in 0..KEYS {
                db.append(&key(i), b"base");
            }
            db.commit().unwrap();
            db.seal().unwrap();
            if below != "segment" {
                db.flush().unwrap();
                db.settle().unwrap();
            }
            let w = db.writer().unwrap();
            for i in 0..KEYS {
                for j in 0..live {
                    assert!(w.append(&key(i), &[b'l', j]).unwrap(), "{what}: room");
                }
            }
            db.commit().unwrap();
            let v = |s: &[u8]| s.to_vec();
            let mut first = vec![v(b"base")];
            first.extend((0..live).map(|j| vec![b'l', j]));
            let states = [
                first,
                vec![v(b"p")],
                vec![v(b"p"), v(b"x")],
                vec![],
                vec![v(b"y")],
            ];
            // The key all are at, how many have come to it, and the writes
            // of it begun and made.
            let (at, come) = (AtomicUsize::new(0), AtomicUsize::new(0));
            let (began, made) = (AtomicUsize::new(0), AtomicUsize::new(0));
            let over = AtomicBool::new(false);
            let readers: Vec<_> = (0..2).map(|_| db.reader().unwrap()).collect();
            let wrong = Mutex::new(Vec::new());
            std::thread::scope(|s| {
                let (at, come, began, made) = (&at, &come, &began, &made);
                let (states, wrong, over, key) = (&states, &wrong, &over, &key);
                for r in readers {
                    s.spawn(move || {
                        for i in 0..KEYS {
                            let k = key(i);
                            while at.load(SeqCst) < i {
                                std::thread::yield_now();
                            }
                            come.fetch_add(1, SeqCst);
                            loop {
                                let from = made.load(SeqCst);
                                let got = read(&r, &k);
                                let to = began.load(SeqCst);
                                for a in got {
                                    let had = states[from..=to].iter().any(|s| match &a {
                                        Answer::Values(v) => v == s,
                                        Answer::Count(n) => *n == s.len() as u64,
                                    });
                                    if !had {
                                        wrong.lock().unwrap().push((name, i, from, to, a));
                                    }
                                }
                                if from == states.len() - 1 {
                                    break;
                                }
                            }
                            come.fetch_add(1, SeqCst);
                        }
                    });
                }
                s.spawn(move || {
                    let _over = OnDrop(|| over.store(true, SeqCst));
                    let writes: [KeyWrite; 4] = [
                        |w, k| w.put(k, b"p"),
                        |w, k| w.append(k, b"x"),
                        |w, k| w.delete(k),
                        |w, k| w.append(k, b"y"),
                    ];
                    for i in 0..KEYS {
                        while come.load(SeqCst) < 4 * i + 2 {
                            std::thread::yield_now();
                        }
                        for (n, write) in writes.iter().enumerate() {
                            began.store(n + 1, SeqCst);
                            // A table frozen or full takes none until the
                            // writer's commit.
                            while !write(&w, &key(i)).unwrap() {
                                std::thread::yield_now();
                            }
                            made.store(n + 1, SeqCst);
                        }
                        while come.load(SeqCst) < 4 * i + 4 {
                            std::thread::yield_now();
                        }
                        began.store(0, SeqCst);
                        made.store(0, SeqCst);
                        at.store(i + 1, SeqCst);
                    }
                });
                while !over.load(SeqCst) {
                    if landing {
                        db.flush().unwrap();
                    }
                    db.commit().unwrap();
                    // And the reads of the writer's transaction.
                    let i = at.load(SeqCst);
                    if i == KEYS {
                        continue;
                    }
                    let (k, from) = (key(i), made.load(SeqCst));
                    let t = db.begin();
                    let mut got = Vec::new();
                    t.read_all(&k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
                    let n = t.count(&k).unwrap();
                    drop(t);
                    let to = began.load(SeqCst);
                    // The key's writes stand while a reader is at it.
                    if come.load(SeqCst) < 4 * i + 4
                        && !(states[from..=to].contains(&got)
                            && states[from..=to].iter().any(|s| s.len() as u64 == n))
                    {
                        let a = Answer::Values(got);
                        wrong
                            .lock()
                            .unwrap()
                            .push(("a transaction", i, from, to, a));
                    }
                    std::thread::yield_now();
                }
            });
            let wrong = wrong.into_inner().unwrap();
            assert!(
                wrong.is_empty(),
                "{what}: {} answers of no state the key had, the first by, at key, writes made \
                 and begun {:?}",
                wrong.len(),
                wrong[0]
            );
            drop(db);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// A read-modify-write whose key lies in a sealed segment and the live
/// table is made over all it hands its closure: an append of the very value
/// that is the key's newest, between its read and its put, leaves the newest
/// value as it was, and the closure is given the append with the rest.
#[test]
fn an_append_of_the_newest_value_between_an_rmws_read_and_its_put_is_given_too() {
    let _w = Watchdog::arm("the held rmw test waited a minute");
    let d = scratch("rmwsame");
    let mut db = Db::create(&d, options(64 << 20)).unwrap();
    db.put(b"k", b"below");
    db.commit().unwrap();
    db.seal().unwrap();
    let (a, b) = (db.reader().unwrap(), db.reader().unwrap());
    assert!(b.append(b"k", b"same").unwrap());
    b.hold_rmw_reads(true);
    let got = std::thread::scope(|s| {
        let h = s.spawn(move || {
            let mut got = Vec::new();
            assert!(a
                .rmw(b"k", b"rmw", vf(&mut |x| got.push(x.to_vec())))
                .unwrap());
            got
        });
        wait_for("the rmw held past its read", || b.cond_insert_held());
        assert!(b.append(b"k", b"same").unwrap());
        b.hold_rmw_reads(false);
        h.join().unwrap()
    });
    assert_eq!(
        got,
        [b"below".to_vec(), b"same".to_vec(), b"same".to_vec()],
        "every value the put replaced"
    );
    assert_eq!(handle_values(&b, b"k"), [b"rmw"]);
    drop((b, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// Handles on four threads increment three hot keys, each read and then
/// put back one more on condition (`Reader::put_if`), a refused put tried
/// again from a fresh read, under a table small enough to freeze many
/// times over, so each key stands now below the live table and now in it,
/// and each fresh table's first write of it is an insert the threads race
/// for. Every increment lands: each key reads the number of them, on the
/// handles, the writer, and after a flush and a reopen; puts were refused
/// on the way, and the writer's own conditional puts beside them land too.
#[test]
fn threads_incrementing_hot_keys_on_condition_lose_no_update() {
    const THREADS: usize = 4;
    const HOT: usize = 3;
    const EACH: usize = 2500;
    let _w = Watchdog::arm("the conditional writes' test waited a minute");
    let d = scratch("putif-hot");
    let mut db = Db::create(&d, options(32 << 10)).unwrap();
    let hot = |k: usize| format!("hot-{k}").into_bytes();
    for k in 0..HOT {
        assert!(
            db.put_if(&hot(k), None, b"0").unwrap(),
            "a key with no value is expected as none"
        );
    }
    // Ballast, so a table fills and freezes between the increments.
    for i in 0..400 {
        db.put(&own_key(9, i), &[b'b'; 100]);
    }
    db.commit().unwrap();
    let handles: Vec<supdb::Reader> = (0..THREADS).map(|_| db.reader().unwrap()).collect();
    let seals0 = db.seal_waits().joins;
    let db = Mutex::new(db);
    let go = std::sync::Barrier::new(THREADS + 1);
    let (refused, lost) = std::thread::scope(|s| {
        let threads: Vec<_> = handles
            .into_iter()
            .enumerate()
            .map(|(t, r)| {
                let (db, go) = (&db, &go);
                s.spawn(move || {
                    go.wait();
                    let mut refused = 0u64;
                    for i in 0..EACH {
                        for k in 0..HOT {
                            let key = hot(k);
                            loop {
                                let cur = handle_values(&r, &key);
                                assert_eq!(cur.len(), 1, "one value: {cur:?}");
                                let n: u64 = std::str::from_utf8(&cur[0]).unwrap().parse().unwrap();
                                let next = (n + 1).to_string();
                                // The window between the read and the put
                                // given to the other threads, so that they
                                // race in it however the machine runs them.
                                std::thread::yield_now();
                                match r.put_if(&key, Some(&cur[0]), next.as_bytes()).unwrap() {
                                    supdb::CondWrite::Applied => break,
                                    supdb::CondWrite::Refused => refused += 1,
                                    supdb::CondWrite::Full => db.lock().unwrap().commit().unwrap(),
                                }
                            }
                            // Ballast of this thread's own between them.
                            if i % 4 == 0 {
                                write(db, || r.put(&own_key(t, i * HOT + k), &[b'o'; 100]));
                            }
                        }
                    }
                    (refused, r.stats().cond_again)
                })
            })
            .collect();
        // The writer increments beside them, through its own put_if.
        go.wait();
        let mut writer_refused = 0u64;
        for _ in 0..200 {
            let mut db = db.lock().unwrap();
            loop {
                let cur = values(&db, &hot(0));
                let n: u64 = std::str::from_utf8(&cur[0]).unwrap().parse().unwrap();
                if db
                    .put_if(&hot(0), Some(&cur[0]), (n + 1).to_string().as_bytes())
                    .unwrap()
                {
                    break;
                }
                writer_refused += 1;
            }
            db.commit().unwrap();
        }
        let mut sum = (writer_refused, 0u64);
        for h in threads {
            let (r, l) = h.join().unwrap();
            sum.0 += r;
            sum.1 += l;
        }
        sum
    });
    let mut db = db.into_inner().unwrap();
    let want = |k: usize| {
        (THREADS * EACH + if k == 0 { 200 } else { 0 })
            .to_string()
            .into_bytes()
    };
    for k in 0..HOT {
        assert_eq!(
            values(&db, &hot(k)),
            vec![want(k)],
            "hot key {k}: every increment landed"
        );
    }
    assert!(
        refused > 0,
        "the threads met each other's writes: no put was refused"
    );
    // The seals land on the segment work's thread, some still in flight as
    // the writes end: counted once they have.
    db.settle().unwrap();
    assert!(
        db.seal_waits().joins > seals0 + 3,
        "the table froze between the increments"
    );
    eprintln!("refused {refused}, inserts that lost their slot {lost}");
    db.flush().unwrap();
    for k in 0..HOT {
        assert_eq!(
            values(&db, &hot(k)),
            vec![want(k)],
            "hot key {k} after the flush"
        );
    }
    drop(db);
    let db = Db::open(&d, options(32 << 10)).unwrap();
    for k in 0..HOT {
        assert_eq!(values(&db, &hot(k)), vec![want(k)], "hot key {k} reopened");
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle's conditional write checks the key's newest value wherever it
/// lies: the last of several values a key appended, in the live table and
/// below it, and none for a key nowhere or deleted. Each refused write
/// leaves the key's values as they were.
#[test]
fn a_handles_conditional_write_checks_the_newest_value_wherever_it_lies() {
    let d = scratch("putif-newest");
    let mut db = Db::create(&d, options(64 << 20)).unwrap();
    db.append(b"below", b"x");
    db.append(b"below", b"y");
    db.commit().unwrap();
    db.flush().unwrap();
    let r = db.reader().unwrap();
    assert!(r.put(b"live", b"p").unwrap());
    assert!(r.append(b"live", b"q").unwrap());
    use supdb::CondWrite::{Applied, Refused};
    let cases: [(&[u8], &[u8], &[u8]); 2] = [(b"below", b"x", b"y"), (b"live", b"p", b"q")];
    for (key, older, newest) in cases {
        let what = String::from_utf8_lossy(key);
        let was = handle_values(&r, key);
        assert_eq!(
            r.put_if(key, Some(older), b"z").unwrap(),
            Refused,
            "{what}: an older value"
        );
        assert_eq!(
            r.put_if(key, None, b"z").unwrap(),
            Refused,
            "{what}: a key with values"
        );
        assert_eq!(
            r.delete_if(key, Some(older)).unwrap(),
            Refused,
            "{what}: a delete of an older value"
        );
        assert_eq!(handle_values(&r, key), was, "{what}: refused, unchanged");
        assert_eq!(
            r.put_if(key, Some(newest), b"z").unwrap(),
            Applied,
            "{what}: the newest"
        );
        assert_eq!(handle_values(&r, key), vec![b"z".to_vec()], "{what}");
        assert_eq!(
            r.delete_if(key, Some(b"z")).unwrap(),
            Applied,
            "{what}: a delete as read"
        );
        assert_eq!(
            r.put_if(key, Some(b"z"), b"w").unwrap(),
            Refused,
            "{what}: deleted, it holds none"
        );
        assert_eq!(
            r.put_if(key, None, b"w").unwrap(),
            Applied,
            "{what}: deleted, expected as none"
        );
        assert_eq!(handle_values(&r, key), vec![b"w".to_vec()], "{what}");
    }
    assert_eq!(
        r.put_if(b"nowhere", Some(b"x"), b"1").unwrap(),
        Refused,
        "a key nowhere holds none"
    );
    assert_eq!(handle_values(&r, b"nowhere"), Vec::<Vec<u8>>::new());
    assert_eq!(r.put_if(b"nowhere", None, b"1").unwrap(), Applied);
    drop(r);
    db.flush().unwrap();
    for key in [b"below".as_slice(), b"live"] {
        assert_eq!(values(&db, key), vec![b"w".to_vec()]);
    }
    assert_eq!(values(&db, b"nowhere"), vec![b"1".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle's read-modify-write of a key a full live table lacks reads it
/// and writes nothing: `false`, its callback not called, the key as it
/// was, and after the commit that freezes the table the same call reads
/// the key and replaces it. A key below the table and one nowhere alike.
#[test]
fn a_handles_rmw_of_a_key_a_full_table_lacks_writes_nothing_and_says_so() {
    let d = scratch("rmw-full");
    let mut db = Db::create(&d, options(32 << 10)).unwrap();
    db.put(b"below", b"was");
    db.commit().unwrap();
    db.flush().unwrap();
    let r = db.reader().unwrap();
    for (key, was) in [
        (b"below".as_slice(), Some(b"was".to_vec())),
        (b"nowhere", None),
    ] {
        let what = String::from_utf8_lossy(key);
        let mut i = 0;
        while r.put(&own_key(0, i), &[b'f'; 100]).unwrap() {
            i += 1;
        }
        let mut got = Vec::new();
        assert!(
            !r.rmw(key, b"new", vf(&mut |v| got.push(v.to_vec())))
                .unwrap(),
            "{what}: the full table refuses"
        );
        assert!(got.is_empty(), "{what}: nothing handed over: {got:?}");
        assert_eq!(
            handle_values(&r, key),
            was.iter().cloned().collect::<Vec<_>>(),
            "{what}: as it was"
        );
        db.commit().unwrap();
        assert!(
            r.rmw(key, b"new", vf(&mut |v| got.push(v.to_vec())))
                .unwrap(),
            "{what}: the next table takes it"
        );
        assert_eq!(got, was.iter().cloned().collect::<Vec<_>>(), "{what}");
        assert_eq!(handle_values(&r, key), vec![b"new".to_vec()], "{what}");
    }
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The writer's own write into a shared live table the handles filled is
/// made in the next table, a conditional one and a plain one alike, and
/// one of a value larger than a table's cap as well: a table takes a write
/// of any length while its values stand below the cap, and one that takes
/// it past the cap refuses the handles' next writes until the writer's
/// commit freezes it.
#[test]
fn the_writers_write_a_full_table_refuses_lands_in_the_next() {
    let _w = Watchdog::arm("the full table's test waited a minute");
    let d = scratch("own-full");
    let mut db = Db::create(&d, options(32 << 10)).unwrap();
    let r = db.reader().unwrap();
    let fill = |r: &supdb::Reader| {
        let mut i = 0;
        while r.put(&own_key(0, i), &[b'f'; 100]).unwrap() {
            i += 1;
        }
        assert!(i > 10, "the handle filled the table with {i} puts");
    };
    let huge = vec![b'h'; 256 << 10];
    let seals0 = db.seal_waits().joins;
    for (n, (key, value)) in [(b"cond", b"1".as_slice()), (b"huge", &huge)]
        .into_iter()
        .enumerate()
    {
        fill(&r);
        assert!(
            db.put_if(key, None, value).unwrap(),
            "made in the next table"
        );
        assert_eq!(
            r.put(b"between", b"1").unwrap(),
            n == 0,
            "the next table full only where the value took it past its cap"
        );
        db.commit().unwrap();
        fill(&r);
        db.put(&[key.as_slice(), b"-plain"].concat(), value);
        db.commit().unwrap();
        db.settle().unwrap();
        assert!(
            db.seal_waits().joins >= seals0 + 2 * (n as u64 + 1),
            "each write found the table full and sealed it"
        );
    }
    // The last value took its table past the cap too: the commit after the
    // refusal freezes it, and the handle writes the next.
    assert!(
        !r.put(b"after", b"1").unwrap(),
        "the last table past its cap"
    );
    db.commit().unwrap();
    assert!(r.put(b"after", b"1").unwrap(), "the handle writes the next");
    drop(r);
    db.flush().unwrap();
    assert_eq!(values(&db, b"cond"), vec![b"1".to_vec()]);
    assert_eq!(values(&db, b"cond-plain"), vec![b"1".to_vec()]);
    assert_eq!(values(&db, b"huge"), vec![huge.clone()]);
    assert_eq!(values(&db, b"huge-plain"), vec![huge]);
    assert_eq!(values(&db, b"after"), vec![b"1".to_vec()]);
    assert_eq!(values(&db, b"between"), vec![b"1".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The writer's own write into a shared live table lands however many
/// fresh tables the handles fill before it: held past each seal it makes
/// for room (`Reader::hold_own_seals`) while a handle fills the fresh
/// table, the write finds three tables full in a row and is made in the
/// fourth, a plain one and a conditional one alike. A bound on the tables
/// asked dropped the write, or answered it as larger than a table, where
/// the handles filled each fresh table before the writer asked it.
#[test]
fn the_writers_write_lands_however_many_tables_the_handles_fill_first() {
    let _w = Watchdog::arm("the refilled tables' test waited a minute");
    let d = scratch("own-refill");
    let mut db = Db::create(&d, options(32 << 10)).unwrap();
    let fill = |r: &supdb::Reader, round: usize| {
        let mut i = 0;
        while r.put(&own_key(round, i), &[b'f'; 100]).unwrap() {
            i += 1;
        }
        assert!(i > 10, "table {round}: the handle filled it with {i} puts");
    };
    // The fresh tables the handle fills past the writer's seals, beside
    // the one it filled before the write: three full in a row.
    const REFILLS: usize = 2;
    let mut r = db.reader().unwrap();
    for (n, key) in [b"plain".as_slice(), b"cond"].into_iter().enumerate() {
        let base = n * (REFILLS + 1);
        fill(&r, base);
        let seals0 = db.seal_waits().joins;
        r.hold_own_seals(true);
        let done = std::sync::atomic::AtomicBool::new(false);
        let (back, holds) = std::thread::scope(|s| {
            let done = &done;
            let filler = s.spawn(move || {
                // The writer let go however this thread ends.
                let go = OnDrop(|| {
                    r.hold_own_seals(false);
                    r.release_own_seal();
                });
                let mut holds = 0;
                'refill: for k in 1..=REFILLS {
                    while !r.own_seal_held() {
                        if done.load(std::sync::atomic::Ordering::Acquire) {
                            break 'refill;
                        }
                        std::thread::yield_now();
                    }
                    holds += 1;
                    fill(&r, base + k);
                    if k == REFILLS {
                        r.hold_own_seals(false);
                    }
                    r.release_own_seal();
                }
                drop(go);
                (r, holds)
            });
            {
                // The filler let go however the write ends.
                let _done = OnDrop(|| done.store(true, std::sync::atomic::Ordering::Release));
                if n == 0 {
                    db.put(key, b"1");
                } else {
                    assert!(
                        db.put_if(key, None, b"1").unwrap(),
                        "the conditional write was made"
                    );
                }
            }
            filler.join().unwrap()
        });
        r = back;
        assert_eq!(
            holds, REFILLS,
            "{n}: the writer's write held past a seal for each table refilled"
        );
        db.commit().unwrap();
        db.settle().unwrap();
        assert!(
            db.seal_waits().joins > seals0 + REFILLS as u64,
            "{n}: the write sealed each table it found full"
        );
        assert_eq!(handle_values(&r, key), vec![b"1".to_vec()], "{n}");
    }
    drop(r);
    db.flush().unwrap();
    assert_eq!(values(&db, b"plain"), vec![b"1".to_vec()]);
    assert_eq!(values(&db, b"cond"), vec![b"1".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Two handles' conditional puts of a key the live table lacks, each
/// having read it below the table as the value both expect: the one held
/// between its read and its insert (`Reader::hold_cond_inserts`) finds the
/// other's insert in the slot it read vacant, probes again, finds the key
/// in the table with the other's value, and is refused; the key holds the
/// other's value alone, and a delete made on condition the same way is
/// refused as well.
#[test]
fn a_conditional_insert_that_loses_its_slot_is_checked_again() {
    let _w = Watchdog::arm("the lost insert's test waited a minute");
    let d = scratch("putif-lost");
    let mut db = Db::create(&d, options(64 << 20)).unwrap();
    db.put(b"seen", b"below");
    db.commit().unwrap();
    db.flush().unwrap();
    let (mut a, b) = (db.reader().unwrap(), db.reader().unwrap());
    for (what, delete) in [("put", false), ("delete", true)] {
        let key: &'static [u8] = if delete { b"seen" } else { b"fresh" };
        let expect: Option<&'static [u8]> = if delete { Some(b"below") } else { None };
        b.hold_cond_inserts(true);
        let (held, back) = std::thread::scope(|s| {
            let h = s.spawn(move || {
                let r = if delete {
                    a.delete_if(key, expect).unwrap()
                } else {
                    a.put_if(key, expect, b"from a").unwrap()
                };
                (r, a)
            });
            wait_for("the first's insert held", || b.cond_insert_held());
            assert_eq!(
                b.put_if(key, expect, b"from b").unwrap(),
                supdb::CondWrite::Applied,
                "{what}: the other's write made while the first is held"
            );
            b.hold_cond_inserts(false);
            h.join().unwrap()
        });
        a = back;
        assert_eq!(
            held,
            supdb::CondWrite::Refused,
            "{what}: checked again and refused"
        );
        assert_eq!(
            a.stats().cond_again,
            if delete { 2 } else { 1 },
            "{what}: the insert lost its slot"
        );
        assert_eq!(
            handle_values(&a, key),
            vec![b"from b".to_vec()],
            "{what}: the other's value alone"
        );
    }
    drop((a, b));
    db.flush().unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store opened without the option refuses a handle's write, and one
/// with it refuses a handle that holds a snapshot, whose reads would not
/// see what it wrote.
#[test]
fn a_handle_writes_only_where_the_store_shares_its_table() {
    let d = scratch("refused");
    let db = Db::create(
        &d,
        Options {
            sync: SyncPolicy::Explicit,
            ..common::options()
        },
    )
    .unwrap();
    let r = db.reader().unwrap();
    let e = r.put(b"k", b"v").unwrap_err().to_string();
    assert!(e.contains("Atomicity::Write"), "what is missing: {e}");
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
    let d = scratch("snapshot");
    let db = Db::create(&d, options(256 << 10)).unwrap();
    let r = db.reader().unwrap();
    r.snapshot();
    assert!(r.put(b"k", b"v").is_err());
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// How the store a handle writes to ends.
#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    Close,
    /// With nothing written, so that the close freezes nothing.
    CloseEmpty,
    Drop,
    /// By a drop, a cursor of the writing handle standing.
    DropUnderCursor,
    /// By a drop, or a close, inside the handle's own read-modify-write: the
    /// one waits for nobody, and the other, whose freeze would wait for the
    /// write it is asked inside, is refused.
    DropInRmw,
    CloseInRmw,
    /// The writes made while the close stands past its last freeze.
    Closing,
    /// By a crash's stand-in, which keeps nothing.
    Crash,
}

/// Every write through `r`, whose store has ended, is refused by words that
/// name the end: `true` would answer for a write nothing is left to keep,
/// and `false` for one a commit to come makes room for.
fn writes_refused(r: &supdb::Reader, what: &str) {
    let said = |op: &str, e: Option<supdb::Error>| {
        let e = e.unwrap_or_else(|| panic!("{what}: {op} was taken or asked for again"));
        assert_eq!(e.kind(), supdb::ErrorKind::Refused, "{what}: {op}: {e}");
        assert!(e.to_string().contains("closed"), "{what}: {op}: {e}");
    };
    said("put", r.put(b"k", b"v").err());
    said("append", r.append(b"k", b"v").err());
    said("delete", r.delete(b"a").err());
    said("put_if", r.put_if(b"a", Some(b"1"), b"2").err());
    said("put_if of no value", r.put_if(b"k", None, b"2").err());
    said("delete_if", r.delete_if(b"a", Some(b"1")).err());
    said("rmw", r.rmw(b"a", b"2", |_| {}).err());
}

/// A write through a handle that outlives its store is refused, however
/// the store ended, and the handle's reads go on.
#[test]
fn a_write_through_a_handle_whose_store_has_ended_is_refused() {
    let _w = Watchdog::arm_for(20, "a store's end beside a handle never ended");
    for end in [
        End::Close,
        End::CloseEmpty,
        End::Drop,
        End::DropUnderCursor,
        End::DropInRmw,
        End::CloseInRmw,
        End::Closing,
        End::Crash,
    ] {
        let what = format!("{end:?}");
        let d = scratch(&format!("ended-{what}"));
        let db = Db::create(&d, options(256 << 10)).unwrap();
        let r = db.reader().unwrap();
        if end != End::CloseEmpty {
            assert!(r.put(b"a", b"1").unwrap());
        }
        match end {
            End::Close | End::CloseEmpty => db.close().unwrap(),
            End::Drop => drop(db),
            End::Crash => db.crash(),
            End::DropUnderCursor => {
                let c = r.cursor(b"", 10);
                drop(db);
                writes_refused(&r, "under the cursor");
                drop(c);
            }
            End::DropInRmw => {
                let mut db = Some(db);
                assert!(r.rmw(b"a", b"1", |_| drop(db.take())).unwrap());
                assert!(db.is_none(), "the closure ran");
            }
            End::CloseInRmw => {
                let mut db = Some(db);
                let done = r.rmw(b"a", b"1", |_| db.take().unwrap().close().unwrap());
                assert!(done.unwrap());
                assert!(db.is_none(), "the closure ran");
            }
            End::Closing => {
                let look = db.reader().unwrap();
                look.hold_drain_ask(true);
                std::thread::scope(|s| {
                    let go = OnDrop(|| {
                        look.hold_drain_ask(false);
                        look.release_drain_ask();
                    });
                    let closing = s.spawn(move || db.close());
                    wait_for("the close to stand past its freeze", || {
                        look.drain_ask_held()
                    });
                    writes_refused(&r, &what);
                    drop(go);
                    closing.join().unwrap().unwrap();
                });
            }
        }
        writes_refused(&r, &what);
        let kept: Vec<Vec<u8>> = match end {
            End::CloseEmpty => Vec::new(),
            _ => vec![b"1".to_vec()],
        };
        assert_eq!(handle_values(&r, b"a"), kept, "{what}: the handle's read");
        assert!(handle_values(&r, b"k").is_empty(), "{what}");
        drop(r);
        if matches!(end, End::Close | End::Closing | End::CloseInRmw) {
            let db = Db::open(&d, options(256 << 10)).unwrap();
            assert_eq!(values(&db, b"a"), kept, "{what}: reopened");
            assert!(values(&db, b"k").is_empty(), "{what}: reopened");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// And where the live table at the end is the one writer's, which answers a
/// handle's write by asking for a commit (`Atomicity::Write`).
#[test]
fn a_write_past_the_end_of_a_store_that_shares_on_demand_is_refused() {
    for end in [End::Close, End::Drop, End::Crash] {
        let d = scratch(&format!("ended-asks-{end:?}"));
        let mut db = Db::create(
            &d,
            Options {
                shared_writers: false,
                ..options(256 << 10)
            },
        )
        .unwrap();
        db.put(b"a", b"1");
        db.commit().unwrap();
        let r = db.reader().unwrap();
        match end {
            End::Close => db.close().unwrap(),
            End::Crash => db.crash(),
            _ => drop(db),
        }
        writes_refused(&r, &format!("{end:?}"));
        assert_eq!(handle_values(&r, b"a"), [b"1".to_vec()]);
        drop(r);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A handle that wrote the shared table and then holds a snapshot keeps no
/// freeze waiting: the writer's flush returns while the snapshot is held.
#[test]
fn a_snapshot_held_by_a_handle_that_wrote_keeps_no_freeze_waiting() {
    let d = scratch("wrote-then-snapshot");
    let mut db = Db::create(&d, options(256 << 10)).unwrap();
    let r = db.reader().unwrap();
    r.put(b"k", b"v").unwrap();
    r.snapshot();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        s.spawn(|| {
            db.put(b"w", b"x");
            let flushed = db.flush();
            let _ = tx.send(flushed.is_ok());
        });
        let answered = rx.recv_timeout(std::time::Duration::from_secs(20));
        // Let the writer go whatever it was doing, so the scope ends.
        r.release();
        assert_eq!(
            answered,
            Ok(true),
            "the writer's flush beside a snapshot held by a handle that wrote"
        );
    });
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// How a handle comes to write inside an operation of its own that began
/// under a snapshot it has let go since.
#[derive(Clone, Copy, Debug)]
enum LetGo {
    CursorPut,
    CursorRmw,
    CursorDirty,
    ScanPut,
}

/// A snapshot is its handle's and no thread's: one taken on this thread is
/// let go on another, or goes with its handle there.
#[test]
fn a_snapshot_is_let_go_and_dropped_on_another_thread() {
    let d = scratch("snapshot-moves");
    let mut db = Db::create(&d, common::options()).unwrap();
    for drops in [false, true] {
        db.put(b"k", b"0");
        db.commit().unwrap();
        let r = db.reader().unwrap();
        r.snapshot();
        db.put(b"k", b"1");
        db.commit().unwrap();
        db.flush().unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                let r = r;
                assert_eq!(values(&r, b"k"), vec![b"0".to_vec()], "{drops}");
                if !drops {
                    r.release();
                    assert_eq!(values(&r, b"k"), vec![b"1".to_vec()]);
                }
            });
        });
        db.put(b"k", b"2");
        db.flush().unwrap();
        assert_eq!(values(&db, b"k"), vec![b"2".to_vec()]);
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A freeze waits out a write made inside an operation that began under a
/// snapshot, once the snapshot has been let go there: the slot's pin is the
/// snapshot's still, and the write is in flight all the same. The write is
/// held past its read of whether the table is closed, a flush freezes the
/// table meanwhile, and the write is in what the flush made durable.
#[test]
fn a_freeze_waits_out_a_write_made_past_a_snapshot_let_go_inside_an_operation() {
    let _w = Watchdog::arm_for(20, "a freeze beside a let-go snapshot's write never ended");
    for how in [
        LetGo::CursorPut,
        LetGo::CursorRmw,
        LetGo::CursorDirty,
        LetGo::ScanPut,
    ] {
        let d = scratch(&format!("let-go-{how:?}"));
        let mut db = Db::create(&d, options(256 << 10)).unwrap();
        db.put(b"before", b"0");
        db.flush().unwrap();
        let r = db.reader().unwrap();
        assert!(r.put(b"a", b"0").unwrap());
        r.snapshot();
        // The table the snapshot closed replaced, and the key put in the one
        // the write goes to, for it to overwrite there.
        db.commit().unwrap();
        db.put(b"held", b"before");
        // The put is held by the store's seam and the rmw at its overwrite.
        let rmw = matches!(how, LetGo::CursorRmw);
        let gate = db.reader().unwrap();
        gate.hold_rewrites(rmw);
        db.hold_shared_writes(if rmw { 0 } else { HELD });
        std::thread::scope(|s| {
            let held = s.spawn(move || match how {
                LetGo::ScanPut => {
                    let mut ran = 0;
                    r.scan(b"", 1, |_, _| {
                        ran += 1;
                        r.release();
                        assert!(r.put(b"held", b"landed").unwrap());
                    })
                    .unwrap();
                    assert_eq!(ran, 1, "the scan's callback");
                }
                _ => {
                    let c = r.cursor(b"", usize::MAX);
                    match how {
                        LetGo::CursorDirty => r.set_isolation(supdb::Isolation::Dirty),
                        _ => r.release(),
                    }
                    let took = match how {
                        LetGo::CursorRmw => r.rmw(b"held", b"landed", |_| {}),
                        _ => r.put(b"held", b"landed"),
                    };
                    assert!(took.unwrap());
                    drop(c);
                }
            });
            while db.shared_writes_held() == 0 && !gate.rewrite_holding() {
                assert!(!held.is_finished(), "{how:?}: the write was not held");
                std::thread::yield_now();
            }
            flush_waits_for(&mut db, gate, &format!("the held write, {how:?}"), |gate| {
                gate.release_shared_writes();
                gate.hold_rewrites(false);
            });
            held.join().unwrap();
        });
        db.hold_shared_writes(0);
        db.flush().unwrap();
        db.settle().unwrap();
        assert_eq!(values(&db, b"held"), vec![b"landed".to_vec()], "{how:?}");
        db.close().unwrap();
        let db = Db::open(&d, options(256 << 10)).unwrap();
        assert_eq!(
            values(&db, b"held"),
            vec![b"landed".to_vec()],
            "{how:?}: after a reopen"
        );
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A read of a handle that has written keeps no freeze waiting: the
/// writer's flush returns while the handle's cursor stands and from inside
/// its scan's callback, on the handle's own thread, and the read goes on
/// over what it began on. What the handle writes meanwhile goes to the
/// table that is live, not the closed one its read holds, and its reads
/// begun after see it.
#[test]
fn a_standing_read_of_a_handle_that_wrote_keeps_no_freeze_waiting() {
    let _w = Watchdog::arm_for(20, "a freeze never ended on a read of its own thread");
    let d = scratch("standing-read");
    let mut db = Db::create(&d, options(256 << 10)).unwrap();
    let r = db.reader().unwrap();
    for k in [b"a", b"b", b"c"] {
        assert!(r.put(k, b"1").unwrap());
    }
    let mut c = r.cursor(b"", usize::MAX);
    assert_eq!(c.next_value().unwrap(), Some((&b"a"[..], &b"1"[..])));
    let put = |r: &supdb::Reader, k: &[u8], v: &[u8]| {
        assert!(r.put(k, v).unwrap(), "a put under a standing read");
        assert_eq!(handle_values(r, k), vec![v.to_vec()], "its own write");
    };
    for i in 0..3u8 {
        db.put(b"w", &[i]);
        db.flush().unwrap();
        // Every kind of write, each into the table that is live now.
        put(&r, b"d", &[i]);
        assert!(r.append(b"d", b"+").unwrap());
        assert_eq!(handle_values(&r, b"d"), vec![vec![i], b"+".to_vec()]);
        assert_eq!(
            r.put_if(b"d", Some(b"+"), &[i, i]).unwrap(),
            supdb::CondWrite::Applied
        );
        let mut seen = Vec::new();
        assert!(r.rmw(b"d", b"r", |v| seen.push(v.to_vec())).unwrap());
        assert_eq!(seen, vec![vec![i, i]]);
        assert_eq!(
            r.delete_if(b"d", Some(b"r")).unwrap(),
            supdb::CondWrite::Applied
        );
        assert!(r.delete(b"b").unwrap());
        assert!(handle_values(&r, b"d").is_empty());
    }
    // The cursor over the store as it began.
    let mut rest = Vec::new();
    while let Some((k, v)) = c.next_value().unwrap() {
        rest.push((k.to_vec(), v.to_vec()));
    }
    assert!(
        rest.ends_with(&[(b"c".to_vec(), b"1".to_vec())]),
        "the cursor's own walk: {rest:?}"
    );
    drop(c);
    let mut ran = 0;
    r.scan(b"", usize::MAX, |_, _| {
        ran += 1;
        db.put(b"w", b"inside");
        db.flush().unwrap();
        put(&r, b"in-scan", &[ran]);
    })
    .unwrap();
    assert!(ran >= 2, "the callback ran {ran} times");
    db.close().unwrap();
    let db = Db::open(&d, options(256 << 10)).unwrap();
    assert_eq!(values(&db, b"in-scan"), vec![vec![ran]]);
    assert!(values(&db, b"b").is_empty());
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// In a store that shares on demand, the remedy a refused put names works
/// under a standing cursor: the writer commits, which installs the shared
/// table, and the put made again finds it.
#[test]
fn a_put_refused_under_a_cursor_lands_once_the_writer_has_committed() {
    let _w = Watchdog::arm_for(20, "a put under a cursor never landed");
    let d = scratch("share-under-cursor");
    let mut db = Db::create(
        &d,
        Options {
            shared_writers: false,
            ..options(256 << 10)
        },
    )
    .unwrap();
    db.append(b"a", b"1");
    db.commit().unwrap();
    let r = db.reader().unwrap();
    let mut c = r.cursor(b"", usize::MAX);
    assert!(
        !r.put(b"k", b"v").unwrap(),
        "the premise: the live table is the one writer's"
    );
    db.commit().unwrap();
    assert!(r.put(b"k", b"v").unwrap(), "the put made again");
    assert_eq!(handle_values(&r, b"k"), vec![b"v".to_vec()]);
    assert_eq!(c.next_value().unwrap(), Some((&b"a"[..], &b"1"[..])));
    assert_eq!(c.next_value().unwrap(), None, "the cursor's own view");
    drop(c);
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A flush asked from inside a read-modify-write's closure, on the
/// closure's own thread, is made, and seals the put the closure runs past:
/// on the lean path, on the layered, and where the read was below the
/// table.
#[test]
fn a_flush_inside_an_rmws_closure_seals_its_put() {
    let _w = Watchdog::arm_for(
        20,
        "a flush inside an rmw's closure waited on its own write",
    );
    for (what, second) in [("lean", &b"bbbb"[..]), ("resized", b"longer")] {
        let d = scratch(&format!("rmw-flush-{what}"));
        let mut db = Db::create(&d, options(256 << 10)).unwrap();
        let r = db.reader().unwrap();
        assert!(r.put(b"k", b"aaaa").unwrap());
        for put in [second, b"last"] {
            let mut inside = 0;
            assert!(r
                .rmw(b"k", put, |_| {
                    inside += 1;
                    db.flush().unwrap();
                    assert_eq!(db.unsealed_keys(), 0, "{what}");
                })
                .unwrap());
            assert_eq!(inside, 1, "{what}");
            assert_eq!(handle_values(&r, b"k"), vec![put.to_vec()], "{what}");
        }
        db.close().unwrap();
        let db = Db::open(&d, options(256 << 10)).unwrap();
        assert_eq!(values(&db, b"k"), vec![b"last".to_vec()]);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A closure that panics inside another's, the panic caught there, leaves
/// both puts made and both keys free to the outer closure.
#[test]
fn a_panic_out_of_an_inner_rmw_leaves_both_puts_and_both_keys_free() {
    let _w = Watchdog::arm_for(20, "a write waited for its own thread's");
    let d = scratch("rmw-nested-panic");
    let mut db = Db::create(&d, options(256 << 10)).unwrap();
    let (a, b, c) = (
        db.reader().unwrap(),
        db.reader().unwrap(),
        db.reader().unwrap(),
    );
    assert!(a.put(b"outer", b"aaaa").unwrap());
    assert!(a.put(b"inner", b"bbbb").unwrap());
    assert!(a
        .rmw(b"outer", b"AAAA", |_| {
            let inner = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                b.rmw(b"inner", b"BBBB", |_| {
                    std::panic::resume_unwind(Box::new(()))
                })
            }));
            assert!(inner.is_err());
            assert_eq!(handle_values(&c, b"inner"), vec![b"BBBB".to_vec()]);
            assert_eq!(handle_values(&c, b"outer"), vec![b"AAAA".to_vec()]);
            assert!(c.put(b"inner", b"free").unwrap());
            assert!(c.append(b"outer", b"more").unwrap());
            db.flush().unwrap();
        })
        .unwrap());
    db.flush().unwrap();
    assert_eq!(
        values(&db, b"outer"),
        vec![b"AAAA".to_vec(), b"more".to_vec()]
    );
    assert_eq!(values(&db, b"inner"), vec![b"free".to_vec()]);
    drop((a, b, c, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A commit asked from inside a read-modify-write's closure, the table
/// full, freezes it with the put the closure runs behind, and a write the
/// full table refused lands there and then.
#[test]
fn a_commit_inside_an_rmws_closure_makes_room_in_a_full_table() {
    let d = scratch("rmw-commit");
    let mut db = Db::create(&d, options(64 << 10)).unwrap();
    let (r, w) = (db.reader().unwrap(), db.reader().unwrap());
    assert!(r.put(b"k", b"aaaa").unwrap());
    let mut n = 0;
    while w.put(&own_key(0, n), &[7; 100]).unwrap() {
        n += 1;
    }
    let mut ran = 0;
    assert!(r
        .rmw(b"k", b"bbbb", |_| {
            ran += 1;
            assert!(
                !w.put(&own_key(0, n), &[7; 100]).unwrap(),
                "the table is full"
            );
            db.commit().unwrap();
            assert!(
                w.put(&own_key(0, n), &[7; 100]).unwrap(),
                "in the table made since"
            );
        })
        .unwrap());
    assert_eq!(ran, 1);
    db.close().unwrap();
    let db = Db::open(&d, options(64 << 10)).unwrap();
    assert_eq!(values(&db, b"k"), vec![b"bbbb".to_vec()]);
    for i in 0..=n {
        assert_eq!(
            values(&db, &own_key(0, i)),
            vec![vec![7; 100]],
            "{i} of {n}"
        );
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A close beside the first write of a table waits for it: the table reads
/// empty until the write lands, and what the write answered is in the
/// store that opens after.
#[test]
fn a_close_waits_out_the_first_write_of_an_empty_table() {
    let _w = Watchdog::arm_for(20, "a close beside a held write never ended");
    let d = scratch("close-first-write");
    let mut db = Db::create(&d, options(256 << 10)).unwrap();
    let r = db.reader().unwrap();
    // A handle on the list of those that write, and its table sealed.
    assert!(r.put(b"before", b"0").unwrap());
    db.flush().unwrap();
    assert_eq!(db.unsealed_keys(), 0, "the live table is empty");
    let gate = db.reader().unwrap();
    db.hold_shared_grace(true);
    db.hold_shared_writes(HELD);
    std::thread::scope(|s| {
        let held = s.spawn(move || r.put(b"first", b"landed"));
        wait_for("the write to be held", || db.shared_writes_held() > 0);
        s.spawn(move || {
            let _go = OnDrop(|| {
                gate.release_shared_grace();
                gate.release_shared_writes();
            });
            wait_for("the close to come to the writers", || {
                gate.shared_grace_holding()
            });
        });
        db.close().unwrap();
        assert!(held.join().unwrap().unwrap(), "the write had read it open");
    });
    let db = Db::open(&d, options(256 << 10)).unwrap();
    assert_eq!(values(&db, b"first"), vec![b"landed".to_vec()]);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A watchdog that has heard a beat still ends its program when no other
/// comes: this test run again as a child, which beats once and is silent.
#[test]
fn a_watchdog_ends_its_program_once_the_beats_stop() {
    const TEST: &str = "a_watchdog_ends_its_program_once_the_beats_stop";
    const CHILD: &str = "SUPDB_BEATS_STOP";
    if std::env::var_os(CHILD).is_some() {
        let watch = Watchdog::arm_for(1, "the beats stopped");
        watch.beat();
        // An end of its own, for the parent to read if the watch has none.
        let t = std::time::Instant::now();
        while t.elapsed() < std::time::Duration::from_secs(30) {
            std::thread::park_timeout(std::time::Duration::from_secs(30));
        }
        std::process::exit(0);
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.code() == Some(101) && err.contains("watchdog: the beats stopped"),
        "{:?}: {err}",
        out.status
    );
}

/// Handles that take a snapshot and let it go between their writes lose no
/// write to a freeze that passed over their snapshots' pins: two threads
/// each put keys of their own, a snapshot held and released before every
/// put, while a third commits without rest. A snapshot closes the table that
/// the put before it wrote, so the store freezes one for every put or two;
/// every put that answered reads back.
///
/// Each freeze is a file written and synced, and some four thousand of them
/// take as long as the disk does: the watch is of the writes' progress.
#[test]
fn writes_between_snapshots_are_lost_to_no_freeze_that_passed_them() {
    const EACH: usize = 4_000;
    let wide = |t: usize, i: usize| format!("{t}-{i}-{:f<92}", "").into_bytes();
    let watch = Watchdog::arm("no snapshots' writer wrote for a minute: a freeze never let go");
    let d = scratch("snapshots-between-writes");
    let db = Db::create(&d, options(64 << 10)).unwrap();
    let handles: Vec<supdb::Reader> = (0..2).map(|_| db.reader().unwrap()).collect();
    let seals0 = db.seal_waits().joins;
    let db = Arc::new(Mutex::new(db));
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        let freezer = {
            let (db, stop) = (&db, &stop);
            s.spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    db.lock().unwrap().commit().unwrap();
                }
            })
        };
        let writers: Vec<_> = handles
            .into_iter()
            .enumerate()
            .map(|(t, r)| {
                let (db, watch) = (&db, &watch);
                s.spawn(move || {
                    for i in 0..EACH {
                        r.snapshot();
                        if i % 7 == 0 {
                            std::thread::yield_now();
                        }
                        r.release();
                        let (k, v) = (own_key(t, i), wide(t, i));
                        write(db, || r.put(&k, &v));
                        if i % 64 == 0 {
                            watch.beat();
                        }
                    }
                })
            })
            .collect();
        {
            // The freezer ends with the writers, a failed one's unwind
            // included, so that its failure is the test's and not the
            // watchdog's.
            let _end = OnDrop(|| stop.store(true, std::sync::atomic::Ordering::Relaxed));
            for w in writers {
                w.join().unwrap();
            }
        }
        freezer.join().unwrap();
    });
    let mut db = Arc::into_inner(db).unwrap().into_inner().unwrap();
    db.flush().unwrap();
    // The freezes' seals land on the segment work's thread: counted once
    // they have (the threads' test above).
    db.settle().unwrap();
    assert!(
        db.seal_waits().joins >= seals0 + EACH as u64 / 2,
        "the premise: the table froze {} times beside the writes, too few",
        db.seal_waits().joins - seals0
    );
    for t in 0..2 {
        for i in 0..EACH {
            assert_eq!(
                values(&db, &own_key(t, i)),
                vec![wide(t, i)],
                "thread {t}, key {i}"
            );
        }
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A store whose log holds committed frames no seal covered, written by
/// the one writer, reopened with every table shared: the replay lays the
/// frames into the open's table, and each key reads back its value.
#[test]
fn a_log_written_by_one_writer_replays_into_a_store_opened_shared() {
    let d = scratch("replayshared");
    {
        // The defaults: each commit a frame of the log, synced by the
        // policy, and nothing sealed before the crash.
        let mut db = Db::create(&d, common::options()).unwrap();
        for i in 0..100 {
            db.put(&own_key(0, i), format!("v{i}").as_bytes());
        }
        db.commit().unwrap();
        assert_eq!(db.segments(), 0, "the premise: nothing sealed");
        db.crash();
    }
    let db = Db::open(&d, options(64 << 20)).unwrap();
    for i in 0..100 {
        assert_eq!(
            values(&db, &own_key(0, i)),
            vec![format!("v{i}").into_bytes()],
            "key {i}"
        );
    }
    // The live table is the shared one: a handle's write lands, and masks
    // the replayed value under it.
    let r = db.reader().unwrap();
    assert!(
        r.put(&own_key(0, 7), b"w7").unwrap(),
        "a handle's put found no shared table"
    );
    assert_eq!(values(&db, &own_key(0, 7)), vec![b"w7".to_vec()]);
    drop(r);
    drop(db);
    let db = Db::open(&d, options(64 << 20)).unwrap();
    assert_eq!(
        values(&db, &own_key(0, 8)),
        vec![b"v8".to_vec()],
        "after a second open"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// The put a read-modify-write of `MODIFY`'s cases makes over `aaaa`, and
/// how many of its overwrites are lean: of the length the key holds, the
/// lean path's, and of another, the layered path's.
const MODIFY: [(&[u8], &[u8], u64); 2] = [
    (b"the same length", b"bbbb", 1),
    (b"another length", b"longer", 0),
];

/// A read-modify-write's closure reads and writes the store as a caller
/// outside it does, with nothing held: every read sees the put, and every
/// write, of the key and of another, through the handle and through another
/// and the writer's own, lands over it. So does a read-modify-write inside
/// the closure, at any depth, of the outer one's key and of others.
#[test]
fn an_rmws_closure_reads_and_writes_the_store_as_any_caller() {
    let _w = Watchdog::arm("a write or a read inside an rmw's closure waited on its own hold");
    let d = scratch("rmw-inside");
    let mut db = Db::create(&d, options(1 << 20)).unwrap();
    let r = db.reader().unwrap();
    let other = db.reader().unwrap();
    let get = |r: &supdb::Reader, k: &[u8]| handle_values(r, k).concat();
    for (key, second, lean) in MODIFY {
        let what = String::from_utf8_lossy(key);
        let ops0 = r.stats().shared_lean_ops;
        assert!(r.put(key, b"aaaa").unwrap());
        assert!(r.rmw(key, second, |_| {}).unwrap());
        assert_eq!(
            r.stats().shared_lean_ops - ops0,
            lean,
            "{what}: premise, the path this case is for"
        );
        assert!(other.put(b"beside", b"0").unwrap());
        assert!(r.put(key, b"aaaa").unwrap());
        let mut depth = 0;
        assert!(r
            .rmw(key, second, |old| {
                depth += 1;
                assert_eq!(old, b"aaaa", "{what}");
                assert_eq!(
                    (get(&r, key), get(&other, key)),
                    (second.into(), second.into())
                );
                for h in [&other, &r] {
                    assert!(h.put(key, b"put").unwrap(), "{what}");
                    assert_eq!(get(&r, key), b"put", "{what}");
                    assert!(h.append(key, b"+").unwrap(), "{what}");
                    assert_eq!(get(&other, key), b"put+", "{what}");
                    let done = h.put_if(key, Some(b"+"), b"cond").unwrap();
                    assert_eq!(done, supdb::CondWrite::Applied, "{what}");
                    let done = h.rmw(key, b"under", |old| {
                        depth += 1;
                        assert_eq!(old, b"cond", "{what}");
                        // A second key's, and this one again inside it.
                        let done = other.rmw(b"beside", b"1", |_| {
                            depth += 1;
                            assert!(h.rmw(key, b"below", |_| depth += 1).unwrap());
                            assert!(h.put(b"beside", b"0").unwrap());
                        });
                        assert!(done.unwrap(), "{what}");
                        assert_eq!(get(h, key), b"below", "{what}");
                    });
                    assert!(done.unwrap(), "{what}");
                    assert!(h.delete(key).unwrap(), "{what}");
                    assert_eq!(get(h, key), b"", "{what}");
                }
                db.put(key, b"the writer's");
                db.commit().unwrap();
            })
            .unwrap());
        assert_eq!(depth, 7, "{what}");
        assert_eq!(get(&other, key), b"the writer's", "{what}");
        assert_eq!(get(&r, b"beside"), b"0", "{what}");
        assert_eq!(values(&db, key), vec![b"the writer's".to_vec()], "{what}");
    }
    drop((r, other));
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A read-modify-write's closure that makes another, of another key and
/// through another handle, and then asks the writer to end the table both
/// were made in -- by a flush, a sync, a commit that finds the table full, or
/// a close of the store -- waits for neither write, inside the second's
/// closure and past it. What the writer staged before the closure's commit
/// and what it staged after it are both in the store when it is opened again.
#[test]
fn a_nested_rmw_waits_for_no_end_of_the_table_asked_from_its_closure() {
    let _w = Watchdog::arm("an end of the table waited on a write its caller had made");
    let asks = ["flush", "sync", "commit", "close"];
    for (ask, inner) in asks.iter().flat_map(|a| [(*a, false), (*a, true)]) {
        let what = format!("{ask}, inside the second closure: {inner}");
        let d = scratch("rmw-nested-ends");
        let o = options(64 << 10);
        let mut db = Some(Db::create(&d, o.clone()).unwrap());
        let (r, other) = {
            let db = db.as_ref().unwrap();
            (db.reader().unwrap(), db.reader().unwrap())
        };
        assert!(r.put(b"one", b"0000").unwrap());
        assert!(other.put(b"two", b"0000").unwrap());
        if ask == "commit" {
            // Another key at a time, until the table takes no more.
            let mut n = 0;
            while other
                .put(format!("fill-{n:05}").as_bytes(), &[7; 200])
                .unwrap()
            {
                n += 1;
            }
            assert!(n > 10, "premise: a table filled, by {n}");
        }
        let (mut first, mut second) = (0, 0);
        let mut end = || {
            let done = match ask {
                "flush" => db.as_mut().unwrap().flush(),
                "sync" => db.as_mut().unwrap().sync(),
                "commit" => {
                    let db = db.as_mut().unwrap();
                    db.put(b"staged", b"inside");
                    let done = db.commit();
                    assert!(
                        other.put(b"room", b"made").unwrap(),
                        "{what}: premise, the full table frozen"
                    );
                    done
                }
                _ => db.take().unwrap().close(),
            };
            done.unwrap_or_else(|e| panic!("{what}: {e}"));
        };
        assert!(r
            .rmw(b"one", b"1111", |old| {
                first += 1;
                assert_eq!(old, b"0000", "{what}");
                let made = other.rmw(b"two", b"2222", |old| {
                    second += 1;
                    assert_eq!(old, b"0000", "{what}");
                    if inner {
                        end();
                    }
                });
                assert!(made.unwrap(), "{what}");
                if !inner {
                    end();
                }
            })
            .unwrap());
        assert_eq!((first, second), (1, 1), "{what}");
        if let Some(db) = db.as_mut() {
            db.put(b"later", b"outside");
            db.commit().unwrap();
            db.flush().unwrap();
        }
        drop((r, other, db));
        let db = Db::open(&d, o).unwrap();
        assert_eq!(values(&db, b"one"), [b"1111"], "{what}");
        assert_eq!(values(&db, b"two"), [b"2222"], "{what}");
        if ask != "close" {
            assert_eq!(values(&db, b"later"), [b"outside"], "{what}");
        }
        if ask == "commit" {
            assert_eq!(values(&db, b"staged"), [b"inside"], "{what}");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Two threads inside their closures at once, each of which then reads and
/// writes the key the other's read-modify-write is of: neither waits for the
/// other's closure to return.
#[test]
fn two_closures_that_write_each_others_keys_wait_for_neither() {
    let _w = Watchdog::arm("two rmws' closures waited on each other's keys");
    let d = scratch("rmw-crossed");
    let db = Db::create(&d, options(1 << 20)).unwrap();
    let keys = [&b"one"[..], b"two"];
    for (_, second, _) in MODIFY {
        let first = db.reader().unwrap();
        for k in keys {
            assert!(first.put(k, b"aaaa").unwrap());
        }
        let both = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            for (mine, theirs) in [(0, 1), (1, 0)] {
                let (r, w) = (db.reader().unwrap(), db.reader().unwrap());
                let both = &both;
                s.spawn(move || {
                    let done = r.rmw(keys[mine], second, |old| {
                        assert_eq!(old, b"aaaa");
                        both.wait();
                        assert_eq!(handle_values(&w, keys[theirs]), vec![second.to_vec()]);
                        // Both have read before either writes.
                        both.wait();
                        assert!(w.put(keys[theirs], b"crossed").unwrap());
                    });
                    assert!(done.unwrap());
                });
            }
        });
        for k in keys {
            assert_eq!(handle_values(&first, k), vec![b"crossed".to_vec()]);
        }
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A closure that joins a thread which reads and writes the closure's key
/// and flushes the store: the thread waits for nothing the closure's
/// return would end.
#[test]
fn a_closure_that_joins_a_thread_writing_its_key_returns() {
    let _w = Watchdog::arm("an rmw's closure waited on a thread that waited on the rmw");
    let d = scratch("rmw-joined");
    let mut db = Db::create(&d, options(1 << 20)).unwrap();
    let r = db.reader().unwrap();
    for (key, second, _) in MODIFY {
        let mut other = Some(db.reader().unwrap());
        assert!(r.put(key, b"aaaa").unwrap());
        let done = r.rmw(key, second, |_| {
            let (other, db) = (other.take().expect("called once"), &mut db);
            std::thread::scope(|s| {
                s.spawn(move || {
                    assert_eq!(handle_values(&other, key), vec![second.to_vec()]);
                    assert!(other.put(key, b"joined").unwrap());
                    db.flush().unwrap();
                    assert_eq!(db.unsealed_keys(), 0);
                });
            })
        });
        assert!(done.unwrap());
        assert_eq!(handle_values(&r, key), vec![b"joined".to_vec()]);
    }
    drop(r);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A read of a key whose value a read-modify-write is writing over waits
/// for it, and reads its put: the overwrite is parked inside the record's
/// lock (`Reader::hold_rewrites`) until the read has been seen to wait.
#[test]
fn another_threads_read_of_a_key_an_rmw_writes_over_waits_for_it() {
    let _w = Watchdog::arm("a read of a key an rmw wrote over waited past the rmw");
    let d = scratch("rmw-inside-other");
    let db = Db::create(&d, options(1 << 20)).unwrap();
    let other = db.reader().unwrap();
    let key = b"the held key";
    // Up to the longest value a read-modify-write writes over in place.
    for len in [4, 256] {
        let (first, second) = (vec![b'a'; len], vec![b'b'; len]);
        let r = db.reader().unwrap();
        assert!(r.put(key, &first).unwrap());
        other.hold_rewrites(true);
        let waits = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        std::thread::scope(|s| {
            let put = second.clone();
            let rmw = s.spawn(move || {
                let mut given = Vec::new();
                assert!(r.rmw(key, &put, |v| given = v.to_vec()).unwrap());
                given
            });
            wait_for("the overwrite inside the lock", || other.rewrite_holding());
            let (seen, reads) = (waits.clone(), db.reader().unwrap());
            let read = s.spawn(move || {
                supdb::db::count_stripe_waits(Some(seen));
                handle_values(&reads, key)
            });
            wait_for_count(&waits, "the other thread's read waiting at the lock");
            other.hold_rewrites(false);
            assert_eq!(read.join().unwrap(), vec![second.clone()], "{len} bytes");
            assert_eq!(rmw.join().unwrap(), first, "{len} bytes: written over");
        });
    }
    drop(other);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A value a read-modify-write is too long to write over in place is put
/// beside the old one: no overwrite is counted, and another thread's read
/// made while the closure runs waits for nothing and reads the new value
/// whole, as the closure is given the old one.
#[test]
fn a_long_value_an_rmw_replaces_is_put_beside_the_old_one() {
    let _w = Watchdog::arm("a read beside a long value's rmw waited on it");
    let d = scratch("rmw-beside");
    let db = Db::create(&d, options(1 << 20)).unwrap();
    let (r, other) = (db.reader().unwrap(), db.reader().unwrap());
    // Held, so that an overwrite in place would wait for good.
    db.reader().unwrap().hold_rewrites(true);
    for len in [257, 1000] {
        let key = [b"long-", &(len as u32).to_be_bytes()[..]].concat();
        let (first, second) = (vec![b'a'; len], vec![b'b'; len]);
        assert!(r.put(&key, &first).unwrap());
        let mut given = Vec::new();
        assert!(r
            .rmw(&key, &second, |v| {
                given.push(v.to_vec());
                let (reads, key) = (db.reader().unwrap(), &key);
                let read = std::thread::scope(|s| {
                    s.spawn(move || handle_values(&reads, key)).join().unwrap()
                });
                assert_eq!(read, vec![second.clone()], "{len} bytes");
            })
            .unwrap());
        assert_eq!(r.rewrites_made(), 0, "{len} bytes in place");
        assert_eq!(given, vec![first], "{len} bytes: the value replaced");
        assert_eq!(handle_values(&other, &key), vec![second], "{len} bytes");
    }
    drop((r, other, db));
    let _ = std::fs::remove_dir_all(&d);
}

/// A handle past the reader table's first 256 slots writes the shared
/// table as any handle does: its slot's count of shared writes is in the
/// chunk the table made beside its slot (`Grown::reach`).
#[test]
fn a_handle_past_the_tables_first_slots_writes_the_shared_table() {
    let d = scratch("past-writes");
    let db = Db::create(&d, options(1 << 20)).unwrap();
    let held: Vec<supdb::Reader> = (0..300).map(|_| db.reader().unwrap()).collect();
    let last = held.last().unwrap();
    assert!(last.put(b"past", b"v").unwrap());
    assert!(last.append(b"past", b"w").unwrap());
    assert_eq!(
        handle_values(&held[0], b"past"),
        vec![b"v".to_vec(), b"w".to_vec()]
    );
    drop(held);
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Every call a callback may make of the store beside the one it runs in,
/// from the callback of every read and of a read-modify-write on each of its
/// paths: through its handle, through another, through the `Db`, and on a
/// thread the callback joins. Each returns, over a table the callback's call
/// reads or wrote, which a flush made inside it retires; under a cipher too,
/// with a cache of its files' plaintext smaller than one of them, whose
/// room waits for the pins the callback holds.
#[test]
fn a_callback_asks_anything_of_the_store_and_waits_for_nothing() {
    let _w = Watchdog::arm("a call made inside a callback waited on the call it was in");
    let on_demand = Options {
        shared_writers: false,
        ..options(64 << 10)
    };
    #[cfg_attr(not(all(feature = "cipher", target_os = "linux")), allow(unused_mut))]
    let mut stores = vec![
        ("written by handles", options(64 << 10)),
        ("shared on demand", on_demand),
    ];
    #[cfg(all(feature = "cipher", target_os = "linux"))]
    for (what, o) in [("handles, cipher", 0), ("on demand, cipher", 1)] {
        let cipher = supdb::StoreCipher::new(common::Gcm::new(&[31; 32]), common::Gcm::new)
            .key_id(31)
            .cache_bytes(64 << 10);
        let o = Options {
            encryption: supdb::Encryption::Cipher(cipher),
            ..stores[o].1.clone()
        };
        stores.push((what, o));
    }
    let calls = [
        "read_all", "scan", "page", "cursor", "lean", "layered", "spread",
    ];
    let key = |i: u32| format!("k-{i:05}").into_bytes();
    for (what, o) in stores {
        let d = scratch("callback-asks");
        let copies = scratch("callback-asks-copies");
        let mut db = Db::create(&d, o).unwrap();
        for i in 0..3000 {
            db.put(&key(i), &[b'b'; 100]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        let (r, other) = (db.writer().unwrap(), db.writer().unwrap());
        let mut made = 0;
        for (n, call) in calls.into_iter().enumerate() {
            let what = format!("{what}, inside {call}");
            // A key the live table holds, but for the read below it.
            let k = key(7 * n as u32 + 1);
            if call != "spread" {
                assert!(r.put(&k, b"aaaa").unwrap(), "{what}");
            }
            let mut inside = 0;
            let mut ask = |r: &supdb::Reader| {
                inside += 1;
                if inside > 1 {
                    return;
                }
                let whole = |r: &supdb::Reader| {
                    let mut n = 0;
                    r.scan(b"", usize::MAX, kv(&mut |_, _| n += 1)).unwrap();
                    assert!(n >= 3000, "{what}: a scan of {n}");
                };
                // A write either lands or is refused for a table that is
                // full or gone, which a commit of the writer's makes good.
                let put = |h: &supdb::Reader, db: &mut Db, v: &[u8]| {
                    let mut asks = 0;
                    while !h.put(&k, v).unwrap() {
                        db.commit().unwrap();
                        asks += 1;
                        assert!(asks < 100, "{what}: no table takes a write");
                    }
                    assert_eq!(handle_values(&other, &k), vec![v.to_vec()], "{what}");
                };
                put(r, &mut db, b"mine");
                db.commit().unwrap();
                whole(r);
                db.seal().unwrap();
                put(&other, &mut db, b"another's");
                db.flush().unwrap();
                whole(&other);
                other.snapshot();
                db.settle().unwrap();
                db.sync().unwrap();
                other.release();
                // Refused in a store under a cipher, and at once.
                match db.checkpoint(copies.join(call)) {
                    Ok(()) => assert!(!what.contains("cipher"), "{what}"),
                    Err(e) => assert!(
                        what.contains("cipher") && e.kind() == supdb::ErrorKind::Unsupported,
                        "{what}: {e}"
                    ),
                }
                std::thread::scope(|s| {
                    let (other, db) = (db.reader().unwrap(), &mut db);
                    let (k, what) = (&k, &what);
                    s.spawn(move || {
                        db.put(k, b"the thread's");
                        db.commit().unwrap();
                        db.flush().unwrap();
                        assert_eq!(handle_values(&other, k), vec![b"the thread's"], "{what}");
                    });
                });
                whole(r);
            };
            match call {
                "read_all" => drop(r.read_all(&k, vf(&mut |_| ask(&r))).unwrap()),
                "scan" => drop(r.scan(&k, 40, kv(&mut |_, _| ask(&r))).unwrap()),
                "page" => drop(r.scan_page(&k, 40, kv(&mut |_, _| ask(&r))).unwrap()),
                "cursor" => {
                    let mut c = r.cursor(&k, 40);
                    assert!(c.next_value().unwrap().is_some(), "{what}");
                    ask(&r);
                    while c.next_value().unwrap().is_some() {}
                }
                _ => {
                    let v: &[u8] = if call == "lean" { b"bbbb" } else { b"longer" };
                    let ops0 = r.stats().shared_lean_ops;
                    assert!(r.rmw(&k, v, |_| ask(&r)).unwrap(), "{what}");
                    let lean = r.stats().shared_lean_ops > ops0;
                    assert!(call != "layered" || !lean, "{what}: premise, the path");
                }
            }
            assert!(inside > 0, "{what}: the callback ran");
            assert_eq!(handle_values(&r, &k), vec![b"the thread's"], "{what}");
            made += 1;
        }
        assert_eq!(made, calls.len());
        drop((r, other));
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&copies);
    }
}
