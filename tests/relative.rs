//! A store named by one relative component, whose parent is the working
//! directory.
//!
//! A binary of its own: the working directory is the process's.

#![cfg(target_os = "linux")]

use std::path::Path;
use std::sync::{Arc, Mutex};
use supdb::{Db, Options};

mod common;
mod cutfs;

/// A creation that made the store's directory and failed after it is put
/// back whole and says no more than the failure, at each of its syncs in
/// turn: the directory is gone, and the working directory's entries are
/// synced behind its going.
#[test]
fn a_failed_creation_at_a_bare_name_is_put_back_and_says_so() {
    let root = std::fs::canonicalize(common::scratch("relative")).unwrap();
    std::env::set_current_dir(&root).unwrap();
    let mut failed = 0;
    loop {
        let s = cutfs::watch(&[&root]);
        let syncs = Arc::new(Mutex::new(Vec::new()));
        let seen = syncs.clone();
        s.fault(Box::new(move |w: &str, p: &Path| {
            if w != "fsync" && w != "fdatasync" {
                return None;
            }
            let mut v = seen.lock().unwrap();
            v.push(p.to_path_buf());
            (v.len() == failed + 1).then_some(libc::EIO)
        }));
        let made = Db::create(Path::new("store"), Options::default());
        drop(s);
        let e = match made {
            Ok(db) => {
                drop(db);
                break;
            }
            Err(e) => e.to_string(),
        };
        assert!(
            e.contains("Input/output error") && !e.contains("not all put back"),
            "sync {failed}: {e}"
        );
        assert!(!Path::new("store").exists(), "sync {failed}: left behind");
        assert_eq!(
            syncs.lock().unwrap().last(),
            Some(&root),
            "sync {failed}: the working directory's entries, last of all"
        );
        failed += 1;
        assert!(failed < 64, "a creation of more than 64 syncs");
    }
    assert!(failed > 0, "premise: a sync of the creation was failed");
    let _ = std::fs::remove_dir_all(&root);
}
