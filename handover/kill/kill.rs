//! What a process killed beside an ordered load under `Explicit` leaves: the directory copied while the store goes on, and the copy opened.
use std::path::Path;
use supdb::{Db, Options, SyncPolicy};
fn copy(a: &Path, b: &Path) {
    let _ = std::fs::remove_dir_all(b);
    std::fs::create_dir_all(b).unwrap();
    for e in std::fs::read_dir(a).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_file() && e.file_name() != "LOCK" {
            std::fs::copy(e.path(), b.join(e.file_name())).unwrap();
        }
    }
}
fn count(d: &Path, lo: &[u8]) -> usize {
    let db = Db::open(
        d,
        Options {
            sync: SyncPolicy::Explicit,
            ..Options::default()
        },
    )
    .unwrap();
    let mut n = 0;
    db.scan(lo, usize::MAX, |_, _| n += 1).unwrap();
    n
}
fn main() {
    let root = std::path::PathBuf::from(std::env::args().nth(1).unwrap());
    for before in [0usize, 1000] {
        for synced in [false, true] {
            let (d, c) = (root.join("s"), root.join("c"));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&root).unwrap();
            let mut db = Db::create(
                &d,
                Options {
                    sync: SyncPolicy::Explicit,
                    ..Options::default()
                },
            )
            .unwrap();
            // Scattered writes, no run of their own.
            for i in 0..before {
                db.append(
                    format!("a{:08}", (i * 7919) % 100_003).as_bytes(),
                    &[1u8; 200],
                );
                if i % 100 == 99 {
                    db.commit().unwrap();
                }
            }
            if synced {
                db.sync().unwrap();
            }
            let n = 200_000usize;
            for i in 0..n {
                db.append(format!("k{i:08}").as_bytes(), &[7u8; 236]);
                if i % 100 == 99 {
                    db.commit().unwrap();
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
            copy(&d, &c);
            let files: u64 = std::fs::read_dir(&c)
                .unwrap()
                .map(|e| e.unwrap().metadata().unwrap().len())
                .sum();
            println!("scattered before {before} synced {synced}: the copy holds {} MB, opens with {} of {} ordered keys and {} of {} scattered", files >> 20, count(&c, b"k"), n, count(&c, b"a") - count(&c, b"k"), before);
            drop(db);
        }
    }
}
