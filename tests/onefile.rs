//! A store kept in one file (`Options::one_file`): its segments, their
//! ordered indexes and their form files extents of one data file, the
//! manifest naming each one's place.
//!
//! What it is held to: it reads as the store of files it would have been,
//! across a close, a kill and a crash at a landing; nothing of a segment
//! is in the directory under a name of its own; the room a merge retires
//! is written over and the file stops growing; a reader that holds a
//! retired segment reads it until it lets go, whatever was written since;
//! a slot that names room since written over is refused, as a slot that
//! names a missing file is; and a checkpoint of it is a store of files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use supdb::{Db, KeyCheck, Options};

mod common;
use common::{kv, scratch, vf, wait_for, wait_past};

/// A store in one file that seals and merges at a few tens of kilobytes,
/// the segment work on a thread of its own or inline.
fn small(background: bool) -> Options {
    Options {
        one_file: true,
        seal_bytes: 32 << 10,
        partition_bytes: Some(32 << 10),
        l0_trigger: 2,
        publish_in_background: background,
        ..common::options()
    }
}

fn key(i: u32) -> Vec<u8> {
    format!("key-{i:06}").into_bytes()
}

/// `n` keys in an order that is no run, each with `tag` and its number.
fn load(db: &mut Db, model: &mut BTreeMap<Vec<u8>, Vec<u8>>, n: u32, tag: &str) {
    for j in 0..n {
        let i = (j.wrapping_mul(7919)) % n;
        let v = format!("{tag}-{i}").into_bytes();
        db.put(&key(i), &v);
        model.insert(key(i), v);
        if j % 200 == 199 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
}

fn dump(db: &Db) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let mut out = BTreeMap::new();
    db.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| {
            out.insert(k.to_vec(), v.to_vec());
        }),
    )
    .unwrap();
    out
}

fn value(db: &Db, k: &[u8]) -> Option<Vec<u8>> {
    let mut out = None;
    db.read_all(k, vf(&mut |v| out = Some(v.to_vec()))).unwrap();
    out
}

/// The names in `d` that are a segment's, an ordered index's or a form
/// file's under a name of their own, or under a cipher an envelope's.
fn own_files(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            n.ends_with(".sup")
                || n.ends_with(".oidx")
                || n.ends_with(".zpg")
                // Under a cipher: an envelope.
                || n.starts_with("x-")
        })
        .collect();
    v.sort();
    v
}

/// Every name in `d` with its length, sorted: what a refused open has to
/// leave as it found it.
fn listing(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| {
            format!(
                "{} {}",
                e.file_name().to_string_lossy(),
                e.metadata().map(|m| m.len()).unwrap_or(0)
            )
        })
        .collect();
    v.sort();
    v
}

/// A table sealed into many small pieces, over partitions of a few pages
/// each and never merged, is laid in the room there is: the data file is
/// not made longer for a piece while a hole that holds it is free, and its
/// free room stays under half of it. Each piece asked for its bytes and
/// sixteen pages more, at an aligned place, and gave back what it did not
/// use, and the next found no aligned place in it.
#[test]
fn many_small_pieces_are_laid_in_the_room_there_is() {
    let d = scratch("small-pieces");
    let opts = Options {
        partition_bytes: Some(2 << 10),
        l0_trigger: 1000,
        ..small(true)
    };
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, opts).unwrap();
    for round in 0..6 {
        load(&mut db, &mut model, 1500, &format!("{round:0100}"));
        if round == 0 {
            // The partitions the seals after it are cut by.
            db.flush().unwrap();
        } else {
            db.seal().unwrap();
        }
    }
    db.sync().unwrap();
    wait_for("the seals' landings", || !db.in_flight().0);
    let c = db.stats().one.unwrap();
    let (parts, pieces) = db.levels();
    let many = parts > 10 && pieces > 200;
    assert!(many, "the premise: {parts} {pieces}");
    assert!(c.free < c.end / 2, "{c:?}");
    assert_eq!(dump(&db), model);
}

#[test]
fn a_store_in_one_file_reads_as_itself_and_keeps_no_segment_under_a_name() {
    for background in [true, false] {
        let d = scratch(if background {
            "reads-bg"
        } else {
            "reads-inline"
        });
        let mut model = BTreeMap::new();
        let mut db = Db::create(&d, small(background)).unwrap();
        load(&mut db, &mut model, 4000, "a");
        db.flush().unwrap();
        db.settle().unwrap();
        assert!(db.levels().0 > 1, "partitions, so merges ran");
        assert_eq!(dump(&db), model);
        let c = db.stats().one.expect("a store in one file");
        assert!(c.files > 0 && c.held > 0, "{c:?}");
        assert_eq!(own_files(&d), Vec::<String>::new(), "{c:?}");
        assert!(d.join("store.one").is_file());
        // Closed and opened with nothing asked: the store says how it is
        // kept, not the options.
        db.close().unwrap();
        let db = Db::open(&d, Options::default()).unwrap();
        let c = db.stats().one.expect("a store in one file");
        // The table is of the slot the open took: what that slot names
        // waits for a later one before its room is another file's.
        assert!(c.durable > 0 && c.listed == c.files, "{c:?}");
        assert_eq!(dump(&db), model);
        for i in [0u32, 1, 1999, 3999] {
            assert_eq!(value(&db, &key(i)), model.get(&key(i)).cloned());
        }
        assert_eq!(
            db.ord_rebuilt(),
            0,
            "every ordered index was in the manifest"
        );
    }
}

#[test]
fn room_a_merge_retires_is_written_over_and_the_file_stops_growing() {
    room_a_merge_retires_is_written_over_and_the_file_stops_growing_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn room_a_merge_retires_is_written_over_and_the_file_stops_growing_under_a_cipher() {
    room_a_merge_retires_is_written_over_and_the_file_stops_growing_in(sealed_small, "sealed-");
}

fn room_a_merge_retires_is_written_over_and_the_file_stops_growing_in(
    small: fn(bool) -> Options,
    tag: &str,
) {
    let d = scratch(&format!("{tag}reuse"));
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    let mut ends = Vec::new();
    let mut given = Vec::new();
    for round in 0..10 {
        load(&mut db, &mut model, 3000, &format!("r{round}"));
        db.flush().unwrap();
        db.settle().unwrap();
        let c = db.stats().one.unwrap();
        ends.push(c.end);
        given.push(c.forgotten);
    }
    let c = db.stats().one.unwrap();
    assert!(c.reused > 0, "no room was used twice: {c:?}");
    // The rounds after the fourth give back about a megabyte of room
    // apiece and write as much again, into that room: the file grows by a
    // fraction of it. It is not held level: the most the store holds at
    // once -- a merge's output beside its inputs and a seal in flight --
    // is a peak the rounds' timing sets, and four copies of the binary at
    // once met a higher one in round eight, one run in twenty, with every
    // round reusing room.
    assert!(
        ends[9] - ends[4] <= (given[9] - given[4]) / 4,
        "the file grew through rounds of the same store by more than a \
         quarter of the room they gave back: {ends:?} against {given:?}"
    );
    assert_eq!(dump(&db), model);
    db.close().unwrap();
    assert_eq!(dump(&Db::open(&d, small(true)).unwrap()), model);
}

#[test]
fn a_reader_holding_a_retired_segment_reads_it_whatever_was_written_since() {
    a_reader_holding_a_retired_segment_reads_it_whatever_was_written_since_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_reader_holding_a_retired_segment_reads_it_whatever_was_written_since_under_a_cipher() {
    a_reader_holding_a_retired_segment_reads_it_whatever_was_written_since_in(
        sealed_small,
        "sealed-",
    );
}

fn a_reader_holding_a_retired_segment_reads_it_whatever_was_written_since_in(
    small: fn(bool) -> Options,
    tag: &str,
) {
    let d = scratch(&format!("{tag}pinned"));
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut model, 3000, "old");
    db.flush().unwrap();
    db.settle().unwrap();
    let old = model.clone();
    let held = db.reader().unwrap();
    held.snapshot();
    // Every segment the snapshot reads is retired, several times over,
    // and its room is the first the store would take.
    for round in 0..6 {
        load(&mut db, &mut model, 3000, &format!("new{round}"));
        db.flush().unwrap();
        db.settle().unwrap();
    }
    let mut seen = BTreeMap::new();
    held.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| {
            seen.insert(k.to_vec(), v.to_vec());
        }),
    )
    .unwrap();
    assert_eq!(seen, old, "the snapshot read room written over");
    let waiting = db.stats().one.unwrap();
    drop(held);
    load(&mut db, &mut model, 100, "last");
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(
        db.stats().one.unwrap().free > waiting.free,
        "the snapshot's room never came back"
    );
    assert_eq!(dump(&db), model);
}

#[test]
fn a_handle_past_its_store_reads_what_it_held_whatever_a_later_open_writes() {
    a_handle_past_its_store_reads_what_it_held_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_handle_past_its_store_reads_what_it_held_whatever_a_later_open_writes_under_a_cipher() {
    a_handle_past_its_store_reads_what_it_held_in(sealed_small, "sealed-");
}

/// A handle that outlives its store reads on, as it does over a store of
/// files, whose unlinked files stand while they are mapped: a later open of
/// the store writes over nothing it may read, neither the segments retired
/// before the close, which its snapshot alone holds, nor those the later
/// open retires. The handle dropped, the room is used again.
fn a_handle_past_its_store_reads_what_it_held_in(small: fn(bool) -> Options, tag: &str) {
    let d = scratch(&format!("{tag}outlived"));
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut model, 3000, "old");
    db.flush().unwrap();
    db.settle().unwrap();
    let old = model.clone();
    // One whose segments the store retires before it closes, and one whose
    // segments the store closes with.
    let held = db.reader().unwrap();
    held.snapshot();
    load(&mut db, &mut model, 3000, "mid");
    db.flush().unwrap();
    db.settle().unwrap();
    let mid = model.clone();
    let last = db.reader().unwrap();
    last.snapshot();
    drop(db);

    let mut db = Db::open(&d, small(true)).unwrap();
    // The room kept for the handles, all of it, since nothing is retired yet.
    let kept = db.stats().one.unwrap().waiting;
    assert!(kept > 0);
    for round in 0..6 {
        load(&mut db, &mut model, 3000, &format!("new{round}"));
        db.flush().unwrap();
        db.settle().unwrap();
    }
    assert!(
        db.stats().one.unwrap().reused > 0,
        "the premise: the later open writes over room of its own"
    );
    for (r, want) in [(held, old), (last, mid)] {
        let mut seen = BTreeMap::new();
        r.scan(
            b"",
            usize::MAX,
            kv(&mut |k, v| {
                seen.insert(k.to_vec(), v.to_vec());
            }),
        )
        .unwrap();
        assert_eq!(seen, want, "a handle read room written over");
    }
    assert_eq!(dump(&db), model);
    // Taken back where a file next wants room that is free nowhere else.
    for round in 0.. {
        let c = db.stats().one.unwrap();
        if c.waiting < kept {
            break;
        }
        assert!(
            round < 40,
            "the handles' room never came back: {kept} of {c:?}"
        );
        // More than is free elsewhere in a few rounds, none of it retired.
        for i in 0..10 {
            let (k, v) = (format!("wide{round:02}{i}"), vec![round as u8; 100 << 10]);
            db.put(k.as_bytes(), &v);
            model.insert(k.into_bytes(), v);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
    }
    assert_eq!(dump(&db), model);
    db.close().unwrap();
    assert_eq!(dump(&Db::open(&d, small(true)).unwrap()), model);
}

/// A store opened again and again beside one handle of its first open keeps
/// for that handle what it can read and no more: what the opens between made
/// the file longer by is used again, on Linux: elsewhere no lock says which
/// bytes the handle may read, the whole file is kept for it, and what each
/// open writes goes past the end. Not from the first open on: the room an
/// open gives back is split among the files of the next, and the file grows
/// by a step now and then until the pieces fit, which a form with more files
/// takes more opens for. So the last hundred opens are held to no growth, of
/// the file and of what is kept for the handle.
#[test]
fn a_store_reopened_beside_a_handle_does_not_grow_at_each_open() {
    let d = scratch("beside");
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut model, 20_000, "old");
    db.flush().unwrap();
    db.settle().unwrap();
    let held = db.reader().unwrap();
    held.snapshot();
    let old = model.clone();
    let first = db.stats().one.unwrap().end;
    drop(db);
    let (mut ends, mut kept) = (Vec::new(), Vec::new());
    for round in 0..200 {
        let mut db = Db::open(&d, small(true)).unwrap();
        let (key, v) = (b"one".to_vec(), format!("{round}").into_bytes());
        db.put(&key, &v);
        model.insert(key, v);
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let c = db.stats().one.unwrap();
        assert!(
            c.waiting > 0,
            "the premise: room kept for the handle: {c:?}"
        );
        ends.push(c.end);
        kept.push(c.waiting);
    }
    // Beside it a step is reserved ahead, and no share of the file.
    assert!(
        ends[0] - first < first / 8,
        "a share of the file reserved ahead: {first} to {ends:?}"
    );
    // The first open beside it writes past what the handle may read, once,
    // and the opens after it into that.
    #[cfg(target_os = "linux")]
    assert!(
        ends[199] <= ends[99] && kept[199] <= kept[99],
        "the file goes on growing from {first}: {ends:?}, or what is kept: {kept:?}"
    );
    let mut seen = BTreeMap::new();
    held.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| {
            seen.insert(k.to_vec(), v.to_vec());
        }),
    )
    .unwrap();
    assert_eq!(seen, old, "a handle read room written over");
    assert_eq!(dump(&Db::open(&d, small(true)).unwrap()), model);
}

#[test]
fn a_store_killed_at_a_landing_reads_every_commit() {
    a_store_killed_at_a_landing_reads_every_commit_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_store_killed_at_a_landing_reads_every_commit_under_a_cipher() {
    a_store_killed_at_a_landing_reads_every_commit_in(sealed_small, "sealed-");
}

fn a_store_killed_at_a_landing_reads_every_commit_in(small: fn(bool) -> Options, tag: &str) {
    for background in [true, false] {
        let d = scratch(&format!(
            "{tag}{}",
            if background { "kill-bg" } else { "kill-inline" }
        ));
        let mut model = BTreeMap::new();
        let mut db = Db::create(&d, small(background)).unwrap();
        load(&mut db, &mut model, 3000, "a");
        // Seals and merges in flight, nothing settled, and the store
        // gone as a process's death takes it.
        load(&mut db, &mut model, 3000, "b");
        let d = kill(db, &d);
        let mut db = Db::open(&d, small(background)).unwrap();
        assert_eq!(dump(&db), model);
        // And it goes on: what the dead store's threads had in flight is
        // free room, and nothing of theirs is written into it.
        load(&mut db, &mut model, 3000, "c");
        db.flush().unwrap();
        db.settle().unwrap();
        assert_eq!(dump(&db), model);
        db.close().unwrap();
        assert_eq!(dump(&Db::open(&d, small(background)).unwrap()), model);
    }
}

#[test]
fn a_slot_that_names_room_since_written_over_is_refused() {
    a_slot_that_names_room_since_written_over_is_refused_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_slot_that_names_room_since_written_over_is_refused_under_a_cipher() {
    a_slot_that_names_room_since_written_over_is_refused_in(sealed_small, "sealed-");
}

fn a_slot_that_names_room_since_written_over_is_refused_in(small: fn(bool) -> Options, tag: &str) {
    let d = scratch(&format!("{tag}fallback"));
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut model, 3000, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    // Both slots as they stand, then rounds that retire what they name
    // and write over it.
    let slots: Vec<Vec<u8>> = ["manifest", "manifest.alt"]
        .iter()
        .map(|s| std::fs::read(d.join(s)).unwrap())
        .collect();
    for round in 0..8 {
        load(&mut db, &mut model, 3000, &format!("r{round}"));
        db.flush().unwrap();
        db.settle().unwrap();
    }
    assert!(db.stats().one.unwrap().reused > 0);
    db.close().unwrap();
    // The slots of then, over the data file of now: damage of the kind
    // a newest slot lost leaves, the open falling back to one that names
    // what the store has since given away.
    for (s, bytes) in ["manifest", "manifest.alt"].iter().zip(&slots) {
        std::fs::write(d.join(s), bytes).unwrap();
    }
    let before: Vec<String> = listing(&d);
    let e = Db::open(&d, small(true))
        .err()
        .expect("a slot of another time");
    // Under a cipher the look is for the envelope, and says no more.
    let why = if tag.is_empty() {
        "which store.one does not hold there"
    } else {
        "which is missing"
    };
    let e = e.to_string();
    assert!(
        e.contains("refused: the manifest slot") && e.contains(why),
        "{e}"
    );
    assert_eq!(
        listing(&d),
        before,
        "a refused open leaves the directory as it was"
    );
}

#[test]
fn a_checkpoint_of_a_store_in_one_file_is_a_store_of_files() {
    let root = scratch("checkpoint");
    let (d, cp) = (root.join("store"), root.join("copy"));
    std::fs::create_dir_all(&d).unwrap();
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut model, 3000, "a");
    db.flush().unwrap();
    db.checkpoint(&cp).unwrap();
    let at = model.clone();
    assert!(!cp.join("store.one").exists());
    assert!(
        !own_files(&cp).is_empty(),
        "the copy holds its segments as files"
    );
    // The origin rewritten and gone; the copy reads what it was made of.
    for round in 0..4 {
        load(&mut db, &mut model, 3000, &format!("r{round}"));
        db.flush().unwrap();
        db.settle().unwrap();
    }
    db.close().unwrap();
    std::fs::remove_dir_all(&d).unwrap();
    let copy = Db::open(&cp, Options::default()).unwrap();
    assert!(copy.stats().one.is_none());
    assert_eq!(dump(&copy), at);
}

#[test]
fn the_option_is_refused_beside_the_manifest_shapes_it_cannot_keep() {
    the_option_is_refused_beside_the_manifest_shapes_it_cannot_keep_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn the_option_is_refused_beside_the_manifest_shapes_it_cannot_keep_under_a_cipher() {
    the_option_is_refused_beside_the_manifest_shapes_it_cannot_keep_in(sealed_small, "sealed-");
}

fn the_option_is_refused_beside_the_manifest_shapes_it_cannot_keep_in(
    small: fn(bool) -> Options,
    tag: &str,
) {
    {
        let (name, o) = (
            "pending",
            Options {
                manifest_pending: true,
                ..small(true)
            },
        );
        let d = scratch(&format!("{tag}refuse-{name}"));
        let e = Db::create(&d, o).err().expect("refused");
        assert!(e.to_string().contains("one_file"), "{name}: {e}");
        assert!(!d.join("store.one").exists(), "{name}: nothing was made");
    }
}

/// `from`'s files copied to `to`, as a process's death leaves them.
fn copy_files(from: &Path, to: &Path) {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        if e.file_type().unwrap().is_file() {
            match std::fs::copy(e.path(), to.join(e.file_name())) {
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => panic!("copying {:?}: {err}", e.path()),
            }
        }
    }
}

/// The store gone as a process's death takes it, and the directory it is
/// opened in again. A plain store's is its own (`Db::crash`). A store
/// under a cipher is killed by a copy of its directory, taken with the
/// segment work paused:
/// every file as the death leaves it -- the slots, the log, and the data
/// file with whatever the seals and merges in flight had written into it
/// -- and none of its memory files, which is what a store under a cipher
/// loses.
fn kill(db: Db, d: &Path) -> PathBuf {
    if db.cipher_counts().is_none() {
        db.crash();
        return d.to_path_buf();
    }
    let to = PathBuf::from(format!("{}-killed", d.display()));
    let paused = db.pause_segment_work();
    copy_files(d, &to);
    drop(paused);
    db.crash();
    to
}

#[test]
fn a_seal_cut_before_its_sync_leaves_room_nobody_names() {
    a_seal_cut_before_its_slot_leaves_room_nobody_names_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_seal_cut_before_its_slot_leaves_room_nobody_names_under_a_cipher() {
    a_seal_cut_before_its_slot_leaves_room_nobody_names_in(sealed_small, "sealed-");
}

fn a_seal_cut_before_its_slot_leaves_room_nobody_names_in(small: fn(bool) -> Options, tag: &str) {
    let root = scratch(&format!("{tag}unsynced"));
    let (d, whole, cut) = (root.join("store"), root.join("whole"), root.join("cut"));
    std::fs::create_dir_all(&d).unwrap();
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut model, 2000, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    // And every partition's form file where the form is forced (the stride
    // group's switch): `settle` joins no build, and a form file landing
    // after the count below is room the open takes beside a named
    // segment, which read as the unnamed seal's in one run of two.
    db.zpages_settle().unwrap();
    let before = db.stats().one.unwrap();
    let len_before = std::fs::metadata(d.join("store.one")).unwrap().len();
    // A seal's segments in the data file: the manifest on the device names
    // nothing of them, and the log holds their writes. In the clear held
    // before their sync; under a cipher they are memory files until then,
    // and it is their envelopes that are written, held before the slot.
    let cipher = db.cipher_counts().is_some();
    let (named, levels) = (Db::one_names(&d), db.levels());
    if cipher {
        db.hold_seal_durable(true);
    } else {
        db.hold_seal_sync(true);
    }
    load(&mut db, &mut model, 2000, "b");
    wait_for("the seal before its slot", || match cipher {
        true => db.levels() != levels,
        false => db.seals_at_landing_hold() > 0,
    });
    assert_eq!(dump(&db), model);
    let paused = db.pause_segment_work();
    copy_files(&d, &whole);
    let unnamed: Vec<_> = Db::one_names(&d)
        .into_iter()
        .filter(|n| !named.contains(n))
        .filter_map(|n| Some((Db::one_place(&d, &n)?, n)))
        .filter(|((_, len), _)| *len > 0)
        .collect();
    drop(paused);
    let bytes = std::fs::read(whole.join("store.one")).unwrap();
    assert!(
        unnamed.iter().any(|((at, len), _)| {
            let of = bytes.get(*at as usize..(at + len) as usize);
            of.is_some_and(|b| b.iter().any(|&x| x != 0))
        }),
        "premise: the seal's bytes are in the copy: {unnamed:?}"
    );
    db.hold_seal_sync(false);
    db.hold_seal_durable(false);
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(dump(&db), model);
    db.close().unwrap();
    // The copy as the page cache held it: the seal's bytes are there and
    // nothing names them.
    let w = Db::open(&whole, small(true)).unwrap();
    assert_eq!(dump(&w), model);
    let c = w.stats().one.unwrap();
    assert!(
        c.held <= before.held,
        "the open took an unnamed seal's room: {c:?} {before:?}"
    );
    drop(w);
    // And as a device that never took the file's growth holds it: the
    // data file its length before the seal.
    copy_files(&whole, &cut);
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(cut.join("store.one"))
        .unwrap();
    assert!(f.metadata().unwrap().len() >= len_before);
    f.set_len(len_before).unwrap();
    drop(f);
    let c = Db::open(&cut, small(true)).unwrap();
    assert_eq!(dump(&c), model);
}

#[test]
fn a_data_file_cut_under_a_place_its_manifest_names_is_refused() {
    a_data_file_cut_under_a_place_its_manifest_names_is_refused_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_data_file_cut_under_a_place_its_manifest_names_is_refused_under_a_cipher() {
    a_data_file_cut_under_a_place_its_manifest_names_is_refused_in(sealed_small, "sealed-");
}

fn a_data_file_cut_under_a_place_its_manifest_names_is_refused_in(
    small: fn(bool) -> Options,
    tag: &str,
) {
    let d = scratch(&format!("{tag}cut-named"));
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut model, 3000, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(d.join("store.one"))
        .unwrap();
    // The head and nothing behind it: every place the manifest names is
    // past the file's end.
    f.set_len(1 << 20).unwrap();
    drop(f);
    let before = listing(&d);
    let e = Db::open(&d, small(true))
        .err()
        .expect("a data file cut short");
    let e = e.to_string();
    assert!(
        e.contains("refused")
            && e.contains("outside the data file")
            && e.contains("nothing was removed"),
        "{e}"
    );
    assert_eq!(listing(&d), before);
}

#[test]
fn a_data_file_beside_no_slot_is_refused_and_a_creations_alone_is_swept() {
    a_data_file_beside_no_slot_is_refused_and_a_creations_alone_is_swept_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_data_file_beside_no_slot_is_refused_and_a_creations_alone_is_swept_under_a_cipher() {
    a_data_file_beside_no_slot_is_refused_and_a_creations_alone_is_swept_in(
        sealed_small,
        "sealed-",
    );
}

fn a_data_file_beside_no_slot_is_refused_and_a_creations_alone_is_swept_in(
    small: fn(bool) -> Options,
    tag: &str,
) {
    let d = scratch(&format!("{tag}no-slot"));
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut model, 3000, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    for s in ["manifest", "manifest.alt"] {
        std::fs::write(d.join(s), b"").unwrap();
    }
    let before = listing(&d);
    let e = Db::open(&d, small(true))
        .err()
        .expect("no slot beside a data file");
    let e = e.to_string();
    // By the data file's name, or under a cipher by what it holds: the
    // envelopes of segments only a slot names.
    assert!(
        e.contains("refused")
            && (e.contains("store.one") || e.contains("envelopes"))
            && e.contains("nothing was removed"),
        "{e}"
    );
    assert_eq!(listing(&d), before);
    // A store whose creation wrote its data file and whose slots are
    // emptied since -- a creation writes its first slot before it returns,
    // so no crash leaves this -- has no slot to read: refused by the name of
    // its log file, laid in pages as a store with slots has it, and left as
    // found.
    let d = scratch(&format!("{tag}no-slot-new"));
    let d = kill(Db::create(&d, small(true)).unwrap(), &d);
    for s in ["manifest", "manifest.alt"] {
        std::fs::write(d.join(s), b"").unwrap();
    }
    let before = listing(&d);
    let e = Db::open(&d, small(true))
        .err()
        .expect("no slot beside an empty data file");
    assert!(
        e.to_string().contains("no manifest slot can be read")
            && e.to_string().contains("wal-00000000"),
        "{e}"
    );
    assert_eq!(listing(&d), before);
    // With a log not laid in pages it is a store from before manifests, of
    // format version 1, which this release does not read.
    let log = d.join("wal-00000000");
    assert!(log.exists());
    std::fs::write(log, b"SUPDBWL\x04").unwrap();
    let before = listing(&d);
    let e = Db::open(&d, small(true)).err().expect("an older log");
    assert_eq!(e.kind(), supdb::ErrorKind::Unsupported, "{e}");
    assert!(
        e.to_string().starts_with(&format!(
            "the store at {} is format version 1, an older release's",
            d.display()
        )),
        "{e}"
    );
    assert_eq!(listing(&d), before);
}

#[test]
fn a_store_of_files_stays_one_whatever_the_option_says() {
    a_store_of_files_stays_one_whatever_the_option_says_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_store_of_files_stays_one_whatever_the_option_says_under_a_cipher() {
    a_store_of_files_stays_one_whatever_the_option_says_in(sealed_small, "sealed-");
}

fn a_store_of_files_stays_one_whatever_the_option_says_in(small: fn(bool) -> Options, tag: &str) {
    let d = scratch(&format!("{tag}files"));
    let mut model = BTreeMap::new();
    let mut db = Db::create(
        &d,
        Options {
            one_file: false,
            ..small(true)
        },
    )
    .unwrap();
    load(&mut db, &mut model, 2000, "a");
    db.flush().unwrap();
    db.close().unwrap();
    let mut db = Db::open(&d, small(true)).unwrap();
    assert!(db.stats().one.is_none());
    load(&mut db, &mut model, 2000, "b");
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(dump(&db), model);
    assert!(!d.join("store.one").exists());
    assert!(!own_files(&d).is_empty());
}

#[test]
fn a_store_in_one_file_is_refused_under_the_manifest_shapes_it_cannot_keep() {
    a_store_in_one_file_is_refused_under_the_manifest_shapes_it_cannot_keep_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_store_in_one_file_is_refused_under_the_manifest_shapes_it_cannot_keep_under_a_cipher() {
    a_store_in_one_file_is_refused_under_the_manifest_shapes_it_cannot_keep_in(
        sealed_small,
        "sealed-",
    );
}

fn a_store_in_one_file_is_refused_under_the_manifest_shapes_it_cannot_keep_in(
    small: fn(bool) -> Options,
    tag: &str,
) {
    let d = scratch(&format!("{tag}refuse-open"));
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut model, 1000, "a");
    db.flush().unwrap();
    db.close().unwrap();
    let before = listing(&d);
    {
        let (name, o) = (
            "pending",
            Options {
                one_file: false,
                manifest_pending: true,
                ..small(true)
            },
        );
        let e = Db::open(&d, o).err().expect("refused");
        assert_eq!(e.kind(), supdb::ErrorKind::Unsupported, "{e}");
        let e = e.to_string();
        assert!(
            e.contains("refused") && e.contains("one file") && e.contains("nothing was removed"),
            "{name}: {e}"
        );
        assert_eq!(listing(&d), before, "{name}");
    }
    // And without it, as the store is kept.
    assert_eq!(
        dump(
            &Db::open(
                &d,
                Options {
                    manifest_pending: false,
                    ..small(true)
                }
            )
            .unwrap()
        ),
        model
    );
}

#[test]
fn form_files_are_kept_in_the_data_file_and_found_by_the_open_after_a_kill() {
    form_files_are_kept_in_the_data_file_and_found_by_the_open_after_a_kill_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn form_files_are_kept_in_the_data_file_and_found_by_the_open_after_a_kill_under_a_cipher() {
    form_files_are_kept_in_the_data_file_and_found_by_the_open_after_a_kill_in(
        sealed_small,
        "sealed-",
    );
}

fn form_files_are_kept_in_the_data_file_and_found_by_the_open_after_a_kill_in(
    small: fn(bool) -> Options,
    tag: &str,
) {
    let d = scratch(&format!("{tag}forms"));
    let mut model = BTreeMap::new();
    let forced = || Options {
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        ..small(true)
    };
    let mut db = Db::create(&d, forced()).unwrap();
    load(&mut db, &mut model, 4000, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    db.zpages_settle().unwrap();
    let built = db.zpage_counts();
    assert!(built.builds > 0, "{built:?}");
    assert_eq!(own_files(&d), Vec::<String>::new());
    assert_eq!(dump(&db), model);
    // A form file built since the last landing is listed by a manifest of
    // its own once a sync has covered it, which the segment work makes for
    // one that rode where the store has been quiet a second: from there
    // the store gone as a kill takes it opens with every form file it had.
    wait_for("every file of the table listed", || {
        let c = db.stats().one.unwrap();
        c.listed == c.files
    });
    let d = kill(db, &d);
    let mut db = Db::open(&d, forced()).unwrap();
    db.zpages_settle().unwrap();
    let again = db.zpage_counts();
    assert_eq!(again.builds, 0, "a form file was built again: {again:?}");
    assert!(again.attached > 0, "{again:?}");
    assert_eq!(dump(&db), model);
    for i in [0u32, 17, 3999] {
        assert_eq!(value(&db, &key(i)), model.get(&key(i)).cloned());
    }
}

#[cfg(all(target_os = "linux", feature = "cipher"))]
fn cipher(n: u8) -> supdb::StoreCipher {
    supdb::StoreCipher::new(common::Gcm::new(&[n; 32]), common::Gcm::new).key_id(u64::from(n))
}

/// `small` under a cipher: the store's envelopes in its data file.
#[cfg(all(target_os = "linux", feature = "cipher"))]
fn sealed(background: bool, n: u8) -> Options {
    Options {
        encryption: supdb::Encryption::Cipher(cipher(n)),
        ..small(background)
    }
}

/// `sealed` under one key, as a body two tests run takes its options: the
/// plain store's `small`, or this.
#[cfg(all(target_os = "linux", feature = "cipher"))]
fn sealed_small(background: bool) -> Options {
    sealed(background, 31)
}

/// Whether `needle` is anywhere in the files of `d`, the data file among
/// them.
#[cfg(feature = "cipher")]
#[cfg(target_os = "linux")]
fn on_device(d: &Path, needle: &[u8]) -> bool {
    std::fs::read_dir(d).unwrap().flatten().any(|e| {
        std::fs::read(e.path())
            .map(|b| b.windows(needle.len()).any(|w| w == needle))
            .unwrap_or(false)
    })
}

/// A store under a cipher kept in one file (`Options::one_file` beside
/// `Encryption::Cipher`): its segments', indexes' and form files'
/// envelopes are files of the data file and none is a file of the
/// directory's; it reads as itself through its seals and merges, across a
/// close, and opened with nothing asked but its cipher; nothing it holds is
/// on the device in the clear, where the same writes in a store of no
/// cipher are; and a wrong key is refused as it is for a store of files.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_store_under_a_cipher_is_kept_in_one_file_and_reads_as_itself() {
    for background in [true, false] {
        let d = scratch(if background {
            "sealed-bg"
        } else {
            "sealed-inline"
        });
        let mut model = BTreeMap::new();
        let mut db = Db::create(&d, sealed(background, 21)).unwrap();
        load(&mut db, &mut model, 4000, "a");
        db.flush().unwrap();
        db.settle().unwrap();
        assert!(db.levels().0 > 1, "partitions, so merges ran");
        assert_eq!(dump(&db), model);
        let c = db.stats().one.expect("a store in one file");
        assert!(c.files > 0 && c.held > 0 && c.reused > 0, "{c:?}");
        // No envelope under a name of its own: the directory holds the
        // marker, the lock, the log, the slots and the data file.
        let envelopes: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("x-"))
            .collect();
        assert_eq!(envelopes, Vec::<String>::new(), "{c:?}");
        assert!(d.join("store.one").is_file());
        db.close().unwrap();
        // Nothing of it in the clear on the device.
        assert!(!on_device(&d, b"key-000017"), "a key in the clear");
        assert!(!on_device(&d, b"a-3999"), "a value in the clear");
        // Opened with its cipher and nothing else asked: the store says
        // how it is kept.
        let opened = Options {
            encryption: supdb::Encryption::Cipher(cipher(21)),
            ..Options::default()
        };
        let db = Db::open(&d, opened).unwrap();
        let c = db.stats().one.expect("a store in one file");
        assert!(c.durable > 0 && c.listed > 0, "{c:?}");
        assert_eq!(dump(&db), model);
        for i in [0u32, 1, 1999, 3999] {
            assert_eq!(value(&db, &key(i)), model.get(&key(i)).cloned());
        }
        assert_eq!(db.ord_rebuilt(), 0, "every ordered index was listed");
        db.close().unwrap();
        // Another key is refused, and nothing is changed by the refusal.
        let before = listing(&d);
        let wrong = Options {
            encryption: supdb::Encryption::Cipher(cipher(22)),
            ..Options::default()
        };
        let e = Db::open(&d, wrong).err().expect("a wrong key").to_string();
        assert!(e.contains("does not open the store"), "{e}");
        assert_eq!(listing(&d), before);
    }
    // The control: the same writes with no cipher are found.
    let d = scratch("sealed-control");
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut model, 4000, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    db.close().unwrap();
    assert!(on_device(&d, b"key-000017") && on_device(&d, b"a-3999"));
}

/// An envelope is given the room it fills, said to the table before its
/// first byte (`Vault::write_envelope_at`). An envelope is written a
/// megabyte at a time, and one written with no word of its size is given
/// its first piece's room and outgrows it at the second: grown where it
/// stands while the room behind it is free, and moved, every byte of it
/// written again, where another file has been placed there. Here a
/// segment of three megabytes, alone in its store: with nothing said it
/// grows twice.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn an_envelope_is_given_the_room_it_fills() {
    let d = scratch("sealed-room");
    let opts = Options {
        seal_bytes: 16 << 20,
        partition_bytes: Some(16 << 20),
        ..sealed(false, 23)
    };
    let mut db = Db::create(&d, opts).unwrap();
    let mut model = BTreeMap::new();
    for i in 0..3000u32 {
        let v = vec![b'a' + (i % 23) as u8; 1000];
        db.put(&key(i), &v);
        model.insert(key(i), v);
        if i % 200 == 199 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let c = db.stats().one.unwrap();
    assert!(
        c.held > 2 << 20,
        "the premise: an envelope of several megabytes: {c:?}"
    );
    assert_eq!(
        (c.moves, c.grown),
        (0, 0),
        "an envelope outgrew the room it was given: {c:?}"
    );
    assert_eq!(dump(&db), model);
}

/// An open that publishes tells the table its manifest is on the device,
/// as the segment work's publishes do (`SlotChoice::write_shape`). Here
/// the open names the piece a killed writer's run became, so the slot it
/// took is replaced by one the device holds, and the newest sequence the
/// table knows durable is the open's own.
#[test]
fn an_opens_publish_tells_the_table_its_manifest_is_on_the_device() {
    an_opens_publish_tells_the_table_its_manifest_is_on_the_device_in(small, "");
}

// No twin under a cipher: a run's commits there are frames of the log
// and its file a memory file a kill takes, so the open after one replays
// the log and publishes nothing.
fn an_opens_publish_tells_the_table_its_manifest_is_on_the_device_in(
    small: fn(bool) -> Options,
    tag: &str,
) {
    for background in [true, false] {
        let d = scratch(&format!(
            "{tag}{}",
            if background {
                "open-publish-bg"
            } else {
                "open-publish-inline"
            }
        ));
        let mut model = BTreeMap::new();
        let mut db = Db::create(&d, small(background)).unwrap();
        load(&mut db, &mut model, 2000, "a");
        db.flush().unwrap();
        // At rest in its forms as well: a plain settle joins no form
        // file's build, and where every build asks for the form
        // (`SUPDB_TEST_STRIDE`) a partition whose build had not begun by
        // the close was built by the store opened next, whose listing of
        // it was a manifest published between the open and the kill, once
        // on a hosted macOS runner and every run with the test's thread
        // held a second and a half there.
        db.zpages_settle().unwrap();
        db.close().unwrap();
        // Opened at rest, the table is of the slot the open took and the
        // open publishes nothing.
        let mut db = Db::open(&d, small(background)).unwrap();
        let taken = db.stats().one.unwrap().durable;
        // A run of keys above the store's greatest, committed and killed:
        // a file of the directory's own under its temp name, which the
        // next open finishes as a piece and names in a manifest.
        for i in 0..300u32 {
            let k = format!("run-{i:06}").into_bytes();
            let v = format!("r-{i}").into_bytes();
            db.append(&k, &v);
            model.insert(k, v);
        }
        db.commit().unwrap();
        let at_kill = db.stats().one.unwrap().durable;
        assert_eq!(at_kill, taken, "the premise: nothing published since");
        let d = kill(db, &d);
        let db = Db::open(&d, small(background)).unwrap();
        assert_eq!(dump(&db), model);
        let c = db.stats().one.unwrap();
        assert!(
            c.durable > at_kill,
            "the open's own manifest is on the device: {c:?}, the slot taken {at_kill}"
        );
    }
}

/// An ordered index is in the manifest that names its segment. A seal's
/// index rides the sync of its piece (`vault::File::ride`) and a merge's
/// is written ahead of its piece's sync, so the manifest a landing writes
/// finds both durable; a store killed straight after its landings, with
/// no quiet turn of the segment work to list what was left over, opens
/// with no index to compose again.
#[test]
fn an_index_is_named_by_the_manifest_that_names_its_segment() {
    an_index_is_named_by_the_manifest_that_names_its_segment_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn an_index_is_named_by_the_manifest_that_names_its_segment_under_a_cipher() {
    an_index_is_named_by_the_manifest_that_names_its_segment_in(sealed_small, "sealed-");
}

fn an_index_is_named_by_the_manifest_that_names_its_segment_in(
    small: fn(bool) -> Options,
    tag: &str,
) {
    let d = scratch(&format!("{tag}index-with-piece"));
    let mut model = BTreeMap::new();
    // The segment work inside the writer's own operations: every landing
    // a commit drove has written its manifest when the commit returns,
    // and nothing runs between two of the writer's calls.
    let mut db = Db::create(&d, small(false)).unwrap();
    load(&mut db, &mut model, 4000, "a");
    db.flush().unwrap();
    assert!(db.levels().0 > 1, "partitions, so merges landed");
    let c = db.stats().one.unwrap();
    let d = kill(db, &d);
    let mut db = Db::open(&d, small(false)).unwrap();
    assert_eq!(dump(&db), model);
    assert_eq!(
        db.ord_rebuilt(),
        0,
        "an index the manifest that names its segment did not name: {c:?}"
    );
    // And a seal's: a piece left standing, under the trigger that would
    // merge it, its index written beside it and riding its sync.
    for i in (0..4000u32).step_by(53) {
        let v = format!("piece-{i}").into_bytes();
        db.put(&key(i), &v);
        model.insert(key(i), v);
    }
    db.commit().unwrap();
    let (segs, syncs) = (db.segments(), db.stats().one.unwrap().syncs);
    db.seal().unwrap();
    db.settle().unwrap();
    assert!(db.levels().1 >= 1, "a piece stands: {:?}", db.levels());
    let c = db.stats().one.unwrap();
    // One sync of the data file a piece, its index covered by it: where
    // the index is written behind its piece's sync it wants a second, a
    // flush of the device more at every landing.
    let pieces = (db.segments() - segs) as u64;
    assert!(
        pieces >= 1 && c.syncs - syncs <= pieces,
        "{} syncs of the data file for {pieces} pieces: {c:?}",
        c.syncs - syncs
    );
    let d = kill(db, &d);
    let db = Db::open(&d, small(false)).unwrap();
    assert_eq!(dump(&db), model);
    assert_eq!(
        db.ord_rebuilt(),
        0,
        "a piece's index its seal's manifest did not name: {c:?}"
    );
}

/// A close lists what was built since the last landing. A form file is
/// built behind the landing of its segment and synced by its build, so it is in no manifest until the segment work looks for
/// what is left over (`Maint::one_look`): on its thread's turn where it
/// has one, and at its stop, which with the segment work inside the
/// writer's operations is the only look there is. A store closed
/// straight after its builds opens with every form file attached and
/// none to build.
#[test]
fn a_close_lists_what_was_built_since_the_last_landing() {
    a_close_lists_what_was_built_since_the_last_landing_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_close_lists_what_was_built_since_the_last_landing_under_a_cipher() {
    a_close_lists_what_was_built_since_the_last_landing_in(sealed_small, "sealed-");
}

fn a_close_lists_what_was_built_since_the_last_landing_in(small: fn(bool) -> Options, tag: &str) {
    let d = scratch(&format!("{tag}close-lists"));
    let opts = || Options {
        zpages: supdb::ZPages::Always,
        zpages_min_bytes: 0,
        scan_block_cache: false,
        ..small(false)
    };
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, opts()).unwrap();
    load(&mut db, &mut model, 4000, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    db.zpages_settle().unwrap();
    let built = db.zpage_counts();
    assert!(
        built.form_files > 1 && built.form_files == built.partitions,
        "{built:?}"
    );
    db.close().unwrap();
    let mut db = Db::open(&d, opts()).unwrap();
    db.zpages_settle().unwrap();
    let c = db.zpage_counts();
    assert_eq!(
        (c.builds, c.form_files),
        (0, built.form_files),
        "a form file the close left out of its manifest was built again: {c:?}"
    );
    assert_eq!(db.ord_rebuilt(), 0);
    assert_eq!(dump(&db), model);
}

/// A failure of the segment work's is `close`'s answer on both sides of the
/// settle inside it. Before it, a flush's slot whose sync fails is the
/// flush's answer or the settle's. Past it, the slot of the close's own look
/// at the table (`Maint::one_look`), which lists the form files built since
/// the last landing, is written while the segment work stops, with no call
/// after it to hear of its failure but this one. Either way the store opens
/// with every commit.
#[test]
fn a_close_answers_a_slot_that_fails_before_its_settle_and_one_past_it() {
    for past in [false, true] {
        let d = scratch(&format!("close-answers-{past}"));
        let opts = || Options {
            zpages: supdb::ZPages::Always,
            zpages_min_bytes: 0,
            scan_block_cache: false,
            ..small(false)
        };
        let mut model = BTreeMap::new();
        let mut db = Db::create(&d, opts()).unwrap();
        load(&mut db, &mut model, 4000, "a");
        if past {
            db.flush().unwrap();
            db.settle().unwrap();
            db.zpages_settle().unwrap();
            let c = db.stats().one.unwrap();
            assert!(
                c.files > c.listed,
                "premise: form files no manifest lists: {c:?}"
            );
        }
        db.fail_next_slot_sync();
        let closed = db.close();
        assert!(
            matches!(&closed, Err(e) if e.kind() == supdb::ErrorKind::Kept),
            "past the settle {past}: {closed:?}"
        );
        let db = Db::open(&d, opts()).unwrap();
        assert_eq!(dump(&db), model, "past the settle {past}: reopened");
    }
}

/// A place whose first page is not the file the slot listed there is
/// refused by the slot's own row (`One::on_device`), before a segment is opened: what an open
/// that falls back past a damaged slot finds where the room has been
/// another file's since. Here the page is another segment's, written
/// over a named one's with the store closed.
#[test]
fn a_place_holding_another_files_first_page_is_refused_by_its_row() {
    a_place_holding_another_files_first_page_is_refused_by_its_row_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_place_holding_another_files_first_page_is_refused_by_its_row_under_a_cipher() {
    a_place_holding_another_files_first_page_is_refused_by_its_row_in(sealed_small, "sealed-");
}

fn a_place_holding_another_files_first_page_is_refused_by_its_row_in(
    small: fn(bool) -> Options,
    tag: &str,
) {
    let d = scratch(&format!("{tag}head-check"));
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut model, 3000, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    // The segments by the names the table has them under: their own,
    // or under a cipher their envelopes', a token with no suffix.
    let segs: Vec<String> = Db::one_names(&d)
        .into_iter()
        .filter(|n| n.ends_with(".sup") || (n.starts_with("x-") && n.len() == 34))
        .collect();
    assert!(segs.len() >= 2, "two segments in the data file: {segs:?}");
    let places: Vec<u64> = segs
        .iter()
        .map(|s| Db::one_place(&d, s).unwrap().0)
        .collect();
    db.close().unwrap();
    // Two segments whose first pages differ: partitions of one merge with
    // the same number of keys have the same superblock to the byte -- its
    // sizes, its offsets and the second it was finished in, nothing of the
    // file's own -- and a page written over by its twin is no damage, which
    // the open was right to read as itself in one run of eight.
    let first = &segs[0];
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(d.join("store.one"))
            .unwrap();
        let page_at = |at: u64| {
            let mut p = [0u8; 4096];
            f.read_exact_at(&mut p, at).unwrap();
            p
        };
        let page = places[1..]
            .iter()
            .map(|&at| page_at(at))
            .find(|p| *p != page_at(places[0]))
            .expect("two segments with first pages that differ");
        f.write_all_at(&page, places[0]).unwrap();
        f.sync_all().unwrap();
    }
    let before = listing(&d);
    let e = Db::open(&d, small(true))
        .err()
        .expect("a place written over");
    let e = e.to_string();
    // Named as the manifest names it: the segment's own name, which
    // under a cipher is not the envelope's the table has it under.
    let named = if first.starts_with("x-") {
        "names ".to_string()
    } else {
        format!("names {first}")
    };
    assert!(
        e.contains("refused: the manifest slot")
            && e.contains(&named)
            && e.contains("nothing was removed"),
        "{e}"
    );
    assert_eq!(
        listing(&d),
        before,
        "a refused open leaves the directory as it was"
    );
}

/// Whether the partition `name` takes `k`, by the high fence of a first one.
fn name_takes(name: &str, k: &[u8]) -> bool {
    let hi = name.trim_end_matches(".sup").rsplit('-').next().unwrap();
    let hex: String = k.iter().map(|b| format!("{b:02x}")).collect();
    hex.as_str() < hi
}

/// The next publish into `d`, torn: it writes over the older slot, so an open
/// passes the torn one over and takes the slot written last.
fn tear_a_publish(d: &Path) {
    let slots = ["manifest", "manifest.alt"].map(|n| d.join(n));
    let bytes = slots.each_ref().map(|p| std::fs::read(p).unwrap());
    let seq = |b: &[u8]| u64::from_le_bytes(b[9..17].try_into().unwrap());
    let older = usize::from(seq(&bytes[1]) < seq(&bytes[0]));
    let mut torn = bytes[1 - older].clone();
    let next = seq(&torn) + 1;
    torn[9..17].copy_from_slice(&next.to_le_bytes());
    std::fs::write(&slots[older], torn).unwrap();
}

/// `bytes` written into `d`'s data file at `at`.
fn write_place(d: &Path, at: u64, bytes: &[u8]) {
    use std::os::unix::fs::FileExt;
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(d.join("store.one"))
        .unwrap();
    f.write_all_at(bytes, at).unwrap();
}

/// `d`'s segments of the kind `kind` by name, each with its place and its bytes.
fn segments(d: &Path, kind: &str) -> Vec<(String, u64, Vec<u8>)> {
    let data = std::fs::read(d.join("store.one")).unwrap();
    Db::one_names(d)
        .into_iter()
        .filter(|n| n.starts_with(kind))
        .map(|n| {
            let (at, len) = Db::one_place(d, &n).unwrap();
            let bytes = data[at as usize..(at + len) as usize].to_vec();
            (n, at, bytes)
        })
        .collect()
}

/// What an open that refuses `name` as not in its place answers, `why` in
/// its words, and the directory left as found.
#[track_caller]
fn refused_by_place(d: &Path, opts: Options, name: &str, why: &str) {
    let before = listing(d);
    let e = match Db::open(d, opts) {
        Err(e) => e.to_string(),
        Ok(db) => panic!("opened with {} keys", dump(&db).len()),
    };
    assert!(
        e.contains("refused: the manifest slot")
            && e.contains(" names ")
            && e.contains(&format!("{name}, {why}"))
            && e.contains("nothing was removed"),
        "{e}"
    );
    assert_eq!(listing(d), before, "a refused open leaves the directory");
}

/// Two partitions of one merge may have one length and one first page, which
/// is all a slot's row holds a file by. A place whose room was given to such
/// a file holds the other's keys: an open that passes a torn
/// slot over refuses it, whatever the
/// key check, and does not answer a store short of the keys that were there.
/// With every place as it was the same open is whole, an emptied partition
/// and a piece of deletes among them, and a place whose first key's piece is
/// damaged is refused as damage.
#[test]
fn a_place_holding_another_partitions_keys_is_refused_past_a_torn_slot() {
    let d = scratch("twin");
    let c = scratch("twin-copy");
    let mut model = BTreeMap::new();
    // Sealed by the flush alone, so that one merge makes the partitions.
    let with = |key_check: KeyCheck| Options {
        key_check,
        // The emptied partition stands.
        join_partitions: false,
        seal_bytes: 8 << 20,
        ..small(false)
    };
    let mut db = Db::create(&d, with(KeyCheck::AtOpen)).unwrap();
    // Values of one width: partitions of one key count and one length.
    for j in 0..4000u32 {
        let i = j * 7919 % 4000;
        let v = format!("{i:0100}").into_bytes();
        db.put(&key(i), &v);
        model.insert(key(i), v);
        if j % 50 == 49 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // The first partition emptied, and then a seal with a piece of
    // deletes.
    let hi = Db::one_names(&d);
    let hi = hi
        .iter()
        .find(|n| n.starts_with("par-") && n.contains("--"));
    let hi = hi.expect("premise: a first partition").clone();
    let first: Vec<u32> = (0..4000).filter(|&i| name_takes(&hi, &key(i))).collect();
    for _ in 0..2 {
        for &i in &first {
            db.delete(&key(i));
            model.remove(&key(i));
        }
        db.commit().unwrap();
        db.flush().unwrap();
    }
    db.settle().unwrap();
    drop(db);
    // Sealed by the size of a commit from here, which calls for no merge
    // below the trigger, so that the pieces stand.
    let with = |key_check: KeyCheck| Options {
        l0_trigger: 64,
        seal_bytes: 32 << 10,
        ..with(key_check)
    };
    let mut db = Db::open(&d, with(KeyCheck::AtOpen)).unwrap();
    for i in 3400..3405 {
        db.delete(&key(i));
        model.remove(&key(i));
    }
    // And two pieces of one shape, in two partitions.
    for i in (2800..2805).chain(3000..3005) {
        let v = format!("{:0100}", i + 1).into_bytes();
        db.put(&key(i), &v);
        model.insert(key(i), v);
    }
    let v = vec![b'z'; 40 << 10];
    db.put(b"zz", &v);
    model.insert(b"zz".to_vec(), v);
    db.commit().unwrap();
    db.settle().unwrap();
    let files = segments(&d, "par-");
    let emptied = files.iter().find(|f| f.0.contains("--")).unwrap();
    assert!(
        !emptied.2.windows(4).any(|w| w == b"key-"),
        "premise: emptied"
    );
    let pieces = segments(&d, "pcs-");
    assert!(pieces.len() >= 4, "premise: a piece of deletes beside puts");
    let indexes = segments(&d, "ord-");
    assert!(indexes.len() > 3, "premise: indexes {}", indexes.len());
    db.crash();
    tear_a_publish(&d);
    // Each given the other's bytes, the lower the higher's and the reverse.
    let twins = |of: &[(String, u64, Vec<u8>)], n: usize| {
        let mut of: Vec<_> = of.to_vec();
        of.sort();
        let mut found = Vec::new();
        for (i, a) in of.iter().enumerate() {
            for b in &of[i + 1..] {
                if a.2.len() == b.2.len() && a.2[..4096] == b.2[..4096] && found.len() < n {
                    found.push((a.clone(), b.2.clone()));
                    found.push((b.clone(), a.2.clone()));
                }
            }
        }
        assert!(!found.is_empty(), "premise: two of one first page");
        found
    };
    let mut pairs = twins(&files, 6);
    pairs.extend(twins(&pieces, 2));
    for check in [KeyCheck::AtOpen, KeyCheck::AtFirstRead, KeyCheck::Never] {
        copy_files(&d, &c);
        let db = Db::open(&c, with(check)).unwrap();
        assert!(db.slot_fell_back(), "premise: a slot was passed over");
        assert_eq!(dump(&db), model, "whole under {check:?}");
        drop(db);
        for ((name, at, _), other) in &pairs {
            copy_files(&d, &c);
            write_place(&c, *at, other);
            refused_by_place(&c, with(check), name, "which store.one does not hold there");
        }
    }
    // Every ordered index damaged beside it: the open refuses before it
    // makes one again, whichever segment is the one written over.
    for (name, at, _) in files.iter().chain(&pieces) {
        copy_files(&d, &c);
        for (_, at, bytes) in &indexes {
            write_place(&c, at + bytes.len() as u64 / 2, &[0xa5; 8]);
        }
        write_place(&c, *at, &[0xa5; 4096]);
        let before = std::fs::read(c.join("store.one")).unwrap();
        refused_by_place(&c, with(KeyCheck::AtOpen), name, "which store.one");
        let after = std::fs::read(c.join("store.one")).unwrap();
        assert!(before == after, "{name}: the refused open wrote");
    }
    // A byte of the first key flipped, its piece's checksum left.
    copy_files(&d, &c);
    let (name, at, bytes) = &pairs[0].0;
    let first = bytes.windows(4).position(|w| w == b"key-").unwrap();
    assert!(first >= 4096, "premise: past the page the row holds");
    write_place(&c, at + first as u64, b"zey-");
    let e = Db::open(&c, with(KeyCheck::AtOpen))
        .map(|_| ())
        .expect_err("damage refused")
        .to_string();
    assert!(
        e.contains(name.as_str()) && e.contains("checksum mismatch") && !e.contains("missing"),
        "{e}"
    );
}

/// A page behind a place's first written by another file, as a small file
/// given a part of the room is laid, is refused past a torn slot, whichever
/// page it is and whatever the key check: neither the first page nor the
/// fences' keys tell it. With every place as it was the same open is whole.
#[test]
fn a_place_written_over_behind_its_first_page_is_refused_past_a_torn_slot() {
    a_place_written_over_behind_its_first_page_is_refused_past_a_torn_slot_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_place_written_over_behind_its_first_page_is_refused_past_a_torn_slot_under_a_cipher() {
    a_place_written_over_behind_its_first_page_is_refused_past_a_torn_slot_in(
        sealed_small,
        "sealed-",
    );
}

fn a_place_written_over_behind_its_first_page_is_refused_past_a_torn_slot_in(
    small: fn(bool) -> Options,
    tag: &str,
) {
    let d = scratch(&format!("{tag}behind-first"));
    let c = scratch(&format!("{tag}behind-first-copy"));
    let with = |key_check: KeyCheck| Options {
        key_check,
        ..small(false)
    };
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, with(KeyCheck::AtOpen)).unwrap();
    load(&mut db, &mut model, 4000, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    // Under a cipher the table has a segment under its envelope's name, a
    // token with no suffix, and the refusal names it so between the engine's
    // kind and suffix.
    let mut segs = segments(&d, "par-");
    segs.extend(segments(&d, "x-").into_iter().filter(|s| s.0.len() == 34));
    db.close().unwrap();
    tear_a_publish(&d);
    let whole = segs.iter().max_by_key(|s| s.2.len()).unwrap();
    let pages = whole.2.len() / 4096;
    assert!(pages > 4, "premise: a partition of pages: {pages}");
    let name = format!("{}.sup", whole.0.trim_end_matches(".sup"));
    for check in [KeyCheck::AtOpen, KeyCheck::AtFirstRead, KeyCheck::Never] {
        copy_files(&d, &c);
        let db = Db::open(&c, with(check)).unwrap();
        assert!(db.slot_fell_back(), "premise: a slot was passed over");
        assert_eq!(dump(&db), model, "whole under {check:?}");
        drop(db);
        for page in 1..pages {
            copy_files(&d, &c);
            write_place(&c, whole.1 + page as u64 * 4096, &[0xa5; 4096]);
            refused_by_place(&c, with(check), &name, "past a damaged slot, and");
        }
    }
}

/// Partitions whose names are longer than a directory takes, by fences of
/// keys that share 250 bytes, are held to those fences whole past a torn
/// slot: a store with nothing wrong opens with every key.
#[test]
fn a_store_of_names_past_what_a_directory_takes_opens_whole_past_a_torn_slot() {
    let d = scratch("long-names");
    let long = |i: u32| [&[b'p'; 250][..], &key(i)].concat();
    let opts = Options {
        seal_bytes: 8 << 20,
        ..small(false)
    };
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for j in 0..1000u32 {
        let i = j * 7919 % 1000;
        db.put(&long(i), &[b'v'; 100]);
        model.insert(long(i), vec![b'v'; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let parts = segments(&d, "par-");
    let past = parts.iter().filter(|p| p.0.len() > 255).count();
    assert!(past >= 3, "premise: names past 255 bytes: {past}");
    db.crash();
    tear_a_publish(&d);
    let db = Db::open(&d, opts).unwrap();
    assert!(db.slot_fell_back(), "premise: a slot was passed over");
    assert_eq!(dump(&db), model);
}

/// A partition written again over its own fences at its own length is told
/// from the older one by its first page, which carries the seed its job
/// drew: put in the older one's place, under a slot and a log from before
/// it, it is refused, where the log replayed over it would append a value
/// it already holds.
#[test]
fn a_partition_written_again_at_its_length_is_not_taken_for_the_older_one() {
    let d = scratch("again");
    let c = scratch("again-copy");
    let value = |i: u32, n: usize| vec![b'a' + (i % 26) as u8; n];
    // One merge to a flush.
    let opts = Options {
        l0_trigger: 1,
        seal_bytes: 8 << 20,
        ..small(false)
    };
    let mut db = Db::create(&d, opts.clone()).unwrap();
    for j in 0..2000u32 {
        let i = j * 7919 % 2000;
        db.put(&key(i), &value(i, 300));
        if i % 7 == 0 {
            db.append(&key(i), &value(i + 1, 100));
        }
        if j % 20 == 19 {
            db.commit().unwrap();
        }
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let older = segments(&d, "par-");
    // One value of 100 bytes more, and one less in the same partition.
    db.append(&key(500), &value(500, 100));
    db.put(&key(511), &value(511, 300));
    db.commit().unwrap();
    copy_files(&d, &c);
    db.flush().unwrap();
    db.settle().unwrap();
    let fences = |n: &str| n.splitn(4, '-').nth(3).unwrap().to_string();
    let newer = segments(&d, "par-");
    let (old, new) = older
        .iter()
        .filter(|o| o.2.windows(10).any(|w| w == key(500)))
        .flat_map(|o| newer.iter().map(move |n| (o, n)))
        .find(|(o, n)| fences(&o.0) == fences(&n.0) && o.0 != n.0 && o.2.len() == n.2.len())
        .expect("premise: a partition written again at its length");
    write_place(&c, old.1, &new.2);
    refused_by_place(&c, opts, &old.0, "which store.one does not hold there");
}

// The data file's failures: a sync of it that fails, through a segment's
// own handle and through the table's, and growth the device refuses
// (`Db::fail_next_one_sync`, `Db::refuse_one_growth`).

/// A seal whose segment's sync -- the sync of the data file through the
/// segment's own handle, which is the segment's durability in one file --
/// fails before its readable landing: no reader is given the seal and no
/// manifest names it, the queue stops and the failure is kept (`Db::lost`): every
/// commit, sync, flush and settle answers it until the store is reopened,
/// reads go on, and the store a kill
/// then leaves reopens with every commit, from its log; so does one whose
/// failed seal's room a power cut took back, its bytes zeroes. Under a
/// cipher the failed seal's file is the envelope whose sync failed, which is
/// removed with the failure and leaves no room to cut: what may be left is
/// an envelope that landed before it and that no manifest came to name.
#[test]
fn a_seal_whose_data_file_sync_fails_is_named_by_no_manifest() {
    a_seal_whose_data_file_sync_fails_is_named_by_no_manifest_in(small, "");
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_seal_whose_data_file_sync_fails_is_named_by_no_manifest_under_a_cipher() {
    a_seal_whose_data_file_sync_fails_is_named_by_no_manifest_in(sealed_small, "sealed-");
}

fn a_seal_whose_data_file_sync_fails_is_named_by_no_manifest_in(
    small: fn(bool) -> Options,
    tag: &str,
) {
    let root = scratch(&format!("{tag}own-sync"));
    let (d, cut) = (root.join("store"), root.join("cut"));
    std::fs::create_dir_all(&d).unwrap();
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut model, 2000, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    db.zpages_settle().unwrap();
    let named = common::store_names(&d);
    // The seal's segments in the data file and read by nobody, their sync not
    // begun; then the sync, failed. No merge starts meanwhile, whose
    // output's sync would take the failure first.
    db.hold_merge_start(true);
    db.hold_seal_sync(true);
    load(&mut db, &mut model, 2000, "b");
    // Under a cipher a memory file until its envelope is written, which is
    // the step held.
    wait_for("the seal before its sync", || {
        db.seals_at_landing_hold() > 0
    });
    db.fail_next_one_sync(true);
    db.hold_seal_sync(false);
    // The seals queued behind the failed one never land, so the seal
    // queue stopping is what ends the window, not their landings.
    wait_for("the queue's stop", || db.seals_wedged());
    assert!(
        !db.one_sync_fault_pending(),
        "the segment's sync took the failure; the case was reached"
    );
    // The failed seal's segments, by their own names or under a cipher by
    // their envelopes', which have no suffix: where they lie in the data
    // file.
    let places: Vec<(String, u64, u64)> = common::store_names(&d)
        .into_iter()
        .filter(|n| n.ends_with(".sup") || (n.starts_with("x-") && !n.contains('.')))
        .filter(|n| !named.contains(n))
        .filter_map(|n| Db::one_place(&d, &n).map(|(at, len)| (n, at, len)))
        .collect();
    assert_eq!(dump(&db), model, "reads go on");
    for (what, r) in [
        ("a flush", db.flush()),
        ("a settle", db.settle()),
        ("a commit", db.commit()),
        ("a sync", db.sync()),
        ("a flush again", db.flush()),
    ] {
        let e = r
            .err()
            .unwrap_or_else(|| panic!("{tag}{what} after the failed sync: Ok"));
        assert!(
            e.to_string().contains("the data file's fdatasync failed")
                && e.to_string().contains(
                    "the store refuses every commit, sync, flush and settle until it is reopened"
                ),
            "{tag}{what}: not the kept failure's answer: {e}"
        );
    }
    assert!(db.seals_wedged(), "{tag}: the queue stopped");
    assert_eq!(dump(&db), model, "reads go on");
    let d = kill(db, &d);
    copy_files(&d, &cut);
    let db = Db::open(&d, small(true)).unwrap();
    assert_eq!(dump(&db), model, "{tag}: reopened after the kill");
    // What a manifest names, as the open took it: a seal of the load before
    // the failed one may have landed, and its room is the device's.
    let kept = common::store_names(&d);
    drop(db);
    let unnamed: Vec<&(String, u64, u64)> = places
        .iter()
        .filter(|(n, _, _)| !kept.contains(n))
        .collect();
    assert!(
        !unnamed.is_empty() || !tag.is_empty(),
        "{tag}: the failed seal's room: {places:?}"
    );
    // The power cut: the room no manifest names never reached the device.
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(cut.join("store.one"))
            .unwrap();
        for &&(_, at, len) in &unnamed {
            f.write_all_at(&vec![0u8; len as usize], at).unwrap();
        }
    }
    let db = Db::open(&cut, small(true)).unwrap();
    assert_eq!(dump(&db), model, "{tag}: reopened after the power cut");
}

/// A look of the segment work's at the table that runs ahead of a seal --
/// after the seal's index rode, and before the seal handed to it is off
/// its queue and its segment the state's -- finds no file to ask the table
/// after, and is made again once the segment is: the index of a run of
/// ordered ingest, whose segment is a file of the directory's own and
/// whose sync covers nothing of the data file, is covered by the close's
/// look and listed by its manifest, and the store opens with no index to
/// compose again. Kept by the table's count alone, the look that found
/// nothing was the last, and a store closed with its index unlisted where
/// the library's tests ran beside one another. The look is held where its
/// turn has read the queue (`Db::hold_one_look`), so the seal handed then
/// is one it runs ahead of.
#[test]
fn a_look_ahead_of_a_seal_is_made_again_once_the_seal_has_landed() {
    let d = scratch("look-ahead");
    let opts = || Options {
        one_file: true,
        publish_in_background: true,
        ..common::options()
    };
    let mut db = Db::create(&d, opts()).unwrap();
    let held = db.seal_waits().looks_held;
    db.hold_one_look(true);
    wait_past("the segment work's turn at its look", held, || {
        db.seal_waits().looks_held
    });
    let mut model = BTreeMap::new();
    for i in 0..1000u32 {
        db.append(&key(i), b"v");
        model.insert(key(i), b"v".to_vec());
    }
    db.commit().unwrap();
    db.seal().unwrap();
    wait_for("the run's index in the table under its name", || {
        Db::one_names(&d).iter().any(|n| n.ends_with(".oidx"))
    });
    let c = db.stats().one.unwrap();
    assert!(
        db.seal_waits().looks_held == held + 1 && c.listed == 0 && c.syncs == 0,
        "the premise: one look, held since before the seal was handed, \
         and the index neither covered nor listed: {c:?}"
    );
    db.hold_one_look(false);
    db.close().unwrap();
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(
        db.ord_rebuilt(),
        0,
        "the run's index was listed by no manifest and composed again"
    );
    assert_eq!(dump(&db), model);
}

/// A sync of the data file through the table's description that fails --
/// the sync the segment work makes, a while after a file rode with no
/// other sync to cover it, for the ordered indexes that ride -- lists none
/// of them and is kept, as any failed sync of the store's files is, and a
/// store killed then reopens as itself, the index made again. The index is
/// a run of ordered ingest's, whose segment is a file of the directory's
/// own and whose sync covers nothing of the data file. The store in the
/// clear alone: under a cipher the files that ride are envelopes its vault
/// keeps.
#[test]
fn a_failed_sync_of_the_tables_description_lists_nothing_it_was_for() {
    let root = scratch("table-sync");
    let (d, killed) = (root.join("store"), root.join("killed"));
    std::fs::create_dir_all(&d).unwrap();
    let opts = || Options {
        one_file: true,
        publish_in_background: true,
        ..common::options()
    };
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, opts()).unwrap();
    db.fail_next_one_sync(false);
    for i in 0..1000u32 {
        db.append(&key(i), b"v");
        model.insert(key(i), b"v".to_vec());
    }
    db.commit().unwrap();
    db.seal().unwrap();
    wait_for("the run's index in the table under its name", || {
        Db::one_names(&d).iter().any(|n| n.ends_with(".oidx"))
    });
    // It stays unlisted while the fault stands, whenever the failed sync
    // comes.
    common::wait_for_with(
        || !db.one_sync_fault_pending(),
        || {
            format!(
                "the table's sync, failed: {:?}, in flight {:?}",
                db.stats().one,
                db.in_flight()
            )
        },
    );
    // The segment work takes a pause at the head of its loop alone, so a
    // pause it answers is past the look that took the failure, whatever
    // that look would have published.
    let paused = db.pause_segment_work();
    let c = db.stats().one.unwrap();
    assert!(
        c.listed == 0 && c.files > 0,
        "a failed sync listed what it was for: {c:?}"
    );
    copy_files(&d, &killed);
    drop(paused);
    {
        let k = Db::open(&killed, opts()).unwrap();
        assert_eq!(dump(&k), model, "reopened after a kill");
        assert_eq!(k.ord_rebuilt(), 1, "the index no manifest named");
    }
    // Nothing is committed past it, and reads go on.
    db.put(&key(0), b"refused");
    let e = db.commit().unwrap_err();
    assert_eq!(e.kind(), supdb::ErrorKind::Kept, "{e}");
    assert_eq!(dump(&db), model);
    let d = kill(db, &d);
    let db = Db::open(&d, opts()).unwrap();
    assert_eq!(dump(&db), model, "reopened");
}

/// `load`, stopping at the first commit that fails, with its error: the
/// batches before it committed and in the model, and the one whose commit
/// failed in neither, since that commit committed nothing (`Db::commit`).
/// A merge whose own sync of the data file fails -- through its output's
/// own handle, which is the output's durability in one file -- is kept as
/// a seal's failed step is (`Db::lost`): the queue stops, no manifest names
/// the merge's output, every commit, sync, flush and settle answers the
/// failure until the store is reopened, reads go on, and the store a kill
/// leaves reopens with every acknowledged commit. With the segment work on
/// its own thread, met at its own look (`loop`) or where it answers a
/// settle that joins the merge (`asked`), and inline, where the settle
/// that joins the merge meets it; a merge whose write is refused and put
/// back is answered once (`a_data_file_with_no_room_to_grow_is_answered`).
#[test]
fn a_merge_whose_own_sync_of_the_data_file_fails_is_kept() {
    for (tag, background, asked) in [
        ("loop", true, false),
        ("asked", true, true),
        ("inline", false, true),
    ] {
        a_merge_whose_own_sync_fails_is_kept_in(tag, background, asked);
    }
}

fn a_merge_whose_own_sync_fails_is_kept_in(tag: &str, background: bool, asked: bool) {
    let root = scratch(&format!("merge-sync-{tag}"));
    let d = root.join("store");
    std::fs::create_dir_all(&d).unwrap();
    let opts = Options {
        zpages: supdb::ZPages::Off,
        ..small(background)
    };
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, opts.clone()).unwrap();
    load(&mut db, &mut model, 2000, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    // Pieces enough for a merge, held at its start: its sync is the
    // first of the data file's own syncs once it is let go.
    db.hold_merge_start(true);
    for r in 0..2 {
        let pieces = db.levels().1;
        load(&mut db, &mut model, 2000, &format!("p{r}"));
        db.seal().unwrap();
        wait_for("the pieces' landings", || {
            if !background {
                let _ = db.commit();
            }
            db.levels().1 > pieces && !db.in_flight().0
        });
    }
    wait_for("the merge held at its start", || db.in_flight().1);
    let levels = db.levels();
    db.fail_next_one_sync(true);
    db.hold_merge_start(false);
    let words = "injected: the data file's fdatasync failed";
    let kept = "the store refuses every commit, sync, flush and settle until it is reopened";
    let mut answers = Vec::new();
    if asked {
        // Met where the settle joins the merge, which it asks for at once:
        // the work's turns join a merge only once it has finished.
        answers.push(("the settle that joins it", db.settle()));
    } else {
        // Met on the segment work's own turn, which lands the merge.
        wait_for("the merge's failure keeps the queue stopped", || {
            db.seals_wedged()
        });
    }
    assert!(
        !db.one_sync_fault_pending(),
        "{tag}: the merge's sync took the failure; the case was reached"
    );
    assert!(db.seals_wedged(), "{tag}: the queue stopped");
    let mut refused = model.clone();
    answers.push((
        "a load after",
        try_load(&mut db, &mut refused, 200, "after"),
    ));
    answers.push(("a commit", db.commit()));
    answers.push(("a sync", db.sync()));
    answers.push(("a flush", db.flush()));
    answers.push(("a settle", db.settle()));
    for (what, r) in answers {
        let e = r
            .err()
            .unwrap_or_else(|| panic!("{tag}: {what} after the merge's failed sync: Ok"));
        assert!(
            e.to_string().contains(words) && e.to_string().contains(kept),
            "{tag}: {what}: not the kept failure's answer: {e}"
        );
    }
    assert_eq!(
        refused, model,
        "{tag}: a batch after the failure was acknowledged"
    );
    assert_eq!(dump(&db), model, "{tag}: reads go on");
    assert_eq!(db.levels(), levels, "{tag}: the merge's inputs stand");
    let d = kill(db, &d);
    let db = Db::open(&d, opts).unwrap();
    assert_eq!(
        db.levels(),
        levels,
        "{tag}: a manifest names the merge's output"
    );
    assert_eq!(dump(&db), model, "{tag}: reopened after the kill");
    drop(db);
    let _ = std::fs::remove_dir_all(&root);
}

fn try_load(
    db: &mut Db,
    model: &mut BTreeMap<Vec<u8>, Vec<u8>>,
    n: u32,
    tag: &str,
) -> supdb::Result<()> {
    let mut staged = Vec::new();
    for j in 0..n {
        let i = (j.wrapping_mul(7919)) % n;
        let v = format!("{tag}-{i}").into_bytes();
        db.put(&key(i), &v);
        staged.push((key(i), v));
        if j % 200 == 199 {
            db.commit()?;
            model.extend(staged.drain(..));
        }
    }
    db.commit()?;
    model.extend(staged);
    Ok(())
}

/// A device with no room for the data file to grow, met by a seal: the
/// store's merges held and its compact form off, so the seal is the
/// writer the refusal reaches. The queue stops, and the refusal is kept as
/// a seal's failed sync is (`Db::lost`): every commit, `sync`, flush and
/// settle answers it until the store is reopened, reads go on, and the
/// store a kill leaves reopens with every acknowledged commit and seals
/// again.
#[test]
fn a_seal_the_data_file_has_no_room_for_stops_the_queue() {
    a_data_file_with_no_room_to_grow_is_answered_in(small, "", Refused::Seal);
}

/// The same device met by a flush under a cipher, its seal landed while
/// there was room: what the flush writes next is refused, the queue goes
/// on, every flush answers the refusal while there is no room, and once
/// there is the store flushes, reads as itself and reopens so. The seal is
/// landed first because under a cipher it asks for room too, for its
/// envelope: with growth alone refused, whichever of the two first found
/// no free range that held it was refused, and the ranges free at that
/// moment are the ones a durable manifest has given back, so in one run
/// of forty or so it was the seal, which stops the queue.
#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_flush_under_a_cipher_with_no_room_answers_it_until_there_is() {
    a_data_file_with_no_room_to_grow_is_answered_in(sealed_small, "sealed-", Refused::Flush);
}

/// The same device met by a merge: the pieces it merges made while merges
/// were held, the room refused, then the merge let go. The refusal is
/// answered once, the seal queue goes on, and once there is room again
/// the store merges, reads as itself and reopens so.
#[test]
fn a_merge_the_data_file_has_no_room_for_is_answered_once() {
    a_data_file_with_no_room_to_grow_is_answered_in(small, "", Refused::Merge);
}

#[cfg(target_os = "linux")]
#[test]
#[cfg(feature = "cipher")]
fn a_merge_the_data_file_has_no_room_for_is_answered_once_under_a_cipher() {
    a_data_file_with_no_room_to_grow_is_answered_in(sealed_small, "sealed-", Refused::Merge);
}

/// Which of the store's writers a test of a full device leads the refusal
/// to.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Refused {
    /// A seal, in the clear: it stops the queue.
    Seal,
    /// A merge: answered once.
    Merge,
    /// What a flush under a cipher writes once its seal has landed:
    /// answered by every flush while there is no room.
    Flush,
}

fn a_data_file_with_no_room_to_grow_is_answered_in(
    small: fn(bool) -> Options,
    tag: &str,
    who: Refused,
) {
    let root = scratch(&format!("{tag}no-room-{who:?}"));
    let d = root.join("store");
    std::fs::create_dir_all(&d).unwrap();
    // No form file is built: the writer refused is the seal or the merge
    // the test leads it to. Where it is the seal, no merge comes due, since
    // a flush joins the merges in flight; where it is the merge, merges are
    // held while its pieces are made.
    let opts = || Options {
        zpages: supdb::ZPages::Off,
        l0_trigger: if who != Refused::Merge {
            usize::MAX
        } else {
            small(true).l0_trigger
        },
        ..small(true)
    };
    let mut model = BTreeMap::new();
    let mut db = Db::create(&d, opts()).unwrap();
    load(&mut db, &mut model, 2000, "a");
    db.flush().unwrap();
    db.settle().unwrap();
    if who == Refused::Merge {
        db.hold_merge_start(true);
        // Pieces enough for a merge whose output the room free in the data
        // file cannot hold: none retired while merges are held, and more
        // than the room the file reserved ahead of itself.
        // A seal each, waited for by its landing: a flush joins the merges
        // in flight, and one held never ends.
        for r in 0..4 {
            let pieces = db.levels().1;
            load(&mut db, &mut model, 2000, &format!("p{r}"));
            db.seal().unwrap();
            wait_for("the pieces' landings", || {
                db.levels().1 > pieces && !db.in_flight().0
            });
        }
    }
    if who == Refused::Flush {
        // A piece for the flush to write over, sealed and landed while
        // there is room: no seal is left to ask for any.
        let pieces = db.levels().1;
        load(&mut db, &mut model, 2000, "b");
        db.seal().unwrap();
        wait_for("the seal's landing, with room", || {
            db.levels().1 > pieces && !db.in_flight().0
        });
    }
    let grown = db.stats().one.unwrap().growths;
    let pieces = db.levels().1;
    // The merge, and the flush, led to by refusing any room, free in the
    // data file or not: each is the first writer to ask, the merge once it
    // is let go and the flush with no seal beside it.
    if who == Refused::Seal {
        db.refuse_one_growth(true);
    } else {
        db.refuse_one_room(true);
    }
    let e = match who {
        Refused::Seal => {
            // Writes until a seal finds no room: the room free in the data
            // file is taken first, and by seals alone, no merge started to
            // ask for any ahead of them.
            db.hold_merge_start(true);
            let mut failed = None;
            for r in 0..40 {
                let tag = format!("b{r}");
                let mut sealed = || {
                    try_load(&mut db, &mut model, 2000, &tag)?;
                    db.seal()?;
                    wait_for("the seals' landings, or one's refusal", || {
                        !db.in_flight().0 || db.seals_wedged()
                    });
                    db.sync()
                };
                if let Err(e) = sealed() {
                    failed = Some(e);
                    break;
                }
            }
            failed.unwrap_or_else(|| panic!("{tag}: no seal ever asked for room"))
        }
        Refused::Flush => db
            .flush()
            .err()
            .unwrap_or_else(|| panic!("{tag}: the flush found room: {:?}", db.stats().one)),
        Refused::Merge => {
            db.hold_merge_start(false);
            db.settle()
                .err()
                .unwrap_or_else(|| panic!("{tag}: the merge found room: {:?}", db.stats().one))
        }
    };
    assert!(
        e.to_string().contains("No space left on device"),
        "{tag}: the refusal's answer: {e}"
    );
    assert_eq!(
        db.stats().one.unwrap().growths,
        grown,
        "{tag}: the file grew"
    );
    assert_eq!(
        db.seals_wedged(),
        who == Refused::Seal,
        "{tag}: {who:?}: the seal queue stopped, or did not: {e}"
    );
    let synced = db.sync();
    if who == Refused::Seal {
        let e = synced
            .err()
            .unwrap_or_else(|| panic!("{tag}: a sync after a seal found no room: Ok"));
        assert!(
            e.to_string().contains("No space left on device")
                && e.to_string().contains("until it is reopened"),
            "{tag}: the sync answers the kept refusal: {e}"
        );
    } else {
        synced.unwrap_or_else(|e| panic!("{tag}: a sync answers nothing of the failure: {e}"));
    }
    assert_eq!(dump(&db), model, "{tag}: reads go on");
    if who == Refused::Flush {
        for _ in 0..2 {
            let again = db
                .flush()
                .err()
                .unwrap_or_else(|| panic!("{tag}: a flush with no room answered Ok"));
            assert!(
                again.to_string().contains("No space left on device"),
                "{tag}: a flush with no room: {again}"
            );
        }
        assert!(!db.in_flight().0, "{tag}: every seal landed");
        assert_eq!(
            db.levels().1,
            pieces,
            "{tag}: the piece the flush was refused over stands"
        );
    }
    db.refuse_one_growth(false);
    db.refuse_one_room(false);
    db.hold_merge_start(false);
    match who {
        Refused::Seal => {
            for (what, r) in [
                ("a flush", db.flush()),
                ("a settle", db.settle()),
                ("a commit", db.commit()),
            ] {
                let again = r
                    .err()
                    .unwrap_or_else(|| panic!("{tag}: {what} after a seal found no room: Ok"));
                assert!(
                    again.to_string().contains("No space left on device")
                        && again.to_string().contains("until it is reopened"),
                    "{tag}: {what}: {again}"
                );
            }
        }
        Refused::Merge | Refused::Flush => {
            // Each refusal is answered once, and more than one of the
            // store's merges may have been refused: those answers come
            // first, each the device's, and then the store goes on.
            let mut answered = 0;
            while let Err(e) = db.flush().and_then(|()| db.settle()) {
                assert!(
                    e.to_string().contains("No space left on device"),
                    "{tag}: once there is room again: {e}"
                );
                answered += 1;
                assert!(
                    answered < 8,
                    "{tag}: the refusals are answered again and again: {e}"
                );
            }
            if who == Refused::Merge {
                assert!(
                    db.levels().1 < pieces,
                    "{tag}: the merge refused never merged: {:?} of {pieces}",
                    db.levels()
                );
            }
        }
    }
    assert_eq!(dump(&db), model, "{tag}: reads go on");
    let d = kill(db, &d);
    let mut db = Db::open(&d, opts()).unwrap();
    assert_eq!(dump(&db), model, "{tag}: reopened");
    load(&mut db, &mut model, 500, "c");
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(dump(&db), model, "{tag}: and writes and seals again");
}

/// An open whose data file the system will not open answers with that, and
/// one that finds no data file under a slot that names it finds damage.
#[test]
fn an_open_tells_a_data_file_it_may_not_open_from_one_that_is_gone() {
    let d = scratch("data-file-kinds");
    let mut db = Db::create(&d, small(true)).unwrap();
    load(&mut db, &mut BTreeMap::new(), 1000, "a");
    db.close().unwrap();
    let ask = |kind: supdb::ErrorKind| {
        let e = Db::open(&d, small(true)).err().expect("refused");
        assert_eq!(e.kind(), kind, "{e}");
        let words = e.to_string();
        assert!(
            words.contains("one file") && words.contains("nothing was removed"),
            "{words}"
        );
    };
    let data = d.join("store.one");
    std::fs::rename(&data, d.join("aside")).unwrap();
    ask(supdb::ErrorKind::Damaged);
    // A directory opens for no writing, whoever asks.
    std::fs::create_dir(&data).unwrap();
    ask(supdb::ErrorKind::Io);
    let _ = std::fs::remove_dir_all(&d);
}
