//! What a store does where its filesystem, its kernel or the process's own
//! limits refuse a call for good: a link, a range's writeback, a policy's
//! ioctl, a file's reservation, a shared mapping. What a store can be
//! without it does another way, from its creation through every open, and
//! what it cannot be without `Db::create` refuses by name before it takes
//! a write.
//!
//! A refusal is made two ways. A link's, and a directory's sync, are the
//! tests' file layer's (`tests/cutfs`), which counts them. Any other call's
//! is a filter of the kernel's (`seccomp`) on the one thread a life runs
//! on and the threads its store starts from there, so that the lives of
//! one binary do not meet, and a store can be opened outside of it after.
#![cfg(all(target_os = "linux", feature = "cipher", feature = "testing"))]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use supdb::{Db, Encryption, Options, StoreCipher, ZPages};

mod common;
mod cutfs;

use common::{scratch, under, Calls, Gcm};

/// A store of files and one in one file, each in the clear and under a
/// cipher.
const FORMS: [(&str, bool, bool); 4] = [
    ("files", false, false),
    ("files, cipher", false, true),
    ("one file", true, false),
    ("one file, cipher", true, true),
];

/// Seals of a few hundred keys, so that a short load closes runs, seals,
/// merges and builds forms.
fn opts(one_file: bool, cipher: bool) -> Options {
    Options {
        one_file,
        encryption: if cipher {
            Encryption::Cipher(StoreCipher::new(Gcm::new(&[7; 32]), Gcm::new))
        } else {
            Encryption::None
        },
        seal_bytes: 32 << 10,
        partition_bytes: Some(64 << 10),
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        ..Options::default()
    }
}

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

/// Batch `n` of a hundred keys put and committed: five in ascending order
/// past every key before them, which ordered ingest takes, then five
/// scattered over the keys there are.
fn batch(db: &mut Db, model: &mut Model, n: u32) -> Result<(), supdb::Error> {
    for i in n * 100..n * 100 + 100 {
        let k = if (n / 5).is_multiple_of(2) {
            100_000 + i
        } else {
            (i * 7919) % 90_001
        };
        let (k, v) = (
            format!("k{k:07}").into_bytes(),
            vec![b'a' + (i % 26) as u8; 100],
        );
        db.put(&k, &v);
        model.insert(k, v);
    }
    db.commit()
}

fn holds(db: &Db, model: &Model, what: &str) {
    let mut got = Model::new();
    db.scan(
        b"",
        usize::MAX,
        common::kv(&mut |k: &[u8], v: &[u8]| {
            got.insert(k.to_vec(), v.to_vec());
        }),
    )
    .unwrap_or_else(|e| panic!("{what}: a scan: {e}"));
    assert_eq!(got.len(), model.len(), "{what}: the keys a scan gives");
    assert!(got == *model, "{what}: the values a scan gives");
}

/// Batches of a life between two opens: `REFUSED_BATCHES` for a longer one.
fn batches() -> u32 {
    std::env::var("REFUSED_BATCHES").map_or(20, |n| n.parse().expect("a number of batches"))
}

/// A store's whole life in `root`, every call of it `Ok` and every read
/// right: made, loaded, flushed, copied by a checkpoint where it is in the
/// clear, and opened after a drop, a crash and a close, with writes after
/// each. The store left closed, with what it holds.
fn life(root: &Path, one_file: bool, cipher: bool, what: &str) -> (PathBuf, Model) {
    let d = root.join("store");
    let mk = || opts(one_file, cipher);
    let mut model = Model::new();
    let mut n = 0;
    let mut db = Db::create(&d, mk()).unwrap_or_else(|e| panic!("{what}: create: {e}"));
    for turn in ["drop", "crash", "close"] {
        let what = format!("{what}, before the {turn}");
        for i in 0..batches() {
            batch(&mut db, &mut model, n).unwrap_or_else(|e| panic!("{what}: batch {n}: {e}"));
            n += 1;
            if i % 10 == 9 {
                db.flush().unwrap_or_else(|e| panic!("{what}: flush: {e}"));
            }
        }
        // A run of ordered ingest open as the life ends.
        while !(n / 5).is_multiple_of(2) {
            batch(&mut db, &mut model, n).unwrap_or_else(|e| panic!("{what}: batch {n}: {e}"));
            n += 1;
        }
        db.flush().unwrap_or_else(|e| panic!("{what}: flush: {e}"));
        batch(&mut db, &mut model, n).unwrap_or_else(|e| panic!("{what}: batch {n}: {e}"));
        n += 1;
        holds(&db, &model, &what);
        match turn {
            "drop" => drop(db),
            "crash" => db.crash(),
            _ => db.close().unwrap_or_else(|e| panic!("{what}: close: {e}")),
        }
        let after = format!("{what}, after the {turn}");
        db = Db::open(&d, mk()).unwrap_or_else(|e| panic!("{after}: open: {e}"));
        holds(&db, &model, &after);
    }
    if !cipher {
        let to = root.join("copy");
        db.checkpoint(&to)
            .unwrap_or_else(|e| panic!("{what}: checkpoint: {e}"));
        let copy = Db::open(&to, mk()).unwrap_or_else(|e| panic!("{what}: the copy's open: {e}"));
        holds(&copy, &model, &format!("{what}, the checkpoint"));
    }
    drop(db);
    (d, model)
}

/// A store on a filesystem that takes no link: a run of ordered ingest
/// becomes its segment by a copy, at its close, on the seal thread and at
/// an open after a crash; and the store asks for a run's link once.
#[test]
fn a_store_whose_every_link_is_refused_keeps_every_write() {
    for (form, one_file, cipher) in FORMS {
        for code in [libc::EPERM, libc::EOPNOTSUPP] {
            let what = format!("{form}, links answer {code}");
            let root = scratch("refused-links");
            let s = cutfs::watch(&[&root]);
            let asked = Arc::new(AtomicU64::new(0));
            let count = asked.clone();
            s.fault(Box::new(move |w, _| {
                (w == "link").then(|| {
                    count.fetch_add(1, SeqCst);
                    code
                })
            }));
            let (d, model) = life(&root, one_file, cipher, &what);
            // A store under a cipher names its segments in its own table.
            assert_eq!(asked.load(SeqCst) > 0, !cipher, "premise, {what}");
            s.fault(Box::new(|_, _| None));
            let db = Db::open(&d, opts(one_file, cipher)).unwrap();
            holds(
                &db,
                &model,
                &format!("{what}, opened where links are taken"),
            );
            drop(db);
            drop(s);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}

/// The calls a store can be without, each refused for good.
#[test]
fn a_store_goes_on_without_the_calls_it_can_be_without() {
    let calls = [
        ("fallocate", libc::SYS_fallocate, libc::EINVAL),
        ("fallocate", libc::SYS_fallocate, libc::EPERM),
        ("ioctl", libc::SYS_ioctl, libc::ENOSYS),
        ("ioctl", libc::SYS_ioctl, libc::EPERM),
        ("sync_file_range", libc::SYS_sync_file_range, libc::ENOSYS),
        ("sync_file_range", libc::SYS_sync_file_range, libc::EPERM),
    ];
    for (form, one_file, cipher) in FORMS {
        for (call, nr, code) in calls {
            let what = format!("{form}, {call} answers {code}");
            let root = scratch("refused-calls");
            let (d, model) = under(Calls::All(nr), code, || {
                life(&root, one_file, cipher, &what)
            });
            let db = Db::open(&d, opts(one_file, cipher)).unwrap();
            holds(&db, &model, &format!("{what}, opened where it is served"));
            drop(db);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}

/// The log a killed store left is read where it lies, and the device held to it
/// at the first sync (`vault::held_to`), by a call among others that writes a
/// range of a file back and waits for it. Where that one is refused the store
/// commits, flushes and seals the log all the same, and holds every write.
#[test]
fn a_found_logs_seal_lands_where_no_range_of_a_file_is_written_back() {
    for code in [libc::ENOSYS, libc::EPERM] {
        let what = format!("sync_file_range answers {code}");
        let root = scratch("refused-found");
        let d = root.join("store");
        let mk = || Options {
            direct_ingest: false,
            found_log_bytes: 0,
            seal_bytes: 1 << 20,
            ..opts(false, false)
        };
        let mut model = Model::new();
        let mut db = Db::create(&d, mk()).unwrap();
        for n in 0..7 {
            batch(&mut db, &mut model, n).unwrap();
        }
        db.crash();
        let model = under(Calls::All(libc::SYS_sync_file_range), code, || {
            let mut db = Db::open(&d, mk()).unwrap();
            assert_eq!(db.seal_waits().found_logs, 1, "premise, {what}");
            batch(&mut db, &mut model, 7).unwrap();
            db.flush().unwrap_or_else(|e| panic!("{what}: flush: {e}"));
            db.settle()
                .unwrap_or_else(|e| panic!("{what}: settle: {e}"));
            assert_eq!(db.unsealed_keys(), 0, "{what}: sealed");
            batch(&mut db, &mut model, 8).unwrap_or_else(|e| panic!("{what}: a commit: {e}"));
            holds(&db, &model, &what);
            model
        });
        let db = Db::open(&d, mk()).unwrap();
        holds(&db, &model, &format!("{what}, opened where it is served"));
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// The names in `d`, none where it is not there.
fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .map(|r| {
            r.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// The calls a store cannot be without, refused for good: `Db::create`
/// names the one before it has taken a write and leaves nothing a creation
/// or an open would mistake for a store, and an open of a store made where
/// the call was served names it in the same words.
#[test]
fn a_call_a_store_needs_is_refused_by_name_at_its_creation() {
    use Calls::{All, SharedMaps};
    let calls = [
        ("mmap", SharedMaps, libc::ENODEV, false),
        ("flock", All(libc::SYS_flock), libc::ENOSYS, false),
        ("flock", All(libc::SYS_flock), libc::ENOLCK, false),
        ("fdatasync", All(libc::SYS_fdatasync), libc::EINVAL, false),
        (
            "memfd_create",
            All(libc::SYS_memfd_create),
            libc::EPERM,
            true,
        ),
        ("getrandom", All(libc::SYS_getrandom), libc::ENOSYS, true),
    ];
    for (form, one_file, cipher) in FORMS {
        for (call, refused, code, ciphers) in calls {
            if ciphers && !cipher {
                continue;
            }
            let what = format!("{form}, {call} answers {code}");
            let root = scratch("refused-create");
            let d = root.join("store");
            let mk = || opts(one_file, cipher);
            let e = under(refused, code, || Db::create(&d, mk()).err())
                .unwrap_or_else(|| panic!("{what}: a store made"));
            let says = e.to_string();
            assert!(
                says.contains(call) && says.contains("a store needs"),
                "{what}: {says}"
            );
            assert!(!says.contains("may hold"), "{what}: {says}");
            let left = names(&d);
            assert!(
                left.is_empty() || (call == "flock" && left == ["LOCK"]),
                "{what}: left {left:?}"
            );

            let mut db = Db::create(&d, mk()).unwrap_or_else(|e| panic!("{what}: after: {e}"));
            let mut model = Model::new();
            batch(&mut db, &mut model, 0).unwrap();
            drop(db);
            let before = names(&d);
            let e = under(refused, code, || Db::open(&d, mk()).err());
            // An open draws no key and may have nothing to sync.
            if let Some(e) = e {
                let says = e.to_string();
                assert!(
                    says.contains(call) && says.contains("a store needs"),
                    "{what}: open: {says}"
                );
            } else {
                assert!(["getrandom", "fdatasync"].contains(&call), "{what}: opened");
            }
            assert_eq!(names(&d).is_empty(), before.is_empty(), "{what}");
            let db = Db::open(&d, mk()).unwrap_or_else(|e| panic!("{what}: open after: {e}"));
            holds(&db, &model, &what);
            drop(db);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}

/// A directory that is there and may not be asked after is not answered as
/// a file in its place.
#[test]
fn a_creation_that_may_not_ask_after_its_directory_says_so() {
    let d = scratch("refused-statx");
    let e = under(Calls::All(libc::SYS_statx), libc::EPERM, || {
        Db::create(&d, opts(false, false)).err()
    })
    .expect("a refusal");
    assert!(e.to_string().contains("statx"), "{e}");
    assert!(names(&d).is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

/// A directory that has no fsync: the creation says so, and does not say
/// that a store may stand in a directory it left empty.
#[test]
fn a_creation_whose_directory_has_no_sync_says_so() {
    for (form, one_file, cipher) in FORMS {
        let root = scratch("refused-dirsync");
        let s = cutfs::watch(&[&root]);
        s.fault(Box::new(|w, p| {
            (w == "fsync" && p.is_dir()).then_some(libc::EINVAL)
        }));
        let d = root.join("store");
        let e = Db::create(&d, opts(one_file, cipher))
            .err()
            .unwrap_or_else(|| panic!("{form}: a store made"));
        let says = e.to_string();
        assert!(
            says.contains("a sync of its directory (fsync)"),
            "{form}: {says}"
        );
        assert!(!says.contains("may hold"), "{form}: {says}");
        assert!(names(&d).is_empty(), "{form}: {:?}", names(&d));
        drop(s);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// The directory `d` of a store to come, under a name in `root` that a
/// power cut keeps.
fn stands(root: &Path, d: &Path) {
    std::fs::create_dir(d).unwrap();
    std::fs::File::open(root).unwrap().sync_all().unwrap();
}

/// One failed sync of the directory on a filesystem that takes no link: no
/// guard can be made, so the failure is kept until the store is opened
/// again, and that open makes each name anew, so that a power cut after it
/// takes none of what it holds.
#[test]
fn a_directory_sync_that_failed_where_links_are_refused_is_made_by_the_next_open() {
    let (mut kept, mut renewed) = (0, 0);
    for at in 1..60 {
        let root = scratch("refused-guard");
        let d = root.join("store");
        let s = cutfs::watch(&[&root]);
        let mk = || Options {
            direct_ingest: false,
            publish_in_background: false,
            ..opts(false, false)
        };
        stands(&root, &d);
        let mut db = Db::create(&d, mk()).unwrap();
        let mut syncs = 0;
        let fired = Arc::new(AtomicU64::new(0));
        let mark = fired.clone();
        s.fault(Box::new(move |w, p| match w {
            "link" => Some(libc::EPERM),
            "fsync" if p.is_dir() => {
                syncs += 1;
                (syncs == at).then(|| {
                    mark.store(1, SeqCst);
                    libc::EIO
                })
            }
            _ => None,
        }));
        let (mut model, mut maybe) = (Model::new(), Model::new());
        let mut failed = false;
        for n in 0..12 {
            let mut one = Model::new();
            match batch(&mut db, &mut one, n) {
                Ok(()) => {
                    assert!(
                        !failed,
                        "sync {at}: a commit answered Ok after a kept failure"
                    );
                    model.extend(one);
                }
                Err(_) => {
                    failed = true;
                    maybe.extend(one);
                }
            }
        }
        drop(db);
        if fired.load(SeqCst) == 0 {
            break;
        }
        kept += u32::from(failed);
        let had = s.trail().len();
        let owed: Vec<String> = names(&d);
        let db = Db::open(&d, mk()).unwrap_or_else(|e| panic!("sync {at}: open: {e}"));
        // Every log file and run's file the failure may have lost has had
        // its entry made anew, and the directory synced after.
        if owed.iter().any(|n| n == "dir-lost") {
            let did = s.trail().split_off(had);
            let last = |what: &str| did.iter().rposition(|l| l.contains(what));
            let synced = last(&format!("fsync {}", d.display())).expect("the directory synced");
            for n in owed
                .iter()
                .filter(|n| n.starts_with("wal-") || n.starts_with("direct-"))
            {
                let anew = last(&format!("rename {}", d.join(n).display()));
                assert!(anew.is_some_and(|r| r < synced), "sync {at}: {n}: {did:#?}");
                renewed += 1;
            }
        }
        s.cut_now();
        db.crash();
        let done = s.restore(cutfs::Mode::Drop);
        s.fault(Box::new(|w, _| (w == "link").then_some(libc::EPERM)));
        let db = Db::open(&d, mk()).unwrap_or_else(|e| panic!("sync {at}: {e}; {done:?}"));
        let mut got = Model::new();
        db.scan(
            b"",
            usize::MAX,
            common::kv(&mut |k: &[u8], v: &[u8]| {
                got.insert(k.to_vec(), v.to_vec());
            }),
        )
        .unwrap();
        got.retain(|k, _| !maybe.contains_key(k) || model.contains_key(k));
        assert!(got == model, "sync {at}: {} of {}", got.len(), model.len());
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&root);
    }
    assert!(
        kept > 0 && renewed > 0,
        "premise: a failure was kept, its names made anew"
    );
}

/// A power cut at every step of a store whose links are refused, as its
/// runs close, their segments land and an open takes the run a crash left:
/// each keeps every commit that returned before it. The copy a run's
/// segment is made by has its name only once its bytes are durable, and
/// the run's own file goes only behind a manifest that names the copy.
#[test]
fn a_power_cut_beside_a_runs_copy_takes_no_commit_that_returned() {
    let mut cuts = 0;
    let forms = FORMS.into_iter().filter(|f| !f.2);
    for ((form, one_file, cipher), tear) in forms.flat_map(|f| [(f, false), (f, true)]) {
        for at in 1.. {
            let what = format!("{form}, cut {at}, torn {tear}");
            let root = scratch("refused-cuts");
            let d = root.join("store");
            let mk = || opts(one_file, cipher);
            let s = cutfs::watch(&[&root]);
            s.fault(Box::new(|w, _| (w == "link").then_some(libc::EPERM)));
            stands(&root, &d);
            let mut db = Db::create(&d, mk()).unwrap();
            s.cut_at(s.steps() + at);
            let taken = s.flag();
            // What returned before the cut, and all that was ever written.
            let (mut kept, mut all) = (Model::new(), Model::new());
            let mut next = |db: &mut Db, n: u32| {
                let mut one = Model::new();
                batch(db, &mut one, n).unwrap_or_else(|e| panic!("{what}: {e}"));
                all.extend(one.clone());
                if !taken.load(SeqCst) {
                    kept.extend(one);
                }
            };
            for n in 0..2 {
                next(&mut db, n);
                db.flush().unwrap();
            }
            next(&mut db, 2);
            db.crash();
            let mut db = Db::open(&d, mk()).unwrap_or_else(|e| panic!("{what}: open: {e}"));
            next(&mut db, 3);
            db.flush().unwrap();
            db.settle().unwrap();
            db.crash();
            let whole = !s.taken();
            if !whole {
                cuts += 1;
                let left = s.restore(if tear {
                    cutfs::Mode::Tear(at)
                } else {
                    cutfs::Mode::Drop
                });
                let db = Db::open(&d, mk()).unwrap_or_else(|e| panic!("{what}: {e}; {left:?}"));
                let mut got = Model::new();
                db.scan(
                    b"",
                    usize::MAX,
                    common::kv(&mut |k: &[u8], v: &[u8]| {
                        got.insert(k.to_vec(), v.to_vec());
                    }),
                )
                .unwrap();
                let lost = kept.iter().filter(|(k, v)| got.get(*k) != Some(v)).count();
                assert_eq!(lost, 0, "{what}: of {}; {:?}", kept.len(), s.cut_step());
                assert!(got.iter().all(|(k, v)| all.get(k) == Some(v)), "{what}");
            }
            drop(s);
            let _ = std::fs::remove_dir_all(&root);
            if whole {
                break;
            }
        }
    }
    assert!(cuts > 100, "premise: {cuts} cuts");
}

/// A store asks for a run's link once: refused for good, every later run's
/// close copies with nothing asked.
#[test]
fn a_store_whose_links_are_refused_asks_for_a_runs_link_once() {
    let root = scratch("refused-once");
    let s = cutfs::watch(&[&root]);
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let list = asked.clone();
    s.fault(Box::new(move |w, p| {
        (w == "link").then(|| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            list.lock().unwrap().push(name);
            libc::EPERM
        })
    }));
    // One partition's room for the whole load, so that nothing is promoted.
    let mut db = Db::create(
        &root.join("store"),
        Options {
            partition_bytes: Some(1 << 30),
            l0_trigger: 1000,
            ..opts(false, false)
        },
    )
    .unwrap();
    let mut model = Model::new();
    for n in [0, 1, 2, 3, 4, 10, 11, 12, 13, 14] {
        batch(&mut db, &mut model, n).unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
    }
    holds(&db, &model, "ten runs");
    assert_eq!(
        db.levels(),
        (0, 10),
        "premise: ten runs closed, none merged"
    );
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    drop(db);
    let _ = std::fs::remove_dir_all(&root);
}
