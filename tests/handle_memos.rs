//! What the callers' handles' memos of decoded groups hold: inside a memory
//! the caller stated while the handles stand, and given back to the system
//! once they are gone.
//!
//! Its own test binary, with one test, because what it reads is the
//! process's: its anonymous bytes, which every store in it moves.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

use supdb::{Db, Options, ZPages, ZStride};

mod common;
use common::vf;

const KEYS: u32 = 400_000;
const HANDLES: u32 = 16;
const STATED: u64 = 64 << 20;

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:012}").into_bytes()
}

/// The process's anonymous bytes.
fn anon() -> u64 {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    supdb::db::zselect::parse_status_rss_anon(&text).expect("RssAnon in /proc/self/status")
}

/// A store of four hundred thousand keys served by its block-coded form
/// files, opened anew, and sixteen handles over it, each reading ten
/// thousand keys twice and standing until all have. The process's anonymous
/// bytes before the first handle and with the last, and the store with the
/// handles dropped.
fn handles(name: &str, stated: Option<u64>) -> (u64, u64, Db) {
    let d = common::scratch(&format!("handlememos-{name}"));
    // The form named and not the tests' switch's: a stride file decodes
    // nothing into a memo.
    let opts = Options {
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        zpages_stride: ZStride::Off,
        memory_budget: stated,
        ..Options::default()
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for k in 0..KEYS {
        db.append(&key(k), &[b'v'; 100]);
        if k % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.zpages_settle().unwrap();
    db.close().unwrap();
    Db::trim_now();

    let db = Db::open(&d, opts).unwrap();
    let before = anon();
    let mut standing = Vec::new();
    for h in 0..HANDLES {
        let r = db.reader().unwrap();
        for pass in 0..2 {
            for i in 0..10_000u32 {
                let k = (u64::from(i) * 7919 + u64::from(h) * 25_000) % u64::from(KEYS);
                let mut len = 0;
                let n = r.read_all(&key(k as u32), vf(&mut |v| len = v.len()));
                assert_eq!((n.unwrap(), len), (1, 100), "{name}: pass {pass} key {k}");
            }
        }
        standing.push(r);
        let own = db.own_bytes();
        if let Some(stated) = stated {
            let memos = own.iter().find(|o| o.0 == "handles' memos").unwrap().1;
            let all: u64 = own.iter().map(|o| o.1).sum();
            assert!(
                memos > 0 && memos <= stated / 16 && all <= stated,
                "{name}: with {} handles: {own:?}",
                h + 1
            );
        }
    }
    let c = db.zpage_counts();
    assert!(
        c.point_parts > 0 && c.memo_hits > 0,
        "{name}: groups decoded in part, and taken by the memos: {c:?}"
    );
    let with = anon();
    println!("{name}: {before} with no handle, {with} with {HANDLES}");
    if stated.is_none() {
        // Two handles', more than half a stride, are asked about by
        // themselves: they are in no count of what the store held, and the
        // look takes them since the one before.
        let (r, q) = (standing.pop().unwrap(), standing.pop().unwrap());
        let begun = standing[0].forms_trims_begun();
        drop((r, q));
        common::wait_for("a look for two handles'", || {
            standing[0].forms_trims_begun() > begun
        });
    }
    drop(standing);
    let _ = std::fs::remove_dir_all(&d);
    (before, with, db)
}

/// Sixteen handles that read through their memos and stay open are inside
/// the memory stated with the rest of the process, where with none stated
/// they pass it; what they had of it is given back at their drop; and with
/// none stated, what theirs leave free in the allocator goes back to the
/// system but for the trim's stride.
#[test]
fn the_handles_memos_are_held_and_given_back() {
    let (before, with, db) = handles("stated", Some(STATED));
    assert!(with <= STATED, "{with} with the handles, {before} before");
    let memos = db.own_bytes().into_iter().find(|o| o.0 == "handles' memos");
    assert_eq!(memos.unwrap().1, 0, "the handles gave their parts back");
    db.close().unwrap();

    let (before, with, db) = handles("unstated", None);
    let stride = Options::default().forms_trim_bytes as u64;
    assert!(
        with > before + 4 * stride,
        "the memos of a store told nothing, for the trim to give back: {with}"
    );
    common::wait_for("the memos' bytes back with the system", || {
        anon() <= before + 3 * stride / 2
    });
    db.close().unwrap();
}
