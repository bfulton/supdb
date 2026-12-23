use super::*;

/// A promotion that fails on the way takes back the names it linked and
/// leaves the store as it was, so that the flush after it makes the same
/// promotion under the same names.
fn key(k: u32) -> Vec<u8> {
    format!("key-{k:06}").into_bytes()
}

/// Where the promotion fails.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fails {
    /// At the last piece's link: its file is gone from its name.
    Link,
    /// At the last piece's open under its new name, the link made: what
    /// stands at its name is no segment.
    Open,
}

/// Two hundred ascending keys more, from `from`, sealed as one piece.
fn piece(db: &mut Db, from: u32) {
    for k in from..from + 200 {
        db.append(&key(k), b"v");
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
}

/// The names in the store's directory that say a segment, or with
/// `indexes` an ordered index.
fn named(d: &Path, indexes: bool) -> Vec<String> {
    let mut names: Vec<String> = vault::names(d)
        .unwrap()
        .into_iter()
        .filter(|n| n.starts_with("ord-") == indexes && (indexes || n.ends_with(".sup")))
        .collect();
    names.sort();
    names
}

fn live(db: &Db) -> Vec<String> {
    let _op = db.op();
    let mut names: Vec<String> = db.segs().iter().map(|s| s.name.clone()).collect();
    names.sort();
    names
}

/// `parts` partitions of ascending keys and `pieces` pieces above them,
/// the last piece's name made to fail the flush's promotion as `fails`
/// says, then put back.
fn a_failed_promotion_is_made_again(tag: &str, opts: Options, parts: u32, pieces: u32) {
    for fails in [Fails::Link, Fails::Open] {
        let what = format!("{tag}, {parts} and {pieces}, {fails:?}");
        let d = std::env::temp_dir().join(format!(
            "supdb-next-promote-{tag}-{parts}-{pieces}-{fails:?}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for p in 0..parts {
            piece(&mut db, p * 200);
            db.flush().unwrap();
        }
        for p in parts..parts + pieces {
            piece(&mut db, p * 200);
        }
        assert_eq!(
            db.levels(),
            (parts as usize, pieces as usize),
            "premise, {what}"
        );
        // Where the store's files are named, under a cipher in its vault.
        let at = db.dir.clone();
        let before = live(&db);
        assert_eq!(named(&at, false), before, "premise, {what}");
        let indexes = named(&at, true);
        assert_eq!(indexes.len(), before.len(), "premise, {what}");
        let promoted = db.promotions();
        let last = {
            let _op = db.op();
            let last = db
                .segs()
                .iter()
                .max_by_key(|s| s.raw().key_at(0).map(|k| k.to_vec()));
            last.unwrap().name.clone()
        };
        vault::rename(at.join(&last), at.join("aside")).unwrap();
        if fails == Fails::Open {
            use std::io::Write;
            let mut f = vault::create(at.join(&last)).unwrap();
            f.write_all(b"no segment").unwrap();
        }
        let e = db.flush().expect_err(&format!("premise, {what}"));
        assert_ne!(e.kind(), crate::ErrorKind::Kept, "premise, {what}: {e}");
        if fails == Fails::Open {
            vault::remove_file(at.join(&last)).unwrap();
        }
        vault::rename(at.join("aside"), at.join(&last)).unwrap();
        assert_eq!(live(&db), before, "{what}: the live set after {e}");
        assert_eq!(
            named(&at, false),
            before,
            "{what}: the names left after {e}"
        );
        assert_eq!(named(&at, true), indexes, "{what}: the indexes left");
        assert_eq!(db.promotions(), promoted, "{what}: counted and not made");
        db.flush()
            .unwrap_or_else(|e| panic!("{what}: the flush after: {e}"));
        let all = parts + pieces;
        assert_eq!(db.levels(), (all as usize, 0), "{what}: promoted");
        assert_eq!(named(&at, false), live(&db), "{what}: the names after");
        for reopened in [false, true] {
            if reopened {
                drop(db);
                db = Db::open(&d, opts.clone()).unwrap();
            }
            for k in 0..all * 200 {
                let mut got = Vec::new();
                db.read_all(&key(k), |v| got.push(v.to_vec())).unwrap();
                assert_eq!(got, [b"v"], "{what}: key {k}, reopened {reopened}");
            }
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

fn opts() -> Options {
    Options {
        partition_bytes: Some(64 << 20),
        l0_trigger: 64,
        publish_in_background: false,
        ..Options::default()
    }
}

#[test]
fn a_promotion_that_failed_is_made_by_the_next_flush() {
    for (parts, pieces) in [(1, 1), (1, 2), (0, 2)] {
        a_failed_promotion_is_made_again("files", opts(), parts, pieces);
        let one = Options {
            one_file: true,
            ..opts()
        };
        a_failed_promotion_is_made_again("one", one, parts, pieces);
    }
}

#[cfg(all(target_os = "linux", feature = "cipher"))]
#[test]
fn a_promotion_that_failed_under_a_cipher_is_made_by_the_next_flush() {
    for (parts, pieces) in [(1, 1), (1, 2), (0, 2)] {
        let o = Options {
            encryption: Encryption::Cipher(vault::tests::cipher(11)),
            ..opts()
        };
        a_failed_promotion_is_made_again("cipher", o, parts, pieces);
    }
}
