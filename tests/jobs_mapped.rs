//! A job's large arrays are the engine's own mappings, unmapped with the
//! job.
//!
//! Its own test binary, with one test, because what it reads is the
//! process's: the count of the buffers that became mappings and the bytes
//! mapped and not yet unmapped, which every store in the process moves.

use std::collections::BTreeMap;
use supdb::{Db, Options};

mod common;
use common::{kv, without_the_clock};

fn key(k: u32) -> Vec<u8> {
    format!("key-{k:012}").into_bytes()
}

/// One store's life with every kind of job in it: a run of ordered ingest
/// closed by a flush, a table of scattered updates sealed by the next --
/// its seal sorts the table -- and the merge of that piece into the
/// partition the run became, joined by the settle. What it leaves on
/// disk, by name, how many of its jobs' arrays became mappings, by which
/// array, and what a scan of it read.
type Life = (
    BTreeMap<String, Vec<u8>>,
    Vec<(&'static str, usize)>,
    Vec<(Vec<u8>, usize)>,
    Kept,
);

/// The store's kept mappings for its pieces' buffers as its life ends:
/// the bytes held, and the blocks taken and given over the life
/// (`Db::piece_pool_counts`).
type Kept = (usize, usize, usize);

/// `room`: the room the store reads through the seam (limit, others,
/// kernel), or the memory stated (`common::ROOM`) where none is given. Under
/// one a snapshot keeps the table of the updates, which a landing lets go of
/// otherwise: the merge behind it then starts out of reach of the room.
/// `sizes`: a value's bytes as it is loaded and as it is written over.
fn life(name: &str, room: Option<(u64, u64, u64)>, sizes: (usize, usize)) -> Life {
    let d = common::scratch(&format!("jobsmapped-{name}"));
    // The files are listed by name: a store of files (`common::files`).
    let opts = common::files(common::options());
    let opts = Options {
        // One seal a flush and none between, so the jobs are the test's
        // and the table the second flush seals holds every key: neither
        // the byte threshold nor the cap at a share of the store, which
        // sealed the updates a seventh at a time, each table's order too
        // small to be a mapping.
        seal_bytes: 1 << 30,
        seal_max_pct: 0,
        zpages_inject: room.map(|(limit, others, kernel)| {
            let inject = std::sync::Arc::new(supdb::ZInject::new());
            inject.set_room(limit, others, kernel);
            inject
        }),
        // The seam is the platform's reading, which a memory stated takes no
        // part of.
        memory_budget: opts.memory_budget.filter(|_| room.is_none()),
        ..opts
    };
    let maps_before = Db::job_buffers_mapped();
    let mut db = Db::create(&d, opts).unwrap();
    let keys = 60_000u32;
    for k in 0..keys {
        db.append(&key(k), &vec![b'a'; sizes.0]);
        if k % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // Scattered: every key at a stride coprime to the count, so the table
    // is a hash table and the seal sorts it.
    for i in 0..keys {
        let k = (i as u64 * 7919 % keys as u64) as u32;
        db.put(&key(k), &vec![b'b'; sizes.1]);
        if i % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    let keeps = room.map(|_| {
        let r = db.reader().unwrap();
        r.snapshot();
        r
    });
    db.flush().unwrap();
    db.settle().unwrap();
    let mut read: Vec<(Vec<u8>, usize)> = Vec::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| read.push((k.to_vec(), v.len()))),
    )
    .unwrap();
    let kept = db.piece_pool_counts();
    drop(keeps);
    db.close().unwrap();
    let made: Vec<(&'static str, usize)> = Db::job_buffers_mapped()
        .into_iter()
        .zip(maps_before)
        .map(|((site, after), (_, before))| (site, after - before))
        .collect();
    let mut files = BTreeMap::new();
    for e in std::fs::read_dir(&d).unwrap() {
        let p = e.unwrap().path();
        let n = p.file_name().unwrap().to_str().unwrap().to_string();
        if n.ends_with(".sup") {
            files.insert(n, without_the_clock(&std::fs::read(&p).unwrap()));
        } else if n.ends_with(".oidx") {
            files.insert(n, std::fs::read(&p).unwrap());
        }
    }
    let _ = std::fs::remove_dir_all(&d);
    (files, made, read, kept)
}

/// The seal's sort, the writers' per-key arrays, the ordered index
/// builders' keys, the merge's key list and the finishes' trailers are
/// mappings once they are large -- counted as each becomes one -- every
/// key reads back with its last value, and nothing stays mapped past the
/// store's close; and a run a crash left, which the open finishes, has its
/// trailer composed in a mapping too. A piece's own buffers, the block it
/// is written through and its index's heads, are mappings of their own
/// only where the job starts with the tables in reach of their room
/// (`Shared::job_buffers`): a store whose stated memory is large takes them
/// from the mappings it keeps and gives them back, one whose room the seam
/// makes small keeps none and maps each fresh, and a store that comes into
/// reach gives back what it kept at the first job that starts there.
#[test]
fn a_jobs_large_arrays_are_mapped_and_go_with_the_job() {
    let mapped_before = Db::mapped_bytes();
    let (files, made, read, kept) = life("mapped", None, (100, 90));
    // Every array the store maps, each large at sixty thousand keys: the
    // seal's sort and its order, the writer's four, the builder's two for
    // the piece it writes and for the merge's output, the merge's key
    // list, and a trailer at every finish. The piece's own two are
    // mappings too, the store's kept ones: the tables are megabytes and
    // the machine's room is not, so each is given back to be the next
    // piece's, and the later pieces take what the earlier gave.
    const PIECE: [&str; 2] = ["writer buffer", "index heads"];
    // The records a writer holds while its blocks stream are none where
    // every value lies in its record, as here, and a mapping where the
    // values lie in blocks.
    const HELD: &str = "writer records";
    assert_eq!(made.len(), 15, "the sites the jobs map");
    for &(site, n) in &made {
        assert_eq!(n > 0, site != HELD, "{site} as a mapping: {made:?}");
    }
    let (_, in_blocks, read_in_blocks, _) = life("mapped-blocks", None, (400, 400));
    for &(site, n) in &in_blocks {
        assert!(n > 0, "no {site} array became a mapping: {in_blocks:?}");
    }
    assert!(read_in_blocks.len() == 60_000 && read_in_blocks.iter().all(|(_, n)| *n == 400));
    let (held, takes, gives) = kept;
    assert!(
        held > 0 && gives > 0 && takes > 0,
        "out of reach the pieces' buffers are kept and taken again: {kept:?}"
    );
    assert_eq!(
        Db::mapped_bytes(),
        mapped_before,
        "every mapping a job made went with the job"
    );
    // The same life in a room the tables are in reach of from their first
    // blocks: the piece's two are mappings, and go with the job.
    // Of a group's limit whose eighth is no room of the tables, and an eighth
    // of what is left held back: a top of sixteen megabytes, and in reach from
    // four.
    let mb = |x: u64| x << 20;
    let (_, near, read_near, kept_near) =
        life("mapped-near", Some((mb(320), mb(191), mb(6))), (100, 90));
    // The run of ordered ingest is no table's blocks, so its piece is
    // written out of reach and its buffers kept; the first job that starts
    // in reach gives them back to the kernel, and nothing is kept after.
    let (held_near, _, gives_near) = kept_near;
    assert!(
        gives_near > 0,
        "the premise: a piece written before the tables came into reach: {kept_near:?}"
    );
    assert_eq!(
        held_near, 0,
        "a store in reach of its room keeps none of its pieces' buffers: {kept_near:?}"
    );
    for site in PIECE {
        let n = near.iter().find(|(s, _)| *s == site).map(|(_, n)| *n);
        assert!(
            n.is_some_and(|n| n > 0),
            "no {site} became a mapping in reach of the room: {near:?}"
        );
    }
    assert_eq!(
        Db::mapped_bytes(),
        mapped_before,
        "every mapping a job in reach made went with the job"
    );
    assert_eq!(read_near, read, "the store in reach reads as the other");
    assert_eq!(read.len(), 60_000);
    assert!(
        read.iter().all(|(_, n)| *n == 90),
        "every key reads its last value"
    );
    assert!(files.keys().any(|n| n.starts_with("par-")));
    // Last, since a crashed store's blocks are never unmapped.
    let d = common::scratch("jobsmapped-crash");
    let opts = || Options {
        zpages: supdb::ZPages::Off,
        ..common::defaults()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    for k in 0..60_000u32 {
        db.append(&key(k), &[b'a'; 100]);
        if k % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.crash();
    let trailers = || {
        Db::job_buffers_mapped()
            .iter()
            .find(|(s, _)| *s == "trailer")
            .unwrap()
            .1
    };
    let before = trailers();
    let db = Db::open(&d, opts()).unwrap();
    assert!(
        trailers() > before,
        "the trailer of the run the open finished"
    );
    let mut n = 0usize;
    db.scan(b"", usize::MAX, kv(&mut |_, _| n += 1)).unwrap();
    assert_eq!(n, 60_000, "every committed key recovered");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}
