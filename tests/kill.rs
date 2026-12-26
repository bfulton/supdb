//! A writer killed by the kernel mid-stream: every batch whose commit it
//! acknowledged is in the store it left, the one batch it may have been
//! inside is whole or absent, and nothing beyond it exists. This is what
//! "durable" is held to -- process death, with the device's word taken for
//! what it synced. Power loss, where what no sync covered is lost or torn,
//! is held by `tests/power.rs` through the tests' file layer
//! (`tests/cutfs`, `docs/design.md`, "Crashes").
//!
//! The test runs itself as the child: the test binary, told through the
//! environment where the store is, opens it durable (`SyncPolicy::Always`,
//! the default), commits batches of a hundred keys without end and prints
//! each batch's number once its commit has returned. The parent reads the
//! stream, kills the child with SIGKILL after a random count of
//! acknowledgements, drains what the child printed before it died, reopens
//! the store and checks it against the stream. Ten rounds a run.

// A child killed with SIGKILL and its store read back: run on Linux
// alone, so everything here is, the helpers with the tests. They were not,
// and on another platform every one of them was code nothing used, which
// the lint refuses.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use supdb::{Db, Options, SyncPolicy};

mod common;
use common::vf;

const ENV: &str = "SUPDB_KILL_CHILD";
const ROUND: &str = "SUPDB_KILL_ROUND";
const BATCH: u32 = 100;
const ROUNDS: u32 = 10;
const TEST: &str = "a_killed_writers_acknowledged_batches_are_all_there";

fn key(batch: u32, j: u32) -> Vec<u8> {
    format!("b{batch:08}-{j:04}").into_bytes()
}

/// The store of round `round`: its puts through the log in the even rounds,
/// and in the odd ones, being in key order, into runs of ordered ingest.
fn options(round: u32) -> Options {
    Options {
        direct_puts: round % 2 == 1,
        ..common::machine_options()
    }
}

/// The child: a durable store, batches committed without end, each
/// acknowledged on stdout once its commit has returned. Killed from
/// outside; never returns.
fn child(dir: &Path) -> ! {
    let round = std::env::var(ROUND).unwrap().parse().unwrap();
    let mut db = Db::create(dir, options(round)).unwrap();
    let out = std::io::stdout();
    let mut i = 0u32;
    loop {
        for j in 0..BATCH {
            db.put(&key(i, j), &i.to_le_bytes());
        }
        db.commit().unwrap();
        let mut o = out.lock();
        writeln!(o, "{i}").unwrap();
        o.flush().unwrap();
        i += 1;
    }
}

/// The values a key holds in the reopened store.
fn values(db: &Db, k: &[u8]) -> Vec<Vec<u8>> {
    let mut got = Vec::new();
    db.read_all(k, vf(&mut |v| got.push(v.to_vec()))).unwrap();
    got
}

#[test]
fn a_killed_writers_acknowledged_batches_are_all_there() {
    if let Ok(d) = std::env::var(ENV) {
        child(Path::new(&d));
    }
    let exe = std::env::current_exe().unwrap();
    let mut seed = 0x5EED_u64;
    for round in 0..ROUNDS {
        let d = common::scratch(&format!("{round}"));
        let mut c = Command::new(&exe)
            .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
            .env(ENV, &d)
            .env(ROUND, round.to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(c.stdout.take().unwrap()).lines();
        // Killed after a random count of acknowledgements, five to sixty, so
        // the kill falls at a different point of a commit each round. The
        // harness prints its own lines on the same stream; a batch's
        // acknowledgement is a bare number.
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let want = 5 + (seed >> 33) % 56;
        let mut acked = 0u64;
        let mut last: Option<u32> = None;
        while acked < want {
            match lines.next() {
                Some(Ok(l)) => {
                    if let Ok(n) = l.trim().parse::<u32>() {
                        last = Some(n);
                        acked += 1;
                    }
                }
                _ => panic!("round {round}: the child ended before {want} acknowledgements"),
            }
        }
        c.kill().unwrap();
        let _ = c.wait();
        // What the child acknowledged before it died, to the last line it
        // got out: the parent's count was where it stopped reading, not
        // where the child stopped committing.
        for l in lines.map_while(Result::ok) {
            if let Ok(n) = l.trim().parse::<u32>() {
                last = Some(n);
            }
        }
        let last = last.expect("no batch acknowledged");
        // The premise: the log holds the batches of the even rounds, and a
        // run of ordered ingest the odd ones'.
        let logged = std::fs::read_dir(&d).unwrap().any(|f| {
            let f = f.unwrap();
            f.file_name().to_string_lossy().starts_with("wal-")
                && std::fs::read(f.path())
                    .unwrap()
                    .windows(key(0, 0).len())
                    .any(|w| w == key(0, 0))
        });
        assert_eq!(logged, round % 2 == 0, "round {round}: in the log");
        let db = Db::open(&d, options(round)).unwrap();
        for i in 0..=last {
            for j in 0..BATCH {
                assert_eq!(
                    values(&db, &key(i, j)),
                    vec![i.to_le_bytes().to_vec()],
                    "round {round}: batch {i}, acknowledged (last {last}), is not there as written"
                );
            }
        }
        // The batch the child may have been inside: whole or absent.
        let present = (0..BATCH)
            .filter(|&j| !values(&db, &key(last + 1, j)).is_empty())
            .count();
        assert!(
            present == 0 || present == BATCH as usize,
            "round {round}: batch {} is half there, {present} of {BATCH} keys",
            last + 1
        );
        // And nothing beyond it: the child acknowledges a batch before it
        // begins the next, and every acknowledgement it got out was read.
        for i in last + 2..last + 4 {
            for j in 0..BATCH {
                assert!(
                    values(&db, &key(i, j)).is_empty(),
                    "round {round}: batch {i}, never begun, has keys (last acknowledged {last})"
                );
            }
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

const BUFFERED_ENV: &str = "SUPDB_KILL_BUFFERED_CHILD";
const BUFFERED_TEST: &str = "a_killed_buffered_writer_loses_nothing_it_acknowledged";
/// The buffered child's batch and value: the suite's load, a thousand keys
/// of a hundred bytes, so that a run of ordered ingest closes after about
/// three hundred batches under the default seal and a megabyte, the
/// writer's piece, is about eight.
const BUFFERED_BATCH: u32 = 1_000;
const BUFFERED_VALUE: [u8; 100] = [0x5a; 100];

fn buffered_key(i: u32) -> Vec<u8> {
    format!("{i:016}").into_bytes()
}

fn buffered_options() -> Options {
    Options {
        sync: SyncPolicy::EveryN(u32::MAX),
        ..common::options()
    }
}

/// The buffered child: keys in order, so every batch goes to a run of
/// ordered ingest and none to the log, committed under a policy that syncs
/// nothing at a commit, each acknowledged on stdout. Every seal is held
/// before its thread does anything, so a run that closes is still as the
/// writer left it when the kill comes, however long after.
fn buffered_child(dir: &Path) -> ! {
    let mut db = Db::create(dir, buffered_options()).unwrap();
    db.hold_seal_landing(true);
    let out = std::io::stdout();
    let mut i = 0u32;
    loop {
        for j in 0..BUFFERED_BATCH {
            db.append(&buffered_key(i * BUFFERED_BATCH + j), &BUFFERED_VALUE);
        }
        db.commit().unwrap();
        let mut o = out.lock();
        writeln!(o, "{i}").unwrap();
        o.flush().unwrap();
        i += 1;
    }
}

/// A writer that syncs nothing at its commits promises the device nothing,
/// and promises the kernel everything: a commit that returned is written
/// where it goes under every policy (`SyncPolicy`), so the death of the
/// process takes none of them, whichever of the log and a run's file they
/// went to.
///
/// Two things were found here, both by the benchmark's recovery workload.
/// A run of ordered ingest went to its file a write piece at a time, so up
/// to a megabyte of acknowledged batches was in the writer's buffer when a
/// kill came: two to eight batches of the suite's load gone where LMDB and
/// RocksDB without sync lost none. And a run that closed was handed to its
/// seal with that last piece still in the buffer, for the seal's thread to
/// write with the trailer, while the writer went on into the next run,
/// whose first whole piece reached its own file first: a kill between the
/// two left batch 290 there and 287 to 289 not. Every commit writes its
/// batch now. Here the seal's thread is held, so the second window is as
/// wide as the test needs, and the kill comes once the second run has
/// pieces on its file.
#[test]
fn a_killed_buffered_writer_loses_nothing_it_acknowledged() {
    if let Ok(d) = std::env::var(BUFFERED_ENV) {
        buffered_child(Path::new(&d));
    }
    let exe = std::env::current_exe().unwrap();
    let d = common::scratch("buffered");
    let mut c = Command::new(&exe)
        .args(["--exact", BUFFERED_TEST, "--nocapture", "--test-threads=1"])
        .env(BUFFERED_ENV, &d)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(c.stdout.take().unwrap()).lines();
    // Killed once a second run has written two megabytes behind the first
    // one's close: the files say when, since where a run closes is the
    // seal threshold's to decide.
    let second = d.join("direct-00000001.tmp");
    let mut last: Option<u32> = None;
    let t = std::time::Instant::now();
    while std::fs::metadata(&second).map_or(0, |m| m.len()) < 2 << 20 {
        assert!(
            t.elapsed().as_secs() < 120,
            "the child never wrote a second run (last acknowledged {last:?})"
        );
        match lines.next() {
            Some(Ok(l)) => {
                if let Ok(n) = l.trim().parse::<u32>() {
                    last = Some(n);
                }
            }
            _ => panic!("the child ended before its second run (last acknowledged {last:?})"),
        }
    }
    c.kill().unwrap();
    let _ = c.wait();
    for l in lines.map_while(Result::ok) {
        if let Ok(n) = l.trim().parse::<u32>() {
            last = Some(n);
        }
    }
    let last = last.expect("no batch acknowledged");
    // The premise: the first run closed and was not finished -- it is
    // still under its temp name, with no segment beside it -- and the
    // second holds records.
    let first = d.join("direct-00000000.tmp");
    assert!(first.exists(), "the first run's file is gone");
    let segments = std::fs::read_dir(&d)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".sup")
        })
        .count();
    assert_eq!(segments, 0, "a seal landed, and every one was held");

    let db = Db::open(&d, buffered_options()).unwrap();
    // Each batch by every key: whole, or absent.
    let held = |i: u32| -> Option<bool> {
        let n = (0..BUFFERED_BATCH)
            .filter(|&j| {
                let v = values(&db, &buffered_key(i * BUFFERED_BATCH + j));
                assert!(
                    v.is_empty() || v == vec![BUFFERED_VALUE.to_vec()],
                    "batch {i}, key {j}: not the value written"
                );
                !v.is_empty()
            })
            .count() as u32;
        match n {
            0 => Some(false),
            BUFFERED_BATCH => Some(true),
            _ => None,
        }
    };
    let mut first_lost: Option<u32> = None;
    for i in 0..=last + 1 {
        match (held(i), first_lost) {
            (None, _) => panic!("batch {i} is there in part (last acknowledged {last})"),
            (Some(true), Some(lost)) => panic!(
                "batch {i} is there and batch {lost}, acknowledged before it, is not \
                 (last acknowledged {last})"
            ),
            (Some(false), None) => first_lost = Some(i),
            _ => {}
        }
    }
    // Nothing acknowledged is gone: the first batch not there, if any, is
    // the one the child was inside when it died.
    assert!(
        first_lost.is_none_or(|lost| lost > last),
        "batch {} was acknowledged and is not there (last acknowledged {last})",
        first_lost.unwrap_or(0)
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

const OWED_ENV: &str = "SUPDB_KILL_OWED_CHILD";
const OWED_TEST: &str = "a_writer_killed_with_an_index_owed_loses_nothing_it_acknowledged";

/// The child: a flush every few batches, whose segment's ordered index is
/// written behind the answer (`Options::ords_behind`). In the even rounds
/// that write is held from the first, so that the kill finds none made; in
/// the odd ones the kill comes wherever it comes.
fn owed_child(dir: &Path) -> ! {
    let round: u32 = std::env::var(ROUND).unwrap().parse().unwrap();
    let mut db = Db::create(dir, owed_options(round)).unwrap();
    db.hold_ords_behind(round.is_multiple_of(2));
    let out = std::io::stdout();
    let say = |i: u32| {
        let mut o = out.lock();
        writeln!(o, "{i}").unwrap();
        o.flush().unwrap();
    };
    for i in 0u32.. {
        for j in 0..BATCH {
            db.put(&key(i, j), &i.to_le_bytes());
        }
        db.commit().unwrap();
        // Before the acknowledgement: what it says is durable by either.
        // One flush where the write is held, which a second would wait for.
        let flush = match round % 2 {
            0 => i == 4,
            _ => i % 5 == 4,
        };
        if flush {
            db.flush().unwrap();
        }
        if i == 4 {
            // The landing, which the flush may be answered ahead of; and in
            // the even rounds the slot that names it, which the segment work
            // is past once it stands at the index's write.
            assert_eq!(db.levels().0 + db.levels().1, 1);
            if round.is_multiple_of(2) {
                common::wait_for("the index's write", || db.seal_waits().ords_held > 0);
            }
        }
        say(i);
    }
    unreachable!()
}

fn owed_options(round: u32) -> Options {
    Options {
        // Through the log and in runs of ordered ingest.
        direct_puts: round % 4 > 1,
        ords_behind: true,
        publish_in_background: true,
        ..common::files(common::options())
    }
}

/// A writer killed with a flush answered and its segment's ordered index
/// not written, or anywhere in that write: every batch acknowledged is
/// there, read and scanned to, the open composes the index, and the next
/// open composes none.
#[test]
fn a_writer_killed_with_an_index_owed_loses_nothing_it_acknowledged() {
    if let Ok(d) = std::env::var(OWED_ENV) {
        owed_child(Path::new(&d));
    }
    let exe = std::env::current_exe().unwrap();
    for round in 0..12u32 {
        let d = common::scratch(&format!("owed-{round}"));
        let mut c = Command::new(&exe)
            .args(["--exact", OWED_TEST, "--nocapture", "--test-threads=1"])
            .env(OWED_ENV, &d)
            .env(ROUND, round.to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(c.stdout.take().unwrap()).lines();
        let mut last = None;
        // Past the first flush, and in the odd rounds behind another.
        let want = if round % 2 == 0 { 5 } else { 4 + 5 * round };
        while last < Some(want) {
            let l = lines.next().expect("the child ended").unwrap();
            last = l.trim().parse::<u32>().ok().or(last);
        }
        c.kill().unwrap();
        let _ = c.wait();
        for l in lines.map_while(Result::ok) {
            last = l.trim().parse::<u32>().ok().or(last);
        }
        let last = last.unwrap();
        let right = |db: &Db, when: &str| {
            for i in 0..=last {
                for j in 0..BATCH {
                    let k = key(i, j);
                    assert_eq!(
                        values(db, &k),
                        [i.to_le_bytes()],
                        "{round}, {when}: {i} {j}"
                    );
                    let mut at = None;
                    let mut take = |k: &[u8], _: &[u8]| at = Some(k.to_vec());
                    db.scan(&k, 1, common::kv(&mut take)).unwrap();
                    assert_eq!(at, Some(k), "{round}, {when}: the scan from {i} {j}");
                }
            }
        };
        let db = Db::open(&d, owed_options(round)).unwrap();
        if round % 2 == 0 {
            assert_eq!(db.ord_rebuilt(), 1, "{round}: premise: none was written");
        }
        right(&db, "reopened");
        db.close().unwrap();
        let db = Db::open(&d, owed_options(round)).unwrap();
        assert_eq!(db.ord_rebuilt(), 0, "{round}: composed twice");
        right(&db, "again");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}
