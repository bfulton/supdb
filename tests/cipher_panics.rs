//! A caller's cipher that fails a decrypt part way through an operation, by
//! a panic or by refusing the tag: what the operation, and every read after
//! it, answers.

#![cfg(feature = "cipher")]
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::sync::Arc;
use supdb::crypt::{Aead, NONCE, TAG};
use supdb::{Db, Encryption, Options, Reader, StoreCipher};

mod common;
use common::{kv, vf, Gcm};

/// A decrypt that fails, once.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fails {
    ByPanic,
    ByTag,
}

/// Which decrypt fails: the one that takes `left` to nothing, of those the
/// test's own thread makes, or of any thread's.
struct Armed {
    left: AtomicI64,
    how: Fails,
    anyone: bool,
}

thread_local! {
    /// The thread that runs the operations.
    static MINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct Failing(Gcm, Arc<Armed>);

impl Aead for Failing {
    fn encrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8]) -> [u8; TAG] {
        self.0.encrypt(nonce, aad, buf)
    }
    fn decrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8], tag: &[u8; TAG]) -> bool {
        let counted = self.1.left.load(SeqCst) > 0 && (self.1.anyone || MINE.get());
        if counted && self.1.left.fetch_sub(1, SeqCst) == 1 {
            match self.1.how {
                Fails::ByPanic => panic!("a test's panic of the caller's cipher"),
                Fails::ByTag => return false,
            }
        }
        self.0.decrypt(nonce, aad, buf, tag)
    }
}

const KEYS: u32 = 8000;

fn key(i: u32) -> Vec<u8> {
    format!("k{i:05}").into_bytes()
}

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

fn options(armed: &Arc<Armed>) -> Options {
    let (a, b) = (armed.clone(), armed.clone());
    let cipher = StoreCipher::new(Failing(Gcm::new(&[7; 32]), a), move |k| {
        Failing(Gcm::new(k), b.clone())
    });
    Options {
        // Under the store's size, so that the reads decrypt as they go.
        encryption: Encryption::Cipher(cipher.cache_bytes(256 << 10)),
        partition_bytes: Some(128 << 10),
        ..common::machine_options()
    }
}

/// Where the handle stands as the operation begins.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Form {
    /// One that has read nothing.
    Fresh,
    /// One that has scanned, commits behind in the live table.
    Behind,
    /// And in a table frozen since, whose seal has not landed.
    Frozen,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Doing {
    Scan,
    Gets,
    Cursor,
    Transaction,
    Writer,
}

fn scanned(r: &Reader) -> supdb::Result<Model> {
    let mut got = Model::new();
    r.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| {
            got.insert(k.to_vec(), v.to_vec());
        }),
    )?;
    Ok(got)
}

fn walked(r: &Reader) -> supdb::Result<Model> {
    let (mut got, mut c) = (Model::new(), r.cursor(b"", usize::MAX));
    while let Some((k, v)) = c.next_value()? {
        got.insert(k.to_vec(), v.to_vec());
    }
    Ok(got)
}

fn got_each(r: &Reader) -> supdb::Result<Model> {
    let mut got = Model::new();
    for i in (0..KEYS).step_by(7) {
        let mut v = None;
        r.read_all(&key(i), vf(&mut |b| v = Some(b.to_vec())))?;
        got.extend(v.map(|v| (key(i), v)));
    }
    Ok(got)
}

/// `n` keys put and committed, a stride through the store that `round` moves.
fn written(db: &mut Db, model: &mut Model, round: u32, n: u32) -> supdb::Result<()> {
    let mut doubt = Model::new();
    written_or(db, model, &mut doubt, round, n)
}

/// `written`, with a batch whose commit did not answer `Ok` left in `doubt`.
fn written_or(
    db: &mut Db,
    model: &mut Model,
    doubt: &mut Model,
    round: u32,
    n: u32,
) -> supdb::Result<()> {
    for i in 0..n {
        let (k, v) = (key((i * 67 + round * 13) % KEYS), vec![round as u8; 100]);
        db.put(&k, &v);
        doubt.insert(k, v);
    }
    db.commit()?;
    model.append(doubt);
    Ok(())
}

/// The store read whole by every way there is, each answer an error or the
/// model: how many were errors.
fn never_wrong(db: &Db, h: &Reader, model: &Model, what: &str) -> usize {
    let same = |r: supdb::Result<Model>, by: &str| match r {
        Ok(got) => {
            assert!(
                got == *model,
                "{what}: {by} answered Ok and wrong: {} keys of {}, {} values otherwise",
                got.len(),
                model.len(),
                model.iter().filter(|(k, v)| got.get(*k) != Some(v)).count()
            );
            0
        }
        Err(_) => 1,
    };
    let mut errors = same(scanned(h), "the handle's scan");
    errors += same(scanned(h), "the handle's scan after it");
    errors += same(walked(h), "the handle's cursor");
    errors += same(scanned(db), "the store's own scan");
    if let Ok(new) = db.reader() {
        errors += same(scanned(&new), "a new handle's scan");
    }
    errors
}

/// `doing` over a store whose handle stands as `form` says, with the `nth`
/// decrypt from its start failing: false where it made fewer.
fn one(dir: &Path, model: &mut Model, doing: Doing, form: Form, how: Fails, nth: i64) -> bool {
    let what = format!("{doing:?} {form:?} {how:?} at {nth}");
    let armed = Arc::new(Armed {
        left: AtomicI64::new(0),
        how,
        anyone: doing == Doing::Writer,
    });
    MINE.set(true);
    let mut db = Db::open(dir, options(&armed)).unwrap_or_else(|e| panic!("{what}: {e}"));
    let h = db.reader().unwrap();
    // Reopened whole, whatever the round before left.
    assert_eq!(never_wrong(&db, &h, model, &what), 0, "{what}: at the open");
    let round = nth as u32 % 200 + 1;
    let h = match form {
        Form::Fresh => db.reader().unwrap(),
        _ => h,
    };
    if form != Form::Fresh {
        written(&mut db, model, round, 60).unwrap();
    }
    if form == Form::Frozen {
        db.hold_seal_landing(true);
        db.seal().unwrap();
        written(&mut db, model, round + 1, 60).unwrap();
        assert!(
            db.frozen_tables() > 0,
            "{what}: the premise, a frozen table"
        );
    }
    // What was read above stays in the clear until the cache's own thread has
    // given it back: a read before that decrypts nothing.
    let cache = || db.cipher_counts().unwrap().cache;
    common::wait_for("a cache at its budget", || cache().held <= cache().budget);
    let mut doubt = Model::new();
    armed.left.store(nth, SeqCst);
    let whole = model.clone();
    let ran = catch_unwind(AssertUnwindSafe(|| match doing {
        Doing::Scan => scanned(&h).map(|got| assert!(got == whole, "{what}: Ok and wrong")),
        Doing::Cursor => walked(&h).map(|got| assert!(got == whole, "{what}: Ok and wrong")),
        Doing::Gets => got_each(&h).map(|got| {
            for i in (0..KEYS).step_by(7) {
                assert_eq!(got.get(&key(i)), whole.get(&key(i)), "{what}: Ok and wrong");
            }
        }),
        Doing::Transaction => {
            let mut t = db.begin();
            for i in (0..KEYS).step_by(11) {
                let mut v = None;
                t.read_all(&key(i), vf(&mut |b| v = Some(b.to_vec())))?;
                assert_eq!(v.as_ref(), whole.get(&key(i)), "{what}: Ok and wrong");
                let swapped = t.put_if(&key(i), v.as_deref(), &[round as u8; 90])?;
                assert!(swapped, "{what}: Ok and wrong");
                doubt.insert(key(i), vec![round as u8; 90]);
            }
            t.commit()?;
            model.append(&mut doubt);
            Ok(())
        }
        Doing::Writer => {
            db.hold_seal_landing(false);
            written_or(&mut db, model, &mut doubt, round + 2, 300)
                .and_then(|()| db.flush())
                .and_then(|()| db.settle())
        }
    }));
    let fired = armed.left.swap(0, SeqCst) <= 0;
    db.hold_seal_landing(false);
    let answer = ran.unwrap_or_else(|_| panic!("{what}: unwound to the caller"));
    if let Err(e) = &answer {
        assert!(fired, "{what}: {e}");
        let said = e.to_string();
        assert!(
            how == Fails::ByTag || said.contains("the caller's cipher"),
            "{what}: {said}"
        );
    }
    let errors = never_wrong(&db, &h, model, &what);
    assert!(
        fired || errors == 0,
        "{what}: an error with no decrypt failed"
    );
    drop(h);
    drop(db);
    // A batch whose commit failed is in the store whole or not at all.
    if !doubt.is_empty() {
        let db = Db::open(dir, options(&armed)).unwrap_or_else(|e| panic!("{what}: {e}"));
        let got = scanned(&db).unwrap();
        if got != *model {
            model.append(&mut doubt);
            assert!(got == *model, "{what}: a part of a failed commit");
        }
        drop(db);
    }
    fired
}

fn every_decrypt(doing: Doing) {
    for form in [Form::Fresh, Form::Behind, Form::Frozen] {
        for how in [Fails::ByPanic, Fails::ByTag] {
            let dir = common::scratch_name(&format!("cipher-fails-{doing:?}-{form:?}-{how:?}"));
            let calm = Arc::new(Armed {
                left: AtomicI64::new(0),
                how,
                anyone: false,
            });
            let mut model = Model::new();
            let mut db = Db::create(&dir, options(&calm)).unwrap();
            for i in 0..KEYS {
                let k = key(i * 1999 % KEYS);
                db.put(&k, &[0; 120]);
                model.insert(k, vec![0; 120]);
            }
            db.commit().unwrap();
            db.flush().unwrap();
            db.settle().unwrap();
            db.close().unwrap();
            // A writer's are its commit's, its seal's and then its merges', a
            // few hundred: thinner, and to the last.
            let (most, thin) = match doing {
                Doing::Writer => (i64::MAX, 12),
                _ => (60, 20),
            };
            let (mut nth, mut fired) = (1, 0);
            while nth <= most && one(&dir, &mut model, doing, form, how, nth) {
                fired += 1;
                nth += 1 + nth / thin;
            }
            println!("{doing:?} {form:?} {how:?}: {fired} failed, to the {nth}th");
            assert!(fired > 0, "{doing:?} {form:?}: the premise, a decrypt");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[test]
fn a_scan_whose_cipher_fails_leaves_no_read_wrong() {
    every_decrypt(Doing::Scan);
}

#[test]
fn a_get_whose_cipher_fails_leaves_no_read_wrong() {
    every_decrypt(Doing::Gets);
}

#[test]
fn a_cursor_whose_cipher_fails_leaves_no_read_wrong() {
    every_decrypt(Doing::Cursor);
}

#[test]
fn a_transaction_whose_cipher_fails_leaves_no_read_wrong() {
    every_decrypt(Doing::Transaction);
}

#[test]
fn a_writer_whose_cipher_fails_leaves_no_read_wrong() {
    every_decrypt(Doing::Writer);
}

/// A merge with nothing beside it, each of its decrypts failing in turn, its
/// opens of its inputs first: the flush that made it answers with the
/// cipher's words, and never that an input is damaged, which it would be by
/// what the reader finds where a chunk did not decrypt. Or the merge is made:
/// the decrypt that failed was of what its output is opened without. Either
/// way the store opens whole after it.
#[test]
fn a_merge_whose_cipher_panics_says_so_at_every_decrypt() {
    let kept = common::scratch("cipher-panics-merge");
    let dir = common::scratch("cipher-panics-merge-at");
    let armed = Arc::new(Armed {
        left: AtomicI64::new(0),
        how: Fails::ByPanic,
        anyone: true,
    });
    // No merge but the one the flush asks for.
    let opts = || Options {
        l0_trigger: 64,
        merge_plan_idle: false,
        ..options(&armed)
    };
    let open = |what: &str| Db::open(&dir, opts()).unwrap_or_else(|e| panic!("{what}: {e}"));
    let mut model = Model::new();
    let mut db = Db::create(&kept, opts()).unwrap();
    written(&mut db, &mut model, 1, 2000).unwrap();
    db.flush().unwrap();
    written(&mut db, &mut model, 2, 500).unwrap();
    db.seal().unwrap();
    common::wait_for("the seal's landing", || !db.in_flight().0);
    // Dropped: a close would merge.
    drop(db);
    let (mut refused, mut made) = (0, 0);
    for nth in 1.. {
        let what = format!("at {nth}");
        let _ = std::fs::remove_dir_all(&dir);
        common::copy_dir(&kept, &dir);
        let mut db = open(&what);
        let (parts, pieces) = db.levels();
        assert!(parts > 1 && pieces > 0, "premise: {parts} and {pieces}");
        armed.left.store(nth, SeqCst);
        let ran = db.flush();
        let fired = armed.left.swap(0, SeqCst) <= 0;
        match &ran {
            Ok(()) => assert_eq!(db.levels().1, 0, "{what}: Ok, and pieces not merged"),
            Err(e) => {
                let said = e.to_string();
                assert!(fired, "{what}, no decrypt failed: {said}");
                assert!(said.contains("the caller's cipher"), "{what}: {said}");
            }
        }
        drop(db);
        let db = open(&what);
        assert!(scanned(&db).unwrap() == model, "{what}: opened, not whole");
        assert!(
            ran.is_err() || db.levels().1 == 0,
            "{what}: Ok, and not merged"
        );
        if !fired {
            break;
        }
        *(if ran.is_ok() { &mut made } else { &mut refused }) += 1;
    }
    println!("a merge's decrypts: {refused} refused it, {made} did not");
    assert!(refused > 10, "premise: {refused} decrypts of a merge's");
    for d in [kept, dir] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// An open whose cipher panics is refused in words that say so, whichever
/// decrypt it is -- the store's key, a slot, a log file's key, a record of
/// the log, a file's first chunk -- and takes nothing for the store's end or
/// for a slot to fall back past: the open after it holds every commit.
#[test]
fn an_open_whose_cipher_panics_is_refused_and_takes_nothing_for_the_logs_end() {
    let dir = common::scratch_name("cipher-fails-open");
    let armed = Arc::new(Armed {
        left: AtomicI64::new(0),
        how: Fails::ByPanic,
        anyone: true,
    });
    let mut model = Model::new();
    let mut db = Db::create(&dir, options(&armed)).unwrap();
    written(&mut db, &mut model, 1, 3000).unwrap();
    db.flush().unwrap();
    // Two slots, and commits in the log past the newer one's.
    written(&mut db, &mut model, 2, 500).unwrap();
    db.flush().unwrap();
    for round in 3..20 {
        written(&mut db, &mut model, round, 20).unwrap();
    }
    db.crash();
    let mut refused = 0;
    for nth in 1.. {
        armed.left.store(nth, SeqCst);
        let ran = catch_unwind(AssertUnwindSafe(|| Db::open(&dir, options(&armed))));
        let fired = armed.left.swap(0, SeqCst) <= 0;
        let opened = ran.unwrap_or_else(|_| panic!("{nth}: unwound to the caller"));
        match opened {
            Err(e) => {
                assert!(fired, "{nth}: {e}");
                assert!(e.to_string().contains("the caller's cipher"), "{nth}: {e}");
                refused += 1;
            }
            Ok(db) => {
                // On a thread of the store's own, once the open had answered.
                match scanned(&db) {
                    Ok(got) => assert!(got == model, "{nth}: opened Ok and wrong"),
                    Err(e) => assert!(fired, "{nth}: {e}"),
                }
                db.crash();
            }
        }
        let db = Db::open(&dir, options(&armed)).unwrap();
        assert!(scanned(&db).unwrap() == model, "{nth}: the open after it");
        db.crash();
        if !fired {
            break;
        }
    }
    println!("{refused} opens refused");
    assert!(refused > 20, "the premise, a decrypt a record: {refused}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// And so where the cipher panics as the store is made: as it wraps the
/// store's key, or as a file's cipher is made of its key. Nothing of a store
/// is left.
#[test]
fn a_create_whose_cipher_panics_is_refused_and_leaves_no_store() {
    struct NoWrap;
    impl Aead for NoWrap {
        fn encrypt(&self, _: &[u8; NONCE], _: &[u8], _: &mut [u8]) -> [u8; TAG] {
            panic!("a test's panic of the master")
        }
        fn decrypt(&self, _: &[u8; NONCE], _: &[u8], _: &mut [u8], _: &[u8; TAG]) -> bool {
            false
        }
    }
    let no_key = |_: &[u8; 32]| -> Gcm { panic!("a test's panic of the maker") };
    for (words, cipher) in [
        (
            "a test's panic of the master",
            StoreCipher::new(NoWrap, Gcm::new),
        ),
        (
            "a test's panic of the maker",
            StoreCipher::new(Gcm::new(&[7; 32]), no_key),
        ),
    ] {
        let dir = common::scratch_name("cipher-fails-create");
        let o = Options {
            encryption: Encryption::Cipher(cipher),
            ..common::machine_options()
        };
        let ran = catch_unwind(AssertUnwindSafe(|| Db::create(&dir, o)));
        let e = ran.expect("unwound to the caller").err().expect("a store");
        assert!(e.to_string().contains(words), "{e}");
        assert!(!dir.exists(), "{words}: a store's directory left");
    }
}
