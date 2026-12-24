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
    let e = Seg::open_full(&dir, name, false, false, true, KeyRow::Verify, None)
        .err()
        .expect("no file to map");
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{e}");
    assert_eq!(crate::Error::from(e).kind(), crate::ErrorKind::Damaged);
    let e = Seg::open_full(&dir, name, false, false, true, KeyRow::Verify, None)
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
    assert_eq!(under.raw_os_error(), Some(libc::ENOENT));
    let _ = std::fs::remove_dir_all(&dir);
}
