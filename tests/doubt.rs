//! A store opened over a log and manifest slots that no sync of its own life
//! has covered: what a crash left, read out of the page cache or off the
//! device (`Options::open_in_doubt`). However much of it the open asks the
//! device about, this holds of it:
//!
//! - what a sync that returned covers, in the life before the crash or in the
//!   one after it, the power gone at any later step leaves whole and in its
//!   order, and nothing that was never committed beside it;
//! - a page the device refused reads as it was written, and a sync of its file
//!   answers `Ok` over it: no sync promises a commit that lies in one, but in a
//!   file made anew;
//! - a commit an earlier life synced is never taken for one past the log's
//!   end, whatever became of its bytes;
//! - a process killed loses nothing a store had answered, over as many lives
//!   as end so.
//!
//! Every store here is written by one history, whose commit `i` is the same in
//! every life (`commit`), so that what a store holds is a number: how many
//! commits, each whole, in their order and with nothing of another
//! (`commits_of`).

use std::path::{Path, PathBuf};
use supdb::{Db, Options, Reader, SyncPolicy};

mod common;
#[cfg(target_os = "linux")]
mod cutfs;

use common::{kv, scratch, vf};

/// Whether the open that made `db` read the log and the slots it found having
/// asked the device for neither: `None`, for a store that does not tell. One
/// under `Always`, which asks before it returns, counts as one that asked
/// nothing, and so does one that asked for the slot it took and no more, where
/// that covers a commit no sync had (`Left::Unsynced`, `cuts::Slot::Written`).
fn asked_nothing(db: &Db) -> Option<bool> {
    Some(db.seal_waits().doubted == 1)
}

/// Whether this life has held the device to what its open found and no sync
/// covered, as a number: `None`, for a store that does not tell.
#[cfg(target_os = "linux")]
fn doubt_written(db: &Db) -> Option<u64> {
    Some(u64::from(db.seal_waits().doubt_asked > 0))
}

/// Whether a sync says in the log what it covered as it returns, and not with
/// the next commit alone: whether damage to a commit is refused where the sync
/// that covered it is the last thing a life did.
// `true` where `Wal::sync` lays the last page's header again.
const A_SYNC_IS_NAMED_AT_ONCE: bool = true;

/// Whether an open under `SyncPolicy::Always` syncs a log every commit of which
/// was synced by the life that made it.
// `false` where the log names those commits and nothing past them.
#[cfg(target_os = "linux")]
const AN_OPEN_SYNCS_A_SYNCED_LOG: bool = false;

// -- the store -------------------------------------------------------------

/// The bytes a log file holds before the next one begins: a few pages.
const FILE: usize = 16 << 10;

/// Nothing is synced but by a call that says so.
const NONE: SyncPolicy = SyncPolicy::EveryN(u32::MAX);
/// Nor written, but as what the log holds comes to a kilobyte (`served`).
const HELD: SyncPolicy = SyncPolicy::Explicit;
const ALWAYS: SyncPolicy = SyncPolicy::Always;

/// A store of files whose opens serve the log they find where its records lie,
/// however short it is, and whose every commit goes to the log.
fn served(sync: SyncPolicy) -> Options {
    common::files(Options {
        sync,
        found_log_bytes: 0,
        direct_ingest: false,
        run_spare: false,
        seal_bytes: FILE,
        l0_trigger: 1000,
        wal_hold_bytes: 1 << 10,
        ..common::options()
    })
}

/// The same store kept in one file, beside which the log and the slots are files
/// of the directory's own.
#[cfg(target_os = "linux")]
fn in_one(o: Options) -> Options {
    Options {
        one_file: true,
        ..o
    }
}

/// The policies, by name.
const POLICIES: [(&str, SyncPolicy); 3] = [("unsynced", NONE), ("held", HELD), ("always", ALWAYS)];

fn names(d: &Path) -> Vec<String> {
    let listed = std::fs::read_dir(d).unwrap().flatten();
    let name = |e: std::fs::DirEntry| e.file_name().to_string_lossy().into_owned();
    let mut v: Vec<String> = listed.map(name).collect();
    v.sort();
    v
}

fn log_file(n: usize) -> String {
    format!("wal-{n:08}")
}

/// The log's files, in their order, and no second entry of one (`.guard`).
fn logs(d: &Path) -> Vec<String> {
    let log = |n: &String| n.starts_with("wal-") && n.len() == log_file(0).len();
    names(d).into_iter().filter(log).collect()
}

type Files = Vec<(String, Vec<u8>)>;

/// Every file of `d`, by name.
fn files_of(d: &Path) -> Files {
    let read = |n: String| {
        let b = std::fs::read(d.join(&n)).unwrap();
        (n, b)
    };
    names(d).into_iter().map(read).collect()
}

/// `files` in a directory of their own.
fn laid(name: &str, files: &Files) -> PathBuf {
    let d = scratch(name);
    for (n, b) in files {
        std::fs::write(d.join(n), b).unwrap();
    }
    d
}

// -- the history -----------------------------------------------------------

/// A key of commit `i`'s own.
fn own(i: usize) -> Vec<u8> {
    format!("own-{i:04}").into_bytes()
}

/// A key commit `i` puts and the next one deletes.
fn gone(i: usize) -> Vec<u8> {
    format!("gone-{i:04}").into_bytes()
}

fn number(i: usize) -> Vec<u8> {
    format!("{i}").into_bytes()
}

/// Some so short that a page holds several, and some that cross one.
fn value(i: usize) -> Vec<u8> {
    let len = [60, 700, 150, 2600, 90, 40, 1200, 300][i % 8];
    vec![b'a' + (i % 26) as u8; len]
}

/// Commit `i` of the history: a put, a key every commit puts, one every commit
/// adds a value to, and a delete.
fn commit(db: &mut Db, i: usize) -> supdb::Result<()> {
    db.put(&own(i), &value(i));
    db.put(b"every", &number(i));
    db.append(b"many", &number(i));
    db.put(&gone(i), b"");
    if i > 0 {
        db.delete(&gone(i - 1));
    }
    db.commit()
}

/// Every key and value the first `n` commits leave, in the order of a scan.
fn state(n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut v = Vec::new();
    if n > 0 {
        v.push((b"every".to_vec(), number(n - 1)));
        v.push((gone(n - 1), Vec::new()));
        v.extend((0..n).map(|i| (b"many".to_vec(), number(i))));
        v.extend((0..n).map(|i| (own(i), value(i))));
    }
    v
}

/// How many commits of the history the store holds, by a scan of everything but
/// the keys that begin with `~` and by a read of each key: the first so many,
/// each whole and in its order, and nothing of any other.
fn commits_of(db: &Reader) -> Result<usize, String> {
    let mut got = Vec::new();
    let mut each = |k: &[u8], v: &[u8]| {
        if !k.starts_with(b"~") {
            got.push((k.to_vec(), v.to_vec()));
        }
    };
    db.scan(b"", usize::MAX, kv(&mut each))
        .map_err(|e| format!("a scan: {e}"))?;
    let n = got.iter().filter(|(k, _)| k.starts_with(b"own-")).count();
    let want = state(n);
    if got != want {
        let at = got.iter().zip(&want).take_while(|(a, b)| a == b).count();
        let show = |x: Option<&(Vec<u8>, Vec<u8>)>| {
            x.map(|(k, v)| {
                let (k, v) = (String::from_utf8_lossy(k), String::from_utf8_lossy(v));
                format!("{k}={v:.12}")
            })
        };
        return Err(format!(
            "no prefix of the history: {n} commits' own keys, and {:?} for {:?}",
            show(got.get(at)),
            show(want.get(at))
        ));
    }
    let read = |k: &[u8]| {
        let mut got = Vec::new();
        db.read_all(k, vf(&mut |v| got.push(v.to_vec())))
            .map_err(|e| format!("a read: {e}"))?;
        Ok::<_, String>(got)
    };
    let mut keys: Vec<Vec<u8>> = (0..n + 1).map(own).chain((0..n + 1).map(gone)).collect();
    keys.extend([b"every".to_vec(), b"many".to_vec()]);
    for k in keys {
        let of = want.iter().filter(|(q, _)| *q == k);
        if read(&k)? != of.map(|(_, v)| v.clone()).collect::<Vec<_>>() {
            let k = String::from_utf8_lossy(&k);
            return Err(format!("a read of {k} is not the scan's, of {n} commits"));
        }
    }
    Ok(n)
}

// -- the lives -------------------------------------------------------------

/// A store's writer and how much of the history it has made.
struct Life {
    db: Db,
    made: usize,
}

impl Life {
    /// The store in `d` opened, and what of the history it holds.
    fn open(d: &Path, opts: &Options) -> Result<Life, String> {
        let db = Db::open(d, opts.clone()).map_err(|e| format!("the open: {e}"))?;
        let made = commits_of(&db).map_err(|e| format!("the open's answer: {e}"))?;
        Ok(Life { db, made })
    }

    fn commits(&mut self, n: usize) {
        for _ in 0..n {
            commit(&mut self.db, self.made).unwrap();
            self.made += 1;
        }
    }
}

/// How the life before the crash left the store.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Left {
    /// Three log files, a sync in the second, and commits past it in both.
    Synced,
    /// As `Synced`, and a write behind the last commit that the kill cut short.
    Torn,
    /// As `Synced`, and a slot that covers the first file.
    Sealed,
    /// Three log files, a slot that covers the first, and no sync.
    Unsynced,
    /// Three log files, and a sync behind the last commit.
    Ended,
}

/// A life that makes a store in `d` and commits, up to where it is to die,
/// `left` as it says, its seals held where they land nothing: and how many
/// commits a sync that returned covers.
fn first_life(d: &Path, opts: &Options, left: Left) -> (Life, usize) {
    let db = Db::create(d, opts.clone()).unwrap();
    let mut l = Life { db, made: 0 };
    let to = |l: &mut Life, n: usize| {
        while !d.join(log_file(n)).exists() {
            assert!(l.made < 300, "premise: the log goes on in its next file");
            l.commits(1);
        }
        // Some pages into the file, where it has many.
        l.commits(4 * (opts.seal_bytes / FILE).pow(2));
    };
    let sealed = matches!(left, Left::Sealed | Left::Unsynced);
    if !sealed {
        l.db.hold_seal_landing(true);
    }
    to(&mut l, 1);
    if sealed {
        l.db.seal().unwrap();
        l.db.settle().unwrap();
        assert!(!d.join(log_file(0)).exists(), "premise: a slot covers it");
        l.db.hold_seal_landing(true);
        l.commits(4);
    }
    let mut synced = 0;
    if left != Left::Unsynced {
        l.db.sync().unwrap();
        synced = l.made;
    }
    to(&mut l, 2);
    if left == Left::Ended {
        l.db.sync().unwrap();
        synced = l.made;
    }
    if opts.sync == SyncPolicy::Always {
        synced = l.made;
    }
    if left == Left::Torn {
        let mut f = std::fs::OpenOptions::new();
        let mut f = f.append(true).open(d.join(log_file(2))).unwrap();
        std::io::Write::write_all(&mut f, &[0x5a; 100]).unwrap();
    }
    (l, synced)
}

// -- a commit damaged ------------------------------------------------------

/// The files a store holds as it is killed, and a life after that one, which
/// opens them, commits `n` times, syncs nothing itself and is killed as well,
/// its seals held where they land nothing.
fn killed_again(files: &Files, opts: &Options, n: usize) -> (Files, usize) {
    let d = laid("doubt-again", files);
    let mut l = Life::open(&d, opts).unwrap();
    assert_ne!(asked_nothing(&l.db), Some(false), "premise: in doubt");
    l.db.hold_seal_landing(true);
    l.commits(n);
    let made = l.made;
    l.db.crash();
    let files = files_of(&d);
    let _ = std::fs::remove_dir_all(&d);
    (files, made)
}

/// Where commit `i` lies in the log, by each file that holds it: the file's
/// place in `files`, and in it the places of a byte of the commit's frame ahead
/// of its key, of its key, of its value's first byte and of its value's last. A
/// file begun over an older one holds that one's bytes past its own last
/// commit: a commit that stands there behind a later one is none of the log's.
fn places(files: &Files, i: usize) -> Vec<(usize, [usize; 4])> {
    let (k, v) = (own(i), value(i).len());
    let of = files.iter().enumerate().filter_map(|(f, (n, b))| {
        if !n.starts_with("wal-") {
            return None;
        }
        let (stream, at) = common::log_stream(b);
        let p = stream.windows(k.len()).position(|w| w == k)?;
        let later = |w: &[u8]| w.starts_with(b"own-") && w > &k[..];
        if stream[..p].windows(k.len()).any(later) {
            return None;
        }
        let q = p + k.len() + 1;
        let q = q + stream[q..].iter().position(|&b| b == value(i)[0])?;
        Some((f, [p - 2, p + 5, q, q + v - 1].map(|p| at[p])))
    });
    of.collect()
}

/// A bit of a commit's record changed, after a life that opened the store,
/// committed and synced nothing, and was killed. Where a sync of the first life
/// had covered the commit, the open says that a durable commit is missing and
/// leaves every file as it found it. Where none had, the log ends there: the
/// open answers the commits before it, and what is committed next, up to where
/// the second life began, is all the open after that finds behind them.
#[test]
fn a_bit_changed_in_a_commit_is_the_logs_end_only_where_no_sync_had_covered_it() {
    for (policy, sync) in POLICIES {
        for left in [Left::Synced, Left::Torn, Left::Sealed] {
            let opts = served(sync);
            let d = scratch("doubt-bit");
            let (l, synced) = first_life(&d, &opts, left);
            l.db.crash();
            let (files, made) = killed_again(&files_of(&d), &opts, 3);
            let _ = std::fs::remove_dir_all(&d);
            // The second life's first, which a file of its own begins with
            // where the log it found had a torn tail.
            let last = made - 3;
            let (mut refused, mut ended) = (0, 0);
            for i in (0..made).step_by(3).chain([synced - 1, made - 1]) {
                let [(f, at)] = places(&files, i)[..] else {
                    assert_eq!(left, Left::Sealed, "premise: commit {i} is in the log");
                    continue;
                };
                // The commit after it says that one under `Always` is durable.
                let said = A_SYNC_IS_NAMED_AT_ONCE || i < made - 1;
                let durable = i < synced || sync == SyncPolicy::Always && said;
                for at in at {
                    let tag = &format!("{policy}, {left:?}: byte {at}, of commit {i}");
                    let mut files = files.clone();
                    files[f].1[at] ^= 4;
                    let d = laid("doubt-flipped", &files);
                    let opened = Life::open(&d, &opts);
                    if durable {
                        let e = opened.err().unwrap_or_else(|| panic!("{tag}: opened"));
                        assert!(e.contains("is missing"), "{tag}: {e}");
                        assert!(files_of(&d) == files, "{tag}: the files as found");
                        refused += 1;
                    } else {
                        let mut l = opened.unwrap_or_else(|e| panic!("{tag}: {e}"));
                        assert_eq!(l.made, i, "{tag}: the log ends there");
                        l.commits(last.saturating_sub(i).max(2));
                        l.db.sync().unwrap();
                        let made = l.made;
                        l.db.crash();
                        let l = Life::open(&d, &opts);
                        let l = l.unwrap_or_else(|e| panic!("{tag}: the next: {e}"));
                        assert_eq!(l.made, made, "{tag}: and goes on there");
                        ended += 1;
                    }
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
            let none = sync == SyncPolicy::Always;
            assert!(refused > 12 && (none || ended > 12), "{refused}, {ended}");
        }
    }
}

/// The same bit where the sync is the last thing the first life did, and the
/// life after it opened the store and wrote nothing or committed: a page of the
/// log says what the sync covered where the sync says so itself
/// (`A_SYNC_IS_NAMED_AT_ONCE`), and otherwise the damage reads as the log's
/// end.
#[test]
fn a_bit_changed_in_a_commit_the_last_call_of_a_life_synced() {
    for (policy, sync) in POLICIES {
        for n in [0, 2] {
            let opts = served(sync);
            let d = scratch("doubt-last");
            let (l, synced) = first_life(&d, &opts, Left::Ended);
            l.db.crash();
            let (files, made) = killed_again(&files_of(&d), &opts, n);
            let _ = std::fs::remove_dir_all(&d);
            assert_eq!(made, synced + n, "{policy}: premise");
            // A life under `Always` syncs what it found that no page names as
            // it opens, and says so in the file it goes on in.
            let named = A_SYNC_IS_NAMED_AT_ONCE || sync == SyncPolicy::Always;
            let i = synced - 1;
            let [(f, at)] = places(&files, i)[..] else {
                panic!("premise: in the log")
            };
            for at in at {
                let tag = &format!("{policy}, {n} commits behind: byte {at}");
                let mut files = files.clone();
                files[f].1[at] ^= 4;
                let d = laid("doubt-flipped", &files);
                match Life::open(&d, &opts) {
                    Err(e) => {
                        assert!(named, "{tag}: {e}");
                        assert!(e.contains("is missing"), "{tag}: {e}");
                        assert!(files_of(&d) == files, "{tag}: the files as found");
                    }
                    Ok(l) => {
                        assert!(!named, "{tag}: opened, with {} commits", l.made);
                        assert_eq!(l.made, i, "{tag}: the log ends there");
                    }
                }
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
}

/// The same bit after a life that opened the store, committed, synced and
/// committed again, and was killed: its sync covers what the first life had
/// synced and what it had not, and the open past the damage names it, or
/// answers all that sync covered where the log holds the commit twice.
#[test]
fn a_bit_changed_in_a_commit_the_life_after_a_crash_synced_is_never_the_logs_end() {
    for (policy, sync) in POLICIES {
        for left in [Left::Synced, Left::Torn, Left::Unsynced] {
            let before = match sync {
                SyncPolicy::Always => NONE,
                sync => sync,
            };
            let d = scratch("doubt-bit");
            let (l, first) = first_life(&d, &served(before), left);
            l.db.crash();
            let files = files_of(&d);
            let _ = std::fs::remove_dir_all(&d);
            let (d, opts) = (laid("doubt-again", &files), served(sync));
            let mut l = Life::open(&d, &opts).unwrap();
            assert_ne!(asked_nothing(&l.db), Some(false), "premise: in doubt");
            l.db.hold_seal_landing(true);
            let found = l.made;
            l.commits(2);
            l.db.sync().unwrap();
            let synced = l.made;
            // Enough that a held log is written out behind the sync.
            l.commits(8);
            l.db.crash();
            let files = files_of(&d);
            let _ = std::fs::remove_dir_all(&d);
            let mut refused = 0;
            for i in (0..synced).step_by(5).chain([first, found - 1, synced - 1]) {
                let places = places(&files, i);
                assert!(left == Left::Unsynced || !places.is_empty(), "premise: {i}");
                for (f, at) in places {
                    for at in at {
                        let name = &files[f].0;
                        let tag = format!("{policy}, {left:?}: byte {at} of {name}, commit {i}");
                        let mut files = files.clone();
                        files[f].1[at] ^= 4;
                        let d = laid("doubt-flipped", &files);
                        match Life::open(&d, &opts) {
                            Err(e) => {
                                assert!(e.contains("is missing"), "{tag}: {e}");
                                assert!(files_of(&d) == files, "{tag}: the files as found");
                                refused += 1;
                            }
                            Ok(l) => assert!(l.made >= synced, "{tag}: ends at {}", l.made),
                        }
                        let _ = std::fs::remove_dir_all(&d);
                    }
                }
            }
            // The last that sync covered is this life's own, in the log once.
            assert!(refused > 3, "{policy}, {left:?}: premise: {refused}");
        }
    }
}

// -- the handles -----------------------------------------------------------

/// A handle and a snapshot taken as the store opens, and one taken past this
/// life's first commits, answer the same over the log the open found through
/// the first sync, its table's seal, the slot that covers it, the removal of
/// its files and the log's going on in another, and so does a thread that scans
/// all the while.
#[test]
fn a_handle_and_a_snapshot_read_the_found_log_the_same_past_its_files_removal() {
    use std::sync::atomic::{AtomicBool, Ordering};
    /// The scans stopped however the writer's thread leaves the scope: a
    /// failure there would otherwise wait on them for ever.
    struct StopOnDrop<'a>(&'a AtomicBool);
    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    for (policy, sync) in POLICIES {
        for left in [Left::Synced, Left::Torn, Left::Sealed, Left::Unsynced] {
            let tag = &format!("{policy}, {left:?}");
            let opts = served(sync);
            let d = scratch("doubt-handles");
            let (l, _) = first_life(&d, &opts, left);
            l.db.crash();
            let files = files_of(&d);
            let _ = std::fs::remove_dir_all(&d);
            let d = laid("doubt-handles", &files);
            let found = logs(&d);
            let mut l = Life::open(&d, &opts).unwrap();
            assert_eq!(l.db.seal_waits().found_logs, 1, "{tag}: premise: served");
            assert_ne!(
                asked_nothing(&l.db),
                Some(false),
                "{tag}: premise: in doubt"
            );
            let held = l.made;
            let [latest, first, scanning] = [(); 3].map(|()| l.db.reader().unwrap());
            first.snapshot();
            scanning.snapshot();
            let (stop, beside) = (AtomicBool::new(false), common::beside::Beside::new(1));
            std::thread::scope(|t| {
                let _stop = StopOnDrop(&stop);
                t.spawn(|| {
                    let scanning = scanning;
                    let _reading = beside.reader(0, &stop);
                    let mut n = 0;
                    while !stop.load(Ordering::SeqCst) {
                        assert_eq!(commits_of(&scanning), Ok(held), "{tag}: a scan beside");
                        n += 1;
                        beside.read(0, n);
                    }
                });
                l.commits(2);
                let then = l.db.reader().unwrap();
                then.snapshot();
                let read = |l: &Life, at: &str| {
                    assert_eq!(commits_of(&first), Ok(held), "{tag}: {at}");
                    assert_eq!(commits_of(&then), Ok(held + 2), "{tag}: {at}");
                    assert_eq!(commits_of(&latest), Ok(l.made), "{tag}: {at}");
                    // A whole scan of the other thread's, begun by now.
                    beside.through();
                };
                read(&l, "two commits");
                l.db.hold_seal_landing(true);
                l.db.sync().unwrap();
                read(&l, "the first sync");
                l.commits(2);
                l.db.hold_seal_landing(false);
                l.db.seal().unwrap();
                read(&l, "the seal");
                l.db.settle().unwrap();
                let left = logs(&d);
                let gone = |n: &String| !left.contains(n);
                assert!(found[..2].iter().all(gone), "{tag}: premise: {left:?}");
                read(&l, "the log removed");
                // What is written after goes over nothing they still read.
                let live = logs(&d).pop();
                while logs(&d).pop() == live {
                    l.commits(1);
                }
                l.commits(4);
                read(&l, "the log's next file");
                l.db.flush().unwrap();
                read(&l, "the flush");
            });
            drop(l);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}

/// The same through the tests' file layer, which binds a Linux process's calls:
/// the power gone at every step, a process killed at every step, and a device
/// that refuses a page or a call.
#[cfg(target_os = "linux")]
mod cuts {
    use super::*;
    use crate::cutfs::{self, Cutoff, Mode, Session};
    use std::cell::Cell;
    use std::collections::{BTreeSet, HashMap};
    use std::fs::File;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// A page of a file, by the file's name and its number.
    type Page = (String, usize);

    fn name_of(p: &Path) -> String {
        p.file_name().unwrap().to_string_lossy().into_owned()
    }

    fn is_slot(p: &Path) -> bool {
        name_of(p).starts_with("manifest")
    }

    /// `served`, with files so long that the open walks each in several
    /// stretches.
    fn long(sync: SyncPolicy) -> Options {
        Options {
            seal_bytes: 3 * FILE,
            ..served(sync)
        }
    }

    /// A store as a kill left it, to be laid as often as a test asks.
    struct Killed {
        at: Cutoff,
        /// The commits the life made; of them those it had written to a file,
        /// which a kill takes none of; and those a sync that returned covers.
        made: usize,
        written: usize,
        synced: usize,
    }

    impl Killed {
        fn new(at: Cutoff, opts: &Options, made: usize, synced: usize) -> Killed {
            // What a held log had not written goes with its process.
            let written = match opts.sync {
                SyncPolicy::Explicit => synced,
                _ => made,
            };
            Killed {
                at,
                made,
                written,
                synced,
            }
        }
    }

    /// `first_life`, killed. Where the device `refuses` a log file, the life's
    /// last call is one that syncs it, which answers so.
    fn killed(opts: &Options, left: Left, refuses: Option<usize>) -> Killed {
        let d = scratch("doubt-first");
        let s = cutfs::watch(&[&d]);
        let (mut l, synced) = first_life(&d, opts, left);
        if let Some(n) = refuses {
            s.fault(Box::new(move |what: &str, p: &Path| {
                (what == "fdatasync" && p.ends_with(log_file(n))).then_some(libc::EIO)
            }));
            let answer = match opts.sync {
                SyncPolicy::Always => {
                    l.made += 1;
                    commit(&mut l.db, l.made - 1)
                }
                _ => l.db.sync(),
            };
            answer.expect_err("premise: the device's error is answered");
            assert_eq!(s.faults(), 1, "premise: by the one sync");
        }
        let was = Killed::new(s.cut(), opts, l.made, synced);
        l.db.hold_seal_landing(false);
        drop((l.db, s));
        let _ = std::fs::remove_dir_all(&d);
        was
    }

    /// The syncs of manifest slots made by other threads than the one that
    /// holds them so, until this is dropped.
    struct SlotSyncs {
        reached: Arc<AtomicBool>,
        go: Arc<AtomicBool>,
    }

    impl SlotSyncs {
        fn hold(s: &Session) -> SlotSyncs {
            let reached = Arc::new(AtomicBool::new(false));
            let go = Arc::new(AtomicBool::new(false));
            let (r, g, me) = (reached.clone(), go.clone(), std::thread::current().id());
            s.before_ticket(Arc::new(move |what: &str, p: &Path| {
                if what == "fdatasync" && is_slot(p) {
                    r.store(true, Ordering::SeqCst);
                    while std::thread::current().id() != me && !g.load(Ordering::SeqCst) {
                        std::thread::yield_now();
                    }
                }
            }));
            SlotSyncs { reached, go }
        }

        /// Waits for the first: one held, or one this thread made.
        fn wait(&self) {
            common::wait_for("a slot's sync", || self.reached.load(Ordering::SeqCst));
        }
    }

    impl Drop for SlotSyncs {
        fn drop(&mut self) {
            self.go.store(true, Ordering::SeqCst);
        }
    }

    /// How the slot of a store's first seal stands as the store is killed.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Slot {
        /// Written and not synced, nor any commit of the last few it covers.
        Written,
        /// Written and not synced, and the log synced past what it covers.
        Passed,
        /// Written and not synced, nor most of the commits it covers: a power cut
        /// leaves those by this slot or not at all.
        Alone,
        /// Refused by the device, as the store has been told.
        Refused,
        /// A merge's in the seal's stead, written and not synced, and the log
        /// synced past what it covers: the segments the merge took the place of
        /// stand yet.
        Merged,
    }

    /// A store killed with its one seal's slot written, `slot` as it says, and its
    /// log whole behind it with commits past what the slot covers: it covers the
    /// log's first file whole, whose last few commits no sync had.
    fn killed_at_a_slot(opts: &Options, slot: Slot) -> Killed {
        if slot == Slot::Merged {
            return killed_at_a_merge(opts);
        }
        let refuses = slot == Slot::Refused;
        let d = scratch("doubt-slot");
        let s = cutfs::watch(&[&d]);
        let db = Db::create(&d, opts.clone()).unwrap();
        let mut l = Life { db, made: 0 };
        l.db.settle().unwrap();
        // What a power cut leaves of it by the log alone.
        l.commits(if slot == Slot::Alone { 2 } else { 8 });
        l.db.sync().unwrap();
        let mut synced = l.made;
        let held = (!refuses).then(|| SlotSyncs::hold(&s));
        if refuses {
            s.fault(Box::new(|what: &str, p: &Path| {
                (what == "fdatasync" && is_slot(p)).then_some(libc::EIO)
            }));
        }
        // The file is full a little before the table is, whose bytes are fewer:
        // the seal asked for here is the first.
        while logs(&d) == [log_file(0)] {
            assert!(l.made < 300, "premise: the log goes on in its next file");
            l.commits(1);
        }
        assert!(l.made >= synced + 4, "premise: a few that no sync had");
        l.db.seal().unwrap();
        match &held {
            Some(held) => {
                held.wait();
                l.commits(4);
                if slot == Slot::Passed {
                    l.db.sync().unwrap();
                    synced = l.made;
                    // Enough that a held log is written out behind it.
                    l.commits(4);
                }
            }
            None => {
                l.db.settle().expect_err("premise: the store was told");
            }
        }
        if opts.sync == SyncPolicy::Always {
            synced = l.made;
        }
        let segments = names(&d).iter().filter(|n| n.ends_with(".sup")).count();
        assert_eq!(
            (segments, logs(&d)),
            (1, vec![log_file(0), log_file(1)]),
            "premise: one seal, and its slot on no device"
        );
        let was = Killed::new(s.cut(), opts, l.made, synced);
        drop(held);
        drop((l.db, s));
        let _ = std::fs::remove_dir_all(&d);
        if slot == Slot::Alone {
            let mut held = [Leaves::Nothing, Leaves::Only("manifest")].into_iter();
            let [without, with] = std::array::from_fn(|_| {
                let to = scratch("doubt-alone");
                held.next().unwrap().lay(&was.at, &to);
                let n = Life::open(&to, opts).unwrap().made;
                let _ = std::fs::remove_dir_all(&to);
                n
            });
            assert!(
                without == synced && with > synced + 4,
                "premise: {with} commits by the slot, {without} without, {synced} synced"
            );
        }
        was
    }

    /// The same at the slot of a merge of two segments, with a sync amid the
    /// commits behind them.
    fn killed_at_a_merge(opts: &Options) -> Killed {
        let d = scratch("doubt-merge");
        let s = cutfs::watch(&[&d]);
        let merges = Options {
            l0_trigger: 2,
            ..opts.clone()
        };
        let db = Db::create(&d, merges).unwrap();
        let mut l = Life { db, made: 0 };
        l.db.hold_merge_landing(true);
        for _ in 0..2 {
            l.commits(4);
            l.db.seal().unwrap();
        }
        common::wait_for("a merge's landing", || l.db.merge_waits_at_landing());
        l.commits(4);
        l.db.sync().unwrap();
        let mut synced = l.made;
        l.commits(4);
        let held = SlotSyncs::hold(&s);
        l.db.hold_merge_landing(false);
        held.wait();
        l.commits(4);
        if opts.sync == SyncPolicy::Always {
            synced = l.made;
        }
        let segments = common::seg_names(&d);
        assert_eq!(segments.len(), 3, "premise: two, and what they became");
        let was = Killed::new(s.cut(), opts, l.made, synced);
        drop(held);
        drop((l.db, s));
        let _ = std::fs::remove_dir_all(&d);
        was
    }

    // -- the power gone at every step --------------------------------------

    /// The store in `d` opened past a cut, and what of the history it holds;
    /// and a life more of it, of two commits: with a sync behind them and the
    /// power gone, or with none and killed, and what the open after that holds.
    fn stands(d: &Path, opts: &Options, synced: bool) -> Result<usize, String> {
        let s = cutfs::watch(&[d]);
        lives_on((d, &s), opts, synced)
            .inspect_err(|e| eprintln!("{e}, synced {synced}\n{}", s.whole_trail()))
    }

    fn lives_on((d, s): (&Path, &Session), opts: &Options, synced: bool) -> Result<usize, String> {
        let mut l = Life::open(d, opts)?;
        let n = l.made;
        l.commits(2);
        if synced {
            l.db.sync().map_err(|e| format!("the sync: {e}"))?;
        }
        s.cut_now();
        drop(l.db);
        match synced {
            true => drop(s.restore(Mode::Drop)),
            false => s.kill(),
        }
        let next = Life::open(d, opts).map_err(|e| format!("the next life: {e}"))?;
        // What a held log had not written goes with its process.
        let least = match opts.sync == SyncPolicy::Explicit && !synced {
            true => n,
            false => n + 2,
        };
        match (least..=n + 2).contains(&next.made) {
            true => Ok(n),
            false => Err(format!("{} commits next, of {n} and 2 more", next.made)),
        }
    }

    /// `d` with nothing in it.
    fn emptied(d: &Path) -> &Path {
        for f in std::fs::read_dir(d).unwrap().flatten() {
            std::fs::remove_file(f.path()).unwrap();
        }
        d
    }

    /// What a life left behind it, cut before each of its steps.
    struct Cuts {
        cuts: Vec<Cutoff>,
        /// How many commits a kill leaves at the least, each from the step on
        /// that stands beside it.
        written: Vec<(u64, usize)>,
        made: usize,
        /// The last of the log files the life found.
        found: String,
    }

    impl Cuts {
        /// The least a kill before step `n` leaves.
        fn least(&self, n: u64) -> usize {
            let before = self.written.iter().rev().find(|w| w.0 < n);
            before.unwrap_or(&self.written[0]).1
        }
    }

    /// The store killed at each of the cuts, opened under `opts`: it holds
    /// every commit that had returned, and what it goes on to sync is there
    /// once the power goes. A state met before is opened once, as past a step
    /// that wrote nothing: one of the same files, as much of them on the device.
    fn every_kill_stands(tag: &str, of: &Cuts, opts: &Options) {
        let mut met = HashMap::new();
        let (d, to) = (scratch("doubt-killed"), scratch("doubt-cut"));
        let s = cutfs::watch(&[&d]);
        for c in &of.cuts {
            s.kill_at(c);
            let at = || format!("{tag}: killed before {:?}", c.step());
            let least = of.least(c.step().0);
            c.lay(Mode::Drop, emptied(&to));
            // What it reads, and what of that the device has under which name.
            let laid = (files_of(&d), files_of(&to), c.names_owed());
            if let Some(&n) = met.get(&laid) {
                assert!(n >= least, "{}: {n} commits held, of {least}", at());
                continue;
            }
            let l = Life::open(&d, opts);
            let mut l = l.unwrap_or_else(|e| panic!("{}: {e}", at()));
            let n = l.made;
            assert!((least..=of.made).contains(&n), "{}: {n} of {least}", at());
            met.insert(laid, n);
            // The sync is to stand alone: a seal's syncs the directory too.
            l.db.hold_seal_landing(true);
            l.commits(1);
            l.db.sync().unwrap();
            s.cut_now();
            l.db.hold_seal_landing(false);
            drop(l.db);
            s.restore(Mode::Drop);
            let next = Life::open(&d, opts);
            let next = next.unwrap_or_else(|e| panic!("{}, and a cut: {e}", at()));
            assert_eq!(next.made, n + 1, "{}, and a cut", at());
        }
        drop(s);
        for d in [d, to] {
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// Of what no sync covered, what a power cut leaves: nothing, some of it,
    /// or all that the kernel had written back by itself and the device had not
    /// refused, of every file or of one ahead of the others.
    #[derive(Clone, Copy, Debug)]
    enum Leaves<'a> {
        Nothing,
        Some(u64),
        All,
        /// The files whose names start so.
        Only(&'a str),
        /// Of those the last alone.
        TheLast(&'static str),
        /// The files whose names start otherwise.
        AllBut(&'static str),
        /// All of it, but of the names what the directory's last sync covered
        /// and so many changes behind it.
        Named(usize),
    }

    impl Leaves<'_> {
        fn lay(self, c: &Cutoff, to: &Path) {
            emptied(to);
            match self {
                Leaves::Nothing => drop(c.lay(Mode::Drop, to)),
                Leaves::Some(seed) => drop(c.lay(Mode::Tear(seed), to)),
                Leaves::All => c.lay_but(to, |_| true),
                Leaves::Only(start) => c.lay_but(to, |n| n.starts_with(start)),
                Leaves::AllBut(start) => c.lay_but(to, |n| !n.starts_with(start)),
                Leaves::Named(n) => c.lay_named(n, to, |_| true),
                Leaves::TheLast(start) => {
                    c.lay_but(to, |_| false);
                    let last = names(to).into_iter().rfind(|n| n.starts_with(start));
                    c.lay_but(emptied(to), |n| Some(n) == last.as_deref());
                }
            }
        }
    }

    /// Every state the cuts leave (`Leaves`), opened under `opts`: each holds
    /// what was promised before it, and no more than was made. A state met
    /// before, as each step that reaches no device leaves the one before it, is
    /// opened once.
    fn every_cut_stands(tag: &str, of: &Cuts, opts: &Options) {
        let mut met: HashMap<Files, usize> = HashMap::new();
        let to = scratch("doubt-cut");
        for (i, c) in of.cuts.iter().enumerate() {
            let some = [
                Leaves::Nothing,
                Leaves::Some(31 * i as u64 + 7),
                Leaves::Only(&of.found),
                Leaves::TheLast("wal-"),
                Leaves::AllBut("wal-"),
            ];
            for leaves in some.into_iter().chain((0..c.named()).map(Leaves::Named)) {
                leaves.lay(c, &to);
                let laid = files_of(&to);
                let at = || format!("{tag}: cut before {:?}, {leaves:?}", c.step());
                let promised = c.mark as usize;
                let n = match met.get(&laid) {
                    Some(&n) => n,
                    None => {
                        let n = stands(&to, opts, met.len().is_multiple_of(2));
                        let n = n.unwrap_or_else(|e| panic!("{}: {e}; {promised} promised", at()));
                        met.insert(laid, n);
                        n
                    }
                };
                assert!(
                    (promised..=of.made).contains(&n),
                    "{}: {n} commits held, {promised} promised, {} made",
                    at(),
                    of.made
                );
            }
        }
        let _ = std::fs::remove_dir_all(&to);
    }

    /// What the life after the crash does first.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Then {
        /// Commits, and a sync.
        Sync,
        /// A sync of what the open found, and nothing else.
        SyncAlone,
        /// Commits, and the seal of what the open found.
        Seal,
        /// Commits, and a sync while that seal is under way.
        Beside,
        /// Commits past the log's next two files, and a sync.
        Long,
    }

    /// The life after the crash, from its open past its first sync and past the
    /// seal of the log it found and the slot that covers it, to its close:
    /// every cut of it, each with how many commits had been promised by then.
    ///
    /// The device had `lost` some of what no sync had covered, or nothing. Where
    /// it had, and nobody is left to say so, those pages are in the cache alone,
    /// which gives them up when it likes, and to the first sync, which asks: a
    /// kill before that has returned leaves what a sync before it covered, and
    /// may take what lies behind a page that is gone. Where somebody says so, the
    /// open has made the log anew by the time it returns.
    fn cut_life(
        (d, s): (&Path, &Session),
        opts: &Options,
        then: Then,
        (was, lost): (&Killed, Option<Told>),
    ) -> Cuts {
        let always = opts.sync == SyncPolicy::Always;
        let held = opts.sync == SyncPolicy::Explicit;
        let least = match lost {
            Some(Told::Nobody) => was.synced,
            _ => was.written,
        };
        // Whether a kill takes nothing that is written to a file.
        let whole = Cell::new(lost != Some(Told::Nobody));
        let mut written = vec![(0, least)];
        let found = logs(d);
        s.mark(was.synced as u64);
        s.cut_each();
        let mut l = Life::open(d, opts).unwrap();
        // The next commit hands what the open found to a seal, which landed before
        // the first sync leaves that nothing to ask.
        l.db.hold_seal_landing(!matches!(then, Then::Seal | Then::Long));
        assert!(
            (least..=was.made).contains(&l.made),
            "the open holds {} commits: {least} at the least, {} made",
            l.made,
            was.made
        );
        assert_eq!(l.db.seal_waits().found_logs, 1, "premise: served");
        assert_ne!(asked_nothing(&l.db), Some(false), "premise: in doubt");
        // Written again once, by the first call that promises it.
        let again = |l: &Life, by: bool| {
            let n = u64::from(by && was.synced < was.made);
            assert!(doubt_written(&l.db).is_none_or(|m| m == n), "{n} times");
        };
        again(&l, always);
        whole.set(whole.get() || always);
        if whole.get() {
            written.push((s.steps(), l.made));
        }
        // What the open answered is on the device where it promises that, and
        // where it had to make the log anew.
        if always || lost == Some(Told::TheFirst) {
            s.mark(l.made as u64);
        }
        let mut commits = |l: &mut Life, n: usize| {
            for _ in 0..n {
                l.commits(1);
                if always {
                    s.mark(l.made as u64);
                }
                if !held && whole.get() {
                    written.push((s.steps(), l.made));
                }
            }
        };
        match then {
            Then::SyncAlone => {}
            Then::Sync | Then::Seal | Then::Beside => commits(&mut l, 3),
            Then::Long => {
                for _ in 0..2 {
                    let live = logs(d).pop();
                    while logs(d).pop() == live {
                        commits(&mut l, 1);
                        assert!(l.made < 300, "premise: the log goes on in its next file");
                    }
                }
            }
        }
        if matches!(then, Then::Seal | Then::Beside) {
            l.db.hold_seal_landing(then == Then::Beside);
            l.db.seal().unwrap();
            if then == Then::Seal {
                l.db.settle().unwrap();
            }
            commits(&mut l, 2);
        }
        l.db.sync().unwrap();
        s.mark(l.made as u64);
        whole.set(true);
        if !matches!(then, Then::Seal | Then::Long) {
            again(&l, true);
        }
        l.db.hold_seal_landing(false);
        commits(&mut l, 2);
        l.db.settle().unwrap();
        // The sync hands the found log to a seal, or where the device left
        // little of it this does.
        l.db.seal().unwrap();
        l.db.settle().unwrap();
        let left = logs(d);
        assert!(
            left.len() == 1 && !found[..found.len() - 1].contains(&left[0]),
            "a slot covers all but the file that is written: {left:?} of {found:?}"
        );
        commits(&mut l, 2);
        l.db.sync().unwrap();
        s.mark(l.made as u64);
        commits(&mut l, 2);
        l.db.close().unwrap();
        s.mark(l.made as u64);
        Cuts {
            cuts: s.cuts(),
            written,
            made: l.made,
            found: found.last().unwrap().clone(),
        }
    }

    /// The power gone before every step from the open of a killed store on,
    /// where the device had refused `pages`, each of which reads as it was
    /// written, and `lost` some of the log's among them (`cut_life`).
    fn cut_from(
        tag: &str,
        (was, pages): (&Killed, &[Page]),
        opts: &Options,
        then: Then,
        lost: Option<Told>,
    ) {
        let (d, s, others) = refused(was, pages, lost.unwrap_or(Told::Nobody));
        let cuts = cut_life((&d, &s), opts, then, (was, lost));
        drop((others, s));
        let _ = std::fs::remove_dir_all(&d);
        every_cut_stands(tag, &cuts, opts);
        every_kill_stands(tag, &cuts, opts);
    }

    /// The same of each of `lives`. With `lost`, the pages refused are those of
    /// the log that no sync had covered.
    fn cut_everywhere(
        before: SyncPolicy,
        after: SyncPolicy,
        lives: &[(Left, Then)],
        lost: Option<Told>,
    ) {
        for &(left, then) in lives {
            let was = killed(&served(before), left, None);
            let pages = match lost {
                Some(_) => dirty(&was, "wal-"),
                None => Vec::new(),
            };
            assert_eq!(pages.is_empty(), lost.is_none(), "premise");
            let tag = format!("{left:?}, {then:?}");
            cut_from(&tag, (&was, &pages), &served(after), then, lost);
        }
    }

    /// The power gone at every step from the open of a killed store past its
    /// first sync, the seal of what it found, the slot that covers it and the
    /// close, what no sync covered dropped and torn: what the life before had
    /// synced is there from the first step, and what this one synced from its
    /// sync's return.
    #[test]
    fn every_cut_past_a_kill_keeps_what_a_sync_covered() {
        cut_everywhere(NONE, NONE, &[(Left::Synced, Then::Sync)], None);
    }

    /// The same where a sync was the last thing the life before did.
    #[test]
    fn every_cut_past_a_kill_behind_a_sync_keeps_what_each_covered() {
        cut_everywhere(NONE, NONE, &[(Left::Ended, Then::Sync)], None);
    }

    /// The same of a log with a write cut short at its end, by a sync of what
    /// the open found and nothing else.
    #[test]
    fn every_cut_past_a_torn_log_keeps_what_a_sync_alone_covered() {
        cut_everywhere(NONE, NONE, &[(Left::Torn, Then::SyncAlone)], None);
    }

    /// The same of a log whose first file a slot covers.
    #[test]
    fn every_cut_past_a_covered_log_file_keeps_what_a_sync_covered() {
        cut_everywhere(NONE, NONE, &[(Left::Sealed, Then::Sync)], None);
    }

    /// The same where the life after the crash seals what it found before its
    /// first sync.
    #[test]
    fn every_cut_past_a_kill_and_a_seal_keeps_what_a_sync_covered() {
        cut_everywhere(NONE, NONE, &[(Left::Synced, Then::Seal)], None);
    }

    /// The same where no sync covered anything the life before left.
    #[test]
    fn every_cut_past_a_kill_with_no_sync_and_a_seal_keeps_what_a_sync_covered() {
        cut_everywhere(NONE, NONE, &[(Left::Unsynced, Then::Seal)], None);
    }

    /// The same where its first sync comes while that seal is under way.
    #[test]
    fn every_cut_past_a_kill_and_a_sync_beside_a_seal_keeps_what_it_covered() {
        cut_everywhere(NONE, NONE, &[(Left::Torn, Then::Beside)], None);
    }

    /// The same where it goes on past two files of the log before that sync.
    #[test]
    fn every_cut_past_a_kill_and_two_more_files_keeps_what_a_sync_covered() {
        cut_everywhere(NONE, NONE, &[(Left::Synced, Then::Long)], None);
    }

    /// The same of a held log, which is written out unsynced as it fills.
    #[test]
    fn every_cut_past_a_kill_of_a_held_log_keeps_what_a_sync_covered() {
        let lives = [
            (Left::Synced, Then::Sync),
            (Left::Unsynced, Then::SyncAlone),
        ];
        cut_everywhere(HELD, HELD, &lives, None);
    }

    #[test]
    fn every_cut_past_a_kill_of_a_held_log_and_a_seal_keeps_what_a_sync_covered() {
        cut_everywhere(HELD, HELD, &[(Left::Torn, Then::Seal)], None);
    }

    /// The same where the life after the crash promises what it answers: the
    /// commits its open found, which no sync may have covered, from the open's
    /// return, and each of its own from that commit's.
    #[test]
    fn every_cut_past_a_kill_keeps_what_an_open_under_always_answered() {
        let lives = [(Left::Synced, Then::Sync), (Left::Torn, Then::SyncAlone)];
        cut_everywhere(NONE, ALWAYS, &lives, None);
    }

    #[test]
    fn every_cut_past_a_kill_and_a_seal_keeps_what_an_open_under_always_answered() {
        cut_everywhere(NONE, ALWAYS, &[(Left::Unsynced, Then::Seal)], None);
    }

    /// The same where the life before the crash synced every commit.
    #[test]
    fn every_cut_past_a_kill_under_always_keeps_what_returned() {
        let lives = [(Left::Synced, Then::Sync), (Left::Torn, Then::SyncAlone)];
        cut_everywhere(ALWAYS, ALWAYS, &lives, None);
    }

    #[test]
    fn every_cut_past_a_kill_and_a_seal_under_always_keeps_what_returned() {
        cut_everywhere(ALWAYS, ALWAYS, &[(Left::Sealed, Then::Seal)], None);
    }

    /// The same past the refusal of every page no sync had covered: each cut
    /// before the first sync's return leaves what an earlier one covered, and
    /// each after it all that the store had answered by then.
    #[test]
    fn every_cut_past_a_refused_log_keeps_what_a_sync_covered() {
        cut_everywhere(
            NONE,
            NONE,
            &[(Left::Synced, Then::Beside)],
            Some(Told::Nobody),
        );
    }

    #[test]
    fn every_cut_past_a_refused_log_keeps_what_a_sync_alone_covered() {
        cut_everywhere(
            NONE,
            NONE,
            &[(Left::Sealed, Then::SyncAlone)],
            Some(Told::Nobody),
        );
    }

    #[test]
    fn every_cut_past_a_refused_held_log_keeps_what_a_sync_covered() {
        cut_everywhere(HELD, HELD, &[(Left::Torn, Then::Sync)], Some(Told::Nobody));
    }

    #[test]
    fn every_cut_past_a_refused_log_keeps_what_an_open_under_always_answered() {
        let lives = [(Left::Synced, Then::Sync), (Left::Torn, Then::SyncAlone)];
        cut_everywhere(NONE, ALWAYS, &lives, Some(Told::Nobody));
    }

    /// The same where the kernel has yet to tell anyone that the device refused
    /// them, as of a page it wrote back by itself: the open hears of it, and has
    /// all the cache holds of the log on the device, in files made anew, before it
    /// answers. No kill of the process takes a commit, and no cut past the open
    /// one that it answered.
    #[test]
    fn every_cut_past_a_refusal_the_open_hears_of_keeps_every_commit_it_answered() {
        let lives = [
            (Left::Synced, Then::Beside),
            (Left::Torn, Then::Sync),
            (Left::Unsynced, Then::SyncAlone),
            (Left::Ended, Then::Sync),
        ];
        cut_everywhere(NONE, NONE, &lives, Some(Told::TheFirst));
    }

    #[test]
    fn every_cut_past_a_refusal_an_open_under_always_hears_of_keeps_what_it_answered() {
        let lives = [(Left::Synced, Then::Sync), (Left::Torn, Then::SyncAlone)];
        cut_everywhere(NONE, ALWAYS, &lives, Some(Told::TheFirst));
    }

    /// Every commit of a log synced, by its own word, and an open that makes the
    /// file anew, word and all: it hears that the device refused the page of that
    /// word, or it asks the device for a file whose pages the kernel holds on to.
    /// Killed before the directory's sync, it leaves a name that may be the old
    /// file's on the device, and the life after goes on in that file: what it
    /// syncs is there past a cut.
    #[test]
    fn a_kill_amid_an_opens_copy_of_the_log_takes_no_commit_of_the_life_after() {
        let one = |sync| Options {
            seal_bytes: 1 << 20,
            ..served(sync)
        };
        let d = scratch("doubt-first");
        let s = cutfs::watch(&[&d]);
        let db = Db::create(&d, one(NONE)).unwrap();
        let mut l = Life { db, made: 0 };
        l.commits(12);
        l.db.sync().unwrap();
        let was = Killed::new(s.cut(), &one(NONE), l.made, l.made);
        drop((l.db, s));
        let _ = std::fs::remove_dir_all(&d);
        let word = dirty(&was, "wal-");
        assert_eq!(word.len(), 1, "premise: the page of the word alone");
        for hears in [true, false] {
            let pages = if hears { &word[..] } else { &[] };
            let (d, s, held) = refused(&was, pages, Told::TheFirst);
            if !hears {
                s.keep_pages();
            }
            s.cut_each();
            let opts = Options {
                open_in_doubt: hears,
                ..one(NONE)
            };
            let l = Life::open(&d, &opts).unwrap();
            assert_eq!(l.made, was.made, "{hears}");
            let of = Cuts {
                cuts: s.cuts(),
                written: vec![(0, was.made)],
                made: was.made,
                found: log_file(0),
            };
            drop((l.db, s, held));
            let _ = std::fs::remove_dir_all(&d);
            let copy = |c: &&Cutoff| c.step().1.contains("rename") && c.step().1.contains("held");
            assert!(of.cuts.iter().any(|c| copy(&c)), "premise: made anew");
            for sync in [NONE, ALWAYS] {
                every_kill_stands(&format!("{hears}, {sync:?}"), &of, &one(sync));
            }
        }
    }

    /// The same of a store killed before a slot's sync, where that slot alone
    /// speaks for commits no sync of the log had covered: the first sync that
    /// answers answers for them too, and so does an open under `Always`.
    #[test]
    fn every_cut_past_a_slot_no_sync_reached_keeps_what_a_sync_covered() {
        for (before, after, then) in [
            (NONE, NONE, Then::Sync),
            (HELD, HELD, Then::SyncAlone),
            (NONE, ALWAYS, Then::Sync),
        ] {
            let opts = served(after);
            let was = killed_at_a_slot(&served(before), Slot::Alone);
            let tag = &format!("{after:?}, {then:?}");
            assert!(
                !dirty(&was, "manifest").is_empty(),
                "premise: behind no sync"
            );
            cut_from(tag, (&was, &[]), &opts, then, None);
        }
    }

    /// And where the device had refused that slot.
    #[test]
    fn every_cut_past_a_refused_slot_keeps_what_a_sync_covered() {
        for (before, after, then) in [
            (NONE, NONE, Then::SyncAlone),
            (HELD, HELD, Then::Seal),
            (NONE, ALWAYS, Then::Sync),
        ] {
            let opts = served(after);
            let was = killed_at_a_slot(&served(before), Slot::Alone);
            let tag = &format!("{after:?}, {then:?}");
            let slot = dirty(&was, "manifest");
            assert!(!slot.is_empty(), "premise: behind no sync");
            cut_from(tag, (&was, &slot), &opts, then, None);
        }
    }

    /// The same past a kill between the write of a merge's slot and its sync.
    /// The segments the merge took the place of are what the slot on the device
    /// names: none goes before a sync has covered the other. With `refused` the
    /// device had refused that write, and the slot reads as it was written.
    fn cut_past_a_merge(refused: bool) {
        let opts = served(NONE);
        let was = killed_at_a_slot(&opts, Slot::Merged);
        let mut slot = dirty(&was, "manifest");
        assert!(!slot.is_empty(), "premise: behind no sync");
        slot.retain(|_| refused);
        cut_from("a merge", (&was, &slot), &opts, Then::Sync, None);
    }

    #[test]
    fn every_cut_past_a_kill_at_a_merge_keeps_what_a_sync_covered() {
        cut_past_a_merge(false);
    }

    #[test]
    fn every_cut_past_a_refused_slot_of_a_merge_keeps_what_a_sync_covered() {
        cut_past_a_merge(true);
    }

    /// A log of five files that ends behind the second, the device having
    /// refused the first page of the third, which leaves a file with nothing in
    /// it: the power gone at every step of a life that goes on in the fourth,
    /// begun again, up to the commit the fifth begins with, so that what that
    /// one holds would follow what this life wrote. No cut brings any of it
    /// back.
    fn cut_past_an_early_end(after: SyncPolicy) {
        let d = scratch("doubt-first");
        let s = cutfs::watch(&[&d]);
        let (mut l, synced) = first_life(&d, &served(NONE), Left::Synced);
        while !d.join(log_file(4)).exists() {
            l.commits(1);
        }
        l.commits(4);
        let (files, made) = (files_of(&d), l.made);
        let was = Killed::new(s.cut(), &served(NONE), made, synced);
        l.db.hold_seal_landing(false);
        drop((l.db, s));
        let _ = std::fs::remove_dir_all(&d);
        let first = |n: usize| {
            let lies = |i: &usize| {
                let mut places = places(&files, *i).into_iter();
                places.any(|(f, _)| files[f].0 == log_file(n))
            };
            (0..made)
                .find(lies)
                .expect("premise: a commit in each file")
        };
        let (ends, last) = (first(2), first(4));
        let (d, s, _) = refused(&was, &[(log_file(2), 0)], Told::Nobody);
        given_back(&d, "wal-");
        // One file for all this life commits.
        let opts = Options {
            seal_bytes: 4 * FILE,
            ..served(after)
        };
        let always = after == SyncPolicy::Always;
        s.mark(synced as u64);
        s.cut_each();
        let mut l = Life::open(&d, &opts).unwrap();
        assert_eq!(l.made, ends, "premise: the log ends behind the second file");
        l.db.hold_seal_landing(true);
        let goes_on = logs(&d).pop();
        let mut written = vec![(0, ends)];
        while l.made < last {
            if always {
                s.mark(l.made as u64);
            }
            l.commits(1);
            written.push((s.steps(), l.made));
        }
        l.db.sync().unwrap();
        s.mark(last as u64);
        assert_eq!(logs(&d).pop(), goes_on, "premise: in one file");
        l.db.hold_seal_landing(false);
        l.db.close().unwrap();
        let cuts = Cuts {
            cuts: s.cuts(),
            written,
            made: last,
            found: log_file(3),
        };
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
        every_cut_stands(&format!("{after:?}"), &cuts, &opts);
        every_kill_stands(&format!("{after:?}"), &cuts, &opts);
    }

    #[test]
    fn every_cut_past_a_log_that_ends_amid_its_files_brings_back_none_of_the_rest() {
        cut_past_an_early_end(NONE);
    }

    #[test]
    fn every_cut_past_a_log_that_ends_amid_its_files_under_always_brings_back_none() {
        cut_past_an_early_end(ALWAYS);
    }

    // -- a page the device refused -----------------------------------------

    /// Who hears that the device refused a page before the open.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Told {
        /// Nobody: the file's last description is closed, or heard it.
        Nobody,
        /// Whoever asks first: another party holds the file open.
        TheFirst,
    }

    /// The pages of the files a kill left whose names start so, that no sync
    /// has covered.
    fn dirty(was: &Killed, start: &str) -> Vec<Page> {
        let d = scratch("doubt-dirty");
        let s = cutfs::watch(&[&d]);
        s.kill_at(&was.at);
        let mut v = Vec::new();
        s.writeback_fails(|n, i| {
            if n.starts_with(start) {
                v.push((n.to_string(), i));
            }
            false
        });
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
        v
    }

    /// A store killed, and of what it left the writeback of `pages` failed:
    /// each reads as it was written, and is not on the device. Its files stand
    /// on ext4 (`Session::unwritten_stays`), and those somebody may yet hear of
    /// are held open.
    fn refused(was: &Killed, pages: &[Page], told: Told) -> (PathBuf, Session, Vec<File>) {
        failed_past(was, told, |s| {
            assert_eq!(s.writeback_fails(of(pages)), pages.len(), "premise: lost");
            let read = s.lost_and_read();
            assert!(pages.is_empty() || !read.is_empty(), "premise: as written");
        })
    }

    /// The same of what the device made of a store's files that `fails` says.
    fn failed_past(
        was: &Killed,
        told: Told,
        fails: impl Fn(&Session),
    ) -> (PathBuf, Session, Vec<File>) {
        let d = scratch("doubt-refused");
        let s = cutfs::watch(&[&d]);
        s.unwritten_stays();
        s.kill_at(&was.at);
        let open = |n: String| File::open(d.join(n)).unwrap();
        let mut held: Vec<_> = names(&d).into_iter().map(open).collect();
        fails(&s);
        if told == Told::Nobody {
            held.clear();
        }
        (d, s, held)
    }

    /// Whether a page is one of `pages`.
    fn of(pages: &[Page]) -> impl FnMut(&str, usize) -> bool + '_ {
        |n, i| pages.iter().any(|(m, j)| (n, i) == (m, *j))
    }

    /// The cache gives up what it may of the files whose names start so: a page
    /// of theirs that the device refused reads as the device holds it. Asked
    /// through a descriptor open for writing alone, as the store's own may be.
    fn given_back(d: &Path, start: &str) {
        for n in names(d).into_iter().filter(|n| n.starts_with(start)) {
            let f = File::options().write(true).open(d.join(n)).unwrap();
            // SAFETY: advice, on a descriptor held open.
            let r = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
            assert_eq!(r, 0);
        }
    }

    /// What the cache does with the clean pages of the log and the slots.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Cache {
        /// Gives them back to whoever asks.
        Gives,
        /// Keeps them, as it does one another process has mapped.
        Keeps,
        /// Has given them back before the open.
        Gave,
    }

    impl Cache {
        /// So of the files of `d` whose names start so.
        fn is_so(self, d: &Path, s: &Session, start: &str) {
            match self {
                Cache::Gives => {}
                Cache::Keeps => s.keep_pages(),
                Cache::Gave => given_back(d, start),
            }
        }
    }

    /// The call that promises what the life's open found, and what its promise
    /// rests on as the power goes behind its `Ok`.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum On {
        /// A sync behind two commits, and the log: the seals are held.
        TheLog,
        /// A sync behind nothing, and the log.
        ASync,
        /// The same sync, and a slot that covers the log the open found.
        ASlot,
        /// A flush of what the open found and nothing else, the device refusing
        /// every slot: it answers so, and the life after it syncs the log.
        AFlush,
        /// The close of a store opened and written nothing.
        TheClose,
    }

    /// The first life over what a crash left, as a test has it opened, or none
    /// where the open answered the device's error.
    type First<'a> = &'a dyn Fn(&Path, &Session, &Options) -> Result<Option<Life>, String>;

    /// Opened, and nothing else.
    fn opened(d: &Path, _: &Session, opts: &Options) -> Result<Option<Life>, String> {
        Life::open(d, opts).map(Some)
    }

    /// Opened, and the store's own thread done with what the open left it: its cut
    /// of the last log file's torn tail writes the page the file ends in, and
    /// between a sync's two tries it would have the device refuse the second too.
    fn settled(d: &Path, _: &Session, opts: &Options) -> Result<Option<Life>, String> {
        let mut l = Life::open(d, opts)?;
        let _ = l.db.settle();
        Ok(Some(l))
    }

    /// Opened out of the cache, which holds the log and the slots.
    fn in_doubt(d: &Path, _: &Session, opts: &Options) -> Result<Option<Life>, String> {
        let l = Life::open(d, opts)?;
        assert_ne!(asked_nothing(&l.db), Some(false), "premise: in doubt");
        Ok(Some(l))
    }

    /// Opened, committed to and killed with nothing synced, and opened again.
    fn once_more(d: &Path, s: &Session, opts: &Options) -> Result<Option<Life>, String> {
        let Some(mut l) = in_doubt(d, s, opts)? else {
            return Ok(None);
        };
        let held = l.made;
        // The store's thread done with the slots: killed as it makes one anew, the
        // store may have a name to make sure of, and no open is in doubt then.
        let _ = l.db.settle();
        l.db.hold_seal_landing(true);
        l.commits(3);
        let least = match opts.sync {
            SyncPolicy::Explicit => held,
            _ => l.made,
        };
        let at = s.cut();
        l.db.hold_seal_landing(false);
        drop(l.db);
        s.kill_at(&at);
        let next = in_doubt(d, s, opts)?;
        match next.as_ref().map(|l| l.made) {
            Some(n) if !(least..=l.made).contains(&n) => {
                Err(format!("{n} commits, of {least} to {}", l.made))
            }
            _ => Ok(next),
        }
    }

    /// A life over what the device refused, opened as `first` says, and the
    /// call `on` that promises what it holds, and the power gone behind that
    /// call's `Ok`, with nothing more on the device than the syncs put there
    /// and with all that it did not refuse, as it reads past a kill too once
    /// the cache has given the pages back. Where the store answers the device's
    /// error, a sync and a flush are asked for the same, and where neither
    /// answers `Ok` it is killed and a life more begins, which commits and
    /// syncs. What the open after the cut holds is all that was promised: what
    /// a sync had covered before the first life, and what a life has answered.
    /// How many lives an `Ok` took.
    fn kept(
        (d, s): (&Path, &Session),
        opts: &Options,
        was: &Killed,
        on: On,
        first: First,
    ) -> Result<usize, String> {
        let always = opts.sync == SyncPolicy::Always;
        let (mut promised, mut made) = (was.synced, was.made);
        for life in 1..4 {
            let found = logs(d);
            let (l, on) = match life {
                1 => (first(d, s, opts), on),
                _ => (opened(d, s, opts), On::TheLog),
            };
            let Some(mut l) = l.map_err(|e| format!("life {life}: {e}"))? else {
                s.kill();
                continue;
            };
            let n = l.made;
            if n < promised || life > 1 && n > made {
                return Err(format!(
                    "life {life} holds {n}: {promised} promised, {made} made"
                ));
            }
            l.db.hold_seal_landing(matches!(on, On::TheLog | On::ASync));
            made = n;
            if always {
                promised = made;
            }
            let mut answer = Ok(());
            if matches!(on, On::TheLog | On::ASlot) {
                for _ in 0..2 {
                    made += 1;
                    answer = answer.and_then(|()| commit(&mut l.db, made - 1));
                    if always && answer.is_ok() {
                        promised = made;
                    }
                }
            }
            let (mut answer, mut db) = match on {
                On::TheClose => (l.db.close(), None),
                On::AFlush => {
                    s.fault(Box::new(|what: &str, p: &Path| {
                        (what == "fdatasync" && is_slot(p)).then_some(libc::EIO)
                    }));
                    (l.db.flush(), Some(l.db))
                }
                _ => (answer.and_then(|()| l.db.sync()), Some(l.db)),
            };
            // A commit that failed is held or not, before a crash and after it.
            let most = made;
            if let (Err(_), Some(db)) = (&answer, db.as_mut()) {
                answer = db.sync().or_else(|_| {
                    db.hold_seal_landing(false);
                    db.flush()
                });
                if answer.is_ok() {
                    made = commits_of(db).map_err(|e| format!("asked again: {e}"))?;
                }
            }
            if answer.is_ok() {
                promised = made;
            }
            let mut answer = answer.is_ok();
            if let (On::ASlot, true, Some(db)) = (on, answer, db.as_mut()) {
                answer = db.seal().and_then(|_| db.settle()).is_ok();
                let left = logs(d);
                let stays = found[..found.len() - 1].iter().any(|n| left.contains(n));
                let covered = !stays || !answer || s.faults() > 0;
                assert!(covered, "premise: covered: {left:?} of {found:?}");
            }
            let at = s.cut();
            if let Some(db) = db {
                db.hold_seal_landing(false);
            }
            if !answer {
                s.kill_at(&at);
                continue;
            }
            let to = scratch("doubt-kept");
            for leaves in [Leaves::Nothing, Leaves::All] {
                leaves.lay(&at, &to);
                let next = Life::open(&to, opts);
                let n = next.map_err(|e| format!("{leaves:?} beside: {e}"))?.made;
                if !(promised..=most).contains(&n) {
                    return Err(format!("{leaves:?} beside: {n} commits of {promised}"));
                }
            }
            let _ = std::fs::remove_dir_all(&to);
            return Ok(life);
        }
        Err("no life's sync answers `Ok`".into())
    }

    /// The arms of a test, and those of them that failed.
    #[derive(Default)]
    struct Arms {
        run: usize,
        failed: Vec<String>,
    }

    impl Arms {
        /// One arm; how many lives it took, where it holds. The steps of the
        /// first that does not are printed.
        fn arm(
            &mut self,
            s: &Session,
            tag: impl FnOnce() -> String,
            r: Result<usize, String>,
        ) -> Option<usize> {
            self.run += 1;
            let e = match r {
                Ok(n) => return Some(n),
                Err(e) => format!("{}: {e}", tag()),
            };
            if self.failed.is_empty() {
                eprintln!("{e}\n{}", s.whole_trail());
            }
            self.failed.push(e);
            None
        }
    }

    impl Drop for Arms {
        fn drop(&mut self) {
            let (n, m) = (self.failed.len(), self.run);
            let shown = self.failed.iter().take(40).cloned().collect::<Vec<_>>();
            if !std::thread::panicking() {
                assert!(n == 0 && m > 0, "{n} of {m} arms:\n{}", shown.join("\n"));
            }
        }
    }

    /// Each page of the log that no sync had covered refused by the device
    /// before the open, and all of them: the cache gives it back, to the open
    /// or behind it, keeps it or gave it back before, and somebody may yet hear
    /// of it or nobody. A sync that answers `Ok` past it, and an open that
    /// promises what it answers, has every commit it promises on the device, in
    /// the log and once a slot covers it.
    fn a_refused_page(before: SyncPolicy, after: SyncPolicy) {
        let mut arms = Arms::default();
        let given_behind = refused_behind(&[], true, true);
        for left in [Left::Synced, Left::Torn, Left::Sealed, Left::Unsynced] {
            let was = killed(&served(before), left, None);
            let pages = dirty(&was, "wal-");
            let files = pages.iter().map(|(n, _)| n).collect::<BTreeSet<_>>().len();
            assert!(files > 1 && pages.len() > 4, "premise: {pages:?}");
            let one: [(Told, Cache, On, First); 4] = [
                (Told::Nobody, Cache::Gives, On::TheLog, &in_doubt),
                (Told::Nobody, Cache::Keeps, On::TheLog, &in_doubt),
                (Told::Nobody, Cache::Gave, On::TheLog, &opened),
                (Told::TheFirst, Cache::Gives, On::TheLog, &in_doubt),
            ];
            let more: [(Told, Cache, On, First); 7] = [
                (Told::Nobody, Cache::Gives, On::ASlot, &in_doubt),
                (Told::Nobody, Cache::Gives, On::AFlush, &in_doubt),
                (Told::Nobody, Cache::Gives, On::TheClose, &in_doubt),
                (Told::Nobody, Cache::Gives, On::TheLog, &once_more),
                (Told::Nobody, Cache::Keeps, On::TheLog, &once_more),
                (Told::TheFirst, Cache::Keeps, On::ASlot, &in_doubt),
                (Told::Nobody, Cache::Gives, On::TheLog, &given_behind),
            ];
            let single = pages.iter().map(|p| (vec![p.clone()], &one[..]));
            let every = [(pages.clone(), &one[..]), (pages.clone(), &more[..])];
            for (which, how) in single.chain(every) {
                for (arm, &(told, cache, on, first)) in how.iter().enumerate() {
                    let (d, s, held) = refused(&was, &which, told);
                    cache.is_so(&d, &s, "wal-");
                    let r = kept((&d, &s), &served(after), &was, on, first);
                    let tag = || format!("{left:?}, {which:?}, {arm}: {told:?}, {cache:?}, {on:?}");
                    let lives = arms.arm(&s, tag, r);
                    // Whoever is told of it, no call of this life says so: but for the
                    // slots refused under a flush, whose life is over by them.
                    let want = 1 + usize::from(on == On::AFlush);
                    assert!(lives.is_none_or(|n| n == want), "{want} lives: {lives:?}");
                    drop((held, s));
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
        }
    }

    #[test]
    fn a_page_of_the_log_refused_before_the_open_is_on_the_device_once_a_sync_answers() {
        a_refused_page(NONE, NONE);
    }

    #[test]
    fn a_page_of_a_held_log_refused_before_the_open_is_on_the_device_once_a_sync_answers() {
        a_refused_page(HELD, HELD);
    }

    #[test]
    fn a_page_of_the_log_refused_before_an_open_under_always_is_on_the_device_as_it_answers() {
        a_refused_page(NONE, ALWAYS);
    }

    /// The same where the process that died had been told: its last sync, of
    /// the second log file or of the third, answered the device's error, or
    /// under `Always` its last commit.
    #[test]
    fn a_page_the_dead_process_knew_refused_is_on_the_device_once_a_sync_answers() {
        let mut arms = Arms::default();
        for (policy, sync) in POLICIES {
            for left in [Left::Synced, Left::Sealed, Left::Unsynced] {
                for file in [1, 2] {
                    if sync == SyncPolicy::Always && file == 1 {
                        continue;
                    }
                    let opts = served(sync);
                    let was = killed(&opts, left, Some(file));
                    for (cache, on) in [
                        (Cache::Gives, On::TheLog),
                        (Cache::Gives, On::ASlot),
                        (Cache::Keeps, On::TheLog),
                        (Cache::Keeps, On::ASlot),
                        (Cache::Gave, On::TheLog),
                    ] {
                        let (d, s, _) = refused(&was, &[], Told::Nobody);
                        assert!(!s.lost_and_read().is_empty(), "premise: lost");
                        cache.is_so(&d, &s, "wal-");
                        let first: First = match cache {
                            Cache::Gave => &opened,
                            _ => &in_doubt,
                        };
                        let r = kept((&d, &s), &opts, &was, on, first);
                        let tag = || format!("{policy}, {left:?}, {file}, {cache:?}, {on:?}");
                        let lives = arms.arm(&s, tag, r);
                        assert!(lives.is_none_or(|n| n == 1), "one life, not {lives:?}");
                        drop(s);
                        let _ = std::fs::remove_dir_all(&d);
                    }
                }
            }
        }
    }

    /// A log whose last sync covered every commit it holds: the open owes it
    /// nothing, and the commits made behind that one are kept by a sync of
    /// their own. A page the sync itself wrote in again to say so
    /// (`A_SYNC_IS_NAMED_AT_ONCE`) is refused with nobody told: the device has
    /// it as the sync left it.
    #[test]
    fn a_log_synced_whole_keeps_its_commits_and_the_next_whatever_is_refused_since() {
        let mut arms = Arms::default();
        for (policy, sync) in POLICIES {
            let of_each = [Left::Synced, Left::Torn, Left::Sealed];
            let lefts = match sync {
                SyncPolicy::Always => &of_each[..],
                _ => &[Left::Ended],
            };
            for &left in lefts {
                let opts = served(sync);
                let was = killed(&opts, left, None);
                assert_eq!(was.synced, was.made, "premise: synced whole");
                let pages = dirty(&was, "wal-");
                let again = left == Left::Torn || A_SYNC_IS_NAMED_AT_ONCE;
                assert_eq!(!pages.is_empty(), again, "premise: {pages:?}");
                for (cache, on, first) in [
                    (Cache::Gives, On::TheLog, &in_doubt as First),
                    (Cache::Gives, On::ASlot, &in_doubt),
                    (Cache::Gives, On::TheClose, &in_doubt),
                    (Cache::Gives, On::TheLog, &once_more),
                    (Cache::Keeps, On::TheLog, &in_doubt),
                    (Cache::Gave, On::TheLog, &opened),
                ] {
                    let (d, s, _) = refused(&was, &pages, Told::Nobody);
                    cache.is_so(&d, &s, "wal-");
                    let r = kept((&d, &s), &opts, &was, on, first);
                    arms.arm(&s, || format!("{policy}, {left:?}, {cache:?}, {on:?}"), r);
                    drop(s);
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
        }
    }

    /// A log whose files the open walks in several stretches each, what a sync
    /// had covered ending amid one: a page of it refused before the open or
    /// behind it.
    #[test]
    fn a_page_of_a_long_log_refused_on_either_side_of_the_open_is_on_the_device_once_a_sync_answers(
    ) {
        let mut arms = Arms::default();
        for (policy, sync) in POLICIES {
            let before = match sync {
                SyncPolicy::Always => NONE,
                sync => sync,
            };
            let was = killed(&long(before), Left::Synced, None);
            let pages = dirty(&was, "wal-");
            let amid = pages[0].1 > 3 && pages.len() > 9;
            assert!(amid, "premise: amid a file: {pages:?}");
            for which in some_of(&pages) {
                let behind = refused_behind(&which, true, sync == SyncPolicy::Always);
                for (before, cache, on, first) in [
                    (true, Cache::Gives, On::TheLog, &in_doubt as First),
                    (true, Cache::Gives, On::ASlot, &in_doubt),
                    (true, Cache::Gave, On::TheLog, &opened),
                    (false, Cache::Gives, On::TheLog, &behind),
                    (false, Cache::Gives, On::ASlot, &behind),
                ] {
                    let lost = if before { &which[..] } else { &[] };
                    let (d, s, _) = refused(&was, lost, Told::Nobody);
                    cache.is_so(&d, &s, "wal-");
                    let r = kept((&d, &s), &long(sync), &was, on, first);
                    let tag = || format!("{policy}, {which:?}, {before}, {cache:?}, {on:?}");
                    arms.arm(&s, tag, r);
                    drop(s);
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
        }
    }

    /// The newest slot refused by the device before the open: it reads as it
    /// was written and says that a segment covers the log's first file, or that
    /// one stands for two others, and the slot on the device is the one before
    /// it, which needs that file or those segments. The open holds every commit
    /// whichever slot it takes, and what it removes a crash does not ask for.
    #[test]
    fn a_slot_refused_before_the_open_takes_no_commit_with_it() {
        let mut arms = Arms::default();
        for (policy, sync) in POLICIES {
            let opts = served(sync);
            let states = [
                (Slot::Refused, Told::Nobody, false),
                (Slot::Written, Told::Nobody, false),
                (Slot::Written, Told::TheFirst, false),
                (Slot::Merged, Told::Nobody, false),
                (Slot::Passed, Told::Nobody, false),
                (Slot::Written, Told::Nobody, true),
                (Slot::Passed, Told::Nobody, true),
                (Slot::Alone, Told::Nobody, false),
                (Slot::Alone, Told::TheFirst, false),
                (Slot::Alone, Told::Nobody, true),
            ];
            // Under `Always` the log is synced past the slot as it is.
            let n = if sync == SyncPolicy::Always { 4 } else { 10 };
            for &(slot, told, log) in &states[..n] {
                let was = killed_at_a_slot(&opts, slot);
                let mut pages = match slot {
                    Slot::Refused => Vec::new(),
                    _ => dirty(&was, "manifest"),
                };
                // Of the same failure, all of the log that no sync had covered.
                if log {
                    pages.extend(dirty(&was, "wal-"));
                }
                for cache in [Cache::Gives, Cache::Keeps, Cache::Gave] {
                    for on in [On::TheLog, On::ASlot] {
                        let (d, s, held) = refused(&was, &pages, told);
                        let lost = s.lost_and_read();
                        let slots = lost.iter().filter(|(n, _)| n.starts_with("manifest"));
                        let slots = slots.count();
                        assert!(
                            slots > 0 && log == (lost.len() > slots),
                            "premise: {lost:?}"
                        );
                        cache.is_so(&d, &s, "manifest");
                        let first: First = &|d, _, opts| {
                            let mut l = Life::open(d, opts)?;
                            let asked = asked_nothing(&l.db) == Some(false);
                            assert!(!asked || cache == Cache::Gave, "premise: in doubt");
                            // What the open leaves to the store's thread, the
                            // removal of what the slot covers in it, is done,
                            // or has failed and is answered by the calls that
                            // promise.
                            let _ = l.db.settle();
                            let least = if log { was.synced } else { was.written };
                            match (least..=was.made).contains(&l.made) {
                                true => Ok(Some(l)),
                                false => Err(format!("{} commits of {}", l.made, was.made)),
                            }
                        };
                        let r = kept((&d, &s), &opts, &was, on, first);
                        let tag =
                            || format!("{policy}, {slot:?}, {told:?}, {log}, {cache:?}, {on:?}");
                        arms.arm(&s, tag, r);
                        drop((held, s));
                        let _ = std::fs::remove_dir_all(&d);
                    }
                }
            }
        }
    }

    /// The last write of a file landed and was answered with an error, and the
    /// device has of the file's length what a sync had covered: no sync's `Ok`
    /// moves that (`Session::lengths_stay`). Every file whose name starts with
    /// `of` so, in either way of opening, and the call `on` that promises what
    /// the open found has their lengths on the device as it answers `Ok`.
    fn a_length_that_stays(arms: &mut Arms, was: &Killed, sync: SyncPolicy, of: &str, on: &[On]) {
        for &doubt in common::doubts() {
            let opts = Options {
                open_in_doubt: doubt,
                ..served(sync)
            };
            for (&on, told) in on.iter().zip([Told::Nobody, Told::TheFirst].iter().cycle()) {
                let (d, s, held) = failed_past(was, *told, |s| {
                    assert!(s.lengths_stay(|n| n.starts_with(of)) > 0, "premise: short");
                });
                let first: First = &|d, _, opts| {
                    let mut l = Life::open(d, opts)?;
                    let asked = asked_nothing(&l.db);
                    assert!(asked.is_none_or(|n| n == doubt), "premise: {doubt}");
                    // What the open left to the store's thread is done, or has
                    // failed and is answered by the calls that promise.
                    let _ = l.db.settle();
                    Ok(Some(l))
                };
                let r = kept((&d, &s), &opts, was, on, first);
                arms.arm(
                    &s,
                    || format!("{of}, {sync:?}, {doubt}, {told:?}, {on:?}"),
                    r,
                );
                drop((held, s));
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }

    #[test]
    fn a_log_files_length_is_on_the_device_once_a_sync_answers() {
        let mut arms = Arms::default();
        for (before, after) in [(NONE, NONE), (HELD, HELD), (NONE, ALWAYS)] {
            for left in [Left::Synced, Left::Torn, Left::Sealed, Left::Unsynced] {
                let was = killed(&served(before), left, None);
                let on = [
                    On::TheLog,
                    On::TheLog,
                    On::ASync,
                    On::ASync,
                    On::ASlot,
                    On::AFlush,
                    On::AFlush,
                    On::TheClose,
                    On::TheClose,
                ];
                a_length_that_stays(&mut arms, &was, after, "wal-", &on);
            }
        }
    }

    /// An open that finds `dir-lost` makes the slots anew. Of a store kept in one
    /// file too they are files of the directory's own, which its next slots go to.
    #[test]
    fn a_slot_made_anew_beside_a_store_in_one_file_is_the_directorys_own() {
        let opts = in_one(served(NONE));
        let was = killed(&opts, Left::Sealed, None);
        let (d, s, held) = refused(&was, &[], Told::Nobody);
        std::fs::write(d.join("dir-lost"), []).unwrap();
        let mut l = Life::open(&d, &opts).unwrap();
        assert!(!d.join("dir-lost").exists(), "premise: acted on");
        assert_eq!(l.made, was.made);
        l.commits(2);
        l.db.flush().and_then(|()| l.db.settle()).unwrap();
        s.cut_now();
        let made = l.made;
        drop((l, held));
        s.restore(Mode::Drop);
        assert_eq!(Life::open(&d, &opts).unwrap().made, made);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The device takes the page that the log file `last` ends in no more. The
    /// write of it that the file's cut to its own length asks for is the next
    /// sync's to answer for, and with `there` the cut's as well.
    fn taken_no_more(last: String, there: bool) -> cutfs::Fault {
        let mut dirty = false;
        Box::new(move |what: &str, p: &Path| {
            if name_of(p) != last {
                return None;
            }
            let cut = what == "ftruncate";
            dirty |= cut;
            let fails = cut && there || what == "fdatasync" && std::mem::take(&mut dirty);
            fails.then_some(libc::EIO)
        })
    }

    /// The device takes the page that the last log file ends in no more: a sync
    /// behind a write of it fails, that of the file's own length among them, and
    /// the next, with nothing left to write, answers `Ok`. So does the call that
    /// lays the length, on a file system that writes the page there and then
    /// (XFS). The store goes on in a copy of the file from the first call that
    /// promises what the open found. The same of a store kept in one file, beside
    /// which the copy is a file of the directory's own.
    #[test]
    fn a_log_whose_last_page_the_device_takes_no_more_goes_on_in_a_copy() {
        let mut arms = Arms::default();
        for (before, after, one) in [
            (NONE, NONE, false),
            (HELD, HELD, false),
            (NONE, ALWAYS, false),
            (NONE, NONE, true),
            (NONE, ALWAYS, true),
        ] {
            let like = |sync| match one {
                true => in_one(served(sync)),
                false => served(sync),
            };
            let was = killed(&like(before), Left::Unsynced, None);
            for &doubt in common::doubts() {
                let opts = Options {
                    open_in_doubt: doubt,
                    ..like(after)
                };
                if one && doubt {
                    continue;
                }
                let on = [On::TheLog, On::ASync, On::ASlot, On::TheClose];
                for (on, there) in on.into_iter().flat_map(|on| [(on, false), (on, true)]) {
                    let (d, s, held) = refused(&was, &[], Told::TheFirst);
                    s.fault(taken_no_more(logs(&d).pop().unwrap(), there));
                    let first: First = if doubt { &in_doubt } else { &settled };
                    let r = kept((&d, &s), &opts, &was, on, first);
                    // A seal that lands first leaves the sync nothing to ask for.
                    let asks = matches!(on, On::TheLog | On::ASync);
                    assert!(
                        s.faults() > 2 * u64::from(there) || !asks,
                        "premise: {after:?}, {one}, {on:?}, {there}"
                    );
                    let once = r.and_then(|n| match n {
                        1 => Ok(n),
                        n => Err(format!("{n} lives")),
                    });
                    let tag = || format!("{after:?}, {one}, {doubt}, {on:?}, {there}");
                    arms.arm(&s, tag, once);
                    drop((held, s));
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
        }
    }

    /// The store's own thread cuts what stood past the log's last batch while a
    /// sync copies that file: the copy is of what is left, and no error.
    #[test]
    fn a_log_file_cut_while_a_sync_copies_it_is_copied_as_it_ends() {
        let was = killed(&served(NONE), Left::Torn, None);
        let opts = Options {
            open_in_doubt: false,
            ..served(NONE)
        };
        let ends = |d: &Path, log: &str| std::fs::metadata(d.join(log)).unwrap().len();
        let (d, s, _) = refused(&was, &[], Told::Nobody);
        let log = logs(&d).pop().unwrap();
        let long = ends(&d, &log);
        let mut l = Life::open(&d, &opts).unwrap();
        l.db.settle().unwrap();
        let short = ends(&d, &log);
        assert!(short < long, "premise: {short} of {long} once cut");
        drop((l, s));
        let _ = std::fs::remove_dir_all(&d);

        let (d, s, _) = refused(&was, &[], Told::Nobody);
        let (of, mut takes) = (d.join(&log), taken_no_more(log.clone(), true));
        s.fault(Box::new(move |what: &str, p: &Path| {
            // The copy begins; every cut of the thread's before that is refused.
            if what == "unlink" && name_of(p).starts_with("seal-asked") {
                let of = std::ffi::CString::new(of.as_os_str().as_bytes()).unwrap();
                // SAFETY: a path that ends in a zero. Past the layer, which this
                // is a call of.
                let r = unsafe { libc::syscall(libc::SYS_truncate, of.as_ptr(), short) };
                assert_eq!(r, 0, "premise: cut");
            }
            takes(what, p)
        }));
        let mut l = Life::open(&d, &opts).unwrap();
        l.db.sync().unwrap();
        assert_eq!(l.made, was.made);
        assert_eq!(
            ends(&d, &log),
            short,
            "premise: a copy of the file once cut"
        );
        s.cut_now();
        drop(l);
        s.fault(Box::new(|_: &str, _: &Path| None));
        s.restore(Mode::Drop);
        assert_eq!(Life::open(&d, &opts).unwrap().made, was.made);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Of a manifest slot that names a segment more than the one before it in its
    /// file, and so ends past that: the slot the open takes, behind whose sync the
    /// store removes what the older alone needs.
    #[test]
    fn a_slots_length_is_on_the_device_before_what_the_older_needs_is_removed() {
        let mut arms = Arms::default();
        for (_, sync) in POLICIES {
            let was = killed_at_a_slot(&served(sync), Slot::Written);
            let on = [
                On::TheLog,
                On::TheLog,
                On::ASync,
                On::ASync,
                On::TheClose,
                On::TheClose,
            ];
            a_length_that_stays(&mut arms, &was, sync, "manifest", &on);
        }
    }

    /// What a life does next in a log file whose first page was lost.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Next {
        Commit,
        Sync,
        Flush,
    }

    /// The kernel wrote the first page of a log file back with nobody asking, was
    /// refused, and gave the page up: it holds zeroes. The page held the file's
    /// headers alone, or commits behind them, and more pages may stand past it,
    /// and the file may be one whose header a sync writes again (`Wal::chain`).
    /// Whatever the life lays in that page next, the file is one of a log: the next
    /// life opens, holds what was promised, and every commit where the life went
    /// on in that page.
    #[test]
    fn a_log_files_headers_are_laid_again_with_what_its_first_page_takes_next() {
        let mut arms = Arms::default();
        for &doubt in common::doubts() {
            for (policy, sync) in POLICIES {
                let opts = Options {
                    open_in_doubt: doubt,
                    ..served(sync)
                };
                for (file, commits) in [(0, 0), (0, 1), (0, 9), (1, 0), (1, 1), (1, 9)] {
                    for next in [Next::Commit, Next::Sync, Next::Flush] {
                        let d = scratch("doubt-first-page");
                        let s = cutfs::watch(&[&d]);
                        s.unwritten_stays();
                        let db = Db::create(&d, opts.clone()).unwrap();
                        let mut l = Life { db, made: 0 };
                        l.db.settle().unwrap();
                        l.db.hold_seal_landing(true);
                        let path = d.join(log_file(file));
                        while !path.exists() {
                            assert!(l.made < 300, "premise: the log goes on in its next file");
                            l.commits(1);
                        }
                        l.commits(commits);
                        assert!(!d.join(log_file(file + 1)).exists(), "premise: the last");
                        let lost = s.writeback_fails(|n, i| n == log_file(file) && i == 0);
                        if lost == 0 {
                            assert!(sync == SyncPolicy::Always && commits > 0, "premise: lost");
                            continue;
                        }
                        given_back(&d, "wal-");
                        // Under `Always` a sync has covered the commits, and what
                        // is lost is the word laid behind it (`Wal::sync`).
                        let was = std::fs::read(&path).unwrap();
                        let word = sync == SyncPolicy::Always && commits > 0;
                        assert!(word != (was[..24] == [0; 24]), "premise: given up");
                        let mut synced = if sync == SyncPolicy::Always {
                            l.made
                        } else {
                            0
                        };
                        let answer = match next {
                            Next::Commit => {
                                l.made += 1;
                                let r = commit(&mut l.db, l.made - 1);
                                if r.is_ok() && sync == SyncPolicy::Always {
                                    synced = l.made;
                                }
                                r
                            }
                            Next::Sync => l.db.sync(),
                            Next::Flush => {
                                l.db.hold_seal_landing(false);
                                l.db.flush()
                            }
                        };
                        if answer.is_ok() && next != Next::Commit {
                            synced = l.made;
                        }
                        let was = Killed::new(s.cut(), &opts, l.made, synced);
                        l.db.hold_seal_landing(false);
                        drop(l.db);
                        s.kill_at(&was.at);
                        let first: First = &|d, _, opts| {
                            let l = Life::open(d, opts)?;
                            // The page is the last, and the next life has it whole.
                            let whole = next == Next::Commit && commits < 9 && sync == NONE;
                            match whole && l.made < was.made {
                                false => Ok(Some(l)),
                                true => Err(format!("{} commits of {}", l.made, was.made)),
                            }
                        };
                        let r = kept((&d, &s), &opts, &was, On::TheLog, first);
                        let tag = || format!("{policy}, {doubt}, {file}, {commits}, {next:?}");
                        arms.arm(&s, tag, r);
                        drop(s);
                        let _ = std::fs::remove_dir_all(&d);
                    }
                }
            }
        }
        assert!(arms.run > 60, "premise: {} arms", arms.run);
    }

    /// A segment on the device holds every commit of the log file that the open
    /// read in doubt, and the store's own thread has not come to remove the file,
    /// as where the system refuses that. The next sync asks nothing of the file:
    /// a page of it that the device refuses since is no commit's.
    #[test]
    fn a_log_file_a_slot_covers_fails_no_sync() {
        for sync in [NONE, HELD] {
            let opts = served(sync);
            let was = killed(&opts, Left::Synced, None);
            let (d, s, held) = refused(&was, &[], Told::Nobody);
            let last = logs(&d).pop().unwrap();
            let mut l = in_doubt(&d, &s, &opts).unwrap().unwrap();
            l.commits(1);
            let f = last.clone();
            s.fault(Box::new(move |what: &str, p: &Path| {
                (what.starts_with("unlink") && name_of(p) == f).then_some(libc::EBUSY)
            }));
            l.db.seal().unwrap();
            l.db.settle().unwrap();
            assert_eq!(s.faults(), 1, "premise: the landing came to it");
            assert!(d.join(&last).exists(), "premise: it stands");
            // Held open here, so that somebody is there to be told.
            let open = File::open(d.join(&last)).unwrap();
            assert!(s.writeback_fails(|n, _| n == last) > 0, "premise: refused");
            l.commits(1);
            l.db.sync().unwrap();
            drop((open, held, l, s));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// A few of `pages`, each alone, and all of them.
    fn some_of(pages: &[Page]) -> [Vec<Page>; 4] {
        let one = |i: usize| vec![pages[i].clone()];
        let last = pages.len() - 1;
        [one(0), one(last / 2), one(last), pages.to_vec()]
    }

    /// Opened, and `which` refused behind the open, of the pages the cache
    /// still holds dirty, and given back where it `gives`: the store reads as
    /// before. An open that `asks` the device leaves none.
    fn refused_behind(
        which: &[Page],
        gives: bool,
        asks: bool,
    ) -> impl Fn(&Path, &Session, &Options) -> Result<Option<Life>, String> + '_ {
        move |d, s, opts| {
            let l = Life::open(d, opts)?;
            let asked = asked_nothing(&l.db);
            assert_ne!(asked, Some(false), "premise: in doubt");
            let n = s.writeback_fails(of(which));
            let all = n == which.len() || asks;
            assert!(asked.is_none() || all, "premise: {n} of {which:?}");
            if gives {
                given_back(d, "wal-");
            }
            match commits_of(&l.db)? {
                n if n == l.made => Ok(Some(l)),
                n => Err(format!("{n} commits, of the open's {}", l.made)),
            }
        }
    }

    /// A bit of a value of a commit a sync covered, changed on the device under a
    /// page the cache holds as it was written, or behind the open: the open that
    /// asks the device nothing cannot see it, nor any open what comes after it. The
    /// seal of what the open found does, the cache having given the page up: it
    /// answers no changed value for a good one, the log file stays, and the next
    /// open refuses the store.
    #[test]
    fn a_bit_the_cache_hides_from_the_open_is_never_sealed() {
        use std::os::unix::fs::FileExt;
        let log = log_file(0);
        for (doubt, behind) in [(true, false), (true, true), (false, true)] {
            let opts = Options {
                open_in_doubt: doubt,
                ..served(NONE)
            };
            let was = killed(&opts, Left::Ended, None);
            assert_eq!(was.synced, was.made, "premise: all of it synced");
            let (d, s, _) = refused(&was, &[], Told::Nobody);
            let bytes = std::fs::read(d.join(&log)).unwrap();
            // The middle of a value that lies whole in a page behind the first.
            let whole = |p: usize| {
                let page = &bytes[p * 4096 + 16..(p + 1) * 4096];
                (0..was.made).find_map(|i| {
                    let v = value(i);
                    let at = page.windows(v.len()).position(|w| w == v)?;
                    Some(p * 4096 + 16 + at + v.len() / 2)
                })
            };
            let at = (1..bytes.len() / 4096).find_map(whole);
            let at = at.expect("premise: a value in one page");
            let changed = || {
                let page = at / 4096;
                let f = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(d.join(&log));
                let f = f.unwrap();
                f.write_all_at(&[bytes[at] ^ 1], at as u64).unwrap();
                f.sync_data().unwrap();
                f.write_all_at(&bytes[at..=at], at as u64).unwrap();
                assert_eq!(s.writeback_fails(of(&[(log.clone(), page)])), 1, "premise");
                f.sync_data().expect_err("premise: told, and nobody else");
            };
            let tag = format!("in doubt {doubt}, behind the open {behind}");
            if !behind {
                changed();
            }
            let mut l = Life::open(&d, &opts).unwrap_or_else(|e| panic!("{tag}: {e}"));
            assert_eq!(asked_nothing(&l.db), Some(doubt), "premise: {tag}");
            assert_eq!(l.made, was.made, "{tag}");
            l.db.sync().unwrap();
            if behind {
                changed();
            }
            given_back(&d, "wal-");
            let r = l.db.flush().and_then(|()| l.db.settle());
            let e = r.expect_err(&tag).to_string();
            assert!(e.contains("is damaged"), "{tag}: {e}");
            assert!(d.join(&log).exists(), "{tag}: what can tell");
            drop(l);
            Life::open(&d, &opts).map(|l| l.made).expect_err(&tag);
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// A handle kept past its store reads what the open found, whatever the next
    /// life makes of the log. No sync had answered for the end of it, or the first
    /// found no room to make a file of it anew in, and the cache gave its pages up:
    /// that life finds less of it, cuts the last file there, and writes commits of
    /// its own over the places the handle reads.
    #[test]
    fn a_handle_kept_past_its_store_reads_on_over_what_the_next_life_writes() {
        let opts = served(NONE);
        let was = killed(&opts, Left::Synced, None);
        for full in [false, true] {
            // Of the second file of three: the log ends ahead of the third.
            let (d, s, _) = refused(&was, &dirty(&was, &log_file(1)), Told::Nobody);
            let mut l = in_doubt(&d, &s, &opts).unwrap().unwrap();
            let held = l.made;
            let h = l.db.reader().unwrap();
            h.snapshot();
            if full {
                s.fault(Box::new(|what: &str, p: &Path| {
                    let anew = what == "pwrite" && name_of(p).starts_with("seal-asked");
                    anew.then_some(libc::ENOSPC)
                }));
                l.db.sync().expect_err("premise: no room");
                assert_eq!(commits_of(&h), Ok(held), "past the sync refused");
                s.fault(Box::new(|_: &str, _: &Path| None));
            }
            drop(l);
            given_back(&d, "wal-");
            let len = || std::fs::metadata(d.join(log_file(2))).unwrap().len();
            let long = len();
            let mut l = Life::open(&d, &opts).unwrap();
            let cut = (l.made, len());
            assert!(
                cut.0 < held && cut.1 < long,
                "premise: {cut:?} of {held}, {long}"
            );
            l.db.hold_seal_landing(true);
            while len() < long {
                l.commits(1);
            }
            assert_eq!(commits_of(&h), Ok(held), "{full}");
            l.db.hold_seal_landing(false);
            drop((h, l, s));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// A page of the log found that the cache still held dirty past the open is
    /// refused between the open and the life's first sync, and may be given
    /// back: the table that serves the log reads as before, and the sync's `Ok`
    /// has every commit on the device all the same. An open that has the device
    /// write what it finds leaves none to refuse.
    #[test]
    fn a_page_of_the_log_refused_behind_the_open_is_on_the_device_once_a_sync_answers() {
        let mut arms = Arms::default();
        let mut heard = 0;
        for (policy, sync) in POLICIES {
            let before = match sync {
                SyncPolicy::Always => NONE,
                sync => sync,
            };
            for left in [Left::Synced, Left::Torn, Left::Unsynced] {
                let was = killed(&served(before), left, None);
                for which in some_of(&dirty(&was, "wal-")) {
                    for (gives, on) in [(false, On::TheLog), (true, On::TheLog), (true, On::ASlot)]
                    {
                        let (d, s, _) = refused(&was, &[], Told::Nobody);
                        let first = refused_behind(&which, gives, sync == SyncPolicy::Always);
                        let r = kept((&d, &s), &served(sync), &was, on, &first);
                        // The kernel tells that sync, the first to ask, and the store
                        // has every commit all the same: no error of its own.
                        heard += usize::from(s.whole_trail().contains("was told of, is told it"));
                        let tag = || format!("{policy}, {left:?}, {which:?}, {gives}, {on:?}");
                        let lives = arms.arm(&s, tag, r);
                        assert!(lives.is_none_or(|n| n == 1), "one life, not {lives:?}");
                        drop(s);
                        let _ = std::fs::remove_dir_all(&d);
                    }
                }
            }
        }
        assert!(heard > 12, "premise: {heard} syncs heard of it");
    }

    /// The same of the slot the open took, refused before the store has synced
    /// it, whether the store's sync is told of that first or another's was.
    #[test]
    fn a_slot_refused_behind_the_open_takes_no_commit_with_it() {
        let mut arms = Arms::default();
        for (policy, sync) in POLICIES {
            let opts = served(sync);
            let slots = [Slot::Written, Slot::Passed, Slot::Merged, Slot::Alone];
            // Under `Always` the log is synced past the slot as it is.
            let n = if sync == SyncPolicy::Always { 3 } else { 4 };
            let was = slots[..n].iter();
            let was: Vec<_> = was
                .map(|&slot| (slot, killed_at_a_slot(&opts, slot)))
                .collect();
            for ((slot, was), heard, gives, on) in was.iter().flat_map(|was| {
                [
                    (was, false, false, On::TheLog),
                    (was, false, true, On::TheLog),
                    (was, false, true, On::ASlot),
                    (was, true, false, On::TheLog),
                    (was, true, true, On::TheLog),
                ]
            }) {
                let (d, s, _) = refused(was, &[], Told::Nobody);
                let first: First = &|d, s, opts| {
                    let held = SlotSyncs::hold(s);
                    let slots = names(d).into_iter().filter(|n| n.starts_with("manifest"));
                    let others: Vec<_> = slots.map(|n| File::open(d.join(n)).unwrap()).collect();
                    let mut l = Life::open(d, opts)?;
                    // Let go ahead of the store, whose drop waits for the thread held.
                    let held = held;
                    assert_ne!(asked_nothing(&l.db), Some(false), "premise: in doubt");
                    held.wait();
                    let n = s.writeback_fails(|n, _| n.starts_with("manifest"));
                    assert!(n > 0, "premise: a page of the slot refused");
                    if heard {
                        for f in &others {
                            let _ = f.sync_all();
                        }
                    }
                    if gives {
                        given_back(d, "manifest");
                    }
                    drop(held);
                    // What the open left to the store's thread is done, or has
                    // failed and is answered by the calls that promise.
                    let _ = l.db.settle();
                    Ok(Some(l))
                };
                let r = kept((&d, &s), &opts, was, on, first);
                let tag = || format!("{policy}, {slot:?}, {heard}, {gives}, {on:?}");
                let lives = arms.arm(&s, tag, r);
                assert!(lives.is_none_or(|n| n == 1), "one life, not {lives:?}");
                drop(s);
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }

    /// Each call the life after a crash makes on the log and the directory, and
    /// where it goes on to a slot each on any file, refused once, a sync for
    /// the device and a write for want of room, over a log the device had taken
    /// and over one it had refused: the call that needed it answers so, or the
    /// store does without, and what a sync says once one answers `Ok` is on the
    /// device.
    fn each_call_refused_once(before: SyncPolicy, after: SyncPolicy) {
        let mut arms = Arms::default();
        let mut anew = BTreeSet::new();
        for left in [Left::Synced, Left::Unsynced] {
            let was = killed(&served(before), left, None);
            let pages = dirty(&was, "wal-");
            for (pages, told, on) in [
                (&pages[..], Told::Nobody, On::TheLog),
                (&pages[..], Told::TheFirst, On::TheLog),
                (&[], Told::Nobody, On::TheLog),
                (&[], Told::Nobody, On::ASlot),
            ] {
                for n in 0.. {
                    let (d, s, held) = refused(&was, pages, told);
                    s.names_stay_lost();
                    let seen = AtomicUsize::new(0);
                    let (root, call) = (d.clone(), Arc::new(Mutex::new(String::new())));
                    let refused = call.clone();
                    s.fault(Box::new(move |what: &str, p: &Path| {
                        // The files a log file is made anew in among them.
                        let log = p == root
                            || ["wal-", "seal-asked", "seal-held"]
                                .iter()
                                .any(|n| name_of(p).starts_with(n));
                        // An ask for pages has no answer to refuse.
                        if !log && on != On::ASlot || what.starts_with("dropped") {
                            return None;
                        }
                        let of_the_device = what.contains("sync") || what == "writeback";
                        let no = match of_the_device || what == "pread" {
                            true => libc::EIO,
                            false => libc::ENOSPC,
                        };
                        (seen.fetch_add(1, Ordering::SeqCst) == n).then(|| {
                            *refused.lock().unwrap() = format!("{what} {}", name_of(p));
                            no
                        })
                    }));
                    let first: First = &|d, s, opts| match Life::open(d, opts) {
                        Err(_) if s.faults() == 1 => Ok(None),
                        l => l.map(Some),
                    };
                    let r = kept((&d, &s), &served(after), &was, on, first);
                    let hit = s.faults() == 1;
                    let call = call.lock().unwrap().clone();
                    if call.contains("seal-asked") || call.contains("seal-held") {
                        anew.insert(call.clone());
                    }
                    let pages = pages.len();
                    let tag = || format!("{left:?}, {pages} pages, {told:?}, {on:?}, {n}: {call}");
                    arms.arm(&s, tag, r);
                    drop((held, s));
                    let _ = std::fs::remove_dir_all(&d);
                    if !hit {
                        assert!(n > 5, "premise: {n} calls");
                        break;
                    }
                }
            }
        }
        // The making, a write, the sync and the rename of each of the two.
        assert!(anew.len() >= 8, "premise: a file made anew: {anew:?}");
    }

    #[test]
    fn a_call_refused_past_a_crash_is_answered_or_done_without() {
        each_call_refused_once(NONE, NONE);
    }

    #[test]
    fn a_call_refused_past_a_crash_of_a_held_log_is_answered_or_done_without() {
        each_call_refused_once(HELD, HELD);
    }

    #[test]
    fn a_call_refused_past_a_crash_under_always_is_answered_or_done_without() {
        each_call_refused_once(NONE, ALWAYS);
    }

    /// The device reads no page of the log from the `n`th read on of those an
    /// open makes its own, for every `n` there is: the open asks the device for
    /// the log, as one that is in no doubt does, and holds every commit.
    #[test]
    fn an_open_that_cannot_read_a_page_of_the_log_asks_the_device() {
        let opts = served(NONE);
        let was = killed(&opts, Left::Unsynced, None);
        for n in 0.. {
            let (d, s, _) = refused(&was, &[], Told::Nobody);
            let seen = AtomicUsize::new(0);
            s.fault(Box::new(move |what: &str, p: &Path| {
                let reads = what == "pread" && name_of(p).starts_with("wal-");
                (reads && seen.fetch_add(1, Ordering::SeqCst) >= n).then_some(libc::EIO)
            }));
            let l = Life::open(&d, &opts).unwrap_or_else(|e| panic!("read {n}: {e}"));
            let hit = s.faults() > 0;
            assert_eq!(l.made, was.made, "read {n}");
            assert_eq!(asked_nothing(&l.db), Some(!hit), "read {n}");
            drop(l.db);
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
            if !hit {
                assert!(n > 2, "premise: {n} reads");
                break;
            }
        }
    }

    /// What an open keeps in memory of a log in doubt is let be of a quarter of
    /// the memory the store may use, and of no more than is left of that: with
    /// less there the open asks the device, and keeps nothing.
    #[test]
    fn an_open_with_no_memory_left_for_the_log_asks_the_device() {
        let was = killed(&served(NONE), Left::Unsynced, None);
        for (memory, doubts) in [(1 << 30, true), (64 << 20, false)] {
            let opts = Options {
                memory_budget: Some(memory),
                ..served(NONE)
            };
            let (d, s, _) = refused(&was, &[], Told::Nobody);
            let l = Life::open(&d, &opts).unwrap();
            assert_eq!(l.made, was.made, "{memory}");
            assert_eq!(asked_nothing(&l.db), Some(doubts), "{memory}");
            drop((l, s));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    // -- what stands ahead of a commit in doubt ------------------------------

    /// The commits a slot covers stand in the log ahead of those behind it, and
    /// a flush names them in the log's last page by the slot's word: no sync of
    /// the log had put their pages on the device, which has refused one. The walk
    /// past the next crash comes to the commits behind the slot through them, so
    /// the first sync answers for their pages too.
    #[test]
    fn a_page_of_commits_a_slot_covers_is_on_the_device_with_the_commits_behind_them() {
        let mut arms = Arms::default();
        for (policy, sync) in [("unsynced", NONE), ("held", HELD)] {
            let opts = served(sync);
            let d = scratch("doubt-covered");
            let s = cutfs::watch(&[&d]);
            let db = Db::create(&d, opts.clone()).unwrap();
            let mut l = Life { db, made: 0 };
            // The first flush syncs the log beside its seal, and none after it.
            l.commits(2);
            l.db.flush().unwrap();
            l.commits(9);
            l.db.flush().unwrap();
            let covered = l.made;
            l.commits(4);
            assert_eq!(logs(&d), [log_file(0)], "premise: one file");
            let was = Killed::new(s.cut(), &opts, l.made, covered);
            drop((l.db, s));
            let _ = std::fs::remove_dir_all(&d);
            let pages = dirty(&was, "wal-");
            assert!(pages.len() > 2, "premise: {policy}: {pages:?}");
            for which in some_of(&pages) {
                for on in [On::TheLog, On::ASlot] {
                    let (d, s, _) = refused(&was, &which, Told::Nobody);
                    let r = kept((&d, &s), &opts, &was, on, &in_doubt);
                    let lives = arms.arm(&s, || format!("{policy}, {which:?}, {on:?}"), r);
                    assert!(lives.is_none_or(|n| n == 1), "one life, not {lives:?}");
                    drop(s);
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
        }
    }

    /// The newest slot damaged, and the one before it whole: the log names what
    /// the damaged one covered, which no sync of the log stands behind. That word
    /// is no proof here of what the device has, so the open asks, and where the
    /// device refused a page of those commits it says that one is missing.
    #[test]
    fn an_open_that_falls_back_to_the_older_slot_asks_the_device() {
        // A flush whose seal alone has what it answers for on the device.
        let opts = Options {
            drain_syncs_beside: false,
            partition_on_flush: false,
            flush_schedules: false,
            ..served(NONE)
        };
        let d = scratch("doubt-older");
        let s = cutfs::watch(&[&d]);
        let db = Db::create(&d, opts.clone()).unwrap();
        let mut l = Life { db, made: 0 };
        let slots = |d: &Path| files_of(d).into_iter().filter(|(n, _)| is_slot(n.as_ref()));
        l.db.settle().unwrap();
        let before: Vec<_> = slots(&d).collect();
        l.commits(11);
        l.db.flush().unwrap();
        let newest: Vec<_> = slots(&d).filter(|slot| !before.contains(slot)).collect();
        let [(newest, held)] = &newest[..] else {
            panic!("premise: one slot of the flush's, not {}", newest.len())
        };
        l.commits(4);
        assert_eq!(logs(&d), [log_file(0)], "premise: one file");
        let was = Killed::new(s.cut(), &opts, l.made, l.made - 4);
        drop((l.db, s));
        let _ = std::fs::remove_dir_all(&d);
        let pages = dirty(&was, "wal-");
        assert!(pages.len() > 2, "premise: {pages:?}");
        for lost in [None, Some(&pages[1])] {
            for damaged in [None, Some(held.len() / 2)] {
                let lost: Vec<_> = lost.cloned().into_iter().collect();
                let (d, s, _) = refused(&was, &lost, Told::Nobody);
                if let Some(at) = damaged {
                    let mut bytes = held.clone();
                    bytes[at] ^= 1;
                    std::fs::write(d.join(newest), bytes).unwrap();
                }
                let tag = format!("{lost:?} lost, the slot damaged at {damaged:?}");
                match Life::open(&d, &opts) {
                    Ok(l) => {
                        assert!(lost.is_empty() || damaged.is_none(), "{tag}: opened");
                        assert_eq!(l.made, was.made, "{tag}");
                        assert_eq!(asked_nothing(&l.db), Some(damaged.is_none()), "{tag}");
                    }
                    Err(e) => {
                        assert!(!lost.is_empty() && damaged.is_some(), "{tag}: {e}");
                        assert!(e.contains("is missing"), "{tag}: {e}");
                    }
                }
                drop(s);
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }

    /// A log every commit of which a sync covered, by its own word, and a last
    /// file that holds none yet: a commit began it as it filled the one before.
    /// No sync covered that file's one page, which the device has refused, and a
    /// page whose first write failed may read as zeroes whatever is written over
    /// it and synced: so no life after goes on in it.
    #[test]
    fn a_log_file_begun_and_never_committed_to_takes_no_commit_of_a_life_after() {
        let mut arms = Arms::default();
        let opts = served(ALWAYS);
        let d = scratch("doubt-begun");
        let s = cutfs::watch(&[&d]);
        let db = Db::create(&d, opts.clone()).unwrap();
        let mut l = Life { db, made: 0 };
        l.db.hold_seal_landing(true);
        while !d.join(log_file(1)).exists() {
            assert!(l.made < 300, "premise: the log goes on in its next file");
            l.commits(1);
        }
        let was = Killed::new(s.cut(), &opts, l.made, l.made);
        l.db.hold_seal_landing(false);
        drop((l.db, s));
        let _ = std::fs::remove_dir_all(&d);
        let pages = dirty(&was, &log_file(1));
        assert_eq!(pages, [(log_file(1), 0)], "premise: its header alone");
        for (which, told, cache, on, first) in [
            (
                &pages[..],
                Told::Nobody,
                Cache::Gives,
                On::TheLog,
                &in_doubt as First,
            ),
            (
                &pages[..],
                Told::Nobody,
                Cache::Keeps,
                On::TheLog,
                &in_doubt,
            ),
            (&pages[..], Told::Nobody, Cache::Gives, On::ASlot, &in_doubt),
            (
                &pages[..],
                Told::Nobody,
                Cache::Gives,
                On::TheLog,
                &once_more,
            ),
            (
                &pages[..],
                Told::TheFirst,
                Cache::Gives,
                On::TheLog,
                &in_doubt,
            ),
            (&[], Told::Nobody, Cache::Gives, On::TheLog, &in_doubt),
        ] {
            let (d, s, held) = refused(&was, which, told);
            cache.is_so(&d, &s, "wal-");
            let r = kept((&d, &s), &opts, &was, on, first);
            let tag = || format!("{} pages, {told:?}, {cache:?}, {on:?}", which.len());
            let lives = arms.arm(&s, tag, r);
            assert!(lives.is_none_or(|n| n == 1), "one life, not {lives:?}");
            drop((held, s));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// The cache gives up the first page of a log file, which the device had
    /// refused, while the open reads the files behind it: the open has that page
    /// as its own by then, as it has every page in doubt before it goes by what
    /// one says, and holds every commit.
    #[test]
    fn a_page_the_cache_gives_up_as_the_open_reads_on_takes_no_commit() {
        for (policy, sync) in [("unsynced", NONE), ("always", ALWAYS)] {
            let was = killed(&served(NONE), Left::Unsynced, None);
            let pages = dirty(&was, "wal-");
            let (file, first) = pages[0].clone();
            assert_eq!(first, 0, "premise: {pages:?}");
            let (d, s, _) = refused(&was, &pages[..1], Told::Nobody);
            let gone = Arc::new(AtomicUsize::new(0));
            let (n, at, mine) = (gone.clone(), d.clone(), file.clone());
            s.before_sync(Arc::new(move |_: &str, p: &Path| {
                let name = name_of(p);
                if name.starts_with("wal-") && name > mine && n.fetch_add(1, Ordering::SeqCst) == 0
                {
                    given_back(&at, &mine);
                }
            }));
            let r = kept((&d, &s), &served(sync), &was, On::TheLog, &|d, _, opts| {
                let l = Life::open(d, opts)?;
                assert!(gone.load(Ordering::SeqCst) > 0, "premise: given up");
                if l.made != was.made {
                    return Err(format!("{} commits, of {}", l.made, was.made));
                }
                assert_ne!(asked_nothing(&l.db), Some(false), "premise: in doubt");
                Ok(Some(l))
            });
            let lives = Arms::default().arm(&s, || policy.to_string(), r);
            assert_eq!(lives, Some(1), "{policy}");
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// A flush past the open has a segment hold what the open found, and that
    /// segment's own sync: the device is asked for no file of the log, and nothing
    /// of one is read back.
    #[test]
    fn a_flush_of_what_an_open_found_asks_for_none_of_the_log() {
        for left in [Left::Synced, Left::Torn] {
            let opts = served(NONE);
            let was = killed(&opts, left, None);
            let (d, s, _) = refused(&was, &dirty(&was, "wal-"), Told::Nobody);
            let found = logs(&d);
            let mut l = in_doubt(&d, &s, &opts).unwrap().unwrap();
            l.db.flush().unwrap();
            assert_eq!(l.db.seal_waits().doubt_asked, 0, "{left:?}");
            let of_found = |t: &String| found.iter().any(|n| t.contains(n));
            let asks = |t: &String| t.contains(" dropped(") && of_found(t);
            let asked: Vec<_> = s.trail().into_iter().filter(asks).collect();
            assert_eq!(asked, [""; 0], "{left:?}");
            s.cut_now();
            drop(l.db);
            s.restore(Mode::Drop);
            assert_eq!(Life::open(&d, &opts).unwrap().made, l.made, "{left:?}");
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// A sync that the device refuses with every page of the file on it already,
    /// in a cache of its own maybe, says so of what no read of the pages back can
    /// see. A log file found, or the slot taken, is asked for once more, since the
    /// first error may be of a writeback nobody was told of; and refused again it
    /// is the answer of the call, and the store's until it is opened again.
    #[test]
    fn a_sync_refused_is_asked_for_once_more_and_then_answered() {
        let mut arms = Arms::default();
        for (policy, sync) in [("unsynced", NONE), ("held", HELD)] {
            let opts = served(sync);
            for (start, was) in [
                ("wal-", killed(&opts, Left::Unsynced, None)),
                ("manifest", killed_at_a_slot(&opts, Slot::Written)),
            ] {
                for times in [1, 2] {
                    let (d, s, _) = refused(&was, &[], Told::Nobody);
                    for n in names(&d).iter().filter(|n| n.starts_with(start)) {
                        let f = File::open(d.join(n)).unwrap();
                        let flags = libc::SYNC_FILE_RANGE_WRITE | libc::SYNC_FILE_RANGE_WAIT_AFTER;
                        // SAFETY: a call on a descriptor held open.
                        let r = unsafe { libc::sync_file_range(f.as_raw_fd(), 0, 0, flags) };
                        assert_eq!(r, 0, "premise: written back");
                    }
                    let asked = AtomicUsize::new(0);
                    s.fault(Box::new(move |what: &str, p: &Path| {
                        let of = what == "fdatasync" && name_of(p).starts_with(start);
                        (of && asked.fetch_add(1, Ordering::SeqCst) < times).then_some(libc::EIO)
                    }));
                    let r = kept((&d, &s), &opts, &was, On::TheLog, &in_doubt);
                    let tag = || format!("{policy}, {start}, refused {times} times");
                    let lives = arms.arm(&s, tag, r);
                    let as_often = lives.is_none_or(|n| n == times);
                    assert!(as_often, "{policy}, {start}, {times}: {lives:?} lives");
                    drop(s);
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
        }
    }

    /// Past as many log files as crashes may leave, beside a second entry of a file
    /// that a failed sync of the directory left (`.guard`), and where the log comes
    /// to over a quarter of the memory stated, an open has the device take the log:
    /// and asks it before it has read the log once.
    #[test]
    fn an_open_that_is_to_ask_the_device_asks_before_it_reads_the_log() {
        for why in ["files", "a guard", "memory"] {
            let mut opts = served(NONE);
            let was = killed(&opts, Left::Synced, None);
            let (d, s, _) = refused(&was, &[], Told::Nobody);
            let (mut made, mut lives) = (was.made, 0);
            let more = |lives: usize| match why {
                "files" => logs(&d).len() < 8,
                "memory" => lives < 2,
                _ => false,
            };
            while more(lives) {
                let mut l = in_doubt(&d, &s, &opts).unwrap().unwrap();
                l.db.hold_seal_landing(true);
                if why == "memory" && lives == 0 {
                    l.db.put(b"~much", &vec![0; 5 << 20]);
                    l.db.commit().unwrap();
                }
                l.commits(1);
                (made, lives) = (l.made, lives + 1);
                let at = s.cut();
                l.db.hold_seal_landing(false);
                drop(l.db);
                s.kill_at(&at);
            }
            match why {
                "a guard" => {
                    let last = d.join(log_file(2));
                    std::fs::hard_link(&last, d.join(log_file(2) + ".guard")).unwrap();
                }
                // The least that may be stated.
                "memory" => opts.memory_budget = Some(16 << 20),
                _ => (),
            }
            let from = s.trail().len();
            let l = Life::open(&d, &opts).unwrap();
            assert_eq!(l.made, made, "{why}");
            assert_eq!(asked_nothing(&l.db), Some(false), "{why}: asked");
            let of_log = |t: &&String| t.contains("/wal-");
            let first = s.trail()[from..].iter().find(of_log).cloned().unwrap();
            assert!(first.contains(" dropped("), "{why}: the first is {first}");
            drop((l, s));
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// An open in doubt asks the device for nothing: the caller's thread syncs no
    /// file and no name, and gives no page back to be read again. Of each file it
    /// asks once for an error of a writeback nobody was told of, of a page past the
    /// file's end, which waits for none. But for a segment's ordered index, which
    /// is written behind no sync and taken from the device as ever.
    #[test]
    fn an_open_in_doubt_waits_for_no_device() {
        for (policy, sync) in [("unsynced", NONE), ("held", HELD)] {
            let opts = served(sync);
            let log = [Left::Synced, Left::Torn, Left::Sealed, Left::Unsynced];
            let log = log.map(|left| (format!("{left:?}"), killed(&opts, left, None)));
            let slot = [Slot::Written, Slot::Passed, Slot::Alone];
            let slot = slot.map(|slot| (format!("{slot:?}"), killed_at_a_slot(&opts, slot)));
            for (how, was) in log.iter().chain(&slot) {
                let (d, s, _) = refused(was, &[], Told::Nobody);
                s.room(Some(1 << 40));
                let files = names(&d).len();
                // SAFETY: a call of no argument, which fails for no one.
                let mine = format!(" t{} ", unsafe { libc::gettid() });
                let l = in_doubt(&d, &s, &opts).unwrap().unwrap();
                let mut asks = s.trail();
                asks.retain(|t| t.contains(&mine) && !t.ends_with(".oidx"));
                asks.retain(|t| t.contains("sync") || t.contains(" dropped("));
                let old = asks
                    .iter()
                    .filter(|t| t.contains(" sync_file_range "))
                    .count();
                assert!(
                    old == asks.len() && old <= files,
                    "{policy}, {how}: of {files} files: {asks:#?}"
                );
                drop((l, s));
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
    // -- short lives -------------------------------------------------------

    /// Lives in a row that commit three times each and sync nothing themselves,
    /// two of every three killed before their step `n` and the third past its
    /// last, for every `n` a life has. The open past a kill holds every commit
    /// that had returned, or of a held log every one the open before it held,
    /// and one in flight whole or not at all. The power gone at the same moment
    /// leaves what a sync had covered, and of what had returned all but the
    /// last `loses`. Then a life that syncs, and the power gone behind it:
    /// every commit is there.
    fn short_lives(sync: SyncPolicy, loses: usize) {
        let opts = served(sync);
        let was = killed(&opts, Left::Synced, None);
        let to = scratch("doubt-cut");
        let mut doubted = 0;
        for n in 1.. {
            let d = scratch("doubt-lives");
            let s = cutfs::watch(&[&d]);
            s.kill_at(&was.at);
            // How many commits the next open holds, at the least and at the
            // most, and how many of them had returned.
            let (mut least, mut most, mut returned) = (was.written, was.made, was.made);
            let mut reached = false;
            for life in 0..LIVES {
                let tag = &format!("{sync:?}, step {n}, life {life}");
                if life % 3 != 2 {
                    s.cut_at(n);
                }
                let mut l = Life::open(&d, &opts).unwrap_or_else(|e| panic!("{tag}: {e}"));
                doubted += usize::from(asked_nothing(&l.db) != Some(false));
                let held = l.made;
                assert!(
                    (least..=most).contains(&held),
                    "{tag}: {held} commits, of {least} to {most}"
                );
                (least, most) = (held, held);
                if !s.taken() {
                    returned = held;
                }
                while l.made < held + 3 && !s.taken() {
                    most += 1;
                    l.commits(1);
                    if !s.taken() {
                        returned = l.made;
                    }
                }
                if sync != SyncPolicy::Explicit {
                    least = least.max(returned);
                }
                reached |= s.taken();
                let at = s.cut();
                drop(l.db);
                at.lay(Mode::Drop, emptied(&to));
                let m = Life::open(&to, &opts);
                let m = m
                    .unwrap_or_else(|e| panic!("{tag}: the power gone: {e}"))
                    .made;
                let kept = was.synced.max(returned.saturating_sub(loses));
                assert!(
                    (kept..=most).contains(&m),
                    "{tag}: the power gone: {m} commits, of {kept} to {most}"
                );
                s.kill_at(&at);
            }
            let tag = &format!("{sync:?}, step {n}, the last life");
            let mut l = Life::open(&d, &opts).unwrap_or_else(|e| panic!("{tag}: {e}"));
            assert!((least..=most).contains(&l.made), "{tag}: {}", l.made);
            l.commits(2);
            l.db.sync().unwrap();
            s.cut_now();
            drop(l.db);
            s.restore(Mode::Drop);
            let next = Life::open(&d, &opts).unwrap_or_else(|e| panic!("{tag}: {e}"));
            assert_eq!(next.made, l.made, "{tag}: the power gone");
            drop((next, s));
            let _ = std::fs::remove_dir_all(&d);
            if !reached {
                assert!(n > 5, "premise: a life has steps: {n}");
                assert!(doubted > n as usize, "premise: in doubt: {doubted}");
                break;
            }
        }
        let _ = std::fs::remove_dir_all(&to);
    }

    /// More lives than an open keeps log files of one each.
    const LIVES: usize = 11;

    #[test]
    fn many_short_lives_lose_nothing_to_a_kill_nor_what_a_sync_covered_to_a_cut() {
        short_lives(NONE, usize::MAX);
    }

    #[test]
    fn many_short_lives_of_a_held_log_lose_nothing_an_open_answered_to_a_kill() {
        short_lives(HELD, usize::MAX);
    }

    /// Whichever lives made them, a cut takes the last four commits at the
    /// most.
    #[test]
    fn many_short_lives_of_a_store_that_syncs_each_fourth_commit_lose_four_to_a_cut() {
        short_lives(SyncPolicy::EveryN(4), 4);
    }

    #[test]
    fn many_short_lives_under_always_lose_nothing_that_returned() {
        short_lives(ALWAYS, 0);
    }

    // -- a run beside the log found -----------------------------------------

    /// Batch `i` of keys in their order above every other the history has,
    /// which a store may write as a run of ordered ingest.
    fn commit_in_order(db: &mut Db, i: usize) -> supdb::Result<()> {
        for j in 0..IN_ORDER {
            db.put(format!("~{i:04}-{j:02}").as_bytes(), &[b'~'; 60]);
        }
        db.commit()
    }

    const IN_ORDER: usize = 20;

    /// How many of those batches the store holds: the first so many, each
    /// whole.
    fn in_order(db: &Reader) -> Result<usize, String> {
        let mut got = Vec::new();
        let mut each =
            |k: &[u8], v: &[u8]| got.push((String::from_utf8_lossy(k).into_owned(), v.len()));
        db.scan(b"~", usize::MAX, kv(&mut each))
            .map_err(|e| format!("a scan: {e}"))?;
        let n = got.len() / IN_ORDER;
        let of = |i| (0..IN_ORDER).map(move |j| (format!("~{i:04}-{j:02}"), 60));
        match got == (0..n).flat_map(of).collect::<Vec<_>>() {
            true => Ok(n),
            false => Err(format!("{} keys in order, and no {n} batches", got.len())),
        }
    }

    /// Batches in key order that the life after a crash writes as a run of
    /// ordered ingest, in a file beside the log it found. The kernel may write
    /// that file back and not the log's: the open past a cut holds a batch of
    /// the run only behind every commit before it, and refuses no store for it.
    #[test]
    fn a_run_past_a_crash_outlives_no_commit_before_it() {
        for (before, sync, loses) in [
            (NONE, NONE, false),
            (NONE, NONE, true),
            (HELD, HELD, false),
            (NONE, ALWAYS, true),
        ] {
            let was = killed(&served(before), Left::Synced, None);
            let pages = match loses {
                true => dirty(&was, "wal-"),
                false => Vec::new(),
            };
            let (d, s, _) = refused(&was, &pages, Told::Nobody);
            let opts = Options {
                direct_ingest: true,
                direct_puts: true,
                ..served(sync)
            };
            s.mark(was.synced as u64);
            s.cut_each();
            let mut l = Life::open(&d, &opts).unwrap();
            assert_ne!(asked_nothing(&l.db), Some(false), "premise: in doubt");
            let n = l.made;
            if sync == SyncPolicy::Always {
                s.mark(n as u64);
            }
            // A run opens over no key that is not in a table frozen before it.
            l.db.hold_seal_landing(true);
            l.db.seal().unwrap();
            for i in 0..6 {
                commit_in_order(&mut l.db, i).unwrap();
                if i == 2 {
                    l.db.sync().unwrap();
                }
                if i == 2 || sync == SyncPolicy::Always {
                    s.mark((n + i + 1) as u64);
                }
            }
            assert!(l.db.live_ordered(), "premise: a run");
            l.db.hold_seal_landing(false);
            l.db.close().unwrap();
            s.mark(n as u64 + 6);
            let cuts = s.cuts();
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
            let to = scratch("doubt-cut");
            let mut met: HashMap<Files, usize> = HashMap::new();
            let mut runs = 0;
            for (i, c) in cuts.iter().enumerate() {
                for leaves in [
                    Leaves::Nothing,
                    Leaves::Some(13 * i as u64 + 5),
                    Leaves::Only("direct-"),
                    Leaves::Only("wal-"),
                ] {
                    leaves.lay(c, &to);
                    let tag = || format!("{sync:?}: cut before {:?}, {leaves:?}", c.step());
                    let laid = files_of(&to);
                    let all = match met.get(&laid) {
                        Some(&all) => all,
                        None => {
                            let l = Life::open(&to, &opts);
                            let l = l.unwrap_or_else(|e| panic!("{}: {e}", tag()));
                            let m = in_order(&l.db).unwrap_or_else(|e| panic!("{}: {e}", tag()));
                            let behind = m == 0 || l.made == n;
                            assert!(behind, "{}: {m} batches behind {} commits", tag(), l.made);
                            runs += usize::from(m > 0);
                            met.insert(laid, l.made + m);
                            l.made + m
                        }
                    };
                    let promised = c.mark as usize;
                    assert!(
                        (promised..=n + 6).contains(&all),
                        "{}: {all} commits, {promised} promised",
                        tag()
                    );
                }
            }
            assert!(runs > 4, "premise: {runs} cuts left some of the run");
            let _ = std::fs::remove_dir_all(&to);
        }
    }

    // -- a log its own life synced whole -----------------------------------

    /// The syncs of the log's files made so far.
    fn log_syncs(s: &Session) -> usize {
        let of_log = |t: &&String| {
            let mut words = t.split(' ').skip(2);
            words
                .next()
                .is_some_and(|w| matches!(w, "fsync" | "fdatasync"))
                && t.contains("/wal-")
        };
        s.trail().iter().filter(of_log).count()
    }

    /// A store killed between two commits under `Always`: a sync has covered
    /// each it holds, so the open owes the log none
    /// (`AN_OPEN_SYNCS_A_SYNCED_LOG`), and what it answers is on the device as
    /// it returns either way.
    #[test]
    fn an_open_under_always_past_a_kill_between_commits_answers_what_is_on_the_device() {
        let opts = served(ALWAYS);
        for left in [Left::Synced, Left::Sealed, Left::Ended] {
            let was = killed(&opts, left, None);
            assert_eq!(was.synced, was.made, "premise: each commit synced");
            let (d, s, _) = refused(&was, &[], Told::Nobody);
            let l = Life::open(&d, &opts).unwrap();
            let n = log_syncs(&s);
            assert_eq!(n > 0, AN_OPEN_SYNCS_A_SYNCED_LOG, "{left:?}: {n} syncs");
            assert_ne!(asked_nothing(&l.db), Some(false), "{left:?}");
            assert_eq!(l.made, was.made, "{left:?}");
            s.cut_now();
            drop(l.db);
            s.restore(Mode::Drop);
            assert_eq!(Life::open(&d, &opts).unwrap().made, was.made, "{left:?}");
            drop(s);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// Killed before each step of its commits under `Always`, a store opens
    /// with all that had returned, and the one in flight whole or not at all:
    /// and what the open answers is on the device as it returns, the one in
    /// flight too where it answers that.
    #[test]
    fn a_batch_in_flight_under_always_is_answered_only_from_the_device() {
        let opts = served(ALWAYS);
        let d = scratch("doubt-first");
        let s = cutfs::watch(&[&d]);
        let (mut l, _) = first_life(&d, &opts, Left::Synced);
        s.mark(l.made as u64);
        s.cut_each();
        for _ in 0..8 {
            l.commits(1);
            s.mark(l.made as u64);
        }
        let cuts = s.cuts();
        l.db.hold_seal_landing(false);
        drop((l.db, s));
        let _ = std::fs::remove_dir_all(&d);
        let (mut without, mut with, mut doubted) = (0, 0, 0);
        let (d, to) = (scratch("doubt-flight"), scratch("doubt-cut"));
        for (i, c) in cuts.iter().enumerate() {
            let tag = &format!("killed before {:?}", c.step());
            let s = cutfs::watch(&[&d]);
            s.unwritten_stays();
            s.kill_at(c);
            let l = Life::open(&d, &opts).unwrap_or_else(|e| panic!("{tag}: {e}"));
            doubted += usize::from(asked_nothing(&l.db) != Some(false));
            let returned = c.mark as usize;
            match l.made {
                n if n == returned => without += 1,
                n if n == returned + 1 => with += 1,
                n => panic!("{tag}: {n} commits, {returned} had returned"),
            }
            let at = s.cut();
            drop(l.db);
            for mode in [Mode::Drop, Mode::Tear(17 * i as u64 + 3)] {
                at.lay(mode, emptied(&to));
                let n = Life::open(&to, &opts).unwrap_or_else(|e| panic!("{tag}, {mode:?}: {e}"));
                assert_eq!(n.made, l.made, "{tag}, {mode:?}: what the open answered");
            }
        }
        assert!(without > 6 && with > 6, "premise: {without}, {with}");
        assert!(doubted > cuts.len() / 2, "premise: in doubt: {doubted}");
        for d in [d, to] {
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    // -- a copy ------------------------------------------------------------

    /// The directory of a killed store copied, and both opened: each holds what
    /// the other does, goes on alone, and has what its sync answered on the
    /// device. The copy is made by whoever restores or moves a store, and synced
    /// by them.
    #[test]
    fn a_copy_of_a_killed_store_and_the_store_go_on_each_alone() {
        for (policy, sync) in POLICIES {
            for left in [Left::Synced, Left::Torn, Left::Sealed, Left::Ended] {
                let tag = &format!("{policy}, {left:?}");
                let opts = served(sync);
                let was = killed(&opts, left, None);
                let (d, s, _) = refused(&was, &[], Told::Nobody);
                let to = scratch("doubt-copy");
                let t = cutfs::watch(&[&to]);
                for n in names(&d) {
                    std::fs::copy(d.join(&n), to.join(&n)).unwrap();
                    File::open(to.join(&n)).unwrap().sync_all().unwrap();
                }
                File::open(&to).unwrap().sync_all().unwrap();
                let mut one = Life::open(&d, &opts).unwrap();
                let mut two = Life::open(&to, &opts).unwrap();
                for l in [&one, &two] {
                    assert_ne!(asked_nothing(&l.db), Some(false), "premise: in doubt");
                }
                assert_eq!(one.made, two.made, "{tag}");
                assert!((was.written..=was.made).contains(&one.made), "{tag}");
                one.commits(3);
                two.commits(1);
                two.db.sync().unwrap();
                one.db.sync().unwrap();
                for (l, s, d) in [(one, s, d), (two, t, to)] {
                    s.cut_now();
                    drop(l.db);
                    s.restore(Mode::Drop);
                    let next = Life::open(&d, &opts);
                    let next = next.unwrap_or_else(|e| panic!("{tag}: {e}"));
                    assert_eq!(next.made, l.made, "{tag}");
                    drop((next, s));
                    let _ = std::fs::remove_dir_all(&d);
                }
            }
        }
    }

    /// Nothing writes a log file of commits in doubt between the open and the sync
    /// that asks the device for them, nor cuts what a kill left behind its last
    /// commit: a page written behind that sync would be read back out of the
    /// device's own cache, which a power cut takes. The store's own thread has done
    /// by then all that the open left to it. Under `Always` that sync is the open's
    /// own, and what stands behind the last commit, which a kill cut short or a
    /// file written over still held, is cut past it. That sync lays the file's own
    /// length first, for the filesystem that has it no longer than what it could
    /// write.
    #[test]
    fn a_log_file_in_doubt_is_written_by_nothing_ahead_of_the_sync_that_asks_for_it() {
        for sync in [NONE, ALWAYS] {
            for left in [Left::Synced, Left::Torn, Left::Unsynced] {
                let tag = format!("{sync:?}, {left:?}");
                let was = killed(&served(NONE), left, None);
                let (d, s, _) = refused(&was, &[], Told::Nobody);
                let pages = dirty(&was, "wal-");
                let doubted = |n: &str| pages.iter().any(|(m, _)| m == n);
                let mut found = files_of(&d);
                found.retain(|(n, _)| doubted(n));
                assert!(found.len() > 1, "premise, {tag}: {}", found.len());
                // The writes of each such file ahead of the last ask for it, or
                // any where it was not asked for; but for the length its sync
                // lays, the step before it in the file.
                let writes = || {
                    let step = |t: String| {
                        let mut words = t.split(' ').skip(2);
                        let what = words.next().unwrap().to_owned();
                        (what, name_of(Path::new(words.next().unwrap_or(""))))
                    };
                    let steps: Vec<_> = s.trail().into_iter().map(step).collect();
                    let asks = |(what, _): &(String, String)| what.starts_with("dropped");
                    let asked = |n: &str| steps.iter().rposition(|t| asks(t) && t.1 == n);
                    let laid = |i: usize| {
                        let next = steps[i + 1..].iter().find(|t| t.1 == steps[i].1);
                        steps[i].0 == "ftruncate" && next.is_some_and(|t| t.0 == "fdatasync")
                    };
                    let write = |(i, t): (usize, &(String, String))| {
                        let reads =
                            matches!(&*t.0, "fdatasync" | "sync_file_range") || asks(t) || laid(i);
                        let ahead = asked(&t.1).is_none_or(|last| i < last);
                        (!reads && doubted(&t.1) && ahead).then(|| format!("{} {}", t.0, t.1))
                    };
                    steps
                        .iter()
                        .enumerate()
                        .filter_map(write)
                        .collect::<Vec<_>>()
                };
                let mut l = in_doubt(&d, &s, &served(sync)).unwrap().unwrap();
                l.db.settle().unwrap();
                assert_eq!(writes(), [""; 0], "{tag}: by the open and behind it");
                l.db.hold_seal_landing(true);
                l.commits(2);
                l.db.sync().unwrap();
                assert_eq!(writes(), [""; 0], "{tag}: and by the sync");
                for (n, b) in &found {
                    let now = std::fs::read(d.join(n)).unwrap();
                    let cut = sync == ALWAYS && b.starts_with(&now);
                    assert!(now == *b || cut, "{tag}: {n} is as the kill left it");
                }
                l.db.hold_seal_landing(false);
                drop((l.db, s));
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }

    // -- a file made anew --------------------------------------------------

    /// A sync that makes a log file anew under its name while the landing of the
    /// seal that took it retires the file leaves none under that name: nothing
    /// would come to remove it, and the slot covers all it holds.
    #[test]
    fn a_log_file_retired_while_a_sync_makes_it_anew_stays_gone() {
        let opts = served(NONE);
        let was = killed(&opts, Left::Synced, None);
        let (d, s, _) = refused(&was, &dirty(&was, "wal-"), Told::Nobody);
        let mut l = in_doubt(&d, &s, &opts).unwrap().unwrap();
        // The segment's sync waits for the copy's, and the copy's for the landing
        // to have retired every file the open found.
        let found: Vec<PathBuf> = logs(&d).iter().map(|n| d.join(n)).collect();
        let copied = Arc::new(AtomicUsize::new(0));
        let (n, files) = (copied.clone(), found[..found.len() - 1].to_vec());
        let me = std::thread::current().id();
        s.before_ticket(Arc::new(move |what: &str, p: &Path| {
            let name = name_of(p);
            if what.contains("sync") && name.starts_with("seg-") {
                common::wait_for("a copy", || n.load(Ordering::SeqCst) > 0);
            }
            if name == "seal-asked.tmp" && std::thread::current().id() == me {
                n.fetch_add(1, Ordering::SeqCst);
                common::wait_for("the files retired", || files.iter().all(|f| !f.exists()));
            }
        }));
        l.commits(1);
        l.db.seal().unwrap();
        l.commits(1);
        l.db.sync().unwrap();
        assert!(copied.load(Ordering::SeqCst) > 0, "premise: made anew");
        assert!(l.db.seal_waits().doubt_anew > 0, "premise: and counted");
        for f in &found[..found.len() - 1] {
            assert!(!f.exists(), "{} is back", f.display());
        }
        s.cut_now();
        drop(l.db);
        s.restore(Mode::Drop);
        assert_eq!(Life::open(&d, &opts).unwrap().made, l.made);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A copy that a kill left half made stands under the name this life's first
    /// sync makes its own under: the sweep of what a kill left, which goes beside
    /// that sync, takes none of this life's.
    #[test]
    fn the_sweep_of_what_a_kill_left_takes_no_copy_a_sync_is_making() {
        let opts = served(NONE);
        let was = killed(&opts, Left::Synced, None);
        let (d, s, _) = refused(&was, &dirty(&was, "wal-"), Told::Nobody);
        // Of the two the sweep takes the second last.
        let left = ["seal-asked.tmp", "seal-z.tmp"].map(|n| d.join(n));
        for p in &left {
            std::fs::write(p, b"half made").unwrap();
        }
        // The sweep follows a slot's sync, which waits for the copy, and the copy
        // waits for the sweep.
        let copied = Arc::new(AtomicBool::new(false));
        let (c, last) = (copied.clone(), left[1].clone());
        let me = std::thread::current().id();
        s.before_ticket(Arc::new(move |_: &str, p: &Path| {
            let mine = std::thread::current().id() == me;
            if is_slot(p) && !mine {
                common::wait_for("a copy", || c.load(Ordering::SeqCst));
            } else if mine && name_of(p) == "seal-asked.tmp" && !c.load(Ordering::SeqCst) {
                assert!(last.exists(), "premise: the sweep is to come");
                c.store(true, Ordering::SeqCst);
                common::wait_for("the sweep", || !last.exists());
            }
        }));
        let mut l = in_doubt(&d, &s, &opts).unwrap().unwrap();
        l.commits(1);
        l.db.sync().unwrap();
        assert!(copied.load(Ordering::SeqCst), "premise: made anew");
        l.commits(1);
        l.db.sync().unwrap();
        for p in &left {
            assert!(!p.exists(), "{} is left", p.display());
        }
        s.cut_now();
        drop(l.db);
        s.restore(Mode::Drop);
        assert_eq!(Life::open(&d, &opts).unwrap().made, l.made);
        drop(s);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A copy that a kill left half made may be owed the error of a write that
    /// nobody has heard of. An open that asks the device, and makes a copy under
    /// that name, answers no such error: its copy is a file of its own.
    #[test]
    fn a_copy_a_kill_left_tells_the_next_none_of_its_errors() {
        const COPY: &str = "seal-held.tmp";
        let opts = Options {
            open_in_doubt: false,
            ..served(NONE)
        };
        let was = killed(&opts, Left::Unsynced, None);
        let (d, s, _) = refused(&was, &[], Told::Nobody);
        std::fs::write(d.join(COPY), b"half made").unwrap();
        assert_eq!(s.writeback_fails(|n, _| n == COPY), 1, "premise");
        s.keep_pages();
        let l = Life::open(&d, &opts).unwrap();
        assert_eq!(l.made, was.made);
        let copied = |l: &String| l.contains("rename") && l.contains(COPY);
        assert!(s.trail().iter().any(copied), "premise: a file made anew");
        drop((l, s));
        let _ = std::fs::remove_dir_all(&d);
    }

    // -- the layer ---------------------------------------------------------

    /// The layer's rules for a page whose writeback failed: which of the calls
    /// after it put the page on the device.
    mod layer {
        use super::*;
        use std::io::{IoSlice, Seek, SeekFrom, Write};
        use std::os::unix::fs::FileExt;

        /// A directory watched, and in it a file of three pages, `first` synced
        /// and all three written over with `b` since.
        fn a_file(first: usize) -> (PathBuf, Session, PathBuf) {
            let d = scratch("doubt-layer");
            let s = cutfs::watch(&[&d]);
            let p = d.join("f");
            let f = File::create(&p).unwrap();
            (&f).write_all(&vec![b'a'; first * 4096]).unwrap();
            f.sync_all().unwrap();
            File::open(&d).unwrap().sync_all().unwrap();
            f.write_all_at(&[b'b'; 3 * 4096], 0).unwrap();
            (d, s, p)
        }

        /// The first byte of each page of `p`.
        fn pages(p: &Path) -> String {
            let b = std::fs::read(p).unwrap();
            b.chunks(4096).map(|p| p[0] as char).collect()
        }

        /// What the power gone leaves of each page, a zero as `0`.
        fn left(s: &Session, p: &Path) -> String {
            s.cut_now();
            s.restore(Mode::Drop);
            pages(p).replace('\0', "0")
        }

        fn second_page_fails(s: &Session) {
            assert_eq!(s.writeback_fails(|_, i| i == 1), 1);
        }

        /// Whether a sync through a descriptor of its own answers `Ok`: one is
        /// told of what failed before it was opened where nobody has been.
        fn synced(p: &Path) -> bool {
            File::open(p).unwrap().sync_all().is_ok()
        }

        #[test]
        fn a_lost_page_is_lost_until_it_is_written_again_whatever_with() {
            type Again = fn(&File);
            let again: [(&str, Again); 5] = [
                ("no write", |_| {}),
                ("pwrite", |f| f.write_all_at(&[b'b'; 4096], 4096).unwrap()),
                ("one byte", |f| f.write_all_at(b"b", 5000).unwrap()),
                ("write", |mut f| {
                    f.seek(SeekFrom::Start(4096)).unwrap();
                    f.write_all(&[b'b'; 4096]).unwrap();
                }),
                ("writev", |mut f| {
                    f.seek(SeekFrom::Start(4096)).unwrap();
                    let halves = [IoSlice::new(&[b'b'; 2048]), IoSlice::new(&[b'b'; 2048])];
                    assert_eq!(f.write_vectored(&halves).unwrap(), 4096);
                }),
            ];
            for (what, write) in again {
                let (_, s, p) = a_file(3);
                // The error goes with the last descriptor: one stays open.
                let f = File::options().write(true).open(&p).unwrap();
                second_page_fails(&s);
                assert_eq!(pages(&p), "bbb", "it reads as it was written");
                assert!(!synced(&p), "the first to ask is told");
                write(&f);
                assert!(synced(&p), "and nobody after");
                let want = if what == "no write" { "bab" } else { "bbb" };
                assert_eq!(left(&s, &p), want, "{what}");
            }
        }

        /// A failure after the page was written again takes that as well.
        #[test]
        fn a_page_fails_as_often_as_the_device_refuses_it() {
            let (_d, s, p) = a_file(3);
            let f = File::options().write(true).open(&p).unwrap();
            second_page_fails(&s);
            f.write_all_at(&[b'c'; 4096], 4096).unwrap();
            second_page_fails(&s);
            assert_eq!(pages(&p), "bcb");
            assert!(!synced(&p) && synced(&p));
            assert_eq!(left(&s, &p), "bab");
        }

        /// On ext4 a page whose first write failed stays off the device,
        /// written again and synced, until it is given back and written after
        /// that.
        #[test]
        fn a_page_never_yet_on_the_device_is_lost_until_it_is_given_back() {
            for (stays, gives) in [(false, false), (true, false), (true, true)] {
                let (d, s, p) = a_file(1);
                if stays {
                    s.unwritten_stays();
                }
                second_page_fails(&s);
                assert!(!synced(&p));
                if gives {
                    given_back(&d, "f");
                    assert_eq!(pages(&p), "b\0b", "the device's");
                }
                let f = File::options().write(true).open(&p).unwrap();
                f.write_all_at(&[b'b'; 4096], 4096).unwrap();
                assert!(synced(&p));
                assert_eq!(pages(&p), "bbb");
                let want = if stays && !gives { "b0b" } else { "bbb" };
                assert_eq!(left(&s, &p), want, "{stays}, {gives}");
            }
        }

        /// A kill takes the error with it and leaves the page as it was: the
        /// cache's, and not the device's.
        #[test]
        fn a_lost_page_outlives_the_process_and_its_error_does_not() {
            let (d, s, p) = a_file(3);
            second_page_fails(&s);
            s.kill();
            assert_eq!(s.lost_and_read(), [("f".to_string(), 4096)]);
            assert_eq!(pages(&p), "bbb");
            assert!(synced(&p), "nobody is left to tell");
            given_back(&d, "f");
            assert_eq!(pages(&p), "bab");
            assert_eq!(left(&s, &p), "bab");
        }

        /// A lost page given back is read off the device, which has it so from
        /// then: no cut leaves a sector of what was written there before.
        #[test]
        fn a_lost_page_given_back_is_on_the_device_as_it_reads() {
            let (d, s, p) = a_file(3);
            let f = File::options().write(true).open(&p).unwrap();
            f.write_all_at(&[b'c'; 4096], 4096).unwrap();
            second_page_fails(&s);
            // How many of the torn cuts leave the page as the last sync did.
            let whole = |c: Cutoff| {
                let as_synced = |&seed: &u64| {
                    let to = scratch("doubt-torn");
                    c.lay(Mode::Tear(seed), &to);
                    let b = std::fs::read(to.join("f")).unwrap();
                    b[4096..8192].iter().all(|&b| b == b'a')
                };
                (0..20).filter(as_synced).count()
            };
            assert_eq!(whole(s.cut()), 0, "premise: a cut tears the page");
            given_back(&d, "f");
            assert_eq!(pages(&p), "bab");
            assert_eq!(whole(s.cut()), 20);
        }

        const WAIT: libc::c_uint = libc::SYNC_FILE_RANGE_WAIT_BEFORE;
        const WRITE_AND_WAIT: libc::c_uint =
            WAIT | libc::SYNC_FILE_RANGE_WRITE | libc::SYNC_FILE_RANGE_WAIT_AFTER;

        /// Whether a `sync_file_range` of the whole of `f` answers `Ok`.
        fn ranged(f: &File, flags: libc::c_uint) -> bool {
            // SAFETY: a call on a descriptor held open.
            unsafe { libc::sync_file_range(f.as_raw_fd(), 0, 0, flags) == 0 }
        }

        /// What a sync has read it puts on the device: no failure beside it or
        /// behind it takes a page of that, whatever a writeback ahead of it had
        /// left there and wherever the file was cut short.
        #[test]
        fn a_page_a_sync_has_read_is_lost_to_no_failure_beside_it() {
            let (_d, s, p) = a_file(3);
            let f = File::options().write(true).open(&p).unwrap();
            assert!(ranged(&f, WRITE_AND_WAIT));
            f.set_len(4096).unwrap();
            f.write_all_at(&[b'c'; 3 * 4096], 4096).unwrap();
            s.fault(Box::new(|what: &str, _: &Path| {
                (what == "sync_file_range").then_some(libc::EIO)
            }));
            // The hook's own, which the session's end closes.
            let beside = File::options().write(true).open(&p).unwrap();
            s.in_flight(Arc::new(move |_: &str, _: &Path| {
                beside.set_len(3 * 4096).unwrap();
                assert!(!ranged(&beside, WAIT), "premise: beside the sync");
            }));
            assert!(f.sync_all().is_ok());
            assert!(s.lost_and_read().is_empty(), "beside it");
            assert!(!ranged(&f, WAIT), "premise: behind it");
            assert!(s.lost_and_read().is_empty(), "behind it");
            assert_eq!((s.faults(), &pages(&p)[..]), (2, "bcc"));
            assert_eq!(left(&s, &p), "bccc", "as the sync read it");
        }

        /// A writeback waited for leaves nothing dirty to refuse, and nothing a
        /// cut keeps.
        #[test]
        fn a_page_written_back_fails_no_more_and_is_no_safer_from_a_cut() {
            for sync in [true, false] {
                let (d, s, p) = a_file(3);
                let f = File::options().write(true).open(&p).unwrap();
                assert!(ranged(&f, WRITE_AND_WAIT));
                assert_eq!(s.writeback_fails(|_, _| true), 0);
                f.write_all_at(&[b'c'; 4096], 0).unwrap();
                assert_eq!(s.writeback_fails(|_, _| true), 1);
                given_back(&d, "f");
                assert_eq!(pages(&p), "bbb", "what the device was given");
                assert!(!sync || !synced(&p) && synced(&p));
                assert_eq!(left(&s, &p), if sync { "bbb" } else { "aaa" });
            }
        }

        /// A cut kept from one life and laid in another's: what is synced there
        /// is torn by none of the first life's writes.
        #[test]
        fn a_kept_cut_is_killed_at_in_another_session() {
            let (_, s, p) = a_file(3);
            s.mark(7);
            s.cut_each();
            let f = File::options().write(true).open(&p).unwrap();
            f.write_all_at(&[b'c'; 4096], 0).unwrap();
            f.write_all_at(&[b'd'; 4096], 0).unwrap();
            let cuts = s.cuts();
            assert_eq!(cuts.len(), 3, "before each write, and the last");
            assert!(cuts.iter().all(|c| c.mark == 7));
            let to = scratch("doubt-other");
            let t = cutfs::watch(&[&to]);
            for (c, want) in cuts.iter().zip(["bbb", "cbb", "dbb"]) {
                t.kill_at(c);
                assert_eq!(pages(&to.join("f")), want);
                assert!(synced(&to.join("f")));
                let at = t.cut();
                for seed in 0..20 {
                    let torn = scratch("doubt-torn");
                    assert_eq!(at.lay(Mode::Tear(seed), &torn), [""; 0]);
                    assert_eq!(pages(&torn.join("f")), want, "seed {seed}");
                }
            }
        }
    }
}
