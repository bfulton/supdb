use super::*;

/// A segment the store's record names and the directory does not hold
/// is the store's damage where the open maps it: `InvalidData` in words
/// that say it is not in the store, the missing file's `NotFound` and
/// its code under them. No open of a store reaches it -- the open's look
/// at its manifest slot refuses such a store first, in its own words --
/// so the map is asked for a name the directory does not hold here.
#[test]
fn a_segment_not_in_the_directory_is_damage_with_the_missing_file_under_it() {
    let dir = std::env::temp_dir().join(format!("supdb-next-seg-missing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let name = "seg-00000000-0000000000000001.sup";
    let e = Seg::open_full(
        Home::at(&dir),
        name,
        false,
        false,
        true,
        KeyRow::Verify,
        None,
    )
    .err()
    .expect("no file to map");
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{e}");
    assert_eq!(crate::Error::from(e).kind(), crate::ErrorKind::Damaged);
    let e = Seg::open_full(
        Home::at(&dir),
        name,
        false,
        false,
        true,
        KeyRow::Verify,
        None,
    )
    .err()
    .expect("no file to map");
    let words = e.to_string();
    assert!(
        words.starts_with(&format!(
            "the manifest names segment {name}, which is not in the store: "
        )),
        "{words}"
    );
    let under = std::error::Error::source(&e)
        .and_then(|s| s.downcast_ref::<std::io::Error>())
        .expect("the missing file under the damage");
    assert_eq!(under.kind(), std::io::ErrorKind::NotFound, "{under}");
    assert_eq!(crate::error::raw_code(under), Some(libc::ENOENT));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The key sections verified by opens on this thread since it last asked.
fn read() -> u64 {
    segment_open::KEY_ROWS_READ.with(|n| n.replace(0))
}

/// A segment whose ordered index is gone is verified once by the open that
/// composes it again, and by none where this process has verified it.
#[test]
fn an_index_composed_again_verifies_its_segment_once() {
    let dir = std::env::temp_dir().join(format!("supdb-next-ord-once-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut db = Db::create(&dir, Options::default()).unwrap();
    for k in 0..500u32 {
        db.append(&k.to_be_bytes(), b"value");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let name = {
        let _op = db.op();
        db.segs()[0].name.clone()
    };
    db.close().unwrap();
    assert!(name.starts_with("par-"), "premise: {name}");
    let ord = dir.join(Db::ord_name_for(&name).unwrap());
    let checks = std::sync::Arc::new(crate::flatindex::StoreChecks::default());
    for (check, verified) in [
        (Some(KeyCheck::AtFirstRead), 1),
        (Some(KeyCheck::AtOpen), 1),
        (Some(KeyCheck::Never), 1),
        // As the open takes a segment it has verified.
        (None, 0),
    ] {
        std::fs::remove_file(&ord).unwrap();
        read();
        let seg = match check {
            Some(c) => Seg::open(Home::at(&dir), &name, false, false, true, c, &checks),
            None => Seg::open_full(
                Home::at(&dir),
                &name,
                false,
                false,
                true,
                KeyRow::Known,
                None,
            ),
        }
        .unwrap();
        assert_eq!((read(), seg.ord_rebuilt), (verified, true), "{check:?}");
        assert_eq!(seg.raw().key_at(499), Some(&499u32.to_be_bytes()[..]));
        assert!(ord.exists(), "{check:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a merge or a promotion says of an input it could not read names it as
/// the store's messages do: under a cipher by no part of a key.
#[cfg(all(feature = "cipher", target_os = "linux"))]
#[test]
fn a_failed_input_is_named_by_no_key_under_a_cipher() {
    let dir = std::env::temp_dir().join(format!("supdb-next-in-name-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let o = Options {
        encryption: Encryption::Cipher(vault::tests::cipher(13)),
        ..Options::default()
    };
    let mut db = Db::create(&dir, o).unwrap();
    db.append(b"a", b"value");
    db.commit().unwrap();
    let at = db.dir.clone();
    let hex: String = b"secr".iter().map(|b| format!("{b:02x}")).collect();
    let name = format!("par-00000007-0000000000000003-{hex}-{hex}.sup");
    use std::io::ErrorKind::{InvalidData, Other};
    for kind in [InvalidData, Other] {
        for what in ["compact", "promotion"] {
            let e = std::io::Error::new(kind, "why");
            let e = merge::input_failed(&at, what, &name, e);
            let words = e.to_string();
            assert!(words.starts_with(&format!("{what} input par")), "{words}");
            assert!(words.ends_with("why") && !words.contains(&hex), "{words}");
        }
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
