//! Two shapes over a released library: an ordered load on a disk that fills and then has room again, and a close behind a refusal that waits.
use std::io::Write;
use std::path::Path;
use supdb::{Db, Options, SyncPolicy};
fn policy(n: &str) -> SyncPolicy {
    match n {
        "always" => SyncPolicy::Always,
        "every" => SyncPolicy::EveryN(1000),
        _ => SyncPolicy::Explicit,
    }
}
fn fill(at: &Path) -> u64 {
    let mut f = std::fs::File::create(at).unwrap();
    let (mut n, mut piece) = (0u64, 1 << 20);
    while piece > 0 {
        match f.write(&vec![0u8; piece]) {
            Ok(k) if k > 0 => n += k as u64,
            _ => piece /= 2,
        }
    }
    n
}
fn say<T: std::fmt::Debug, E: std::fmt::Display>(r: Result<T, E>) -> String {
    match r {
        Ok(_) => "Ok".into(),
        Err(e) => format!("Err({e})"),
    }
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (what, root, pol) = (a[1].as_str(), Path::new(&a[2]), a[3].as_str());
    let d = root.join("s");
    let _ = std::fs::remove_dir_all(&d);
    let o = || Options {
        sync: policy(pol),
        ..Options::default()
    };
    if what == "full" {
        let scattered = a.get(4).is_some_and(|s| s == "scattered");
        let per: usize = a.get(5).map_or(10, |s| s.parse().unwrap());
        let key = |c: usize, i: usize| {
            if scattered {
                format!("k{:08}", (c * per + i) * 7919 % 100_003)
            } else {
                format!("k{:08}", c * per + i)
            }
        };
        let mut db = Db::create(&d, o()).unwrap();
        let mut out = Vec::new();
        for c in 0..3 {
            for i in 0..per {
                db.append(key(c, i).as_bytes(), &[7u8; 200]);
            }
            out.push(say(db.commit()));
        }
        let full = fill(&root.join("fill"));
        for c in 3..5 {
            for i in 0..per {
                db.append(key(c, i).as_bytes(), &[7u8; 200]);
            }
            out.push(format!("full: {}", say(db.commit())));
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        std::fs::remove_file(root.join("fill")).unwrap();
        for c in 5..10 {
            for i in 0..per {
                db.append(key(c, i).as_bytes(), &[7u8; 200]);
            }
            out.push(format!("room: {}", say(db.commit())));
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        println!(
            "{pol} {} {per} a commit, {} MB filled:",
            if scattered { "scattered" } else { "ordered" },
            full >> 20
        );
        for l in out {
            println!("   {l}");
        }
        for k in 0..2 {
            println!("   sync {k}: {}", say(db.sync()));
        }
        let mut seen = 0;
        db.scan(b"", usize::MAX, |_, _| seen += 1).unwrap();
        println!("   before the close: {seen} records read");
        println!("   close: {}", say(db.close()));
        let db = Db::open(&d, o()).unwrap();
        let mut n = 0;
        db.scan(b"", usize::MAX, |_, _| n += 1).unwrap();
        println!("   reopened: {n} records");
    } else {
        let mut db = Db::create(&d, o()).unwrap();
        db.append(b"k1", b"flushed");
        db.append(b"k2", b"x");
        db.commit().unwrap();
        db.flush().unwrap();
        db.append(b"k1", b"committed");
        println!("{pol}: commit {}", say(db.commit()));
        db.append(&vec![b'z'; 65_536], b"v");
        eprintln!("MARK before the close");
        println!("   close: {}", say(db.close()));
        eprintln!("MARK after the close");
    }
}
