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

/// An open that writes an older version's manifest anew verifies each
/// segment's key section once, whatever it removes: the check ahead of the
/// slots is the one that composing its ordered index again asks for, which
/// an open under any check does.
#[cfg(target_os = "linux")]
#[test]
fn an_open_of_an_older_version_verifies_each_segment_once() {
    use crate::KeyCheck::{AtFirstRead, AtOpen, Never};
    let from = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let from = from.join("tests/data/v0.1.0/merging/clear");
    let dir = std::env::temp_dir().join(format!("supdb-next-old-once-{}", std::process::id()));
    // The count is this thread's (`KEY_ROWS_READ`), and an open takes a
    // thread for each processor it may run on (`open_threads`): one here.
    // SAFETY: the set is written by the calls that take it, and is of the
    // size passed.
    unsafe {
        let mut one: libc::cpu_set_t = std::mem::zeroed();
        let cpu = usize::try_from(libc::sched_getcpu()).unwrap();
        libc::CPU_SET(cpu, &mut one);
        assert_eq!(
            libc::sched_setaffinity(0, std::mem::size_of_val(&one), &one),
            0
        );
    }
    assert_eq!(std::thread::available_parallelism().unwrap().get(), 1);
    // The merge's outputs, and its inputs beside them or gone.
    for (check, inputs) in [AtOpen, AtFirstRead, Never]
        .into_iter()
        .flat_map(|c| [(c, true), (c, false)])
    {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for e in std::fs::read_dir(&from).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().into_string().unwrap();
            let input = ["-0000000000000041", "pcs-"]
                .iter()
                .any(|p| name.contains(p));
            if inputs || !input {
                std::fs::copy(e.path(), dir.join(name)).unwrap();
            }
        }
        let opts = Options {
            key_check: check,
            ..Options::default()
        };
        read();
        let db = Db::open(&dir, opts.clone()).unwrap();
        assert_eq!(read(), 2, "{check:?}, the inputs there: {inputs}");
        db.close().unwrap();
        // This version's now, which a second open does not check so.
        let db = Db::open(&dir, opts).unwrap();
        let again = if check == AtOpen { 2 } else { 0 };
        assert_eq!(read(), again, "{check:?}, opened again");
        db.close().unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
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
