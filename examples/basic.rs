//! An ordinary store: made, written, read from this thread and another, and
//! opened again.
//!
//! ```sh
//! cargo run --release --example basic -- [DIR]
//! ```
//!
//! `DIR` is a directory to make the store in, which must not hold one yet;
//! left out, the store is made under the temporary directory and removed.

use std::path::{Path, PathBuf};
use supdb::{Db, Options};

fn main() -> supdb::Result<()> {
    match std::env::args_os().nth(1) {
        Some(dir) => run(&PathBuf::from(dir)),
        None => {
            let dir = std::env::temp_dir().join(format!("supdb-basic-{}", std::process::id()));
            let done = run(&dir);
            let _ = std::fs::remove_dir_all(&dir);
            done
        }
    }
}

fn run(dir: &Path) -> supdb::Result<()> {
    let mut db = Db::create(dir, Options::default())?;

    // A key holds one value, or a list of them in the order they came.
    db.put(b"config", b"v1");
    db.put(b"config", b"v2");
    db.append(b"user:42", b"logged in");
    db.append(b"user:42", b"opened report");
    db.append(b"user:43", b"logged in");
    // One batch, all of it or none, and durable when this returns.
    db.commit()?;

    println!("config:");
    db.read_all(b"config", |v| println!("  {}", text(v)))?;
    println!("every user, in key order:");
    db.scan_prefix(b"user:", 100, |k, v| println!("  {} {}", text(k), text(v)))?;

    // A reader is a thread's own, and reads beside the writer.
    let reader = db.reader()?;
    let counted = std::thread::spawn(move || reader.count(b"user:42"));
    db.delete(b"user:43");
    db.commit()?;
    let n = counted.join().expect("the reader's thread")?;
    println!("user:42 holds {n} values");
    db.close()?;

    let db = Db::open(dir, Options::default())?;
    println!(
        "after an open, user:43 holds {} values",
        db.count(b"user:43")?
    );
    db.close()
}

fn text(b: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(b)
}

#[cfg(test)]
#[test]
fn it_runs_and_leaves_a_store_that_opens() {
    let dir = std::env::temp_dir().join(format!("supdb-next-basic-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    run(&dir).unwrap();
    let db = Db::open(&dir, Options::default()).unwrap();
    let mut got = Vec::new();
    db.read_all(b"user:42", |v| got.push(v.to_vec())).unwrap();
    assert_eq!(got, [b"logged in".to_vec(), b"opened report".to_vec()]);
    db.close().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}
