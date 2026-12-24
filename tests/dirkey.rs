//! A store under a key: its directory encrypted by the kernel
//! (`Encryption::Kernel`, `supdb::dirkey`).
//!
//! Two halves, since a test cannot make a filesystem. The first runs
//! wherever the tests do and holds the refusals: a store given a key where
//! the directory cannot be encrypted writes nothing, and a key given to a
//! store in the clear changes nothing. The second needs a directory on a
//! filesystem that can encrypt and the file that filesystem is in, to read
//! the device's own bytes: `SUPDB_FSCRYPT_DIR` and `SUPDB_FSCRYPT_IMAGE`,
//! which `scripts/fscrypt.sh up` makes. Those tests are ignored by default
//! and run by `scripts/check.sh fscrypt`, which names each one it expects
//! to have run; called without the two variables they fail, they do not
//! pass.
//!
//! Each test has a key of its own: a key is the filesystem's once it is
//! handed over, and a test that gave up another's would lock its store
//! under it.

use std::path::{Path, PathBuf};
use supdb::dirkey::{self, DirKey, DirState};
#[cfg(target_os = "linux")]
use supdb::SyncPolicy;
use supdb::{Db, Encryption, Options};

mod common;
use common::{kv, vf};

fn key(n: u8) -> DirKey {
    DirKey::new(std::array::from_fn(|i| {
        n.wrapping_mul(31).wrapping_add(i as u8 * 7)
    }))
}

fn under(key: &DirKey) -> Options {
    Options {
        encryption: Encryption::Kernel(key.clone()),
        ..small()
    }
}

/// Seals of a quarter megabyte, so that a test's few megabytes leave a
/// log, pieces, merged partitions and their indexes behind.
fn small() -> Options {
    Options {
        seal_bytes: 256 << 10,
        ..Options::default()
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

const MARK: &str = "IN-THE-CLEAR";

fn k(i: u32) -> Vec<u8> {
    format!("key-{MARK}-{i:08}").into_bytes()
}

fn v(i: u32, round: u32) -> Vec<u8> {
    format!(
        "value {i} of round {round}, {MARK}, {}",
        "x".repeat((i % 50) as usize)
    )
    .into_bytes()
}

/// A few megabytes through every way the store writes: keys in order, which
/// go straight into a segment; the same keys again out of order, through
/// the log; and enough of both for seals and the merges behind them.
fn fill(db: &mut Db, n: u32) {
    for i in 0..n {
        db.append(&k(i), &v(i, 0));
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    for i in (0..n).rev().step_by(3) {
        db.put(&k(i), &v(i, 1));
        if i % 500 < 3 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
}

/// What `fill` left, read back: every key's value, and a scan of them all.
fn holds(db: &Db, n: u32) {
    for i in (0..n).step_by(7) {
        let mut got: Vec<Vec<u8>> = Vec::new();
        db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
            .unwrap();
        let round = u32::from((n - 1 - i).is_multiple_of(3));
        assert_eq!(got, [v(i, round)], "key {i}");
    }
    let mut seen = 0u32;
    db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
        .unwrap();
    assert_eq!(seen, n);
}

// ------------------------------------------------------------- anywhere --

/// A store given a key is encrypted or is not made: where the directory
/// cannot be encrypted, nothing is written into it, and the creation
/// leaves it as it found it -- here not there, so it takes back the
/// directory it made -- and an empty one empty and in the clear.
#[test]
fn a_store_given_a_key_where_none_can_be_set_writes_nothing() {
    let dir = common::scratch_name("nowhere");
    assert!(!dir.exists(), "the premise: no directory");
    match Db::create(&dir, under(&key(1))) {
        Err(e) => {
            assert!(e.to_string().contains("the store at"), "{e}");
            assert!(!dir.exists(), "a refused create left the directory it made");
            std::fs::create_dir(&dir).unwrap();
            let e = Db::create(&dir, under(&key(1)))
                .err()
                .expect("a key set on one directory and refused on the next");
            assert!(e.to_string().contains("the store at"), "{e}");
            assert_eq!(names(&dir), Vec::<String>::new(), "a refused create wrote");
            assert_eq!(dirkey::state(&dir).unwrap(), DirState::Plain);
        }
        // The temporary directory is on a filesystem that can: then the
        // store is under its key, which is the other thing it may be.
        Ok(db) => {
            assert_eq!(dirkey::state(&dir).unwrap(), DirState::Unlocked);
            drop(db);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A key given to a store in the clear is refused before anything is read
/// or written: the store would go on in the clear under a caller who
/// believes otherwise.
#[test]
fn a_key_given_to_a_store_in_the_clear_is_refused_and_changes_nothing() {
    let dir = common::scratch_name("clear");
    let mut db = Db::create(&dir, small()).unwrap();
    fill(&mut db, 2_000);
    db.close().unwrap();
    assert_eq!(dirkey::state(&dir).unwrap(), DirState::Plain);
    let before = names(&dir);

    let e = Db::open(&dir, under(&key(2)))
        .err()
        .expect("opened under a key");
    assert!(e.to_string().contains("the store at"), "{e}");
    let kind = if cfg!(target_os = "linux") {
        supdb::ErrorKind::WrongKey
    } else {
        supdb::ErrorKind::Unsupported
    };
    assert_eq!(e.kind(), kind, "{e}");
    assert_eq!(names(&dir), before, "a refused open changed the directory");

    let db = Db::open(&dir, small()).unwrap();
    holds(&db, 2_000);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------- on a filesystem that can encrypt --

fn encrypting() -> (PathBuf, PathBuf) {
    let var = |name: &str| {
        std::env::var(name).unwrap_or_else(|_| {
            panic!("{name} is not set: these tests run through `scripts/check.sh fscrypt`")
        })
    };
    (
        var("SUPDB_FSCRYPT_DIR").into(),
        var("SUPDB_FSCRYPT_IMAGE").into(),
    )
}

fn on_the_filesystem(name: &str) -> PathBuf {
    let d = encrypting()
        .0
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// Everything the filesystem holds, written through to its file.
#[cfg(target_os = "linux")]
fn written_through(dir: &Path) {
    use std::os::fd::AsRawFd;
    let d = std::fs::File::open(dir).unwrap();
    // SAFETY: a sync of the filesystem a descriptor this function owns is on.
    assert_eq!(unsafe { libc::syncfs(d.as_raw_fd()) }, 0);
}

/// Which of `needles` the filesystem's own bytes hold, as the device has
/// them. Read a megabyte at a time, each piece with the tail of the one
/// before it, and a piece of nothing but zeroes, which is most of a
/// filesystem in a sparse file, is not searched.
#[cfg(target_os = "linux")]
fn on_the_device(needles: &[&[u8]]) -> Vec<bool> {
    use std::io::Read;
    let longest = needles.iter().map(|n| n.len()).max().unwrap();
    let mut image = std::fs::File::open(encrypting().1).expect("the filesystem's file");
    let mut found = vec![false; needles.len()];
    let mut buf = vec![0u8; longest + (1 << 20)];
    let mut tail = 0usize;
    loop {
        let n = image.read(&mut buf[tail..]).unwrap();
        if n == 0 {
            break;
        }
        let have = tail + n;
        if buf[..have].iter().any(|&b| b != 0) {
            for (needle, hit) in needles.iter().zip(found.iter_mut()) {
                *hit = *hit || buf[..have].windows(needle.len()).any(|w| w == *needle);
            }
        }
        tail = have.min(longest - 1);
        buf.copy_within(have - tail..have, 0);
    }
    found
}

/// A store under a key: it reads as itself, and the device holds none of
/// its keys or its values. Beside it, a file written in the clear on the
/// same filesystem, which the same search of the device does find: the
/// search can see.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs a filesystem that can encrypt: scripts/check.sh fscrypt"]
fn a_store_under_a_key_is_ciphertext_on_the_device_and_reads_as_itself() {
    let (dir, key) = (on_the_filesystem("store"), key(11));
    let n = 20_000;
    let mut db = Db::create(&dir, under(&key)).expect("a store under a key");
    assert_eq!(dirkey::state(&dir).unwrap(), DirState::Unlocked);
    fill(&mut db, n);
    holds(&db, n);
    db.close().unwrap();

    // Every kind of file the store keeps is there, by its own name.
    let files = names(&dir);
    for kind in ["wal-", "manifest", "par-"] {
        assert!(
            files.iter().any(|f| f.starts_with(kind)),
            "no {kind} file in {files:?}"
        );
    }

    // Open again under the key, and with none while the kernel holds it.
    let db = Db::open(&dir, under(&key)).expect("open under the key");
    holds(&db, n);
    drop(db);
    let db = Db::open(&dir, small()).expect("open with the key already held");
    holds(&db, n);
    drop(db);

    let clear = encrypting()
        .0
        .join(format!("clear-{}.txt", std::process::id()));
    std::fs::write(
        &clear,
        format!("a file {MARK}-AND-FOUND, beside the store").repeat(200),
    )
    .unwrap();
    written_through(&dir);
    let (control, a_key, a_value) = (
        format!("{MARK}-AND-FOUND"),
        format!("key-{MARK}-"),
        format!(", {MARK}, "),
    );
    // Its keys and its values, which are this test's own words. Not its
    // files' names: every store's are the same, so one store in the clear
    // anywhere on the filesystem puts them on the device, and the names are
    // held by the locked store's listing instead.
    let found = on_the_device(&[control.as_bytes(), a_key.as_bytes(), a_value.as_bytes()]);
    assert!(
        found[0],
        "the control: a file in the clear is not found on the device"
    );
    assert!(!found[1], "a key in the clear");
    assert!(!found[2], "a value in the clear");
    let _ = std::fs::remove_file(&clear);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A key given up: the store is refused by name, its files' names are not
/// its own, a wrong key is refused and leaves it locked, and its own key
/// opens it as it was.
#[test]
#[ignore = "needs a filesystem that can encrypt: scripts/check.sh fscrypt"]
fn a_locked_store_is_refused_by_name_and_opens_under_its_key() {
    let (dir, key, other) = (on_the_filesystem("locked"), key(12), key(13));
    let n = 6_000;
    let mut db = Db::create(&dir, under(&key)).unwrap();
    fill(&mut db, n);
    db.close().unwrap();
    let unlocked = names(&dir);

    // A key that is not the directory's gives nothing up, and nor does any
    // of a directory in the clear.
    let e = dirkey::lock(&dir, &other).expect_err("another key given up");
    assert_eq!(e.kind(), supdb::ErrorKind::WrongKey, "{e}");
    assert_eq!(dirkey::state(&dir).unwrap(), DirState::Unlocked);
    let e = dirkey::lock(&encrypting().0, &key).expect_err("a key of the clear given up");
    assert_eq!(e.kind(), supdb::ErrorKind::WrongKey, "{e}");
    assert_eq!(dirkey::state(&dir).unwrap(), DirState::Unlocked);

    // Under a file still open the key is given up and not yet forgotten:
    // what is open reads on, and nothing else opens.
    let held = std::fs::File::open(dir.join(&unlocked[0])).unwrap();
    assert!(
        !dirkey::lock(&dir, &key).unwrap(),
        "forgotten under an open file"
    );
    assert_eq!(dirkey::state(&dir).unwrap(), DirState::Locked);
    let len = held.metadata().unwrap().len();
    assert_eq!(
        std::io::copy(&mut &held, &mut std::io::sink()).unwrap(),
        len
    );
    assert!(std::fs::File::create(dir.join("another")).is_err());
    drop(held);
    assert!(dirkey::lock(&dir, &key).unwrap(), "not given up");
    assert_eq!(dirkey::state(&dir).unwrap(), DirState::Locked);
    assert!(
        dirkey::lock(&dir, &key).unwrap(),
        "given up twice is given up"
    );

    let locked = names(&dir);
    assert_eq!(locked.len(), unlocked.len());
    assert!(
        locked.iter().all(|f| !unlocked.contains(f)),
        "a name readable: {locked:?}"
    );

    let e = Db::open(&dir, small()).err().expect("opened with no key");
    assert!(e.to_string().contains("its key is not held"), "{e}");
    assert_eq!(e.kind(), supdb::ErrorKind::WrongKey, "{e}");
    let e = Db::open(&dir, under(&other))
        .err()
        .expect("opened under another key");
    assert!(e.to_string().contains("another key"), "{e}");
    assert_eq!(e.kind(), supdb::ErrorKind::WrongKey, "{e}");
    assert_eq!(
        dirkey::state(&dir).unwrap(),
        DirState::Locked,
        "a wrong key unlocked it"
    );
    assert_eq!(names(&dir), locked, "a refused open changed the directory");

    let mut db = Db::open(&dir, under(&key)).expect("open under its key");
    // The next run's file (`Options::run_spare`) is the segment work's to
    // make at its first turn, which no step of the open waits for: waited
    // for by its state, past 1 (its id reserved, its file not made), and
    // set aside -- one empty `direct-` file at most -- before the names
    // are held to the ones the store had in the clear.
    let t = std::time::Instant::now();
    while db.run_spare_state() == 1 {
        assert!(
            t.elapsed().as_secs() < 60,
            "the next run's file never settled"
        );
        std::thread::yield_now();
    }
    let opened = names(&dir);
    let spares: Vec<&String> = opened
        .iter()
        .filter(|n| {
            n.starts_with("direct-")
                && n.ends_with(".tmp")
                && std::fs::metadata(dir.join(n)).unwrap().len() == 0
        })
        .collect();
    assert!(spares.len() <= 1, "{opened:?}");
    let opened: Vec<String> = opened
        .iter()
        .filter(|n| !spares.contains(n))
        .cloned()
        .collect();
    assert_eq!(opened, unlocked);
    holds(&db, n);
    // And it goes on as a store: more writes, another seal, another open.
    for i in n..n + 2_000 {
        db.append(&k(i), &v(i, 0));
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.close().unwrap();
    let db = Db::open(&dir, under(&key)).unwrap();
    let mut seen = 0u32;
    db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
        .unwrap();
    assert_eq!(seen, n + 2_000);
    drop(db);
    assert!(dirkey::lock(&dir, &key).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A key offered to one store and refused is not taken from another that is
/// open under it: the kernel keeps one claim on a key a user, however many
/// stores the user has open under it, so a refusal that gave the key up
/// left the open store's next file refused.
#[test]
#[ignore = "needs a filesystem that can encrypt: scripts/check.sh fscrypt"]
fn a_wrong_key_refused_leaves_the_store_open_under_it_alone() {
    let (mine, mines) = (on_the_filesystem("mine"), key(19));
    let (live, lives) = (on_the_filesystem("live"), key(20));
    let n = 1_000;
    let mut db = Db::create(&mine, under(&mines)).unwrap();
    fill(&mut db, n);
    db.close().unwrap();
    let mut db = Db::create(&live, under(&lives)).unwrap();
    fill(&mut db, n);
    let mut next = n;
    let mut goes_on = |what: &str| {
        assert_eq!(
            dirkey::state(&live).unwrap(),
            DirState::Unlocked,
            "{what}: the live store's key was given up"
        );
        for i in next..next + n {
            db.append(&k(i), &v(i, 0));
        }
        next += n;
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    };

    let e = Db::open(&mine, under(&lives))
        .err()
        .expect("opened under another key");
    assert!(e.to_string().contains("another key"), "{e}");
    goes_on("a refused open");
    let e = Db::create(&mine.join("inner"), under(&lives))
        .err()
        .expect("made under another key");
    assert!(e.to_string().contains("another policy"), "{e}");
    goes_on("a refused create");
    // A directory with no policy that the kernel will not give one, for it
    // is not empty: an unfinished creation in the clear, its `LOCK` taken.
    let unfinished = on_the_filesystem("unfinished");
    std::fs::create_dir(&unfinished).unwrap();
    std::fs::write(unfinished.join("LOCK"), b"").unwrap();
    let e = Db::create(&unfinished, under(&lives))
        .err()
        .expect("a policy set on a directory that holds a file");
    assert!(e.to_string().contains("while it is empty"), "{e}");
    goes_on("a refused policy");

    let mut seen = 0u32;
    db.scan(b"", usize::MAX, kv(&mut |_k, _v| seen += 1))
        .unwrap();
    assert_eq!(seen, next);
    db.close().unwrap();
    drop(Db::open(&live, under(&lives)).unwrap());
    assert!(dirkey::lock(&live, &lives).unwrap());
    assert!(dirkey::lock(&mine, &mines).unwrap());
    for d in [&mine, &live, &unfinished] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Where the kernel is not to be asked for a directory's policy, the
/// attribute the filesystem shows of it says whether there is one: a store
/// under a key is refused by name, its files left, and a directory beside it
/// with no policy makes and opens a store in the clear.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs a filesystem that can encrypt: scripts/check.sh fscrypt"]
fn a_policy_that_may_not_be_asked_for_is_told_by_the_directorys_attributes() {
    use common::Calls;
    let (dir, key) = (on_the_filesystem("unasked"), key(41));
    let mut db = Db::create(&dir, under(&key)).unwrap();
    fill(&mut db, 1_000);
    db.close().unwrap();
    let left = names(&dir);
    for code in [libc::EPERM, libc::ENOSYS] {
        let e = common::under(Calls::All(libc::SYS_ioctl), code, || {
            Db::open(&dir, small()).err()
        })
        .expect("opened with its key unasked for");
        assert!(e.to_string().contains("the directory is encrypted"), "{e}");
        assert_eq!(names(&dir), left);
    }
    let clear = on_the_filesystem("unasked-clear");
    common::under(Calls::All(libc::SYS_ioctl), libc::EPERM, || {
        let mut db = Db::create(&clear, small()).unwrap();
        // Of other bytes than the tests look for on the device.
        db.put(b"plain", b"bytes");
        db.commit().unwrap();
        db.close().unwrap();
        let mut got = Vec::new();
        Db::open(&clear, small())
            .unwrap()
            .read_all(b"plain", vf(&mut |v| got.extend_from_slice(v)))
            .unwrap();
        assert_eq!(got, b"bytes");
    });
    let db = Db::open(&dir, under(&key)).unwrap();
    holds(&db, 1_000);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&clear);
}

/// A directory already under a key takes a store under that key and
/// refuses one under another: a directory made inside an encrypted one is
/// under its key from birth.
#[test]
#[ignore = "needs a filesystem that can encrypt: scripts/check.sh fscrypt"]
fn a_directory_under_one_key_refuses_a_store_under_another() {
    let (outer, key, other) = (on_the_filesystem("outer"), key(14), key(15));
    let db = Db::create(&outer, under(&key)).unwrap();
    drop(db);

    // A store under the other key, which the kernel then gives up: locked
    // for as long as nobody hands that key over again.
    let others = on_the_filesystem("others");
    drop(Db::create(&others, under(&other)).unwrap());
    assert!(dirkey::lock(&others, &other).unwrap());
    assert_eq!(dirkey::state(&others).unwrap(), DirState::Locked);

    let inner = outer.join("inner");
    assert!(!inner.exists(), "the premise: no directory");
    let e = Db::create(&inner, under(&other))
        .err()
        .expect("made under another key");
    assert!(e.to_string().contains("another policy"), "{e}");
    assert_eq!(e.kind(), supdb::ErrorKind::WrongKey, "{e}");
    assert!(
        !inner.exists(),
        "a refused create left the directory it made"
    );
    assert_eq!(
        dirkey::state(&others).unwrap(),
        DirState::Locked,
        "a key refused was handed to the kernel"
    );
    // An open under another key is refused as a creation is.
    let e = Db::open(&outer, under(&other))
        .err()
        .expect("opened under another key");
    assert_eq!(e.kind(), supdb::ErrorKind::WrongKey, "{e}");
    assert_eq!(
        dirkey::state(&others).unwrap(),
        DirState::Locked,
        "a key an open refused was handed to the kernel"
    );
    let _ = std::fs::remove_dir_all(&others);

    let mut db = Db::create(&inner, under(&key)).expect("the same key again");
    fill(&mut db, 1_000);
    holds(&db, 1_000);
    drop(db);
    assert!(dirkey::lock(&outer, &key).unwrap());
    let _ = std::fs::remove_dir_all(&outer);
}

/// A store is kept one way, and is refused the other. A cipher given to a
/// store under the kernel's key finds no store under a cipher. And a store
/// under a cipher, here in a directory the kernel encrypts already, which
/// is the filesystem's business and not the store's, is not opened by the
/// kernel's key or by nothing: it is the cipher's.
#[test]
#[ignore = "needs a filesystem that can encrypt: scripts/check.sh fscrypt"]
#[cfg(feature = "cipher")]
fn a_store_kept_one_way_is_refused_the_other() {
    let (outer, key) = (on_the_filesystem("ways"), key(16));
    let sealed = || Options {
        encryption: Encryption::Cipher(supdb::StoreCipher::new(
            common::Gcm::new(&[16; 32]),
            common::Gcm::new,
        )),
        ..small()
    };
    let n = 3_000;
    {
        let mut db = Db::create(&outer, under(&key)).unwrap();
        fill(&mut db, n);
    }
    let e = Db::open(&outer, sealed())
        .err()
        .expect("a cipher given to a store under the kernel's key")
        .to_string();
    assert!(e.contains("not kept under one"), "{e}");
    holds(&Db::open(&outer, under(&key)).unwrap(), n);

    let inner = outer.join("inner");
    {
        let mut db = Db::create(&inner, sealed()).unwrap();
        fill(&mut db, n);
    }
    assert_eq!(dirkey::state(&inner).unwrap(), DirState::Unlocked);
    // Refused for what it is, before anything is read or written: an open
    // that went on would fail further in, at a manifest it cannot parse,
    // having said nothing of why.
    let before = names(&inner);
    for (opts, what) in [
        (
            under(&key),
            "the kernel's key given to a store under a cipher",
        ),
        (small(), "nothing given to a store under a cipher"),
    ] {
        let e = Db::open(&inner, opts).err().expect(what).to_string();
        assert!(e.contains("kept under a cipher"), "{what}: {e}");
        assert_eq!(names(&inner), before, "{what}");
    }
    holds(&Db::open(&inner, sealed()).unwrap(), n);
}

/// A store under a key left as a crash leaves it -- under `Always`, and
/// under a policy that syncs only at a `sync`, after one -- with a seal in
/// flight between its publish and its fsync, and the commits after the
/// last flush in its log alone: it reopens under its key with every commit
/// it acknowledged, and commits and flushes again.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs a filesystem that can encrypt: scripts/check.sh fscrypt"]
fn a_store_under_a_key_left_by_a_crash_reopens_with_every_acknowledged_commit() {
    for (tag, sync) in [
        ("always", SyncPolicy::Always),
        ("buffered", SyncPolicy::EveryN(u32::MAX)),
    ] {
        let (dir, key) = (on_the_filesystem(&format!("crash-{tag}")), key(14));
        let opts = Options {
            sync,
            ..under(&key)
        };
        let n = 6_000;
        let mut db = Db::create(&dir, opts.clone()).expect("a store under a key");
        fill(&mut db, n);
        // A seal held between its publish and its fsync, and commits after
        // it in the log alone.
        db.hold_seal_durable(true);
        for i in (0..n).step_by(5) {
            db.put(&k(i), &v(i, 2));
            if i % 1000 == 0 {
                db.commit().unwrap();
            }
        }
        db.commit().unwrap();
        db.seal().unwrap();
        for i in (1..n).step_by(5) {
            db.put(&k(i), &v(i, 2));
        }
        db.commit().unwrap();
        if sync != SyncPolicy::Always {
            db.sync().unwrap();
        }
        assert!(db.in_flight().0, "{tag}: the premise, a seal in flight");
        db.crash();
        let mut db = Db::open(&dir, under(&key)).expect("the crash reopens under its key");
        for i in 0..n {
            let mut got: Vec<Vec<u8>> = Vec::new();
            db.read_all(&k(i), vf(&mut |x| got.push(x.to_vec())))
                .unwrap();
            let want = if i % 5 <= 1 {
                v(i, 2)
            } else {
                v(i, u32::from((n - 1 - i).is_multiple_of(3)))
            };
            assert_eq!(got, [want], "{tag}: key {i}");
        }
        db.put(&k(0), &v(0, 3));
        db.commit().unwrap();
        db.flush().unwrap();
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Every file of `dir`: its name, its length, and its bytes where they
/// can be read (a locked directory's files cannot be, without the key).
fn listing(dir: &Path) -> Vec<(String, u64, Option<Vec<u8>>)> {
    names(dir)
        .into_iter()
        .map(|n| {
            let p = dir.join(&n);
            let len = std::fs::symlink_metadata(&p).unwrap().len();
            (n, len, std::fs::read(&p).ok())
        })
        .collect()
}

/// A store is created only in an empty directory or over a creation that
/// never finished, under the kernel's key as in the clear: over a finished
/// store under its key -- unlocked, locked, and given another key -- the
/// creation is refused by its words, `AlreadyExists`, with the directory as
/// found, name for name and byte for byte, and the key's state as it was;
/// the store then opens under its key whole.
#[test]
#[ignore = "needs a filesystem that can encrypt: scripts/check.sh fscrypt"]
fn a_creation_over_a_store_under_a_key_is_refused_and_changes_nothing() {
    let (dir, key, other) = (on_the_filesystem("create-over"), key(17), key(18));
    let n = 2_000;
    let mut db = Db::create(&dir, under(&key)).unwrap();
    fill(&mut db, n);
    db.close().unwrap();
    let refused = |opts: Options, what: &str| {
        let before = listing(&dir);
        let state = dirkey::state(&dir).unwrap();
        let e = Db::create(&dir, opts).err().expect(what);
        assert_eq!(e.kind(), supdb::ErrorKind::Exists, "{what}: {e}");
        assert!(
            e.to_string()
                .contains("a store is created only in an empty directory"),
            "{what}: {e}"
        );
        assert_eq!(listing(&dir), before, "{what}: the directory changed");
        assert!(
            before.iter().any(|(_, _, b)| b.is_some()) == (state == DirState::Unlocked),
            "{what}: premise: the bytes compared where the directory is unlocked"
        );
        assert_eq!(
            dirkey::state(&dir).unwrap(),
            state,
            "{what}: the key's state"
        );
    };
    refused(under(&key), "its own key, unlocked");
    refused(under(&other), "another key, unlocked");
    refused(small(), "no key, unlocked");
    // Locked, the names are the kernel's ciphertext: a directory of files
    // of another to the listing, refused as such before any key is asked.
    assert!(dirkey::lock(&dir, &key).unwrap());
    assert_eq!(dirkey::state(&dir).unwrap(), DirState::Locked);
    refused(under(&key), "its own key, locked");
    refused(under(&other), "another key, locked");
    let db = Db::open(&dir, under(&key)).expect("open under its key");
    holds(&db, n);
    drop(db);
    assert!(dirkey::lock(&dir, &key).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}
