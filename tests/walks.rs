//! The store's walks of a segment's key section in order outside its reads,
//! each read around a fault and never under random advice
//! (`Db::in_order_walks`), and the segments advised random once the walks
//! are done, by the kernel's own word.
//!
//! A test binary of its own because the count is the process's: every
//! store's walks in it are counted together.

use std::path::{Path, PathBuf};

use supdb::{Db, KeyCheck, Options};

mod common;
use common::kv;

/// `Walk`'s kinds, as `Db::in_order_walks` lists them.
const FACTS: usize = 0;
const ORD_REBUILD: usize = 1;
const WRITE_FACTS: usize = 2;
const BARE: usize = 3;

fn opts(check: KeyCheck) -> Options {
    Options {
        compact: false,
        key_check: check,
        ..common::files(common::options())
    }
}

/// A store of two level-0 pieces written under `KeyCheck::AtOpen`, whose
/// indexes carry no facts: each batch holds a delete of a key nothing
/// holds, so neither is named a partition.
fn two_pieces(name: &str) -> PathBuf {
    let d = common::scratch(name);
    let mut db = Db::create(&d, opts(KeyCheck::AtOpen)).unwrap();
    for batch in ["a", "b"] {
        for k in 0u32..3_000 {
            db.append(
                format!("key-{batch}-{k:05}").as_bytes(),
                format!("v-{batch}-{k}").as_bytes(),
            );
        }
        db.delete(format!("gone-{batch}").as_bytes());
        db.commit().unwrap();
        db.flush().unwrap();
    }
    assert_eq!(db.levels().1, 2, "premise: two pieces: {:?}", db.levels());
    db.close().unwrap();
    d
}

fn reads_whole(db: &Db) {
    let mut n = 0usize;
    db.scan(b"", usize::MAX, kv(&mut |_, _| n += 1)).unwrap();
    assert_eq!(n, 6_000);
}

/// The kind's walks and the ones under random advice, since `before`.
fn walked(before: &[[u64; 2]; 4], kind: usize) -> [u64; 2] {
    let now = Db::in_order_walks();
    [
        now[kind][0] - before[kind][0],
        now[kind][1] - before[kind][1],
    ]
}

/// Every segment file of the store at `d` mapped, and each advised random by
/// the kernel's word (`rr` in `VmFlags`). Not under qemu-user, which
/// answers the advice without a kernel.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
fn segments_random(d: &Path) -> Vec<(String, bool)> {
    common::mappings_advised_random(&d.to_string_lossy())
        .into_iter()
        .filter(|(p, _)| p.ends_with(".sup"))
        .collect()
}

#[cfg(not(all(target_os = "linux", not(supdb_emulated))))]
fn segments_random(_: &Path) -> Vec<(String, bool)> {
    Vec::new()
}

/// `o` opened with every form file build held before it maps its segment
/// (`Options::zpages_hold_build`), for an open whose advice `all_random`
/// reads: a build maps the segment it builds from afresh and walks it in
/// order under the kernel's default advice, so a build in flight at the
/// read is a mapping of a segment that no read serves and no random advice
/// is for. Under the stride switch every partition's open asks for a form
/// file, and the read found a build's mapping in two tests of seven.
fn held(o: Options) -> Options {
    Options {
        zpages_hold_build: true,
        ..o
    }
}

/// Every segment of the store at `d` advised random, read while `db`'s
/// builds are held (`held`), and the hold lifted after the read, before
/// anything waits for a build.
fn all_random(db: &Db, d: &Path, what: &str) {
    let segs = segments_random(d);
    db.hold_zpage_build(false);
    if cfg!(all(target_os = "linux", not(supdb_emulated))) {
        assert!(
            !segs.is_empty() && segs.iter().all(|(_, rr)| *rr),
            "{what}: every segment advised random after the open: {segs:?}"
        );
    }
}

/// Opened without checking its key sections (`KeyCheck::Never`), in a phase
/// of point reads (`ReadAdvice::Adaptive`), a store whose level-0 pieces'
/// indexes carry no facts walks each piece for its Bloom and tombstone
/// flags, and reads it around a fault: the random advice comes once the
/// walk is done, and every segment stands advised random after the open.
/// Advised first, a recovered store of 142 pieces was read a page a fault,
/// 135,666 faults for 750 MB.
#[test]
fn an_opens_walk_for_a_pieces_facts_is_read_around_a_fault() {
    let d = two_pieces("walks-facts");
    let o = opts(KeyCheck::Never);
    assert!(
        matches!(o.read_advice, supdb::ReadAdvice::Adaptive),
        "premise: a store that starts in a phase of point reads"
    );
    let before = Db::in_order_walks();
    let db = Db::open(&d, held(o)).unwrap();
    let [walks, random] = walked(&before, FACTS);
    assert!(
        walks >= 2,
        "premise: both pieces walked for their facts: {walks}"
    );
    assert_eq!(random, 0, "a walk under random advice");
    all_random(&db, &d, "Never");
    reads_whole(&db);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The same over partitions: a level-0 piece aligned to the partitions'
/// fences (`pcs-`), as a seal over them writes, is walked for its
/// facts around a fault too, and a partition, which its open walks nothing
/// of, stands advised random after the open as the pieces do.
#[test]
fn an_aligned_pieces_walk_is_read_around_a_fault_and_a_partition_advised_random() {
    let d = common::scratch("walks-aligned");
    // Partitions, then keys over them, whose seals write pieces aligned to
    // the partitions' fences.
    let o = Options {
        key_check: KeyCheck::AtOpen,
        seal_bytes: 64 << 10,
        partition_bytes: Some(64 << 10),
        ..common::files(common::options())
    };
    let mut db = Db::create(&d, o.clone()).unwrap();
    let n = 6_000u32;
    for i in 0..n {
        db.append(format!("key-{:05}", i * 7919 % n).as_bytes(), b"v");
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    // No merge from here on, which would take the pieces.
    let o = Options {
        l0_trigger: 1000,
        ..o
    };
    let mut db = Db::open(&d, o.clone()).unwrap();
    for i in 0..n {
        db.append(format!("key-{:05}", i * 7919 % n).as_bytes(), &[b'w'; 64]);
        if i % 500 == 499 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.settle().unwrap();
    db.crash();
    let db = Db::open(&d, o.clone()).unwrap();
    db.crash();
    let names = common::store_names(&d);
    assert!(
        names
            .iter()
            .any(|n| n.starts_with("par-") && n.ends_with(".sup"))
            && names
                .iter()
                .any(|n| n.starts_with("pcs-") && n.ends_with(".sup")),
        "premise: a partition and a piece aligned to it: {names:?}"
    );
    let before = Db::in_order_walks();
    let db = Db::open(
        &d,
        held(Options {
            key_check: KeyCheck::Never,
            ..o
        }),
    )
    .unwrap();
    let [walks, random] = walked(&before, FACTS);
    assert!(
        walks >= 1,
        "premise: the aligned piece walked for its facts"
    );
    assert_eq!(random, 0, "a walk under random advice");
    all_random(&db, &d, "a partition and an aligned piece");
    let mut seen = 0usize;
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |_, v| {
            assert!(v == b"v" || v == [b'w'; 64]);
            seen += 1;
        }),
    )
    .unwrap();
    assert_eq!(seen, 12_000);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// An ordered index missing at an open is rebuilt from its segment's keys,
/// a walk in order, read around a fault, under every check; and checked at
/// first read, a piece whose index carries no facts is opened verifying its
/// keys and its index written again with the facts its open walked for,
/// read around a fault too. The segments stand advised random after.
#[test]
fn an_opens_rebuild_of_an_index_is_read_around_a_fault() {
    for (check, what) in [
        (KeyCheck::Never, "Never"),
        (KeyCheck::AtOpen, "AtOpen"),
        (KeyCheck::AtFirstRead, "AtFirstRead"),
    ] {
        let d = two_pieces(&format!("walks-rebuild-{what}"));
        for n in common::ord_names(&d) {
            std::fs::remove_file(d.join(n)).unwrap();
        }
        let before = Db::in_order_walks();
        let db = Db::open(&d, held(opts(check))).unwrap();
        assert_eq!(db.ord_rebuilt(), 2, "{what}: premise: both indexes rebuilt");
        let [walks, random] = walked(&before, ORD_REBUILD);
        assert!(
            walks >= 2,
            "{what}: premise: both rebuilt by a walk: {walks}"
        );
        assert_eq!(random, 0, "{what}: a rebuild under random advice");
        let [walks, random] = walked(&before, WRITE_FACTS);
        if check == KeyCheck::AtFirstRead {
            assert!(walks >= 2, "{what}: premise: both written again: {walks}");
        }
        assert_eq!(
            random, 0,
            "{what}: an index written again under random advice"
        );
        let [_, random] = walked(&before, FACTS);
        assert_eq!(random, 0, "{what}: a walk for facts under random advice");
        all_random(&db, &d, what);
        reads_whole(&db);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A store whose slots say nothing of its partitions' records with no value
/// (`MANIFEST_CLEAN`, as a release from before the rule wrote them:
/// `Db::write_as_older_release`) has its partitions walked once at the open
/// (`Db::bare_walks`), in a phase of point reads: each read around a fault
/// and advised random again after it.
#[test]
fn an_opens_walk_of_an_old_stores_partitions_is_read_around_a_fault() {
    let d = common::scratch("walks-bare");
    let o = Options {
        seal_bytes: 1 << 30,
        direct_ingest: false,
        ..common::files(common::options())
    };
    let mut db = Db::create(&d, o.clone()).unwrap();
    db.write_as_older_release(true);
    // Two flushes, as the release's own test of the walk makes its store
    // (`tests/db.rs`): the second's piece, holding deletes, promoted.
    for k in 0u32..4 {
        db.append(format!("key-{k:05}").as_bytes(), b"v");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    for k in 4u32..3_000 {
        db.append(format!("key-{k:05}").as_bytes(), b"v");
    }
    for k in (4u32..20).step_by(2) {
        db.delete(format!("key-{k:05}").as_bytes());
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.close().unwrap();
    let before = Db::in_order_walks();
    let db = Db::open(&d, held(o)).unwrap();
    assert!(
        db.bare_walks().0 > 0,
        "premise: partitions walked: {:?}",
        db.bare_walks()
    );
    let [walks, random] = walked(&before, BARE);
    assert!(walks > 0, "premise: the walks counted");
    assert_eq!(random, 0, "a partition walked under random advice");
    all_random(&db, &d, "an older release's store");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// Every file of the store at `d` synced and out of the page cache.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
fn drop_cache(d: &Path) {
    use std::os::unix::io::AsRawFd;
    for f in std::fs::read_dir(d).unwrap() {
        let path = f.unwrap().path();
        let f = std::fs::File::open(&path).unwrap();
        let len = f.metadata().unwrap().len() as usize;
        // Held to the kernel's count after it, and asked again where it
        // fell short: a page left resident is a read the test takes for
        // cold and is not.
        let mut left = 0;
        // And none on its way in, which neither sees.
        common::reads_landed(&path);
        for _ in 0..3 {
            f.sync_all().unwrap();
            // SAFETY: a hint on an open descriptor.
            let rc = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
            assert_eq!(rc, 0, "fadvise");
            left = if len == 0 {
                0
            } else {
                common::cached_pages(&path, 0, len)
            };
            if left == 0 {
                break;
            }
        }
        assert_eq!(
            left,
            0,
            "{}: pages resident past three drops",
            path.display()
        );
    }
}

/// Checked at first read, a store opened cold in a phase of point reads
/// verifies a piece of its key sections at the first read that touches it,
/// a walk of the piece's four pages in order: the reads ask the kernel for
/// the pieces they verify first (`Db::key_piece_asks`), where advised random
/// they came in a fault a page, 7.9 a cold first read of a store of a
/// million keys. And the segment work's verify of the pieces no read
/// touched asks for each batch's span where it is not resident, whatever
/// the store's size (`Db::key_check_counts`): asked only past the
/// last-level cache, a store under it was read a page a fault, 30,138
/// faults for 123 MB.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_cold_stores_piece_checks_ask_for_their_pieces() {
    let d = common::scratch("walks-pieces");
    let mut db = Db::create(&d, opts(KeyCheck::AtFirstRead)).unwrap();
    let n = 20_000u32;
    for i in 0..n {
        let k = i * 7919 % n;
        db.append(format!("key-{k:06}").as_bytes(), &[b'v'; 40]);
        if i % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    drop_cache(&d);
    // The segment work run by the writer's calls alone, so that the reads
    // meet pieces nothing has verified (`Options::publish_in_background`).
    let mut db = Db::open(
        &d,
        Options {
            publish_in_background: false,
            ..opts(KeyCheck::AtFirstRead)
        },
    )
    .unwrap();
    assert!(
        db.segments_checked_as_read() > 0,
        "premise: segments on their checks"
    );
    // The open's own read of each segment's first key through its checks
    // asked already.
    let opened = db.key_piece_asks();
    // The reads' major faults, on this thread: a piece asked for comes in
    // whole, where its four pages came in a fault each.
    let faults = || {
        // SAFETY: a plain struct the call fills.
        let mut r: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: the calling thread's usage, into `r`.
        assert_eq!(unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut r) }, 0);
        r.ru_majflt
    };
    let (before, mut reads) = (faults(), 0i64);
    for k in (0..n).step_by(997) {
        let mut got = 0usize;
        db.read_all(
            format!("key-{k:06}").as_bytes(),
            common::vf(&mut |_| got += 1),
        )
        .unwrap();
        assert_eq!(got, 1, "key {k}");
        reads += 1;
    }
    let faulted = faults() - before;
    assert!(
        db.key_piece_asks() > opened,
        "a cold read's piece checks asked for nothing: {opened} at the open"
    );
    assert!(
        faulted < reads,
        "{reads} cold reads took {faulted} major faults: the pieces came in a page at a time"
    );
    assert_eq!(
        db.key_check_counts(),
        [0, 0, 0, 0],
        "premise: nothing verified ahead of the reads"
    );
    db.settle().unwrap();
    let [returned, verified, asks, _] = db.key_check_counts();
    assert!(
        returned > 0 && verified > 0,
        "premise: the segment work verified and returned: {:?}",
        db.key_check_counts()
    );
    assert!(asks > 0, "the return's verify asked for nothing");
    // Each ask a run of a few pieces just before the verify touches them,
    // never a whole batch at once: a read issued while the verify runs
    // queues behind one run's span at most.
    assert!(
        asks * 4 >= verified,
        "{verified} pieces verified in {asks} asks: the verify asked ahead of what it touched"
    );
    reads_whole_n(&db, n as usize);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The keys of `checked_store`'s stores.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
const CHECKED_KEYS: u32 = 20_000;

/// A store of `CHECKED_KEYS` keys checked at first read, written out of
/// order in batches, settled and closed.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
fn checked_store(name: &str) -> PathBuf {
    let d = common::scratch(name);
    let mut db = Db::create(&d, opts(KeyCheck::AtFirstRead)).unwrap();
    let n = CHECKED_KEYS;
    for i in 0..n {
        let k = i * 7919 % n;
        db.append(format!("key-{k:06}").as_bytes(), &[b'v'; 40]);
        if i % 1000 == 999 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    d
}

/// The store at `d` opened checked at first read, its segment work run by
/// the writer's calls alone, with segments on their checks and nothing
/// verified ahead of the reads.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
fn open_checked(d: &Path) -> Db {
    let db = Db::open(
        d,
        Options {
            publish_in_background: false,
            ..opts(KeyCheck::AtFirstRead)
        },
    )
    .unwrap();
    assert!(
        db.segments_checked_as_read() > 0,
        "premise: segments on their checks"
    );
    assert_eq!(
        db.key_check_counts(),
        [0, 0, 0, 0],
        "premise: nothing verified ahead of the settle"
    );
    db
}

/// The segment work's verify of a cold store that no read has touched
/// asks the kernel at most once for each run of pieces it takes, two
/// pieces a run (`KEY_CHECK_ASK`), and for the whole of each run it asks:
/// never a run twice, though a count of the run's pages taken just after
/// the ask finds them still to come, and never a run left in part to the
/// walk's faults, a page a fault under random advice. A run the open's
/// own reads left resident is asked nothing, and a section's last run may
/// hold one piece and its last piece fewer than a piece's 16 KiB.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_cold_stores_verify_asks_each_run_once_and_the_whole_of_it() {
    let d = checked_store("walks-runs");
    drop_cache(&d);
    let mut db = open_checked(&d);
    let segs = db.segments_checked_as_read();
    db.settle().unwrap();
    let [returned, verified, asks, asked] = db.key_check_counts();
    assert!(
        returned > 0 && verified > 0,
        "premise: the segment work verified and returned: {:?}",
        db.key_check_counts()
    );
    eprintln!("{verified} pieces of {segs} segments verified in {asks} asks of {asked} bytes");
    assert!(
        asks * 2 <= verified + segs,
        "{asks} asks for {verified} pieces of {segs} segments: a run asked more than once"
    );
    assert!(asks > 0, "premise: a cold store's runs asked for");
    assert!(
        asked >= (asks * 2).saturating_sub(segs) * 16_384,
        "{asked} bytes asked in {asks} asks over {segs} segments: an ask of part of its run"
    );
    reads_whole_n(&db, CHECKED_KEYS as usize);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The segment work's verify of a store whose files are resident asks the
/// kernel for nothing.
#[cfg(all(target_os = "linux", not(supdb_emulated)))]
#[test]
fn a_warm_stores_verify_asks_for_nothing() {
    let d = checked_store("walks-warm");
    for f in std::fs::read_dir(&d).unwrap() {
        let path = f.unwrap().path();
        let len = std::fs::metadata(&path).unwrap().len() as usize;
        if len > 0 {
            // Read through, since the writer leaves none of a file it
            // wrote to the cache on its word.
            std::fs::read(&path).unwrap();
            assert_eq!(
                common::cached_pages(&path, 0, len),
                len.div_ceil(4096),
                "premise: {} resident",
                path.display()
            );
        }
    }
    let mut db = open_checked(&d);
    db.settle().unwrap();
    let [returned, verified, asks, asked] = db.key_check_counts();
    assert!(
        returned > 0 && verified > 0,
        "premise: the segment work verified and returned: {:?}",
        db.key_check_counts()
    );
    assert_eq!(
        (asks, asked),
        (0, 0),
        "the verify of {verified} resident pieces asked the kernel"
    );
    reads_whole_n(&db, CHECKED_KEYS as usize);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(all(target_os = "linux", not(supdb_emulated)))]
fn reads_whole_n(db: &Db, want: usize) {
    let mut n = 0usize;
    db.scan(b"", usize::MAX, kv(&mut |_, _| n += 1)).unwrap();
    assert_eq!(n, want);
}
