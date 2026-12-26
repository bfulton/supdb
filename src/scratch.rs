//! The one maker of the unit tests' scratch places. A test names its place,
//! and the count makes the path its own: two tests of the one process that
//! give one name, or one that asks twice, are handed two places, where one of
//! the other's name would remove a store in use. `tests/common`'s `scratch`
//! does so for the integration tests, and `tests/source.rs` holds both.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// `$TMPDIR/supdb-next-<name>.<n>-<pid>`, where `n` counts the asks of the
/// process. Nothing is made there.
pub(crate) fn path(name: &str) -> PathBuf {
    path_in(&std::env::temp_dir(), name)
}

/// `path` under another root than the temp directory.
pub(crate) fn path_in(root: &Path, name: &str) -> PathBuf {
    static ASKS: AtomicU64 = AtomicU64::new(0);
    let n = ASKS.fetch_add(1, Ordering::Relaxed);
    root.join(format!("supdb-next-{name}.{n}-{}", std::process::id()))
}

#[test]
fn two_asks_of_one_name_are_two_places() {
    assert_ne!(path("one-name"), path("one-name"));
}
