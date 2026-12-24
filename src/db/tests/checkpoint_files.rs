use super::*;

fn dirs(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("supdb-next-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for d in ["a", "b", "t"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join("a/n"), b"A's bytes").unwrap();
    std::fs::write(root.join("b/n"), b"B").unwrap();
    root
}

/// A name a checkpoint already holds is a link to a live store's file: a
/// second file asked for under it is refused, a companion left as it
/// stands, and nothing is written into the file the name reaches.
#[test]
fn a_checkpoints_file_is_never_written_over() {
    let root = dirs("checkpoint-file");
    let (a, b, t) = (root.join("a"), root.join("b"), root.join("t"));
    let is_a = |when: &str| assert_eq!(std::fs::read(a.join("n")).unwrap(), b"A's bytes", "{when}");
    checkpoint_file(&a, &t, "n", true).unwrap();
    for from in [&b, &a] {
        let again = checkpoint_file(from, &t, "n", true);
        is_a("after a segment asked for twice");
        assert_eq!(again.unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        checkpoint_file(from, &t, "n", false).unwrap();
        is_a("after a companion asked for twice");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// The copy a checkpoint makes where a link is refused goes to a new file
/// or nowhere, a file of its own and one of a data file's table alike.
#[test]
fn a_copy_is_made_under_a_new_name_alone() {
    let root = dirs("copy-new");
    let (a, b) = (root.join("a/n"), root.join("b/n"));
    let e = vault::copy_synced(&b, &a).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&a).unwrap(), b"A's bytes");
    let one = root.join("one");
    let mut db = Db::create(
        &one,
        Options {
            one_file: true,
            // A run of ordered ingest is a file of the directory's own.
            direct_ingest: false,
            ..Options::default()
        },
    )
    .unwrap();
    db.append(b"k", b"v");
    db.commit().unwrap();
    db.flush().unwrap();
    let seg = vault::names(&one).unwrap();
    let seg = seg.iter().find(|n| n.ends_with(".sup")).unwrap();
    assert!(
        std::fs::symlink_metadata(one.join(seg)).is_err(),
        "premise: a file of the table alone"
    );
    let e = vault::copy_synced(one.join(seg), &a).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&a).unwrap(), b"A's bytes");
    drop(db);
    let _ = std::fs::remove_dir_all(&root);
}
