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

/// Every file of `d` by its name, with its bytes.
fn bytes(d: &Path) -> Vec<(String, Vec<u8>)> {
    let read = |n: String| (n.clone(), std::fs::read(d.join(n)).unwrap());
    names(d).into_iter().map(read).collect()
}

/// The calls a store cannot be without, refused for good: `Db::create`
/// names the one before it has taken a write and leaves nothing a creation
/// or an open would mistake for a store, and an open of a store made where
/// the call was served names it in the same words.
#[test]
fn a_call_a_store_needs_is_refused_by_name_at_its_creation() {
    use Calls::{Advice, All, SharedMaps};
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
        ("madvise", Advice(libc::MADV_REMOVE), libc::EOPNOTSUPP, true),
        ("madvise", Advice(libc::MADV_REMOVE), libc::EINVAL, true),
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
            let before = bytes(&d);
            let e = under(refused, code, || Db::open(&d, mk()).err());
            // An open draws no key and may have nothing to sync.
            if let Some(e) = e {
                let says = e.to_string();
                assert!(
                    says.contains(call) && says.contains("a store needs"),
                    "{what}: open: {says}"
                );
                assert_eq!(bytes(&d), before, "{what}: the directory as found");
            } else {
                assert!(["getrandom", "fdatasync"].contains(&call), "{what}: opened");
            }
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

/// A failed sync of the directory that no guard makes good, since the
/// filesystem takes no link, or since the guards' own sync failed too: the
/// failure is kept until the store is opened again, and that open makes an
/// entry of each name anew before it syncs the directory, so that a power cut
/// after it takes none of what it holds. A guard that stands is an entry the
/// second failure was for, and is no new one.
#[test]
fn a_directory_sync_whose_failure_was_kept_is_made_by_the_next_open() {
    for (form, one_file, cipher) in FORMS {
        for links in [false, true] {
            kept_and_made(form, one_file, cipher, links);
        }
    }
}

fn kept_and_made(form: &str, one_file: bool, cipher: bool, links: bool) {
    let (mut kept, mut renewed, mut guards) = (0, 0, 0);
    let form = format!("{form}, links {links}");
    let refused = move |w: &str| (!links && w == "link").then_some(libc::EPERM);
    for at in 1..60 {
        let root = scratch("refused-guard");
        let d = root.join("store");
        let s = cutfs::watch(&[&root]);
        let mk = || Options {
            direct_ingest: false,
            publish_in_background: false,
            ..opts(one_file, cipher)
        };
        stands(&root, &d);
        let mut db = Db::create(&d, mk()).unwrap();
        let mut syncs = 0;
        let fired = Arc::new(AtomicU64::new(0));
        let mark = fired.clone();
        s.fault(Box::new(move |w, p| match w {
            "fsync" if p.is_dir() => {
                syncs += 1;
                (syncs == at || links && syncs == at + 1).then(|| {
                    mark.store(1, SeqCst);
                    libc::EIO
                })
            }
            w => refused(w),
        }));
        let (mut model, mut maybe) = (Model::new(), Model::new());
        let mut failed = false;
        for n in 0..12 {
            let mut one = Model::new();
            match batch(&mut db, &mut one, n) {
                Ok(()) => {
                    assert!(
                        !failed,
                        "{form}: sync {at}: a commit answered Ok after a kept failure"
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
        // A second failure nothing of the store met is not the open's.
        s.fault(Box::new(move |w, _| refused(w)));
        let had = s.trail().len();
        let owed: Vec<String> = names(&d);
        let db = Db::open(&d, mk()).unwrap_or_else(|e| panic!("{form}: sync {at}: open: {e}"));
        // Every log file and run's file the failure may have lost has had
        // its entry made anew, and the directory synced after.
        if owed.iter().any(|n| n == "dir-lost") {
            let did = s.trail().split_off(had);
            let last = |what: &str| did.iter().rposition(|l| l.contains(what));
            let synced = last(&format!("fsync {}", d.display())).expect("the directory synced");
            for n in owed
                .iter()
                .filter(|n| n.starts_with("wal-") || n.starts_with("direct-"))
                .filter(|n| !n.ends_with(".guard"))
            {
                let file = d.join(n).display().to_string();
                // A link to a guard that stands is refused, and makes nothing.
                let stood = owed.contains(&format!("{n}.guard"));
                guards += u32::from(stood);
                let anew = did.iter().rposition(|l| {
                    (l.contains(" rename ") || !stood && l.contains(" link ")) && l.contains(&file)
                });
                assert!(
                    anew.is_some_and(|r| r < synced),
                    "{form}: sync {at}: {n}: {did:#?}"
                );
                renewed += 1;
            }
        }
        s.cut_now();
        db.crash();
        let done = s.restore(cutfs::Mode::Drop);
        s.fault(Box::new(move |w, _| refused(w)));
        let db = Db::open(&d, mk()).unwrap_or_else(|e| panic!("{form}: sync {at}: {e}; {done:?}"));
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
        assert!(
            got == model,
            "{form}: sync {at}: {} of {}",
            got.len(),
            model.len()
        );
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&root);
    }
    assert!(
        kept > 0 && renewed > 0 && (guards > 0) == links,
        "{form}: premise: a failure was kept, its names made anew: {kept}, {renewed}, {guards}"
    );
}

/// A checkpoint whose directory cannot be held leaves nothing: neither the
/// checkpoint nor the directory it was to be built in. And one to a
/// filesystem that has no lock to give is made without, as one to a
/// filesystem with no links is made by copies; what stands there already may
/// be one being made, which nothing there can say, and is named and left.
#[test]
fn a_checkpoint_whose_lock_is_refused_is_made_without_it_or_leaves_nothing() {
    for one_file in [false, true] {
        let root = scratch("refused-claim");
        let s = cutfs::watch(&[&root]);
        let mk = || opts(one_file, false);
        let mut db = Db::create(root.join("store"), mk()).unwrap();
        let mut model = Model::new();
        for n in 0..6 {
            batch(&mut db, &mut model, n).unwrap();
        }
        let (to, tmp) = (root.join("copy"), root.join("copy.checkpoint-tmp"));
        for (call, code) in [("create", libc::EMFILE), ("create", libc::ENOSPC)] {
            let hits = Arc::new(AtomicU64::new(0));
            let hit = hits.clone();
            s.fault(Box::new(move |w, p| {
                (w == call && p.ends_with("copy.checkpoint-tmp/LOCK")).then(|| {
                    hit.fetch_add(1, SeqCst);
                    code
                })
            }));
            let e = db.checkpoint(&to).err();
            let e = e.unwrap_or_else(|| panic!("{call} answers {code}: made"));
            assert_eq!(hits.load(SeqCst), 1, "premise: {e}");
            assert!(!to.exists() && !tmp.exists(), "{call} answers {code}: {e}");
        }
        s.fault(Box::new(|_, _| None));
        s.refuse_lock("LOCK", libc::EIO);
        let e = db.checkpoint(&to).expect_err("a lock the device refused");
        assert!(!to.exists() && !tmp.exists(), "{e}");
        for code in [libc::ENOLCK, libc::EOPNOTSUPP] {
            s.refuse_lock("copy.checkpoint-tmp/LOCK", code);
            let what = format!("flock answers {code}");
            std::fs::create_dir(&tmp).unwrap();
            std::fs::write(tmp.join("half"), b"made").unwrap();
            let e = db.checkpoint(&to).expect_err("one that may be being made");
            assert!(e.to_string().contains("copy.checkpoint-tmp"), "{what}: {e}");
            assert!(tmp.join("half").exists() && !to.exists(), "{what}: {e}");
            std::fs::remove_dir_all(&tmp).unwrap();
            db.checkpoint(&to).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert!(!tmp.exists(), "{what}");
            let copy = Db::open(&to, mk()).unwrap_or_else(|e| panic!("{what}: {e}"));
            holds(&copy, &model, &what);
            drop(copy);
            std::fs::remove_dir_all(&to).unwrap();
        }
        drop(db);
        drop(s);
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A guard whose entry an open was making anew when it died stands under its
/// suffix twice: the next open reads it as the guard it is, beside its file
/// or in the place of one whose own name was lost.
#[test]
fn a_guard_caught_between_its_two_names_is_the_guard_it_was() {
    for (form, one_file, cipher) in FORMS {
        for lost in [false, true] {
            let root = scratch("refused-twice");
            let d = root.join("store");
            let mut db = Db::create(&d, opts(one_file, cipher)).unwrap();
            let mut model = Model::new();
            batch(&mut db, &mut model, 7).unwrap();
            db.crash();
            let logs: Vec<String> = names(&d)
                .into_iter()
                .filter(|n| n.starts_with("wal-"))
                .collect();
            assert!(!logs.is_empty(), "{form}: premise: a log");
            for n in &logs {
                let twice = d.join(format!("{n}.guard.guard"));
                std::fs::hard_link(d.join(n), twice).unwrap();
                if lost {
                    std::fs::remove_file(d.join(n)).unwrap();
                }
            }
            let db = Db::open(&d, opts(one_file, cipher))
                .unwrap_or_else(|e| panic!("{form}, lost {lost}: {e}"));
            holds(&db, &model, &format!("{form}, lost {lost}"));
            let left = names(&d);
            assert!(
                !left.iter().any(|n| n.ends_with(".guard.guard")),
                "{form}, lost {lost}: {left:?}"
            );
            let live = logs.iter().filter(|n| left.contains(n));
            for n in live {
                let guard = left.contains(&format!("{n}.guard"));
                assert_eq!(guard, !lost, "{form}: {left:?}");
            }
            drop(db);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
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
        root.join("store"),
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

/// A run's file whose removal a crash took stands beside the merge that took
/// its segment in, and is the one whole copy of its records where a block of
/// the merge's output is damaged: a key's values, each within its record in
/// the run, lie together in a block there. The next open reads the output
/// whole before it removes the run's file, and over a byte of a block changed
/// it is refused with the directory as found.
#[test]
fn a_runs_file_goes_once_the_merge_that_took_its_segment_in_has_read() {
    let root = scratch("refused-run-kept");
    let d = root.join("store");
    let s = cutfs::watch(&[&root]);
    let is_run = |n: &str| n.starts_with("direct-") && n.ends_with(".tmp");
    s.fault(Box::new(move |w, p| {
        let run = is_run(&p.file_name().unwrap().to_string_lossy());
        (w == "unlink" && run).then_some(libc::EPERM)
    }));
    let mk = || Options {
        seal_bytes: 8 << 20,
        partition_bytes: Some(1 << 30),
        ..opts(false, false)
    };
    let mut db = Db::create(&d, mk()).unwrap();
    // Bytes that do not compress, a value of each key in each of three loads.
    let mut x = 1u32;
    let mut model: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for _ in 0..3 {
        for i in 0..2000u32 {
            let v: Vec<u8> = std::iter::repeat_with(|| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .take(100)
            .collect();
            let k = format!("k{i:07}").into_bytes();
            db.append(&k, &v);
            model.entry(k).or_default().push(v);
        }
        db.commit().unwrap();
        db.seal().unwrap();
        db.settle().unwrap();
    }
    db.flush().unwrap();
    db.settle().unwrap();
    db.crash();
    s.fault(Box::new(|_, _| None));
    let left = bytes(&d);
    let find = |f: &dyn Fn(&str) -> bool| -> Vec<&(String, Vec<u8>)> {
        (left.iter().filter(|(n, b)| f(n) && b.len() > 100_000)).collect()
    };
    let (runs, segs) = (find(&is_run), find(&|n| n.ends_with(".sup")));
    assert!(
        runs.len() == 1 && segs.len() == 1,
        "premise: a run's file and one segment: {:?}",
        left.iter().map(|(n, b)| (n, b.len())).collect::<Vec<_>>()
    );
    let (run, (seg, sound)) = (&runs[0].0, segs[0]);
    // A byte of a value, found where its key's block holds it.
    let value = &model[&b"k0001000"[..]][0];
    let at = (sound.windows(value.len()))
        .position(|w| w == value)
        .expect("premise: the value as written");
    let mut torn = sound.clone();
    torn[at] ^= 1;
    std::fs::write(d.join(seg), &torn).unwrap();
    let found = bytes(&d);
    let e = Db::open(&d, mk()).err().expect("refused").to_string();
    assert!(e.contains("were not removed"), "{e}");
    assert!(bytes(&d) == found, "the refused open changed the store");
    // And with the output whole the run's file goes.
    std::fs::write(d.join(seg), sound).unwrap();
    let db = Db::open(&d, mk()).unwrap();
    let read = db.seal_waits().open_read_whole;
    assert!(read > 100_000, "the output read whole: {read} bytes");
    assert!(!d.join(run).exists(), "the run's file goes");
    for (k, vs) in &model {
        let mut got = Vec::new();
        db.read_all(k, |v| got.push(v.to_vec())).unwrap();
        assert!(got == *vs, "{}", String::from_utf8_lossy(k));
    }
    drop(db);
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// A short life of a store in `root`, ended at the first call of it that
/// fails: made, loaded, flushed, copied by a checkpoint where it is in the
/// clear, closed, and opened and written again.
fn short_life(root: &Path, one_file: bool, cipher: bool) -> Result<(), supdb::Error> {
    let (d, mut model) = (root.join("store"), Model::new());
    let mut db = Db::create(&d, opts(one_file, cipher))?;
    for n in 0..8 {
        batch(&mut db, &mut model, n)?;
    }
    db.sync()?;
    db.flush()?;
    if !cipher {
        db.checkpoint(root.join("copy"))?;
    }
    for n in 8..12 {
        batch(&mut db, &mut model, n)?;
    }
    db.close()?;
    let mut db = Db::open(&d, opts(one_file, cipher))?;
    batch(&mut db, &mut model, 12)?;
    db.settle()?;
    db.close()
}

/// A call on a file that the system fails, whichever call of a store's life
/// it is and on whichever thread: where the caller is answered with it, the
/// words say what was being done and to which file, the system's own words
/// and its code with them. Each kind of call on each kind of file is failed
/// at its first making and at some later ones.
///
/// A thread a form: its calls are watched by its own directory.
#[test]
fn an_error_of_a_file_call_says_the_step_and_the_file() {
    std::thread::scope(|s| {
        for (what, one_file, cipher) in FORMS {
            s.spawn(move || errors_name_their_files(what, one_file, cipher));
        }
    });
}

fn errors_name_their_files(what: &str, one_file: bool, cipher: bool) {
    // The calls of a life with nothing failed, by the call and the
    // file's kind: its name up to the first digit, and its extension.
    let kind = |call: &str, p: &Path| {
        let n = p.file_name().unwrap_or_default().to_string_lossy();
        let (head, ext) = (
            n.split(|c: char| c.is_ascii_digit() || c == '-').next(),
            n.rsplit('.').next(),
        );
        format!("{call} {} {}", head.unwrap_or(""), ext.unwrap_or(""))
    };
    let life = |fail: Option<(&str, u64)>| {
        let root = scratch(&format!("named-error-{one_file}-{cipher}"));
        std::fs::create_dir_all(&root).unwrap();
        let s = cutfs::watch(&[&root]);
        let made = Arc::new(std::sync::Mutex::new(BTreeMap::<String, u64>::new()));
        let (m, want) = (made.clone(), fail.map(|(k, n)| (k.to_string(), n)));
        s.fault(Box::new(move |call, p| {
            let k = kind(call, p);
            let mut m = m.lock().unwrap_or_else(|e| e.into_inner());
            let n = m.entry(k.clone()).or_default();
            *n += 1;
            (want.as_ref() == Some(&(k, *n))).then_some(libc::ENOSPC)
        }));
        let r = short_life(&root, one_file, cipher);
        let n = s.faults();
        drop(s);
        let at = std::fs::canonicalize(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let made = made.lock().unwrap_or_else(|e| e.into_inner()).clone();
        (r, n, at, made)
    };
    let (r, _, _, made) = life(None);
    r.unwrap_or_else(|e| panic!("{what}: with nothing failed: {e}"));
    let (mut failed, mut answered, mut bare) = (0, 0, Vec::new());
    for (k, &n) in &made {
        for i in std::collections::BTreeSet::from([1, n]) {
            let (r, fired, at, _) = life(Some((k, i)));
            failed += fired;
            let Err(e) = r else { continue };
            answered += 1;
            let words = e.to_string();
            // The directory, or the last of a path shown shorter.
            if !words.contains(&*at.to_string_lossy())
                || !words.contains("No space left on device")
                || e.raw_os_error() != Some(libc::ENOSPC)
            {
                bare.push(format!("{k} #{i}: {words}"));
            }
        }
    }
    println!(
        "{what}: {} kinds of call, {failed} failed, {answered} answered",
        made.len()
    );
    assert!(answered > 30, "{what}: premise: {answered} answered");
    assert!(
        bare.is_empty(),
        "{what}: {} answers that name no file:\n{}",
        bare.len(),
        bare.join("\n")
    );
}
